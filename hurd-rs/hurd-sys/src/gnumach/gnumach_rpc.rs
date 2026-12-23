//===========================================================================//
// hurd_sys::gnumach::gnumach_rpc                                            //
//---------------------------------------------------------------------------//
// From gnumach                                                              //
// include/mach/gnumach.defs  (subsystem gnumach 4200) -> <mach/gnumach.h>   //
//                                                                           //
// Solo las RPC.  Los tipos y flags de sus argumentos están en              //
// vm_cache_statistics, vm_wire, vm_sync y gsync, como en los .h de GNU Mach.//
//                                                                           //
// Los stubs de usuario están en la libmachuser de glibc (dentro de libc).   //
// Se llama gnumach_rpc y no gnumach para no repetir el nombre del módulo    //
// padre (crate::gnumach::gnumach).                                          //
//===========================================================================//

use std::ffi::{c_char, c_int, c_uint};
use crate::gnumach::boolean::boolean_t;
use crate::gnumach::kern_return::kern_return_t;
use crate::gnumach::mach_types::{
    host_priv_t, memory_object_name_t, task_t, thread_t, vm_task_t,
};
use crate::gnumach::message::{mach_msg_type_name_t, mach_msg_type_number_t};
use crate::gnumach::port::{mach_port_name_t, mach_port_t};
use crate::gnumach::vm_cache_statistics::vm_cache_statistics_data_t;
use crate::gnumach::vm_sync::vm_sync_t;
use crate::gnumach::vm_types::{
    natural_t, rpc_phys_addr_array_t, rpc_phys_addr_t, vm_address_t, vm_offset_t, vm_size_t,
};
use crate::gnumach::vm_wire::vm_wire_t;

//---------------------------------------------------------------------------//
// Types                                                                     //
//---------------------------------------------------------------------------//

/// mach_debug_types.defs: c_string[*:64].  Como argumento "in" es un const char*.
pub const KERNEL_DEBUG_NAME_MAX: usize = 64;
pub type kernel_debug_name_t = [c_char; KERNEL_DEBUG_NAME_MAX];


//---------------------------------------------------------------------------//
// RPCs                                                                      //
//---------------------------------------------------------------------------//

unsafe extern "C" {
    pub fn vm_cache_statistics(target_task: vm_task_t,
                               vm_cache_stats: *mut vm_cache_statistics_data_t) -> kern_return_t;

    pub fn thread_terminate_release(thread: thread_t, task: task_t,
                                    thread_name: mach_port_name_t, reply_port: mach_port_name_t,
                                    address: vm_address_t, size: vm_size_t) -> kern_return_t;

    pub fn task_set_name(task: task_t, name: *const c_char) -> kern_return_t;

    pub fn register_new_task_notification(host_priv: host_priv_t, notification: mach_port_t,
                                          notification_poly: mach_msg_type_name_t)
                                          -> kern_return_t;

    /// `flags`: GSYNC_* (módulo gsync).
    pub fn gsync_wait(task: task_t, addr: vm_address_t, val1: c_uint, val2: c_uint,
                      msec: natural_t, flags: c_int) -> kern_return_t;

    pub fn gsync_wake(task: task_t, addr: vm_address_t, val: c_uint, flags: c_int)
                      -> kern_return_t;

    pub fn gsync_requeue(task: task_t, src_addr: vm_address_t, dst_addr: vm_address_t,
                         wake_one: boolean_t, flags: c_int) -> kern_return_t;

    pub fn vm_wire_all(host: mach_port_t, task: vm_task_t, flags: vm_wire_t) -> kern_return_t;

    pub fn vm_object_sync(object: memory_object_name_t, offset: vm_offset_t, size: vm_size_t,
                          should_flush: boolean_t, should_return: boolean_t,
                          should_iosync: boolean_t) -> kern_return_t;

    pub fn vm_msync(target_task: vm_task_t, address: vm_address_t, size: vm_size_t,
                    sync_flags: vm_sync_t) -> kern_return_t;

    /// Memoria física contigua para DMA.  pmax es el byte siguiente al máximo
    /// (0x1_0000_0000 = por debajo de 4 GiB).  Necesita el puerto host privilegiado.
    pub fn vm_allocate_contiguous(host_priv: host_priv_t, target_task: vm_task_t,
                                  vaddr: *mut vm_address_t, paddr: *mut rpc_phys_addr_t,
                                  size: vm_size_t, pmin: rpc_phys_addr_t,
                                  pmax: rpc_phys_addr_t, palign: rpc_phys_addr_t)
                                  -> kern_return_t;

    pub fn task_set_essential(task: task_t, essential: boolean_t) -> kern_return_t;

    /// Direcciones físicas de las páginas de [vaddr, vaddr+size).  Array "out" de
    /// MIG: si no cabe en *pages, el stub reserva memoria nueva (vm_deallocate).
    pub fn vm_pages_phys(host_priv: host_priv_t, target_task: vm_task_t,
                         vaddr: vm_address_t, size: vm_size_t,
                         pages: *mut rpc_phys_addr_array_t,
                         pages_cnt: *mut mach_msg_type_number_t) -> kern_return_t;

    pub fn thread_set_name(thread: thread_t, name: *const c_char) -> kern_return_t;

    /// `name` debe apuntar a KERNEL_DEBUG_NAME_MAX bytes.
    pub fn thread_get_name(thread: thread_t, name: *mut c_char) -> kern_return_t;
}
