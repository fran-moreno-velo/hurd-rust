//===================================================================================//
// hda::hurd: memoria DMA e interrupciones con GNU Mach (feature "hurd")             //
//===================================================================================//

use std::ffi::CString;
use std::mem::size_of;
use std::time::Duration;

use hurd_rs::gnumach::device::{
    device_close, device_intr_ack, device_intr_register, device_open, device_t,
    DEVICE_INTR_NOTIFY, D_READ,
};
use hurd_rs::gnumach::host::get_privileged_ports;
use hurd_rs::gnumach::gnumach_rpc::{vm_allocate_contiguous, vm_wire_all, VM_WIRE_CURRENT, VM_WIRE_FUTURE};
use hurd_rs::gnumach::host::{
    host_processor_set_priv, mach_host_self, processor_set_default, thread_max_priority,
    thread_priority,
};
use hurd_rs::gnumach::port::mach_thread_self;
use hurd_rs::gnumach::thread::thread_sched_info;
use hurd_rs::gnumach::kern_return::{kern_return_t, KERN_SUCCESS};
use hurd_rs::gnumach::message::{
    mach_msg, mach_msg_header_t, mach_msg_size_t, MACH_MSG_SUCCESS, MACH_MSG_TYPE_MAKE_SEND,
    MACH_RCV_MSG, MACH_RCV_TIMED_OUT, MACH_RCV_TIMEOUT,
};
use hurd_rs::gnumach::port::{mach_port_t, MACH_PORT_NULL};
use hurd_rs::gnumach::task::mach_task_self;
use hurd_rs::gnumach::vm_types::{rpc_phys_addr_t, vm_address_t};
use hurd_rs::gnumach::vm_user::vm_deallocate;
use hurd_rs::rawtrans::rights;

use super::stream::DmaMem;
use crate::{Error, Result};

fn kerr(what: &str, kr: kern_return_t) -> Error {
    Error::Backend(format!("{what}: {kr:#x}"))
}

/// Puertos privilegiados (host_priv, maestro de dispositivos).  Solo root.
pub struct Privileged {
    pub host: mach_port_t,
    pub master: mach_port_t,
}

impl Privileged {
    pub fn get() -> Result<Privileged> {
        let (mut host, mut master) = (MACH_PORT_NULL, MACH_PORT_NULL);
        // SAFETY: punteros a variables locales.
        let kr = unsafe { get_privileged_ports(&mut host, &mut master) };
        if kr != KERN_SUCCESS {
            return Err(kerr("get_privileged_ports (¿no eres root?)", kr));
        }
        Ok(Privileged { host, master })
    }
}

impl Drop for Privileged {
    fn drop(&mut self) {
        rights::port_deallocate(self.host);
        rights::port_deallocate(self.master);
    }
}

/// Prioridades (base, actual) del hilo que llama.
pub fn current_priority() -> Result<(i32, i32)> {
    // SAFETY: mach_thread_self devuelve una referencia nueva, que se libera.
    let me = unsafe { mach_thread_self() };
    let r = thread_sched_info(me).map(|i| (i.base_priority, i.cur_priority));
    rights::port_deallocate(me);
    r.map_err(|kr| kerr("thread_info(SCHED)", kr))
}

/// Pone el hilo que llama a la prioridad `pri` (en Mach, menor = más prioridad;
/// 0 es la máxima) y fija en RAM toda la memoria de la tarea, presente y futura,
/// para que un fallo de página no retrase el ciclo de audio.
pub fn make_realtime(p: &Privileged, pri: i32) -> Result<()> {
    // SAFETY: todas las RPC reciben puertos válidos y punteros a variables locales;
    // las referencias obtenidas se liberan al final.
    unsafe {
        let host = mach_host_self();
        let mut name = MACH_PORT_NULL;
        let kr = processor_set_default(host, &mut name);
        rights::port_deallocate(host);
        if kr != KERN_SUCCESS { return Err(kerr("processor_set_default", kr)); }
        let mut pset = MACH_PORT_NULL;
        let kr = host_processor_set_priv(p.host, name, &mut pset);
        rights::port_deallocate(name);
        if kr != KERN_SUCCESS { return Err(kerr("host_processor_set_priv", kr)); }

        let me = mach_thread_self();
        let mut kr = thread_max_priority(me, pset, pri);
        if kr == KERN_SUCCESS {
            kr = thread_priority(me, pri, 0);
        }
        rights::port_deallocate(me);
        rights::port_deallocate(pset);
        if kr != KERN_SUCCESS { return Err(kerr("thread_priority", kr)); }

        let kr = vm_wire_all(p.host, mach_task_self(), VM_WIRE_CURRENT | VM_WIRE_FUTURE);
        if kr != KERN_SUCCESS { return Err(kerr("vm_wire_all", kr)); }
    }
    Ok(())
}

/// Memoria física contigua por debajo de 4 GiB.
pub struct ContigMem {
    vaddr: vm_address_t,
    paddr: u64,
    len: usize,
}

