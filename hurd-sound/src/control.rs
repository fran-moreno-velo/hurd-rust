//===================================================================================//
// control: protocolo de control sobre rawtrans (feature "hurd")                     //
//===================================================================================//
//
// El servidor es un translator (p. ej. settrans -ac /tmp/snd hurd-soundd).  Un
// cliente hace file_name_lookup del nodo y llama a estos servicios:
//
//   46000 open(name, inputs, outputs, wake) -> (id, segment, done)
//         inputs/outputs: nombres de puerto separados por comas.  En el segmento,
//         primero van las entradas y luego las salidas, en ese orden.
//         wake: send right (MOVE_SEND) al puerto de despertar del cliente.
//         done: send right (MOVE_SEND) al puerto de fin del servidor.
//         El cliente queda en el grafo, inactivo: se puede conectar pero no se le
//         despierta.
//   46001 activate(id)        el servidor empieza a despertarlo en cada ciclo.
//   46002 close(id)           lo quita del grafo.
//   46003 connect(src, dst)   por nombre completo ("cliente:puerto").
//   46004 disconnect(src, dst)
//   46005 ports() -> texto    una línea por puerto: "nombre\tin|out".
//   46006 connections() -> texto   "origen\tdestino" por línea.
//   46007 format() -> (rate, period)
//   46008 stats() -> texto   "clave=valor" por línea (ciclos, xruns, quitados,
//         tardios, degradados, degradacion_fallida).
//   46009 clients() -> texto   "nombre\tciclos tardíos" por línea.
//   46010 activate_rt(id, hilo)  como activate, y el servidor sube la prioridad del
//         hilo de audio del cliente (send right al puerto del hilo, COPY_SEND).
//         EPERM si el servidor no tiene los puertos privilegiados (no es root) o
//         si su motor no es de tiempo real; el cliente queda activado igualmente,
//         sin tiempo real.  Los clientes reciben una prioridad peor que la del
//         motor (CLIENT_PRIORITY_GAP).
//
// Secuencia del cliente: open, connect..., activate y, enseguida, el bucle de
// proceso (Client::run).  Entre activate y el bucle, los despertares esperan en la
// cola del puerto.
//
// Seguridad: cualquiera que pueda abrir el nodo puede cerrar o reconectar a otros
// clientes.  Los permisos del nodo son la única barrera por ahora.

use std::collections::HashMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hurd_rs::gnumach::error::{EINVAL, EIO, ENOENT, EPERM};
use hurd_rs::gnumach::kern_return::kern_return_t;
use hurd_rs::gnumach::message::MACH_MSG_TYPE_PORT_SEND;
use hurd_rs::gnumach::port::{mach_port_t, MACH_PORT_NULL};
use hurd_rs::gnuhurd::hurd::file_name_lookup;
use hurd_rs::rawtrans::rights;
use hurd_rs::rawtrans::{CallError, MsgId, Peropen, Port, RawClient, RawTranslator, Services};

use crate::graph::Direction;
use crate::remote::{run_client, RemoteClient, RemoteProcess};
use crate::segment::{Segment, MAX_PORTS, PORT_NAME_MAX};
use crate::server::{EngineHandle, PortInfo};
use crate::signal::mach::{MachClient, MachServer};
use crate::{Error, Format, Result};

