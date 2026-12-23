//===========================================================================//
// hurd_rs::gnuhurd::process                                                 //
//---------------------------------------------------------------------------//
// From hurd/process.defs (subsystem process 24000) - stubs de cliente       //
// (libhurduser) y getproc() de glibc <hurd.h>                               //
//===========================================================================//
// Ver las convenciones de MIG en auth.rs.  "out pidarray_t, dealloc" es
// (pid_t **, Cnt *) con la regla habitual de memoria fuera de línea.

use hurd_sys::gnuhurd::process::*;

use libc::pid_t;
use hurd_sys::gnuhurd::types::process_t;
use hurd_sys::gnumach::kern_return::kern_return_t;

//---------------------------------------------------------------------------//
// Safe wrappers                                                             //
//---------------------------------------------------------------------------//

/// (pid, ppid, huérfano) del proceso.
pub fn proc_pids(process: process_t) -> Result<(pid_t, pid_t, bool), kern_return_t> {
    let (mut pid, mut ppid, mut orphaned) = (0, 0, 0);
    let err = unsafe { proc_getpids(process, &mut pid, &mut ppid, &mut orphaned) };
    if err == 0 { Ok((pid, ppid, orphaned != 0)) } else { Err(err) }
}
