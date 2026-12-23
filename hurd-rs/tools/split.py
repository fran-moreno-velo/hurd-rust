#!/usr/bin/env python3
"""Divide hurd-rs en hurd-sys (FFI cruda) y hurd-rs (capa segura).

Uso: split.py ORIGEN DESTINO
  ORIGEN: árbol de hurd-rs (con src/).
  DESTINO: se crean DESTINO/hurd-sys/src y DESTINO/hurd-rs/src.

Reglas por elemento de primer nivel:
  hurd-sys : extern "C" {...}, const/type/static (salvo estáticos de Rust),
             struct/union/enum con #[repr(...)], const fn, pub use,
             impl de tipos de hurd-sys, const _: () = assert!(...)
  hurd-rs  : funciones con cuerpo, tipos de Rust sin repr, macros, el resto.
  Un elemento de hurd-rs al que hace referencia uno de hurd-sys del mismo fichero
  pasa a hurd-sys (punto fijo): p. ej. el iterador de hurd_ihash.
Después reescribe los `use` y las rutas `crate::gnumach::m::x` según el lado de x.
"""
import os
import re
import sys
import json

SRC, DST = sys.argv[1], sys.argv[2]
SPLIT_DIRS = ("gnumach", "gnuhurd")

# ------------------------------------------------------------------ léxico ----

def scan_items(text):
    """Devuelve (cabecera, [texto de elemento]).  Un elemento incluye los
    comentarios y atributos que lo preceden."""
    i, n = 0, len(text)
    items, start, depth = [], 0, 0
    header_end = None
    seen_code = False
    while i < n:
        c = text[i]
        if text.startswith("//", i):
            j = text.find("\n", i)
            j = n if j < 0 else j + 1
            i = j
            continue
        if text.startswith("/*", i):
            d, j = 1, i + 2
            while j < n and d:
                if text.startswith("/*", j): d += 1; j += 2
                elif text.startswith("*/", j): d -= 1; j += 2
                else: j += 1
            i = j
            continue
        m = re.match(r'r(#*)"', text[i:i + 10]) if c == 'r' and (i == 0 or not (text[i-1].isalnum() or text[i-1] == '_')) else None
        if m:
            close = '"' + m.group(1)
            j = text.find(close, i + len(m.group(0)))
            i = j + len(close)
            continue
        if c == 'b' and text.startswith('b"', i) and (i == 0 or not (text[i-1].isalnum() or text[i-1] == '_')):
            i += 1
            c = '"'
        if c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == '\\' else 1
            i = j + 1
            continue
        if c == "'":
            m = re.match(r"'(\\.[^']*|[^'\\])'", text[i:i + 12])
            if m:
                i += len(m.group(0))
                continue
            i += 1  # lifetime
            continue
        if not c.isspace() and depth == 0 and not seen_code:
            seen_code = True
        if c in "{[(":
            depth += 1
        elif c in "}])":
            depth -= 1
            if depth == 0 and c == "}":
                # ¿termina un elemento con bloque?  (no si sigue ';' o ',')
                k = i + 1
                while k < n and text[k] in " \t": k += 1
                if k < n and text[k] == ';':
                    i = k
                items.append(text[start:i + 1])
                start = i + 1
        elif c == ";" and depth == 0:
            items.append(text[start:i + 1])
            start = i + 1
        i += 1
    tail = text[start:]
    return items, tail


def strip_comments(s):
    s = re.sub(r"/\*.*?\*/", "", s, flags=re.S)
    s = re.sub(r"//[^\n]*", "", s)
    return s


def code_head(item):
    """Texto del elemento sin comentarios ni atributos, para clasificarlo."""
    s = strip_comments(item).strip()
    attrs = []
    while s.startswith("#"):
        m = re.match(r"#!?\[", s)
        d, j = 0, 1
        while j < len(s):
            if s[j] == '[': d += 1
            elif s[j] == ']':
                d -= 1
                if d == 0: break
            j += 1
        attrs.append(s[:j + 1])
        s = s[j + 1:].strip()
    return attrs, s


IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")


def classify(item):
    """(tipo, nombres definidos, lado propuesto, nombre del tipo para impl)."""
    attrs, h = code_head(item)
    if not h:
        return ("blank", [], None, None)
    a = " ".join(attrs)
    vis = r"(?:pub(?:\([^)]*\))?\s+)?"
    if re.match(vis + r"use\b", h):
        if h.startswith("pub"):
            return ("pubuse", [], "sys", None)
        return ("use", [], None, None)
    if re.match(r"(?:unsafe\s+)?extern\s+\"C[^\"]*\"\s*\{", h):
        names = re.findall(r"\bfn\s+(" + IDENT.pattern + ")", h)
        names += re.findall(r"\bstatic\s+(?:mut\s+)?(" + IDENT.pattern + ")", h)
        return ("extern", names, "sys", None)
    m = re.match(vis + r"(const|static)\s+(?:mut\s+)?(" + IDENT.pattern + r")\s*:", h)
    if m:
        if m.group(1) == "static" and re.search(r"Atomic|OnceLock|Mutex|RwLock|LazyLock|Cell", h):
            return ("static", [m.group(2)], "safe", None)
        return (m.group(1), [m.group(2)], "sys", None)
    if re.match(r"const\s+_\s*:", h):
        return ("assert", [], "sys", None)
    m = re.match(vis + r"type\s+(" + IDENT.pattern + ")", h)
    if m:
        return ("type", [m.group(1)], "sys", None)
    m = re.match(vis + r"(struct|union|enum)\s+(" + IDENT.pattern + ")", h)
    if m:
        side = "sys" if "repr(" in a else "safe"
        return (m.group(1), [m.group(2)], side, None)
    m = re.match(vis + r"const\s+(?:unsafe\s+)?fn\s+(" + IDENT.pattern + ")", h)
    if m:
        return ("constfn", [m.group(1)], "sys", None)
    m = re.match(vis + r"(?:unsafe\s+)?(?:extern\s+\"C[^\"]*\"\s+)?fn\s+(" + IDENT.pattern + ")", h)
    if m:
        return ("fn", [m.group(1)], "safe", None)
    m = re.match(r"(?:unsafe\s+)?impl\b(?:\s*<[^>]*>)?\s+(.*?)\s*\{", h, re.S)
    if m:
        t = m.group(1)
        if " for " in t:
            t = t.split(" for ", 1)[1]
        t = IDENT.findall(t)[0]
        return ("impl", [], None, t)
    m = re.match(r"macro_rules!\s*(" + IDENT.pattern + ")", h)
    if m:
        return ("macro", [m.group(1)], "safe", None)
    if re.match(r"mod\s+tests\b", h):
        return ("tests", [], None, None)
    return ("other", [], "safe", None)

# ---------------------------------------------------------------- recorrido ---

def rs_files(root):
    for d, _, fs in os.walk(root):
        for f in fs:
            if f.endswith(".rs"):
                yield os.path.join(d, f)


modules = {}   # "gnumach::port" -> dict
for sub in SPLIT_DIRS:
    for path in sorted(rs_files(os.path.join(SRC, "src", sub))):
        rel = os.path.relpath(path, os.path.join(SRC, "src"))
        if rel.startswith("gnuhurd/trivfs") or rel == "gnuhurd/mig_user.rs":
            continue
        mod = rel[:-3].replace(os.sep, "::")
        text = open(path, encoding="utf-8").read()
        items, tail = scan_items(text)
        parsed = []
        for it in items:
            kind, names, side, impl_ty = classify(it)
            parsed.append(dict(text=it, kind=kind, names=names, side=side, impl=impl_ty))
        modules[mod] = dict(path=rel, items=parsed, tail=tail)

