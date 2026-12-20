//! Reproductor de ficheros WAV, o de audio en bruto por una tubería, como cliente
//! de hurd-sound.
//!
//!   play SERVIDOR FICHERO.wav [--loop] [--gain DB] [--name NOMBRE] [--no-rt]
//!   ... | play SERVIDOR - [--rate HZ] [--channels 1|2] [--format s16|s32|f32]
//!                         [--gain DB] [--name NOMBRE] [--no-rt]
//!
//! Con "-" lee PCM en bruto, entrelazado y little-endian, de la entrada estándar
//! (por defecto: s16, 2 canales, la frecuencia del servidor).  Por ejemplo:
//!
//!   sox musica.flac -t raw -r 48000 -c 2 -e signed -b 16 - | play /tmp/snd -
//!
//! Un hilo normal lee la tubería y deja las tramas en una cola sin bloqueos; el
//! hilo de audio solo saca de ella.  Si la tubería no llega a tiempo, ese ciclo
//! suena silencio (se cuenta como "huecos de la entrada").
//!
//! PCM de 8/16/24/32 bits o coma flotante, mono o estéreo (de más canales se usan
//! los dos primeros), a cualquier frecuencia: si no es la del servidor, se convierte
//! (sinc con ventana).  El fichero entero se carga en memoria antes de empezar.

use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use hurd_sound::control::Client;
use hurd_sound::remote::{ClientPorts, RemoteProcess};
use hurd_sound::resample::{Resampler, TAPS};
use hurd_sound::ring::{ring, Consumer, Producer};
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

/// Audio de una tubería: historia de tramas alrededor de la posición del
/// conversor, rellenada desde la cola.
struct Stream {
    rx: Consumer<[f32; 2]>,
    hist: VecDeque<[f32; 2]>,
    base: isize, // índice absoluto de hist[0]
    rs: [Resampler; 2],
    gain: f32,
    eof_at: Option<isize>, // total de tramas recibidas, al ver el fin
    done: bool,
    gaps: u64,
    clipped: u64,
}

impl Stream {
    /// Asegura que la historia llega hasta `hi`.  false = la tubería no ha llegado.
    fn fill_to(&mut self, hi: isize) -> bool {
        while self.base + self.hist.len() as isize <= hi {
            if let Some(f) = self.rx.pop() {
                self.hist.push_back(f);
            } else if self.rx.closed() {
                // Lo último que se escribió antes de cerrar ya es visible.
                if let Some(f) = self.rx.pop() { self.hist.push_back(f); continue; }
                // Fin: lo que falta son ceros (los da get()).
                self.eof_at.get_or_insert(self.base + self.hist.len() as isize);
                return true;
            } else {
                return false;
            }
        }
        true
    }
}

impl RemoteProcess for Stream {
    fn process(&mut self, p: &mut ClientPorts<'_>) {
        let n = p.output(0).len();
        let mut i = 0;
        while i < n && !self.done {
            let (lo, hi) = self.rs[0].window();
            if !self.fill_to(hi) {
                self.gaps += 1;
                break;
            }
            while self.base < lo && !self.hist.is_empty() {
                self.hist.pop_front();
                self.base += 1;
            }
            let (h, b) = (&self.hist, self.base);
            let get = |ch: usize| move |k: isize| {
                if k < b { 0.0 } else { h.get((k - b) as usize).map_or(0.0, |f| f[ch]) }
            };
            let l = self.rs[0].next(get(0)) * self.gain;
            let r = self.rs[1].next(get(1)) * self.gain;
            if l.abs() > 1.0 || r.abs() > 1.0 { self.clipped += 1; }
            p.output(0)[i] = l;
            p.output(1)[i] = r;
            i += 1;
            if let Some(end) = self.eof_at {
                if self.rs[0].position() >= (end + TAPS as isize) as f64 { self.done = true; }
            }
        }
        for k in i..n { p.output(0)[k] = 0.0; p.output(1)[k] = 0.0; }
    }
    fn finished(&self) -> bool { self.done }
}

#[derive(Clone, Copy)]
enum RawFmt { S16, S32, F32 }

