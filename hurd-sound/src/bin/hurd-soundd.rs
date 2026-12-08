//! Servidor de sonido como translator.
//!
//!   settrans -ac /tmp/snd hurd-soundd [--rate 48000] [--period 1024]
//!                                     [--wav /tmp/salida.wav] [--dir /tmp/hurd-sound]
//!
//! Sin --wav descarta el audio (NullBackend).  Con --wav lo graba al ritmo del
//! reloj.  settrans -g /tmp/snd para el motor y cierra el WAV.

use std::path::PathBuf;
use std::process::ExitCode;

use hurd_rs::rawtrans::RawServer;
use hurd_sound::backend::{Backend, NullBackend, Paced, WavBackend};
use hurd_sound::control::SoundServer;
use hurd_sound::engine::Engine;
use hurd_sound::segment::Segment;
use hurd_sound::{server, Format};

const USAGE: &str = "uso: hurd-soundd [--rate HZ] [--period FRAMES] [--wav FICHERO] [--dir DIR]";

struct Opts { fmt: Format, wav: Option<PathBuf>, dir: PathBuf }

fn parse() -> Result<Opts, String> {
    let mut o = Opts { fmt: Format { rate: 48_000, period: 1024 }, wav: None, dir: Segment::dir() };
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        let mut v = || a.next().ok_or_else(|| format!("{k}: falta el valor"));
        match k.as_str() {
            "--rate" => o.fmt.rate = v()?.parse().map_err(|e| format!("--rate: {e}"))?,
            "--period" => o.fmt.period = v()?.parse().map_err(|e| format!("--period: {e}"))?,
            "--wav" => o.wav = Some(v()?.into()),
            "--dir" => o.dir = v()?.into(),
            "--help" | "-?" => return Err(String::new()),
            _ => return Err(format!("opción desconocida: {k}")),
        }
    }
    if o.fmt.rate == 0 || o.fmt.period == 0 {
        return Err("rate y period deben ser > 0".into());
    }
    Ok(o)
}

fn serve<B: Backend + Send + 'static>(backend: B, dir: PathBuf) -> ExitCode {
    let (h, th) = server::spawn(Engine::new(backend));
    let mut srv = RawServer::new(SoundServer::new(h.clone(), dir));
    let kr = srv.run_translator(0, None);
    let _ = h.stop();
    let st = match th.join() {
        Ok(Ok(e)) => e.stats(),
        Ok(Err(e)) => { eprintln!("hurd-soundd: motor: {e}"); return ExitCode::from(1); }
        Err(_) => { eprintln!("hurd-soundd: el motor ha hecho panic"); return ExitCode::from(1); }
    };
    eprintln!("hurd-soundd: {} ciclos, {} xruns, {} clientes quitados (kr {kr:#x})",
              st.cycles, st.missed, st.removed);
    if kr == 0 { ExitCode::SUCCESS } else { ExitCode::from(2) }
}

fn main() -> ExitCode {
    let o = match parse() {
        Ok(o) => o,
        Err(e) => {
            if !e.is_empty() { eprintln!("hurd-soundd: {e}"); }
            eprintln!("{USAGE}");
            return ExitCode::from(64);
        }
    };
    match &o.wav {
        Some(p) => match WavBackend::create(p, o.fmt, 2) {
            Ok(w) => serve(Paced::new(w), o.dir),
            Err(e) => { eprintln!("hurd-soundd: {e}"); ExitCode::from(1) }
        },
        None => serve(NullBackend::new(o.fmt, 0, 2), o.dir),
    }
}