pub const BASE_ID: MsgId = 46_000;
pub const OPEN: MsgId = BASE_ID;
pub const ACTIVATE: MsgId = BASE_ID + 1;
pub const CLOSE: MsgId = BASE_ID + 2;
pub const CONNECT: MsgId = BASE_ID + 3;
pub const DISCONNECT: MsgId = BASE_ID + 4;
pub const PORTS: MsgId = BASE_ID + 5;
pub const CONNECTIONS: MsgId = BASE_ID + 6;
pub const FORMAT: MsgId = BASE_ID + 7;
pub const STATS: MsgId = BASE_ID + 8;
pub const CLIENTS: MsgId = BASE_ID + 9;
pub const ACTIVATE_RT: MsgId = BASE_ID + 10;
/// Distancia mínima entre la prioridad del motor y la de los clientes.
///
/// Los clientes NO pueden tener la misma prioridad que el motor: si uno entra en
/// un bucle, Mach reparte la CPU por turnos entre hilos de igual prioridad y el
/// motor solo vuelve a ejecutarse cuando al cliente se le acaba el turno (medido:
/// ~0,75 s de audio perdido antes de poder degradarlo).  Con una prioridad peor que
/// la del motor, este le quita la CPU en cuanto lo necesita.  El margen cubre el
/// ajuste por uso de CPU que Mach suma a la prioridad base (visto: +2).
pub const CLIENT_PRIORITY_GAP: i32 = 5;
/// Retrasos seguidos de un cliente en tiempo real tras los que se le quita.
pub const DEMOTE_AFTER_MS: u64 = 50;

// Errnos del Hurd (0x40000000 | errno BSD) que aún no están en hurd-rs.
pub const EEXIST: kern_return_t = 0x4000_0011; // 17
pub const EPIPE: kern_return_t = 0x4000_0020; // 32
pub const ELOOP: kern_return_t = 0x4000_003e; // 62
pub const ENAMETOOLONG: kern_return_t = 0x4000_003f; // 63

fn to_errno(e: Error) -> kern_return_t {
    match e {
        Error::Exists(_) => EEXIST,
        Error::NotFound => ENOENT,
        Error::BadDirection => EINVAL,
        Error::Cycle => ELOOP,
        Error::Disconnected => EPIPE,
        Error::Backend(_) => EIO,
    }
}

fn from_call(e: CallError) -> Error {
    match e {
        CallError::Server(EEXIST) => Error::Exists(String::new()),
        CallError::Server(ENOENT) => Error::NotFound,
        CallError::Server(ELOOP) => Error::Cycle,
        CallError::Server(EPIPE) => Error::Disconnected,
        CallError::Server(EPERM) => Error::Backend("permiso denegado (EPERM)".into()),
        e => Error::Backend(format!("RPC: {:#x}", e.code())),
    }
}

/// Nombre válido de cliente o de puerto.
fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() < PORT_NAME_MAX
        && n.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
}

fn split_names(s: &str) -> Vec<&str> {
    s.split(',').filter(|n| !n.is_empty()).collect()
}

//-----------------------------------------------------------------------------------//
// Servidor                                                                          //
//-----------------------------------------------------------------------------------//

struct Registered {
    name: String,
    active: Arc<AtomicBool>,
    /// Donde se deja el guardián del tiempo real (activate_rt).
    rt: crate::remote::DemoteSlot,
}

pub struct SoundServer {
    engine: EngineHandle,
    /// Puertos privilegiados, si el servidor es root: para dar tiempo real a los
    /// hilos de los clientes.
    privileged: Option<Arc<crate::rt::Privileged>>,
    /// Prioridad para los hilos de los clientes; None = no se concede tiempo real
    /// (por ejemplo, si el motor mismo no lo tiene: un cliente por encima del motor
    /// podría dejarlo sin CPU).
    client_priority: Option<i32>,
    dir: PathBuf,
    next_id: u32,
    clients: HashMap<u32, Registered>,
}

impl SoundServer {
    /// `dir`: directorio de los segmentos (un tmpfs).
    /// `engine_priority`: prioridad de Mach del hilo del motor si es de tiempo real
    /// (los clientes recibirán engine_priority + CLIENT_PRIORITY_GAP); None si el
    /// motor no es de tiempo real, y entonces tampoco se concede a los clientes.
    pub fn new(engine: EngineHandle, dir: PathBuf, engine_priority: Option<i32>) -> SoundServer {
        SoundServer { engine, dir, next_id: 1, clients: HashMap::new(),
                      privileged: crate::rt::Privileged::get().ok().map(Arc::new),
                      client_priority: engine_priority.map(|p| p + CLIENT_PRIORITY_GAP) }
    }

