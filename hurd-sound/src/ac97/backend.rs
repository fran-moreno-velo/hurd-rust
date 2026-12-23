//===================================================================================//
// ac97::backend: el AC'97 como Backend del motor (feature "hurd")                   //
//===================================================================================//
//
// Mismo esquema que el HDA: la interrupción de fin de descriptor marca el ritmo,
// el motor escribe en el periodo que acaba de sonar y, si llega tarde sin haber
// perdido audio, wait() devuelve un despertar por cada periodo pendiente.
//
// Diferencia: aquí no hay reloj de pared.  Los periodos terminados se cuentan con
// el índice del descriptor en curso (CIV), que da la vuelta cada 32; como LVI va
// siempre uno por detrás de CIV, un retraso de 31 descriptores o más para el DMA
// (DCH) en lugar de dar una vuelta silenciosa: se detecta, se cuenta como xrun y
// se rearranca.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use super::io::PortIo;
use super::{Ac97, Channel, CivCounter, RecSource, CH_PCM_IN, CH_PCM_OUT, SR_BCIS, SR_DCH,
            SR_FIFOE, SR_LVBCI};
use crate::backend::{Backend, Wakeup};
use crate::hda::hurd::{make_realtime, ContigMem, Irq, Privileged};
use crate::hda::pci::{self, PciDev};
use crate::hda::tracker::Tracker;
use crate::{Error, Format, Result};

pub const RATE: u32 = 48_000;

/// Controladores con la disposición de registros de Intel (la de snd_intel8x0
/// salvo SiS 7012 y ALi, que son distintos).
pub const KNOWN: &[(u16, u16, &str)] = &[
    (0x8086, 0x2415, "Intel 82801AA (ICH)"),
    (0x8086, 0x2425, "Intel 82801AB (ICH0)"),
    (0x8086, 0x2445, "Intel 82801BA (ICH2)"),
    (0x8086, 0x2485, "Intel ICH3"),
    (0x8086, 0x24c5, "Intel ICH4"),
    (0x8086, 0x24d5, "Intel ICH5"),
    (0x8086, 0x25a6, "Intel ESB"),
    (0x8086, 0x266e, "Intel ICH6"),
    (0x8086, 0x27de, "Intel ICH7"),
    (0x8086, 0x2698, "Intel ESB2"),
    (0x8086, 0x7195, "Intel 440MX"),
    (0x1022, 0x7445, "AMD 768"),
    (0x1022, 0x746d, "AMD 8111"),
    (0x10de, 0x01b1, "nVidia nForce"),
    (0x10de, 0x006a, "nVidia nForce2"),
    (0x10de, 0x00da, "nVidia nForce3"),
    (0x10de, 0x00ea, "nVidia CK8S"),
    (0x10de, 0x008a, "nVidia CK8"),
    (0x10de, 0x0059, "nVidia CK804"),
    (0x10de, 0x026b, "nVidia MCP51"),
];

pub fn known_name(vendor: u16, device: u16) -> Option<&'static str> {
    KNOWN.iter().find(|(v, d, _)| *v == vendor && *d == device).map(|(_, _, n)| *n)
}

#[derive(Clone, Debug)]
pub struct Ac97Config {
    /// Directorio PCI; None = el primer dispositivo de clase 0x0401.
    pub pci: Option<PathBuf>,
    /// Línea de interrupción; None = la del espacio de configuración (0x3c).
    pub line: Option<i32>,
    /// Tramas por periodo (1 a 32767).
    pub period: u32,
    /// Periodos en el búfer: 2, 4, 8, 16 o 32 (latencia de salida = periods - 1).
    pub periods: usize,
    /// Prioridad de Mach para el hilo del motor (0 = máxima); None = no tocarla.
    pub realtime: Option<i32>,
    /// Captura desde esta fuente; None = sin captura.
    pub capture: Option<RecSource>,
    /// Usar el controlador aunque no esté en la lista KNOWN.
    pub force: bool,
}

