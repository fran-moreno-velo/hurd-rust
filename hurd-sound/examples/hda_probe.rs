//! H1: reconocer el controlador HDA y los codecs, sin DMA ni interrupciones.
//!
//!   sudo ./hda_probe [--trace] [--corb | --immediate] [DIRECTORIO_PCI]
//!
//! Las órdenes al codec van primero por la interfaz inmediata; si falla o el
//! vendor sale 0, pasa a CORB/RIRB (necesita la feature "hurd" para la memoria
//! DMA).  --corb usa CORB/RIRB desde el principio; --immediate no cambia nunca.
//! --trace muestra el registro ICIS paso a paso en una orden inmediata.
//!
//! Sin argumento busca el primer dispositivo de clase 0x0403 en /servers/bus/pci
//! (Hurd) o /sys/bus/pci/devices (Linux, con snd_hda_intel descargado).
//! Reinicia el controlador: no lo ejecutes mientras otro driver lo usa.

use std::path::PathBuf;

use hurd_sound::hda::pci::{self, PciDev};
use hurd_sound::hda::{self, Hda, VERB_GET_CONNECT_SEL, VERB_GET_PIN_CONFIG, VERB_GET_SUBSYSTEM_ID};

fn main() {
    if let Err(e) = run() {
        eprintln!("hda_probe: {e}");
        std::process::exit(1);
    }
}

#[derive(PartialEq)]
enum Mode { Auto, Corb, Immediate }

#[cfg(feature = "hurd")]
fn use_corb(h: &mut Hda, dev: &PciDev) -> hurd_sound::Result<()> {
    use hurd_sound::hda::hurd::{ContigMem, Privileged};
    // Las colas son DMA: hace falta el bus master.
    let cmd = dev.read16(pci::CFG_COMMAND)?;
    dev.write16(pci::CFG_COMMAND, cmd | pci::CMD_BUS_MASTER)?;
    let p = Privileged::get()?;
    h.enable_corb(Box::new(ContigMem::new(&p, hda::corb::MEM_SIZE)?))
}

#[cfg(not(feature = "hurd"))]
fn use_corb(_: &mut Hda, _: &PciDev) -> hurd_sound::Result<()> {
    Err(hurd_sound::Error::Backend(
        "CORB/RIRB necesita memoria DMA: compila con --features hurd".into()))
}

