//! Einfache Textausgabe mit den PDF-Standardschriften Helvetica/Helvetica-Bold
//! (WinAnsi-Kodierung, keine Schrifteinbettung nötig).

use lopdf::{dictionary, Dictionary, Object};

use crate::geometry::fmt_num;

const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278,
    278, // ' '..'/'
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, // 0-9
    278, 278, 584, 584, 584, 556, 1015, // :..@
    667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667,
    611, 722, 667, 944, 667, 667, 611, // A-Z
    278, 278, 278, 469, 556, 333, // [..`
    556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, 556, 556, 333, 500,
    278, 556, 500, 722, 500, 500, 500, // a-z
    334, 260, 334, 584, // {..~
];

/// Breite eines WinAnsi-Zeichens in 1/1000 em (Helvetica; fett ≈ +6 %)
pub fn char_width(b: u8, bold: bool) -> f64 {
    let w = match b {
        32..=126 => HELVETICA[(b - 32) as usize] as f64,
        0xC4 | 0xC1 | 0xC0 => 667.0,
        0xD6 | 0xD3 => 778.0,
        0xDC => 722.0,
        0xDF => 611.0,
        _ => 556.0,
    };
    if bold {
        w * 1.06
    } else {
        w
    }
}

pub fn text_width(text: &str, size: f64, bold: bool) -> f64 {
    win_ansi(text)
        .iter()
        .map(|b| char_width(*b, bold))
        .sum::<f64>()
        * size
        / 1000.0
}

/// Wandelt Text in WinAnsi (CP1252) um; nicht darstellbare Zeichen werden zu „?“.
pub fn win_ansi(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| match c {
            '–' => 0x96,
            '—' => 0x97,
            '„' => 0x84,
            '“' => 0x93,
            '”' => 0x94,
            '‚' => 0x82,
            '‘' => 0x91,
            '’' => 0x92,
            '…' => 0x85,
            '€' => 0x80,
            '•' => 0x95,
            c if (c as u32) < 0x80 => c as u8,
            c if (0xA0..=0xFF).contains(&(c as u32)) => c as u32 as u8,
            _ => b'?',
        })
        .collect()
}

/// PDF-String-Literal mit Escapes
pub fn pdf_string(text: &str) -> Vec<u8> {
    let mut out = vec![b'('];
    for b in win_ansi(text) {
        if matches!(b, b'(' | b')' | b'\\') {
            out.push(b'\\');
        }
        out.push(b);
    }
    out.push(b')');
    out
}

/// Textzeile; `center` = x ist die Mitte.
pub fn text_line(x: f64, y: f64, size: f64, font: &str, text: &str, center: bool) -> Vec<u8> {
    let bold = font == FONT_BOLD;
    let x = if center {
        x - text_width(text, size, bold) / 2.0
    } else {
        x
    };
    let mut out = format!(
        "BT /{font} {} Tf {} {} Td ",
        fmt_num(size),
        fmt_num(x),
        fmt_num(y)
    )
    .into_bytes();
    out.extend(pdf_string(text));
    out.extend(b" Tj ET\n");
    out
}

pub const FONT_REGULAR: &str = "DsF1";
pub const FONT_BOLD: &str = "DsF2";

/// Font-Ressourcen (direkte Objekte, ohne Referenzen)
pub fn font_resources() -> Dictionary {
    let font = |base: &str| {
        Object::Dictionary(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => base,
            "Encoding" => "WinAnsiEncoding",
        })
    };
    let mut d = Dictionary::new();
    d.set(FONT_REGULAR, font("Helvetica"));
    d.set(FONT_BOLD, font("Helvetica-Bold"));
    d
}
