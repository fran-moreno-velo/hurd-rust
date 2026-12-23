//===================================================================================//
// hurd-dsp: /dev/dsp compatible con OSS, como cliente de hurd-soundd                //
//===================================================================================//
//
//   settrans -ac /dev/dsp hurd-dsp [--log FICHERO] [--no-rt] [--name dsp] /tmp/snd
//
// Las aplicaciones con salida OSS (sox -t oss, moc con SoundDriver = OSS, mpg123
// -o oss...) abren /dev/dsp, fijan formato, canales y frecuencia con ioctl y
// escriben PCM.  Este translator:
//
//   - atiende io_write y los ioctl de OSS que glibc convierte en RPC (grupo 'p'
//     del soundcard.h del Hurd: id 140000 + orden; mezclador 'r'/'s': 148000 y
//     152000 + orden, con +100 a partir de la orden 100);
//   - convierte el PCM de la aplicación a estéreo en f32 a la frecuencia del
//     servidor en este hilo (el del translator) y lo deja en una cola sin bloqueos;
//   - un segundo hilo es un cliente normal de hurd-soundd que saca de la cola en
//     cada ciclo (silencio si está vacía).  Así varias aplicaciones OSS y clientes
//     nativos suenan a la vez, mezclados por el servidor.
//
// write() se bloquea mientras la cola está llena (como OSS), salvo con O_NONBLOCK.
// El volumen del mezclador (SOUND_MIXER_WRITE_VOLUME/PCM) se aplica en el cliente.
//
// Captura: el cliente también lee system:capture_1/2 y lo deja en una segunda cola;
// read() lo convierte a la frecuencia y el formato de la aplicación (sox -t oss,
// rec...).  read() espera hasta tener datos, salvo con O_NONBLOCK, y devuelve como
// mucho 2048 bytes por llamada (lo que cabe en línea en la respuesta).  Si pasa más
// de medio segundo sin lecturas, lo capturado entretanto se descarta: la siguiente
// lectura empieza con sonido actual, no con lo que se grabó mientras nadie leía.
//
// Limitación: el translator atiende una petición cada vez; mientras un read espera
// datos no atiende escrituras, así que grabar y reproducir a la vez desde la misma
// aplicación no va bien.

#[cfg(feature = "hurd")]
mod dsp {
    use std::collections::VecDeque;
    use std::fs::File;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

        use hurd_sys::gnuhurd::fcntl::O_NONBLOCK;
        use hurd_sys::gnumach::error::{EAGAIN, EINVAL};
        use hurd_sys::gnumach::kern_return::kern_return_t;
    use hurd_sys::gnumach::vm_types::vm_size_t;
        use hurd_sys::gnumach::mig::MIG_BAD_ID;
        use hurd_rs::rawtrans::{
        Bytes, MsgId, Peropen, RawTranslator, Reader, Services, Wire, Writer,
    };
    use hurd_sound::remote::{ClientPorts, RemoteProcess};
    use hurd_sound::resample::{Resampler, TAPS};
    use hurd_sound::ring::{Consumer, Producer};

    const ESPIPE: kern_return_t = 0x4000_001d; // errno 29

    // Ids de los ioctl (salida de tools/oss_ids.c en Debian GNU/Hurd).
    const P: MsgId = 140_000; // grupo 'p' (SNDCTL_DSP_*)
    const R: MsgId = 148_000; // grupo 'r' (mezclador, OSS_GETVERSION)
    const S: MsgId = 152_000; // grupo 's' (mezclador, órdenes 128..255)
    const fn ioc(base: MsgId, cmd: MsgId) -> MsgId { base + if cmd >= 100 { 100 } else { 0 } + cmd }

