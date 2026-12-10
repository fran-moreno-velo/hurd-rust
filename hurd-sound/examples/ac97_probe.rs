//! Diagnóstico de un controlador AC'97 (Intel ICH y compatibles), sin sonido o con
//! un tono de prueba.
//!
//!   ac97_probe [--pci DIR] [--force]            identifica controlador y codec
//!   ac97_probe --tone [--seconds 3] [--hz 440]  además reproduce un tono por
//!              [--period 512] [--periods 8]     interrupciones y cuenta retrasos
//!              [--line N] [--no-rt]
//!
//! Hace falta ser root (ioperm, memoria contigua, interrupciones).

#[cfg(feature = "hurd")]
fn main() -> std::process::ExitCode {
    use hurd_sound::ac97::backend::{known_name, Ac97Backend, Ac97Config};
    use hurd_sound::backend::Backend;
    use hurd_sound::hda::pci::{self, PciDev};
    use std::process::ExitCode;

    let mut cfg = Ac97Config { capture: None, ..Ac97Config::default() };
    let (mut tone, mut secs, mut hz) = (false, 3.0f64, 440.0f64);
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        let mut v = || a.next().unwrap_or_else(|| { eprintln!("{k}: falta el valor"); std::process::exit(64) });
        match k.as_str() {
            "--pci" => cfg.pci = Some(v().into()),
            "--force" => cfg.force = true,
            "--tone" => tone = true,
            "--seconds" => secs = v().parse().expect("--seconds"),
            "--hz" => hz = v().parse().expect("--hz"),
            "--period" => cfg.period = v().parse().expect("--period"),
            "--periods" => cfg.periods = v().parse().expect("--periods"),
            "--line" => cfg.line = Some(v().parse().expect("--line")),
            "--no-rt" => cfg.realtime = None,
            _ => { eprintln!("opción desconocida: {k}"); return ExitCode::from(64); }
        }
    }

    // 1. Espacio de configuración, sin tocar el dispositivo.
    let dir = match &cfg.pci { Some(d) => d.clone(), None => match PciDev::find_class(0x04, 0x01) {
        Ok(d) => d,
        Err(e) => { eprintln!("{e}"); return ExitCode::from(1); }
    }};
    let dev = match PciDev::open(&dir) { Ok(d) => d, Err(e) => { eprintln!("{e}"); return ExitCode::from(1); } };
    let r16 = |o| dev.read16(o).unwrap_or(0xffff);
    let r32 = |o| dev.read32(o).unwrap_or(0xffff_ffff);
    let (ven, devid) = (r16(pci::CFG_VENDOR), r16(pci::CFG_DEVICE));
    println!("PCI {}: {ven:04x}:{devid:04x} {}", dir.display(),
             known_name(ven, devid).unwrap_or("(no está en la lista de compatibles)"));
    println!("  orden {:#06x}, subsistema {:04x}:{:04x}, línea IRQ {}", r16(pci::CFG_COMMAND),
             r16(pci::CFG_SUBSYS_VENDOR), r16(pci::CFG_SUBSYS_ID), dev.read8(pci::CFG_INT_LINE).unwrap_or(0xff));
    for n in 0..4u64 {
        let b = r32(pci::CFG_BAR0 + 4 * n);
        let kind = if b == 0 { "vacío" } else if b & 1 != 0 { "E/S" } else { "memoria" };
        println!("  BAR{n} = {b:#010x} ({kind})");
    }
    drop(dev);

    // 2. Reset, codec y canales.
    let mut b = match Ac97Backend::open(cfg.clone()) {
        Ok(b) => b,
        Err(e) => { eprintln!("{e}"); return ExitCode::from(1); }
    };
    let i = b.info().clone();
    let c = i.codec;
    println!("codec: {c:#010x} ({}, revisión {:#04x}); E/S {:#06x}/{:#06x}",
             hurd_sound::ac97::codec_vendor_name(c), c & 0xff, i.nambar, i.nabmbar);
    if !tone { return ExitCode::SUCCESS; }

    // 3. Tono por interrupciones.
    let fmt = b.format();
    let periods = b.config().periods;
    println!("tono: {} tramas x {periods} periodos (latencia {:.1} ms), línea {}", fmt.period,
             (periods - 1) as f64 * fmt.period as f64 * 1000.0 / fmt.rate as f64, b.line());
    if let Err(e) = b.start() { eprintln!("start: {e}"); return ExitCode::from(1); }
    let total = (secs * fmt.rate as f64 / fmt.period as f64) as u64;
    let mut l = vec![0f32; fmt.period as usize];
    let mut phase = 0f64;
    let step = 2.0 * std::f64::consts::PI * hz / fmt.rate as f64;
    let (mut missed, t0) = (0u64, std::time::Instant::now());
    loop {
        let w = match b.wait() { Ok(w) => w, Err(e) => { eprintln!("wait: {e}"); break; } };
        missed += w.missed;
        for x in l.iter_mut() { *x = 0.3 * phase.sin() as f32; phase += step; }
        phase %= 2.0 * std::f64::consts::PI;
        let _ = b.write(&[&l, &l]);
        if w.cycle >= total { break; }
    }
    let el = t0.elapsed().as_secs_f64();
    let _ = b.stop();
    let s = b.stats();
    println!("{total} periodos en {el:.3} s (esperado {:.3} s; ritmo {:.1} Hz efectivos)",
             total as f64 * fmt.period as f64 / fmt.rate as f64,
             total as f64 * fmt.period as f64 / el);
    println!("interrupciones {}, tardías {}, ajenas {}, xruns {missed}, paradas DMA {}, errores FIFO {}",
             s.interrupts, s.late, s.foreign, s.halts, s.fifo_errors);
    ExitCode::SUCCESS
}

#[cfg(not(feature = "hurd"))]
fn main() { eprintln!("ac97_probe necesita la feature \"hurd\""); }
