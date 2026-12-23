//===================================================================================//
// hda::corb: órdenes al codec por las colas DMA CORB/RIRB                           //
//===================================================================================//
//
// Es el mecanismo normal del HDA (el que usa Linux).  La interfaz inmediata es
// opcional en la especificación y algunos controladores, o emulaciones, no la
// implementan bien.
//
// Memoria (una página, contigua, < 4 GiB):
//   0x000  CORB: 256 órdenes de 4 bytes
//   0x400  RIRB: 256 respuestas de 8 bytes (respuesta, extendida)
// La respuesta extendida lleva la dirección del codec (bits 3:0) y el bit 4 indica
// respuesta no solicitada (eventos de jack), que aquí se descartan.

use std::sync::atomic::{fence, Ordering};

use super::pci::Mmio;
use super::stream::DmaMem;
use crate::{Error, Result};

pub const CORBLBASE: usize = 0x40;
pub const CORBUBASE: usize = 0x44;
pub const CORBWP: usize = 0x48; // 16
pub const CORBRP: usize = 0x4a; // 16
pub const CORBCTL: usize = 0x4c; // 8
pub const CORBSTS: usize = 0x4d; // 8
pub const CORBSIZE: usize = 0x4e; // 8
pub const RIRBLBASE: usize = 0x50;
pub const RIRBUBASE: usize = 0x54;
pub const RIRBWP: usize = 0x58; // 16
pub const RINTCNT: usize = 0x5a; // 16
pub const RIRBCTL: usize = 0x5c; // 8
pub const RIRBSTS: usize = 0x5d; // 8
pub const RIRBSIZE: usize = 0x5e; // 8

pub const CORBRP_RST: u16 = 1 << 15;
pub const CORBCTL_RUN: u8 = 1 << 1;
pub const RIRBWP_RST: u16 = 1 << 15;
pub const RIRBCTL_DMAEN: u8 = 1 << 1;
pub const RIRBSTS_INTFL: u8 = 1 << 0;
pub const RIRBSTS_OIS: u8 = 1 << 2;
pub const RIRB_EX_UNSOL: u32 = 1 << 4;

pub const MEM_SIZE: usize = 4096;
const RIRB_OFF: usize = 0x400;

pub struct Corb {
    mem: Box<dyn DmaMem + Send>,
    /// Entradas de cada cola (2, 16 o 256 según el controlador).
    entries: u16,
    /// Última respuesta leída de la RIRB.
    rirb_rp: u16,
    /// Respuestas no solicitadas descartadas.
    pub unsolicited: u64,
}