# Funciones sin unsafe que reproducen macros de C: van a hurd-sys.
FORCE_SYS = {
    "gnumach::error": {"err_unix"},
    "gnumach::message": {"mach_msgh_bits", "mach_msgh_bits_remote", "mach_msgh_bits_local",
                         "mach_msgh_bits_ports", "mach_msgh_bits_other", "mach_msg_type_port_any",
                         "mach_msg_type_port_any_send", "mach_msg_type_port_any_right",
                         "mach_msg_type_unpacked_t"},
    "gnumach::mig": {"type_integer_32_1", "mig_reply_header_setup", "mig_bad_id"},
    "gnumach::port": {"mach_port_valid", "mach_port_name_valid"},
    "gnumach::task": {"mach_task_self"},
    # Funciones inline de C sobre punteros crudos (ports.h, time_value.h).
    "gnuhurd::ports": {"ports_port_notify_right", "ports_port_is_notify",
                       "ports_interrupt_self_on_port_death", "ports_notify_server_routine",
                       "ports_interrupt_server_routine"},
    "gnumach::time_value": {"mapped_time_read", "mapped_uptime_read"},
    "gnumach::vm_param": {"vm_page_size", "page_mask", "round_page", "trunc_page", "page_aligned"},
}
for mod, names in FORCE_SYS.items():
    for it in modules[mod]["items"]:
        if set(it["names"]) & names:
            it["side"] = "sys"

# Punto fijo por módulo.
for mod, M in modules.items():
    its = M["items"]
    local = {}
    for k, it in enumerate(its):
        for nm in it["names"]:
            local[nm] = k
    changed = True
    while changed:
        changed = False
        for it in its:
            if it["kind"] == "impl":
                k = local.get(it["impl"])
                side = its[k]["side"] if k is not None else "safe"
                if it["side"] != side:
                    it["side"] = side; changed = True
            if it["kind"] == "tests":
                pass
        # Lo que referencia hurd-sys tiene que estar en hurd-sys.
        for it in its:
            if it["side"] != "sys":
                continue
            for tok in set(IDENT.findall(strip_comments(it["text"]))):
                k = local.get(tok)
                if k is not None and its[k]["side"] == "safe" and its[k]["kind"] not in ("fn",):
                    its[k]["side"] = "sys"; changed = True
                elif k is not None and its[k]["side"] == "safe" and its[k]["kind"] == "fn" \
                        and it["kind"] in ("impl", "constfn"):
                    its[k]["side"] = "sys"; changed = True
        # Las impl de tipos que han cambiado de lado.
    for it in its:
        if it["kind"] == "tests":
            toks = set(IDENT.findall(strip_comments(it["text"])))
            sides = {its[local[t]]["side"] for t in toks if t in local}
            it["side"] = "safe" if "safe" in sides else "sys"
        if it["kind"] in ("use", "blank"):
            it["side"] = "both"

# Tabla de símbolos: (módulo, nombre) -> lado.
symtab = {}
for mod, M in modules.items():
    for it in M["items"]:
        for nm in it["names"]:
            symtab[(mod, nm)] = it["side"]
        if it["kind"] == "pubuse":
            for nm in re.findall(r"\b(" + IDENT.pattern + r")\b", code_head(it["text"])[1]):
                symtab.setdefault((mod, nm), "sys")
# lib.rs: getpid, perror -> sys
symtab[("", "getpid")] = "sys"
symtab[("", "perror")] = "sys"

sys_mods = {m for m in modules if any(it["side"] == "sys" for it in modules[m]["items"])}
safe_mods = {m for m in modules if any(it["side"] == "safe" for it in modules[m]["items"])}

# ------------------------------------------------------------ rutas y use ----

