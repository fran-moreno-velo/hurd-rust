//===================================================================================//
// hda: controlador Intel High Definition Audio en modo usuario                       //
//===================================================================================//
//
// H1 (este fichero): reiniciar el controlador y hablar con los codecs mediante la
// interfaz de órdenes inmediatas (ICOI/ICII/ICIS), que no necesita DMA.  Las colas
// CORB/RIRB y los streams llegan en H3, cuando haya memoria contigua para DMA.
//
// Referencia: Intel High Definition Audio Specification, rev. 1.0a.

pub mod codec;
pub mod corb;
pub mod pci;
pub mod quirks;
pub mod stream;
pub mod tracker;
#[cfg(feature = "hurd")]
pub mod backend;
#[cfg(feature = "hurd")]
pub mod hurd;

use std::time::Duration;

use crate::{Error, Result};
use pci::Mmio;

// Registros globales (offsets en BAR0).
pub const GCAP: usize = 0x00; // 16
pub const VMIN: usize = 0x02; // 8
pub const VMAJ: usize = 0x03; // 8
pub const GCTL: usize = 0x08; // 32
pub const WAKEEN: usize = 0x0c; // 16
pub const STATESTS: usize = 0x0e; // 16
pub const INTCTL: usize = 0x20; // 32
/// Reloj de pared del controlador: contador de 32 bits a 24 MHz (da la vuelta
/// cada ~179 s).  Mide tiempos con mucha más resolución que el reloj del Hurd.
pub const WALCLK: usize = 0x30; // 32
pub const WALCLK_HZ: u32 = 24_000_000;
pub const INTSTS: usize = 0x24; // 32
pub const DPLBASE: usize = 0x70; // 32  buffer de posición (bit 0 = activo)
pub const DPUBASE: usize = 0x74; // 32
pub const CORBCTL: usize = 0x4c; // 8
pub const RIRBCTL: usize = 0x5c; // 8
pub const ICOI: usize = 0x60; // 32  orden inmediata
pub const ICII: usize = 0x64; // 32  respuesta inmediata
pub const ICIS: usize = 0x68; // 16  estado
pub const SD_BASE: usize = 0x80; // descriptores de stream, 0x20 cada uno
pub const SD_SIZE: usize = 0x20;

pub const GCTL_CRST: u32 = 1 << 0;
pub const ICIS_ICB: u16 = 1 << 0; // ocupado
pub const ICIS_IRV: u16 = 1 << 1; // respuesta válida (se borra escribiendo 1)
pub const SD_CTL_RUN: u8 = 1 << 1;

/// Tamaño de la BAR0 del HDA.
pub const MMIO_LEN: usize = 0x4000;

// Parámetros (verbo 0xF00).
pub const PAR_VENDOR_ID: u8 = 0x00;
pub const PAR_REVISION_ID: u8 = 0x02;
pub const PAR_NODE_COUNT: u8 = 0x04;
pub const PAR_FG_TYPE: u8 = 0x05;
pub const PAR_AUDIO_WIDGET_CAP: u8 = 0x09;
pub const PAR_PIN_CAP: u8 = 0x0c;
pub const PAR_CONNLIST_LEN: u8 = 0x0e;

pub const VERB_GET_PARAMETER: u16 = 0xf00;
pub const VERB_GET_CONNECT_SEL: u16 = 0xf01;
pub const VERB_GET_CONNECT_LIST: u16 = 0xf02;
pub const VERB_GET_PIN_CONFIG: u16 = 0xf1c;
pub const VERB_GET_SUBSYSTEM_ID: u16 = 0xf20;

/// Orden con verbo de 12 bits y carga de 8 (la mayoría de "get" y muchos "set").
pub fn verb12(cad: u8, nid: u8, verb: u16, payload: u8) -> u32 {
    assert!(cad < 16 && verb < 0x1000);
    ((cad as u32) << 28) | ((nid as u32) << 20) | ((verb as u32) << 8) | payload as u32
}

/// Orden con verbo de 4 bits y carga de 16 (formato del conversor, amplificadores).
pub fn verb4(cad: u8, nid: u8, verb: u8, payload: u16) -> u32 {
    assert!(cad < 16 && verb < 0x10);
    ((cad as u32) << 28) | ((nid as u32) << 20) | ((verb as u32) << 16) | payload as u32
}

/// GCAP descompuesto.
#[derive(Clone, Copy, Debug)]
pub struct Gcap {
    pub output_streams: u8,
    pub input_streams: u8,
    pub bidir_streams: u8,
    pub sdo_lines: u8,
    pub addr64: bool,
}

