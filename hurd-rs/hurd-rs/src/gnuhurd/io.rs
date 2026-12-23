//===========================================================================//
// hurd_rs::gnuhurd::io                                                      //
//---------------------------------------------------------------------------//
// From github - gnuhurd                                                     //
//===========================================================================//

use hurd_sys::gnuhurd::io::*;



use hurd_sys::gnumach::error::mach_error_t;

/// Estado del objeto (io_stat).
pub fn io_stat_info(io: io_t) -> Result<io_statbuf_t, mach_error_t> {
    let mut st = std::mem::MaybeUninit::<io_statbuf_t>::zeroed();
    let err = unsafe { io_stat(io, st.as_mut_ptr()) };
    if err == 0 { Ok(unsafe { st.assume_init() }) } else { Err(err) }
}