    pub fn engine(&self) -> &EngineHandle { &self.engine }

    fn s_open(&mut self, _po: &Peropen, name: String, inputs: String, outputs: String, wake: Port)
        -> std::result::Result<(u32, String, Port), kern_return_t>
    {
        // Contrato de rawtrans: si devolvemos Err, el derecho `wake` lo destruye el
        // bucle; si devolvemos Ok, es nuestro.
        if wake.disposition != MACH_MSG_TYPE_PORT_SEND || wake.is_null() {
            return Err(EINVAL);
        }
        if !valid_name(&name) {
            return Err(if name.len() >= PORT_NAME_MAX { ENAMETOOLONG } else { EINVAL });
        }
        let ins = split_names(&inputs);
        let outs = split_names(&outputs);
        if ins.len() + outs.len() > MAX_PORTS || !ins.iter().chain(&outs).all(|n| valid_name(n)) {
            return Err(EINVAL);
        }
        if self.engine.has_client(&name).map_err(to_errno)? {
            return Err(EEXIST);
        }

        let ports: Vec<(&str, Direction)> = ins.iter().map(|&n| (n, Direction::Input))
            .chain(outs.iter().map(|&n| (n, Direction::Output))).collect();
        let id = self.next_id;
        let path = self.dir.join(format!("{name}-{id}"));
        if !self.dir.is_dir() {
            return Err(ENOENT); // el directorio de segmentos (tmpfs) no existe
        }
        let seg = Segment::create(&path, self.engine.format(), &ports).map_err(to_errno)?;
        let (done_rcv, done_snd) = MachServer::new_done().map_err(to_errno)?;
        let wake_snd = wake.name;

        let active = Arc::new(AtomicBool::new(false));
        let flag = active.clone();
        let rt: crate::remote::DemoteSlot = Arc::new(std::sync::Mutex::new(None));
        let rt2 = rt.clone();
        // Los derechos solo pasan a MachServer si el motor ejecuta el cierre (el
        // cliente se ha añadido).  Si no, el cierre se destruye sin tocarlos: el
        // bucle de rawtrans destruye `wake` con el mensaje y aquí se libera done.
        let r = self.engine.add_client(&name, &ports, Box::new(move |ids| {
            // SAFETY: done_rcv es nuestro y wake_snd es el send right recibido;
            // desde aquí los libera MachServer.
            let sig = unsafe { MachServer::from_rights(done_rcv, wake_snd) };
            Box::new(RemoteClient::new(seg, sig, ids.to_vec()).with_activation(flag)
                .with_late_grace(std::time::Duration::from_millis(500))
                .with_demote(rt2, std::time::Duration::from_millis(DEMOTE_AFTER_MS)))
        }));
        if let Err(e) = r {
            rights::port_deallocate(done_snd);
            rights::destroy_receive(done_rcv);
            return Err(to_errno(e));
        }
        self.next_id += 1;
        self.clients.insert(id, Registered { name, active, rt });
        Ok((id, path.to_string_lossy().into_owned(), Port::move_send(done_snd)))
    }

    fn s_activate(&mut self, _po: &Peropen, id: u32) -> std::result::Result<(), kern_return_t> {
        let c = self.clients.get(&id).ok_or(ENOENT)?;
        if !self.engine.has_client(&c.name).map_err(to_errno)? {
            self.clients.remove(&id);
            return Err(ENOENT);
        }
        c.active.store(true, Ordering::Release);
        Ok(())
    }