impl Gcap {
    pub fn from(v: u16) -> Gcap {
        Gcap {
            output_streams: ((v >> 12) & 0xf) as u8,
            input_streams: ((v >> 8) & 0xf) as u8,
            bidir_streams: ((v >> 3) & 0x1f) as u8,
            sdo_lines: match (v >> 1) & 3 { 0 => 1, 1 => 2, _ => 4 },
            addr64: v & 1 != 0,
        }
    }
    /// Índice del primer descriptor de stream de salida (van tras los de entrada).
    pub fn first_output(&self) -> usize { self.input_streams as usize }
}

/// Espera hasta que `f` sea cierta, en pasos de ~1 ms, como mucho `ms` pasos.
/// En el Hurd cada paso puede durar un tick (~10 ms): los plazos son holgados.
/// Antes de dormir, sondea un rato: una orden al codec tarda unos 40 µs y dormir
/// "1 ms" en el Hurd cuesta un tick entero (~10 ms), demasiado si quien espera es
/// el hilo de tiempo real del motor.
pub(crate) const SPIN: u32 = 5000;

fn wait_until(ms: u32, mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..SPIN {
        if f() { return true; }
        std::hint::spin_loop();
    }
    for _ in 0..ms {
        if f() { return true; }
        std::thread::sleep(Duration::from_millis(1));
    }
    f()
}

pub struct Hda {
    mmio: Mmio,
    /// Si está, las órdenes van por CORB/RIRB; si no, por la interfaz inmediata.
    corb: Option<corb::Corb>,
    /// Buffer de posición del DMA: 8 bytes por descriptor de stream.
    posbuf: Option<Box<dyn stream::DmaMem + Send>>,
    /// Descriptores de stream que cubre el buffer de posición.
    posbuf_streams: usize,
}

impl Hda {
    pub fn new(mmio: Mmio) -> Hda {
        assert!(mmio.len() >= 0x100);
        // Si el proceso muere por una señal, parar streams, colas y buffer de
        // posición antes de que el núcleo reparta su memoria (ver dma_guard).
        let g = mmio.r16(0) as u32;
        let streams = (((g >> 12) & 0xf) + ((g >> 8) & 0xf) + ((g >> 3) & 0x1f)) as usize;
        crate::dma_guard::arm_hda(mmio.as_ptr(), streams.min(30));
        Hda { mmio, corb: None, posbuf: None, posbuf_streams: 0 }
    }

    /// Pasa a enviar las órdenes por CORB/RIRB (después de reset()).
    /// `mem`: corb::MEM_SIZE bytes contiguos, alineados a 128 y por debajo de 4 GiB.
    pub fn enable_corb(&mut self, mem: Box<dyn stream::DmaMem + Send>) -> Result<()> {
        if let Some(mut c) = self.corb.take() { c.stop(&self.mmio); }
        self.corb = Some(corb::Corb::start(&self.mmio, mem)?);
        Ok(())
    }

    /// Activa el buffer de posición del DMA (después de reset()).  `mem`: al menos
    /// 8 bytes por stream, alineado a 128, por debajo de 4 GiB.
    pub fn enable_posbuf(&mut self, mem: Box<dyn stream::DmaMem + Send>) -> Result<()> {
        let g = self.gcap();
        let n = (g.input_streams + g.output_streams + g.bidir_streams) as usize;
        if mem.len() < n * 8 || mem.paddr() % 128 != 0 || mem.paddr() + mem.len() as u64 > 1 << 32 {
            return Err(Error::Backend("buffer de posición: memoria pequeña, desalineada o > 4 GiB".into()));
        }
        // SAFETY: memoria nuestra de al menos n * 8 bytes.
        unsafe { std::ptr::write_bytes(mem.vaddr(), 0, n * 8); }
        self.mmio.w32(DPUBASE, (mem.paddr() >> 32) as u32);
        self.mmio.w32(DPLBASE, mem.paddr() as u32 | 1);
        self.posbuf = Some(mem);
        self.posbuf_streams = n;
        Ok(())
    }

    pub fn disable_posbuf(&mut self) {
        self.mmio.w32(DPLBASE, 0);
        self.posbuf = None;
    }

    /// Posición del descriptor `index` según el buffer de posición (None si no
    /// está activo).
    pub fn posbuf(&self, index: usize) -> Option<u32> {
        let m = self.posbuf.as_ref()?;
        if index >= self.posbuf_streams { return None; }
        // SAFETY: dentro de la memoria del buffer; la escribe el controlador.
        Some(u32::from_le(unsafe { (m.vaddr().add(index * 8) as *const u32).read_volatile() }))
    }

