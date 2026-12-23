//===================================================================================//
// hda::backend: el HDA como Backend del motor (feature "hurd")                      //
//===================================================================================//
//
// El ritmo lo marca la interrupción de fin de periodo del controlador.  En cada
// ciclo el motor escribe en el periodo que se acaba de reproducir, que sonará
// (periods - 1) periodos después: esa es la latencia de salida y también el margen
// frente a los retrasos del sistema.
//
// Si el motor llega tarde pero el DMA aún no ha alcanzado los periodos pendientes,
// wait() devuelve un despertar por cada uno, seguidos: el motor se pone al día sin
// huecos.  Solo un retraso mayor que el búfer pierde audio (xrun).
//
// Reparto entre hilos: open() se ejecuta donde se crea el backend; start() (y por
// tanto la prioridad de tiempo real, que afecta al hilo que llama) se ejecuta en el
// hilo del motor.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use super::codec::{Codec, InPath, OutPath, Source};
use super::quirks::{Position, Quirks};
use super::hurd::{make_realtime, ContigMem, Irq, Privileged};
use super::pci::PciDev;
use super::stream::{self, HdaStream, OutStream, STS_FIFOE};
use super::tracker::Tracker;
use super::{Hda, INTCTL, INTSTS, WALCLK};
use crate::backend::{Backend, Wakeup};
use crate::{Error, Format, Result};

pub const RATE: u32 = 48_000;
const TAG: u8 = 1;
const TAG_IN: u8 = 2;

#[derive(Clone, Debug)]
pub struct HdaConfig {
    /// Directorio PCI; None = el primer dispositivo de clase 0x0403.
    pub pci: Option<PathBuf>,
    /// Línea de interrupción; None = la del espacio de configuración (0x3c).
    pub line: Option<i32>,
    /// Tramas por periodo (múltiplo de 32).
    pub period: u32,
    /// Periodos en el búfer (latencia de salida = periods - 1).
    pub periods: usize,
    /// Prioridad de Mach para el hilo del motor (0 = máxima); None = no tocarla.
    pub realtime: Option<i32>,
    /// Captura: false = sin captura; true = con la fuente `source`.
    pub capture: bool,
    /// Fuente de captura; None = la mejor disponible (interno, mic, línea).
    pub source: Option<Source>,
    /// Ganancia del ADC en dB (Linux usa +12 dB para el micrófono interno).
    pub capture_gain_db: f32,
    /// Silenciar los altavoces cuando hay auriculares enchufados.
    pub automute: bool,
    /// Cómo leer la posición del DMA; None = lo que diga quirks para el chip.
    pub position: Option<Position>,
}

