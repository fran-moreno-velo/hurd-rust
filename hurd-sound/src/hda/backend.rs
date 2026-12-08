//===================================================================================//
// hda::backend: el HDA como Backend del motor (feature "hurd")                      //
//===================================================================================//
//
// El ritmo lo marca la interrupción de fin de periodo del controlador.  En cada
// ciclo el motor escribe en el periodo que se acaba de reproducir, que sonará
// (periods - 1) periodos después: esa es la latencia de salida y también el margen
// frente a los retrasos del sistema.
//
// Si el motor llega tarde pero el DMA aún no ha alcanzado los periodos pendientes,
// wait() devuelve un despertar por cada uno, seguidos: el motor se pone al día sin
// huecos.  Solo un retraso mayor que el búfer pierde audio (xrun).
//
// Reparto entre hilos: open() se ejecuta donde se crea el backend; start() (y por
// tanto la prioridad de tiempo real, que afecta al hilo que llama) se ejecuta en el
// hilo del motor.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use super::codec::{Codec, OutPath};
use super::hurd::{make_realtime, ContigMem, Irq, Privileged};
use super::pci::{self, PciDev};
use super::stream::{self, OutStream, STS_FIFOE};
use super::tracker::Tracker;
use super::{Hda, INTSTS, WALCLK};
use crate::backend::{Backend, Wakeup};
use crate::{Error, Format, Result};

pub const RATE: u32 = 48_000;
const TAG: u8 = 1;

#[derive(Clone, Debug)]
pub struct HdaConfig {
    /// Directorio PCI; None = el primer dispositivo de clase 0x0403.
    pub pci: Option<PathBuf>,
    /// Línea de interrupción; None = la del espacio de configuración (0x3c).
    pub line: Option<i32>,
    /// Tramas por periodo (múltiplo de 32).
    pub period: u32,
    /// Periodos en el búfer (latencia de salida = periods - 1).
    pub periods: usize,
    /// Prioridad de Mach para el hilo del motor (0 = máxima); None = no tocarla.
    pub realtime: Option<i32>,
}

