//===================================================================================//
// hda::codec: rutas de salida del codec                                             //
//===================================================================================//
//
// En lugar de una tabla por modelo, se recorre el grafo de widgets desde cada pin
// de salida conectado (altavoz, auriculares o línea) hasta un conversor (Audio
// Output), y se programa todo lo que hay en el camino.  Así sirve tanto para el
// ALC272X del Acer como para el codec que emula VirtualBox.
//
// Lo que NO hace todavía: silenciar el altavoz al enchufar los auriculares (eventos
// no solicitados) ni excepciones por placa.  Todos los DAC encontrados reciben el
// mismo stream: suena lo mismo por todas las salidas.

use crate::hda::{verb12, verb4, Hda};
use crate::Result;

// Parámetros.
pub const PAR_AFG_CAP: u8 = 0x08;
pub const PAR_INAMP_CAP: u8 = 0x0d;
pub const PAR_OUTAMP_CAP: u8 = 0x12;

// Verbos "set".
pub const SET_CONNECT_SEL: u16 = 0x701;
pub const SET_POWER_STATE: u16 = 0x705;
pub const SET_CHANNEL_STREAMID: u16 = 0x706;
pub const SET_PIN_WIDGET_CONTROL: u16 = 0x707;
pub const SET_EAPD_BTLENABLE: u16 = 0x70c;
pub const GET_PIN_SENSE: u16 = 0xf09;
pub const SET_CONVERTER_FORMAT: u8 = 0x2; // verbo de 4 bits
pub const SET_AMP_GAIN_MUTE: u8 = 0x3; // verbo de 4 bits

// Capacidades de widget (parámetro 0x09).
pub const WCAP_IN_AMP: u32 = 1 << 1;
pub const WCAP_OUT_AMP: u32 = 1 << 2;
pub const WCAP_AMP_OVRD: u32 = 1 << 3;
pub const WCAP_CONN_LIST: u32 = 1 << 8;
pub const WCAP_DIGITAL: u32 = 1 << 9;
pub const WCAP_POWER: u32 = 1 << 10;

// Capacidades de pin (parámetro 0x0c).
pub const PINCAP_HP: u32 = 1 << 3;
pub const PINCAP_OUT: u32 = 1 << 4;
pub const PINCAP_EAPD: u32 = 1 << 16;

pub const PINCAP_PRESENCE: u32 = 1 << 2;
pub const PINCAP_IN: u32 = 1 << 5;
pub const PINCAP_VREF_50: u32 = 1 << 9;
pub const PINCAP_VREF_80: u32 = 1 << 12;

pub const PINCTL_OUT: u8 = 0x40;
pub const PINCTL_HP: u8 = 0x80;
pub const PINCTL_IN: u8 = 0x20;
pub const PINCTL_VREF_50: u8 = 0x01;
pub const PINCTL_VREF_80: u8 = 0x04;

// Amplificadores (payload de SET_AMP_GAIN_MUTE).
pub const AMP_OUT: u16 = 1 << 15;
pub const AMP_IN: u16 = 1 << 14;
pub const AMP_LEFT: u16 = 1 << 13;
pub const AMP_RIGHT: u16 = 1 << 12;
pub const AMP_MUTE: u16 = 1 << 7;

pub const TYPE_OUTPUT: u32 = 0x0;
pub const TYPE_INPUT: u32 = 0x1;
pub const TYPE_MIXER: u32 = 0x2;
pub const TYPE_SELECTOR: u32 = 0x3;
pub const TYPE_PIN: u32 = 0x4;

/// Formato del conversor: 48 kHz, 16 bits, 2 canales.
pub const FMT_48K_16_STEREO: u16 = 0x0011;

#[derive(Clone, Debug)]
pub struct Widget {
    pub nid: u8,
    pub caps: u32,
    pub conns: Vec<u8>,
    pub pincap: u32,
    pub pincfg: u32,
}

impl Widget {
    pub fn kind(&self) -> u32 { (self.caps >> 20) & 0xf }
}

