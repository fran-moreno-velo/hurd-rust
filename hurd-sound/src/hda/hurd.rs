//===================================================================================//
// hda::hurd: memoria DMA e interrupciones con GNU Mach (feature "hurd")             //
//===================================================================================//

use std::ffi::CString;
use std::path::Path;
use std::mem::size_of;
use std::time::Duration;

use hurd_sys::gnumach::device::{
    device_close, device_intr_ack, device_intr_register, device_open, device_t,
    DEVICE_INTR_NOTIFY, D_READ,
};
use hurd_sys::gnumach::gnumach_rpc::vm_allocate_contiguous;
use hurd_sys::gnumach::kern_return::{kern_return_t, KERN_SUCCESS};
use hurd_sys::gnumach::message::{
    mach_msg, mach_msg_header_t, mach_msg_size_t, MACH_MSG_SUCCESS, MACH_MSG_TYPE_MAKE_SEND,
    MACH_RCV_MSG, MACH_RCV_TIMED_OUT, MACH_RCV_TIMEOUT,
};
use hurd_sys::gnumach::port::{
    mach_port_set_qlimit, mach_port_t, MACH_PORT_NULL, MACH_PORT_QLIMIT_MAX,
};
use hurd_rs::gnumach::port::port_get_receive_status;
use hurd_sys::gnumach::task::mach_task_self;
use hurd_sys::gnumach::vm_types::{rpc_phys_addr_t, vm_address_t};
use hurd_sys::gnumach::vm_user::vm_deallocate;
use hurd_rs::rawtrans::rights;

use super::stream::DmaMem;
use crate::{Error, Result};

fn kerr(what: &str, kr: kern_return_t) -> Error {
    Error::Backend(format!("{what}: {kr:#x}"))
}

pub use crate::rt::{current_priority, make_realtime, Privileged};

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
    /// Mensajes recibidos en el puerto que no se han tomado por avisos:
    /// (cuántos, id del último, msgh_size del último).  Diagnóstico.
    ignored: std::cell::Cell<(u32, i32, u32)>,
}

impl Irq {
    /// Abre el dispositivo "irq" y registra `line`.
    pub fn register(p: &Privileged, line: i32) -> Result<Irq> {
        // Toda la memoria de la tarea, presente y futura, fija en RAM.  Mientras
        // tenemos un aviso sin confirmar, la línea está deshabilitada; si en ese
        // tiempo el hilo sufre un fallo de página, el pager necesita el disco, y si
        // el disco comparte la línea, su interrupción no llega nunca: interbloqueo
        // permanente (visto en VirtualBox, disco SATA en la línea 11, sin --rt).
        crate::rt::wire_all(p)?;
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
        // Cola del puerto al máximo (16; por defecto 5).  Cada aviso deja la línea
        // deshabilitada hasta su ack; si la cola se llena porque el hilo no llega a
        // recibir (sin tiempo real y con el disco cargado, el planificador lo deja
        // parado decenas de ms), el aviso no se puede entregar y la línea —
        // compartida con el disco— puede quedar deshabilitada sin nadie que la
        // confirme.  Más cola da más margen; no lo elimina.
        // SAFETY: port es nuestro.
        unsafe { mach_port_set_qlimit(mach_task_self(), port, MACH_PORT_QLIMIT_MAX); }
        // SAFETY: dev y port son nuestros; el kernel recibe un send right (MAKE_SEND).
        let kr = unsafe { device_intr_register(dev, line, 0, port, MACH_MSG_TYPE_MAKE_SEND) };
        if kr != KERN_SUCCESS {
            rights::destroy_receive(port);
            unsafe { device_close(dev); }
            rights::port_deallocate(dev);
            return Err(kerr("device_intr_register", kr));
        }
        Ok(Irq { dev, port, line, ignored: std::cell::Cell::new((0, 0, 0)) })
    }

    pub fn line(&self) -> i32 { self.line }

    /// Mensajes descartados por wait(): (cuántos, id del último, tamaño del último).
    pub fn ignored(&self) -> (u32, i32, u32) { self.ignored.get() }

    /// Texto de diagnóstico para cuando no llegan avisos.
    pub fn diagnose(&self) -> String {
        let (n, id, size) = self.ignored.get();
        let mut s = format!("mensajes descartados {n}");
        if n > 0 {
            s += &format!(" (último: id {id}, tamaño {size}; se esperaba id {DEVICE_INTR_NOTIFY}, \
                            tamaño >= {})",
                          size_of::<hurd_sys::gnumach::device::device_intr_notification_t>());
        }
        if let Some((count, limit)) = self.queue() {
            s += &format!(", cola {count}/{limit}");
        }
        s
    }

