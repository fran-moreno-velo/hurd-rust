//===================================================================================//
// ac97: controladores Intel ICH AC'97 y compatibles, en modo usuario                //
//===================================================================================//
//
// Dos bloques de registros:
//   NAMBAR (BAR0): los registros del codec AC'97 (mezclador), 16 bits cada uno.
//   NABMBAR (BAR1): el bus master: tres canales de DMA (PCM in, PCM out, mic) y
//                   los registros globales.
// Cada canal tiene una lista de 32 descriptores (BDL) que recorre en círculo; el
// DMA se para al llegar al "último válido" (LVI), así que en cada interrupción se
// adelanta LVI para que no llegue nunca.
//
// El audio es PCM de 16 bits estéreo a 48 kHz: la frecuencia por defecto de todo
// codec AC'97 (la variable, VRA, no se usa).
//
// Referencias: Intel 82801AA/ICH AC'97 Programmer's Reference; especificación AC'97
// 2.3; driver snd_intel8x0 de Linux.  Solo la disposición de registros de Intel
// (no SiS 7012, que intercambia SR y PICB).

pub mod io;
#[cfg(feature = "hurd")]
pub mod backend;

use std::time::Duration;

use crate::hda::stream::DmaMem;
use crate::{Error, Result};
use io::Io;

// --- Bus master (NABMBAR) ---------------------------------------------------------
pub const CH_PCM_IN: usize = 0x00;
pub const CH_PCM_OUT: usize = 0x10;
pub const CH_MIC: usize = 0x20;
// Dentro de cada canal:
pub const BDBAR: usize = 0x00; // 32
pub const CIV: usize = 0x04; // 8   descriptor en curso
pub const LVI: usize = 0x05; // 8   último descriptor válido
pub const SR: usize = 0x06; // 16  estado
pub const PICB: usize = 0x08; // 16 muestras que faltan del descriptor en curso
pub const CR: usize = 0x0b; // 8   control

pub const SR_DCH: u16 = 1 << 0; // DMA parado
pub const SR_LVBCI: u16 = 1 << 2;
pub const SR_BCIS: u16 = 1 << 3; // terminó un descriptor con IOC
pub const SR_FIFOE: u16 = 1 << 4;
pub const SR_W1C: u16 = SR_LVBCI | SR_BCIS | SR_FIFOE;

pub const CR_RPBM: u8 = 1 << 0; // en marcha
pub const CR_RR: u8 = 1 << 1; // reiniciar los registros del canal
pub const CR_LVBIE: u8 = 1 << 2; // interrupción al llegar al último descriptor válido
pub const CR_IOCE: u8 = 1 << 4; // interrupción al terminar un descriptor con IOC

pub const GLOB_CNT: usize = 0x2c; // 32
pub const GLOB_STA: usize = 0x30; // 32
pub const CAS: usize = 0x34; // 8  semáforo de acceso al codec

pub const GLOB_CNT_COLD: u32 = 1 << 1; // 1 = codec fuera de reset
pub const GLOB_STA_PCR: u32 = 1 << 8; // codec primario listo
pub const GLOB_STA_POINT: u32 = 1 << 6; // interrupción de PCM out
pub const GLOB_STA_PIINT: u32 = 1 << 5;

pub const BDL_ENTRIES: usize = 32;
pub const BD_IOC: u16 = 1 << 15;

// --- Codec (NAMBAR) ---------------------------------------------------------------
pub const AC_RESET: usize = 0x00;
pub const AC_MASTER: usize = 0x02;
pub const AC_HEADPHONE: usize = 0x04;
pub const AC_MIC: usize = 0x0e;
pub const AC_LINE: usize = 0x10;
pub const AC_PCM_OUT: usize = 0x18;
pub const AC_REC_SELECT: usize = 0x1a;
pub const AC_REC_GAIN: usize = 0x1c;
pub const AC_POWERDOWN: usize = 0x26;
pub const AC_EXT_ID: usize = 0x28;
pub const AC_VENDOR1: usize = 0x7c;
pub const AC_VENDOR2: usize = 0x7e;

pub const AC_MUTE: u16 = 1 << 15;
/// Bits de "listo" de AC_POWERDOWN: ADC, DAC, analógico, referencia.
pub const AC_PD_READY: u16 = 0x000f;