    fn s_activate_rt(&mut self, po: &Peropen, id: u32, thread: Port)
        -> std::result::Result<(), kern_return_t>
    {
        // Si devolvemos Err, el bucle destruye el derecho al hilo; si Ok, es nuestro
        // (pasa al RtGuard o se libera aquí).
        if thread.disposition != MACH_MSG_TYPE_PORT_SEND || thread.is_null() {
            return Err(EINVAL);
        }
        let slot = match self.clients.get(&id) {
            Some(c) => c.rt.clone(),
            None => return Err(ENOENT),
        };
        let r = match (&self.privileged, self.client_priority) {
            (Some(p), Some(pri)) => match crate::rt::RtGuard::boost(p.clone(), thread.name, pri) {
                Ok(g) => {
                    // El guardián vive con el cliente: al quitarlo o cerrarlo, el hilo
                    // vuelve a su prioridad.
                    if let Ok(mut s) = slot.lock() { *s = Some(Box::new(g)); }
                    Ok(())
                }
                Err(_) => Err(EPERM), // boost ya liberó el derecho
            },
            _ => {
                rights::port_deallocate(thread.name);
                Err(EPERM)
            }
        };
        self.s_activate(po, id)?;
        r
    }

    fn s_clients(&mut self, _po: &Peropen) -> std::result::Result<String, kern_return_t> {
        let v = self.engine.clients().map_err(to_errno)?;
        Ok(v.iter().map(|(n, l)| format!("{n}\t{l}")).collect::<Vec<_>>().join("\n"))
    }

    fn s_close(&mut self, _po: &Peropen, id: u32) -> std::result::Result<(), kern_return_t> {
        let c = self.clients.remove(&id).ok_or(ENOENT)?;
        match self.engine.remove_client(&c.name) {
            Ok(()) | Err(Error::NotFound) => Ok(()),
            Err(e) => Err(to_errno(e)),
        }
    }

    fn s_connect(&mut self, _po: &Peropen, src: String, dst: String)
        -> std::result::Result<(), kern_return_t>
    {
        self.engine.connect(&src, &dst).map_err(to_errno)
    }

    fn s_disconnect(&mut self, _po: &Peropen, src: String, dst: String)
        -> std::result::Result<(), kern_return_t>
    {
        self.engine.disconnect(&src, &dst).map_err(to_errno)
    }

    fn s_ports(&mut self, _po: &Peropen) -> std::result::Result<String, kern_return_t> {
        let v = self.engine.ports().map_err(to_errno)?;
        Ok(v.iter().map(|p| format!("{}\t{}", p.name,
                                    if p.dir == Direction::Input { "in" } else { "out" }))
             .collect::<Vec<_>>().join("\n"))
    }

    fn s_connections(&mut self, _po: &Peropen) -> std::result::Result<String, kern_return_t> {
        let v = self.engine.connections().map_err(to_errno)?;
        Ok(v.iter().map(|(s, d)| format!("{s}\t{d}")).collect::<Vec<_>>().join("\n"))
    }

    fn s_format(&mut self, _po: &Peropen) -> std::result::Result<(u32, u32), kern_return_t> {
        let f = self.engine.format();
        Ok((f.rate, f.period))
    }
}

impl SoundServer {
    fn s_stats(&mut self, _po: &Peropen) -> std::result::Result<String, kern_return_t> {
        let st = self.engine.stats().map_err(to_errno)?;
        Ok(format!("ciclos={}\nxruns={}\nquitados={}\ntardios={}\ndegradados={}\n\
                    degradacion_fallida={}",
                   st.cycles, st.missed, st.removed, st.client_late, st.demoted,
                   st.demote_failed))
    }
}

impl RawTranslator for SoundServer {
    const BASE_ID: MsgId = BASE_ID;

    fn services() -> Services<Self> {
        Services::new()
            .add("open", SoundServer::s_open)
            .add("activate", SoundServer::s_activate)
            .add("close", SoundServer::s_close)
            .add("connect", SoundServer::s_connect)
            .add("disconnect", SoundServer::s_disconnect)
            .add("ports", SoundServer::s_ports)
            .add("connections", SoundServer::s_connections)
            .add("format", SoundServer::s_format)
            .add("stats", SoundServer::s_stats)
            .add("clients", SoundServer::s_clients)
            .add("activate_rt", SoundServer::s_activate_rt)
    }