    const RESET: MsgId = ioc(P, 0);
    const SYNC: MsgId = ioc(P, 1);
    const SPEED: MsgId = ioc(P, 2); // sin argumento: SOUND_PCM_READ_RATE
    const STEREO: MsgId = ioc(P, 3);
    const GETBLKSIZE: MsgId = ioc(P, 4);
    const SETFMT: MsgId = ioc(P, 5);
    const CHANNELS: MsgId = ioc(P, 6); // sin argumento: SOUND_PCM_READ_CHANNELS
    const POST: MsgId = ioc(P, 8);
    const SETFRAGMENT: MsgId = ioc(P, 10);
    const GETFMTS: MsgId = ioc(P, 11);
    const GETOSPACE: MsgId = ioc(P, 12);
    const GETISPACE: MsgId = ioc(P, 13);
    const NONBLOCK: MsgId = ioc(P, 14);
    const GETCAPS: MsgId = ioc(P, 15);
    const TRIGGER: MsgId = ioc(P, 16); // con argumento: SET; sin él: GET
    const GETOPTR: MsgId = ioc(P, 18);
    const GETODELAY: MsgId = ioc(P, 23);
    const GETVERSION: MsgId = ioc(R, 118);
    const MIX_VOLUME: MsgId = ioc(R, 0);
    const MIX_PCM: MsgId = ioc(R, 4);
    const MIX_STEREODEVS: MsgId = ioc(S, 251 - 128);
    const MIX_CAPS: MsgId = ioc(S, 252 - 128);
    const MIX_RECMASK: MsgId = ioc(S, 253 - 128);
    const MIX_DEVMASK: MsgId = ioc(S, 254 - 128);
    const MIX_RECSRC: MsgId = ioc(S, 255 - 128);

    pub const AFMT_U8: i32 = 0x0000_0008;
    pub const AFMT_S16_LE: i32 = 0x0000_0010;
    pub const AFMT_S16_BE: i32 = 0x0000_0020;
    pub const AFMT_S32_LE: i32 = 0x0000_1000;
    const FORMATS: i32 = AFMT_U8 | AFMT_S16_LE | AFMT_S16_BE | AFMT_S32_LE;
    const MASK_VOLUME_PCM: i32 = (1 << 0) | (1 << 4);
    const FRAGSIZE: i32 = 4096;

    /// Lo que comparten el translator y el hilo de audio.
    pub struct Shared {
        pub gain_l: AtomicU32, // bits de f32
        pub gain_r: AtomicU32,
        pub played: AtomicU64, // tramas sacadas de la cola (a la frecuencia del servidor)
        pub underruns: AtomicU64,
        pub flush: AtomicBool,
    }

    impl Shared {
        pub fn new() -> Arc<Shared> {
            Arc::new(Shared { gain_l: AtomicU32::new(1f32.to_bits()), gain_r: AtomicU32::new(1f32.to_bits()),
                              played: AtomicU64::new(0), underruns: AtomicU64::new(0),
                              flush: AtomicBool::new(false) })
        }
    }

    /// Hilo de audio: cliente de hurd-soundd que vacía la cola.
    pub struct Player {
        pub rx: Consumer<[f32; 2]>,
        /// Captura hacia el translator (None si el servidor no captura).
        pub cap: Option<Producer<[f32; 2]>>,
        pub cap_buf: Vec<[f32; 2]>,
        pub sh: Arc<Shared>,
        pub active: bool,
    }

    /// Índices de los puertos en el segmento: primero las entradas.
    pub const IN_L: usize = 0;
    pub const IN_R: usize = 1;
    pub const OUT_L: usize = 2;
    pub const OUT_R: usize = 3;

    impl RemoteProcess for Player {
        fn process(&mut self, p: &mut ClientPorts<'_>) {
            if self.sh.flush.swap(false, Ordering::AcqRel) {
                while self.rx.pop().is_some() {}
            }
            let gl = f32::from_bits(self.sh.gain_l.load(Ordering::Relaxed));
            let gr = f32::from_bits(self.sh.gain_r.load(Ordering::Relaxed));
            if let Some(cap) = self.cap.as_mut() {
                self.cap_buf.clear();
                let (l, r) = (p.input(IN_L), p.input(IN_R));
                self.cap_buf.extend(l.iter().zip(r).map(|(&a, &b)| [a, b]));
                // Si nadie lee, la cola se llena y lo nuevo se pierde: es lo previsto.
                cap.push(&self.cap_buf);
            }
            let n = p.output(OUT_L).len();
            let mut got = 0;
            for i in 0..n {
                let f = self.rx.pop();
                if f.is_some() { got += 1; }
                let [l, r] = f.unwrap_or_default();
                p.output(OUT_L)[i] = l * gl;
                p.output(OUT_R)[i] = r * gr;
            }
            // Hueco a mitad de sonar (no cuando simplemente no hay nadie escribiendo).
            if got > 0 && got < n { self.sh.underruns.fetch_add(1, Ordering::Relaxed); }
            if got == 0 && self.active { self.sh.underruns.fetch_add(1, Ordering::Relaxed); }
            self.active = got == n;
            self.sh.played.fetch_add(got as u64, Ordering::Relaxed);
        }
    }

