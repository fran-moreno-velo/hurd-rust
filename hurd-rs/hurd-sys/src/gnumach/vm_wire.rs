//===========================================================================//
// hurd_sys::gnumach::vm_wire                                                //
//---------------------------------------------------------------------------//
// From gnumach                                                              //
// include/mach/vm_wire.h                                                    //
//===========================================================================//

use std::ffi::c_int;

/// Flags de vm_wire_all (gnumach_rpc).
pub type vm_wire_t = c_int;
pub const VM_WIRE_NONE: vm_wire_t = 0;
pub const VM_WIRE_CURRENT: vm_wire_t = 1;
pub const VM_WIRE_FUTURE: vm_wire_t = 2;
pub const VM_WIRE_ALL: vm_wire_t = VM_WIRE_CURRENT | VM_WIRE_FUTURE;
