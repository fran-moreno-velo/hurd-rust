//===================================================================================//
// ring: cola circular de un productor y un consumidor, sin bloqueos                 //
//===================================================================================//
//
// Para pasar audio de un hilo normal (que lee de una tubería, de un fichero o de
// un cliente OSS) al hilo de tiempo real: el consumidor nunca espera ni reserva
// memoria; si no hay datos, lo sabe y decide (silencio, por ejemplo).

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

struct Shared<T> {
    buf: Box<[UnsafeCell<T>]>,
    /// Posiciones absolutas (no se reducen módulo la capacidad).
    head: AtomicUsize, // siguiente a escribir
    tail: AtomicUsize, // siguiente a leer
    closed: AtomicBool,
}

// SAFETY: cada celda la toca solo el productor (entre tail y head+cap) o solo el
// consumidor (entre tail y head), separadas por los índices atómicos.
unsafe impl<T: Send> Sync for Shared<T> {}

pub struct Producer<T> { s: Arc<Shared<T>> }
pub struct Consumer<T> { s: Arc<Shared<T>> }

pub fn ring<T: Copy + Default + Send>(capacity: usize) -> (Producer<T>, Consumer<T>) {
    let buf = (0..capacity).map(|_| UnsafeCell::new(T::default())).collect();
    let s = Arc::new(Shared { buf, head: AtomicUsize::new(0), tail: AtomicUsize::new(0),
                              closed: AtomicBool::new(false) });
    (Producer { s: s.clone() }, Consumer { s })
}

impl<T: Copy> Producer<T> {
    pub fn capacity(&self) -> usize { self.s.buf.len() }
    /// Huecos libres.
    pub fn free(&self) -> usize {
        self.capacity() - (self.s.head.load(Ordering::Relaxed)
                           - self.s.tail.load(Ordering::Acquire))
    }
    /// Escribe lo que quepa de `items`; devuelve cuántos.
    pub fn push(&mut self, items: &[T]) -> usize {
        let n = items.len().min(self.free());
        let cap = self.capacity();
        let h = self.s.head.load(Ordering::Relaxed);
        for (k, &x) in items[..n].iter().enumerate() {
            // SAFETY: esta celda está libre (ver Shared).
            unsafe { *self.s.buf[(h + k) % cap].get() = x; }
        }
        self.s.head.store(h + n, Ordering::Release);
        n
    }
    /// Fin de los datos: el consumidor lo verá cuando vacíe la cola.
    pub fn close(&self) { self.s.closed.store(true, Ordering::Release); }
}

impl<T> Drop for Producer<T> {
    fn drop(&mut self) { self.s.closed.store(true, Ordering::Release); }
}

impl<T: Copy> Consumer<T> {
    pub fn len(&self) -> usize {
        self.s.head.load(Ordering::Acquire) - self.s.tail.load(Ordering::Relaxed)
    }
    pub fn is_empty(&self) -> bool { self.len() == 0 }
    /// ¿Cerrada por el productor? (Puede quedar algo por leer.)
    pub fn closed(&self) -> bool { self.s.closed.load(Ordering::Acquire) }
    pub fn pop(&mut self) -> Option<T> {
        let t = self.s.tail.load(Ordering::Relaxed);
        if self.s.head.load(Ordering::Acquire) == t { return None; }
        // SAFETY: la celda t ya está escrita y publicada (Release/Acquire).
        let x = unsafe { *self.s.buf[t % self.s.buf.len()].get() };
        self.s.tail.store(t + 1, Ordering::Release);
        Some(x)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_and_wrap() {
        let (mut p, mut c) = ring::<u32>(4);
        assert_eq!(p.push(&[1, 2, 3, 4, 5]), 4);
        assert_eq!((c.pop(), c.pop()), (Some(1), Some(2)));
        assert_eq!(p.push(&[6, 7, 8]), 2);
        let v: Vec<u32> = std::iter::from_fn(|| c.pop()).collect();
        assert_eq!(v, [3, 4, 6, 7]);
        assert!(!c.closed());
        drop(p);
        assert!(c.closed() && c.is_empty());
    }

    #[test]
    fn threads() {
        let (mut p, mut c) = ring::<u64>(64);
        let t = std::thread::spawn(move || {
            let mut i = 0u64;
            while i < 100_000 {
                if p.push(&[i]) == 1 { i += 1; } else { std::thread::yield_now(); }
            }
        });
        let mut want = 0u64;
        while want < 100_000 {
            match c.pop() { Some(x) => { assert_eq!(x, want); want += 1; }
                            None => std::thread::yield_now() }
        }
        t.join().unwrap();
    }
}