impl ContigMem {
    pub fn new(p: &Privileged, len: usize) -> Result<ContigMem> {
        let len = len.div_ceil(4096) * 4096;
        let (mut va, mut pa): (vm_address_t, rpc_phys_addr_t) = (0, 0);
        // SAFETY: punteros a variables locales; la memoria la libera Drop.
        let kr = unsafe {
            vm_allocate_contiguous(p.host, mach_task_self(), &mut va, &mut pa, len as _,
                                   0, 1 << 32, 4096)
        };
        if kr != KERN_SUCCESS {
            return Err(kerr("vm_allocate_contiguous", kr));
        }
        Ok(ContigMem { vaddr: va, paddr: pa, len })
    }
}

impl DmaMem for ContigMem {
    fn vaddr(&self) -> *mut u8 { self.vaddr as *mut u8 }
    fn paddr(&self) -> u64 { self.paddr }
    fn len(&self) -> usize { self.len }
}

impl Drop for ContigMem {
    fn drop(&mut self) {
        // SAFETY: memoria nuestra; el DMA ya debe estar parado.
        unsafe { vm_deallocate(mach_task_self(), self.vaddr, self.len as _); }
    }
}

/// Una línea de interrupción entregada como mensajes Mach.
pub struct Irq {
    dev: device_t,
    port: mach_port_t,
    line: i32,
}

impl Irq {
    /// Abre el dispositivo "irq" y registra `line`.
    pub fn register(p: &Privileged, line: i32) -> Result<Irq> {
        let name = CString::new("irq").unwrap();
        let mut dev = MACH_PORT_NULL;
        // SAFETY: nombre terminado en NUL; puntero local.
        let kr = unsafe { device_open(p.master, D_READ, name.as_ptr(), &mut dev) };
        if kr != KERN_SUCCESS {
            return Err(kerr("device_open(\"irq\")", kr));
        }
        let port = match rights::allocate_receive() {
            Ok(p) => p,
            Err(kr) => {
                unsafe { device_close(dev); }
                rights::port_deallocate(dev);
                return Err(kerr("mach_port_allocate", kr));
            }
        };
        // SAFETY: dev y port son nuestros; el kernel recibe un send right (MAKE_SEND).
        let kr = unsafe { device_intr_register(dev, line, 0, port, MACH_MSG_TYPE_MAKE_SEND) };
        if kr != KERN_SUCCESS {
            rights::destroy_receive(port);
            unsafe { device_close(dev); }
            rights::port_deallocate(dev);
            return Err(kerr("device_intr_register", kr));
        }
        Ok(Irq { dev, port, line })
    }

    pub fn line(&self) -> i32 { self.line }

    /// Espera una interrupción.  Ok(false) si vence el plazo.  Tras atenderla hay
    /// que llamar a ack(): hasta entonces la línea sigue deshabilitada.
    pub fn wait(&self, timeout: Option<Duration>) -> Result<bool> {
        #[repr(C, align(8))]
        struct Buf([u8; 64]);
        let mut buf = Buf([0; 64]);
        let h = buf.0.as_mut_ptr() as *mut mach_msg_header_t;
        let (opt, ms) = match timeout {
            Some(t) => (MACH_RCV_MSG | MACH_RCV_TIMEOUT, t.as_millis().max(1).min(u32::MAX as u128) as u32),
            None => (MACH_RCV_MSG, 0),
        };
        loop {
            // SAFETY: búfer alineado de 64 bytes.
            let kr = unsafe { mach_msg(h, opt, 0, buf.0.len() as mach_msg_size_t, self.port, ms,
                                       MACH_PORT_NULL) };
            match kr {
                MACH_MSG_SUCCESS => {
                    // SAFETY: cabecera escrita por el kernel.
                    let hdr = unsafe { &*h };
                    if hdr.msgh_id == DEVICE_INTR_NOTIFY
                        && hdr.msgh_size as usize >= size_of::<hurd_rs::gnumach::device::device_intr_notification_t>() {
                        return Ok(true);
                    }
                    // Otro mensaje en el puerto: se ignora.
                }
                MACH_RCV_TIMED_OUT => return Ok(false),
                kr => return Err(kerr("mach_msg (irq)", kr)),
            }
        }
    }

    /// Vuelve a habilitar la línea.
    pub fn ack(&self) -> Result<()> {
        // SAFETY: dev y port son nuestros.
        let kr = unsafe { device_intr_ack(self.dev, self.port, MACH_MSG_TYPE_MAKE_SEND) };
        if kr != KERN_SUCCESS { Err(kerr("device_intr_ack", kr)) } else { Ok(()) }
    }
}

impl Drop for Irq {
    fn drop(&mut self) {
        rights::destroy_receive(self.port);
        // SAFETY: dev es nuestro.
        unsafe { device_close(self.dev); }
        rights::port_deallocate(self.dev);
    }
}