/// Fuente de grabación del codec (registro 0x1a; el mismo valor en los dos canales).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecSource { Mic = 0, Line = 4 }

fn wait_until(ms: u32, mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..5000 {
        if f() { return true; }
        std::hint::spin_loop();
    }
    for _ in 0..ms {
        if f() { return true; }
        std::thread::sleep(Duration::from_millis(1));
    }
    f()
}

/// Fabricante del codec según los 16 bits altos del identificador.  No siempre son
/// ASCII: SigmaTel usa 0x8384.
pub fn codec_vendor_name(id: u32) -> &'static str {
    match id >> 16 {
        0x8384 => "SigmaTel",
        0x4144 => "Analog Devices",
        0x414c => "Realtek",
        0x4352 => "Cirrus Logic",
        0x434d => "C-Media",
        0x5452 => "TriTech",
        0x574d => "Wolfson",
        0x4e53 => "National Semiconductor",
        0x4943 => "ICEnsemble",
        0x1106 => "VIA",
        0x5953 => "Yamaha",
        _ => "desconocido",
    }
}

/// El controlador: mezclador (NAMBAR) y bus master (NABMBAR).
pub struct Ac97<M: Io, B: Io> {
    pub mixer: M,
    pub bm: B,
}

impl<M: Io, B: Io> Ac97<M, B> {
    pub fn new(mixer: M, bm: B) -> Self { Ac97 { mixer, bm } }

    /// Reset en frío del enlace AC'97 y espera a que el codec primario esté listo.
    pub fn cold_reset(&mut self) -> Result<()> {
        for ch in [CH_PCM_IN, CH_PCM_OUT, CH_MIC] {
            self.bm.w8(ch + CR, 0);
        }
        let cnt = self.bm.r32(GLOB_CNT);
        self.bm.w32(GLOB_CNT, cnt & !GLOB_CNT_COLD & !0x3); // reset activo, sin GIE
        std::thread::sleep(Duration::from_millis(1));
        self.bm.w32(GLOB_CNT, (cnt & !0x1) | GLOB_CNT_COLD);
        // La especificación da hasta ~0,5 s al codec; Linux espera algo más.
        if !wait_until(600, || self.bm.r32(GLOB_STA) & GLOB_STA_PCR != 0) {
            return Err(Error::Backend("AC'97: el codec primario no está listo".into()));
        }
        Ok(())
    }

    /// Toma el semáforo de acceso al codec (se libera solo al terminar el acceso).
    fn codec_sem(&self) -> Result<()> {
        if wait_until(10, || self.bm.r8(CAS) & 1 == 0) { Ok(()) } else {
            Err(Error::Backend("AC'97: semáforo del codec ocupado".into()))
        }
    }

    pub fn codec_read(&self, reg: usize) -> Result<u16> {
        self.codec_sem()?;
        Ok(self.mixer.r16(reg))
    }

    pub fn codec_write(&self, reg: usize, v: u16) -> Result<()> {
        self.codec_sem()?;
        self.mixer.w16(reg, v);
        Ok(())
    }

    /// Identificador del codec (registros 0x7c:0x7e; SigmaTel STAC9700 = 0x83847600).
    pub fn codec_vendor(&self) -> Result<u32> {
        Ok(((self.codec_read(AC_VENDOR1)? as u32) << 16) | self.codec_read(AC_VENDOR2)? as u32)
    }

    /// Reinicia el codec y abre las salidas: master y auriculares a 0 dB, PCM a 0 dB.
    /// Con `rec`, también la grabación desde esa fuente a 0 dB.
    pub fn init_codec(&mut self, rec: Option<RecSource>) -> Result<()> {
        self.codec_write(AC_RESET, 0)?;
        if !wait_until(500, || self.codec_read(AC_POWERDOWN).map(|v| v & AC_PD_READY == AC_PD_READY)
                                   .unwrap_or(false)) {
            return Err(Error::Backend("AC'97: el codec no termina de encenderse".into()));
        }
        // Salidas silenciadas hasta que el DMA esté en marcha (unmute()): así el
        // encendido del DAC y el arranque del DMA no se oyen como un chasquido.
        self.mute(true)?;
        self.codec_write(AC_PCM_OUT, 0x0808)?; // 0 dB (0 = +12 dB, pasos de 1,5 dB)
        if let Some(src) = rec {
            let s = src as u16;
            self.codec_write(AC_REC_SELECT, (s << 8) | s)?;
            self.codec_write(AC_REC_GAIN, 0x0000)?; // 0 dB, sin silencio
            if src == RecSource::Mic {
                self.codec_write(AC_MIC, 0x0008 | AC_MUTE)?; // no al altavoz (acople)
            } else {
                self.codec_write(AC_LINE, 0x0808 | AC_MUTE)?;
            }
        }
        Ok(())
    }