    /// "CORB/RIRB (256)" o "inmediata".
    pub fn transport(&self) -> String {
        match &self.corb {
            Some(c) => format!("CORB/RIRB ({} entradas)", c.entries()),
            None => "inmediata".into(),
        }
    }

    pub fn mmio(&self) -> &Mmio { &self.mmio }
    pub fn gcap(&self) -> Gcap { Gcap::from(self.mmio.r16(GCAP)) }
    pub fn version(&self) -> (u8, u8) { (self.mmio.r8(VMAJ), self.mmio.r8(VMIN)) }
    /// Bit n = hay un codec en la dirección n (válido tras reset()).
    pub fn codecs(&self) -> u16 { self.mmio.r16(STATESTS) }

    /// Para los DMA que pudieran estar en marcha y reinicia el controlador.
    /// Después hay que volver a llamar a enable_corb() si se usaba.
    pub fn reset(&mut self) -> Result<()> {
        if let Some(mut c) = self.corb.take() { c.stop(&self.mmio); }
        if self.posbuf.is_some() { self.disable_posbuf(); }
        let m = &self.mmio;
        let g = self.gcap();
        let nstreams = (g.input_streams + g.output_streams + g.bidir_streams) as usize;
        for i in 0..nstreams {
            let ctl = SD_BASE + i * SD_SIZE;
            m.w8(ctl, m.r8(ctl) & !SD_CTL_RUN);
        }
        m.w8(CORBCTL, m.r8(CORBCTL) & !0x02);
        m.w8(RIRBCTL, m.r8(RIRBCTL) & !0x02);
        m.w32(INTCTL, 0);
        m.w16(STATESTS, 0x7fff); // borra los bits de presencia (W1C)

        // CRST = 0 y esperar a que el controlador lo refleje.
        m.w32(GCTL, m.r32(GCTL) & !GCTL_CRST);
        if !wait_until(100, || m.r32(GCTL) & GCTL_CRST == 0) {
            return Err(Error::Backend("HDA: el controlador no entra en reset".into()));
        }
        std::thread::sleep(Duration::from_millis(1));
        // CRST = 1 y esperar a que salga.
        m.w32(GCTL, m.r32(GCTL) | GCTL_CRST);
        if !wait_until(100, || m.r32(GCTL) & GCTL_CRST != 0) {
            return Err(Error::Backend("HDA: el controlador no sale del reset".into()));
        }
        // Los codecs tienen 521 µs para anunciarse en STATESTS (25 tramas).
        wait_until(10, || m.r16(STATESTS) != 0);
        std::thread::sleep(Duration::from_millis(1));
        Ok(())
    }

    /// Envía una orden al codec y devuelve la respuesta.
    pub fn command(&mut self, cmd: u32) -> Result<u32> {
        match &mut self.corb {
            Some(c) => c.command(&self.mmio, cmd),
            None => self.immediate(cmd),
        }
    }

