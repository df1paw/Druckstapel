//! Seitenanordnung: N-up und Broschüre (Booklet).

use serde::{Deserialize, Serialize};

use crate::effects::{Effects, Mark};
use crate::geometry::{Orientation, Paper, Rect, MM};
use crate::pdf::{PageRef, Placement, SheetSide};

/// Eine Quellseite mit den Bearbeitungen des Benutzers.
#[derive(Debug, Clone, PartialEq)]
pub struct PageItem {
    pub page: PageRef,
    /// Zusätzliche Drehung im Uhrzeigersinn (0/90/180/270)
    pub rotate: i64,
    /// Zuschnitt in Seitenkoordinaten [x0,y0,x1,y1]
    pub crop: Option<[f64; 4]>,
    /// Markierungen (Stift, Text, Unterschrift)
    pub marks: Vec<Mark>,
}

impl PageItem {
    pub fn new(page: PageRef) -> Self {
        Self {
            page,
            rotate: 0,
            crop: None,
            marks: vec![],
        }
    }
}

/// Eine Seite der bearbeiteten Seitenliste: Quellseite oder Leerseite (`None`).
pub type Slot = Option<PageItem>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "n", rename_all = "lowercase")]
pub enum Layout {
    /// n Seiten pro Blattseite (1, 2, 4, 6, 8, 9, 16)
    NUp(u32),
    /// Gefaltetes Heft: 2 Seiten pro Blattseite, doppelseitig, Seitenfolge für Rückstichheftung
    Booklet,
}

impl Layout {
    pub fn label(&self) -> String {
        match self {
            Layout::NUp(n) => format!("{n} auf 1"),
            Layout::Booklet => "Broschüre".into(),
        }
    }
    pub fn presets() -> Vec<Layout> {
        vec![
            Layout::NUp(1),
            Layout::NUp(2),
            Layout::NUp(4),
            Layout::NUp(6),
            Layout::NUp(8),
            Layout::NUp(9),
            Layout::NUp(16),
            Layout::Booklet,
        ]
    }
    /// Broschüren müssen doppelseitig gedruckt werden.
    pub fn requires_duplex(&self) -> bool {
        matches!(self, Layout::Booklet)
    }
}