/// Un salto de la ruta: el widget y la entrada por la que se llega al siguiente.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hop {
    pub nid: u8,
    /// Índice en la lista de conexiones (None para el DAC final).
    pub input: Option<u8>,
}

/// Ruta pin -> ... -> DAC.
#[derive(Clone, Debug)]
pub struct OutPath {
    pub pin: u8,
    pub hp: bool,
    pub hops: Vec<Hop>,
}

impl OutPath {
    pub fn dac(&self) -> u8 { self.hops.last().unwrap().nid }
}

/// Fuente de captura.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Micrófono interno (pin de micrófono con conexión fija).
    Internal,
    /// Micrófono externo (pin de micrófono en un jack).
    Mic,
    /// Entrada de línea.
    Line,
}

impl Source {
    pub fn parse(s: &str) -> Option<Source> {
        match s {
            "int" | "interno" | "internal" => Some(Source::Internal),
            "mic" => Some(Source::Mic),
            "line" | "linea" | "línea" => Some(Source::Line),
            _ => None,
        }
    }
}

/// Ruta ADC -> ... -> pin de entrada.
#[derive(Clone, Debug)]
pub struct InPath {
    pub source: Source,
    pub pin: u8,
    /// Desde el ADC hacia el pin: input = índice de la conexión que lleva al siguiente
    /// (None en el pin).
    pub hops: Vec<Hop>,
    /// Capturar solo el canal izquierdo y duplicarlo.  Los micrófonos internos
    /// digitales de muchos portátiles con Realtek dan el canal derecho invertido
    /// (Linux: "inv_dmic"); sumar los dos lo cancelaría.
    pub mono_left: bool,
}

impl InPath {
    pub fn adc(&self) -> u8 { self.hops[0].nid }
}

/// Grafo de un grupo de función de audio.
pub struct Codec {
    pub cad: u8,
    pub afg: u8,
    pub widgets: Vec<Widget>,
}

impl Codec {
    /// Lee el grupo de audio del codec `cad`.
    pub fn read(h: &mut Hda, cad: u8) -> Result<Codec> {
        let (fg0, nfg) = h.subnodes(cad, 0)?;
        let mut afg = None;
        for fg in fg0..fg0 + nfg {
            if h.param(cad, fg, super::PAR_FG_TYPE)? & 0xff == 1 {
                afg = Some(fg);
                break;
            }
        }
        let afg = afg.ok_or_else(|| crate::Error::Backend(format!("codec {cad}: sin grupo de audio")))?;
        let (w0, nw) = h.subnodes(cad, afg)?;
        let mut widgets = Vec::with_capacity(nw as usize);
        for nid in w0..w0 + nw {
            let caps = h.param(cad, nid, super::PAR_AUDIO_WIDGET_CAP)?;
            let conns = if caps & WCAP_CONN_LIST != 0 { h.connections(cad, nid)? } else { vec![] };
            let (pincap, pincfg) = if (caps >> 20) & 0xf == TYPE_PIN {
                (h.param(cad, nid, super::PAR_PIN_CAP)?,
                 h.command(verb12(cad, nid, super::VERB_GET_PIN_CONFIG, 0))?)
            } else { (0, 0) };
            widgets.push(Widget { nid, caps, conns, pincap, pincfg });
        }
        Ok(Codec { cad, afg, widgets })
    }

    pub fn widget(&self, nid: u8) -> Option<&Widget> {
        self.widgets.iter().find(|w| w.nid == nid)
    }

    /// Pines de salida analógicos conectados: altavoz, auriculares, línea.
    pub fn output_pins(&self) -> Vec<&Widget> {
        self.widgets.iter().filter(|w| {
            let conn = w.pincfg >> 30;          // 01 = no conectado
            let dev = (w.pincfg >> 20) & 0xf;   // 0 línea, 1 altavoz, 2 auriculares
            w.kind() == TYPE_PIN && w.pincap & PINCAP_OUT != 0 && w.caps & WCAP_DIGITAL == 0
                && conn != 0b01 && dev <= 2
        }).collect()
    }