impl Default for HdaConfig {
    fn default() -> Self {
        HdaConfig { pci: None, line: None, period: 512, periods: 6, realtime: Some(0) }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HdaStats {
    pub interrupts: u64,
    /// Interrupciones con más de un periodo pendiente (recuperadas sin pérdida si
    /// no hubo xrun).
    pub late: u64,
    pub foreign: u64,
    pub fifo_errors: u64,
}

pub struct HdaBackend {
    cfg: HdaConfig,
    priv_: Privileged,
    h: Hda,
    _dev: PciDev,
    codec: Codec,
    paths: Vec<OutPath>,
    stream: OutStream<ContigMem>,
    irq: Option<Irq>,
    line: i32,
    tracker: Option<Tracker>,
    /// Periodo donde escribirá el próximo write().
    fill: Option<usize>,
    /// Periodos pendientes de rellenar tras una interrupción con retraso: wait()
    /// los devuelve sin esperar, un ciclo del motor cada uno.
    queue: VecDeque<usize>,
    cycle: u64,
    stats: HdaStats,
}

impl HdaBackend {
    /// Abre y prepara el controlador, el codec y el stream (en silencio, parado).
    pub fn open(cfg: HdaConfig) -> Result<HdaBackend> {
        let dir = match &cfg.pci { Some(d) => d.clone(), None => PciDev::find_class(0x04, 0x03)? };
        let dev = PciDev::open(&dir)?;
        let cmd = dev.read16(pci::CFG_COMMAND)?;
        dev.write16(pci::CFG_COMMAND,
                    (cmd | pci::CMD_MEMORY | pci::CMD_BUS_MASTER) & !pci::CMD_INTX_DISABLE)?;
        if dev.read16(pci::CFG_VENDOR)? == 0x8086 {
            let t = dev.read8(0x44)?;
            dev.write8(0x44, t & !0x07)?; // TCSEL = TC0
        }
        let line = match cfg.line { Some(l) => l, None => dev.read8(pci::CFG_INT_LINE)? as i32 };

        let priv_ = Privileged::get()?;
        let mut h = Hda::new(dev.map_region(0, super::MMIO_LEN)?);
        h.reset()?;
        let codecs = h.codecs();
        let cad = (0..15u8).find(|c| codecs & (1 << c) != 0)
            .ok_or_else(|| Error::Backend("HDA: ningún codec".into()))?;
        // La interfaz inmediata no es fiable en todas partes (VirtualBox): si no
        // responde con un vendor válido, CORB/RIRB.
        let vendor = h.param(cad, 0, super::PAR_VENDOR_ID).unwrap_or(0);
        if vendor == 0 || vendor == 0xffff_ffff {
            h.enable_corb(Box::new(ContigMem::new(&priv_, super::corb::MEM_SIZE)?))?;
        }
        let codec = Codec::read(&mut h, cad)?;
        let paths = codec.output_paths();
        if paths.is_empty() {
            return Err(Error::Backend("HDA: el codec no tiene rutas de salida".into()));
        }
        for p in &paths {
            codec.enable_path(&mut h, p, TAG)?;
        }

        let frames = cfg.period as usize;
        let mem = ContigMem::new(&priv_, stream::mem_size(cfg.periods, frames))?;
        let index = h.gcap().first_output();
        let mut stream = OutStream::new(mem, index, TAG, cfg.periods, frames)?;
        stream.setup(&h, true)?; // con IOC; deja el búfer en silencio

        Ok(HdaBackend {
            cfg, priv_, h, _dev: dev, codec, paths, stream, irq: None, line,
            tracker: None, fill: None, queue: VecDeque::new(), cycle: 0,
            stats: HdaStats::default(),
        })
    }

    pub fn paths(&self) -> &[OutPath] { &self.paths }
    pub fn line(&self) -> i32 { self.line }
    pub fn stats(&self) -> HdaStats { self.stats }
    pub fn transport(&self) -> String { self.h.transport() }
}

impl Backend for HdaBackend {
    fn format(&self) -> Format { Format { rate: RATE, period: self.cfg.period } }
    fn capture_channels(&self) -> usize { 0 }
    fn playback_channels(&self) -> usize { 2 }

    fn start(&mut self) -> Result<()> {
        if let Some(pri) = self.cfg.realtime {
            make_realtime(&self.priv_, pri)?;
        }
        self.irq = Some(Irq::register(&self.priv_, self.line)?);
        let wc = self.h.mmio().r32(WALCLK);
        self.tracker = Some(Tracker::new(self.cfg.periods, self.cfg.period, RATE, wc));
        self.fill = None;
        self.queue.clear();
        self.cycle = 0;
        self.stream.start(&self.h, true);
        Ok(())
    }

    fn wait(&mut self) -> Result<Wakeup> {
        if let Some(idx) = self.queue.pop_front() {
            self.fill = Some(idx);
            let w = Wakeup { cycle: self.cycle, missed: 0 };
            self.cycle += 1;
            return Ok(w);
        }
        let irq = self.irq.as_ref().ok_or_else(|| Error::Backend("HDA: no arrancado".into()))?;
        let bytes = (self.cfg.period as usize * stream::BYTES_PER_FRAME) as u32;
        let mut timeouts = 0;
        loop {
            if !irq.wait(Some(Duration::from_millis(500)))? {
                timeouts += 1;
                if timeouts >= 2 {
                    return Err(Error::Backend(format!(
                        "HDA: no llegan interrupciones por la línea {}", self.line)));
                }
                continue;
            }
            let mine = self.h.mmio().r32(INTSTS) & (1 << self.stream.index()) != 0;
            let tick = if mine {
                self.stats.interrupts += 1;
                if self.stream.take_status(&self.h) & STS_FIFOE != 0 {
                    self.stats.fifo_errors += 1;
                }
                let wc = self.h.mmio().r32(WALCLK);
                let cur = (self.stream.position(&self.h) / bytes) as usize % self.cfg.periods;
                self.tracker.as_mut().unwrap().on_irq(wc, cur)
            } else {
                self.stats.foreign += 1;
                None
            };
            // La línea queda deshabilitada hasta el ack (y puede ser compartida).
            irq.ack()?;
            let Some(t) = tick else { continue };

            if t.count > 1 { self.stats.late += 1; }
            for i in 1..t.count {
                self.queue.push_back((t.first + i) % self.cfg.periods);
            }
            self.fill = Some(t.first);
            self.cycle += t.missed;
            let w = Wakeup { cycle: self.cycle, missed: t.missed };
            self.cycle += 1;
            return Ok(w);
        }
    }

    fn read(&mut self, capture: &mut [&mut [f32]]) -> Result<()> {
        for c in capture.iter_mut() { c.fill(0.0); }
        Ok(())
    }

    fn write(&mut self, playback: &[&[f32]]) -> Result<()> {
        let Some(idx) = self.fill.take() else { return Ok(()) };
        let out = self.stream.period_mut(idx);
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
        self.stream.stop(&self.h);
        self.irq = None;
        for p in &self.paths {
            let _ = self.codec.disable_dac(&mut self.h, p.dac());
        }
        Ok(())
    }
}

impl Drop for HdaBackend {
    fn drop(&mut self) {
        // El DMA no puede seguir leyendo memoria que se va a liberar.
        self.stream.stop(&self.h);
    }
}
