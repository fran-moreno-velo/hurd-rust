//===========================================================================//
// hurd_sys::gnuhurd::acpi                                                   //
//---------------------------------------------------------------------------//
// hurd/acpi.defs y hurd/paths.h (_SERVERS_ACPI)                             //
//===========================================================================//
//
// RPCs del translator ACPI.  Las funciones de usuario las genera MIG desde
// <hurd/acpi.defs>; glibc las exporta en libhurduser solo si se compiló con
// ese .defs instalado (versiones antiguas no las tienen: quien quiera
// funcionar en ambas debe buscarlas con dlsym en vez de enlazarlas).

use std::ffi::c_int;

use crate::gnumach::kern_return::kern_return_t;
use crate::gnumach::port::mach_port_t;

pub type acpi_t = mach_port_t;

/// _SERVERS_ACPI de <hurd/paths.h>.
pub const SERVERS_ACPI: &str = "/servers/acpi";

unsafe extern "C" {
    /// Duerme la máquina en el estado S`sleep_state`.
    pub fn acpi_sleep(port: acpi_t, sleep_state: c_int) -> kern_return_t;
    /// GSI (entrada del IOAPIC) del dispositivo PCI bus:dev.func según la _PRT.
    pub fn acpi_get_pci_irq(port: acpi_t, bus: c_int, dev: c_int, func: c_int,
                            irq: *mut c_int) -> kern_return_t;
}
