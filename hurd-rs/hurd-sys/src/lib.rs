//! hurd-sys: declaraciones FFI crudas de GNU Mach y del Hurd.
//!
//! Solo tipos, constantes, estructuras `#[repr(C)]`, bloques `extern "C"` y los
//! accesores que reproducen macros de C (p. ej. los campos de bits de
//! `mach_msg_type_t`).  Nada de lo de aquí comprueba nada: todo lo que toca el
//! núcleo es `unsafe`.  La capa segura está en el crate `hurd-rs`.
#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]
#![allow(unsafe_op_in_unsafe_fn)]
#![allow(clippy::missing_safety_doc)]

pub mod gnumach;
pub mod gnuhurd;

use std::ffi::c_int;

unsafe extern "C" {
    pub fn getpid() -> c_int;
    pub fn perror(s: *const std::ffi::c_char);
}