    /// PCM de la aplicación -> estéreo f32 a la frecuencia del servidor.
    struct Conv {
        rs: [Resampler; 2],
        hist: VecDeque<[f32; 2]>,
        base: isize,
        out: Vec<[f32; 2]>,
    }

    impl Conv {
        fn new(in_rate: u32, out_rate: u32) -> Conv {
            Conv { rs: [Resampler::new(in_rate, out_rate), Resampler::new(in_rate, out_rate)],
                   hist: VecDeque::new(), base: 0, out: Vec::new() }
        }

        fn feed(&mut self, f: [f32; 2]) {
            self.hist.push_back(f);
            loop {
                let (lo, hi) = self.rs[0].window();
                if hi >= self.base + self.hist.len() as isize { break; }
                while self.base < lo && !self.hist.is_empty() {
                    self.hist.pop_front();
                    self.base += 1;
                }
                let (h, b) = (&self.hist, self.base);
                let get = |ch: usize| move |k: isize| {
                    if k < b { 0.0 } else { h.get((k - b) as usize).map_or(0.0, |f| f[ch]) }
                };
                let l = self.rs[0].next(get(0));
                let r = self.rs[1].next(get(1));
                self.out.push([l, r]);
            }
        }

        /// Empuja lo que queda en la ventana del conversor (fin de una pieza).
        fn drain(&mut self) {
            for _ in 0..TAPS * 4 { self.feed([0.0; 2]); }
        }

        /// Tramas de entrada retenidas en la ventana.
        fn held(&self) -> usize { self.hist.len() }
    }

    pub struct Dsp {
        pub server_rate: u32,
        pub tx: Producer<[f32; 2]>,
        pub sh: Arc<Shared>,
        pub log: Option<File>,
        fmt: i32,
        channels: usize,
        rate: u32,
        conv: Conv,
        carry: Vec<u8>,
        nonblock: bool,
        trigger: i32,
        vol: i32,
        pcm: i32,
        written: u64, // bytes aceptados en total
        t0: Instant,
        // Captura.
        cap_rx: Consumer<[f32; 2]>,
        cap: Conv,
        cap_pos: usize, // tramas ya entregadas de cap.out
        last_read: Option<Instant>,
    }

    impl Dsp {
        pub fn new(server_rate: u32, tx: Producer<[f32; 2]>, cap_rx: Consumer<[f32; 2]>,
                   sh: Arc<Shared>, log: Option<File>) -> Dsp {
            Dsp { server_rate, tx, sh, log, fmt: AFMT_U8, channels: 1, rate: 8000,
                  conv: Conv::new(8000, server_rate), carry: Vec::new(), nonblock: false,
                  trigger: 3, vol: 0x6464, pcm: 0x6464, written: 0, t0: Instant::now(),
                  cap_rx, cap: Conv::new(server_rate, 8000), cap_pos: 0, last_read: None }
        }

        /// Captura: descarta lo pendiente y reinicia el conversor.
        fn cap_reset(&mut self) {
            while self.cap_rx.pop().is_some() {}
            self.cap = Conv::new(self.server_rate, self.rate);
            self.cap_pos = 0;
        }

        /// Pasa lo capturado por el conversor; devuelve tramas listas (a la frecuencia
        /// de la aplicación).
        fn cap_pull(&mut self) -> usize {
            if self.cap_pos > 0 && self.cap_pos == self.cap.out.len() {
                self.cap.out.clear();
                self.cap_pos = 0;
            }
            while let Some(f) = self.cap_rx.pop() {
                self.cap.feed(f);
                if self.cap.out.len() - self.cap_pos >= 8192 { break; }
            }
            self.cap.out.len() - self.cap_pos
        }