    /// Busca un camino desde `nid` hasta un DAC analógico (profundidad limitada).
    fn to_dac(&self, nid: u8, depth: u32) -> Option<Vec<Hop>> {
        let w = self.widget(nid)?;
        if w.kind() == TYPE_OUTPUT {
            return (w.caps & WCAP_DIGITAL == 0).then(|| vec![Hop { nid, input: None }]);
        }
        if depth == 0 || !(w.kind() == TYPE_PIN || w.kind() == TYPE_MIXER || w.kind() == TYPE_SELECTOR) {
            return None;
        }
        for (i, &c) in w.conns.iter().enumerate() {
            if let Some(mut rest) = self.to_dac(c, depth - 1) {
                let mut v = vec![Hop { nid, input: Some(i as u8) }];
                v.append(&mut rest);
                return Some(v);
            }
        }
        None
    }

    pub fn output_paths(&self) -> Vec<OutPath> {
        self.output_pins().into_iter().filter_map(|p| {
            let hops = self.to_dac(p.nid, 4)?;
            let hp = (p.pincfg >> 20) & 0xf == 2 && p.pincap & PINCAP_HP != 0;
            Some(OutPath { pin: p.nid, hp, hops })
        }).collect()
    }

    /// Pines de entrada analógicos conectados, con el tipo de fuente.
    pub fn input_pins(&self) -> Vec<(&Widget, Source)> {
        self.widgets.iter().filter_map(|w| {
            let conn = w.pincfg >> 30;          // 00 jack, 01 nada, 10 fijo, 11 ambos
            let dev = (w.pincfg >> 20) & 0xf;   // 0xa micrófono, 0x8 línea
            if w.kind() != TYPE_PIN || w.pincap & PINCAP_IN == 0 || w.caps & WCAP_DIGITAL != 0
                || conn == 0b01 {
                return None;
            }
            match (dev, conn) {
                (0xa, 0b10) => Some((w, Source::Internal)),
                (0xa, _) => Some((w, Source::Mic)),
                (0x8, _) => Some((w, Source::Line)),
                _ => None,
            }
        }).collect()
    }

    /// Camino desde `nid` (ADC, mezclador o selector) hasta el pin `pin`.
    fn to_pin(&self, nid: u8, pin: u8, depth: u32) -> Option<Vec<Hop>> {
        if nid == pin {
            return Some(vec![Hop { nid, input: None }]);
        }
        let w = self.widget(nid)?;
        if depth == 0 || !matches!(w.kind(), TYPE_INPUT | TYPE_MIXER | TYPE_SELECTOR) {
            return None;
        }
        for (i, &c) in w.conns.iter().enumerate() {
            if let Some(mut rest) = self.to_pin(c, pin, depth - 1) {
                let mut v = vec![Hop { nid, input: Some(i as u8) }];
                v.append(&mut rest);
                return Some(v);
            }
        }
        None
    }

    /// Ruta de captura para `want` (None = la mejor disponible: interno, luego
    /// micrófono externo, luego línea).  Busca en todos los ADC analógicos.
    pub fn input_path(&self, want: Option<Source>, vendor: u32) -> Option<InPath> {
        let pins = self.input_pins();
        let order = match want {
            Some(s) => vec![s],
            None => vec![Source::Internal, Source::Mic, Source::Line],
        };
        let adcs: Vec<&Widget> = self.widgets.iter()
            .filter(|w| w.kind() == TYPE_INPUT && w.caps & WCAP_DIGITAL == 0).collect();
        for src in order {
            for (pin, _) in pins.iter().filter(|(_, s)| *s == src) {
                for adc in &adcs {
                    if let Some(hops) = self.to_pin(adc.nid, pin.nid, 4) {
                        let realtek = vendor >> 16 == 0x10ec;
                        return Some(InPath { source: src, pin: pin.nid, hops,
                                             mono_left: realtek && src == Source::Internal });
                    }
                }
            }
        }
        None
    }

