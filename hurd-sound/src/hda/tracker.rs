//===================================================================================//
// hda::tracker: qué periodos rellenar en cada interrupción                          //
//===================================================================================//
//
// LPIB (posición del DMA) solo dice en qué periodo del búfer circular está el DMA:
// un retraso de una vuelta entera no se distingue de ninguno.  El reloj de pared
// del HDA (WALCLK, 24 MHz) da el tiempo transcurrido; juntando los dos se sabe
// cuántos periodos han terminado de verdad desde la última interrupción.
//
// Política: si hay varios periodos pendientes pero el DMA aún no ha llegado a
// ninguno de ellos (retraso menor que el búfer), no se pierde nada: el motor hace
// un ciclo por cada uno, seguidos, en orden de reproducción.  Solo cuando el
// retraso supera el búfer entero hay audio perdido (xrun): esos periodos ya
// sonaron con datos viejos y se cuentan en `missed`.

/// Lo que hay que hacer tras una interrupción.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tick {
    /// Primer periodo del búfer por rellenar (el primero que se reproducirá).
    pub first: usize,
    /// Periodos por rellenar, consecutivos desde `first`: un ciclo del motor cada uno.
    pub count: usize,
    /// Periodos perdidos de verdad (reproducidos con datos viejos): 0 salvo que el
    /// retraso haya superado el búfer.
    pub missed: u64,
}

pub struct Tracker {
    n: usize,
    pticks: u64,
    wc_last: u32,
    elapsed: u64,
    /// Periodos terminados hasta la última interrupción atendida.
    completed: u64,
    /// Primer periodo del búfer sin rellenar (= completed mód n).
    done: usize,
}

impl Tracker {
    /// `n` periodos de `frames` tramas a `rate` Hz; `wc_start`: WALCLK al arrancar.
    pub fn new(n: usize, frames: u32, rate: u32, wc_start: u32) -> Tracker {
        assert!(n >= 2);
        let pticks = frames as u64 * super::WALCLK_HZ as u64 / rate as u64;
        Tracker { n, pticks, wc_last: wc_start, elapsed: 0, completed: 0, done: 0 }
    }

    /// Sin reloj: quien llama da en on_progress() los periodos terminados (AC'97,
    /// que los cuenta a partir del índice del descriptor actual).
    pub fn counting(n: usize) -> Tracker {
        assert!(n >= 2);
        Tracker { n, pticks: 1, wc_last: 0, elapsed: 0, completed: 0, done: 0 }
    }

    pub fn period_ticks(&self) -> u64 { self.pticks }
    pub fn completed(&self) -> u64 { self.completed }

    /// Interrupción con WALCLK = `wc` y el DMA en el periodo `cur`.
    /// None si no ha terminado ningún periodo desde la anterior.
    pub fn on_irq(&mut self, wc: u32, cur: usize) -> Option<Tick> {
        self.elapsed += wc.wrapping_sub(self.wc_last) as u64;
        self.wc_last = wc;
        self.on_progress(self.elapsed / self.pticks, cur)
    }

    /// Como on_irq, con una estimación `approx` de los periodos terminados desde
    /// el arranque; el valor exacto es el ≡ cur (mód n) más cercano a ella.
    pub fn on_progress(&mut self, approx: u64, cur: usize) -> Option<Tick> {
        let n = self.n as u64;
        let base = approx - approx % n + cur as u64;
        let exact = [base.saturating_sub(n), base, base + n].into_iter()
            .min_by_key(|c| c.abs_diff(approx)).unwrap();
        if exact <= self.completed {
            return None;
        }
        let pend = exact - self.completed;
        let (start, k) = if pend >= n {
            // Más de una vuelta: todo el búfer es viejo salvo lo que suena ahora.
            ((cur + 1) % self.n, self.n - 1)
        } else {
            (self.done, (cur + self.n - self.done) % self.n)
        };
        self.completed = exact;
        self.done = cur;
        if k == 0 {
            return None;
        }
        Some(Tick { first: start, count: k, missed: pend - k as u64 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: u32 = 256 * 500; // ticks de un periodo de 256 tramas a 48 kHz

    #[test]
    fn on_time() {
        let mut t = Tracker::new(4, 256, 48_000, 1000);
        for i in 1..=10u32 {
            let tick = t.on_irq(1000 + i * P + 50, (i % 4) as usize).unwrap();
            assert_eq!(tick, Tick { first: ((i - 1) % 4) as usize, count: 1, missed: 0 });
        }
    }

    #[test]
    fn late_two_periods() {
        let mut t = Tracker::new(4, 256, 48_000, 0);
        assert_eq!(t.on_irq(P, 1).unwrap().first, 0);
        // Llega tras 3 periodos más: el DMA está en el 0 (1 + 3 = 4 ≡ 0).  Ninguno
        // de los 3 pendientes ha sonado aún con datos viejos: 3 ciclos, nada perdido.
        let tick = t.on_irq(4 * P + 10, 0).unwrap();
        assert_eq!(tick, Tick { first: 1, count: 3, missed: 0 });
        assert_eq!(t.on_irq(5 * P + 10, 1).unwrap(), Tick { first: 0, count: 1, missed: 0 });
    }

    #[test]
    fn full_lap() {
        let mut t = Tracker::new(4, 256, 48_000, 0);
        t.on_irq(P, 1);
        // 5 periodos después (más de una vuelta): DMA en 2; LPIB solo vería 1.
        let tick = t.on_irq(6 * P + 10, 2).unwrap();
        // Se rellenan los 3 que no suenan ahora; 5 - 3 = 2 sonaron con datos viejos.
        assert_eq!(tick, Tick { first: 3, count: 3, missed: 2 });
    }

    #[test]
    fn spurious_and_walclk_wrap() {
        let start = u32::MAX - P / 2;
        let mut t = Tracker::new(8, 256, 48_000, start);
        assert!(t.on_irq(start.wrapping_add(10), 0).is_none()); // nada terminado
        let tick = t.on_irq(start.wrapping_add(P + 10), 1).unwrap(); // WALCLK da la vuelta
        assert_eq!(tick, Tick { first: 0, count: 1, missed: 0 });
    }

    #[test]
    fn counting_mode_as_ac97() {
        // 8 periodos; on_progress recibe los descriptores terminados (CIV acumulado).
        let mut t = Tracker::counting(8);
        assert_eq!(t.on_progress(1, 1), Some(Tick { first: 0, count: 1, missed: 0 }));
        assert_eq!(t.on_progress(1, 1), None); // interrupción sin avance
        // Tarde 3 periodos, dentro del búfer: se rellenan seguidos, sin pérdida.
        assert_eq!(t.on_progress(4, 4), Some(Tick { first: 1, count: 3, missed: 0 }));
        // Más de una vuelta (DMA parado en LVI y rearrancado): xrun.
        let k = t.on_progress(4 + 31 + 8, (4 + 31 + 8) % 8).unwrap();
        assert!(k.missed > 0 && k.count == 7);
    }
}
