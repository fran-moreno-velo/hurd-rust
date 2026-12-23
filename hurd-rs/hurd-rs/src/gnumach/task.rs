//===========================================================================//
// hurd_rs::gnumach::task                                                    //
//---------------------------------------------------------------------------//
// From gnumach-1.8+git20250304                                              //
// include/mach/task_special_ports.h                                         //
// include/mach/mach.defs  (rutinas task_* y mach_ports_*)                   //
//===========================================================================//

use hurd_sys::gnumach::task::*;

use hurd_sys::gnumach::kern_return::kern_return_t;
use hurd_sys::gnumach::mach_types::{task_t, thread_t};
use hurd_sys::gnumach::message::mach_msg_type_number_t;
use hurd_sys::gnumach::port::{mach_port_t, MACH_PORT_NULL};
use crate::gnumach::port::take_ool;
use hurd_sys::gnumach::task_info::*;
use hurd_sys::gnumach::vm_types::integer_t;
use std::ffi::c_int;

fn task_get_port(task: task_t, which: c_int) -> Result<mach_port_t, kern_return_t> {
    let mut port: mach_port_t = MACH_PORT_NULL;
    let err = unsafe { task_get_special_port(task, which, &mut port) };
    if err == 0 { Ok(port) } else { Err(err) }
}

pub fn task_get_kernel_port(task: task_t) -> Result<mach_port_t, kern_return_t> {
    task_get_port(task, TASK_KERNEL_PORT)
}
pub fn task_get_exception_port(task: task_t) -> Result<mach_port_t, kern_return_t> {
    task_get_port(task, TASK_EXCEPTION_PORT)
}
pub fn task_get_bootstrap_port(task: task_t) -> Result<mach_port_t, kern_return_t> {
    task_get_port(task, TASK_BOOTSTRAP_PORT)
}

pub fn task_set_kernel_port(task: task_t, port: mach_port_t) -> kern_return_t {
    unsafe { task_set_special_port(task, TASK_KERNEL_PORT, port) }
}
pub fn task_set_exception_port(task: task_t, port: mach_port_t) -> kern_return_t {
    unsafe { task_set_special_port(task, TASK_EXCEPTION_PORT, port) }
}
pub fn task_set_bootstrap_port(task: task_t, port: mach_port_t) -> kern_return_t {
    unsafe { task_set_special_port(task, TASK_BOOTSTRAP_PORT, port) }
}

//---------------------------------------------------------------------------//
// Safe wrappers                                                             //
//---------------------------------------------------------------------------//

#[inline]
fn kr(err: kern_return_t) -> Result<(), kern_return_t> {
    if err == 0 { Ok(()) } else { Err(err) }
}

/// Lee una estructura de información con un flavor de task_info.
fn task_info_as<T: Default>(task: task_t, flavor: task_flavor_t)
    -> Result<T, kern_return_t>
{
    let mut data = T::default();
    let mut cnt = (size_of::<T>() / size_of::<integer_t>()) as mach_msg_type_number_t;
    kr(unsafe { task_info(task, flavor, &mut data as *mut T as task_info_t, &mut cnt) })?;
    Ok(data)
}

pub fn task_basic_info(task: task_t) -> Result<task_basic_info_data_t, kern_return_t> {
    task_info_as(task, TASK_BASIC_INFO)
}
pub fn task_events_info(task: task_t) -> Result<task_events_info_data_t, kern_return_t> {
    task_info_as(task, TASK_EVENTS_INFO)
}
pub fn task_thread_times_info(task: task_t)
    -> Result<task_thread_times_info_data_t, kern_return_t>
{
    task_info_as(task, TASK_THREAD_TIMES_INFO)
}

/// Hilos de la tarea.  Cada elemento es un derecho de envío del que el
/// llamante es responsable (liberar con mach_port_deallocate).
pub fn task_thread_list(task: task_t) -> Result<Vec<thread_t>, kern_return_t> {
    let (mut list, mut cnt) = (std::ptr::null_mut(), 0);
    kr(unsafe { task_threads(task, &mut list, &mut cnt) })?;
    Ok(unsafe { take_ool(list, cnt) })
}

pub fn task_suspend_checked(task: task_t) -> Result<(), kern_return_t> {
    kr(unsafe { task_suspend(task) })
}
pub fn task_resume_checked(task: task_t) -> Result<(), kern_return_t> {
    kr(unsafe { task_resume(task) })
}