    /// Orden por la interfaz inmediata, con la traza de ICIS en cada paso (para
    /// diagnosticar controladores o emulaciones que no la implementan bien).
    pub fn immediate_trace(&mut self, cmd: u32) -> (Vec<(&'static str, u16)>, u32) {
        let m = &self.mmio;
        let mut t = vec![("inicio", m.r16(ICIS))];
        m.w16(ICIS, m.r16(ICIS) | ICIS_IRV);
        t.push(("tras borrar IRV", m.r16(ICIS)));
        m.w32(ICOI, cmd);
        t.push(("tras escribir ICOI", m.r16(ICIS)));
        m.w16(ICIS, m.r16(ICIS) | ICIS_ICB);
        t.push(("tras poner ICB", m.r16(ICIS)));
        wait_until(50, || m.r16(ICIS) & ICIS_ICB == 0);
        t.push(("tras esperar", m.r16(ICIS)));
        (t, m.r32(ICII))
    }

    fn immediate(&mut self, cmd: u32) -> Result<u32> {
        let m = &self.mmio;
        if !wait_until(50, || m.r16(ICIS) & ICIS_ICB == 0) {
            return Err(Error::Backend("HDA: interfaz inmediata ocupada".into()));
        }
        m.w16(ICIS, m.r16(ICIS) | ICIS_IRV); // borra una respuesta anterior
        m.w32(ICOI, cmd);
        m.w16(ICIS, m.r16(ICIS) | ICIS_ICB);
        if !wait_until(50, || m.r16(ICIS) & ICIS_IRV != 0) {
            return Err(Error::Backend(format!(
                "HDA: sin respuesta a la orden {cmd:#010x} (¿interfaz inmediata no soportada?)")));
        }
        Ok(m.r32(ICII))
    }

    pub fn param(&mut self, cad: u8, nid: u8, par: u8) -> Result<u32> {
        self.command(verb12(cad, nid, VERB_GET_PARAMETER, par))
    }

    /// (primer nodo, número de nodos) bajo `nid`.
    pub fn subnodes(&mut self, cad: u8, nid: u8) -> Result<(u8, u8)> {
        let v = self.param(cad, nid, PAR_NODE_COUNT)?;
        Ok((((v >> 16) & 0xff) as u8, (v & 0xff) as u8))
    }

    /// Lista de conexiones de un widget (formato corto; el largo no aparece en el
    /// ALC272).
    pub fn connections(&mut self, cad: u8, nid: u8) -> Result<Vec<u8>> {
        let len = self.param(cad, nid, PAR_CONNLIST_LEN)?;
        if len & 0x80 != 0 {
            return Err(Error::Backend(format!("nodo {nid:#04x}: lista de conexiones larga")));
        }
        let n = (len & 0x7f) as u8;
        let mut v = Vec::with_capacity(n as usize);
        let mut i = 0;
        while i < n {
            let r = self.command(verb12(cad, nid, VERB_GET_CONNECT_LIST, i))?;
            for k in 0..4 {
                if i + k < n { v.push(((r >> (8 * k)) & 0xff) as u8); }
            }
            i += 4;
        }
        Ok(v)
    }
}

impl Drop for Hda {
    fn drop(&mut self) {
        // Ningún stream puede seguir en marcha ni con su interrupción activa: si el
        // proceso sale por un error sin pararlo, el DMA seguiría con memoria
        // liberada y, con IOCE, el HDA mantendría la línea de interrupción activa
        // sin nadie que la atienda (tormenta en una línea compartida con el disco).
        self.mmio.w32(INTCTL, 0);
        let g = self.gcap();
        let n = (g.input_streams + g.output_streams + g.bidir_streams) as usize;
        for i in 0..n.min(30) {
            let sd = SD_BASE + i * SD_SIZE;
            self.mmio.w8(sd, 0);
            self.mmio.w8(sd + 3, 0x1c); // SD_STS: borra BCIS, FIFOE, DESE (W1C)
        }
        // El DMA de las colas no puede seguir escribiendo en memoria liberada.
        if let Some(mut c) = self.corb.take() { c.stop(&self.mmio); }
        if self.posbuf.is_some() { self.disable_posbuf(); }
        crate::dma_guard::disarm_hda(self.mmio.as_ptr());
    }
}

/// Nombre del tipo de widget (bits 23:20 de las capacidades).
pub fn widget_type(caps: u32) -> &'static str {
    match (caps >> 20) & 0xf {
        0x0 => "Audio Output",
        0x1 => "Audio Input",
        0x2 => "Audio Mixer",
        0x3 => "Audio Selector",
        0x4 => "Pin Complex",
        0x5 => "Power Widget",
        0x6 => "Volume Knob",
        0x7 => "Beep Generator",
        0xf => "Vendor Defined",
        _ => "Reservado",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verb_encoding() {
        // codec 0, nodo 0, GET_PARAMETER(VENDOR_ID)
        assert_eq!(verb12(0, 0, VERB_GET_PARAMETER, PAR_VENDOR_ID), 0x000f_0000);
        // codec 0, nodo 0x14, SET_PIN_WIDGET_CONTROL(0x40)
        assert_eq!(verb12(0, 0x14, 0x707, 0x40), 0x0147_0740);
        // codec 0, nodo 0x03, SET_AMP_GAIN_MUTE(0xB030)
        assert_eq!(verb4(0, 0x03, 0x3, 0xb030), 0x0033_b030);
    }

    #[test]
    fn gcap_ich7() {
        // ICH7: 4 salidas, 4 entradas, 0 bidireccionales, 1 SDO, 64 bits -> 0x4401
        let g = Gcap::from(0x4401);
        assert_eq!((g.output_streams, g.input_streams, g.bidir_streams), (4, 4, 0));
        assert_eq!(g.first_output(), 4);
        assert!(g.addr64);
    }
}
