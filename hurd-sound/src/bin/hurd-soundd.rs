//! Servidor de sonido como translator.
//!
//!   settrans -ac /tmp/snd hurd-soundd [--rate 48000] [--period 1024]
//!                                     [--wav /tmp/salida.wav] [--dir /tmp/hurd-sound]
//!   settrans -ac /tmp/snd hurd-soundd --hda [--period 512] [--periods 6]
//!                                     [--no-rt | --pri N] [--pci DIR] [--line N]
//!                                     [--input int|mic|line|none] [--mic-gain DB]
//!                                     [--no-automute] [--position lpib|posbuf]
//!   settrans -ac /tmp/snd hurd-soundd --ac97 [--period 512] [--periods 8]
//!                                     [--no-rt | --pri N] [--pci DIR] [--line N]
//!                                     [--input mic|line|none] [--force]
//!
//! Sin --wav ni --hda descarta el audio (NullBackend).  Con --wav lo graba al ritmo
//! del reloj.  Con --hda suena por la tarjeta Intel HDA, al ritmo de su interrupción
//! (48 kHz; latencia de salida = (periods - 1) periodos; prioridad de tiempo real y
//! memoria fijada en RAM salvo --no-rt).  Con --ac97, igual con un controlador
//! AC'97 compatible con Intel ICH (periods: 2, 4, 8, 16 o 32).  Hace falta ser root.
//! settrans -g /tmp/snd para el motor y cierra el WAV o el dispositivo.

use std::path::PathBuf;
use std::process::ExitCode;

use hurd_rs::rawtrans::RawServer;
use hurd_sound::backend::{Backend, NullBackend, Paced, WavBackend};
use hurd_sound::ac97::backend::{Ac97Backend, Ac97Config};
use hurd_sound::ac97::RecSource;
use hurd_sound::hda::backend::{HdaBackend, HdaConfig};
use hurd_sound::control::SoundServer;
use hurd_sound::engine::Engine;
use hurd_sound::segment::Segment;
use hurd_sound::{server, Format};

const USAGE: &str = "uso: hurd-soundd [--rate HZ] [--period FRAMES] [--wav FICHERO] [--dir DIR]\n\
                     \x20      hurd-soundd --hda [--period FRAMES] [--periods N] [--no-rt | --pri N] \
                     [--pci DIR] [--line N] [--input int|mic|line|none] [--mic-gain DB] [--no-automute] [--position lpib|posbuf] [--dir DIR]\n\
                     \x20      hurd-soundd --ac97 [--period FRAMES] [--periods 2|4|8|16|32] [--no-rt | --pri N] \
                     [--pci DIR] [--line N] [--input mic|line|none] [--force] [--dir DIR]";

struct Opts { fmt: Format, period_set: bool, wav: Option<PathBuf>, dir: PathBuf, hda: Option<HdaConfig>,
             ac97: Option<Ac97Config> }

fn parse() -> Result<Opts, String> {
    let mut o = Opts { fmt: Format { rate: 48_000, period: 1024 }, period_set: false, wav: None,
                       dir: Segment::dir(), hda: None, ac97: None };
    let mut hda = HdaConfig::default();
    let mut use_hda = false;
    let mut use_ac97 = false;
    let mut periods_set = false;
    let mut input: Option<String> = None;
    let mut force = false;
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        let mut v = || a.next().ok_or_else(|| format!("{k}: falta el valor"));
        match k.as_str() {
            "--rate" => o.fmt.rate = v()?.parse().map_err(|e| format!("--rate: {e}"))?,
            "--period" => {
                o.fmt.period = v()?.parse().map_err(|e| format!("--period: {e}"))?;
                o.period_set = true;
            }
            "--hda" => use_hda = true,
            "--ac97" => use_ac97 = true,
            "--force" => force = true,
            "--periods" => {
                hda.periods = v()?.parse().map_err(|e| format!("--periods: {e}"))?;
                periods_set = true;
            }
            "--no-rt" => hda.realtime = None,
            "--pri" => hda.realtime = Some(v()?.parse().map_err(|e| format!("--pri: {e}"))?),
            "--pci" => hda.pci = Some(v()?.into()),
            "--line" => hda.line = Some(v()?.parse().map_err(|e| format!("--line: {e}"))?),
            "--input" => {
                // Se valida al final, según el backend (--hda o --ac97).
                let x = v()?;
                if x == "none" { hda.capture = false; } else { hda.source = hurd_sound::hda::codec::Source::parse(&x); }
                input = Some(x);
            }
            "--no-automute" => hda.automute = false,
            "--position" => hda.position = Some(match v()?.as_str() {
                "lpib" => hurd_sound::hda::quirks::Position::Lpib,
                "posbuf" => hurd_sound::hda::quirks::Position::PosBuf,
                x => return Err(format!("--position: {x}: lpib o posbuf")),
            }),
            "--mic-gain" => hda.capture_gain_db = v()?.parse().map_err(|e| format!("--mic-gain: {e}"))?,
            "--wav" => o.wav = Some(v()?.into()),
            "--dir" => o.dir = v()?.into(),
            "--help" | "-?" => return Err(String::new()),
            _ => return Err(format!("opción desconocida: {k}")),
        }
    }
    if o.fmt.rate == 0 || o.fmt.period == 0 {
        return Err("rate y period deben ser > 0".into());
    }
    if use_hda && use_ac97 { return Err("--hda y --ac97 son incompatibles".into()); }
    if use_ac97 {
        if o.wav.is_some() { return Err("--ac97 y --wav son incompatibles".into()); }
        let mut c = Ac97Config { pci: hda.pci.clone(), line: hda.line, realtime: hda.realtime, force,
                                 ..Ac97Config::default() };
        if o.period_set { c.period = o.fmt.period; }
        if periods_set { c.periods = hda.periods; }
        if !(1..=32767).contains(&c.period) { return Err("con --ac97, --period entre 1 y 32767".into()); }
        if !matches!(c.periods, 2 | 4 | 8 | 16 | 32) {
            return Err("con --ac97, --periods debe ser 2, 4, 8, 16 o 32".into());
        }
        c.capture = match input.as_deref() {
            None | Some("mic") => Some(RecSource::Mic),
            Some("line") => Some(RecSource::Line),
            Some("none") => None,
            Some(x) => return Err(format!("--input: {x}: con --ac97, mic, line o none")),
        };
        o.ac97 = Some(c);
    }
    if use_hda {
        if let Some(x) = input.as_deref() {
            if x != "none" && hda.source.is_none() { return Err(format!("--input: {x}: int, mic, line o none")); }
        }
        if o.wav.is_some() { return Err("--hda y --wav son incompatibles".into()); }
        if o.period_set { hda.period = o.fmt.period; }
        if hda.period % 32 != 0 { return Err("con --hda, --period debe ser múltiplo de 32".into()); }
        if !(2..=256).contains(&hda.periods) { return Err("--periods debe estar entre 2 y 256".into()); }
        o.hda = Some(hda);
    }
    Ok(o)
}