impl std::str::FromStr for Layout {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim().to_ascii_lowercase();
        if s == "booklet" || s == "broschuere" || s == "broschüre" {
            return Ok(Layout::Booklet);
        }
        let n: u32 = s
            .trim_end_matches("up")
            .trim_end_matches("-")
            .parse()
            .map_err(|_| format!("unbekanntes Layout: {s}"))?;
        if [1, 2, 4, 6, 8, 9, 16].contains(&n) {
            Ok(Layout::NUp(n))
        } else {
            Err(format!("nicht unterstützte Seitenzahl pro Blatt: {n}"))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutSettings {
    pub layout: Layout,
    pub paper: Paper,
    /// Außenrand in mm
    pub margin_mm: f64,
    /// Abstand zwischen den Seiten in mm (bei Broschüren: Bundsteg gesamt)
    pub gutter_mm: f64,
    /// Rahmen um jede verkleinerte Seite
    pub frames: bool,
    /// Bei N-up spaltenweise statt zeilenweise anordnen
    pub column_major: bool,
    /// Rechts-nach-links (z. B. für arabische/hebräische Hefte)
    pub right_to_left: bool,
    /// Bearbeitungen (Graustufen, Wasserzeichen, Bundrand …)
    #[serde(default)]
    pub effects: Effects,
}

impl Default for LayoutSettings {
    fn default() -> Self {
        Self {
            layout: Layout::NUp(1),
            paper: Paper::A4,
            margin_mm: 5.0,
            gutter_mm: 4.0,
            frames: false,
            column_major: false,
            right_to_left: false,
            effects: Effects::default(),
        }
    }
}

/// Ergebnis der Anordnung: Blattseiten in Druckreihenfolge.
/// Bei doppelseitigem Druck gilt: Index 0 = Blatt 1 vorne, 1 = Blatt 1 hinten, …
#[derive(Debug, Clone)]
pub struct Imposition {
    pub sides: Vec<SheetSide>,
    pub orientation: Orientation,
    /// true, wenn die Blattseiten paarweise als Vorder-/Rückseite gedacht sind
    pub duplex_pairs: bool,
}

/// Größe einer Quellseite (für die Wahl des Rasters).
pub type SizeLookup<'a> = &'a dyn Fn(&PageItem) -> (f64, f64);

/// `mirror_backs`: Blattseiten mit ungeradem Index sind Rückseiten (Bundrand rechts)
pub fn impose(
    slots: &[Slot],
    s: &LayoutSettings,
    size_of: SizeLookup,
    mirror_backs: bool,
) -> Imposition {
    match s.layout {
        Layout::NUp(n) => nup(slots, n.max(1) as usize, s, size_of, mirror_backs),
        Layout::Booklet => booklet(slots, s),
    }
}

/// Wählt Raster (Spalten, Zeilen) und Blattausrichtung so, dass die Seiten
/// möglichst groß werden.
pub fn choose_grid(
    n: usize,
    page_w: f64,
    page_h: f64,
    s: &LayoutSettings,
) -> (usize, usize, Orientation) {
    let (pw, ph) = s.paper.size();
    let m = s.margin_mm * MM;
    let g = s.gutter_mm * MM;
    let mut best = (1, n, Orientation::Portrait, -1.0f64);
    for c in 1..=n {
        if n % c != 0 {
            continue;
        }
        let r = n / c;
        for orient in [Orientation::Portrait, Orientation::Landscape] {
            let (w, h) = match orient {
                Orientation::Portrait => (pw, ph),
                Orientation::Landscape => (ph, pw),
            };
            let cw = (w - 2.0 * m - (c as f64 - 1.0) * g) / c as f64;
            let chh = (h - 2.0 * m - (r as f64 - 1.0) * g) / r as f64;
            if cw <= 0.0 || chh <= 0.0 {
                continue;
            }
            let scale = (cw / page_w).min(chh / page_h);
            if scale > best.3 + 1e-6 {
                best = (c, r, orient, scale);
            }
        }
    }
    (best.0, best.1, best.2)
}

fn nup(
    slots: &[Slot],
    n: usize,
    s: &LayoutSettings,
    size_of: SizeLookup,
    mirror_backs: bool,
) -> Imposition {
    let first = slots.iter().flatten().next();
    let (fw, fh) = first.map(size_of).unwrap_or(s.paper.size());
    let bind = s.effects.binding_mm.max(0.0) * MM;
    let mut grid_settings = s.clone();
    grid_settings.margin_mm += s.effects.binding_mm.max(0.0) / 2.0;
    let (cols, rows, orient) = choose_grid(n, fw, fh, &grid_settings);
    let (pw, ph) = s.paper.size();
    let (w, h) = match orient {
        Orientation::Portrait => (pw, ph),
        Orientation::Landscape => (ph, pw),
    };
    let m = s.margin_mm * MM;
    let g = s.gutter_mm * MM;
    let cw = (w - 2.0 * m - bind - (cols as f64 - 1.0) * g) / cols as f64;
    let ch = (h - 2.0 * m - (rows as f64 - 1.0) * g) / rows as f64;

    let mut sides = Vec::new();
    for (side_idx, chunk) in slots.chunks(n).enumerate() {
        let mut side = SheetSide::blank(w, h);
        side.frames = s.frames && n > 1;
        let back = mirror_backs && side_idx % 2 == 1;
        let x_off = if back { m } else { m + bind };
        if s.effects.punch != crate::effects::PunchMarks::None {
            side.punch = Some((s.effects.punch, !back));
        }
        for (i, slot) in chunk.iter().enumerate() {
            let (mut col, row) = if s.column_major {
                (i / rows, i % rows)
            } else {
                (i % cols, i / cols)
            };
            if s.right_to_left {
                col = cols - 1 - col;
            }
            let x = x_off + col as f64 * (cw + g);
            // PDF-Koordinaten: y wächst nach oben, Zeile 0 ist oben
            let y = h - m - (row as f64 + 1.0) * ch - row as f64 * g;
            if let Some(item) = slot {
                side.placements
                    .push(Placement::from_item(item, Rect::new(x, y, cw, ch), n == 1));
            }
        }
        sides.push(side);
    }
    if sides.is_empty() {
        sides.push(SheetSide::blank(w, h));
    }
    Imposition {
        sides,
        orientation: orient,
        duplex_pairs: false,
    }
}

/// Seitenfolge einer Rückstich-Broschüre.
/// Liefert für jedes Blatt (vorne links, vorne rechts, hinten links, hinten rechts)
/// als 0-basierte Indizes in die auf ein Vielfaches von 4 aufgefüllte Seitenliste.
pub fn booklet_order(page_count: usize) -> Vec<[usize; 4]> {
    let n = page_count.div_ceil(4).max(1) * 4;
    (0..n / 4)
        .map(|i| [n - 1 - 2 * i, 2 * i, 2 * i + 1, n - 2 - 2 * i])
        .collect()
}

fn booklet(slots: &[Slot], s: &LayoutSettings) -> Imposition {
    let (pw, ph) = s.paper.size();
    // Blatt quer, zwei Hochformat-Hälften
    let (w, h) = (ph, pw);
    let m = s.margin_mm * MM;
    let half_g = s.gutter_mm * MM / 2.0;
    let cw = w / 2.0 - m - half_g;
    let ch = h - 2.0 * m;
    let left = Rect::new(m, m, cw, ch);
    let right = Rect::new(w / 2.0 + half_g, m, cw, ch);

    let mut sides = Vec::new();
    for [fl, fr, bl, br] in booklet_order(slots.len()) {
        for (l, r) in [(fl, fr), (bl, br)] {
            let (l, r) = if s.right_to_left { (r, l) } else { (l, r) };
            let mut side = SheetSide::blank(w, h);
            side.frames = s.frames;
            for (idx, cell) in [(l, left), (r, right)] {
                if let Some(Some(item)) = slots.get(idx) {
                    side.placements
                        .push(Placement::from_item(item, cell, false));
                }
            }
            sides.push(side);
        }
    }
    Imposition {
        sides,
        orientation: Orientation::Landscape,
        duplex_pairs: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn booklet_8_pages() {
        // Blatt 1: vorne 8|1, hinten 2|7; Blatt 2: vorne 6|3, hinten 4|5
        let o = booklet_order(8);
        let one_based: Vec<[usize; 4]> = o
            .iter()
            .map(|a| [a[0] + 1, a[1] + 1, a[2] + 1, a[3] + 1])
            .collect();
        assert_eq!(one_based, vec![[8, 1, 2, 7], [6, 3, 4, 5]]);
    }

    #[test]
    fn booklet_pads_to_multiple_of_four() {
        assert_eq!(booklet_order(5).len(), 2);
        assert_eq!(booklet_order(1).len(), 1);
        assert_eq!(booklet_order(0).len(), 1);
    }

    #[test]
    fn grid_choice_for_a4_portrait_pages() {
        let s = LayoutSettings::default();
        let (w, h) = Paper::A4.size();
        assert_eq!(choose_grid(1, w, h, &s), (1, 1, Orientation::Portrait));
        assert_eq!(choose_grid(2, w, h, &s), (2, 1, Orientation::Landscape));
        assert_eq!(choose_grid(4, w, h, &s), (2, 2, Orientation::Portrait));
        assert_eq!(choose_grid(8, w, h, &s), (4, 2, Orientation::Landscape));
    }

    #[test]
    fn layout_parse() {
        assert_eq!("4".parse::<Layout>().unwrap(), Layout::NUp(4));
        assert_eq!("8up".parse::<Layout>().unwrap(), Layout::NUp(8));
        assert_eq!("booklet".parse::<Layout>().unwrap(), Layout::Booklet);
        assert!("5".parse::<Layout>().is_err());
    }
}
