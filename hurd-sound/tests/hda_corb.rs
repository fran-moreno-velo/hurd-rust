//! CORB/RIRB contra un controlador simulado: los registros son un fichero mapeado
//! (como region0 del pci-arbiter) y un hilo hace de hardware.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hurd_sound::hda::corb::{CORBWP, RIRBWP, MEM_SIZE};
use hurd_sound::hda::pci::PciDev;
use hurd_sound::hda::stream::DmaMem;
use hurd_sound::hda::{self, Hda};

/// "Memoria DMA" de mentira: un bloque alineado con una dirección física inventada.
struct FakeDma(Box<[u64; MEM_SIZE / 8]>);
impl DmaMem for FakeDma {
    fn vaddr(&self) -> *mut u8 { self.0.as_ptr() as *mut u8 }
    fn paddr(&self) -> u64 { 0x10_0000 }
    fn len(&self) -> usize { MEM_SIZE }
}

#[derive(Clone, Copy)]
struct Ptr(*mut u8);
unsafe impl Send for Ptr {}

#[test]
fn corb_rirb_round_trip() {
    let dir = std::env::temp_dir().join(format!("hda-sim-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config"), [0u8; 256]).unwrap();
    let mut regs = vec![0u8; hda::MMIO_LEN];
    regs[0x4e] = 0x40; // CORBSIZE: admite 256
    regs[0x5e] = 0x40; // RIRBSIZE: admite 256
    std::fs::write(dir.join("region0"), &regs).unwrap();

    let dev = PciDev::open(&dir).unwrap();
    let mut h = Hda::new(dev.map_region(0, hda::MMIO_LEN).unwrap());
    let dma = FakeDma(Box::new([0; MEM_SIZE / 8]));
    let mem = Ptr(dma.vaddr());

    // Hardware simulado: responde cmd ^ 0x5a5a0000, con una respuesta no
    // solicitada antes de la tercera.
    let stop = Arc::new(AtomicBool::new(false));
    let hw_regs = dev.map_region(0, hda::MMIO_LEN).unwrap();
    let st = stop.clone();
    let hw = std::thread::spawn(move || {
        let mem = mem;
        let (mut rp, mut wp, mut n) = (0u16, 0u16, 0u32);
        while !st.load(Ordering::Relaxed) {
            let cwp = hw_regs.r16(CORBWP) & 0xff;
            while rp != cwp {
                rp = (rp + 1) & 0xff;
                let cmd = unsafe { (mem.0 as *const u32).add(rp as usize).read_volatile() };
                n += 1;
                let mut push = |res: u32, ex: u32| unsafe {
                    wp = (wp + 1) & 0xff;
                    let e = mem.0.add(0x400 + wp as usize * 8);
                    (e as *mut u32).write_volatile(res);
                    (e.add(4) as *mut u32).write_volatile(ex);
                };
                if n == 3 { push(0xdead_beef, 1 << 4); }
                push(cmd ^ 0x5a5a_0000, 0);
                hw_regs.w16(RIRBWP, wp);
            }
            std::thread::yield_now();
        }
    });

    h.enable_corb(Box::new(dma)).unwrap();
    assert_eq!(h.transport(), "CORB/RIRB (256 entradas)");
    // Más órdenes que entradas: prueba la vuelta de los punteros.
    for i in 0..600u32 {
        let cmd = hda::verb12(0, (i % 0x24) as u8, hda::VERB_GET_PARAMETER, (i % 0x13) as u8);
        assert_eq!(h.command(cmd).unwrap(), cmd ^ 0x5a5a_0000, "orden {i}");
    }
    stop.store(true, Ordering::Relaxed);
    hw.join().unwrap();
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn position_buffer() {
    let dir = std::env::temp_dir().join(format!("hda-posbuf-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config"), [0u8; 256]).unwrap();
    let mut regs = vec![0u8; hda::MMIO_LEN];
    regs[0..2].copy_from_slice(&0x4401u16.to_le_bytes()); // GCAP: 4 entradas, 4 salidas
    std::fs::write(dir.join("region0"), &regs).unwrap();
    let dev = PciDev::open(&dir).unwrap();
    let mut h = Hda::new(dev.map_region(0, hda::MMIO_LEN).unwrap());
    let mem = FakeDma(Box::new([0; MEM_SIZE / 8]));
    let p = mem.vaddr();
    h.enable_posbuf(Box::new(mem)).unwrap();
    assert_eq!(h.mmio().r32(hda::DPLBASE), 0x10_0000 | 1);
    // El "controlador" escribe la posición del descriptor 4 (primera salida).
    unsafe { (p.add(4 * 8) as *mut u32).write_volatile(12_345u32.to_le()); }
    assert_eq!(h.posbuf(4), Some(12_345));
    assert_eq!(h.posbuf(0), Some(0));
    assert_eq!(h.posbuf(8), None); // solo 8 descriptores
    h.disable_posbuf();
    assert_eq!(h.mmio().r32(hda::DPLBASE), 0);
    assert_eq!(h.posbuf(4), None);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}