fn serve<B: Backend + Send + 'static>(backend: B, dir: PathBuf, engine_pri: Option<i32>) -> ExitCode {
    let (h, th) = server::spawn(Engine::new(backend));
    let mut srv = RawServer::new(SoundServer::new(h.clone(), dir, engine_pri));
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
    if !o.dir.is_dir() {
        eprintln!("hurd-soundd: no existe el directorio de segmentos {} \
                   (en el Hurd: settrans -c {} /hurd/tmpfs 4M)", o.dir.display(), o.dir.display());
        return ExitCode::from(1);
    }
    if let Some(cfg) = o.ac97.clone() {
        let (period, periods, pri) = (cfg.period, cfg.periods, cfg.realtime);
        return match Ac97Backend::open(cfg) {
            Ok(b) => {
                let i = b.info();
                eprintln!("hurd-soundd: AC'97 {} ({:04x}:{:04x}), E/S {:#06x}/{:#06x}, línea {}, \
                           codec {:#010x} ({}); {period} tramas x {periods} (latencia {:.1} ms)",
                          i.name, i.vendor, i.device, i.nambar, i.nabmbar, b.line(), i.codec,
                          hurd_sound::ac97::codec_vendor_name(i.codec),
                          (periods - 1) as f64 * period as f64 * 1000.0 / 48_000.0);
                let (src, note) = b.line_source();
                eprintln!("hurd-soundd: línea {} según {src}{}", b.line(),
                          note.map(|n| format!(" (ACPI: {n})")).unwrap_or_default());
                eprintln!("hurd-soundd: {}", if b.capture_channels() > 0 { "con captura" } else { "sin captura" });
                serve(b, o.dir, pri)
            }
            Err(e) => { eprintln!("hurd-soundd: {e}"); ExitCode::from(1) }
        };
    }
    if let Some(cfg) = o.hda.clone() {
        let (period, periods, pri) = (cfg.period, cfg.periods, cfg.realtime);
        return match HdaBackend::open(cfg) {
            Ok(b) => {
                eprintln!("hurd-soundd: HDA, línea {}, órdenes por {}, {} rutas; {period} tramas x {periods} \
                           (latencia {:.1} ms)", b.line(), b.transport(), b.paths().len(),
                          (periods - 1) as f64 * period as f64 * 1000.0 / 48_000.0);
                let (src, note) = b.line_source();
                eprintln!("hurd-soundd: línea {} según {src}{}", b.line(),
                          note.map(|n| format!(" (ACPI: {n})")).unwrap_or_default());
                let q = b.quirks();
                eprintln!("hurd-soundd: snoop {:?}, posición {:?}{}", q.snoop, b.position_method(),
                          if b.pci_log().is_empty() { String::new() } else { format!(" ({})", b.pci_log().join("; ")) });
                match b.input_path() {
                    Some(p) => eprintln!("hurd-soundd: captura {:?}, pin {:#04x}, ADC {:#04x}{}",
                                         p.source, p.pin, p.adc(),
                                         if p.mono_left { ", solo canal izquierdo" } else { "" }),
                    None => eprintln!("hurd-soundd: sin captura"),
                }
                serve(b, o.dir, pri)
            }
            Err(e) => { eprintln!("hurd-soundd: {e}"); ExitCode::from(1) }
        };
    }
    match &o.wav {
        Some(p) => match WavBackend::create(p, o.fmt, 2) {
            Ok(w) => serve(Paced::new(w), o.dir, None),
            Err(e) => { eprintln!("hurd-soundd: {e}"); ExitCode::from(1) }
        },
        None => serve(NullBackend::new(o.fmt, 0, 2), o.dir, None),
    }
}
