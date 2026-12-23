//===========================================================================//
// hurd_sys::gnuhurd::iohelp                                                 //
//---------------------------------------------------------------------------//
// From hurd libiohelp/iohelp.h  (instalada como <hurd/iohelp.h>)            //
//===========================================================================//
// Reimplementación en Rust de la parte de identificación de usuarios de
// libiohelp.  Las funciones llevan #[unsafe(no_mangle)]: si el proceso
// enlaza también la libiohelp de C (por ejemplo a través de libfshelp),
// estas sustituyen a las de C en todo el proceso.  Todas reservan con
// malloc/free, así que son compatibles con las de C.
// No incluye la parte de "conch" (necesita struct shared_io de <hurd/shared.h>).

use std::ffi::c_void;
use crate::gnuhurd::idvec::idvec;

//---------------------------------------------------------------------------//
// Structs                                                                   //
//---------------------------------------------------------------------------//
#[repr(C)]
#[derive(Copy, Clone)]
pub struct iouser {
    pub uids: *mut idvec,
    pub gids: *mut idvec,
    pub hook: *mut c_void,
}