    /// Avisos esperando en la cola del puerto y límite de la cola.
    pub fn queue(&self) -> Option<(u32, u32)> {
        port_get_receive_status(mach_task_self(), self.port).ok()
            .map(|s| (s.mps_msgcount as u32, s.mps_qlimit as u32))
    }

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
                        && hdr.msgh_size as usize >= size_of::<hurd_sys::gnumach::device::device_intr_notification_t>() {
                        return Ok(true);
                    }
                    // Otro mensaje en el puerto: se ignora, pero queda anotado.
                    let (n, _, _) = self.ignored.get();
                    self.ignored.set((n.saturating_add(1), hdr.msgh_id, hdr.msgh_size));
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

impl Irq {
    /// Recoge y confirma las interrupciones que ya estén en la cola del puerto.
    /// Devuelve cuántas había.
    pub fn drain(&self) -> usize {
        let mut n = 0;
        // El plazo mínimo de mach_msg es 1 ms (un tick en el Hurd): basta para que
        // salga lo ya entregado.  El tope evita un bucle si la línea no para.
        while n < 64 {
            match self.wait(Some(Duration::from_millis(1))) {
                Ok(true) => { n += 1; let _ = self.ack(); }
                _ => break,
            }
        }
        n
    }
}

impl Drop for Irq {
    fn drop(&mut self) {
        // Si el puerto muere con interrupciones entregadas y sin confirmar, GNU Mach
        // tiene que limpiarlas él ("irq handler [N]: still K unacked irqs"), y en una
        // línea compartida con otro driver de usuario (rumpdisk) eso ha dejado el
        // disco sin interrupciones.  Así que, antes de destruir el puerto, se
        // confirman las pendientes.  Quien suelta la línea debe haber silenciado ya
        // su dispositivo; las que lleguen aquí son, sobre todo, de los demás.
        self.drain();
        rights::destroy_receive(self.port);
        // SAFETY: dev es nuestro.
        unsafe { device_close(self.dev); }
        rights::port_deallocate(self.dev);
    }
}

//-----------------------------------------------------------------------------------//
// Línea de interrupción                                                             //
//-----------------------------------------------------------------------------------//

/// De dónde sale la línea de interrupción que se registra.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineSource {
    /// --line en la orden.
    User,
    /// El translator ACPI (/servers/acpi), como hace libirqhelp.
    Acpi,
    /// El registro Interrupt Line del espacio de configuración PCI.
    PciConfig,
}

impl std::fmt::Display for LineSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            LineSource::User => "--line",
            LineSource::Acpi => "ACPI",
            LineSource::PciConfig => "config PCI",
        })
    }
}

/// Bus, dispositivo y función a partir del directorio del pci-arbiter
/// (/servers/bus/pci/DOMINIO/BUS/DISPOSITIVO/FUNCION, en hexadecimal).
fn pci_address(dir: &Path) -> Option<(i32, i32, i32)> {
    let mut it = dir.components().rev()
        .map(|c| i32::from_str_radix(&c.as_os_str().to_string_lossy(), 16));
    let f = it.next()?.ok()?;
    let d = it.next()?.ok()?;
    let b = it.next()?.ok()?;
    Some((b, d, f))
}

/// GSI del dispositivo según el translator ACPI.
///
/// Con el APIC (GNU Mach de 64 bits, y el de 32 bits con APIC), el registro
/// Interrupt Line del PCI conserva el número del PIC 8259 que puso la BIOS, que no
/// es la entrada del IOAPIC por la que llega la interrupción.  El número bueno está
/// en la tabla _PRT de ACPI; libirqhelp (rumpdisk, netdde) lo pide igual.
///
/// acpi_get_pci_irq se busca con dlsym y no se enlaza: el libhurduser de versiones
/// antiguas de glibc no la tiene, y entonces se sigue con la línea del PCI.
pub fn acpi_pci_irq(dir: &Path) -> std::result::Result<i32, String> {
    use std::ffi::{c_char, c_int, c_void};
    type AcpiGetPciIrq = unsafe extern "C" fn(mach_port_t, c_int, c_int, c_int, *mut c_int)
        -> kern_return_t;
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    const RTLD_DEFAULT: *mut c_void = std::ptr::null_mut();

    let (bus, dev, func) = pci_address(dir)
        .ok_or_else(|| format!("{}: no es BUS/DISPOSITIVO/FUNCION", dir.display()))?;
    // SAFETY: nombre terminado en NUL.
    let sym = unsafe { dlsym(RTLD_DEFAULT, c"acpi_get_pci_irq".as_ptr()) };
    if sym.is_null() {
        return Err("libhurduser sin acpi_get_pci_irq".into());
    }
    // SAFETY: el símbolo es la función de usuario de acpi.defs generada por MIG.
    let get: AcpiGetPciIrq = unsafe { std::mem::transmute(sym) };
    let path = CString::new(hurd_sys::gnuhurd::acpi::SERVERS_ACPI).unwrap();
    // SAFETY: ruta terminada en NUL.
    let port = unsafe { hurd_sys::gnuhurd::hurd::file_name_lookup(path.as_ptr(), 0, 0) };
    if port == MACH_PORT_NULL {
        return Err(format!("{}: {}", hurd_sys::gnuhurd::acpi::SERVERS_ACPI,
                           std::io::Error::last_os_error()));
    }
    let mut irq: c_int = -1;
    // SAFETY: port es un send right nuestro; irq es una variable local.
    let kr = unsafe { get(port, bus, dev, func, &mut irq) };
    rights::port_deallocate(port);
    if kr != KERN_SUCCESS {
        return Err(format!("acpi_get_pci_irq({bus:02x}:{dev:02x}.{func}): {kr:#x}"));
    }
    if irq < 0 {
        return Err(format!("acpi_get_pci_irq({bus:02x}:{dev:02x}.{func}): sin GSI ({irq})"));
    }
    Ok(irq)
}

/// Elige la línea: --line; si no, ACPI; si ACPI falla, la del espacio de
/// configuración.  El tercer valor explica por qué no se usó ACPI, si es el caso.
pub fn resolve_line(user: Option<i32>, dev: &super::pci::PciDev)
    -> Result<(i32, LineSource, Option<String>)>
{
    if let Some(l) = user {
        return Ok((l, LineSource::User, None));
    }
    let cfg = dev.read8(super::pci::CFG_INT_LINE)? as i32;
    match acpi_pci_irq(dev.dir()) {
        Ok(l) => Ok((l, LineSource::Acpi, None)),
        Err(why) => Ok((cfg, LineSource::PciConfig, Some(why))),
    }
}