impl Default for HdaConfig {
    fn default() -> Self {
        HdaConfig { pci: None, line: None, period: 512, periods: 6, realtime: Some(0),
                    capture: true, source: None, capture_gain_db: 12.0, automute: true,
                    position: None }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HdaStats {
    pub interrupts: u64,
    /// Interrupciones con más de un periodo pendiente (recuperadas sin pérdida si
    /// no hubo xrun).
    pub late: u64,
    pub foreign: u64,
    pub fifo_errors: u64,
    /// Errores de FIFO del stream de entrada (datos de captura perdidos).
    pub capture_fifo_errors: u64,
    /// Auriculares enchufados (y altavoces silenciados) en la última comprobación.
    pub headphones: bool,
    /// El buffer de posición dio un valor inválido y se pasó a LPIB.
    pub posbuf_fallback: bool,
}

pub struct HdaBackend {
    cfg: HdaConfig,
    priv_: Privileged,
    h: Hda,
    _dev: PciDev,
    codec: Codec,
    paths: Vec<OutPath>,
    stream: OutStream<ContigMem>,
    /// Captura: ruta y stream de entrada.
    input: Option<(InPath, HdaStream<ContigMem>)>,
    /// Ciclo del despertar actual (para elegir el periodo de captura).
    cur_cycle: u64,
    /// Estado de los auriculares (None hasta la primera comprobación).
    hp_present: Option<bool>,
    quirks: Quirks,
    pci_log: Vec<String>,
    /// Método de posición en uso (puede pasar de PosBuf a LPIB tras la primera
    /// interrupción).
    position: Position,
    /// El buffer de posición aún no se ha validado.
    posbuf_unchecked: bool,
    irq: Option<Irq>,
    line: i32,
    line_source: super::hurd::LineSource,
    line_note: Option<String>,
    tracker: Option<Tracker>,
    /// Periodo donde escribirá el próximo write().
    fill: Option<usize>,
    /// Periodos pendientes de rellenar tras una interrupción con retraso: wait()
    /// los devuelve sin esperar, un ciclo del motor cada uno.
    queue: VecDeque<usize>,
    cycle: u64,
    stats: HdaStats,
}

impl HdaBackend {
    /// Abre y prepara el controlador, el codec y el stream (en silencio, parado).
    pub fn open(cfg: HdaConfig) -> Result<HdaBackend> {
        let dir = match &cfg.pci { Some(d) => d.clone(), None => PciDev::find_class(0x04, 0x03)? };
        let dev = PciDev::open(&dir)?;
        // Memoria, bus master, TCSEL y coherencia del DMA (snoop) según el chip.
        let (quirks, pci_log) = super::quirks::init_pci(&dev)?;
        let (line, line_source, line_note) = super::hurd::resolve_line(cfg.line, &dev)?;

        let priv_ = Privileged::get()?;
        let mut h = Hda::new(dev.map_region(0, super::MMIO_LEN)?);
        h.reset()?;
        let codecs = h.codecs();
        let cad = (0..15u8).find(|c| codecs & (1 << c) != 0)
            .ok_or_else(|| Error::Backend("HDA: ningún codec".into()))?;
        // La interfaz inmediata no es fiable en todas partes (VirtualBox): si no
        // responde con un vendor válido, CORB/RIRB.
        let vendor = h.param(cad, 0, super::PAR_VENDOR_ID).unwrap_or(0);
        if vendor == 0 || vendor == 0xffff_ffff {
            h.enable_corb(Box::new(ContigMem::new(&priv_, super::corb::MEM_SIZE)?))?;
        }
        let codec = Codec::read(&mut h, cad)?;
        let paths = codec.output_paths();
        if paths.is_empty() {
            return Err(Error::Backend("HDA: el codec no tiene rutas de salida".into()));
        }
        for p in &paths {
            codec.enable_path(&mut h, p, TAG)?;
        }

        // Buffer de posición del DMA (si toca): una página propia.
        let mut position = cfg.position.unwrap_or(quirks.position);
        if position == Position::PosBuf {
            match ContigMem::new(&priv_, 4096).and_then(|m| h.enable_posbuf(Box::new(m))) {
                Ok(()) => {}
                Err(_) => position = Position::Lpib,
            }
        }

        let frames = cfg.period as usize;
        let mem = ContigMem::new(&priv_, stream::mem_size(cfg.periods, frames))?;
        let gcap = h.gcap();
        let mut stream = OutStream::new(mem, gcap.first_output(), TAG, cfg.periods, frames)?;
        stream.setup(&h, true)?; // con IOC; deja el búfer en silencio

        // Captura: primer descriptor de entrada, sin interrupciones (el ritmo lo
        // marca la salida; mismo reloj, así que no hay deriva).
        let mut input = None;
        if cfg.capture && gcap.input_streams > 0 {
            if let Some(ip) = codec.input_path(cfg.source, vendor_or(&mut h, cad)) {
                codec.enable_input(&mut h, &ip, TAG_IN, cfg.capture_gain_db)?;
                let mem = ContigMem::new(&priv_, stream::mem_size(cfg.periods, frames))?;
                let mut is = HdaStream::new(mem, 0, TAG_IN, cfg.periods, frames)?;
                is.setup(&h, false)?;
                input = Some((ip, is));
            } else if cfg.source.is_some() {
                return Err(Error::Backend(format!("HDA: no hay ruta de captura para {:?}",
                                                  cfg.source.unwrap())));
            }
        }

        Ok(HdaBackend {
            cfg, priv_, h, _dev: dev, codec, paths, stream, input, cur_cycle: 0, hp_present: None, quirks, pci_log, position,
            posbuf_unchecked: position == Position::PosBuf, irq: None, line, line_source, line_note,
            tracker: None, fill: None, queue: VecDeque::new(), cycle: 0,
            stats: HdaStats::default(),
        })
    }

    pub fn paths(&self) -> &[OutPath] { &self.paths }
    pub fn input_path(&self) -> Option<&InPath> { self.input.as_ref().map(|(p, _)| p) }
    pub fn quirks(&self) -> Quirks { self.quirks }
    /// Cambios hechos en el espacio de configuración PCI al abrir.
    pub fn pci_log(&self) -> &[String] { &self.pci_log }
    /// Método de posición en uso ahora.
    pub fn position_method(&self) -> Position { self.position }

    /// Posición del DMA de salida en bytes dentro del búfer.  En la primera
    /// interrupción se valida el buffer de posición como hace Linux
    /// (azx_position_ok): 0 o 0xffffffff = no funciona, se pasa a LPIB.
    fn dma_position(&mut self) -> u32 {
        if self.position == Position::PosBuf {
            if let Some(p) = self.h.posbuf(self.stream.index()) {
                if !self.posbuf_unchecked { return p; }
                self.posbuf_unchecked = false;
                if p != 0 && p != u32::MAX { return p; }
            }
            self.position = Position::Lpib;
            self.stats.posbuf_fallback = true;
            self.h.disable_posbuf();
        }
        self.stream.position(&self.h)
    }
    pub fn line(&self) -> i32 { self.line }
    /// De dónde sale la línea, y por qué no de ACPI si es el caso.
    pub fn line_source(&self) -> (super::hurd::LineSource, Option<&str>) {
        (self.line_source, self.line_note.as_deref())
    }
    pub fn stats(&self) -> HdaStats { self.stats }
    pub fn transport(&self) -> String { self.h.transport() }
}

/// Cada cuántos milisegundos se mira si hay auriculares.
const JACK_POLL_MS: u64 = 500;

impl HdaBackend {
    /// Silencio automático de los altavoces (como hace Linux): con auriculares
    /// enchufados solo suenan ellos.  Se sondea el pin en lugar de usar eventos no
    /// solicitados, que necesitan CORB/RIRB.
    fn check_jack(&mut self) -> Result<()> {
        if !self.cfg.automute { return Ok(()); }
        let mut present = None;
        for p in self.paths.iter().filter(|p| p.hp) {
            if let Some(x) = self.codec.presence(&mut self.h, p.pin)? {
                present = Some(present.unwrap_or(false) || x);
            }
        }
        let Some(present) = present else { return Ok(()) }; // no se puede detectar
        if self.hp_present == Some(present) { return Ok(()); }
        self.hp_present = Some(present);
        self.stats.headphones = present;
        for p in self.paths.iter().filter(|p| !p.hp) {
            self.codec.set_pin_output(&mut self.h, p, !present)?;
        }
        Ok(())
    }
}

impl Backend for HdaBackend {
    fn format(&self) -> Format { Format { rate: RATE, period: self.cfg.period } }
    fn capture_channels(&self) -> usize { if self.input.is_some() { 2 } else { 0 } }
    fn playback_channels(&self) -> usize { 2 }

    fn start(&mut self) -> Result<()> {
        if let Some(pri) = self.cfg.realtime {
            make_realtime(&self.priv_, pri)?;
        }
        self.hp_present = None;
        self.check_jack()?;
        self.irq = Some(Irq::register(&self.priv_, self.line)?);
        let wc = self.h.mmio().r32(WALCLK);
        self.tracker = Some(Tracker::new(self.cfg.periods, self.cfg.period, RATE, wc));
        self.fill = None;
        self.queue.clear();
        self.cycle = 0;
        // La entrada arranca primero: siempre va por delante de la salida.
        if let Some((_, is)) = &mut self.input {
            is.start(&self.h, false);
        }
        self.stream.start(&self.h, true);
        Ok(())
    }

    fn wait(&mut self) -> Result<Wakeup> {
        if let Some(idx) = self.queue.pop_front() {
            self.fill = Some(idx);
            self.cur_cycle = self.cycle;
            let w = Wakeup { cycle: self.cycle, missed: 0 };
            self.cycle += 1;
            return Ok(w);
        }
        if self.irq.is_none() {
            return Err(Error::Backend("HDA: no arrancado".into()));
        }
        let bytes = (self.cfg.period as usize * stream::BYTES_PER_FRAME) as u32;
        let mut timeouts = 0;
        loop {
            if !self.irq.as_ref().unwrap().wait(Some(Duration::from_millis(500)))? {
                timeouts += 1;
                if timeouts >= 2 {
                    let pos = self.dma_position();
                    let m = self.h.mmio();
                    return Err(Error::Backend(format!(
                        "HDA: no llegan interrupciones por la línea {} ({}; INTCTL {:#010x}, \
                         INTSTS {:#010x}, posición DMA {} bytes, LPIB {:#x})",
                        self.line, self.irq.as_ref().unwrap().diagnose(),
                        m.r32(INTCTL), m.r32(INTSTS), pos,
                        m.r32(self.stream.sd_base() + 0x04))));
                }
                continue;
            }
            let mine = self.h.mmio().r32(INTSTS) & (1 << self.stream.index()) != 0;
            let tick = if mine {
                self.stats.interrupts += 1;
                if self.stream.take_status(&self.h) & STS_FIFOE != 0 {
                    self.stats.fifo_errors += 1;
                }
                let wc = self.h.mmio().r32(WALCLK);
                let cur = (self.dma_position() / bytes) as usize % self.cfg.periods;
                self.tracker.as_mut().unwrap().on_irq(wc, cur)
            } else {
                self.stats.foreign += 1;
                None
            };
            // La línea queda deshabilitada hasta el ack (y puede ser compartida).
            self.irq.as_ref().unwrap().ack()?;
            let Some(t) = tick else { continue };

            if t.count > 1 { self.stats.late += 1; }
            // Jack de auriculares, cada JACK_POLL_MS (una orden al codec: ~40 µs).
            let every = (JACK_POLL_MS * RATE as u64 / 1000 / self.cfg.period as u64).max(1);
            if self.cycle / every != (self.cycle + t.missed + 1) / every {
                self.check_jack()?;
            }
            for i in 1..t.count {
                self.queue.push_back((t.first + i) % self.cfg.periods);
            }
            self.fill = Some(t.first);
            self.cycle += t.missed;
            self.cur_cycle = self.cycle;
            if let Some((_, is)) = &self.input {
                if is.take_status(&self.h) & STS_FIFOE != 0 { self.stats.capture_fifo_errors += 1; }
            }
            let w = Wakeup { cycle: self.cycle, missed: t.missed };
            self.cycle += 1;
            return Ok(w);
        }
    }

    fn read(&mut self, capture: &mut [&mut [f32]]) -> Result<()> {
        // El ciclo c recibe el periodo de captura c - 1: completo con seguridad
        // (la entrada arrancó antes), a costa de un periodo de latencia.
        let (Some((ip, is)), true) = (&self.input, self.cur_cycle > 0) else {
            for c in capture.iter_mut() { c.fill(0.0); }
            return Ok(());
        };
        let n = self.cfg.periods as u64;
        let src = is.period(((self.cur_cycle - 1) % n) as usize);
        let k = 1.0 / 32768.0;
        let mono = ip.mono_left;
        for (ch, buf) in capture.iter_mut().enumerate() {
            let off = if mono { 0 } else { ch.min(1) };
            for (o, fr) in buf.iter_mut().zip(src.chunks_exact(2)) {
                *o = fr[off] as f32 * k;
            }
        }
        Ok(())
    }

    fn write(&mut self, playback: &[&[f32]]) -> Result<()> {
        let Some(idx) = self.fill.take() else { return Ok(()) };
        let out = self.stream.period_mut(idx);
        let conv = |x: f32| (x.clamp(-1.0, 1.0) * 32767.0) as i16;
        match playback {
            [] => out.fill(0),
            [m] => for (fr, &x) in out.chunks_exact_mut(2).zip(m.iter()) {
                let v = conv(x);
                fr[0] = v;
                fr[1] = v;
            },
            [l, r, ..] => for ((fr, &a), &b) in out.chunks_exact_mut(2).zip(l.iter()).zip(r.iter()) {
                fr[0] = conv(a);
                fr[1] = conv(b);
            },
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.stream.stop(&self.h);
        if let Some((ip, is)) = &mut self.input {
            is.stop(&self.h);
            let _ = self.codec.disable_adc(&mut self.h, ip.adc());
        }
        self.irq = None;
        for p in &self.paths {
            let _ = self.codec.disable_dac(&mut self.h, p.dac());
        }
        Ok(())
    }
}

impl Drop for HdaBackend {
    fn drop(&mut self) {
        // El DMA no puede seguir usando memoria que se va a liberar.
        self.stream.stop(&self.h);
        if let Some((_, is)) = &mut self.input { is.stop(&self.h); }
    }
}

fn vendor_or(h: &mut Hda, cad: u8) -> u32 {
    h.param(cad, 0, super::PAR_VENDOR_ID).unwrap_or(0)
}
