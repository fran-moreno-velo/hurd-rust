//===========================================================================//
// hurd_sys::gnumach::vm_sync                                                //
//---------------------------------------------------------------------------//
// From gnumach                                                              //
// include/mach/vm_sync.h                                                    //
//===========================================================================//

use std::ffi::c_int;

/// Flags de vm_msync (gnumach_rpc).
pub type vm_sync_t = c_int;

pub const VM_SYNC_ASYNCHRONOUS: vm_sync_t = 0x01;
pub const VM_SYNC_SYNCHRONOUS: vm_sync_t = 0x02;
pub const VM_SYNC_INVALIDATE: vm_sync_t = 0x04;
// VM_SYNC_KILLPAGES (0x08), VM_SYNC_DEACTIVATE (0x10), VM_SYNC_CONTIGUOUS (0x20) y
// VM_SYNC_REUSABLEPAGES (0x40) están en el .h dentro de #if 0 ("Not supported yet").
