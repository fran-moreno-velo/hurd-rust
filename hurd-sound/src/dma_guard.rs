//===================================================================================//
// dma_guard: parar el DMA del dispositivo si el proceso muere por una señal         //
//===================================================================================//
//
// Un driver en espacio de usuario programa el DMA del dispositivo con direcciones
// físicas de memoria suya.  Si el proceso muere sin parar el dispositivo (^C, kill),
// el núcleo libera esa memoria y la reparte a otras tareas, pero el dispositivo
// sigue leyendo y, peor, ESCRIBIENDO en ella: el buffer de posición y la RIRB del
// HDA, el canal de captura de cualquiera de los dos.  GNU Mach no tiene IOMMU ni
// forma de ligar el DMA de un dispositivo a la vida de una tarea, así que el
// resultado es corrupción de memoria de un tercero (por ejemplo, del driver de
// disco, que también vive en espacio de usuario).
//
// Este módulo instala manejadores de SIGINT, SIGTERM, SIGHUP y SIGQUIT que paran
// el DMA con escrituras directas a los registros (seguras dentro de un manejador:
// son simples accesos a memoria o a puertos) y después dejan morir al proceso con
// la acción por defecto.  No cubre SIGKILL ni un fallo del núcleo: ahí no hay
// remedio desde el espacio de usuario; la siguiente apertura reinicia el
// controlador, pero lo escrito entre medias ya está escrito.

use std::ffi::c_int;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicUsize, Ordering};
use std::sync::Once;

static HDA: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static HDA_STREAMS: AtomicUsize = AtomicUsize::new(0);
/// Base de NABMBAR del AC'97 + 1 (0 = nada que parar).
static AC97: AtomicU32 = AtomicU32::new(0);
static FIRED: AtomicBool = AtomicBool::new(false);
static INSTALL: Once = Once::new();

const SIGHUP: c_int = 1;
const SIGINT: c_int = 2;
const SIGQUIT: c_int = 3;
const SIGTERM: c_int = 15;
const SIG_DFL: usize = 0;

unsafe extern "C" {
    fn signal(sig: c_int, handler: usize) -> usize;
    fn raise(sig: c_int) -> c_int;
}

extern "C" fn on_signal(sig: c_int) {
    emergency_stop();
    // SAFETY: restaurar la acción por defecto y volver a enviar la señal.
    unsafe {
        signal(sig, SIG_DFL);
        raise(sig);
    }
}

fn install() {
    INSTALL.call_once(|| {
        for s in [SIGHUP, SIGINT, SIGQUIT, SIGTERM] {
            // SAFETY: on_signal solo hace accesos atómicos y escrituras a registros.
            unsafe { signal(s, on_signal as *const () as usize); }
        }
    });
}

/// Un HDA mapeado en `base` con `streams` descriptores de stream.
pub fn arm_hda(base: *mut u8, streams: usize) {
    HDA_STREAMS.store(streams, Ordering::SeqCst);
    HDA.store(base, Ordering::SeqCst);
    install();
}

pub fn disarm_hda(base: *mut u8) {
    let _ = HDA.compare_exchange(base, std::ptr::null_mut(), Ordering::SeqCst, Ordering::SeqCst);
}

/// Un AC'97 con el bus master en el puerto `nabmbar`.
pub fn arm_ac97(nabmbar: u16) {
    AC97.store(nabmbar as u32 + 1, Ordering::SeqCst);
    install();
}

pub fn disarm_ac97(nabmbar: u16) {
    let _ = AC97.compare_exchange(nabmbar as u32 + 1, 0, Ordering::SeqCst, Ordering::SeqCst);
}

/// Para todo el DMA registrado.  Idempotente; apta para un manejador de señal.
pub fn emergency_stop() {
    if FIRED.swap(true, Ordering::SeqCst) { return; }
    let p = HDA.load(Ordering::SeqCst);
    if !p.is_null() {
        use crate::hda::{DPLBASE, INTCTL, RIRBCTL, SD_BASE, SD_SIZE, CORBCTL};
        // SAFETY: `p` es el MMIO del HDA, mapeado mientras está armado.
        unsafe {
            (p.add(INTCTL) as *mut u32).write_volatile(0);
            for i in 0..HDA_STREAMS.load(Ordering::SeqCst) {
                p.add(SD_BASE + i * SD_SIZE).write_volatile(0); // SD_CTL: RUN = 0
            }
            p.add(CORBCTL).write_volatile(0);
            p.add(RIRBCTL).write_volatile(0);
            (p.add(DPLBASE) as *mut u32).write_volatile(0);
        }
    }
    let a = AC97.load(Ordering::SeqCst);
    if a != 0 {
        let base = (a - 1) as u16;
        for ch in [crate::ac97::CH_PCM_IN, crate::ac97::CH_PCM_OUT, crate::ac97::CH_MIC] {
            crate::ac97::io::emergency_outb(base + (ch + crate::ac97::CR) as u16, 0);
        }
    }
}
