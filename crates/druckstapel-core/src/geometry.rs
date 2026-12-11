//! Einfache Geometrie: Rechtecke, Papierformate und affine Transformationen
//! (in PDF-Punkten, 1 pt = 1/72 Zoll).

use serde::{Deserialize, Serialize};

pub const MM: f64 = 72.0 / 25.4;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
}

/// Papierformat des Ausgabeblatts (immer im Hochformat angegeben).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Paper {
    A4,
    A3,
    A5,
    Letter,
    Legal,
}

impl Paper {
    /// Breite, Höhe im Hochformat in Punkten.
    pub fn size(self) -> (f64, f64) {
        match self {
            Paper::A4 => (595.276, 841.890),
            Paper::A3 => (841.890, 1190.551),
            Paper::A5 => (419.528, 595.276),
            Paper::Letter => (612.0, 792.0),
            Paper::Legal => (612.0, 1008.0),
        }
    }

    pub fn all() -> &'static [Paper] {
        &[Paper::A4, Paper::A3, Paper::A5, Paper::Letter, Paper::Legal]
    }

    pub fn label(self) -> &'static str {
        match self {
            Paper::A4 => "A4",
            Paper::A3 => "A3",
            Paper::A5 => "A5",
            Paper::Letter => "Letter",
            Paper::Legal => "Legal",
        }
    }

    /// CUPS-Medienname
    pub fn cups_media(self) -> &'static str {
        match self {
            Paper::A4 => "A4",
            Paper::A3 => "A3",
            Paper::A5 => "A5",
            Paper::Letter => "Letter",
            Paper::Legal => "Legal",
        }
    }
}

impl std::str::FromStr for Paper {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "a4" => Ok(Paper::A4),
            "a3" => Ok(Paper::A3),
            "a5" => Ok(Paper::A5),
            "letter" => Ok(Paper::Letter),
            "legal" => Ok(Paper::Legal),
            _ => Err(format!("unbekanntes Papierformat: {s}")),
        }
    }
}

/// Ausrichtung eines bedruckten Blatts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Orientation {
    Portrait,
    Landscape,
}

impl Orientation {
    pub fn of(w: f64, h: f64) -> Self {
        if w > h {
            Orientation::Landscape
        } else {
            Orientation::Portrait
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Orientation::Portrait => "Hochformat",
            Orientation::Landscape => "Querformat",
        }
    }
}

/// Affine Abbildung im PDF-Sinn: x' = a x + c y + e, y' = b x + d y + f
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine(pub [f64; 6]);

impl Affine {
    pub const IDENTITY: Affine = Affine([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    pub fn translate(tx: f64, ty: f64) -> Self {
        Affine([1.0, 0.0, 0.0, 1.0, tx, ty])
    }
    pub fn scale(s: f64) -> Self {
        Affine([s, 0.0, 0.0, s, 0.0, 0.0])
    }

    /// Erst `self`, dann `next` anwenden.
    pub fn then(self, next: Affine) -> Affine {
        let [a1, b1, c1, d1, e1, f1] = self.0;
        let [a2, b2, c2, d2, e2, f2] = next.0;
        Affine([
            a1 * a2 + b1 * c2,
            a1 * b2 + b1 * d2,
            c1 * a2 + d1 * c2,
            c1 * b2 + d1 * d2,
            e1 * a2 + f1 * c2 + e2,
            e1 * b2 + f1 * d2 + f2,
        ])
    }

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }

    /// Dreht eine Box der Größe (w, h), deren linke untere Ecke bei 0/0 liegt,
    /// im Uhrzeigersinn um `deg` (0/90/180/270) und legt sie wieder bei 0/0 ab.
    /// Gibt Abbildung und neue Größe zurück.
    pub fn rotate_box_cw(deg: i64, w: f64, h: f64) -> (Affine, f64, f64) {
        match deg.rem_euclid(360) {
            90 => (Affine([0.0, -1.0, 1.0, 0.0, 0.0, w]), h, w),
            180 => (Affine([-1.0, 0.0, 0.0, -1.0, w, h]), w, h),
            270 => (Affine([0.0, 1.0, -1.0, 0.0, h, 0.0]), h, w),
            _ => (Affine::IDENTITY, w, h),
        }
    }

    pub fn invert(&self) -> Option<Affine> {
        let [a, b, c, d, e, f] = self.0;
        let det = a * d - b * c;
        if det.abs() < 1e-12 {
            return None;
        }
        let (ia, ib, ic, id) = (d / det, -b / det, -c / det, a / det);
        Some(Affine([
            ia,
            ib,
            ic,
            id,
            -(e * ia + f * ic),
            -(e * ib + f * id),
        ]))
    }

    /// Achsenparalleles Hüllrechteck eines transformierten Rechtecks [x0,y0,x1,y1]
    pub fn map_rect(&self, r: [f64; 4]) -> [f64; 4] {
        let pts =
            [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])].map(|(x, y)| self.apply(x, y));
        let xs = pts.map(|p| p.0);
        let ys = pts.map(|p| p.1);
        [
            xs.iter().cloned().fold(f64::INFINITY, f64::min),
            ys.iter().cloned().fold(f64::INFINITY, f64::min),
            xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
            ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
        ]
    }

    pub fn to_pdf(&self) -> String {
        self.0
            .iter()
            .map(|v| fmt_num(*v))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

pub fn fmt_num(v: f64) -> String {
    let v = if v.abs() < 1e-9 { 0.0 } else { v };
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".into()
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotate_90_maps_top_left_to_top_right() {
        let (m, nw, nh) = Affine::rotate_box_cw(90, 100.0, 200.0);
        assert_eq!((nw, nh), (200.0, 100.0));
        let (x, y) = m.apply(0.0, 200.0); // oben links
        assert!((x - 200.0).abs() < 1e-9 && (y - 100.0).abs() < 1e-9);
    }

    #[test]
    fn rotate_270_maps_top_left_to_bottom_left() {
        let (m, _, _) = Affine::rotate_box_cw(270, 100.0, 200.0);
        let (x, y) = m.apply(0.0, 200.0);
        assert!(x.abs() < 1e-9 && y.abs() < 1e-9);
    }

    #[test]
    fn invert_roundtrip() {
        let m = Affine::rotate_box_cw(90, 100.0, 200.0)
            .0
            .then(Affine::scale(0.5))
            .then(Affine::translate(3.0, 4.0));
        let (x, y) = m.apply(10.0, 20.0);
        let (bx, by) = m.invert().unwrap().apply(x, y);
        assert!((bx - 10.0).abs() < 1e-9 && (by - 20.0).abs() < 1e-9);
    }

    #[test]
    fn compose() {
        let m = Affine::translate(10.0, 0.0).then(Affine::scale(2.0));
        assert_eq!(m.apply(1.0, 1.0), (22.0, 2.0));
    }
}
