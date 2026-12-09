//===================================================================================//
// remote: clientes en otra tarea (o en otro hilo)                                   //
//===================================================================================//
//
// Lado servidor: RemoteClient implementa engine::Process.  En cada ciclo copia las
// entradas al segmento, despierta al cliente y espera su aviso con un plazo de un
// periodo.  Si el cliente llega tarde, sus salidas cuentan como silencio en ese
// ciclo; tras MAX_LATE ciclos tardíos seguidos se le da por muerto y el motor lo
// quita del grafo (como hace JACK con los clientes que no cumplen el plazo).
//
// Lado cliente: run_client() es el bucle del cliente: espera el despertar, llama
// a RemoteProcess::process con los búferes del segmento y avisa al terminar.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::engine::{Ports, Process};
use crate::graph::{Direction, PortId};
use crate::segment::Segment;
use crate::signal::{ClientSignal, ServerSignal};
use crate::{Error, Result};

/// Ciclos tardíos seguidos tras los que se desconecta al cliente.
pub const MAX_LATE: u32 = 8;

/// Ciclos tardíos seguidos (como mínimo) tras los que se le quita el tiempo real.
pub const DEMOTE_AFTER: u32 = 3;

/// Algo que puede quitar al cliente la prioridad de tiempo real (rt::RtGuard).
///
/// Es la defensa contra un cliente con prioridad máxima que entra en un bucle: deja
/// de contestar, llega tarde, y el motor (que sigue ejecutándose: tiene la misma
/// prioridad) lo baja a prioridad normal antes de que bloquee el sistema.
pub trait Demote: Send {
    /// None si ya estaba bajada; Some(true) si la ha bajado ahora; Some(false) si
    /// lo ha intentado y el kernel lo ha rechazado.
    fn demote(&mut self) -> Option<bool>;
}

/// Hueco compartido entre el hilo de control (que lo rellena en activate_rt) y el
/// RemoteClient (que lo usa desde el hilo del motor).
pub type DemoteSlot = Arc<std::sync::Mutex<Option<Box<dyn Demote>>>>;

pub struct RemoteClient<S: ServerSignal> {
    seg: Segment,
    sig: S,
    /// Id en el grafo del puerto i del segmento.
    ports: Vec<PortId>,
    timeout: Duration,
    late_in_a_row: u32,
    /// Ciclos tardíos seguidos tras los que se le da por muerto.
    max_late: u32,
    /// Ciclos tardíos seguidos tras los que se le quita el tiempo real.
    demote_after: u32,
    demote: Option<DemoteSlot>,
    demoted: u64,
    demote_failed: u64,
    alive: bool,
    /// Último ciclo enviado al cliente (0 = ninguno).
    sent: u64,
    /// Mientras sea false el cliente está en el grafo (se puede conectar) pero no
    /// se le despierta: sus salidas son silencio y no cuenta como tardío.
    active: Arc<AtomicBool>,
}

impl<S: ServerSignal> RemoteClient<S> {
    /// `ports[i]` es el id en el grafo del puerto i del segmento.
    pub fn new(seg: Segment, sig: S, ports: Vec<PortId>) -> Self {
        assert_eq!(ports.len(), seg.nports());
        let timeout = Duration::from_nanos(seg.format().period_ns()).max(Duration::from_millis(1));
        RemoteClient { seg, sig, ports, timeout, late_in_a_row: 0, max_late: MAX_LATE,
                       demote_after: DEMOTE_AFTER, demote: None, demoted: 0, demote_failed: 0, alive: true, sent: 0,
                       active: Arc::new(AtomicBool::new(true)) }
    }

    /// Ciclos tardíos seguidos tolerados antes de quitarlo (por defecto MAX_LATE).
    pub fn with_max_late(mut self, n: u32) -> Self { self.max_late = n.max(1); self }