    /// Programa una ruta de captura y deja su ADC escribiendo en el stream `tag`.
    /// `gain_db`: ganancia del amplificador de entrada del ADC (si lo tiene).
    pub fn enable_input(&self, h: &mut Hda, p: &InPath, tag: u8, gain_db: f32) -> Result<()> {
        let cad = self.cad;
        h.command(verb12(cad, self.afg, SET_POWER_STATE, 0))?;
        for hop in &p.hops {
            let w = self.widget(hop.nid).unwrap().clone();
            if w.caps & WCAP_POWER != 0 {
                h.command(verb12(cad, w.nid, SET_POWER_STATE, 0))?;
            }
            if let Some(idx) = hop.input {
                if w.kind() != TYPE_MIXER && w.conns.len() > 1 {
                    h.command(verb12(cad, w.nid, SET_CONNECT_SEL, idx))?;
                }
            }
            match w.kind() {
                TYPE_INPUT => {
                    h.command(verb4(cad, w.nid, SET_CONVERTER_FORMAT, FMT_48K_16_STEREO))?;
                    h.command(verb12(cad, w.nid, SET_CHANNEL_STREAMID, tag << 4))?;
                    if w.caps & WCAP_IN_AMP != 0 {
                        let caps = self.amp_caps(h, &w, false)?;
                        let gain = amp_gain(caps, gain_db);
                        let idx = (hop.input.unwrap_or(0) as u16) << 8;
                        if p.mono_left {
                            h.command(verb4(cad, w.nid, SET_AMP_GAIN_MUTE, AMP_IN | AMP_LEFT | idx | gain))?;
                            h.command(verb4(cad, w.nid, SET_AMP_GAIN_MUTE, AMP_IN | AMP_RIGHT | idx | AMP_MUTE))?;
                        } else {
                            h.command(verb4(cad, w.nid, SET_AMP_GAIN_MUTE,
                                            AMP_IN | AMP_LEFT | AMP_RIGHT | idx | gain))?;
                        }
                    }
                }
                TYPE_MIXER => {
                    if w.caps & WCAP_IN_AMP != 0 {
                        for i in 0..w.conns.len() as u16 {
                            let mute = if Some(i as u8) == hop.input { 0 } else { AMP_MUTE };
                            h.command(verb4(cad, w.nid, SET_AMP_GAIN_MUTE,
                                            AMP_IN | AMP_LEFT | AMP_RIGHT | (i << 8) | mute))?;
                        }
                    }
                }
                TYPE_SELECTOR => {
                    if w.caps & WCAP_IN_AMP != 0 {
                        let caps = self.amp_caps(h, &w, false)?;
                        let idx = (hop.input.unwrap_or(0) as u16) << 8;
                        h.command(verb4(cad, w.nid, SET_AMP_GAIN_MUTE,
                                        AMP_IN | AMP_LEFT | AMP_RIGHT | idx | (caps & 0x7f) as u16))?;
                    }
                }
                TYPE_PIN => {
                    let vref = if w.pincap & PINCAP_VREF_80 != 0 { PINCTL_VREF_80 }
                               else if w.pincap & PINCAP_VREF_50 != 0 { PINCTL_VREF_50 } else { 0 };
                    // Vref solo tiene sentido en micrófonos (alimentación del electret).
                    let vref = if p.source == Source::Line { 0 } else { vref };
                    h.command(verb12(cad, w.nid, SET_PIN_WIDGET_CONTROL, PINCTL_IN | vref))?;
                    if w.caps & WCAP_IN_AMP != 0 {
                        // Preamplificador del pin (boost) a 0 dB, sin silencio.
                        h.command(verb4(cad, w.nid, SET_AMP_GAIN_MUTE, AMP_IN | AMP_LEFT | AMP_RIGHT))?;
                    }
                }
                _ => {}
            }
            if w.caps & WCAP_OUT_AMP != 0 && w.kind() != TYPE_PIN {
                let gain = (self.amp_caps(h, &w, true)? & 0x7f) as u16;
                h.command(verb4(cad, w.nid, SET_AMP_GAIN_MUTE, AMP_OUT | AMP_LEFT | AMP_RIGHT | gain))?;
            }
        }
        Ok(())
    }

