//===================================================================================//
// resample: cambio de frecuencia de muestreo (sinc con ventana, polifase)           //
//===================================================================================//
//
// La tarjeta va a 48 kHz y casi toda la música está a 44,1 kHz.  Cada muestra de
// salida es la convolución de la entrada con un sinc con ventana de Kaiser
// centrado en su instante; la tabla tiene PHASES fases y se interpola entre dos.
// Al bajar de frecuencia el corte se baja también (antialiasing).
//
// La entrada es de acceso aleatorio (el WAV entero está en memoria), así que no
// hace falta un búfer circular: basta la posición de lectura.

/// Coeficientes por fase al subir de frecuencia.  Al bajar se multiplica por el
/// factor (redondeado arriba): el filtro debe tener el mismo ancho en tiempo de
/// SALIDA para que la banda de transición no se ensanche y deje pasar alias.
pub const TAPS: usize = 48;
const PHASES: usize = 256;
const BETA: f64 = 8.0;

pub struct Resampler {
    /// Entrada por cada muestra de salida.
    step: f64,
    /// Posición actual en la entrada (en tramas).
    pos: f64,
    /// Coeficientes por fase.
    taps: usize,
    /// (PHASES + 1) x taps coeficientes.
    table: Vec<f32>,
}

fn bessel_i0(x: f64) -> f64 {
    let (mut s, mut t, mut k) = (1.0, 1.0, 1.0);
    while t > 1e-12 * s {
        t *= (x / (2.0 * k)) * (x / (2.0 * k));
        s += t;
        k += 1.0;
    }
    s
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Resampler {
        let step = in_rate as f64 / out_rate as f64;
        let cutoff = (1.0 / step).min(1.0) * 0.95; // fracción de Nyquist de la entrada
        let taps = TAPS * (step.ceil() as usize).max(1);
        let half = taps as f64 / 2.0;
        let mut table = Vec::with_capacity((PHASES + 1) * taps);
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let mut row = vec![0f64; taps];
            for (k, c) in row.iter_mut().enumerate() {
                // Distancia de la toma k al instante de salida (k = taps/2 - 1 es la
                // muestra justo antes del instante).
                let x = k as f64 - (half - 1.0) - frac;
                // Límite en x = 0 de sin(π c x) / (π x): c.
                let sinc = if x.abs() < 1e-12 { cutoff } else {
                    (std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x)
                };
                let r = x / half;
                let win = if r.abs() >= 1.0 { 0.0 } else { bessel_i0(BETA * (1.0 - r * r).sqrt()) / bessel_i0(BETA) };
                *c = sinc * win;
            }
            let sum: f64 = row.iter().sum(); // ganancia en continua = 1
            table.extend(row.iter().map(|c| (c / sum) as f32));
        }
        Resampler { step, pos: 0.0, taps, table }
    }

    pub fn is_identity(&self) -> bool { self.step == 1.0 }
    /// Posición actual en tramas de entrada.
    pub fn position(&self) -> f64 { self.pos }
    pub fn seek(&mut self, pos: f64) { self.pos = pos; }

    /// Índices de entrada (inclusive) que leerá la próxima llamada a `next`.
    pub fn window(&self) -> (isize, isize) {
        let i = self.pos.floor() as isize;
        if self.step == 1.0 { return (i, i); }
        let h = self.taps as isize / 2;
        (i - (h - 1), i + h)
    }

    /// Siguiente trama de salida.  `get(i)` da la muestra de entrada i (puede
    /// llamarse con índices negativos o pasado el final: debe devolver 0).
    #[inline]
    pub fn next(&mut self, mut get: impl FnMut(isize) -> f32) -> f32 {
        let i = self.pos.floor();
        let frac = self.pos - i;
        let i = i as isize;
        self.pos += self.step;
        if self.step == 1.0 {
            return get(i);
        }
        let ph = frac * PHASES as f64;
        let p = (ph as usize).min(PHASES - 1);
        let t = (ph - p as f64) as f32;
        let n = self.taps;
        let a = &self.table[p * n..(p + 1) * n];
        let b = &self.table[(p + 1) * n..(p + 2) * n];
        let base = i - (n as isize / 2 - 1);
        let mut acc = 0.0f32;
        for k in 0..n {
            let c = a[k] + t * (b[k] - a[k]);
            acc += c * get(base + k as isize);
        }
        acc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Amplitud de la componente `f` (Goertzel) en `x` muestreado a `rate`.
    fn tone_amp(x: &[f32], f: f64, rate: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * f / rate;
        let (mut s1, mut s2) = (0.0, 0.0);
        for &v in x {
            let s = v as f64 + 2.0 * w.cos() * s1 - s2;
            s2 = s1;
            s1 = s;
        }
        (s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2).sqrt() * 2.0 / x.len() as f64
    }

    fn convert(f: f64, from: u32, to: u32, secs: f64) -> Vec<f32> {
        let n = (from as f64 * secs) as usize;
        let x: Vec<f32> = (0..n).map(|i| (0.5 * (2.0 * std::f64::consts::PI * f * i as f64 / from as f64).sin()) as f32).collect();
        let mut r = Resampler::new(from, to);
        let m = (to as f64 * secs) as usize;
        let get = |i: isize| if i < 0 || i as usize >= x.len() { 0.0 } else { x[i as usize] };
        (0..m).map(|_| r.next(get)).collect()
    }

    #[test]
    fn upsample_44100_to_48000_keeps_tone() {
        let y = convert(1000.0, 44_100, 48_000, 1.0);
        let mid = &y[4800..43200]; // fuera de los bordes
        let a = tone_amp(mid, 1000.0, 48_000.0);
        assert!((a - 0.5).abs() < 0.005, "amplitud {a}");
        // Nada de energía en otra frecuencia cualquiera.
        assert!(tone_amp(mid, 3100.0, 48_000.0) < 1e-4);
    }

    #[test]
    fn upsample_keeps_treble() {
        // 16 kHz a 44,1 kHz: dentro de lo audible, debe pasar casi sin pérdida.
        let y = convert(16_000.0, 44_100, 48_000, 1.0);
        let a = tone_amp(&y[4800..43200], 16_000.0, 48_000.0);
        assert!(a > 0.5 * 0.944, "16 kHz atenuado: {a}"); // < 0,5 dB
    }

    #[test]
    fn downsample_96000_rejects_alias() {
        // 30 kHz no cabe en 48 kHz (Nyquist 24 kHz): debe desaparecer, no plegarse
        // a 18 kHz.
        let y = convert(30_000.0, 96_000, 48_000, 0.5);
        let alias = tone_amp(&y[2400..21600], 18_000.0, 48_000.0);
        assert!(alias < 0.0005, "alias {alias}"); // < -60 dB respecto a 0,5
        let y = convert(1000.0, 96_000, 48_000, 0.5);
        assert!((tone_amp(&y[2400..21600], 1000.0, 48_000.0) - 0.5).abs() < 0.005);
    }

    #[test]
    fn identity() {
        let mut r = Resampler::new(48_000, 48_000);
        assert!(r.is_identity());
        assert_eq!(r.next(|i| i as f32), 0.0);
        assert_eq!(r.next(|i| i as f32), 1.0);
    }
}