    /// Tolera retrasos seguidos durante `t` (al menos MAX_LATE ciclos).  Un cliente
    /// sin prioridad de tiempo real puede quedarse parado decenas de ms en el Hurd
    /// sin estar muerto; la muerte de verdad se detecta aparte (no-senders).
    pub fn with_late_grace(self, t: Duration) -> Self {
        let p = self.seg.format().period_ns().max(1);
        let n = (t.as_nanos() as u64).div_ceil(p) as u32;
        self.with_max_late(n.max(MAX_LATE))
    }

    /// Hueco por el que llegará (o no) el guardián del tiempo real del cliente.
    /// Se le baja la prioridad tras `t` de retrasos seguidos (al menos DEMOTE_AFTER
    /// ciclos).
    pub fn with_demote(mut self, slot: DemoteSlot, t: Duration) -> Self {
        let p = self.seg.format().period_ns().max(1);
        let n = (t.as_nanos() as u64).div_ceil(p) as u32;
        self.demote_after = n.max(DEMOTE_AFTER);
        self.demote = Some(slot);
        self
    }

    /// (veces que se le ha quitado el tiempo real, intentos fallidos)
    pub fn demotions(&self) -> (u64, u64) { (self.demoted, self.demote_failed) }

    /// Empieza inactivo; se activa poniendo `flag` a true (desde otro hilo).
    pub fn with_activation(mut self, flag: Arc<AtomicBool>) -> Self {
        self.active = flag;
        self
    }

    /// Plazo para que el cliente termine un ciclo (por defecto, un periodo).
    pub fn set_timeout(&mut self, t: Duration) { self.timeout = t; }

    /// Como set_timeout, en forma de constructor.
    pub fn with_timeout(mut self, t: Duration) -> Self { self.timeout = t; self }

    /// Ciclos en los que el cliente llegó tarde.
    pub fn late(&self) -> u64 { self.seg.header().late.load(Ordering::Relaxed) }

    fn wait(&mut self, cycle: u64) -> Result<bool> {
        let deadline = std::time::Instant::now() + self.timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if !self.sig.wait_done(left)? {
                return Ok(false);
            }
            // Un aviso atrasado de un ciclo anterior no cuenta.
            if self.seg.header().done.load(Ordering::Acquire) == cycle {
                return Ok(true);
            }
        }
    }
}

impl<S: ServerSignal> RemoteClient<S> {
    /// Ciclo perdido: salidas en silencio y cuenta para la desconexión.
    fn missed(&mut self, p: &mut Ports<'_>) {
        self.seg.header().late.fetch_add(1, Ordering::Relaxed);
        self.late_in_a_row += 1;
        if self.late_in_a_row >= self.demote_after {
            if let Some(slot) = &self.demote {
                // try_lock: el hilo del motor nunca espera al de control.
                if let Ok(mut g) = slot.try_lock() {
                    if let Some(d) = g.as_mut() {
                        match d.demote() {
                            Some(true) => self.demoted += 1,
                            Some(false) => self.demote_failed += 1,
                            None => {}
                        }
                    }
                }
            }
        }
        if self.late_in_a_row >= self.max_late {
            self.alive = false;
        }
        for (i, &id) in self.ports.iter().enumerate() {
            if self.seg.port_dir(i) == Direction::Output {
                p.output(id).fill(0.0);
            }
        }
    }
}

