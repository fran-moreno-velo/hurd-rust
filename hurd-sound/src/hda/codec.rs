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

pub const PINCTL_OUT: u8 = 0x40;
pub const PINCTL_HP: u8 = 0x80;

// Amplificadores (payload de SET_AMP_GAIN_MUTE).
pub const AMP_OUT: u16 = 1 << 15;
pub const AMP_IN: u16 = 1 << 14;
pub const AMP_LEFT: u16 = 1 << 13;
pub const AMP_RIGHT: u16 = 1 << 12;
pub const AMP_MUTE: u16 = 1 << 7;

pub const TYPE_OUTPUT: u32 = 0x0;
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