    /// Silencia (o abre a 0 dB) la salida principal y la de auriculares.
    pub fn mute(&self, on: bool) -> Result<()> {
        let v = if on { AC_MUTE } else { 0x0000 };
        self.codec_write(AC_MASTER, v)?;
        self.codec_write(AC_HEADPHONE, v)
    }

    /// Interrupciones pendientes del controlador.
    pub fn glob_sta(&self) -> u32 { self.bm.r32(GLOB_STA) }
}

impl<M: Io, B: Io> Drop for Ac97<M, B> {
    fn drop(&mut self) {
        // Ningún canal puede seguir con DMA ni interrupciones al salir, sea como sea.
        for ch in [CH_PCM_IN, CH_PCM_OUT, CH_MIC] {
            self.bm.w8(ch + CR, 0);
            self.bm.w16(ch + SR, SR_W1C);
        }
    }
}

/// Un canal de DMA (PCM in o PCM out) con su BDL.
///
/// Memoria: [ BDL: 32 x 8 bytes ][ relleno hasta 4096 ][ `periods` periodos ].
/// El descriptor i apunta al periodo i % periods; por eso `periods` debe dividir
/// a 32 (2, 4, 8, 16 o 32): así el orden de los periodos no se rompe al dar la
/// vuelta la lista.
pub struct Channel<D: DmaMem> {
    base: usize,
    mem: D,
    periods: usize,
    frames: usize,
}

pub const AUDIO_OFFSET: usize = 4096;

pub fn mem_size(periods: usize, frames: usize) -> usize {
    AUDIO_OFFSET + periods * frames * 4
}

impl<D: DmaMem> Channel<D> {
    pub fn new(mem: D, base: usize, periods: usize, frames: usize) -> Result<Self> {
        if !periods.is_power_of_two() || !(2..=BDL_ENTRIES).contains(&periods) {
            return Err(Error::Backend("AC'97: los periodos deben ser 2, 4, 8, 16 o 32".into()));
        }
        if frames == 0 || frames * 2 > 0xfffe {
            return Err(Error::Backend("AC'97: periodo de 1 a 32767 tramas".into()));
        }
        if mem.len() < mem_size(periods, frames) || mem.paddr() % 8 != 0
            || mem.paddr() + mem.len() as u64 > 1 << 32 {
            return Err(Error::Backend("AC'97: memoria DMA pequeña, desalineada o > 4 GiB".into()));
        }
        Ok(Channel { base, mem, periods, frames })
    }

    pub fn periods(&self) -> usize { self.periods }
    pub fn frames(&self) -> usize { self.frames }

    fn off(&self, i: usize) -> usize { AUDIO_OFFSET + i * self.frames * 4 }

    pub fn period(&self, i: usize) -> &[i16] {
        assert!(i < self.periods);
        // SAFETY: dentro de la memoria DMA (comprobado en new).
        unsafe { std::slice::from_raw_parts(self.mem.vaddr().add(self.off(i)) as *const i16, self.frames * 2) }
    }

    pub fn period_mut(&mut self, i: usize) -> &mut [i16] {
        assert!(i < self.periods);
        // SAFETY: dentro de la memoria DMA (comprobado en new).
        unsafe { std::slice::from_raw_parts_mut(self.mem.vaddr().add(self.off(i)) as *mut i16, self.frames * 2) }
    }

