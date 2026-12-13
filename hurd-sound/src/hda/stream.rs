//===================================================================================//
// hda::stream: un stream (salida o entrada) con su lista de descriptores (BDL)     //
//===================================================================================//
//
// Memoria (contigua, física por debajo de 4 GiB):
//   [ BDL: n entradas de 16 bytes ][ relleno hasta página ][ n periodos de audio ]
// Cada entrada de la BDL apunta a un periodo y lleva IOC: el controlador avisa (bit
// BCIS y, si está activada, interrupción) al terminar cada periodo.
//
// Muestras: 16 bits con signo, estéreo entrelazado (4 bytes por trama).

use crate::hda::{Hda, SD_BASE, SD_SIZE};
use crate::{Error, Result};

// Offsets dentro del descriptor de stream.
pub const SD_CTL: usize = 0x00; // 8 (+0x02: tag/dir, 8)
pub const SD_CTL2: usize = 0x02;
pub const SD_STS: usize = 0x03; // 8
pub const SD_LPIB: usize = 0x04; // 32
pub const SD_CBL: usize = 0x08; // 32
pub const SD_LVI: usize = 0x0c; // 16
pub const SD_FMT: usize = 0x12; // 16
pub const SD_BDPL: usize = 0x18; // 32
pub const SD_BDPU: usize = 0x1c; // 32

pub const CTL_SRST: u8 = 1 << 0;
pub const CTL_RUN: u8 = 1 << 1;
pub const CTL_IOCE: u8 = 1 << 2;
pub const STS_BCIS: u8 = 1 << 2;
pub const STS_FIFOE: u8 = 1 << 3;
pub const STS_DESE: u8 = 1 << 4;

pub const BDL_ENTRY: usize = 16;
pub const BYTES_PER_FRAME: usize = 4;

/// Memoria para DMA: dirección virtual y física de un bloque contiguo.
pub trait DmaMem {
    fn vaddr(&self) -> *mut u8;
    fn paddr(&self) -> u64;
    fn len(&self) -> usize;
}

/// Bytes de memoria contigua necesarios para `periods` periodos de `frames`.
pub fn mem_size(periods: usize, frames: usize) -> usize {
    audio_offset(periods) + periods * frames * BYTES_PER_FRAME
}

fn audio_offset(periods: usize) -> usize {
    (periods * BDL_ENTRY).div_ceil(4096) * 4096
}

/// Un stream de DMA.  El mismo código sirve para salida y entrada: la dirección la
/// da el descriptor (los de entrada van primero: índices 0..ISS, luego los de
/// salida).
pub struct OutStream<M: DmaMem> {
    mem: M,
    /// Índice del descriptor (0.. en el espacio de todos los streams).
    index: usize,
    tag: u8,
    periods: usize,
    frames: usize,
}

/// Nombre neutro para usarlo con streams de entrada.
pub type HdaStream<M> = OutStream<M>;

impl<M: DmaMem> OutStream<M> {
    /// `index`: descriptor (Gcap::first_output() para la primera salida).
    /// `tag`: número de stream 1..15, el mismo que se programa en los DAC.
    pub fn new(mem: M, index: usize, tag: u8, periods: usize, frames: usize) -> Result<Self> {
        if !(2..=256).contains(&periods) || tag == 0 || tag > 15 {
            return Err(Error::Backend("stream: periodos 2..256 y tag 1..15".into()));
        }
        if (frames * BYTES_PER_FRAME) % 128 != 0 {
            return Err(Error::Backend("stream: el periodo debe ser múltiplo de 32 tramas".into()));
        }
        if mem.len() < mem_size(periods, frames) || mem.paddr() % 128 != 0 {
            return Err(Error::Backend("stream: memoria DMA pequeña o desalineada".into()));
        }
        if mem.paddr() + mem.len() as u64 > 1 << 32 {
            return Err(Error::Backend("stream: memoria DMA por encima de 4 GiB".into()));
        }
        Ok(OutStream { mem, index, tag, periods, frames })
    }

    fn sd(&self) -> usize { SD_BASE + self.index * SD_SIZE }
    /// Desplazamiento de los registros del stream en el MMIO.
    pub fn sd_base(&self) -> usize { self.sd() }
    pub fn periods(&self) -> usize { self.periods }
    pub fn frames(&self) -> usize { self.frames }
    pub fn tag(&self) -> u8 { self.tag }
    pub fn index(&self) -> usize { self.index }

    /// Muestras del periodo `i` (2 por trama), de solo lectura.
    pub fn period(&self, i: usize) -> &[i16] {
        assert!(i < self.periods);
        let off = audio_offset(self.periods) + i * self.frames * BYTES_PER_FRAME;
        // SAFETY: dentro de la memoria DMA (comprobado en new) y alineado a 128.
        unsafe {
            std::slice::from_raw_parts(self.mem.vaddr().add(off) as *const i16, self.frames * 2)
        }
    }

