//===================================================================================//
// server: el motor en su propio hilo, controlado por mensajes                       //
//===================================================================================//
//
// El hilo del motor es el único que toca el grafo.  Los demás hilos (el bucle de
// RPC del translator, pruebas...) le mandan órdenes por un canal; el motor las
// atiende al principio de cada ciclo, así que una orden tarda como mucho un
// periodo y el ciclo de audio nunca espera un cerrojo.

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use crate::backend::Backend;
use crate::engine::{Engine, Process, Stats};
use crate::graph::{Direction, PortId};
use crate::{Error, Format, Result};

/// Construye el código de un cliente una vez creados sus puertos.
pub type MakeProc = Box<dyn FnOnce(&[PortId]) -> Box<dyn Process> + Send>;

/// Un puerto en un listado.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortInfo {
    /// "cliente:puerto"
    pub name: String,
    pub dir: Direction,
}

enum Command {
    AddClient { name: String, ports: Vec<(String, Direction)>, make: MakeProc, reply: Sender<Result<()>> },
    RemoveClient { name: String, reply: Sender<Result<()>> },
    Connect { src: String, dst: String, reply: Sender<Result<()>> },
    Disconnect { src: String, dst: String, reply: Sender<Result<()>> },
    HasClient { name: String, reply: Sender<bool> },
    Ports { reply: Sender<Vec<PortInfo>> },
    Connections { reply: Sender<Vec<(String, String)>> },
    Stats { reply: Sender<Stats> },
    Clients { reply: Sender<Vec<(String, u64)>> },
    Stop { reply: Sender<()> },
}

/// Mando a distancia del motor.  Se puede clonar y pasar a otros hilos.
#[derive(Clone)]
pub struct EngineHandle {
    tx: Sender<Command>,
    format: Format,
}

impl EngineHandle {
    pub fn format(&self) -> Format { self.format }

    fn ask<T>(&self, make: impl FnOnce(Sender<T>) -> Command) -> Result<T> {
        let (tx, rx) = mpsc::channel();
        self.tx.send(make(tx)).map_err(|_| Error::Disconnected)?;
        rx.recv().map_err(|_| Error::Disconnected)
    }

    pub fn add_client(&self, name: &str, ports: &[(&str, Direction)], make: MakeProc) -> Result<()> {
        let ports = ports.iter().map(|&(n, d)| (n.to_string(), d)).collect();
        self.ask(|reply| Command::AddClient { name: name.into(), ports, make, reply })?
    }
    pub fn remove_client(&self, name: &str) -> Result<()> {
        self.ask(|reply| Command::RemoveClient { name: name.into(), reply })?
    }
    pub fn connect(&self, src: &str, dst: &str) -> Result<()> {
        self.ask(|reply| Command::Connect { src: src.into(), dst: dst.into(), reply })?
    }
    pub fn disconnect(&self, src: &str, dst: &str) -> Result<()> {
        self.ask(|reply| Command::Disconnect { src: src.into(), dst: dst.into(), reply })?
    }
    pub fn has_client(&self, name: &str) -> Result<bool> {
        self.ask(|reply| Command::HasClient { name: name.into(), reply })
    }
    pub fn ports(&self) -> Result<Vec<PortInfo>> {
        self.ask(|reply| Command::Ports { reply })
    }
    pub fn connections(&self) -> Result<Vec<(String, String)>> {
        self.ask(|reply| Command::Connections { reply })
    }
    pub fn stats(&self) -> Result<Stats> {
        self.ask(|reply| Command::Stats { reply })
    }
    /// (nombre, ciclos tardíos) de cada cliente.
    pub fn clients(&self) -> Result<Vec<(String, u64)>> {
        self.ask(|reply| Command::Clients { reply })
    }
    /// Para el motor.  El hilo termina y devuelve el Engine (para cerrar el WAV...).
    pub fn stop(&self) -> Result<()> {
        self.ask(|reply| Command::Stop { reply })
    }
}

/// Arranca el motor en un hilo nuevo.
pub fn spawn<B: Backend + Send + 'static>(mut engine: Engine<B>)
    -> (EngineHandle, JoinHandle<Result<Engine<B>>>)
{
    // Recolector: destruye los clientes quitados con prioridad normal, para que el
    // hilo del motor (de tiempo real) no espere al sistema de ficheros.  Termina
    // cuando el motor se destruye y con él el emisor.
    let (rtx, rrx) = mpsc::channel::<Box<dyn Process>>();
    std::thread::Builder::new()
        .name("hurd-sound-reaper".into())
        .spawn(move || { for p in rrx { drop(p); } })
        .expect("no se puede crear el hilo recolector");
    engine.set_reaper(rtx);

    let (tx, rx) = mpsc::channel();
    let handle = EngineHandle { tx, format: engine.format() };
    let th = std::thread::Builder::new()
        .name("hurd-sound-engine".into())
        .spawn(move || {
            let r = run(engine, rx);
            // Sin esto el fallo solo se vería al parar el translator: mientras, los
            // clientes reciben EPIPE ("el otro extremo ha desaparecido").
            if let Err(e) = &r {
                eprintln!("hurd-sound: el motor se ha detenido: {e}");
            }
            r
        })
        .expect("no se puede crear el hilo del motor");
    (handle, th)
}

fn run<B: Backend>(mut e: Engine<B>, rx: Receiver<Command>) -> Result<Engine<B>> {
    e.start()?;
    loop {
        // Órdenes pendientes.  Si se han ido todos los mandos, el motor sigue: el
        // translator puede haber terminado su bucle sin pedir Stop.
        while let Ok(cmd) = rx.try_recv() {
            if let Some(reply) = execute(&mut e, cmd) {
                e.stop()?;
                let _ = reply.send(());
                return Ok(e);
            }
        }
        e.cycle()?;
    }
}

/// Ejecuta una orden.  Devuelve Some(reply) si es Stop.
fn execute<B: Backend>(e: &mut Engine<B>, cmd: Command) -> Option<Sender<()>> {
    match cmd {
        Command::AddClient { name, ports, make, reply } => {
            let ports: Vec<(&str, Direction)> = ports.iter().map(|(n, d)| (n.as_str(), *d)).collect();
            let r = e.add_client_boxed(&name, &ports, make).map(|_| ());
            let _ = reply.send(r);
        }
        Command::RemoveClient { name, reply } => {
            let r = match e.find_client(&name) {
                Some(c) => e.remove_client(c),
                None => Err(Error::NotFound),
            };
            let _ = reply.send(r);
        }
        Command::Connect { src, dst, reply } => { let _ = reply.send(e.connect(&src, &dst)); }
        Command::Disconnect { src, dst, reply } => { let _ = reply.send(e.disconnect(&src, &dst)); }
        Command::HasClient { name, reply } => { let _ = reply.send(e.find_client(&name).is_some()); }
        Command::Ports { reply } => {
            let g = e.graph();
            let v = g.ports().filter_map(|p| Some(PortInfo { name: g.full_name(p.id)?, dir: p.dir }))
                .collect();
            let _ = reply.send(v);
        }
        Command::Connections { reply } => {
            let g = e.graph();
            let v = g.connections()
                .filter_map(|(s, d)| Some((g.full_name(s)?, g.full_name(d)?)))
                .collect();
            let _ = reply.send(v);
        }
        Command::Stats { reply } => { let _ = reply.send(e.stats()); }
        Command::Clients { reply } => { let _ = reply.send(e.client_stats()); }
        Command::Stop { reply } => return Some(reply),
    }
    None
}
