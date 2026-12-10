//! Cliente remoto: un tono senoidal en las dos salidas del sistema.
//!
//!   cargo run --release --features hurd --example tone -- /tmp/snd NOMBRE [HZ] [--no-rt | --rt-local] [--die-after N] [--spin-after N]
//!
//! Por defecto pide al servidor prioridad de tiempo real para el hilo de audio (no
//! hace falta ser root; el servidor sí).
//! --no-rt: sin tiempo real (un parón del cliente se oye como un hueco de silencio).
//! --rt-local: sube la prioridad uno mismo y fija la memoria en RAM (como root).
//! --spin-after N: tras N ciclos se queda en un bucle infinito ocupando la CPU,
//! dentro del ciclo de audio (prueba de la defensa del servidor: debe quitarle el
//! tiempo real a los ~50 ms y sacarlo del grafo a los ~500 ms; el sistema tiene que
//! seguir respondiendo).  Hay que matarlo a mano.
//! --die-after N: tras N ciclos la tarea termina de golpe, sin cerrar (prueba de que
//! el servidor detecta la muerte del cliente por no-senders o nombre muerto).

use std::f32::consts::TAU;
use std::path::Path;

use hurd_sound::control::Client;
use hurd_sound::remote::{ClientPorts, RemoteProcess};

struct Sine { phase: f32, step: f32, die_after: Option<u64>, spin_after: Option<u64>, cycles: u64 }

impl RemoteProcess for Sine {
    fn process(&mut self, p: &mut ClientPorts<'_>) {
        for s in p.output(0).iter_mut() {
            *s = 0.3 * self.phase.sin();
            self.phase = (self.phase + self.step) % TAU;
        }
        self.cycles += 1;
        if self.spin_after == Some(self.cycles) {
            eprintln!("tone: bucle infinito tras {} ciclos (mátame con kill)", self.cycles);
            loop { std::hint::spin_loop(); }
        }
        if self.die_after == Some(self.cycles) {
            eprintln!("tone: muero tras {} ciclos sin cerrar", self.cycles);
            std::process::exit(3);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (server, name) = match args.as_slice() {
        [s, n, ..] => (s.clone(), n.clone()),
        _ => { eprintln!("uso: tone SERVIDOR NOMBRE [HZ] [--no-rt | --rt-local] [--die-after N] [--spin-after N]"); std::process::exit(64) }
    };
    let mut hz = 440.0f32;
    let mut die_after = None;
    let mut spin_after = None;
    let mut rt = true;
    let mut rt_local = false;
    let mut it = args.iter().skip(2);
    while let Some(a) = it.next() {
        if a == "--rt" {
            rt = true; // ya es el valor por defecto
        } else if a == "--no-rt" {
            rt = false;
        } else if a == "--rt-local" {
            rt_local = true;
        } else if a == "--spin-after" {
            spin_after = it.next().and_then(|v| v.parse().ok());
        } else if a == "--die-after" {
            die_after = it.next().and_then(|v| v.parse().ok());
        } else if let Ok(v) = a.parse() {
            hz = v;
        }
    }

    if rt_local {
        use hurd_sound::rt::{make_realtime, Privileged};
        let p = Privileged::get().expect("--rt-local necesita ser root");
        make_realtime(&p, 0).expect("make_realtime");
    }
    let mut c = Client::open(Path::new(&server), &name, &[], &["out"]).expect("open");
    c.set_realtime(rt);
    let fmt = c.format();
    c.connect(":out", "system:playback_1").expect("connect 1");
    c.connect(":out", "system:playback_2").expect("connect 2");
    eprintln!("tone: {name} registrado ({} Hz, periodo {}), {hz} Hz", fmt.rate, fmt.period);
    let mut s = Sine { phase: 0.0, step: TAU * hz / fmt.rate as f32, die_after, spin_after, cycles: 0 };
    let r = c.run(&mut s);
    eprintln!("tone: fin del bucle tras {} ciclos: {r:?}", s.cycles);
}