    /// Reinicia el canal, escribe la BDL (todo en silencio) y la programa.
    pub fn setup<B: Io>(&mut self, bm: &B, ioc: bool) -> Result<()> {
        bm.w8(self.base + CR, 0);
        bm.w8(self.base + CR, CR_RR);
        if !wait_until(100, || bm.r8(self.base + CR) & CR_RR == 0) {
            return Err(Error::Backend("AC'97: el canal no sale de reset".into()));
        }
        let samples = (self.frames * 2) as u16;
        for e in 0..BDL_ENTRIES {
            let addr = self.mem.paddr() + self.off(e % self.periods) as u64;
            let p = self.mem.vaddr().wrapping_add(e * 8);
            // SAFETY: la BDL ocupa los primeros 256 bytes de la memoria DMA.
            unsafe {
                (p as *mut u32).write_volatile((addr as u32).to_le());
                (p.add(4) as *mut u16).write_volatile(samples.to_le());
                (p.add(6) as *mut u16).write_volatile(if ioc { BD_IOC } else { 0 }.to_le());
            }
        }
        for i in 0..self.periods { self.period_mut(i).fill(0); }
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        bm.w32(self.base + BDBAR, self.mem.paddr() as u32);
        bm.w8(self.base + LVI, (BDL_ENTRIES - 1) as u8);
        bm.w16(self.base + SR, SR_W1C);
        Ok(())
    }

    pub fn start<B: Io>(&self, bm: &B, irq: bool) {
        bm.w8(self.base + CR, CR_RPBM | if irq { CR_IOCE | CR_LVBIE } else { 0 });
    }

    pub fn stop<B: Io>(&self, bm: &B) {
        bm.w8(self.base + CR, 0);
        wait_until(10, || bm.r16(self.base + SR) & SR_DCH != 0);
    }

    pub fn civ<B: Io>(&self, bm: &B) -> usize { (bm.r8(self.base + CIV) & 0x1f) as usize }
    pub fn picb<B: Io>(&self, bm: &B) -> u16 { bm.r16(self.base + PICB) }

    /// Lee y borra los bits de estado (BCIS, LVBCI, FIFOE).
    pub fn take_status<B: Io>(&self, bm: &B) -> u16 {
        let s = bm.r16(self.base + SR);
        if s & SR_W1C != 0 { bm.w16(self.base + SR, s & SR_W1C); }
        s
    }

    /// Adelanta LVI hasta justo detrás del descriptor en curso: el DMA no llega
    /// nunca al último válido y no se para.
    pub fn keep_running<B: Io>(&self, bm: &B) {
        let civ = self.civ(bm);
        bm.w8(self.base + LVI, ((civ + BDL_ENTRIES - 1) % BDL_ENTRIES) as u8);
    }
}

/// Cuenta los descriptores terminados a partir de CIV (que da la vuelta cada 32).
#[derive(Default)]
pub struct CivCounter { last: usize, total: u64 }

