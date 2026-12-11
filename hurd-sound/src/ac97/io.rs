//===================================================================================//
// ac97::io: acceso a los registros (puertos de E/S o memoria)                       //
//===================================================================================//
//
// Los controladores AC'97 de Intel (ICH0 a ICH7) y compatibles exponen sus
// registros como puertos de E/S (BAR0 = mezclador del codec, BAR1 = bus master).
// En el Hurd un proceso root obtiene permiso sobre un rango de puertos con
// ioperm() (glibc) y los usa con las instrucciones in/out.

/// Registros de 8, 16 y 32 bits a partir de una base.
pub trait Io: Send {
    fn r8(&self, off: usize) -> u8;
    fn r16(&self, off: usize) -> u16;
    fn r32(&self, off: usize) -> u32;
    fn w8(&self, off: usize, v: u8);
    fn w16(&self, off: usize, v: u16);
    fn w32(&self, off: usize, v: u32);
}

impl Io for crate::hda::pci::Mmio {
    fn r8(&self, off: usize) -> u8 { crate::hda::pci::Mmio::r8(self, off) }
    fn r16(&self, off: usize) -> u16 { crate::hda::pci::Mmio::r16(self, off) }
    fn r32(&self, off: usize) -> u32 { crate::hda::pci::Mmio::r32(self, off) }
    fn w8(&self, off: usize, v: u8) { crate::hda::pci::Mmio::w8(self, off, v) }
    fn w16(&self, off: usize, v: u16) { crate::hda::pci::Mmio::w16(self, off, v) }
    fn w32(&self, off: usize, v: u32) { crate::hda::pci::Mmio::w32(self, off, v) }
}

unsafe extern "C" {
    fn ioperm(from: std::ffi::c_ulong, num: std::ffi::c_ulong, turn_on: std::ffi::c_int)
        -> std::ffi::c_int;
}

/// Un rango de puertos de E/S con permiso concedido.
pub struct PortIo {
    base: u16,
    len: u16,
}

impl PortIo {
    /// Pide permiso sobre [base, base + len) (hace falta ser root).
    pub fn new(base: u16, len: u16) -> crate::Result<PortIo> {
        // SAFETY: solo cambia el mapa de permisos de E/S de la tarea.
        if unsafe { ioperm(base as _, len as _, 1) } != 0 {
            return Err(crate::Error::Backend(format!(
                "ioperm({base:#06x}, {len}): {} (¿no eres root?)", std::io::Error::last_os_error())));
        }
        Ok(PortIo { base, len })
    }

    pub fn base(&self) -> u16 { self.base }

    fn port(&self, off: usize, size: usize) -> u16 {
        assert!(off + size <= self.len as usize, "puerto fuera de rango: {off:#x}");
        self.base + off as u16
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod asm {
    use core::arch::asm;
    // SAFETY (todas): el llamante tiene permiso sobre el puerto (ioperm).
    pub unsafe fn inb(p: u16) -> u8 { let v: u8; unsafe { asm!("in al, dx", out("al") v, in("dx") p, options(nomem, nostack, preserves_flags)) }; v }
    pub unsafe fn inw(p: u16) -> u16 { let v: u16; unsafe { asm!("in ax, dx", out("ax") v, in("dx") p, options(nomem, nostack, preserves_flags)) }; v }
    pub unsafe fn inl(p: u16) -> u32 { let v: u32; unsafe { asm!("in eax, dx", out("eax") v, in("dx") p, options(nomem, nostack, preserves_flags)) }; v }
    pub unsafe fn outb(p: u16, v: u8) { unsafe { asm!("out dx, al", in("dx") p, in("al") v, options(nomem, nostack, preserves_flags)) } }
    pub unsafe fn outw(p: u16, v: u16) { unsafe { asm!("out dx, ax", in("dx") p, in("ax") v, options(nomem, nostack, preserves_flags)) } }
    pub unsafe fn outl(p: u16, v: u32) { unsafe { asm!("out dx, eax", in("dx") p, in("eax") v, options(nomem, nostack, preserves_flags)) } }
}

/// Escritura de un byte a un puerto, para dma_guard (dentro de un manejador de
/// señal; el permiso ya lo concedió PortIo::new).
pub fn emergency_outb(port: u16, v: u8) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    // SAFETY: solo se llama con puertos de un PortIo vivo.
    unsafe { asm::outb(port, v) }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    let _ = (port, v);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
impl Io for PortIo {
    // SAFETY: new() obtuvo permiso sobre todo el rango y port() comprueba el límite.
    fn r8(&self, off: usize) -> u8 { unsafe { asm::inb(self.port(off, 1)) } }
    fn r16(&self, off: usize) -> u16 { unsafe { asm::inw(self.port(off, 2)) } }
    fn r32(&self, off: usize) -> u32 { unsafe { asm::inl(self.port(off, 4)) } }
    fn w8(&self, off: usize, v: u8) { unsafe { asm::outb(self.port(off, 1), v) } }
    fn w16(&self, off: usize, v: u16) { unsafe { asm::outw(self.port(off, 2), v) } }
    fn w32(&self, off: usize, v: u32) { unsafe { asm::outl(self.port(off, 4), v) } }
}
