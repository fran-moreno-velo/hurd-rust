//! Translator espía para /dev/dsp: registra cada RPC que recibe, para ver qué
//! piden de verdad sox, moc y compañía a un dispositivo OSS en el Hurd.
//!
//!   settrans -ac /tmp/dsp target/release/examples/dsp_spy /tmp/dsp_spy.log
//!   sox musica.wav -t oss /tmp/dsp
//!   cat /tmp/dsp_spy.log
//!
//! - io_write (21000): acepta y descarta los datos (registra cuántos).
//! - Cualquier otro id: registra id, tamaño y argumentos (descriptor y bytes).
//!   Si es un ioctl (id >= 100000) con argumentos, los devuelve tal cual, como si
//!   el dispositivo aceptara el valor pedido (vale para los SNDCTL_DSP_* de
//!   entrada/salida, p. ej. SPEED o CHANNELS); sin argumentos, o si no es un
//!   ioctl, responde MIG_BAD_ID (para un ioctl, glibc lo convierte en ENOTTY).
//!
//! No reproduce nada.  Solo para averiguar el protocolo; se borrará.

#[cfg(feature = "hurd")]
mod spy {
    use std::fs::File;
    use std::io::Write;
    use std::time::Instant;

        use hurd_sys::gnumach::kern_return::kern_return_t;
    use hurd_sys::gnumach::vm_types::vm_size_t;
        use hurd_sys::gnumach::mig::MIG_BAD_ID;
        use hurd_rs::rawtrans::sys::TypeDesc;
        use hurd_rs::rawtrans::{Bytes, MsgId, Peropen, RawTranslator, Reader, Services, Writer};

    pub struct Spy {
        pub log: File,
        pub t0: Instant,
        pub written: u64,
        pub writes: u64,
    }

    impl Spy {
        fn line(&mut self, s: &str) {
            let _ = writeln!(self.log, "[{:8.3}] {s}", self.t0.elapsed().as_secs_f64());
            let _ = self.log.flush();
        }

        fn s_io_write(&mut self, po: &Peropen, data: Bytes, offset: i64) -> Result<vm_size_t, kern_return_t> {
            self.writes += 1;
            self.written += data.0.len() as u64;
            if self.writes <= 3 || self.writes % 500 == 0 {
                let head: Vec<String> = data.0.iter().take(16).map(|b| format!("{b:02x}")).collect();
                let msg = format!("io_write #{} puerto {} offset {offset}: {} bytes (total {}) [{}]",
                                  self.writes, po.port, data.0.len(), self.written, head.join(" "));
                self.line(&msg);
            }
            Ok(data.0.len() as vm_size_t)
        }
    }

    /// Decodifica el id de un ioctl según glibc (sysdeps/mach/hurd/ioctl.c).
    fn ioctl_name(id: MsgId) -> Option<String> {
        if !(100_000..164_000).contains(&id) { return None; }
        let rel = id - 100_000;
        let group = (b'f' + (rel / 4000) as u8) as char;
        let mut cmd = rel % 4000;
        if cmd >= 200 { cmd -= 100; }
        if cmd >= 100 { cmd -= 100; }
        Some(format!("ioctl grupo '{group}' orden {cmd}"))
    }

    impl RawTranslator for Spy {
        const BASE_ID: MsgId = 21_000;

        fn services() -> Services<Self> {
            Services::new().add("io_write", Spy::s_io_write)
        }

        fn handles_other(_id: MsgId) -> bool { true }

        fn other(&mut self, po: &Peropen, id: MsgId, r: &mut Reader<'_>, w: &mut Writer<'_>)
            -> Result<(), kern_return_t>
        {
            let l = r.layout();
            let mut args = Vec::new();
            let mut echo: Vec<(TypeDesc, Vec<u8>)> = Vec::new();
            while let Ok(d) = r.take_desc() {
                let Some(n) = d.data_len(l) else { args.push(format!("{d:?} (?)")); break };
                if !d.inline {
                    let _ = r.take_inline(l.ptr_size);
                    args.push(format!("{d:?} fuera de línea"));
                    continue;
                }
                let Ok(b) = r.take_inline(n) else { args.push(format!("{d:?} truncado")); break };
                let ints: Vec<String> = b.chunks(4).take(8)
                    .map(|c| { let mut x = [0u8; 4]; x[..c.len()].copy_from_slice(c); i32::from_ne_bytes(x).to_string() })
                    .collect();
                args.push(format!("tipo {} x{} de {} bits = [{}]", d.name, d.number, d.size, ints.join(", ")));
                echo.push((d, b.to_vec()));
            }
            let what = ioctl_name(id).unwrap_or_else(|| "no ioctl".into());
            let reply = if ioctl_name(id).is_some() && !echo.is_empty() { "eco" } else { "MIG_BAD_ID" };
            let msg = format!("id {id} ({what}) puerto {} modos {:#x}: {} -> {reply}",
                              po.port, po.openmodes, if args.is_empty() { "sin argumentos".into() } else { args.join("; ") });
            self.line(&msg);
            if reply == "eco" {
                for (d, b) in echo {
                    w.put_arg(d, &b).map_err(|e| e.server_code())?;
                }
                Ok(())
            } else {
                Err(MIG_BAD_ID)
            }
        }
    }
}

#[cfg(feature = "hurd")]
fn main() {
        use hurd_rs::rawtrans::RawServer;
    let path = std::env::args().nth(1).unwrap_or_else(|| "/tmp/dsp_spy.log".into());
    let log = std::fs::OpenOptions::new().create(true).append(true).open(&path)
        .unwrap_or_else(|e| { eprintln!("dsp_spy: {path}: {e}"); std::process::exit(1) });
    let mut s = spy::Spy { log, t0: std::time::Instant::now(), written: 0, writes: 0 };
    use std::io::Write;
    let _ = writeln!(s.log, "--- dsp_spy arrancado ---");
    let mut srv = RawServer::new(s);
    let kr = srv.run_translator(0, None);
    std::process::exit(if kr == 0 { 0 } else { 1 });
}

#[cfg(not(feature = "hurd"))]
fn main() { eprintln!("dsp_spy necesita la feature \"hurd\""); }