        /// Codifica una trama estéreo al formato de la aplicación.
        fn encode_frame(&self, [l, r]: [f32; 2], out: &mut Vec<u8>) {
            let mut one = |x: f32| {
                let x = x.clamp(-1.0, 1.0);
                match self.fmt {
                    AFMT_U8 => out.push(((x * 127.0) + 128.0) as u8),
                    AFMT_S16_BE => out.extend_from_slice(&((x * 32767.0) as i16).to_be_bytes()),
                    AFMT_S32_LE => out.extend_from_slice(&((x as f64 * 2147483647.0) as i32).to_le_bytes()),
                    _ => out.extend_from_slice(&((x * 32767.0) as i16).to_le_bytes()),
                }
            };
            if self.channels >= 2 { one(l); one(r); } else { one(0.5 * (l + r)); }
        }

        fn say(&mut self, s: &str) {
            if let Some(f) = self.log.as_mut() {
                let _ = writeln!(f, "[{:8.3}] {s}", self.t0.elapsed().as_secs_f64());
                let _ = f.flush();
            }
        }

        fn bytes_per_frame(&self) -> usize {
            self.channels * match self.fmt { AFMT_U8 => 1, AFMT_S32_LE => 4, _ => 2 }
        }

        /// Tramas de la app <-> del servidor.
        fn app_bytes(&self, server_frames: u64) -> u64 {
            server_frames * self.rate as u64 / self.server_rate as u64 * self.bytes_per_frame() as u64
        }

        /// Formato nuevo: lo pendiente se descarta (como un RESET).
        fn reconfigure(&mut self) {
            self.conv = Conv::new(self.rate, self.server_rate);
            self.carry.clear();
            self.cap_reset();
        }

        fn update_gain(&mut self) {
            let g = |pct: i32| { let x = (pct.clamp(0, 100) as f32) / 100.0; x * x };
            let (v, p) = (self.vol, self.pcm);
            self.sh.gain_l.store((g(v & 0xff) * g(p & 0xff)).to_bits(), Ordering::Relaxed);
            self.sh.gain_r.store((g((v >> 8) & 0xff) * g((p >> 8) & 0xff)).to_bits(), Ordering::Relaxed);
        }

        /// Mete en la cola lo convertido; bloquea si no cabe.
        fn push_out(&mut self) {
            let mut off = 0;
            while off < self.conv.out.len() {
                off += self.tx.push(&self.conv.out[off..]);
                if off < self.conv.out.len() { std::thread::sleep(Duration::from_millis(5)); }
            }
            self.conv.out.clear();
        }

        fn s_io_write(&mut self, po: &Peropen, data: Bytes, _offset: i64) -> Result<vm_size_t, kern_return_t> {
            if !po.can_write() { return Err(hurd_sys::gnumach::error::EBADF); }
            let bpf = self.bytes_per_frame();
            if self.nonblock {
                // Sin bloquear: solo si cabe (estimado a la frecuencia del servidor).
                let frames = (self.carry.len() + data.0.len()) / bpf;
                let need = frames as u64 * self.server_rate as u64 / self.rate as u64 + 2;
                if (self.tx.free() as u64) < need { return Err(EAGAIN); }
            }
            let mut buf = std::mem::take(&mut self.carry);
            buf.extend_from_slice(&data.0);
            let whole = buf.len() / bpf * bpf;
            let (fmt, ch) = (self.fmt, self.channels);
            for fr in buf[..whole].chunks_exact(bpf) {
                let s = |c: usize| -> f32 {
                    match fmt {
                        AFMT_U8 => (fr[c] as f32 - 128.0) / 128.0,
                        AFMT_S16_BE => i16::from_be_bytes([fr[2 * c], fr[2 * c + 1]]) as f32 / 32768.0,
                        AFMT_S32_LE => i32::from_le_bytes(fr[4 * c..4 * c + 4].try_into().unwrap()) as f32
                                       / 2147483648.0,
                        _ => i16::from_le_bytes([fr[2 * c], fr[2 * c + 1]]) as f32 / 32768.0,
                    }
                };
                let l = s(0);
                self.conv.feed([l, if ch >= 2 { s(1) } else { l }]);
                if self.conv.out.len() >= 1024 { self.push_out(); }
            }
            self.push_out();
            self.carry = buf[whole..].to_vec();
            self.written += data.0.len() as u64;
            Ok(data.0.len() as vm_size_t)
        }

