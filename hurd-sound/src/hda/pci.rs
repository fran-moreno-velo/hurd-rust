//===================================================================================//
// hda::pci: acceso a un dispositivo PCI a través de ficheros                        //
//===================================================================================//
//
// En el Hurd, el pci-arbiter publica cada función PCI como un directorio:
//   /servers/bus/pci/DOMINIO/BUS/DISPOSITIVO/FUNCION/{config,region0,...}
// `config` se lee y escribe con pread/pwrite y `regionN` se mapea con mmap.
//
// Linux tiene lo mismo en /sys/bus/pci/devices/DDDD:BB:DD.F/{config,resource0}, así
// que este código también sirve para probar allí (con snd_hda_intel descargado).
// Hace falta ser root en los dos casos.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use crate::{Error, Result};

pub const HURD_PCI: &str = "/servers/bus/pci";
pub const LINUX_PCI: &str = "/sys/bus/pci/devices";

// Espacio de configuración.
pub const CFG_VENDOR: u64 = 0x00;
pub const CFG_DEVICE: u64 = 0x02;
pub const CFG_COMMAND: u64 = 0x04;
pub const CFG_REVISION: u64 = 0x08;
pub const CFG_CLASS: u64 = 0x09; // prog-if, subclase, clase (3 bytes)
pub const CFG_BAR0: u64 = 0x10;
pub const CFG_SUBSYS_VENDOR: u64 = 0x2c;
pub const CFG_SUBSYS_ID: u64 = 0x2e;
pub const CFG_INT_LINE: u64 = 0x3c;
pub const CFG_INT_PIN: u64 = 0x3d;

pub const CMD_MEMORY: u16 = 1 << 1;
pub const CMD_BUS_MASTER: u16 = 1 << 2;
pub const CMD_INTX_DISABLE: u16 = 1 << 10;

fn io(what: &Path, e: std::io::Error) -> Error {
    Error::Backend(format!("{}: {e}", what.display()))
}

pub struct PciDev {
    dir: PathBuf,
    config: File,
}

impl PciDev {
    pub fn open(dir: &Path) -> Result<PciDev> {
        let p = dir.join("config");
        let config = OpenOptions::new().read(true).write(true).open(&p).map_err(|e| io(&p, e))?;
        Ok(PciDev { dir: dir.to_path_buf(), config })
    }

    pub fn dir(&self) -> &Path { &self.dir }

    /// Busca la primera función con esa clase y subclase (0x04/0x03 = HDA).
    pub fn find_class(class: u8, subclass: u8) -> Result<PathBuf> {
        let mut found = Vec::new();
        if Path::new(HURD_PCI).is_dir() {
            // DOMINIO/BUS/DISPOSITIVO/FUNCION
            for d in sub(Path::new(HURD_PCI)) { for b in sub(&d) { for s in sub(&b) { for f in sub(&s) {
                found.push(f);
            }}}}
        } else {
            found.extend(sub(Path::new(LINUX_PCI)));
        }
        for dir in found {
            let Ok(cfg) = File::open(dir.join("config")) else { continue };
            let mut c = [0u8; 2];
            if cfg.read_exact_at(&mut c, 0x0a).is_ok() && c[1] == class && c[0] == subclass {
                return Ok(dir);
            }
        }
        Err(Error::Backend(format!(
            "no hay ningún dispositivo PCI de clase {class:02x}{subclass:02x} en {} ni en {}",
            HURD_PCI, LINUX_PCI)))
    }

    pub fn read8(&self, off: u64) -> Result<u8> {
        let mut b = [0u8; 1];
        self.config.read_exact_at(&mut b, off).map_err(|e| io(&self.dir, e))?;
        Ok(b[0])
    }
    pub fn read16(&self, off: u64) -> Result<u16> {
        let mut b = [0u8; 2];
        self.config.read_exact_at(&mut b, off).map_err(|e| io(&self.dir, e))?;
        Ok(u16::from_le_bytes(b))
    }
    pub fn read32(&self, off: u64) -> Result<u32> {
        let mut b = [0u8; 4];
        self.config.read_exact_at(&mut b, off).map_err(|e| io(&self.dir, e))?;
        Ok(u32::from_le_bytes(b))
    }
    pub fn write8(&self, off: u64, v: u8) -> Result<()> {
        self.config.write_all_at(&[v], off).map_err(|e| io(&self.dir, e))
    }
    pub fn write16(&self, off: u64, v: u16) -> Result<()> {
        self.config.write_all_at(&v.to_le_bytes(), off).map_err(|e| io(&self.dir, e))
    }

