//===========================================================================//
// hurd_sys::gnumach::vm_user                                                //
//---------------------------------------------------------------------------//
// From gnumach-1.8+git20250304                                              //
// /include/mach/mach.defs  (rutinas vm_*)                                   //
//===========================================================================//
// Stubs de cliente generados por MIG (en libc de Hurd).
// pointer_t es "^array[] of MACH_MSG_TYPE_BYTE, ctype: vm_offset_t": en C
// se pasa como vm_offset_t + mach_msg_type_number_t con el tamaño en bytes.

use crate::gnumach::boolean::boolean_t;
use crate::gnumach::kern_return::kern_return_t;
use crate::gnumach::mach_types::{memory_object_name_t, memory_object_t, vm_task_t};
use crate::gnumach::message::mach_msg_type_number_t;
use crate::gnumach::vm_inherit::vm_inherit_t;
use crate::gnumach::vm_prot::vm_prot_t;
use crate::gnumach::vm_statistics::vm_statistics_data_t;
use crate::gnumach::vm_types::{pointer_t, vm_address_t, vm_offset_t, vm_size_t};

unsafe extern "C" {
    pub fn vm_allocate(target_task: vm_task_t,
                       address: *mut vm_address_t,
                       size: vm_size_t,
                       anywhere: boolean_t) -> kern_return_t;

    pub fn vm_deallocate(target_task: vm_task_t,
                         address: vm_address_t,
                         size: vm_size_t) -> kern_return_t;

    pub fn vm_protect(target_task: vm_task_t,
                      address: vm_address_t,
                      size: vm_size_t,
                      set_maximum: boolean_t,
                      new_protection: vm_prot_t) -> kern_return_t;

    pub fn vm_inherit(target_task: vm_task_t,
                      address: vm_address_t,
                      size: vm_size_t,
                      new_inheritance: vm_inherit_t) -> kern_return_t;

    /// Devuelve en *data una copia fuera de línea: liberarla con
    /// vm_deallocate(mach_task_self(), *data, *data_cnt).
    pub fn vm_read(target_task: vm_task_t,
                   address: vm_address_t,
                   size: vm_size_t,
                   data: *mut pointer_t,
                   data_cnt: *mut mach_msg_type_number_t) -> kern_return_t;

    pub fn vm_write(target_task: vm_task_t,
                    address: vm_address_t,
                    data: pointer_t,
                    data_cnt: mach_msg_type_number_t) -> kern_return_t;

    pub fn vm_copy(target_task: vm_task_t,
                   source_address: vm_address_t,
                   size: vm_size_t,
                   dest_address: vm_address_t) -> kern_return_t;

    /// *object_name recibe un derecho de envío: liberarlo con mach_port_deallocate.
    pub fn vm_region(target_task: vm_task_t,
                     address: *mut vm_address_t,
                     size: *mut vm_size_t,
                     protection: *mut vm_prot_t,
                     max_protection: *mut vm_prot_t,
                     inheritance: *mut vm_inherit_t,
                     is_shared: *mut boolean_t,
                     object_name: *mut memory_object_name_t,
                     offset: *mut vm_offset_t) -> kern_return_t;

    pub fn vm_statistics(target_task: vm_task_t,
                         vm_stats: *mut vm_statistics_data_t) -> kern_return_t;

    pub fn vm_map(target_task: vm_task_t,
                  address: *mut vm_address_t,
                  size: vm_size_t,
                  mask: vm_address_t,
                  anywhere: boolean_t,
                  memory_object: memory_object_t,
                  offset: vm_offset_t,
                  copy: boolean_t,
                  cur_protection: vm_prot_t,
                  max_protection: vm_prot_t,
                  inheritance: vm_inherit_t) -> kern_return_t;
}
