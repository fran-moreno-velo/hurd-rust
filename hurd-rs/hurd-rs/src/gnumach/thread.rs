//===========================================================================//
// hurd_rs::gnumach::thread                                                  //
//---------------------------------------------------------------------------//
// From gnumach-1.8+git20250304                                              //
// include/mach/mach.defs  (rutinas thread_*)                                //
// include/mach/thread_special_ports.h  (VERIFICAR)                          //
//===========================================================================//

use hurd_sys::gnumach::thread::*;

use hurd_sys::gnumach::kern_return::kern_return_t;
use hurd_sys::gnumach::mach_types::thread_t;
use hurd_sys::gnumach::message::mach_msg_type_number_t;
use hurd_sys::gnumach::port::{mach_port_t, MACH_PORT_NULL};
use hurd_sys::gnumach::thread_info::*;
use hurd_sys::gnumach::vm_types::integer_t;

//---------------------------------------------------------------------------//
// Safe wrappers                                                             //
//---------------------------------------------------------------------------//

#[inline]
fn kr(err: kern_return_t) -> Result<(), kern_return_t> {
    if err == 0 { Ok(()) } else { Err(err) }
}

fn thread_info_as<T: Default>(thread: thread_t, flavor: thread_flavor_t)
    -> Result<T, kern_return_t>
{
    let mut data = T::default();
    let mut cnt = (size_of::<T>() / size_of::<integer_t>()) as mach_msg_type_number_t;
    kr(unsafe { thread_info(thread, flavor, &mut data as *mut T as thread_info_t, &mut cnt) })?;
    Ok(data)
}

pub fn thread_basic_info(thread: thread_t) -> Result<thread_basic_info_data_t, kern_return_t> {
    thread_info_as(thread, THREAD_BASIC_INFO)
}
pub fn thread_sched_info(thread: thread_t) -> Result<thread_sched_info_data_t, kern_return_t> {
    thread_info_as(thread, THREAD_SCHED_INFO)
}

pub fn thread_get_exception_port(thread: thread_t) -> Result<mach_port_t, kern_return_t> {
    let mut port = MACH_PORT_NULL;
    kr(unsafe { thread_get_special_port(thread, THREAD_EXCEPTION_PORT, &mut port) })?;
    Ok(port)
}

pub fn thread_suspend_checked(thread: thread_t) -> Result<(), kern_return_t> {
    kr(unsafe { thread_suspend(thread) })
}
pub fn thread_resume_checked(thread: thread_t) -> Result<(), kern_return_t> {
    kr(unsafe { thread_resume(thread) })
}
pub fn thread_abort_checked(thread: thread_t) -> Result<(), kern_return_t> {
    kr(unsafe { thread_abort(thread) })
}