impl<S: ServerSignal> Process for RemoteClient<S> {
    fn process(&mut self, p: &mut Ports<'_>) {
        if !self.alive {
            return;
        }
        if !self.active.load(Ordering::Acquire) {
            // Sin esperar: solo se mira si el cliente ha muerto antes de activarse.
            if let Err(Error::Disconnected) = self.sig.wait_done(Duration::ZERO) {
                self.alive = false;
            }
            for (i, &id) in self.ports.iter().enumerate() {
                if self.seg.port_dir(i) == Direction::Output {
                    p.output(id).fill(0.0);
                }
            }
            return;
        }
        // Si el cliente aún no ha terminado el ciclo anterior, sigue usando el
        // segmento: no se le toca ni se le despierta; este ciclo es silencio.
        if self.sent != 0 && self.seg.header().done.load(Ordering::Acquire) != self.sent {
            self.missed(p);
            return;
        }
        // Entradas -> segmento.
        for (i, &id) in self.ports.iter().enumerate() {
            if self.seg.port_dir(i) == Direction::Input {
                // SAFETY: el cliente no toca el segmento hasta que lo despertamos.
                unsafe { self.seg.buffer(i) }.copy_from_slice(p.input(id));
            }
        }
        let cycle = p.cycle + 1; // 0 queda para "nunca procesado"
        self.seg.header().cycle.store(cycle, Ordering::Release);
        self.sent = cycle;

        let r = self.sig.wake().and_then(|()| self.wait(cycle));
        match r {
            Ok(true) => {}
            Err(Error::Disconnected) => {
                // El cliente ha muerto: fuera del grafo en este mismo ciclo.
                self.alive = false;
                self.missed(p);
                return;
            }
            Ok(false) | Err(_) => {
                self.missed(p);
                return;
            }
        }
        self.late_in_a_row = 0;

        // Segmento -> salidas.
        for (i, &id) in self.ports.iter().enumerate() {
            if self.seg.port_dir(i) == Direction::Output {
                // SAFETY: el cliente ha avisado de que terminó este ciclo.
                p.output(id).copy_from_slice(unsafe { self.seg.buffer(i) });
            }
        }
    }

    fn alive(&self) -> bool { self.alive }
    fn late(&self) -> u64 { self.seg.header().late.load(Ordering::Relaxed) }
    fn demotions(&self) -> (u64, u64) { (self.demoted, self.demote_failed) }
}

//-----------------------------------------------------------------------------------//
// Lado cliente                                                                      //
//-----------------------------------------------------------------------------------//

/// Código de un cliente remoto.  Se llama una vez por ciclo.
pub trait RemoteProcess {
    fn process(&mut self, ports: &mut ClientPorts<'_>);
    /// true para salir del bucle del cliente tras este ciclo (run_client vuelve).
    fn finished(&self) -> bool { false }
}

/// Búferes del cliente durante un ciclo, por índice de puerto en el segmento.
pub struct ClientPorts<'a> {
    seg: &'a Segment,
    pub cycle: u64,
}

impl ClientPorts<'_> {
    pub fn len(&self) -> usize { self.seg.nports() }
    pub fn is_empty(&self) -> bool { self.len() == 0 }
    pub fn name(&self, i: usize) -> &str { self.seg.port_name(i) }

    pub fn input(&self, i: usize) -> &[f32] {
        assert_eq!(self.seg.port_dir(i), Direction::Input, "no es una entrada");
        // SAFETY: estamos entre el despertar y el aviso de fin.
        unsafe { self.seg.buffer(i) }
    }

    pub fn output(&mut self, i: usize) -> &mut [f32] {
        assert_eq!(self.seg.port_dir(i), Direction::Output, "no es una salida");
        // SAFETY: estamos entre el despertar y el aviso de fin.
        unsafe { self.seg.buffer(i) }
    }
}

/// Bucle del cliente.  Vuelve cuando el servidor cierra el segmento o se va.
pub fn run_client<C: ClientSignal>(seg: &Segment, sig: &mut C,
                                   proc_: &mut dyn RemoteProcess) -> Result<()> {
    loop {
        if !sig.wait_wake()? {
            return Ok(());
        }
        let h = seg.header();
        if h.shutdown.load(Ordering::Acquire) != 0 {
            return Ok(());
        }
        let cycle = h.cycle.load(Ordering::Acquire);
        proc_.process(&mut ClientPorts { seg, cycle });
        h.done.store(cycle, Ordering::Release);
        sig.done()?;
        if proc_.finished() {
            return Ok(());
        }
    }
}