fn wait(mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..100 {
        if f() { return true; }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    f()
}

/// Mayor tamaño admitido (bits 7:4 del registro de tamaño) -> (código, entradas).
fn best_size(cap: u8) -> (u8, u16) {
    if cap & 0x40 != 0 { (2, 256) } else if cap & 0x20 != 0 { (1, 16) } else { (0, 2) }
}

impl Corb {
    /// Programa y arranca CORB y RIRB.
    pub fn start(m: &Mmio, mem: Box<dyn DmaMem + Send>) -> Result<Corb> {
        if mem.len() < MEM_SIZE || mem.paddr() % 128 != 0 || mem.paddr() + MEM_SIZE as u64 > 1 << 32 {
            return Err(Error::Backend("CORB: memoria DMA pequeña, desalineada o > 4 GiB".into()));
        }
        // SAFETY: memoria nuestra de MEM_SIZE bytes.
        unsafe { std::ptr::write_bytes(mem.vaddr(), 0, MEM_SIZE); }
        fence(Ordering::SeqCst);

        // CORB.
        m.w8(CORBCTL, 0);
        if !wait(|| m.r8(CORBCTL) & CORBCTL_RUN == 0) {
            return Err(Error::Backend("CORB: no se detiene".into()));
        }
        m.w32(CORBLBASE, mem.paddr() as u32);
        m.w32(CORBUBASE, (mem.paddr() >> 32) as u32);
        let (code, entries) = best_size(m.r8(CORBSIZE));
        m.w8(CORBSIZE, code);
        m.w16(CORBWP, 0);
        m.w16(CORBRP, CORBRP_RST);
        // Algunos controladores no reflejan el bit; Linux tampoco lo exige.
        wait(|| m.r16(CORBRP) & CORBRP_RST != 0);
        m.w16(CORBRP, 0);
        if !wait(|| m.r16(CORBRP) & CORBRP_RST == 0) {
            return Err(Error::Backend("CORB: el puntero de lectura no sale de reset".into()));
        }

        // RIRB.
        m.w8(RIRBCTL, 0);
        wait(|| m.r8(RIRBCTL) & RIRBCTL_DMAEN == 0);
        let rirb = mem.paddr() + RIRB_OFF as u64;
        m.w32(RIRBLBASE, rirb as u32);
        m.w32(RIRBUBASE, (rirb >> 32) as u32);
        let (rcode, rentries) = best_size(m.r8(RIRBSIZE));
        m.w8(RIRBSIZE, rcode);
        if rentries != entries {
            return Err(Error::Backend(format!("CORB/RIRB de tamaños distintos ({entries}/{rentries})")));
        }
        m.w16(RIRBWP, RIRBWP_RST);
        m.w16(RINTCNT, 1);
        m.w8(RIRBSTS, RIRBSTS_INTFL | RIRBSTS_OIS);

        m.w8(RIRBCTL, RIRBCTL_DMAEN);
        m.w8(CORBCTL, CORBCTL_RUN);
        if !wait(|| m.r8(CORBCTL) & CORBCTL_RUN != 0) {
            return Err(Error::Backend("CORB: no arranca".into()));
        }
        // Tras el reset del puntero de escritura, la RIRB empieza en 0.
        let rirb_rp = m.r16(RIRBWP) & 0xff;
        Ok(Corb { mem, entries, rirb_rp, unsolicited: 0 })
    }

    pub fn entries(&self) -> u16 { self.entries }

    /// Envía una orden y espera su respuesta.
    pub fn command(&mut self, m: &Mmio, cmd: u32) -> Result<u32> {
        let mask = self.entries - 1;
        let wp = (m.r16(CORBWP) & 0xff).wrapping_add(1) & mask;
        // SAFETY: wp < entries <= 256; la CORB ocupa los primeros 1024 bytes.
        unsafe { (self.mem.vaddr() as *mut u32).add(wp as usize).write_volatile(cmd.to_le()); }
        fence(Ordering::SeqCst);
        m.w16(CORBWP, wp);

        let mut tries = 0;
        loop {
            let hw = m.r16(RIRBWP) & 0xff;
            if hw != self.rirb_rp {
                self.rirb_rp = (self.rirb_rp + 1) & mask;
                fence(Ordering::SeqCst);
                // SAFETY: rirb_rp < entries; la RIRB empieza en RIRB_OFF.
                let (res, ex) = unsafe {
                    let e = self.mem.vaddr().add(RIRB_OFF + self.rirb_rp as usize * 8);
                    (u32::from_le((e as *const u32).read_volatile()),
                     u32::from_le((e.add(4) as *const u32).read_volatile()))
                };
                m.w8(RIRBSTS, RIRBSTS_INTFL | RIRBSTS_OIS);
                if ex & RIRB_EX_UNSOL != 0 {
                    self.unsolicited += 1;
                    continue;
                }
                return Ok(res);
            }
            tries += 1;
            if tries < super::SPIN {
                std::hint::spin_loop(); // ver SPIN: no dormir por una respuesta inminente
                continue;
            }
            if tries > super::SPIN + 100 {
                return Err(Error::Backend(format!(
                    "CORB: sin respuesta a {cmd:#010x} (CORBRP {:#06x}, RIRBWP {:#06x})",
                    m.r16(CORBRP), m.r16(RIRBWP))));
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Detiene las dos colas (antes de liberar la memoria).
    pub fn stop(&mut self, m: &Mmio) {
        m.w8(CORBCTL, 0);
        m.w8(RIRBCTL, 0);
        wait(|| m.r8(CORBCTL) & CORBCTL_RUN == 0 && m.r8(RIRBCTL) & RIRBCTL_DMAEN == 0);
    }
}

#[cfg(test)]
mod tests {
    use super::best_size;

    #[test]
    fn sizes() {
        assert_eq!(best_size(0x40), (2, 256));
        assert_eq!(best_size(0x70), (2, 256));
        assert_eq!(best_size(0x20), (1, 16));
        assert_eq!(best_size(0x10), (0, 2));
    }
}
