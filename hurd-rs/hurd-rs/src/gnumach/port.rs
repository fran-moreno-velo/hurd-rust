//===========================================================================//
// hurd_rs::gnumach::port                                                    //
//---------------------------------------------------------------------------//
// From gnumach-1.8+git20250304                                              //
// include/mach/port.h                                                       //
// include/mach/mach_port.defs                                               //
//===========================================================================//

use hurd_sys::gnumach::port::*;

use hurd_sys::gnumach::kern_return::kern_return_t;
use hurd_sys::gnumach::mach_types::ipc_space_t;
use hurd_sys::gnumach::message::mach_msg_type_number_t;
use hurd_sys::gnumach::vm_types::vm_address_t;
use hurd_sys::gnumach::vm_user::vm_deallocate;
use std::mem::size_of;

//---------------------------------------------------------------------------//
// Safe wrappers                                                             //
//---------------------------------------------------------------------------//

#[inline]
fn kr(err: kern_return_t) -> Result<(), kern_return_t> {
  if err == 0 { Ok(()) } else { Err(err) }
}

pub fn deallocate_port(task: ipc_space_t, port: mach_port_name_t) -> kern_return_t {
  unsafe { mach_port_deallocate(task, port) }
}

pub fn port_allocate(task: ipc_space_t, right: mach_port_right_t)
    -> Result<mach_port_name_t, kern_return_t> {
  let mut name = MACH_PORT_NULL;
  kr(unsafe { mach_port_allocate(task, right, &mut name) }).map(|_| name)
}

pub fn port_type(task: ipc_space_t, name: mach_port_name_t)
    -> Result<mach_port_type_t, kern_return_t> {
  let mut t: mach_port_type_t = 0;
  kr(unsafe { mach_port_type(task, name, &mut t) }).map(|_| t)
}

pub fn port_get_refs(task: ipc_space_t, name: mach_port_name_t, right: mach_port_right_t)
    -> Result<mach_port_urefs_t, kern_return_t> {
  let mut refs: mach_port_urefs_t = 0;
  kr(unsafe { mach_port_get_refs(task, name, right, &mut refs) }).map(|_| refs)
}

pub fn port_get_receive_status(task: ipc_space_t, name: mach_port_name_t)
    -> Result<mach_port_status_t, kern_return_t> {
  let mut st = mach_port_status_t::default();
  kr(unsafe { mach_port_get_receive_status(task, name, &mut st) }).map(|_| st)
}

/// Copia a un Vec un array fuera de línea devuelto por MIG y lo libera.
pub(crate) unsafe fn take_ool<T: Copy>(ptr: *mut T, cnt: mach_msg_type_number_t) -> Vec<T> {
  if ptr.is_null() || cnt == 0 { return Vec::new(); }
  let v = unsafe { std::slice::from_raw_parts(ptr, cnt as usize) }.to_vec();
  unsafe {
    vm_deallocate(hurd_sys::gnumach::task::mach_task_self(), ptr as vm_address_t,
                  cnt as usize * size_of::<T>());
  }
  v
}

/// Todos los nombres del espacio y su tipo (mach_port_names).
pub fn port_names(task: ipc_space_t)
    -> Result<Vec<(mach_port_name_t, mach_port_type_t)>, kern_return_t> {
  let (mut names, mut ncnt) = (std::ptr::null_mut(), 0);
  let (mut types, mut tcnt) = (std::ptr::null_mut(), 0);
  kr(unsafe { mach_port_names(task, &mut names, &mut ncnt, &mut types, &mut tcnt) })?;
  let names = unsafe { take_ool(names, ncnt) };
  let types = unsafe { take_ool(types, tcnt) };
  Ok(names.into_iter().zip(types).collect())
}

/// Miembros de un port set (mach_port_get_set_status).
pub fn port_set_members(task: ipc_space_t, set: mach_port_name_t)
    -> Result<Vec<mach_port_name_t>, kern_return_t> {
  let (mut members, mut cnt) = (std::ptr::null_mut(), 0);
  kr(unsafe { mach_port_get_set_status(task, set, &mut members, &mut cnt) })?;
  Ok(unsafe { take_ool(members, cnt) })
}