    /// Muestras del periodo `i` (2 por trama).
    pub fn period_mut(&mut self, i: usize) -> &mut [i16] {
        assert!(i < self.periods);
        let off = audio_offset(self.periods) + i * self.frames * BYTES_PER_FRAME;
        // SAFETY: dentro de la memoria DMA (comprobado en new) y alineado a 128.
        unsafe {
            std::slice::from_raw_parts_mut(self.mem.vaddr().add(off) as *mut i16, self.frames * 2)
        }
    }

    /// Reinicia el descriptor, escribe la BDL y programa formato y longitudes.
    pub fn setup(&mut self, h: &Hda, ioc: bool) -> Result<()> {
        let m = h.mmio();
        let sd = self.sd();
        m.w8(sd + SD_CTL, 0);
        wait(|| m.r8(sd + SD_CTL) & CTL_RUN == 0, "parar")?;
        m.w8(sd + SD_CTL, CTL_SRST);
        wait(|| m.r8(sd + SD_CTL) & CTL_SRST != 0, "entrar en reset")?;
        m.w8(sd + SD_CTL, 0);
        wait(|| m.r8(sd + SD_CTL) & CTL_SRST == 0, "salir de reset")?;

        // BDL.
        let audio = self.mem.paddr() + audio_offset(self.periods) as u64;
        let bytes = (self.frames * BYTES_PER_FRAME) as u64;
        for i in 0..self.periods {
            let e = self.mem.vaddr().wrapping_add(i * BDL_ENTRY);
            let addr = audio + i as u64 * bytes;
            // SAFETY: la BDL está al principio de la memoria DMA.
            unsafe {
                (e as *mut u64).write_volatile(addr.to_le());
                (e.add(8) as *mut u32).write_volatile((bytes as u32).to_le());
                (e.add(12) as *mut u32).write_volatile(if ioc { 1 } else { 0 });
            }
        }
        for i in 0..self.periods {
            self.period_mut(i).fill(0);
        }
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);

        m.w32(sd + SD_BDPL, self.mem.paddr() as u32);
        m.w32(sd + SD_BDPU, (self.mem.paddr() >> 32) as u32);
        m.w32(sd + SD_CBL, (bytes as usize * self.periods) as u32);
        m.w16(sd + SD_LVI, (self.periods - 1) as u16);
        m.w16(sd + SD_FMT, super::codec::FMT_48K_16_STEREO);
        // Tag en los bits 7:4 del tercer byte; dirección salida (DIR=0 en el ICH:
        // los descriptores de salida son de salida por construcción).
        m.w8(sd + SD_CTL2, self.tag << 4);
        m.w8(sd + SD_STS, STS_BCIS | STS_FIFOE | STS_DESE); // W1C
        Ok(())
    }

    pub fn start(&mut self, h: &Hda, irq: bool) {
        let m = h.mmio();
        let sd = self.sd();
        if irq {
            // GIE + interrupción de este stream.
            m.w32(super::INTCTL, m.r32(super::INTCTL) | (1 << 31) | (1 << self.index));
        }
        m.w8(sd + SD_CTL, CTL_RUN | if irq { CTL_IOCE } else { 0 });
    }

    pub fn stop(&mut self, h: &Hda) {
        let m = h.mmio();
        let sd = self.sd();
        m.w8(sd + SD_CTL, 0);
        m.w32(super::INTCTL, m.r32(super::INTCTL) & !(1 << self.index));
    }

    /// Posición del DMA en bytes dentro del búfer cíclico.
    pub fn position(&self, h: &Hda) -> u32 { h.mmio().r32(self.sd() + SD_LPIB) }

    /// Lee y borra el estado del stream (BCIS, FIFOE, DESE).
    pub fn take_status(&self, h: &Hda) -> u8 {
        let m = h.mmio();
        let s = m.r8(self.sd() + SD_STS);
        if s & (STS_BCIS | STS_FIFOE | STS_DESE) != 0 {
            m.w8(self.sd() + SD_STS, s & (STS_BCIS | STS_FIFOE | STS_DESE));
        }
        s
    }
}

fn wait(mut f: impl FnMut() -> bool, what: &str) -> Result<()> {
    for _ in 0..100 {
        if f() { return Ok(()); }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    if f() { Ok(()) } else { Err(Error::Backend(format!("stream: no consigue {what}"))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        assert_eq!(audio_offset(2), 4096);
        assert_eq!(audio_offset(256), 4096);
        assert_eq!(audio_offset(257), 8192);
        assert_eq!(mem_size(4, 1024), 4096 + 4 * 4096);
    }
}
