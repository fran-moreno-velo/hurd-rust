//===========================================================================//
// hurd_rs::gnumach::host                                                    //
//---------------------------------------------------------------------------//
// From gnumach                                                              //
// include/mach/time_value.h                                                 //
// include/mach/host_info.h   (VERIFICAR: flavors y campos)                  //
// include/mach/mach_host.defs                                               //
//===========================================================================//

use hurd_sys::gnumach::host::*;

use hurd_sys::gnumach::kern_return::kern_return_t;

//---------------------------------------------------------------------------//
// Envolturas seguras                                                        //
//---------------------------------------------------------------------------//

/// Hora actual con resolución de nanosegundos (RPC al núcleo).
pub fn host_time64(host: host_t) -> Result<time_value64_t, kern_return_t> {
    let mut t = time_value64_t::default();
    let err = unsafe { host_get_time64(host, &mut t) };
    if err == 0 { Ok(t) } else { Err(err) }
}

/// Tiempo desde el arranque (RPC al núcleo).
pub fn host_uptime64(host: host_t) -> Result<time_value64_t, kern_return_t> {
    let mut t = time_value64_t::default();
    let err = unsafe { host_get_uptime64(host, &mut t) };
    if err == 0 { Ok(t) } else { Err(err) }
}

pub fn host_basic_info(host: host_t) -> Result<host_basic_info_data_t, kern_return_t> {
    let mut info = host_basic_info_data_t::default();
    let mut cnt = HOST_BASIC_INFO_COUNT;
    let err = unsafe {
        host_info(host, HOST_BASIC_INFO, &mut info as *mut _ as host_info_t, &mut cnt)
    };
    if err == 0 { Ok(info) } else { Err(err) }
}

pub fn host_kernel_version(host: host_t) -> Result<String, kern_return_t> {
    let mut buf: kernel_version_t = [0; KERNEL_VERSION_MAX];
    let err = unsafe { host_get_kernel_version(host, buf.as_mut_ptr()) };
    if err != 0 { return Err(err); }
    buf[KERNEL_VERSION_MAX - 1] = 0;
    let s = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
    Ok(s.to_string_lossy().into_owned())
}
