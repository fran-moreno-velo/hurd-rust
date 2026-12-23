//! H3/H4: tono por el HDA.
//!
//!   sudo ./hda_play [--irq] [--line N] [--seconds S] [--hz F] [--pci DIR]
//!
//! Sin --irq (H3): un búfer de 1 s con un tono que encaja exacto (F entero) se
//! reproduce en bucle; la CPU no interviene.  Prueba DMA, BDL y la ruta del codec.
//!
//! Con --irq (H4): --periods periodos (4) de --frames tramas (1024) con IOC; en cada interrupción se
//! rellena el periodo ya reproducido.  La línea por defecto es la del espacio de
//! configuración PCI (0x3c).  Cuenta interrupciones propias y ajenas (línea
//! compartida) y errores de FIFO.  Mide los huecos entre interrupciones con el
//! reloj de pared del HDA (24 MHz), lo que permite ver retrasos de más de una
//! vuelta del búfer (subejecuciones reales).
//!
//! --pos lpib|posbuf: cómo leer la posición del DMA (por defecto, según el chip).
//! En modo sondeo se imprimen las dos para compararlas.
//!
//! --trace-irq N: con --irq, imprime (en stderr, sin búfer) los registros de las N
//! primeras interrupciones.  Además, siempre: si llegan 200 interrupciones
//! seguidas que no son del stream, se supone una tormenta (el HDA mantiene la
//! línea activa por una causa que no se borra); se apagan sus interrupciones, se
//! vuelcan los registros y se sale, para no dejar sin servicio a los demás
//! dispositivos de la línea (en VirtualBox, el disco SATA).
//!
//! --hold S: con --irq, tras parar el stream sigue S segundos con la línea
//! registrada, atendiendo (y contando) solo interrupciones ajenas.
//! --after S: después de soltar la línea, sigue vivo S segundos más.
//! Sirven para ver si el disco (misma línea) se cuelga mientras compartimos la
//! línea o justo al soltarla; cada fase se marca con la hora en stderr.
//!
//! --rt / --pri N: prioridad de Mach N para el hilo (0 = máxima) y toda la memoria
//! de la tarea fijada en RAM.

use std::f32::consts::TAU;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use hurd_sound::hda::codec::Codec;
use hurd_sound::hda::hurd::{current_priority, make_realtime, ContigMem, Irq, Privileged};
use hurd_sound::hda::pci::{self, PciDev};
use hurd_sound::hda::stream::{self, OutStream, STS_FIFOE};
use hurd_sound::hda::quirks::Position;
use hurd_sound::hda::{self, Hda, INTSTS, WALCLK, WALCLK_HZ};
use hurd_sound::{Error, Result};

const RATE: f32 = 48_000.0;
const TAG: u8 = 1;

struct Opts { irq: bool, line: Option<i32>, seconds: u32, hz: u32, pci: Option<PathBuf>,
              periods: usize, frames: usize, rt: Option<i32>, pos: Option<String>,
              trace: usize, hold: u32, after: u32 }

fn parse() -> Opts {
    let mut o = Opts { irq: false, line: None, seconds: 3, hz: 440, pci: None,
                       periods: 4, frames: 1024, rt: None, pos: None, trace: 0, hold: 0, after: 0 };
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        match k.as_str() {
            "--irq" => o.irq = true,
            "--hold" => o.hold = a.next().and_then(|v| v.parse().ok()).unwrap_or(30),
            "--after" => o.after = a.next().and_then(|v| v.parse().ok()).unwrap_or(30),
            "--trace-irq" => o.trace = a.next().and_then(|v| v.parse().ok()).unwrap_or(20),
            "--line" => o.line = a.next().and_then(|v| v.parse().ok()),
            "--seconds" => o.seconds = a.next().and_then(|v| v.parse().ok()).unwrap_or(3),
            "--hz" => o.hz = a.next().and_then(|v| v.parse().ok()).unwrap_or(440),
            "--pci" => o.pci = a.next().map(PathBuf::from),
            "--periods" => o.periods = a.next().and_then(|v| v.parse().ok()).unwrap_or(4),
            "--frames" => o.frames = a.next().and_then(|v| v.parse().ok()).unwrap_or(1024),
            "--rt" => o.rt = Some(0),
            "--pos" => o.pos = a.next(),
            "--pri" => o.rt = a.next().and_then(|v| v.parse().ok()),
            _ => { eprintln!("uso: hda_play [--irq] [--line N] [--seconds S] [--hz F] [--pci DIR] [--periods N] [--frames F] [--rt | --pri N] [--pos lpib|posbuf] [--trace-irq N] [--hold S] [--after S]"); std::process::exit(64) }
        }
    }
    o
}

