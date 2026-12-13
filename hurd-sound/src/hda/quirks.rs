//===================================================================================//
// hda::quirks: diferencias entre controladores HDA                                  //
//===================================================================================//
//
// Todos los controladores HDA comparten el modelo de registros, pero no todos
// hacen igual dos cosas que el driver necesita:
//
//  - Coherencia del DMA ("snoop").  Nuestra memoria DMA es memoria normal con
//    caché (vm_allocate_contiguous).  Si el controlador lee sin pasar por la caché
//    (no-snoop), puede reproducir datos viejos o escribir la captura donde la CPU
//    no la ve: chasquidos y ruido.  Hay que pedirle que haga snoop.
//  - Posición del DMA.  LPIB es un registro; el buffer de posición es una zona de
//    memoria que el controlador actualiza él mismo (más barato de leer y, en
//    muchos chips, más fiel a lo que de verdad ha salido).  En algunos chips el
//    buffer no funciona; en otros, LPIB.
//
// Las reglas y registros son los del driver snd_hda_intel de Linux
// (sound/pci/hda/hda_intel.c: azx_init_pci, check_position_fix, azx_position_ok).

use super::pci::PciDev;
use crate::Result;

pub const VENDOR_INTEL: u16 = 0x8086;
pub const VENDOR_ATI: u16 = 0x1002;
pub const VENDOR_AMD: u16 = 0x1022;
pub const VENDOR_NVIDIA: u16 = 0x10de;
pub const VENDOR_VIA: u16 = 0x1106;
pub const VENDOR_CREATIVE: u16 = 0x1102;
pub const VENDOR_CMEDIA: u16 = 0x13f6;

// Registros de configuración específicos (hda_intel.c).
pub const INTEL_TCSEL: u64 = 0x44;
pub const ATI_SB450_MISC_CNTR2: u64 = 0x42;
pub const ATI_SB450_ENABLE_SNOOP: u8 = 0x02;
pub const NVIDIA_TRANSREG: u64 = 0x4e;
pub const NVIDIA_ENABLE_COHBITS: u8 = 0x0f;
pub const NVIDIA_ISTRM_COH: u64 = 0x4d;
pub const NVIDIA_OSTRM_COH: u64 = 0x4c;
pub const NVIDIA_ENABLE_COHBIT: u8 = 0x01;
/// PCI Express Device Control: bit 11 = "Enable No Snoop".  En los Intel PCH es el
/// registro que Linux llama INTEL_SCH_HDA_DEVC (0x78), con el bit NOSNOOP.
pub const PCIE_CAP_ID: u8 = 0x10;
pub const PCIE_DEVCTL: u64 = 0x08;
pub const PCIE_DEVCTL_NOSNOOP: u16 = 1 << 11;

/// Cómo se ajusta la coherencia del DMA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snoop {
    /// Solo el bit "Enable No Snoop" de PCI Express (si el dispositivo lo tiene).
    Pcie,
    /// ATI SB450 a SB900, AMD Hudson y Stoney: registro 0x42.
    Ati,
    /// NVIDIA: registros de coherencia 0x4c a 0x4e.
    Nvidia,
}

/// Cómo se lee la posición del DMA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    /// Registro LPIB del stream.
    Lpib,
    /// Buffer de posición en memoria, comprobado en la primera interrupción
    /// (si da 0 o 0xffffffff se pasa a LPIB, como Linux).
    PosBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quirks {
    pub snoop: Snoop,
    pub position: Position,
    /// Poner TCSEL a TC0 (controladores Intel).
    pub tcsel: bool,
}

impl Quirks {
    pub fn for_device(vendor: u16, device: u16) -> Quirks {
        let ati_sb = matches!((vendor, device),
            (VENDOR_ATI, 0x437b) | (VENDOR_ATI, 0x4383) | (VENDOR_AMD, 0x780d) | (VENDOR_AMD, 0x157a));
        let snoop = if ati_sb { Snoop::Ati }
                    else if vendor == VENDOR_NVIDIA { Snoop::Nvidia }
                    else { Snoop::Pcie };
        // Linux usa LPIB (o variantes basadas en LPIB) en: ATI/AMD (SB y HDMI),
        // VIA, Creative, C-Media e Intel Poulsbo (0x811b).
        let lpib = matches!(vendor, VENDOR_ATI | VENDOR_AMD | VENDOR_VIA | VENDOR_CREATIVE | VENDOR_CMEDIA)
            || (vendor, device) == (VENDOR_INTEL, 0x811b);
        Quirks {
            snoop,
            position: if lpib { Position::Lpib } else { Position::PosBuf },
            tcsel: vendor == VENDOR_INTEL,
        }
    }
}

