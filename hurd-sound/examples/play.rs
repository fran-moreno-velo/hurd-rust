//! Reproductor de ficheros WAV como cliente de hurd-sound.
//!
//!   play SERVIDOR FICHERO.wav [--loop] [--gain DB] [--name NOMBRE] [--no-rt]
//!
//! PCM de 8/16/24/32 bits o coma flotante, mono o estéreo (de más canales se usan
//! los dos primeros), a cualquier frecuencia: si no es la del servidor, se convierte
//! (sinc con ventana).  El fichero entero se carga en memoria antes de empezar.

use std::path::Path;
use std::time::Instant;

use hurd_sound::control::Client;
use hurd_sound::remote::{ClientPorts, RemoteProcess};
use hurd_sound::resample::Resampler;
use hurd_sound::wav::Wav;

struct Player {
    wav: Wav,
    rs: [Resampler; 2],
    gain: f32,
    looped: bool,
    done: bool,
    clipped: u64,
}

impl Player {
    fn end(&self) -> f64 {
        // Hasta que la cola del filtro se vacía tras la última muestra.
        self.wav.frames() as f64 + hurd_sound::resample::TAPS as f64
    }
}

impl RemoteProcess for Player {
    fn process(&mut self, p: &mut ClientPorts<'_>) {
        let n = p.output(0).len();
        let stereo = self.wav.channels >= 2;
        for i in 0..n {
            let (l, r) = if self.done {
                (0.0, 0.0)
            } else {
                let w = &self.wav;
                let get = |ch: usize| move |k: isize| if k < 0 { 0.0 } else { w.sample(k as usize, ch) };
                let l = self.rs[0].next(get(0));
                let r = if stereo { self.rs[1].next(get(1)) } else { self.rs[1].next(get(0)) };
                (l * self.gain, r * self.gain)
            };
            if l.abs() > 1.0 || r.abs() > 1.0 { self.clipped += 1; }
            p.output(0)[i] = l;
            p.output(1)[i] = r;
            if !self.done && self.rs[0].position() >= self.end() {
                if self.looped {
                    let back = self.wav.frames() as f64;
                    for rs in &mut self.rs { let pos = rs.position(); rs.seek(pos - back); }
                } else {
                    self.done = true;
                }
            }
        }
    }
    fn finished(&self) -> bool { self.done }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut pos = Vec::new();
    let (mut looped, mut gain_db, mut name, mut rt) = (false, 0.0f32, "play".to_string(), true);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--loop" => looped = true,
            "--gain" => gain_db = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0),
            "--name" => name = it.next().cloned().unwrap_or(name),
            "--no-rt" => rt = false,
            _ => pos.push(a.clone()),
        }
    }
    if pos.len() != 2 {
        eprintln!("uso: play SERVIDOR FICHERO.wav [--loop] [--gain DB] [--name NOMBRE] [--no-rt]");
        std::process::exit(64);
    }
    let wav = Wav::open(Path::new(&pos[1])).unwrap_or_else(|e| { eprintln!("play: {e}"); std::process::exit(1) });
    let mut c = Client::open(Path::new(&pos[0]), &name, &[], &["out_l", "out_r"])
        .unwrap_or_else(|e| { eprintln!("play: {e}"); std::process::exit(1) });
    c.set_realtime(rt);
    let rate = c.format().rate;
    eprintln!("play: {} — {} Hz, {} canal(es), {:?}, {:.1} s{}", pos[1], wav.rate, wav.channels,
              wav.format, wav.seconds(),
              if wav.rate != rate { format!(" (convertido a {rate} Hz)") } else { String::new() });
    c.connect(":out_l", "system:playback_1").expect("connect");
    c.connect(":out_r", "system:playback_2").expect("connect");

    let rs = [Resampler::new(wav.rate, rate), Resampler::new(wav.rate, rate)];
    let mut p = Player { wav, rs, gain: 10f32.powf(gain_db / 20.0), looped, done: false, clipped: 0 };
    let t0 = Instant::now();
    if let Err(e) = c.run(&mut p) {
        eprintln!("play: {e}");
        std::process::exit(1);
    }
    eprintln!("play: fin tras {:.1} s{}", t0.elapsed().as_secs_f64(),
              if p.clipped > 0 { format!(", {} tramas saturadas (prueba --gain -3)", p.clipped) } else { String::new() });
}