    /// ¿Hay algo enchufado en el pin?  None si el pin no detecta presencia.
    pub fn presence(&self, h: &mut Hda, pin: u8) -> Result<Option<bool>> {
        let w = match self.widget(pin) { Some(w) => w, None => return Ok(None) };
        if w.pincap & PINCAP_PRESENCE == 0 || (w.pincfg >> 30) != 0b00 {
            return Ok(None); // sin detección, o no es un jack
        }
        Ok(Some(h.command(verb12(self.cad, pin, GET_PIN_SENSE, 0))? & (1 << 31) != 0))
    }

    /// Activa o apaga la salida de un pin (sin tocar el resto de la ruta).
    pub fn set_pin_output(&self, h: &mut Hda, p: &OutPath, on: bool) -> Result<()> {
        let ctl = if on { PINCTL_OUT | if p.hp { PINCTL_HP } else { 0 } } else { 0 };
        h.command(verb12(self.cad, p.pin, SET_PIN_WIDGET_CONTROL, ctl))?;
        if let Some(w) = self.widget(p.pin) {
            if w.pincap & PINCAP_EAPD != 0 {
                h.command(verb12(self.cad, p.pin, SET_EAPD_BTLENABLE, if on { 0x02 } else { 0 }))?;
            }
        }
        Ok(())
    }

    /// Detiene un ADC.
    pub fn disable_adc(&self, h: &mut Hda, adc: u8) -> Result<()> {
        h.command(verb12(self.cad, adc, SET_CHANNEL_STREAMID, 0)).map(|_| ())
    }

    fn amp_caps(&self, h: &mut Hda, w: &Widget, out: bool) -> Result<u32> {
        let par = if out { PAR_OUTAMP_CAP } else { PAR_INAMP_CAP };
        let node = if w.caps & WCAP_AMP_OVRD != 0 { w.nid } else { self.afg };
        h.param(self.cad, node, par)
    }

    /// Programa una ruta y deja su DAC escuchando el stream `tag`.
    pub fn enable_path(&self, h: &mut Hda, p: &OutPath, tag: u8) -> Result<()> {
        let cad = self.cad;
        h.command(verb12(cad, self.afg, SET_POWER_STATE, 0))?;
        for hop in &p.hops {
            let w = self.widget(hop.nid).unwrap().clone();
            if w.caps & WCAP_POWER != 0 {
                h.command(verb12(cad, w.nid, SET_POWER_STATE, 0))?;
            }
            match w.kind() {
                TYPE_PIN | TYPE_SELECTOR => {
                    if w.conns.len() > 1 {
                        h.command(verb12(cad, w.nid, SET_CONNECT_SEL, hop.input.unwrap()))?;
                    }
                }
                TYPE_MIXER => {
                    // Entrada del camino abierta; las demás (bucles analógicos) cerradas.
                    if w.caps & WCAP_IN_AMP != 0 {
                        for i in 0..w.conns.len() as u16 {
                            let mute = if Some(i as u8) == hop.input { 0 } else { AMP_MUTE };
                            h.command(verb4(cad, w.nid, SET_AMP_GAIN_MUTE,
                                            AMP_IN | AMP_LEFT | AMP_RIGHT | (i << 8) | mute))?;
                        }
                    }
                }
                TYPE_OUTPUT => {
                    h.command(verb4(cad, w.nid, SET_CONVERTER_FORMAT, FMT_48K_16_STEREO))?;
                    h.command(verb12(cad, w.nid, SET_CHANNEL_STREAMID, tag << 4))?;
                }
                _ => {}
            }
            if w.caps & WCAP_OUT_AMP != 0 {
                // Ganancia: el paso de 0 dB (offset de las capacidades), sin silencio.
                let gain = (self.amp_caps(h, &w, true)? & 0x7f) as u16;
                h.command(verb4(cad, w.nid, SET_AMP_GAIN_MUTE, AMP_OUT | AMP_LEFT | AMP_RIGHT | gain))?;
            }
            if w.kind() == TYPE_PIN {
                let ctl = PINCTL_OUT | if p.hp { PINCTL_HP } else { 0 };
                h.command(verb12(cad, w.nid, SET_PIN_WIDGET_CONTROL, ctl))?;
                if w.pincap & PINCAP_EAPD != 0 {
                    h.command(verb12(cad, w.nid, SET_EAPD_BTLENABLE, 0x02))?;
                }
            }
        }
        Ok(())
    }