        fn s_io_read(&mut self, po: &Peropen, _offset: i64, amount: vm_size_t) -> Result<Bytes, kern_return_t> {
            if !po.can_read() { return Err(hurd_sys::gnumach::error::EBADF); }
            // Lo capturado mientras nadie leía es viejo: fuera.
            if self.last_read.is_none_or(|t| t.elapsed() > Duration::from_millis(500)) {
                self.cap_reset();
            }
            let bpf = self.bytes_per_frame();
            // Como mucho 2048 bytes: lo que cabe en línea en la respuesta.
            let want = (amount as usize).min(2048) / bpf;
            if want == 0 { return Ok(Bytes(Vec::new())); }
            let t = Instant::now();
            loop {
                let ready = self.cap_pull();
                if ready >= want { break; }
                if self.nonblock {
                    if ready == 0 { return Err(EAGAIN); }
                    break;
                }
                // Sin captura en el servidor no llegaría nunca nada.
                if t.elapsed() > Duration::from_secs(2) {
                    self.last_read = Some(Instant::now());
                    return Err(hurd_sys::gnumach::error::EIO);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let n = want.min(self.cap.out.len() - self.cap_pos);
            let mut out = Vec::with_capacity(n * bpf);
            for i in 0..n {
                let f = self.cap.out[self.cap_pos + i];
                self.encode_frame(f, &mut out);
            }
            self.cap_pos += n;
            self.last_read = Some(Instant::now());
            Ok(Bytes(out))
        }
        fn s_io_seek(&mut self, _po: &Peropen, _offset: i64, _whence: i32) -> Result<i64, kern_return_t> {
            Err(ESPIPE)
        }
        fn s_io_readable(&mut self, _po: &Peropen) -> Result<vm_size_t, kern_return_t> { Ok(0) }
        fn s_io_set_all_openmodes(&mut self, _po: &Peropen, bits: i32) -> Result<(), kern_return_t> {
            self.nonblock = bits & O_NONBLOCK != 0;
            Ok(())
        }
        fn s_io_get_openmodes(&mut self, po: &Peropen) -> Result<i32, kern_return_t> {
            Ok(po.openmodes | if self.nonblock { O_NONBLOCK } else { 0 })
        }
        fn s_io_set_some_openmodes(&mut self, _po: &Peropen, bits: i32) -> Result<(), kern_return_t> {
            if bits & O_NONBLOCK != 0 { self.nonblock = true; }
            Ok(())
        }
        fn s_io_clear_some_openmodes(&mut self, _po: &Peropen, bits: i32) -> Result<(), kern_return_t> {
            if bits & O_NONBLOCK != 0 { self.nonblock = false; }
            Ok(())
        }

        /// Espera a que suene todo lo escrito.
        fn sync(&mut self) {
            self.conv.drain();
            self.push_out();
            let t = Instant::now();
            while !self.tx_empty() && t.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn tx_empty(&self) -> bool { self.tx.free() == self.tx.capacity() }

        /// Un ioctl de OSS.  `arg`: el entero que envía la aplicación, si envía.
        /// Devuelve los enteros de la respuesta (vacío: sin datos).
        fn ioctl(&mut self, id: MsgId, arg: Option<i32>) -> Result<Vec<i32>, kern_return_t> {
            let queued = (self.tx.capacity() - self.tx.free()) as u64;
            Ok(match (id, arg) {
                (RESET, None) => {
                    self.sh.flush.store(true, Ordering::Release);
                    self.reconfigure();
                    vec![]
                }
                (SYNC, None) => { self.sync(); vec![] }
                (POST, None) => vec![],
                (NONBLOCK, None) => { self.nonblock = true; vec![] }
                (SPEED, Some(r)) => {
                    let r = r.clamp(4000, 192_000) as u32;
                    if r != self.rate { self.rate = r; self.reconfigure(); }
                    vec![self.rate as i32]
                }
                (SPEED, None) => vec![self.rate as i32],
                (STEREO, Some(s)) => {
                    let c = if s != 0 { 2 } else { 1 };
                    if c != self.channels { self.channels = c; self.carry.clear(); }
                    vec![(c == 2) as i32]
                }
                (CHANNELS, Some(c)) => {
                    let c = c.clamp(1, 2) as usize;
                    if c != self.channels { self.channels = c; self.carry.clear(); }
                    vec![c as i32]
                }
                (CHANNELS, None) => vec![self.channels as i32],
                (SETFMT, Some(f)) => {
                    // AFMT_QUERY (0) solo pregunta.
                    if f != 0 && f & FORMATS != 0 && f.count_ones() == 1 && f != self.fmt {
                        self.fmt = f;
                        self.carry.clear();
                    }
                    vec![self.fmt]
                }
                (GETFMTS, None) => vec![FORMATS],
                (GETBLKSIZE, _) => vec![FRAGSIZE],
                (SETFRAGMENT, Some(v)) => vec![v],
                (GETCAPS, None) => vec![0x0000_1000 /* DSP_CAP_TRIGGER */ | 1 /* revisión */],
                (TRIGGER, Some(t)) => { self.trigger = t; vec![] }
                (TRIGGER, None) => vec![self.trigger],
                (GETOSPACE, None) => {
                    let total = self.app_bytes(self.tx.capacity() as u64) as i32;
                    let free = self.app_bytes(self.tx.free() as u64) as i32;
                    vec![free / FRAGSIZE, total / FRAGSIZE, FRAGSIZE, free]
                }
                (GETISPACE, None) => {
                    let ready = (self.cap.out.len() - self.cap_pos) as u64
                        + self.cap_rx.len() as u64 * self.rate as u64 / self.server_rate as u64;
                    let bytes = (ready * self.bytes_per_frame() as u64).min(i32::MAX as u64) as i32;
                    vec![bytes / FRAGSIZE, 16, FRAGSIZE, bytes]
                }
                (GETODELAY, None) => {
                    vec![(self.app_bytes(queued) + (self.conv.held() * self.bytes_per_frame()) as u64) as i32]
                }
                (GETOPTR, None) => {
                    let played = self.app_bytes(self.sh.played.load(Ordering::Relaxed));
                    vec![played as i32, (played / FRAGSIZE as u64) as i32, (played % (FRAGSIZE as u64 * 16)) as i32]
                }
                (GETVERSION, None) => vec![0x03_08_02],
                (MIX_VOLUME, None) => vec![self.vol],
                (MIX_VOLUME, Some(v)) => { self.vol = v & 0xffff; self.update_gain(); vec![self.vol] }
                (MIX_PCM, None) => vec![self.pcm],
                (MIX_PCM, Some(v)) => { self.pcm = v & 0xffff; self.update_gain(); vec![self.pcm] }
                (MIX_DEVMASK, None) | (MIX_STEREODEVS, None) => vec![MASK_VOLUME_PCM],
                (MIX_RECMASK, None) | (MIX_RECSRC, None) | (MIX_CAPS, None) => vec![0],
                (MIX_RECSRC, Some(_)) => vec![0],
                // Otros canales del mezclador: existen y están a tope, sin efecto.
                (m, None) if (R..R + 32).contains(&m) => vec![0x6464],
                (m, Some(v)) if (R..R + 32).contains(&m) => vec![v & 0xffff],
                _ => return Err(MIG_BAD_ID),
            })
        }
    }

    impl RawTranslator for Dsp {
        const BASE_ID: MsgId = 21_000; // subsystem io

        fn services() -> Services<Self> {
            Services::new()
                .add("io_write", Dsp::s_io_write)                       // 21000
                .add("io_read", Dsp::s_io_read)                         // 21001
                .add("io_seek", Dsp::s_io_seek)                         // 21002
                .add("io_readable", Dsp::s_io_readable)                 // 21003
                .add("io_set_all_openmodes", Dsp::s_io_set_all_openmodes) // 21004
                .add("io_get_openmodes", Dsp::s_io_get_openmodes)       // 21005
                .add("io_set_some_openmodes", Dsp::s_io_set_some_openmodes) // 21006
                .add("io_clear_some_openmodes", Dsp::s_io_clear_some_openmodes) // 21007
        }

        fn handles_other(id: MsgId) -> bool {
            (P..P + 200).contains(&id) || (R..R + 300).contains(&id) || (S..S + 300).contains(&id)
        }

        fn other(&mut self, _po: &Peropen, id: MsgId, r: &mut Reader<'_>, w: &mut Writer<'_>)
            -> Result<(), kern_return_t>
        {
            let arg = if r.finish().is_ok() { None } else {
                Some(i32::decode(r).map_err(|e| e.server_code())?)
            };
            let res = self.ioctl(id, arg);
            let msg = format!("ioctl {id} arg {arg:?} -> {res:?}  (formato {:#x}, {} canal(es), {} Hz)",
                              self.fmt, self.channels, self.rate);
            self.say(&msg);
            let vals = res?;
            match vals.len() {
                0 => Ok(()),
                1 => vals[0].encode(w).map_err(|e| e.server_code()),
                3 => [vals[0], vals[1], vals[2]].encode(w).map_err(|e| e.server_code()),
                4 => [vals[0], vals[1], vals[2], vals[3]].encode(w).map_err(|e| e.server_code()),
                _ => Err(EINVAL),
            }
        }
    }
}

#[cfg(feature = "hurd")]
fn main() {
    use std::path::PathBuf;
        use hurd_rs::rawtrans::RawServer;
    use hurd_sound::control::Client;
    use hurd_sound::ring::ring;

    let (mut log, mut rt, mut name, mut server) = (None, true, "dsp".to_string(), None::<PathBuf>);
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        match k.as_str() {
            "--log" => log = a.next(),
            "--no-rt" => rt = false,
            "--name" => name = a.next().unwrap_or(name),
            _ if !k.starts_with('-') => server = Some(k.into()),
            _ => { eprintln!("hurd-dsp: opción desconocida {k}"); std::process::exit(64) }
        }
    }
    let Some(server) = server else {
        eprintln!("uso: settrans -ac /dev/dsp hurd-dsp [--log FICHERO] [--no-rt] [--name N] SERVIDOR");
        std::process::exit(64)
    };
    let log = log.and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());