def parse_use_tree(s):
    """'a::b::{c, d::{e as f}, *}' -> [(['a','b','c'], None), ...]"""
    s = s.strip()
    out = []
    def rec(prefix, s):
        s = s.strip()
        if not s:
            return
        # separar por comas de primer nivel
        parts, d, cur = [], 0, ""
        for ch in s:
            if ch == "{": d += 1
            if ch == "}": d -= 1
            if ch == "," and d == 0:
                parts.append(cur); cur = ""
            else:
                cur += ch
        parts.append(cur)
        if len(parts) > 1:
            for p in parts:
                rec(prefix, p)
            return
        s = parts[0].strip()
        if not s:
            return
        m = re.match(r"^(.*?)::\{(.*)\}$", s, re.S)
        if m and "{" not in m.group(1):
            rec(prefix + [x for x in m.group(1).split("::") if x], m.group(2))
            return
        if s.startswith("{") and s.endswith("}"):
            rec(prefix, s[1:-1]); return
        alias = None
        m = re.match(r"^(.*?)\s+as\s+(\w+)$", s, re.S)
        if m:
            s, alias = m.group(1).strip(), m.group(2)
        out.append((prefix + [x.strip() for x in s.split("::") if x.strip()], alias))
    rec([], s)
    return out


def side_of(segs):
    """segs empieza por 'gnumach'/'gnuhurd'.  Devuelve 'sys', 'safe' o 'both'."""
    if "::".join(segs[:2]) not in modules:
        return "safe"            # trivfs, mig_user: solo en hurd-rs
    if len(segs) >= 3:
        mod = "::".join(segs[:2])
        name = segs[2]
        if name == "*":
            a, b = mod in sys_mods, mod in safe_mods
            return "both" if a and b else ("sys" if a else "safe")
        return symtab.get((mod, name), "safe" if mod in safe_mods else "sys")
    if len(segs) == 2:
        mod = "::".join(segs)
        a, b = mod in sys_mods, mod in safe_mods
        return "both" if a and b else ("sys" if a else "safe")
    return "both"


def render_use(vis, root, leaves):
    """Agrupa hojas [(segs, alias)] por módulo."""
    groups = {}
    for segs, alias in leaves:
        key = "::".join(segs[:-1])
        leaf = segs[-1] + (f" as {alias}" if alias else "")
        groups.setdefault(key, []).append(leaf)
    lines = []
    for key, ls in groups.items():
        ls = list(dict.fromkeys(ls))
        path = f"{root}::{key}" if key else root
        if len(ls) == 1:
            lines.append(f"{vis}use {path}::{ls[0]};")
            continue
        one = f"{vis}use {path}::{{{', '.join(ls)}}};"
        if len(one) <= 96:
            lines.append(one)
            continue
        # Como rustfmt: una lista partida en líneas de hasta 96 columnas.
        out, cur = [f"{vis}use {path}::{{"], "   "
        for x in ls:
            piece = f" {x},"
            if len(cur) + len(piece) > 96:
                out.append(cur)
                cur = "   "
            cur += piece
        out.append(cur)
        out.append("};")
        lines.append("\n".join(out))
    return lines


def rewrite_use(stmt, here, from_crate):
    """here: 'sys' | 'safe' | 'ext'.  from_crate: prefijo con el que se escribe
    el crate original ('crate' dentro de hurd-rs, 'hurd_rs' fuera)."""
    m = re.match(r"^(\s*(?:pub(?:\([^)]*\))?\s+)?)use\s+(.*);\s*$", stmt, re.S)
    if not m:
        return stmt
    vis, tree = m.group(1), m.group(2).strip()
    if not tree.startswith(from_crate + "::"):
        if from_crate == "crate" and tree.startswith("crate::{"):
            pass
        else:
            return stmt
    leaves = parse_use_tree(tree)
    keep_other, sys_l, safe_l = [], [], []
    for segs, alias in leaves:
        if segs[0] != from_crate:
            keep_other.append((segs, alias)); continue
        rest = segs[1:]
        if not rest or rest[0] not in SPLIT_DIRS and not (rest[0] in ("getpid", "perror")):
            safe_l.append((rest, alias)); continue
        if rest[0] in ("getpid", "perror"):
            sys_l.append((rest, alias)); continue
        s = side_of(rest)
        if s in ("sys", "both"): sys_l.append((rest, alias))
        if s in ("safe", "both"): safe_l.append((rest, alias))
    out = []
    sys_root = "crate" if here == "sys" else "hurd_sys"
    safe_root = "crate" if here == "safe" else "hurd_rs"
    if sys_l:
        out += render_use(vis, sys_root, sys_l)
    if safe_l and here != "sys":
        out += render_use(vis, safe_root, safe_l)
    if keep_other:
        out += render_use(vis, "", keep_other)
    indent = re.match(r"^\s*", stmt).group(0).replace("\n", "")
    res = []
    for l in out:
        res += [indent + x if not x.startswith(" ") else indent + x for x in l.split("\n")]
    return "\n".join(res) if res else ""