    /// Detiene un DAC (stream 0 = ninguno).
    pub fn disable_dac(&self, h: &mut Hda, dac: u8) -> Result<()> {
        h.command(verb12(self.cad, dac, SET_CHANNEL_STREAMID, 0)).map(|_| ())
    }
}

/// Valor de ganancia para un amplificador con capacidades `caps` (parámetro 0x0d
/// o 0x12): offset = paso de 0 dB, pasos de (stepsize + 1) * 0,25 dB.
pub fn amp_gain(caps: u32, db: f32) -> u16 {
    let ofs = (caps & 0x7f) as i32;
    let nsteps = ((caps >> 8) & 0x7f) as i32;
    let step_db = (((caps >> 16) & 0x7f) as f32 + 1.0) * 0.25;
    let g = ofs + (db / step_db).round() as i32;
    g.clamp(0, nsteps) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(nid: u8, kind: u32, conns: &[u8], pincap: u32, pincfg: u32) -> Widget {
        Widget { nid, caps: (kind << 20) | if conns.is_empty() { 0 } else { WCAP_CONN_LIST },
                 conns: conns.to_vec(), pincap, pincfg }
    }

    /// La parte de captura del ALC272X del Acer (volcado de Linux).
    fn alc272() -> Codec {
        Codec { cad: 0, afg: 1, widgets: vec![
            w(0x08, TYPE_INPUT, &[0x23], 0, 0),
            w(0x09, TYPE_INPUT, &[0x22], 0, 0),
            w(0x12, TYPE_PIN, &[], PINCAP_IN, 0x99a30930),             // mic interno
            w(0x13, TYPE_PIN, &[], PINCAP_IN, 0x411111f0),             // sin conectar
            w(0x18, TYPE_PIN, &[0x0e], 0x1734, 0x03a19820),            // jack de mic
            w(0x22, TYPE_MIXER, &[0x18, 0x19, 0x1a, 0x1b, 0x1d, 0x14, 0x15, 0x16, 0x0b, 0x12], 0, 0),
            w(0x23, TYPE_MIXER, &[0x18, 0x19, 0x1a, 0x1b, 0x1d, 0x14, 0x15, 0x16, 0x0b, 0x13], 0, 0),
        ]}
    }

    #[test]
    fn alc272_internal_mic() {
        let c = alc272();
        let p = c.input_path(None, 0x10ec0272).unwrap();
        assert_eq!(p.source, Source::Internal);
        assert_eq!(p.pin, 0x12);
        assert_eq!(p.adc(), 0x09);
        assert_eq!(p.hops, vec![Hop { nid: 0x09, input: Some(0) },
                                Hop { nid: 0x22, input: Some(9) },
                                Hop { nid: 0x12, input: None }]);
        assert!(p.mono_left);
    }

    #[test]
    fn alc272_external_mic() {
        let c = alc272();
        let p = c.input_path(Some(Source::Mic), 0x10ec0272).unwrap();
        assert_eq!((p.pin, p.adc(), p.mono_left), (0x18, 0x08, false));
        assert_eq!(p.hops[1], Hop { nid: 0x23, input: Some(0) });
        assert!(c.input_path(Some(Source::Line), 0x10ec0272).is_none());
    }

    #[test]
    fn gain() {
        // ADC 0x09 del ALC272: ofs 0x0b, 31 pasos de 1,5 dB.
        let caps = (0x05 << 16) | (0x1f << 8) | 0x0b;
        assert_eq!(amp_gain(caps, 0.0), 0x0b);
        assert_eq!(amp_gain(caps, 12.0), 0x13); // lo que usa Linux
        assert_eq!(amp_gain(caps, 100.0), 0x1f);
        assert_eq!(amp_gain(caps, -100.0), 0);
    }
}
