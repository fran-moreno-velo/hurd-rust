//! Reserva y libera memoria física contigua (vm_allocate_contiguous) en bucle, con
//! los mismos tamaños que hda_play, sin tocar ningún dispositivo.  Sirve para ver
//! si la reserva de memoria para DMA, por sí sola, cuelga el sistema cuando el
//! disco está cargado (tar, cp...) y la caché llena la memoria.
//!
//!   contig_stress [--rounds 200 | --seconds S] [--wire] [--keep]
//!
//! --wire: fija antes en RAM la memoria del proceso (como --rt).
//! --keep: no libera nada hasta el final (acumula reservas).
//! Cada 10 rondas escribe por stderr la ronda y el uptime.  Hace falta ser root.

#[cfg(feature = "hurd")]
fn main() -> std::process::ExitCode {
    use hurd_sound::hda::{self, hurd::{ContigMem, Privileged}, stream};
    use std::process::ExitCode;
    use std::time::Instant;

    let (mut rounds, mut wire, mut keep) = (200usize, false, false);
    let mut secs: Option<f64> = None;
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        match k.as_str() {
            "--rounds" => rounds = a.next().and_then(|v| v.parse().ok()).unwrap_or(200),
            "--seconds" => { secs = a.next().and_then(|v| v.parse().ok()); rounds = usize::MAX; }
            "--wire" => wire = true,
            "--keep" => keep = true,
            _ => { eprintln!("opción desconocida: {k}"); return ExitCode::from(64); }
        }
    }
    let up = || std::fs::read_to_string("/proc/uptime").ok()
        .and_then(|s| s.split_whitespace().next().map(str::to_string)).unwrap_or("?".into());
    let p = match Privileged::get() { Ok(p) => p, Err(e) => { eprintln!("{e}"); return ExitCode::from(1); } };
    if wire {
        if let Err(e) = hurd_sound::rt::wire_all(&p) { eprintln!("{e}"); return ExitCode::from(1); }
        eprintln!("memoria fijada en RAM");
    }
    // Los tamaños de hda_play (también el del modo sondeo: 2 x 24000 tramas, ~192 KiB).
    let sizes = [hda::corb::MEM_SIZE, 4096, stream::mem_size(4, 1024), stream::mem_size(6, 512),
                 stream::mem_size(2, 24_000)];
    eprintln!("tamaños: {sizes:?}; inicio (uptime {})", up());
    let mut kept = Vec::new();
    let t0 = Instant::now();
    let mut slowest = 0f64;
    let mut r = 0usize;
    while r < rounds && secs.is_none_or(|s| t0.elapsed().as_secs_f64() < s) {
        r += 1;
        for &s in &sizes {
            let t = Instant::now();
            let m = match ContigMem::new(&p, s) {
                Ok(m) => m,
                Err(e) => { eprintln!("ronda {r}, {s} bytes: {e}"); return ExitCode::from(1); }
            };
            slowest = slowest.max(t.elapsed().as_secs_f64() * 1000.0);
            // Tocar todas las páginas.
            // SAFETY: memoria recién reservada de al menos s bytes.
            unsafe { std::ptr::write_bytes(hurd_sound::hda::stream::DmaMem::vaddr(&m), 0x55, s); }
            if keep { kept.push(m); }
        }
        if r % if secs.is_some() { 1000 } else { 10 } == 0 {
            eprintln!("  ronda {r} (uptime {}; reserva más lenta {slowest:.1} ms)", up());
        }
    }
    eprintln!("fin: {r} rondas en {:.2} s, reserva más lenta {slowest:.1} ms (uptime {})",
              t0.elapsed().as_secs_f64(), up());
    drop(kept);
    ExitCode::SUCCESS
}

#[cfg(not(feature = "hurd"))]
fn main() { eprintln!("contig_stress necesita la feature \"hurd\""); }