/// Hilo lector: entrada estándar -> tramas estéreo en f32 -> cola.
fn reader(mut tx: Producer<[f32; 2]>, channels: usize, fmt: RawFmt) {
    let size = match fmt { RawFmt::S16 => 2, _ => 4 };
    let fbytes = size * channels;
    let mut stdin = std::io::stdin().lock();
    let mut buf = vec![0u8; 16384];
    let mut have = 0usize;
    let mut frames = Vec::with_capacity(buf.len() / fbytes + 1);
    loop {
        let got = match stdin.read(&mut buf[have..]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => { eprintln!("play: entrada: {e}"); break; }
        };
        have += got;
        let whole = have / fbytes * fbytes;
        frames.clear();
        for fr in buf[..whole].chunks_exact(fbytes) {
            let s = |c: usize| {
                let b = &fr[c * size..(c + 1) * size];
                match fmt {
                    RawFmt::S16 => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
                    RawFmt::S32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2147483648.0,
                    RawFmt::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                }
            };
            let l = s(0);
            frames.push([l, if channels >= 2 { s(1) } else { l }]);
        }
        buf.copy_within(whole..have, 0);
        have -= whole;
        let mut off = 0;
        while off < frames.len() {
            off += tx.push(&frames[off..]);
            if off < frames.len() { std::thread::sleep(Duration::from_millis(5)); }
        }
    }
    tx.close();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut pos = Vec::new();
    let (mut looped, mut gain_db, mut name, mut rt) = (false, 0.0f32, "play".to_string(), true);
    let (mut raw_rate, mut channels, mut fmt) = (None::<u32>, 2usize, RawFmt::S16);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--loop" => looped = true,
            "--gain" => gain_db = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0),
            "--name" => name = it.next().cloned().unwrap_or(name),
            "--no-rt" => rt = false,
            "--rate" => raw_rate = it.next().and_then(|v| v.parse().ok()),
            "--channels" => channels = it.next().and_then(|v| v.parse().ok()).unwrap_or(2),
            "--format" => fmt = match it.next().map(String::as_str) {
                Some("s16") => RawFmt::S16, Some("s32") => RawFmt::S32, Some("f32") => RawFmt::F32,
                f => { eprintln!("play: --format {f:?}: s16, s32 o f32"); std::process::exit(64) }
            },
            _ => pos.push(a.clone()),
        }
    }
    if pos.len() != 2 || !(1..=2).contains(&channels) {
        eprintln!("uso: play SERVIDOR FICHERO.wav [--loop] [--gain DB] [--name NOMBRE] [--no-rt]\n\
                   \x20      ... | play SERVIDOR - [--rate HZ] [--channels 1|2] [--format s16|s32|f32] \
                   [--gain DB] [--name NOMBRE] [--no-rt]");
        std::process::exit(64);
    }
    if pos[1] == "-" {
        play_stream(&pos[0], &name, rt, raw_rate, channels, fmt, gain_db);
        return;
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

fn play_stream(server: &str, name: &str, rt: bool, raw_rate: Option<u32>, channels: usize,
               fmt: RawFmt, gain_db: f32) {
    let mut c = Client::open(Path::new(server), name, &[], &["out_l", "out_r"])
        .unwrap_or_else(|e| { eprintln!("play: {e}"); std::process::exit(1) });
    c.set_realtime(rt);
    let rate = c.format().rate;
    let in_rate = raw_rate.unwrap_or(rate);
    // Cola de 2 s; el hilo de audio no espera nunca.
    let (tx, rx) = ring::<[f32; 2]>(in_rate as usize * 2);
    let th = std::thread::spawn(move || reader(tx, channels, fmt));
    // Colchón inicial de 0,25 s (o todo, si la entrada es más corta).
    let t = Instant::now();
    while rx.len() < in_rate as usize / 4 && !rx.closed() && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!("play: entrada estándar — {in_rate} Hz, {channels} canal(es){}",
              if in_rate != rate { format!(" (convertido a {rate} Hz)") } else { String::new() });
    c.connect(":out_l", "system:playback_1").expect("connect");
    c.connect(":out_r", "system:playback_2").expect("connect");
    let rs = [Resampler::new(in_rate, rate), Resampler::new(in_rate, rate)];
    // Historia: la ventana del conversor y algo más; reservada aquí, no en el hilo de audio.
    let hist = VecDeque::with_capacity(TAPS * 8 + 4096);
    let mut p = Stream { rx, hist, base: 0, rs, gain: 10f32.powf(gain_db / 20.0), eof_at: None,
                         done: false, gaps: 0, clipped: 0 };
    let t0 = Instant::now();
    if let Err(e) = c.run(&mut p) {
        eprintln!("play: {e}");
        std::process::exit(1);
    }
    let _ = th.join();
    eprintln!("play: fin tras {:.1} s; huecos de la entrada {}{}", t0.elapsed().as_secs_f64(), p.gaps,
              if p.clipped > 0 { format!(", {} tramas saturadas", p.clipped) } else { String::new() });
}
