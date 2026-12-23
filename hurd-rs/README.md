# hurd-rs: dos capas

Workspace con dos crates:

| Crate | Contenido | Dependencias |
|---|---|---|
| `hurd-sys` | FFI cruda de GNU Mach y del Hurd: tipos, constantes, `#[repr(C)]`, bloques `extern "C"`, y los equivalentes de macros y funciones `inline` de C (`mach_task_self`, `MACH_MSGH_BITS`, `round_page`, `ports_port_notify_right`...). | `libc` |
| `hurd-rs` | Capa segura: envoltorios que devuelven `Result`, tipos de Rust que gestionan recursos (`IdVec`, `MappedTime`...), `rawtrans` (translators y RPC sin MIG) y `trivfs` (tras la feature `trivfs`). | `hurd-sys`, `libc`, `errno` |

Los dos mantienen la misma estructura de módulos (`gnumach::port`, `gnuhurd::io`...).
Un módulo puede existir en los dos: en `hurd_sys::gnumach::port` están las
declaraciones y en `hurd_rs::gnumach::port` los envoltorios. `hurd-rs` **no
reexporta** `hurd-sys`: quien use lo crudo lo importa de `hurd_sys`.

```toml
[dependencies]
hurd-sys = { path = "../hurd-rs/hurd-sys" }
hurd-rs  = { path = "../hurd-rs/hurd-rs" }
```

```rust
use hurd_sys::gnumach::port::{mach_port_t, MACH_PORT_NULL};   // crudo
use hurd_rs::gnumach::port::port_get_receive_status;           // seguro
use hurd_rs::rawtrans::{RawServer, RawTranslator};
```

## Regla de reparto

- **`hurd-sys`**: `extern "C" {...}` (todos sus símbolos públicos), `const`, `type`,
  `static` de C, `struct`/`union`/`enum` con `#[repr(...)]` y sus `impl`, `const fn`,
  `pub use` de tipos, y funciones que reproducen macros o `inline` de C. Las
  `impl` de un tipo van con el tipo (Rust no permite otra cosa).
- **`hurd-rs`**: funciones con lógica (envoltorios, implementaciones en Rust),
  tipos de Rust sin `repr`, estáticos atómicos, macros, `rawtrans` y `trivfs`.

## Cómo se hizo

`tools/split.py` hace el reparto automáticamente sobre el árbol anterior y
reescribe los `use` y las rutas `crate::gnumach::m::x` según el crate donde quedó
`x`. La lista de funciones que se pasaron a mano a `hurd-sys` está al principio del
script (`FORCE_SYS`). `tools/split-report.json` tiene la tabla resultante
(símbolo → crate). El script también reescribió hurd-sound:

```
python3 tools/split.py ARBOL_ANTERIOR SALIDA [PROYECTO_QUE_USA_HURD_RS ...]
```

## trivfs

No se ha dividido: está tal cual en `hurd-rs/src/gnuhurd/trivfs` (con
`gnuhurd/mig_user.rs`), solo con los `use` reescritos. Esta copia es antigua y ya
no compilaba antes de la división (29 errores con `--features trivfs`, los mismos
antes y después). La división de trivfs se hará al fusionar con su versión actual.
