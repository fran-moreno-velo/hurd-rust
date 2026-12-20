//! Cliente que graba la captura del servidor en un WAV.
//!
//!   cargo run --release --features hurd --example record -- /tmp/snd FICHERO.wav [SEGUNDOS]
//!
//! Se registra como "rec" con dos entradas, las conecta a system:capture_1 y _2 y
//! graba SEGUNDOS (5 por defecto).  Imprime el pico y el nivel RMS para comprobar
//! que entra señal.  Las muestras se guardan en memoria (reservada de antemano) y
//! el WAV se escribe al final: escribir en disco desde el ciclo de audio, que va en
//! tiempo real, podría bloquearlo.

use std::path::{Path, PathBuf};

use hurd_sound::backend::{Backend, WavBackend};
use hurd_sound::control::Client;
use hurd_sound::remote::{ClientPorts, RemoteProcess};

struct Rec { l: Vec<f32>, r: Vec<f32>, left: u64, peak: f32, sum2: f64, n: u64 }

impl RemoteProcess for Rec {
    fn process(&mut self, p: &mut ClientPorts<'_>) {
        if self.left == 0 { return; }
        let (l, r) = (p.input(0), p.input(1));
        for &x in l.iter().chain(r) {
            self.peak = self.peak.max(x.abs());
            self.sum2 += (x as f64) * (x as f64);
        }
        self.n += (l.len() + r.len()) as u64;
        self.l.extend_from_slice(l);
        self.r.extend_from_slice(r);
        self.left -= 1;
    }
    fn finished(&self) -> bool { self.left == 0 }
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 2 {
        eprintln!("uso: record SERVIDOR FICHERO.wav [SEGUNDOS]");
        std::process::exit(64);
    }
    let secs: f64 = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(5.0);
    let mut c = Client::open(Path::new(&a[0]), "rec", &["in_l", "in_r"], &[]).expect("open");
    let fmt = c.format();
    c.connect("system:capture_1", ":in_l").expect("¿el servidor no tiene captura?");
    c.connect("system:capture_2", ":in_r").expect("connect capture_2");
    let cycles = (secs * fmt.rate as f64 / fmt.period as f64).ceil() as u64;
    let cap = cycles as usize * fmt.period as usize;
    let mut r = Rec { l: Vec::with_capacity(cap), r: Vec::with_capacity(cap), left: cycles,
                      peak: 0.0, sum2: 0.0, n: 0 };
    eprintln!("record: grabando {secs} s en {}", a[1]);
    c.run(&mut r).expect("run");
    let rms = (r.sum2 / r.n.max(1) as f64).sqrt();
    let db = |x: f64| 20.0 * x.max(1e-9).log10();
    eprintln!("record: pico {:.3} ({:.1} dBFS), RMS {:.4} ({:.1} dBFS)",
              r.peak, db(r.peak as f64), rms, db(rms));
    drop(c); // baja en el servidor antes de escribir
    let mut wav = WavBackend::create(&PathBuf::from(&a[1]), fmt, 2).expect("crear WAV");
    let p = fmt.period as usize;
    for (l, rr) in r.l.chunks_exact(p).zip(r.r.chunks_exact(p)) {
        wav.write(&[l, rr]).expect("escribir WAV");
    }
    // Al soltar `wav` se completa la cabecera.
}
