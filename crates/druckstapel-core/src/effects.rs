//! Bearbeitungen, die beim Ausgeben angewendet werden: Graustufen, Tinte sparen,
//! Wasserzeichen, Briefpapier, „nur Text“, Bundrand mit Lochmarken sowie
//! Markierungen (Stift, Text, Unterschrift) auf einzelnen Seiten.

use std::path::PathBuf;

use lopdf::{dictionary, Dictionary, Object};
use serde::{Deserialize, Serialize};

use crate::geometry::{fmt_num, MM};
use crate::text::{text_width, FONT_BOLD};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PunchMarks {
    #[default]
    None,
    /// 2-fach-Lochung (DIN ISO 838, Abstand 80 mm)
    Two,
    /// 4-fach-Lochung (Abstand je 80 mm)
    Four,
}

impl PunchMarks {
    pub fn label(self) -> &'static str {
        match self {
            PunchMarks::None => "keine",
            PunchMarks::Two => "2-fach (80 mm)",
            PunchMarks::Four => "4-fach (80 mm)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    /// In Graustufen umwandeln
    pub grayscale: bool,
    /// Inhalt aufhellen, 0.0 (aus) bis 0.8
    pub lighten: f64,
    /// Bilder entfernen, nur Text und Vektorgrafik drucken
    pub text_only: bool,
    /// Wasserzeichen-Text quer über das Blatt (leer = aus)
    pub watermark: String,
    /// Deckkraft des Wasserzeichens
    pub watermark_opacity: f64,
    /// PDF mit Briefpapier, wird unter jede (bzw. die erste) Seite gelegt
    pub letterhead: Option<PathBuf>,
    pub letterhead_first_only: bool,
    /// Zusätzlicher Bundrand links (Rückseiten bei Duplex: rechts) in mm
    pub binding_mm: f64,
    pub punch: PunchMarks,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            grayscale: false,
            lighten: 0.0,
            text_only: false,
            watermark: String::new(),
            watermark_opacity: 0.15,
            letterhead: None,
            letterhead_first_only: true,
            binding_mm: 0.0,
            punch: PunchMarks::None,
        }
    }
}

/// Markierung auf einer Seite. Koordinaten normiert (0..1) auf die angezeigte
/// Seite (inkl. /Rotate des Dokuments, ohne Drehung durch den Benutzer),
/// Ursprung oben links. Linienstärke/Schriftgröße in Punkt der Originalseite.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Mark {
    Ink {
        points: Vec<[f32; 2]>,
        width: f32,
        color: [f32; 3],
    },
    Text {
        pos: [f32; 2],
        text: String,
        size: f32,
        color: [f32; 3],
    },
}

/// Inhalt, der über das ganze Blatt gelegt wird, plus nötige ExtGStates.
pub fn sheet_overlay(e: &Effects, w: f64, h: f64) -> (Vec<u8>, Dictionary) {
    let mut c = Vec::new();
    let mut gs = Dictionary::new();
    let full = format!("0 0 {} {} re f\n", fmt_num(w), fmt_num(h));
    if e.grayscale {
        // Mischmodus „Saturation“ mit grauer Fläche: übernimmt Helligkeit und
        // Farbton des Hintergrunds, aber Sättigung 0 → Graustufen
        gs.set(
            "DsGray",
            Object::Dictionary(
                dictionary! { "Type" => "ExtGState", "BM" => "Saturation", "ca" => 1.0 },
            ),
        );
        c.extend(format!("q /DsGray gs 0.5 g {full}Q\n").as_bytes());
    }
    if e.lighten > 0.001 {
        let a = e.lighten.clamp(0.0, 0.85);
        gs.set(
            "DsLight",
            Object::Dictionary(dictionary! { "Type" => "ExtGState", "ca" => a }),
        );
        c.extend(format!("q /DsLight gs 1 g {full}Q\n").as_bytes());
    }
    let wm = e.watermark.trim();
    if !wm.is_empty() {
        let a = e.watermark_opacity.clamp(0.02, 1.0);
        gs.set(
            "DsWm",
            Object::Dictionary(dictionary! { "Type" => "ExtGState", "ca" => a }),
        );
        let angle = h.atan2(w);
        let diag = (w * w + h * h).sqrt();
        let size = (0.75 * diag / (text_width(wm, 1.0, true)).max(0.01)).min(h.min(w) * 0.35);
        let tw = text_width(wm, size, true);
        let (sn, cs) = angle.sin_cos();
        // Text mittig, entlang der Diagonale
        c.extend(
            format!(
                "q /DsWm gs 0.5 g {} {} {} {} {} {} cm BT /{FONT_BOLD} {} Tf {} {} Td ",
                fmt_num(cs),
                fmt_num(sn),
                fmt_num(-sn),
                fmt_num(cs),
                fmt_num(w / 2.0),
                fmt_num(h / 2.0),
                fmt_num(size),
                fmt_num(-tw / 2.0),
                fmt_num(-size * 0.35)
            )
            .as_bytes(),
        );
        c.extend(crate::text::pdf_string(wm));
        c.extend(b" Tj ET Q\n");
    }
    (c, gs)
}

/// Lochmarken am Rand `x_edge` (0 = links, sonst rechts) eines Blatts der Höhe h.
pub fn punch_marks(p: PunchMarks, left: bool, w: f64, h: f64) -> Vec<u8> {
    let offsets: &[f64] = match p {
        PunchMarks::None => return vec![],
        PunchMarks::Two => &[-40.0, 40.0],
        PunchMarks::Four => &[-120.0, -40.0, 40.0, 120.0],
    };
    let x = if left { 12.0 * MM } else { w - 12.0 * MM };
    let r = 1.2 * MM;
    let arm = 3.0 * MM;
    let mut c = String::from("q 0.55 G 0.4 w\n");
    for off in offsets {
        let y = h / 2.0 + off * MM;
        if y < 0.0 || y > h {
            continue;
        }
        c.push_str(&format!(
            "{} {} m {} {} l S {} {} m {} {} l S\n",
            fmt_num(x - arm),
            fmt_num(y),
            fmt_num(x + arm),
            fmt_num(y),
            fmt_num(x),
            fmt_num(y - arm),
            fmt_num(x),
            fmt_num(y + arm)
        ));
        // Kreis aus vier Bézierkurven
        let k = 0.5523 * r;
        c.push_str(&format!(
            "{x0} {y} m {x0} {yk1} {xk0} {y1} {x} {y1} c {xk1} {y1} {x1} {yk1} {x1} {y} c {x1} {yk0} {xk1} {y0} {x} {y0} c {xk0} {y0} {x0} {yk0} {x0} {y} c S\n",
            x0 = fmt_num(x - r), x1 = fmt_num(x + r), y0 = fmt_num(y - r), y1 = fmt_num(y + r),
            xk0 = fmt_num(x - k), xk1 = fmt_num(x + k), yk0 = fmt_num(y - k), yk1 = fmt_num(y + k),
            x = fmt_num(x), y = fmt_num(y)
        ));
    }
    c.push_str("Q\n");
    c.into_bytes()
}

/// Leerer Form-XObject als Ersatz für entfernte Bilder.
pub fn empty_form() -> lopdf::Stream {
    lopdf::Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()] },
        Vec::new(),
    )
}
