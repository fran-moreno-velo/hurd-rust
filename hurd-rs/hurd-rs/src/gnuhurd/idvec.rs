//===========================================================================//
// hurd_rs::gnuhurd::idvec                                                   //
//---------------------------------------------------------------------------//
// From hurd libshouldbeinlibc/idvec.h  (instalada como <idvec.h>)           //
//===========================================================================//
// Enlaza las funciones de C de libshouldbeinlibc.  Todas reservan con
// malloc/realloc, así que un idvec creado aquí es compatible con el C
// (libiohelp, libfshelp...).  Las funciones "extern inline" de la cabecera
// (idvec_clear, idvec_is_empty, idvec_equal, idvec_contains) también se
// compilan dentro de la librería (IDVEC_DEFINE_EI).
//
// OJO: idvec_free e idvec_free_contents NO admiten NULL.

use hurd_sys::gnuhurd::idvec::*;

use libc::uid_t;
use std::ffi::c_uint;
use hurd_sys::gnumach::error::{mach_error_t, ENOMEM};

//---------------------------------------------------------------------------//
// Envoltura segura: un idvec propio que se libera al destruirse             //
//---------------------------------------------------------------------------//

pub struct IdVec(*mut idvec);

#[inline]
fn kr(err: mach_error_t) -> Result<(), mach_error_t> {
    if err == 0 { Ok(()) } else { Err(err) }
}

impl IdVec {
    pub fn new() -> Result<IdVec, mach_error_t> {
        let p = unsafe { make_idvec() };
        if p.is_null() { Err(ENOMEM) } else { Ok(IdVec(p)) }
    }

    pub fn from_ids(ids: &[uid_t]) -> Result<IdVec, mach_error_t> {
        let v = IdVec::new()?;
        kr(unsafe { idvec_set_ids(v.0, ids.as_ptr(), ids.len() as c_uint) })?;
        Ok(v)
    }

    pub fn as_slice(&self) -> &[uid_t] {
        let v = unsafe { &*self.0 };
        if v.ids.is_null() || v.num == 0 { &[] }
        else { unsafe { std::slice::from_raw_parts(v.ids, v.num as usize) } }
    }

    pub fn len(&self) -> usize { unsafe { (*self.0).num as usize } }
    pub fn is_empty(&self) -> bool { self.len() == 0 }

    pub fn contains(&self, id: uid_t) -> bool {
        self.as_slice().contains(&id)
    }

    pub fn add(&mut self, id: uid_t) -> Result<(), mach_error_t> {
        kr(unsafe { idvec_add(self.0, id) })
    }

    pub fn add_new(&mut self, id: uid_t) -> Result<(), mach_error_t> {
        kr(unsafe { idvec_add_new(self.0, id) })
    }

    pub fn merge(&mut self, other: &IdVec) -> Result<(), mach_error_t> {
        kr(unsafe { idvec_merge(self.0, other.0) })
    }

    pub fn clear(&mut self) { unsafe { (*self.0).num = 0; } }

    /// Puntero para pasar a funciones de C (sigue perteneciendo a este IdVec).
    pub fn as_ptr(&self) -> *mut idvec { self.0 }

    /// Cede el idvec a C (por ejemplo a iohelp_create_iouser), que lo liberará.
    pub fn into_raw(self) -> *mut idvec {
        let p = self.0;
        std::mem::forget(self);
        p
    }
}

impl Drop for IdVec {
    fn drop(&mut self) {
        unsafe { idvec_free(self.0); }
    }
}