PATH_RE = re.compile(r"\b(crate|hurd_rs)::(gnumach|gnuhurd)::(\w+)::(\w+)")


def rewrite_paths(code, here, from_crate):
    def rep(m):
        if m.group(1) != from_crate:
            return m.group(0)
        s = side_of([m.group(2), m.group(3), m.group(4)])
        if s == "sys" or (s == "both"):
            root = "crate" if here == "sys" else "hurd_sys"
        else:
            root = "crate" if here == "safe" else "hurd_rs"
        return f"{root}::{m.group(2)}::{m.group(3)}::{m.group(4)}"
    return PATH_RE.sub(rep, code)


USE_RE = re.compile(r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?use\s+[^;]*;")


def rewrite_text(text, here, from_crate):
    text = USE_RE.sub(lambda m: rewrite_use(m.group(0), here, from_crate), text)
    text = rewrite_paths(text, here, from_crate)
    if here != "sys":
        text = re.sub(r"\b" + from_crate + r"::(getpid|perror)\b", r"hurd_sys::\1", text)
    return text

# ------------------------------------------------------------------ salida ----

def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    open(path, "w", encoding="utf-8").write(text)


SYS = os.path.join(DST, "hurd-sys", "src")
SAFE = os.path.join(DST, "hurd-rs", "src")

report = {"sys_only": [], "safe_only": [], "both": [], "moved_to_sys": []}
for mod, M in sorted(modules.items()):
    its = M["items"]
    for want, root, here in (("sys", SYS, "sys"), ("safe", SAFE, "safe")):
        parts = []
        for it in its:
            if it["side"] == want or it["side"] == "both":
                t = it["text"]
                if it["kind"] in ("use", "pubuse"):
                    t = rewrite_text(t, here, "crate")
                    if not strip_comments(t).strip():
                        continue
                else:
                    t = rewrite_paths(t, here, "crate")
                    if want == "sys" and it["kind"] == "extern":
                        # Todo símbolo externo es público en hurd-sys.
                        t = re.sub(r"(?m)^(\s*)(static|fn)\b", r"\1pub \2", t)
                parts.append(t)
        has = any(it["side"] == want for it in its)
        if not has:
            continue
        body = "".join(parts) + M["tail"]
        crate_name = "hurd_sys" if want == "sys" else "hurd_rs"
        def banner(m):
            new = f"// {crate_name}::{mod}"
            old = m.group(0)
            if old.rstrip().endswith("//") and len(old) > len(new) + 3:
                return new + " " * (len(old) - len(new) - 2) + "//"
            return new + old[len(f"// crate::{mod}"):]
        body = re.sub(r"(?m)^// crate::" + re.escape(mod) + r"\b.*$", banner, body, count=1)
        if want == "safe" and mod in sys_mods:
            # Tras el bloque de comentarios inicial: lo crudo del mismo módulo.
            lines = body.lstrip("\n").split("\n")
            k = 0
            while k < len(lines) and lines[k].startswith("//"):
                k += 1
            glob = ["", f"use hurd_sys::{mod}::*;"]
            body = "\n".join(lines[:k] + glob + lines[k:])
        write(os.path.join(root, M["path"]), body.lstrip("\n") + ("" if body.endswith("\n") else "\n"))
    kinds = (mod in sys_mods, mod in safe_mods)
    report["both" if all(kinds) else ("sys_only" if kinds[0] else "safe_only")].append(mod)
    for it in its:
        if it["side"] == "sys" and it["kind"] in ("fn", "struct", "enum", "union") and "repr(" not in it["text"]:
            report["moved_to_sys"].append(f"{mod}::{','.join(it['names'])} ({it['kind']})")

# Ficheros de módulos (gnumach.rs, gnuhurd.rs) con solo los submódulos existentes.
for sub in SPLIT_DIRS:
    for root, mods in ((SYS, sys_mods), (SAFE, safe_mods)):
        names = sorted(m.split("::")[1] for m in mods if m.startswith(sub + "::"))
        names = [n for n in names if n != "mig_user"]
        if sub == "gnuhurd" and root == SAFE:
            extra = '\n#[cfg(feature = "trivfs")]\npub mod trivfs;\n\n#[cfg(feature = "trivfs")]\npub mod mig_user;\n'
        else:
            extra = ""
        lines = []
        for n in names:
            if root == SAFE and sub == "gnuhurd" and n == "mig_user":
                continue
            lines.append(f"pub mod {n};")
        write(os.path.join(root, sub + ".rs"), "\n".join(lines) + "\n" + extra)

report["other"] = [f"{m}: {code_head(it['text'])[1][:60]!r}" for m, M in modules.items()
                   for it in M["items"] if it["kind"] == "other"]
json.dump(dict(report=report, symtab={f"{k[0]}::{k[1]}": v for k, v in symtab.items()}),
          open(os.path.join(DST, "split-report.json"), "w"), indent=1, ensure_ascii=False)
print(json.dumps(report, indent=1, ensure_ascii=False))

# ------------------------------------------- rawtrans, trivfs, lib.rs, Cargo ----

def copy_rewritten(src_rel, here="safe"):
    s = os.path.join(SRC, "src", src_rel)
    if os.path.isdir(s):
        for p in rs_files(s):
            copy_rewritten(os.path.relpath(p, os.path.join(SRC, "src")), here)
        return
    text = open(s, encoding="utf-8").read()
    write(os.path.join(SAFE, src_rel), rewrite_text(text, here, "crate"))

copy_rewritten("rawtrans")
copy_rewritten("gnuhurd/trivfs")
copy_rewritten("gnuhurd/trivfs.rs")
copy_rewritten("gnuhurd/mig_user.rs")

write(os.path.join(SYS, "lib.rs"), '''//! hurd-sys: declaraciones FFI crudas de GNU Mach y del Hurd.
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
''')

write(os.path.join(SAFE, "lib.rs"), '''//! hurd-rs: capa segura sobre `hurd-sys`.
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
''')

write(os.path.join(DST, "Cargo.toml"), '''[workspace]
members = ["hurd-sys", "hurd-rs"]
resolver = "3"
''')
write(os.path.join(DST, "hurd-sys", "Cargo.toml"), '''[package]
name = "hurd-sys"
version = "0.1.0"
edition = "2024"
description = "Declaraciones FFI crudas de GNU Mach y del Hurd"

[dependencies]
libc = "0.2.175"
''')
write(os.path.join(DST, "hurd-rs", "Cargo.toml"), '''[package]
name = "hurd-rs"
version = "0.2.0"
edition = "2024"
description = "Capa segura sobre hurd-sys: envoltorios, rawtrans"

[dependencies]
hurd-sys = { path = "../hurd-sys" }
errno = "0.2.8"
libc = "0.2.175"

[features]
default = []
trivfs = []
''')

# --------------------------------------------- otros proyectos (hurd-sound) ----
for ext in sys.argv[3:]:
    for sub in ("src", "examples", "tests", "benches"):
        d = os.path.join(ext, sub)
        if not os.path.isdir(d):
            continue
        for p in rs_files(d):
            t = open(p, encoding="utf-8").read()
            n = rewrite_text(t, "ext", "hurd_rs")
            if n != t:
                open(p, "w", encoding="utf-8").write(n)
                print("reescrito", os.path.relpath(p, ext))