impl Default for Ac97Config {
    fn default() -> Self {
        Ac97Config { pci: None, line: None, period: 512, periods: 8, realtime: Some(0),
                     capture: Some(RecSource::Mic), force: false }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Ac97Stats {
    pub interrupts: u64,
    /// Interrupciones con más de un periodo pendiente (recuperadas si no hubo xrun).
    pub late: u64,
    /// Interrupciones de la línea que no eran nuestras (línea compartida).
    pub foreign: u64,
    pub fifo_errors: u64,
    pub capture_fifo_errors: u64,
    /// El DMA de salida se paró por llegar al último descriptor válido.
    pub halts: u64,
}

/// Lo que se averiguó al abrir el controlador.
#[derive(Clone, Debug)]
pub struct Ac97Info {
    pub vendor: u16,
    pub device: u16,
    pub name: &'static str,
    pub nambar: u16,
    pub nabmbar: u16,
    pub codec: u32,
}

pub struct Ac97Backend {
    cfg: Ac97Config,
    priv_: Privileged,
    _dev: PciDev,
    ac: Ac97<PortIo, PortIo>,
    out: Channel<ContigMem>,
    input: Option<Channel<ContigMem>>,
    info: Ac97Info,
    line: i32,
    line_source: crate::hda::hurd::LineSource,
    line_note: Option<String>,
    irq: Option<Irq>,
    tracker: Option<Tracker>,
    civ: CivCounter,
    fill: Option<usize>,
    queue: VecDeque<usize>,
    cycle: u64,
    cur_cycle: u64,
    stats: Ac97Stats,
}

/// Base de un BAR de E/S (bit 0 = 1).
fn io_bar(dev: &PciDev, n: u64) -> Result<u16> {
    let v = dev.read32(pci::CFG_BAR0 + 4 * n)?;
    if v & 1 == 0 || v & !3 == 0 || v > 0xffff {
        return Err(Error::Backend(format!(
            "AC'97: el BAR{n} ({v:#010x}) no es un rango de E/S (¿controlador solo MMIO?)")));
    }
    Ok((v & 0xfffc) as u16)
}

impl Ac97Backend {
    /// Abre el controlador, reinicia el codec y prepara los canales (parados).
    pub fn open(cfg: Ac97Config) -> Result<Ac97Backend> {
        let dir = match &cfg.pci { Some(d) => d.clone(), None => PciDev::find_class(0x04, 0x01)? };
        let dev = PciDev::open(&dir)?;
        let (vendor, device) = (dev.read16(pci::CFG_VENDOR)?, dev.read16(pci::CFG_DEVICE)?);
        let name = match (known_name(vendor, device), cfg.force) {
            (Some(n), _) => n,
            (None, true) => "desconocido (forzado)",
            (None, false) => return Err(Error::Backend(format!(
                "AC'97: {vendor:04x}:{device:04x} no está en la lista de controladores \
                 compatibles con Intel ICH (usa --force para probarlo igualmente)"))),
        };
        // E/S y bus master.
        let cmd = dev.read16(pci::CFG_COMMAND)?;
        if cmd & 0x5 != 0x5 { dev.write16(pci::CFG_COMMAND, cmd | 0x5)?; }
        let (nambar, nabmbar) = (io_bar(&dev, 0)?, io_bar(&dev, 1)?);
        let (line, line_source, line_note) = crate::hda::hurd::resolve_line(cfg.line, &dev)?;

        let priv_ = Privileged::get()?;
        let mut ac = Ac97::new(PortIo::new(nambar, 0x100)?, PortIo::new(nabmbar, 0x40)?);
        crate::dma_guard::arm_ac97(nabmbar);
        ac.cold_reset()?;
        ac.init_codec(cfg.capture)?;
        let codec = ac.codec_vendor()?;

        let size = super::mem_size(cfg.periods, cfg.period as usize);
        let mut out = Channel::new(ContigMem::new(&priv_, size)?, CH_PCM_OUT,
                                   cfg.periods, cfg.period as usize)?;
        out.setup(&ac.bm, true)?;
        let input = match cfg.capture {
            None => None,
            Some(_) => {
                let mut ch = Channel::new(ContigMem::new(&priv_, size)?, CH_PCM_IN,
                                          cfg.periods, cfg.period as usize)?;
                ch.setup(&ac.bm, false)?;
                Some(ch)
            }
        };
        Ok(Ac97Backend {
            info: Ac97Info { vendor, device, name, nambar, nabmbar, codec },
            cfg, priv_, _dev: dev, ac, out, input, line, line_source, line_note, irq: None, tracker: None,
            civ: CivCounter::default(), fill: None, queue: VecDeque::new(), cycle: 0,
            cur_cycle: 0, stats: Ac97Stats::default(),
        })
    }

    pub fn info(&self) -> &Ac97Info { &self.info }
    pub fn line(&self) -> i32 { self.line }
    /// De dónde sale la línea, y por qué no de ACPI si es el caso.
    pub fn line_source(&self) -> (crate::hda::hurd::LineSource, Option<&str>) {
        (self.line_source, self.line_note.as_deref())
    }
    pub fn config(&self) -> &Ac97Config { &self.cfg }
    pub fn stats(&self) -> Ac97Stats { self.stats }
}

impl Backend for Ac97Backend {
    fn format(&self) -> Format { Format { rate: RATE, period: self.cfg.period } }
    fn capture_channels(&self) -> usize { if self.input.is_some() { 2 } else { 0 } }
    fn playback_channels(&self) -> usize { 2 }

    fn start(&mut self) -> Result<()> {
        if let Some(pri) = self.cfg.realtime {
            make_realtime(&self.priv_, pri)?;
        }
        self.irq = Some(Irq::register(&self.priv_, self.line)?);
        self.tracker = Some(Tracker::counting(self.cfg.periods));
        self.civ = CivCounter::new(self.out.civ(&self.ac.bm));
        self.fill = None;
        self.queue.clear();
        self.cycle = 0;
        // La entrada arranca primero: siempre va por delante de la salida.
        if let Some(ch) = &self.input { ch.start(&self.ac.bm, false); }
        self.out.start(&self.ac.bm, true);
        // El DMA ya reproduce silencio: ahora se abre la salida.
        self.ac.mute(false)?;
        Ok(())
    }

    fn wait(&mut self) -> Result<Wakeup> {
        if let Some(idx) = self.queue.pop_front() {
            self.fill = Some(idx);
            self.cur_cycle = self.cycle;
            let w = Wakeup { cycle: self.cycle, missed: 0 };
            self.cycle += 1;
            return Ok(w);
        }
        if self.irq.is_none() {
            return Err(Error::Backend("AC'97: no arrancado".into()));
        }
        let mut timeouts = 0;
        loop {
            if !self.irq.as_ref().unwrap().wait(Some(Duration::from_millis(500)))? {
                timeouts += 1;
                if timeouts >= 2 {
                    return Err(Error::Backend(format!(
                        "AC'97: no llegan interrupciones por la línea {} ({})", self.line,
                        self.irq.as_ref().unwrap().diagnose())));
                }
                continue;
            }
            let bm = &self.ac.bm;
            let sr = self.out.take_status(bm);
            let mut extra = 0;
            if let Some(ch) = &self.input {
                let s = ch.take_status(bm);
                if s & SR_FIFOE != 0 { self.stats.capture_fifo_errors += 1; }
                ch.keep_running(bm);
                if s & SR_DCH != 0 { ch.start(bm, false); }
            }
            let tick = if sr & (SR_BCIS | SR_LVBCI | SR_FIFOE) != 0 || sr & SR_DCH != 0 {
                self.stats.interrupts += 1;
                if sr & SR_FIFOE != 0 { self.stats.fifo_errors += 1; }
                let civ = self.out.civ(bm);
                self.out.keep_running(bm);
                if sr & SR_DCH != 0 {
                    // Retraso de una vuelta de la BDL: el DMA se paró en LVI.
                    self.stats.halts += 1;
                    self.out.start(bm, true);
                    extra = self.cfg.periods as u64;
                }
                let done = self.civ.update(civ) + extra;
                self.tracker.as_mut().unwrap().on_progress(done, civ % self.cfg.periods)
            } else {
                self.stats.foreign += 1;
                None
            };
            self.irq.as_ref().unwrap().ack()?;
            let Some(t) = tick else { continue };

            if t.count > 1 { self.stats.late += 1; }
            for i in 1..t.count {
                self.queue.push_back((t.first + i) % self.cfg.periods);
            }
            self.fill = Some(t.first);
            self.cycle += t.missed;
            self.cur_cycle = self.cycle;
            let w = Wakeup { cycle: self.cycle, missed: t.missed };
            self.cycle += 1;
            return Ok(w);
        }
    }

    fn read(&mut self, capture: &mut [&mut [f32]]) -> Result<()> {
        // Como en el HDA: el ciclo c recibe el periodo de captura c - 1.
        let (Some(ch), true) = (&self.input, self.cur_cycle > 0) else {
            for c in capture.iter_mut() { c.fill(0.0); }
            return Ok(());
        };
        let src = ch.period(((self.cur_cycle - 1) % self.cfg.periods as u64) as usize);
        let k = 1.0 / 32768.0;
        for (n, buf) in capture.iter_mut().enumerate() {
            let off = n.min(1);
            for (o, fr) in buf.iter_mut().zip(src.chunks_exact(2)) {
                *o = fr[off] as f32 * k;
            }
        }
        Ok(())
    }

    fn write(&mut self, playback: &[&[f32]]) -> Result<()> {
        let Some(idx) = self.fill.take() else { return Ok(()) };
        let out = self.out.period_mut(idx);
        let conv = |x: f32| (x.clamp(-1.0, 1.0) * 32767.0) as i16;
        match playback {
            [] => out.fill(0),
            [m] => for (fr, &x) in out.chunks_exact_mut(2).zip(m.iter()) {
                let v = conv(x);
                fr[0] = v;
                fr[1] = v;
            },
            [l, r, ..] => for ((fr, &a), &b) in out.chunks_exact_mut(2).zip(l.iter()).zip(r.iter()) {
                fr[0] = conv(a);
                fr[1] = conv(b);
            },
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        let _ = self.ac.mute(true);
        self.out.stop(&self.ac.bm);
        if let Some(ch) = &self.input { ch.stop(&self.ac.bm); }
        self.irq = None;
        Ok(())
    }
}

impl Drop for Ac97Backend {
    fn drop(&mut self) {
        // El DMA no puede seguir usando memoria que se va a liberar.
        let _ = self.ac.mute(true);
        self.out.stop(&self.ac.bm);
        if let Some(ch) = &self.input { ch.stop(&self.ac.bm); }
        crate::dma_guard::disarm_ac97(self.info.nabmbar);
    }
}