fn run() -> hurd_sound::Result<()> {
    let (mut trace, mut mode, mut dir) = (false, Mode::Auto, None);
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--trace" => trace = true,
            "--corb" => mode = Mode::Corb,
            "--immediate" => mode = Mode::Immediate,
            _ => dir = Some(PathBuf::from(a)),
        }
    }
    let dir = match dir {
        Some(d) => d,
        None => PciDev::find_class(0x04, 0x03)?,
    };
    let dev = PciDev::open(&dir)?;
    let (ven, did) = (dev.read16(pci::CFG_VENDOR)?, dev.read16(pci::CFG_DEVICE)?);
    println!("PCI {}: {ven:04x}:{did:04x} rev {:02x}, subsistema {:04x}:{:04x}",
             dir.display(), dev.read8(pci::CFG_REVISION)?,
             dev.read16(pci::CFG_SUBSYS_VENDOR)?, dev.read16(pci::CFG_SUBSYS_ID)?);
    println!("    BAR0 {:#010x}, línea de interrupción {}, pin {}",
             dev.read32(pci::CFG_BAR0)?, dev.read8(pci::CFG_INT_LINE)?, dev.read8(pci::CFG_INT_PIN)?);

    println!("    COMMAND {:#06x}", dev.read16(pci::CFG_COMMAND)?);
    match dev.find_capability(hda::quirks::PCIE_CAP_ID)? {
        Some(cap) => println!("    PCI Express en {cap:#04x}, DevCtl {:#06x}",
                              dev.read16(cap + hda::quirks::PCIE_DEVCTL)?),
        None => println!("    sin capacidad PCI Express"),
    }
    // Memoria, bus master, TCSEL y snoop, como hará el servidor.
    let (q, log) = hda::quirks::init_pci(&dev)?;
    println!("    ajustes del chip: snoop {:?}, posición {:?}", q.snoop, q.position);
    for l in &log { println!("    {l}"); }

    let mut h = Hda::new(dev.map_region(0, hda::MMIO_LEN)?);
    let (maj, min) = h.version();
    let g = h.gcap();
    println!("HDA {maj}.{min}: {} salidas, {} entradas, {} bidireccionales, 64 bits: {}",
             g.output_streams, g.input_streams, g.bidir_streams, g.addr64);

    h.reset()?;
    let codecs = h.codecs();
    println!("STATESTS {codecs:#06x}");
    if codecs == 0 {
        return Err(hurd_sound::Error::Backend("ningún codec se ha anunciado".into()));
    }
    let first = codecs.trailing_zeros() as u8;
    let vendor_cmd = hda::verb12(first, 0, hda::VERB_GET_PARAMETER, hda::PAR_VENDOR_ID);

    if trace {
        let (steps, res) = h.immediate_trace(vendor_cmd);
        println!("Traza de la interfaz inmediata (orden {vendor_cmd:#010x}):");
        for (what, icis) in steps { println!("    ICIS {icis:#06x}  {what}"); }
        println!("    ICII {res:#010x}");
    }

    match mode {
        Mode::Corb => use_corb(&mut h, &dev)?,
        Mode::Immediate => {}
        Mode::Auto => match h.command(vendor_cmd) {
            Ok(v) if v != 0 => {}
            r => {
                println!("interfaz inmediata: {} -> paso a CORB/RIRB",
                         match r { Ok(v) => format!("vendor {v:#010x}"), Err(e) => e.to_string() });
                use_corb(&mut h, &dev)?;
            }
        },
    }
    println!("Órdenes por: {}", h.transport());

    for cad in (0..15u8).filter(|c| codecs & (1 << c) != 0) {
        let vid = h.param(cad, 0, hda::PAR_VENDOR_ID)?;
        let rev = h.param(cad, 0, hda::PAR_REVISION_ID)?;
        println!("\nCodec {cad}: vendor {vid:#010x}, revisión {rev:#08x}");
        let (fg0, nfg) = h.subnodes(cad, 0)?;
        for fg in fg0..fg0 + nfg {
            let ty = h.param(cad, fg, hda::PAR_FG_TYPE)? & 0xff;
            let ss = h.command(hda::verb12(cad, fg, VERB_GET_SUBSYSTEM_ID, 0))?;
            println!("  Grupo {fg:#04x}: tipo {ty} ({}), subsistema {ss:#010x}",
                     if ty == 1 { "audio" } else if ty == 2 { "módem" } else { "otro" });
            if ty != 1 { continue; }
            let (w0, nw) = h.subnodes(cad, fg)?;
            for nid in w0..w0 + nw {
                let caps = h.param(cad, nid, hda::PAR_AUDIO_WIDGET_CAP)?;
                let kind = hda::widget_type(caps);
                let mut line = format!("    {nid:#04x} {kind:<15} caps {caps:#010x}");
                if caps & (1 << 8) != 0 {
                    let conns = h.connections(cad, nid)?;
                    let sel = if conns.len() > 1 {
                        h.command(hda::verb12(cad, nid, VERB_GET_CONNECT_SEL, 0))? as usize
                    } else { 0 };
                    let list: Vec<String> = conns.iter().enumerate()
                        .map(|(i, c)| format!("{c:#04x}{}", if i == sel && conns.len() > 1 { "*" } else { "" }))
                        .collect();
                    line += &format!("  <- {}", list.join(" "));
                }
                if (caps >> 20) & 0xf == 0x4 {
                    let cfg = h.command(hda::verb12(cad, nid, VERB_GET_PIN_CONFIG, 0))?;
                    line += &format!("  pin default {cfg:#010x}");
                }
                println!("{line}");
            }
        }
    }
    Ok(())
}
