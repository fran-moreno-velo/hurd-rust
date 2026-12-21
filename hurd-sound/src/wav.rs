//===================================================================================//
// wav: lectura de ficheros WAV                                                      //
//===================================================================================//
//
// PCM entero de 8, 16, 24 y 32 bits y coma flotante de 32 y 64 bits, también en
// formato WAVE_FORMAT_EXTENSIBLE.  El fichero entero se carga en memoria: un
// cliente de audio no debe leer del disco dentro del ciclo de tiempo real.

use std::path::Path;

use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat { U8, I16, I24, I32, F32, F64 }

impl SampleFormat {
    pub fn bytes(self) -> usize {
        match self { Self::U8 => 1, Self::I16 => 2, Self::I24 => 3, Self::I32 | Self::F32 => 4, Self::F64 => 8 }
    }
}

pub struct Wav {
    pub rate: u32,
    pub channels: usize,
    pub format: SampleFormat,
    data: Vec<u8>,
}

fn bad(m: &str) -> Error { Error::Backend(format!("WAV: {m}")) }

fn u16le(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o + 1]]) }
fn u32le(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) }

impl Wav {
    pub fn open(path: &Path) -> Result<Wav> {
        let b = std::fs::read(path).map_err(|e| bad(&format!("{}: {e}", path.display())))?;
        Wav::parse(b)
    }

    pub fn parse(b: Vec<u8>) -> Result<Wav> {
        if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
            return Err(bad("no es un fichero RIFF/WAVE"));
        }
        let mut fmt: Option<(u16, usize, u32, u16)> = None; // (tag, canales, Hz, bits)
        let mut data: Option<(usize, usize)> = None;
        let mut o = 12;
        while o + 8 <= b.len() {
            let id = &b[o..o + 4];
            let len = u32le(&b, o + 4) as usize;
            let body = o + 8;
            let end = body.saturating_add(len).min(b.len()); // tolera datos truncados
            match id {
                b"fmt " if len >= 16 && end - body >= 16 => {
                    let mut tag = u16le(&b, body);
                    let ch = u16le(&b, body + 2) as usize;
                    let rate = u32le(&b, body + 4);
                    let bits = u16le(&b, body + 14);
                    if tag == 0xfffe && len >= 40 && end - body >= 26 {
                        tag = u16le(&b, body + 24); // subformato (primeros 2 bytes del GUID)
                    }
                    fmt = Some((tag, ch, rate, bits));
                }
                b"data" => data = Some((body, end)),
                _ => {}
            }
            o = body + len + (len & 1); // los trozos van alineados a 2 bytes
        }
        let (tag, channels, rate, bits) = fmt.ok_or_else(|| bad("falta el trozo fmt"))?;
        let (d0, d1) = data.ok_or_else(|| bad("falta el trozo data"))?;
        let format = match (tag, bits) {
            (1, 8) => SampleFormat::U8,
            (1, 16) => SampleFormat::I16,
            (1, 24) => SampleFormat::I24,
            (1, 32) => SampleFormat::I32,
            (3, 32) => SampleFormat::F32,
            (3, 64) => SampleFormat::F64,
            _ => return Err(bad(&format!("formato no soportado (tipo {tag}, {bits} bits)"))),
        };
        if channels == 0 || rate == 0 {
            return Err(bad("cabecera inválida"));
        }
        let mut data = b;
        data.truncate(d1);
        data.drain(..d0);
        let frame = channels * format.bytes();
        data.truncate(data.len() / frame * frame);
        Ok(Wav { rate, channels, format, data })
    }

    pub fn frames(&self) -> usize { self.data.len() / (self.channels * self.format.bytes()) }
    pub fn seconds(&self) -> f64 { self.frames() as f64 / self.rate as f64 }

    /// Muestra (trama `i`, canal `ch`) en [-1, 1].  Fuera de rango: 0.
    #[inline]
    pub fn sample(&self, i: usize, ch: usize) -> f32 {
        if i >= self.frames() || ch >= self.channels { return 0.0; }
        let n = self.format.bytes();
        let o = (i * self.channels + ch) * n;
        let b = &self.data[o..o + n];
        match self.format {
            SampleFormat::U8 => (b[0] as f32 - 128.0) / 128.0,
            SampleFormat::I16 => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
            SampleFormat::I24 => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
            SampleFormat::I32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
            SampleFormat::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            SampleFormat::F64 => f64::from_le_bytes(b.try_into().unwrap()) as f32,
        }
    }
}

#[cfg(test)]
pub(crate) fn make_wav(rate: u32, channels: u16, bits: u16, tag: u16, samples: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + 8 + samples.len() as u32).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&tag.to_le_bytes());
    v.extend_from_slice(&channels.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    let ba = channels as u32 * bits as u32 / 8;
    v.extend_from_slice(&(rate * ba).to_le_bytes());
    v.extend_from_slice(&(ba as u16).to_le_bytes());
    v.extend_from_slice(&bits.to_le_bytes());
    v.extend_from_slice(b"LIST\x04\x00\x00\x00INFO"); // un trozo que hay que saltar
    v.extend_from_slice(b"data");
    v.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    v.extend_from_slice(samples);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let w = Wav::parse(make_wav(44_100, 2, 16, 1, &[0x00, 0x40, 0x00, 0xc0])).unwrap();
        assert_eq!((w.rate, w.channels, w.frames()), (44_100, 2, 1));
        assert_eq!((w.sample(0, 0), w.sample(0, 1)), (0.5, -0.5));
        let w = Wav::parse(make_wav(48_000, 1, 24, 1, &[0x00, 0x00, 0xc0])).unwrap();
        assert_eq!(w.sample(0, 0), -0.5);
        let w = Wav::parse(make_wav(48_000, 1, 32, 3, &0.25f32.to_le_bytes())).unwrap();
        assert_eq!(w.sample(0, 0), 0.25);
        let w = Wav::parse(make_wav(8_000, 1, 8, 1, &[192])).unwrap();
        assert_eq!(w.sample(0, 0), 0.5);
        assert_eq!(w.sample(5, 0), 0.0);
        assert!(Wav::parse(make_wav(8_000, 1, 12, 1, &[0])).is_err());
        assert!(Wav::parse(b"hola".to_vec()).is_err());
    }
}