impl CivCounter {
    pub fn new(civ: usize) -> Self { CivCounter { last: civ, total: 0 } }
    /// Total de descriptores terminados desde el arranque.
    pub fn update(&mut self, civ: usize) -> u64 {
        self.total += ((civ + BDL_ENTRIES - self.last) % BDL_ENTRIES) as u64;
        self.last = civ;
        self.total
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::Mutex;

    /// Registros simulados: memoria plana, con lo justo para que el código avance
    /// (RR se borra solo, el codec está listo, el semáforo siempre libre).
    struct Fake(Mutex<RefCell<Vec<u8>>>);
    impl Fake {
        fn new(n: usize) -> Fake { Fake(Mutex::new(RefCell::new(vec![0; n]))) }
        fn get(&self, o: usize, n: usize) -> u32 {
            let g = self.0.lock().unwrap(); let v = g.borrow();
            (0..n).fold(0u32, |a, i| a | (v[o + i] as u32) << (8 * i))
        }
        fn set(&self, o: usize, n: usize, x: u32) {
            let g = self.0.lock().unwrap(); let mut v = g.borrow_mut();
            for i in 0..n { v[o + i] = (x >> (8 * i)) as u8; }
        }
    }
    impl Io for Fake {
        fn r8(&self, o: usize) -> u8 { self.get(o, 1) as u8 }
        fn r16(&self, o: usize) -> u16 { self.get(o, 2) as u16 }
        fn r32(&self, o: usize) -> u32 { self.get(o, 4) }
        fn w8(&self, o: usize, v: u8) {
            let v = if o % 0x10 == CR { v & !CR_RR } else { v }; // RR se borra solo
            self.set(o, 1, v as u32)
        }
        fn w16(&self, o: usize, v: u16) { self.set(o, 2, v as u32) }
        fn w32(&self, o: usize, v: u32) {
            self.set(o, 4, v);
            if o == GLOB_CNT && v & GLOB_CNT_COLD != 0 { self.set(GLOB_STA, 4, GLOB_STA_PCR); }
        }
    }

    struct FakeDma(Box<[u64]>);
    impl DmaMem for FakeDma {
        fn vaddr(&self) -> *mut u8 { self.0.as_ptr() as *mut u8 }
        fn paddr(&self) -> u64 { 0x20_0000 }
        fn len(&self) -> usize { self.0.len() * 8 }
    }

    #[test]
    fn bdl_maps_entries_onto_periods() {
        let mem = FakeDma(vec![0u64; mem_size(4, 256) / 8].into_boxed_slice());
        let p = mem.vaddr();
        let bm = Fake::new(64);
        let mut ch = Channel::new(mem, CH_PCM_OUT, 4, 256).unwrap();
        ch.setup(&bm, true).unwrap();
        assert_eq!(bm.r32(CH_PCM_OUT + BDBAR), 0x20_0000);
        assert_eq!(bm.r8(CH_PCM_OUT + LVI), 31);
        for e in [0usize, 1, 3, 4, 31] {
            let (addr, len, ctl) = unsafe {
                (u32::from_le((p.add(e * 8) as *const u32).read()),
                 u16::from_le((p.add(e * 8 + 4) as *const u16).read()),
                 u16::from_le((p.add(e * 8 + 6) as *const u16).read()))
            };
            assert_eq!(addr as usize, 0x20_0000 + AUDIO_OFFSET + (e % 4) * 1024, "entrada {e}");
            assert_eq!((len, ctl), (512, BD_IOC)); // muestras de 16 bits, no tramas
        }
        // LVI siempre uno por detrás del descriptor en curso.
        bm.w8(CH_PCM_OUT + CIV, 0);
        ch.keep_running(&bm);
        assert_eq!(bm.r8(CH_PCM_OUT + LVI), 31);
        bm.w8(CH_PCM_OUT + CIV, 17);
        ch.keep_running(&bm);
        assert_eq!(bm.r8(CH_PCM_OUT + LVI), 16);
    }

    #[test]
    fn periods_must_divide_32() {
        let mk = |n| Channel::new(FakeDma(vec![0u64; mem_size(8, 64) / 8].into_boxed_slice()),
                                  CH_PCM_OUT, n, 64).is_ok();
        assert!(mk(2) && mk(4) && mk(8));
        assert!(!mk(6) && !mk(1) && !mk(64));
    }

    #[test]
    fn civ_counter_wraps() {
        let mut c = CivCounter::new(30);
        assert_eq!(c.update(31), 1);
        assert_eq!(c.update(2), 4); // 31 -> 0 -> 1 -> 2
        assert_eq!(c.update(2), 4);
    }

    #[test]
    fn reset_and_codec_init() {
        let mut a = Ac97::new(Fake::new(128), Fake::new(64));
        a.mixer.w16(AC_POWERDOWN, AC_PD_READY);
        a.mixer.w16(AC_VENDOR1, 0x8384);
        a.mixer.w16(AC_VENDOR2, 0x7600);
        a.cold_reset().unwrap();
        assert_ne!(a.bm.r32(GLOB_CNT) & GLOB_CNT_COLD, 0);
        a.init_codec(Some(RecSource::Mic)).unwrap();
        assert_eq!(a.codec_vendor().unwrap(), 0x8384_7600);
        assert_eq!(a.mixer.r16(AC_PCM_OUT), 0x0808);
        assert_eq!(a.mixer.r16(AC_REC_SELECT), 0x0000);
        assert_eq!(a.mixer.r16(AC_MIC) & AC_MUTE, AC_MUTE);
        assert_eq!(a.mixer.r16(AC_MASTER), AC_MUTE); // silenciado hasta arrancar
        a.mute(false).unwrap();
        assert_eq!((a.mixer.r16(AC_MASTER), a.mixer.r16(AC_HEADPHONE)), (0, 0));
    }
}