struct Sine { phase: f32, step: f32 }
impl Sine {
    fn fill(&mut self, buf: &mut [i16]) {
        for fr in buf.chunks_exact_mut(2) {
            let v = (0.25 * self.phase.sin() * 32767.0) as i16;
            fr[0] = v;
            fr[1] = v;
            self.phase = (self.phase + self.step) % TAU;
        }
    }
}

fn main() {
    if let Err(e) = run(parse()) {
        eprintln!("hda_play: {e}");
        std::process::exit(1);
    }
}

/// Marca de etapa por stderr (sin búfer) con el uptime: si el sistema se cuelga,
/// la última que se ve en la consola dice dónde.
fn stage(what: &str) {
    let up = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
    eprintln!("[{}] {what}", up.split_whitespace().next().unwrap_or("?"));
}

fn run(o: Opts) -> Result<()> {
    stage("inicio");
    let dir = match &o.pci { Some(d) => d.clone(), None => PciDev::find_class(0x04, 0x03)? };
    let dev = PciDev::open(&dir)?;
    stage("PCI abierto");
    let (quirks, log) = hda::quirks::init_pci(&dev)?;
    for l in &log { println!("PCI: {l}"); }
    let (line, src, note) = hda::hurd::resolve_line(o.line, &dev)?;
    println!("línea {line} ({src}{}; config PCI {})", note.map(|n| format!(": {n}")).unwrap_or_default(),
             dev.read8(pci::CFG_INT_LINE)?);

    let mut h = Hda::new(dev.map_region(0, hda::MMIO_LEN)?);
    stage("registros mapeados");
    h.reset()?;
    stage("controlador reiniciado");
    let priv_ = Privileged::get()?;
    // Órdenes por CORB/RIRB: es lo que usa Linux y no depende de la interfaz
    // inmediata, que la emulación de VirtualBox no responde bien.
    h.enable_corb(Box::new(ContigMem::new(&priv_, hda::corb::MEM_SIZE)?))?;
    stage("CORB/RIRB en marcha");
    // Buffer de posición: según el chip, o lo que pida --pos.
    let want_posbuf = match o.pos.as_deref() {
        Some("lpib") => false,
        Some("posbuf") => true,
        _ => quirks.position == Position::PosBuf,
    };
    if want_posbuf {
        h.enable_posbuf(Box::new(ContigMem::new(&priv_, 4096)?))?;
    }
    println!("posición del DMA: {}", if want_posbuf { "buffer de posición" } else { "LPIB" });
    let cad = (0..15u8).find(|c| h.codecs() & (1 << c) != 0)
        .ok_or_else(|| Error::Backend("ningún codec".into()))?;
    let codec = Codec::read(&mut h, cad)?;
    stage("codec leído");
    let paths = codec.output_paths();
    if paths.is_empty() {
        return Err(Error::Backend("no hay rutas de salida".into()));
    }
    for p in &paths {
        let hops: Vec<String> = p.hops.iter().map(|x| format!("{:#04x}", x.nid)).collect();
        println!("ruta: {} {}", hops.join(" -> "), if p.hp { "(auriculares)" } else { "" });
        codec.enable_path(&mut h, p, TAG)?;
    }

    stage("rutas programadas");
    if let Some(pri) = o.rt {
        let before = current_priority()?;
        make_realtime(&priv_, pri)?;
        println!("prioridad (base, actual): {before:?} -> {:?}; memoria fijada en RAM",
                 current_priority()?);
    }
    let gcap = h.gcap();
    let index = gcap.first_output();
    let mut sine = Sine { phase: 0.0, step: TAU * o.hz as f32 / RATE };

    if !o.irq {
        // H3: 2 periodos de 0,5 s; con F entero, 1 s contiene F ciclos exactos.
        let (periods, frames) = (2, 24_000);
        stage(&format!("reservando {} bytes contiguos", stream::mem_size(periods, frames)));
        let mem = ContigMem::new(&priv_, stream::mem_size(periods, frames))?;
        stage("memoria del stream reservada");
        let mut s = OutStream::new(mem, index, TAG, periods, frames)?;
        s.setup(&h, false)?;
        for i in 0..periods { sine.fill(s.period_mut(i)); }
        s.start(&h, false);
        stage("stream en marcha (sondeo)");
        println!("sonando {} s (sondeo)...", o.seconds);
        for k in 0..o.seconds * 4 {
            if k % 4 == 0 { stage(&format!("sondeo, {} s", k / 4)); }
            std::thread::sleep(Duration::from_millis(250));
            let st = s.take_status(&h);
            let pb = h.posbuf(s.index()).map(|p| format!("  POSBUF {p:6}")).unwrap_or_default();
            println!("  LPIB {:6}{pb}  STS {st:#04x}{}", s.position(&h),
                     if st & STS_FIFOE != 0 { "  ¡FIFO!" } else { "" });
        }
        s.stop(&h);
        stage("stream parado");
    } else {
        // H4: el ritmo lo marca la interrupción de fin de periodo.
        let (periods, frames) = (o.periods, o.frames);
        let mem = ContigMem::new(&priv_, stream::mem_size(periods, frames))?;
        let mut s = OutStream::new(mem, index, TAG, periods, frames)?;
        s.setup(&h, true)?;
        for i in 0..periods { sine.fill(s.period_mut(i)); }
        let regs = |h: &Hda, s: &OutStream<ContigMem>| {
            let m = h.mmio();
            format!("INTSTS {:#010x} INTCTL {:#010x} SDSTS {:#04x} SDCTL {:#04x} RIRBSTS {:#04x} \
                     STATESTS {:#06x} LPIB {}",
                    m.r32(INTSTS), m.r32(hda::INTCTL), m.r8(s.sd_base() + stream::SD_STS),
                    m.r8(s.sd_base() + stream::SD_CTL), m.r8(hda::corb::RIRBSTS),
                    m.r16(hda::STATESTS), s.position(h))
        };
        eprintln!("[1] stream {} preparado; registrando la línea {line}...", s.index());
        let irq = Irq::register(&priv_, line)?;
        eprintln!("[2] línea {line} registrada; antes de arrancar: {}", regs(&h, &s));
        println!("IRQ {line} registrada; sonando {} s...", o.seconds);
        let bytes = (frames * stream::BYTES_PER_FRAME) as u32;
        let want = o.seconds as usize * 48_000 / frames;
        let (mut mine, mut foreign, mut fifo, mut timeouts, mut refilled) = (0usize, 0usize, 0usize, 0usize, 0usize);
        let mut done = 0usize; // siguiente periodo por rellenar
        // hist[k]: interrupciones en las que había k periodos terminados sin rellenar.
        // k = 1 es lo normal; k >= 2, el driver llegó tarde; k = periods - 1, al borde
        // de que el DMA reprodujera datos viejos (un salto de vuelta entera no se ve).
        let mut hist = vec![0usize; periods];
        let mut late: Vec<(usize, usize, Duration)> = Vec::new();
        // Con el reloj del HDA: periodos realmente transcurridos sin rellenar (sin
        // la ambigüedad módulo `periods` de LPIB) y hueco máximo entre interrupciones.
        let pticks = frames as u64 * (WALCLK_HZ / 48_000) as u64;
        let mut wc_elapsed = 0u64; // ticks desde el arranque (acumulado, sin vueltas)
        let mut max_gap = 0u64;
        let mut true_hist = vec![0usize; periods + 2]; // el último cubo: >= periods + 1
        let mut underruns = 0usize;
        let mut big: Vec<(f64, f64, u64)> = Vec::new(); // (ms desde inicio, hueco ms, pendientes)
        let mut refilled_total = 0u64;
        let t0 = Instant::now();
        let mut wc_last = h.mmio().r32(WALCLK);
        s.start(&h, true);
        eprintln!("[3] stream en marcha: {}", regs(&h, &s));
        let mut seen = 0usize;
        let mut foreign_run = 0usize;
        // Cola del puerto de interrupciones: lo más llena que se ha visto al recibir.
        let (mut qmax, qlim) = (0u32, irq.queue().map(|q| q.1).unwrap_or(0));
        while refilled < want {
            if !irq.wait(Some(Duration::from_millis(500)))? {
                timeouts += 1;
                if timeouts > 4 { s.stop(&h); return Err(Error::Backend("no llegan interrupciones".into())); }
                continue;
            }
            // Primero lo imprescindible, solo registros: ver si es nuestra, borrar su
            // causa y confirmar.  Hasta el ack la línea —compartida con el disco—
            // sigue deshabilitada, así que aquí no puede haber nada que espere al
            // disco (escribir en un fichero, un fallo de página): sería un
            // interbloqueo (nosotros esperamos al disco, el disco a nuestro ack).
            let q = irq.queue().map(|q| q.0).unwrap_or(0);
            let is = h.mmio().r32(INTSTS);
            let ours = is & (1 << s.index()) != 0;
            let (now, st, pos) = if ours {
                let now = h.mmio().r32(WALCLK);
                let st = s.take_status(&h);
                (now, st, h.posbuf(s.index()).unwrap_or_else(|| s.position(&h)))
            } else { (0, 0, 0) };
            irq.ack()?;
            if q > qmax {
                qmax = q;
                eprintln!("    cola de interrupciones: {} pendientes de {qlim}", q + 1);
            }
            if seen < o.trace {
                eprintln!("  irq {seen}: {}", regs(&h, &s));
            }
            seen += 1;
            if is & (1 << s.index()) == 0 {
                foreign_run += 1;
                if foreign_run >= 200 {
                    eprintln!("¡tormenta!: {foreign_run} interrupciones seguidas sin el stream: {}",
                              regs(&h, &s));
                    h.mmio().w32(hda::INTCTL, 0);
                    s.stop(&h);
                    return Err(Error::Backend("tormenta de interrupciones; HDA silenciado".into()));
                }
            } else {
                foreign_run = 0;
            }
            if ours {
                mine += 1;
                let gap = now.wrapping_sub(wc_last) as u64;
                wc_last = now;
                wc_elapsed += gap;
                max_gap = max_gap.max(gap);
                if st & STS_FIFOE != 0 { fifo += 1; }
                let cur = (pos / bytes) as usize % periods;
                // Periodos terminados en total: el valor ≡ cur (mód periods) más
                // cercano a lo que dice el reloj del HDA.  Así se ven las vueltas
                // completas del búfer que LPIB solo no distingue.
                let approx = wc_elapsed / pticks;
                let p64 = periods as u64;
                let base = approx - approx % p64 + cur as u64;
                let exact = [base.saturating_sub(p64), base, base + p64].into_iter()
                    .min_by_key(|c| c.abs_diff(approx)).unwrap();
                let pend = exact.saturating_sub(refilled_total);
                true_hist[(pend as usize).min(periods + 1)] += 1;
                if pend >= p64 { underruns += 1; }
                if gap > 2 * pticks && big.len() < 10 {
                    big.push((wc_elapsed as f64 * 1000.0 / WALCLK_HZ as f64,
                              gap as f64 * 1000.0 / WALCLK_HZ as f64, pend));
                }
                refilled_total = exact.max(refilled_total);
                let k = (cur + periods - done) % periods;
                hist[k] += 1;
                if k >= 2 && late.len() < 10 { late.push((mine, k, t0.elapsed())); }
                while done != cur {
                    sine.fill(s.period_mut(done));
                    done = (done + 1) % periods;
                    refilled += 1;
                }
            } else {
                foreign += 1;
            }
        }
        let dt = t0.elapsed();
        s.stop(&h);
        // Soltar la línea en cuanto el stream está parado: mientras siga registrada
        // y sin atender, las interrupciones del disco (misma línea) esperan.
        let stamp = || {
            let up = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
            format!("uptime {}", up.split_whitespace().next().unwrap_or("?"))
        };
        eprintln!("[4] stream parado ({}); cola máxima {} de {qlim}", stamp(), qmax + 1);
        if o.hold > 0 {
            let t = Instant::now();
            let mut held = 0usize;
            let mut next = 5u64;
            while t.elapsed() < Duration::from_secs(o.hold as u64) {
                if irq.wait(Some(Duration::from_millis(500)))? {
                    held += 1;
                    irq.ack()?;
                }
                if t.elapsed().as_secs() >= next {
                    eprintln!("    línea retenida {next} s: {held} interrupciones ajenas ({})", stamp());
                    next += 5;
                }
            }
            eprintln!("[4b] fin de la retención: {held} ajenas en {} s", o.hold);
        }
        eprintln!("[5] soltando la línea ({})", stamp());
        drop(irq);
        eprintln!("[6] línea soltada ({})", stamp());
        for k in 0..o.after {
            std::thread::sleep(Duration::from_secs(1));
            if (k + 1) % 5 == 0 { eprintln!("    vivo, {} s después de soltar ({})", k + 1, stamp()); }
        }
        println!("{refilled} periodos en {dt:?} (esperado {:?})",
                 Duration::from_secs_f64(refilled as f64 * frames as f64 / 48_000.0));
        println!("interrupciones: {mine} propias, {foreign} ajenas, {timeouts} plazos vencidos, {fifo} errores de FIFO");
        println!("periodos pendientes por interrupción: {}",
                 hist.iter().enumerate().map(|(k, n)| format!("{k}:{n}")).collect::<Vec<_>>().join("  "));
        for (n, k, t) in &late {
            println!("  tarde: interrupción {n}, {k} periodos pendientes, a los {t:?}");
        }
        let ms = |t: u64| t as f64 * 1000.0 / WALCLK_HZ as f64;
        println!("reloj HDA: periodo {:.2} ms, hueco máximo entre interrupciones {:.2} ms",
                 ms(pticks), ms(max_gap));
        println!("pendientes reales (reloj HDA): {}   subejecuciones: {underruns}",
                 true_hist.iter().enumerate().map(|(k, n)| if k == periods + 1 {
                     format!(">{}:{n}", periods) } else { format!("{k}:{n}") })
                 .collect::<Vec<_>>().join("  "));
        for (t, g, p) in &big {
            println!("  hueco de {g:.1} ms a los {t:.0} ms ({p} periodos pendientes)");
        }
    }

    for p in &paths { codec.disable_dac(&mut h, p.dac())?; }
    Ok(())
}
