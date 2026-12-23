//! hurd-rs: capa segura sobre `hurd-sys`.
//!
//! Envoltorios con `Result` de las llamadas de GNU Mach y del Hurd, tipos de Rust
//! que gestionan recursos (`IdVec`, `MappedTime`...), y `rawtrans` (translators y
//! RPC sin MIG).  Las declaraciones crudas están en `hurd_sys`; este crate no las
//! reexporta.
#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]
#![allow(unsafe_op_in_unsafe_fn)]

pub mod gnumach;
pub mod gnuhurd;
pub mod rawtrans;

#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => {
        if $crate::gnuhurd::trivfs::dynamic::DEBUG_ENABLED.load(::std::sync::atomic::Ordering::Relaxed) {
            ::std::eprintln!($($arg)*);
        }
    };
}