    // Cliente de hurd-soundd en su hilo; nos manda la frecuencia del servidor.
    let sh = dsp::Shared::new();
    let (rate_tx, rate_rx) = std::sync::mpsc::channel();
    let sh2 = sh.clone();
    let (cons_tx, cons_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut c = match Client::open(&server, &name, &["in_l", "in_r"], &["out_l", "out_r"]) {
            Ok(c) => c,
            Err(e) => { let _ = rate_tx.send(Err(format!("{e}"))); return; }
        };
        c.set_realtime(rt);
        let rate = c.format().rate;
        let _ = rate_tx.send(Ok(rate));
        let Ok((rx, cap)) = cons_rx.recv() else { return };
        let _ = c.connect(":out_l", "system:playback_1");
        let _ = c.connect(":out_r", "system:playback_2");
        // Sin captura en el servidor (--input none) estas conexiones fallan.
        let has_cap = c.connect("system:capture_1", ":in_l").is_ok()
            & c.connect("system:capture_2", ":in_r").is_ok();
        if !has_cap { eprintln!("hurd-dsp: el servidor no captura; read() dará EIO"); }
        let period = c.format().period as usize;
        let mut p = dsp::Player { rx, cap: has_cap.then_some(cap), cap_buf: Vec::with_capacity(period),
                                  sh: sh2, active: false };
        if let Err(e) = c.run(&mut p) { eprintln!("hurd-dsp: {e}"); }
        std::process::exit(1); // sin servidor no hay /dev/dsp
    });
    let rate = match rate_rx.recv() {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => { eprintln!("hurd-dsp: {e}"); std::process::exit(1) }
        Err(_) => std::process::exit(1),
    };
    // Cola de 0,25 s a la frecuencia del servidor: es la latencia máxima de OSS.
    let (tx, rx) = ring::<[f32; 2]>(rate as usize / 4);
    // Captura: medio segundo.
    let (cap_tx, cap_rx) = ring::<[f32; 2]>(rate as usize / 2);
    let _ = cons_tx.send((rx, cap_tx));
    let mut srv = RawServer::new(dsp::Dsp::new(rate, tx, cap_rx, sh, log));
    let kr = srv.run_translator(0, None);
    std::process::exit(if kr == 0 { 0 } else { 1 });
}

#[cfg(not(feature = "hurd"))]
fn main() { eprintln!("hurd-dsp necesita la feature \"hurd\""); }