/// Prepara el espacio de configuración: memoria y bus master, sin INTx
/// deshabilitado, TCSEL y snoop.  Devuelve los ajustes y una línea por cambio.
pub fn init_pci(dev: &PciDev) -> Result<(Quirks, Vec<String>)> {
    use super::pci::*;
    let (vendor, device) = (dev.read16(CFG_VENDOR)?, dev.read16(CFG_DEVICE)?);
    let q = Quirks::for_device(vendor, device);
    let mut log = Vec::new();

    let cmd = dev.read16(CFG_COMMAND)?;
    let want = (cmd | CMD_MEMORY | CMD_BUS_MASTER) & !CMD_INTX_DISABLE;
    if want != cmd {
        dev.write16(CFG_COMMAND, want)?;
        log.push(format!("COMMAND {cmd:#06x} -> {:#06x}", dev.read16(CFG_COMMAND)?));
    }
    if q.tcsel {
        let (o, n) = dev.update8(INTEL_TCSEL, 0x07, 0)?;
        if o != n { log.push(format!("TCSEL {o:#04x} -> {n:#04x}")); }
    }

    // PCI Express: que el controlador no use transacciones no-snoop.
    if let Some(cap) = dev.find_capability(PCIE_CAP_ID)? {
        let off = cap + PCIE_DEVCTL;
        let v = dev.read16(off)?;
        if v & PCIE_DEVCTL_NOSNOOP != 0 {
            dev.write16(off, v & !PCIE_DEVCTL_NOSNOOP)?;
            log.push(format!("PCIe DevCtl {:#06x} -> {:#06x} (sin no-snoop)", v, dev.read16(off)?));
        }
    }
    match q.snoop {
        Snoop::Pcie => {}
        Snoop::Ati => {
            let (o, n) = dev.update8(ATI_SB450_MISC_CNTR2, 0x07, ATI_SB450_ENABLE_SNOOP)?;
            if o != n { log.push(format!("ATI snoop {o:#04x} -> {n:#04x}")); }
        }
        Snoop::Nvidia => {
            for (off, mask, val) in [(NVIDIA_TRANSREG, 0x0f, NVIDIA_ENABLE_COHBITS),
                                     (NVIDIA_ISTRM_COH, 0x01, NVIDIA_ENABLE_COHBIT),
                                     (NVIDIA_OSTRM_COH, 0x01, NVIDIA_ENABLE_COHBIT)] {
                let (o, n) = dev.update8(off, mask, val)?;
                if o != n { log.push(format!("NVIDIA {off:#04x} {o:#04x} -> {n:#04x}")); }
            }
        }
    }
    Ok((q, log))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_devices() {
        let ich7 = Quirks::for_device(VENDOR_INTEL, 0x27d8);
        assert_eq!(ich7, Quirks { snoop: Snoop::Pcie, position: Position::PosBuf, tcsel: true });
        let sb = Quirks::for_device(VENDOR_ATI, 0x4383);
        assert_eq!((sb.snoop, sb.position, sb.tcsel), (Snoop::Ati, Position::Lpib, false));
        let nv = Quirks::for_device(VENDOR_NVIDIA, 0x0ac0);
        assert_eq!((nv.snoop, nv.position), (Snoop::Nvidia, Position::PosBuf));
        assert_eq!(Quirks::for_device(VENDOR_VIA, 0x3288).position, Position::Lpib);
        assert_eq!(Quirks::for_device(VENDOR_INTEL, 0x811b).position, Position::Lpib);
    }

    #[test]
    fn pcie_nosnoop_cleared_and_capability_walk() {
        let dir = std::env::temp_dir().join(format!("hda-quirks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = [0u8; 256];
        cfg[0..2].copy_from_slice(&VENDOR_INTEL.to_le_bytes());
        cfg[2..4].copy_from_slice(&0x27d8u16.to_le_bytes());
        cfg[0x06] = 0x10;              // hay lista de capacidades
        cfg[0x34] = 0x50;              // primera: MSI en 0x50
        cfg[0x50] = 0x05; cfg[0x51] = 0x70;
        cfg[0x70] = PCIE_CAP_ID; cfg[0x71] = 0x00; // PCIe en 0x70, última
        cfg[0x78..0x7a].copy_from_slice(&(0x0810u16).to_le_bytes()); // no-snoop activo
        cfg[0x44] = 0x07;
        std::fs::write(dir.join("config"), cfg).unwrap();
        let dev = PciDev::open(&dir).unwrap();
        assert_eq!(dev.find_capability(PCIE_CAP_ID).unwrap(), Some(0x70));
        let (q, log) = init_pci(&dev).unwrap();
        assert_eq!(q.position, Position::PosBuf);
        assert_eq!(dev.read16(0x78).unwrap(), 0x0010);
        assert_eq!(dev.read8(0x44).unwrap(), 0);
        assert_eq!(dev.read16(super::super::pci::CFG_COMMAND).unwrap() & 0x6, 0x6);
        assert_eq!(log.len(), 3, "{log:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