    /// Offset de la capacidad PCI `id` (0x10 = PCI Express), si la tiene.
    pub fn find_capability(&self, id: u8) -> Result<Option<u64>> {
        if self.read16(0x06)? & (1 << 4) == 0 {
            return Ok(None); // sin lista de capacidades
        }
        let mut p = (self.read8(0x34)? & 0xfc) as u64;
        for _ in 0..48 { // evita bucles en listas corruptas
            if p < 0x40 { break; }
            if self.read8(p)? == id { return Ok(Some(p)); }
            p = (self.read8(p + 1)? & 0xfc) as u64;
        }
        Ok(None)
    }

    /// Lee, aplica `mask`/`value` y escribe un byte del espacio de configuración.
    pub fn update8(&self, off: u64, mask: u8, value: u8) -> Result<(u8, u8)> {
        let old = self.read8(off)?;
        let new = (old & !mask) | (value & mask);
        if new != old { self.write8(off, new)?; }
        Ok((old, self.read8(off)?))
    }

    /// Mapea la región (BAR) `n`: "regionN" en el Hurd, "resourceN" en Linux.
    pub fn map_region(&self, n: u32, len: usize) -> Result<Mmio> {
        let mut last = None;
        for name in [format!("region{n}"), format!("resource{n}")] {
            let p = self.dir.join(&name);
            match OpenOptions::new().read(true).write(true).open(&p) {
                Ok(f) => return Mmio::map(&f, len).map_err(|e| io(&p, e)),
                Err(e) => last = Some(io(&p, e)),
            }
        }
        Err(last.unwrap())
    }
}

fn sub(p: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(p).into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.is_dir()).collect();
    v.sort();
    v
}

/// Registros mapeados en memoria.  Todos los accesos son volátiles y con el ancho
/// pedido (el HDA exige accesos de 8, 16 o 32 bits según el registro).
pub struct Mmio {
    ptr: *mut u8,
    len: usize,
}

// El mapeo es de todo el proceso; quien lo usa coordina el acceso.
unsafe impl Send for Mmio {}

impl Mmio {
    fn map(f: &File, len: usize) -> std::io::Result<Mmio> {
        // SAFETY: mapeo nuevo de un fichero abierto; se comprueba MAP_FAILED.
        let p = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE,
                       libc::MAP_SHARED, f.as_raw_fd(), 0)
        };
        if p == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Mmio { ptr: p as *mut u8, len })
    }

    pub fn len(&self) -> usize { self.len }
    /// Dirección del mapeo (para dma_guard).
    pub fn as_ptr(&self) -> *mut u8 { self.ptr }
    pub fn is_empty(&self) -> bool { self.len == 0 }

    fn at<T>(&self, off: usize) -> *mut T {
        assert!(off + std::mem::size_of::<T>() <= self.len && off % std::mem::size_of::<T>() == 0,
                "acceso MMIO fuera de rango o desalineado: {off:#x}");
        // SAFETY: dentro del mapeo, comprobado arriba.
        unsafe { self.ptr.add(off) as *mut T }
    }

    // SAFETY de todos: puntero dentro del mapeo y alineado (at lo comprueba).
    pub fn r8(&self, off: usize) -> u8 { unsafe { self.at::<u8>(off).read_volatile() } }
    pub fn r16(&self, off: usize) -> u16 { unsafe { self.at::<u16>(off).read_volatile() } }
    pub fn r32(&self, off: usize) -> u32 { unsafe { self.at::<u32>(off).read_volatile() } }
    pub fn w8(&self, off: usize, v: u8) { unsafe { self.at::<u8>(off).write_volatile(v) } }
    pub fn w16(&self, off: usize, v: u16) { unsafe { self.at::<u16>(off).write_volatile(v) } }
    pub fn w32(&self, off: usize, v: u32) { unsafe { self.at::<u32>(off).write_volatile(v) } }
}

impl Drop for Mmio {
    fn drop(&mut self) {
        // SAFETY: ptr/len vienen de nuestro mmap.
        unsafe { libc::munmap(self.ptr as *mut std::ffi::c_void, self.len); }
    }
}
