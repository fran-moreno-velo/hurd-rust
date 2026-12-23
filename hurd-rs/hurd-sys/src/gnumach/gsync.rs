//===========================================================================//
// hurd_sys::gnumach::gsync                                                  //
//---------------------------------------------------------------------------//
// From gnumach                                                              //
// kern/gsync.h                                                              //
//                                                                           //
// Solo los flags.  gsync_wait/gsync_wake/gsync_requeue de ese .h son las    //
// funciones del núcleo; desde el espacio de usuario se llaman con los stubs //
// de gnumach.defs, que están en gnumach_rpc.                                //
//===========================================================================//

use std::ffi::c_int;

pub const GSYNC_SHARED: c_int = 0x01;
pub const GSYNC_QUAD: c_int = 0x02;
pub const GSYNC_TIMED: c_int = 0x04;
pub const GSYNC_BROADCAST: c_int = 0x08;
pub const GSYNC_MUTATE: c_int = 0x10;