    fn goaway(&mut self, _flags: i32) -> std::result::Result<(), kern_return_t> {
        // settrans -g: se para el motor; main recoge el hilo y cierra el backend.
        let _ = self.engine.stop();
        Ok(())
    }
}

//-----------------------------------------------------------------------------------//
// Cliente                                                                           //
//-----------------------------------------------------------------------------------//

/// Send right al nodo del servidor.
pub struct ServerPort(mach_port_t);

impl RawClient for ServerPort {
    fn port(&self) -> mach_port_t { self.0 }
}

impl ServerPort {
    /// Abre el nodo del servidor (p. ej. "/tmp/snd").
    pub fn lookup(path: &Path) -> Result<ServerPort> {
        let c = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| Error::Backend("ruta con NUL".into()))?;
        // SAFETY: cadena válida terminada en NUL.
        let p = unsafe { file_name_lookup(c.as_ptr(), 0, 0) };
        if p == MACH_PORT_NULL {
            return Err(Error::Backend(format!("{}: {}", path.display(),
                                              std::io::Error::last_os_error())));
        }
        Ok(ServerPort(p))
    }

    pub fn connect(&self, src: &str, dst: &str) -> Result<()> {
        self.call(CONNECT, (src.to_string(), dst.to_string())).map_err(from_call)
    }
    pub fn disconnect(&self, src: &str, dst: &str) -> Result<()> {
        self.call(DISCONNECT, (src.to_string(), dst.to_string())).map_err(from_call)
    }
    pub fn ports(&self) -> Result<Vec<PortInfo>> {
        let s: String = self.call(PORTS, ()).map_err(from_call)?;
        Ok(s.lines().filter_map(|l| {
            let (n, d) = l.split_once('\t')?;
            Some(PortInfo { name: n.into(),
                            dir: if d == "in" { Direction::Input } else { Direction::Output } })
        }).collect())
    }
    pub fn connections(&self) -> Result<Vec<(String, String)>> {
        let s: String = self.call(CONNECTIONS, ()).map_err(from_call)?;
        Ok(s.lines().filter_map(|l| l.split_once('\t'))
            .map(|(a, b)| (a.to_string(), b.to_string())).collect())
    }
    pub fn format(&self) -> Result<Format> {
        let (rate, period): (u32, u32) = self.call(FORMAT, ()).map_err(from_call)?;
        Ok(Format { rate, period })
    }
}

impl ServerPort {
    /// (nombre, ciclos tardíos) de cada cliente.
    pub fn clients(&self) -> Result<Vec<(String, u64)>> {
        let s: String = self.call(CLIENTS, ()).map_err(from_call)?;
        Ok(s.lines().filter_map(|l| {
            let (n, c) = l.split_once('\t')?;
            Some((n.to_string(), c.parse().ok()?))
        }).collect())
    }

    /// Estadísticas del servidor como pares (clave, valor): ciclos, xruns, quitados,
    /// tardios, degradados, degradacion_fallida.  Las claves desconocidas se pasan
    /// tal cual, así un cliente viejo entiende a un servidor nuevo.
    pub fn stats(&self) -> Result<Vec<(String, u64)>> {
        let s: String = self.call(STATS, ()).map_err(from_call)?;
        Ok(s.lines().filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            Some((k.to_string(), v.parse().ok()?))
        }).collect())
    }
}

impl Drop for ServerPort {
    fn drop(&mut self) { rights::port_deallocate(self.0); }
}

/// Un cliente registrado en el servidor.
pub struct Client {
    server: ServerPort,
    id: u32,
    name: String,
    seg: Segment,
    sig: MachClient,
    realtime: bool,
}

