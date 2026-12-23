//===========================================================================//
// hurd_rs::gnumach::vm_user                                                 //
//---------------------------------------------------------------------------//
// From gnumach-1.8+git20250304                                              //
// /include/mach/mach.defs  (rutinas vm_*)                                   //
//===========================================================================//
// Stubs de cliente generados por MIG (en libc de Hurd).
// pointer_t es "^array[] of MACH_MSG_TYPE_BYTE, ctype: vm_offset_t": en C
// se pasa como vm_offset_t + mach_msg_type_number_t con el tamaño en bytes.

use hurd_sys::gnumach::vm_user::*;

use hurd_sys::gnumach::boolean::boolean_t;
use hurd_sys::gnumach::kern_return::kern_return_t;
use hurd_sys::gnumach::mach_types::{memory_object_name_t, vm_task_t};
use hurd_sys::gnumach::vm_inherit::vm_inherit_t;
use hurd_sys::gnumach::vm_prot::vm_prot_t;
use hurd_sys::gnumach::vm_statistics::vm_statistics_data_t;
use hurd_sys::gnumach::vm_types::{vm_address_t, vm_offset_t, vm_size_t};

//---------------------------------------------------------------------------//
// Envolturas seguras                                                        //
//---------------------------------------------------------------------------//

/// Información de la región que contiene (o sigue a) `address`.
#[derive(Clone, Copy, Debug)]
pub struct VmRegion {
    pub address: vm_address_t,
    pub size: vm_size_t,
    pub protection: vm_prot_t,
    pub max_protection: vm_prot_t,
    pub inheritance: vm_inherit_t,
    pub is_shared: bool,
    pub offset: vm_offset_t,
}

pub fn vm_region_info(task: vm_task_t, address: vm_address_t)
    -> Result<VmRegion, kern_return_t>
{
    let mut r = VmRegion { address, size: 0, protection: 0, max_protection: 0,
                           inheritance: 0, is_shared: false, offset: 0 };
    let mut shared: boolean_t = 0;
    let mut object_name: memory_object_name_t = 0;
    let err = unsafe {
        vm_region(task, &mut r.address, &mut r.size, &mut r.protection,
                  &mut r.max_protection, &mut r.inheritance, &mut shared,
                  &mut object_name, &mut r.offset)
    };
    if err != 0 { return Err(err); }
    if object_name != 0 {
        // No se expone: se libera para no perder la referencia.
        unsafe {
            hurd_sys::gnumach::port::mach_port_deallocate(
                hurd_sys::gnumach::task::mach_task_self(), object_name);
        }
    }
    r.is_shared = shared != 0;
    Ok(r)
}

pub fn vm_statistics_info(task: vm_task_t) -> Result<vm_statistics_data_t, kern_return_t> {
    let mut s = vm_statistics_data_t::default();
    let err = unsafe { vm_statistics(task, &mut s) };
    if err == 0 { Ok(s) } else { Err(err) }
}