impl Client {
    /// Se registra como `name` con esas entradas y salidas.  En los búferes de
    /// ClientPorts, primero van las entradas y luego las salidas.
    pub fn open(server: &Path, name: &str, inputs: &[&str], outputs: &[&str]) -> Result<Client> {
        let server = ServerPort::lookup(server)?;
        let (wake_rcv, wake_snd) = MachClient::new_wake()?;
        let r: std::result::Result<(u32, String, Port), CallError> = server.call(
            OPEN, (name.to_string(), inputs.join(","), outputs.join(","), Port::move_send(wake_snd)));
        let (id, path, done) = match r {
            Ok(v) => v,
            Err(e) => {
                // Si el mensaje llegó a enviarse, el send right ya no es nuestro; si
                // no, destruir el receive lo invalida igualmente.
                rights::destroy_receive(wake_rcv);
                return Err(from_call(e));
            }
        };
        if done.disposition != MACH_MSG_TYPE_PORT_SEND || done.is_null() {
            rights::destroy_receive(wake_rcv);
            return Err(Error::Backend("respuesta de open sin puerto done".into()));
        }
        // SAFETY: wake_rcv es nuestro; done es el send right recibido.
        let sig = unsafe { MachClient::from_rights(wake_rcv, done.name) };
        let seg = Segment::open(Path::new(&path))?;
        // Tiempo real por defecto; HURD_SOUND_NO_RT=1 lo desactiva sin recompilar.
        let realtime = std::env::var_os("HURD_SOUND_NO_RT").is_none();
        Ok(Client { server, id, name: name.to_string(), seg, sig, realtime })
    }

    pub fn name(&self) -> &str { &self.name }
    pub fn server(&self) -> &ServerPort { &self.server }
    pub fn format(&self) -> Format { self.seg.format() }

    /// Conecta por nombre completo; "mio:out" se puede escribir ":out".
    pub fn connect(&self, src: &str, dst: &str) -> Result<()> {
        self.server.connect(&self.qualify(src), &self.qualify(dst))
    }

    fn qualify(&self, p: &str) -> String {
        match p.strip_prefix(':') {
            Some(rest) => format!("{}:{rest}", self.name),
            None => p.to_string(),
        }
    }

    /// Pedir al servidor prioridad de tiempo real para el hilo que llame a run().
    /// Activado por defecto (salvo con la variable de entorno HURD_SOUND_NO_RT).
    /// Si el cliente llega tarde varios ciclos seguidos (DEMOTE_AFTER_MS), el
    /// servidor se la quita: un bucle infinito con prioridad máxima no bloquea el
    /// sistema.
    pub fn set_realtime(&mut self, on: bool) { self.realtime = on; }
    pub fn realtime(&self) -> bool { self.realtime }

    /// Activa el cliente y entra en el bucle de proceso en el hilo que llama.
    /// Vuelve cuando el servidor cierra el segmento o desaparece.
    ///
    /// Con set_realtime(true), si el servidor no puede subir la prioridad (no es
    /// root) se avisa por stderr y el cliente funciona igual, sin tiempo real.
    pub fn run(&mut self, proc_: &mut dyn RemoteProcess) -> Result<()> {
        if self.realtime {
            // SAFETY: referencia nueva al puerto de este hilo; se libera tras la RPC
            // (COPY_SEND no la consume).
            let me = unsafe { hurd_rs::gnumach::port::mach_thread_self() };
            let r: std::result::Result<(), CallError> =
                self.server.call(ACTIVATE_RT, (self.id, Port::copy_send(me)));
            rights::port_deallocate(me);
            match r {
                Ok(()) => {}
                Err(CallError::Server(EPERM)) =>
                    eprintln!("hurd-sound: el servidor no puede dar tiempo real (¿no es root?)"),
                Err(e) => return Err(from_call(e)),
            }
        } else {
            self.server.call::<_, ()>(ACTIVATE, self.id).map_err(from_call)?;
        }
        run_client(&self.seg, &mut self.sig, proc_)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _: std::result::Result<(), CallError> = self.server.call(CLOSE, self.id);
    }
}
