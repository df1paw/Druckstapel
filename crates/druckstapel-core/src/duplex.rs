//! Doppelseitiger Druck: Aufteilung in Druckdurchgänge und Druckerprofile
//! mit den Dreh-/Reihenfolge-Parametern aus der Kalibrierung.
//!
//! Konvention: Ein doppelseitiges Blatt wird immer „wie eine Buchseite“ seitlich
//! umgeblättert (bei Hochformat-Inhalt um die lange Kante, bei Querformat-Inhalt –
//! z. B. Broschüre, 2 auf 1 – um die kurze Kante). Alle Kalibrierparameter
//! beziehen sich auf diese Konvention und werden getrennt für Hoch- und
//! Querformat gespeichert, weil Drucker und Treiber beides unterschiedlich drehen.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::geometry::Orientation;
use crate::layout::Imposition;
use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DuplexMode {
    /// Einseitig
    Simplex,
    /// Drucker wendet selbst (Duplexeinheit)
    Auto,
    /// Erst Vorderseiten, dann Stapel wieder einlegen, dann Rückseiten
    Manual,
}

impl DuplexMode {
    pub fn label(self) -> &'static str {
        match self {
            DuplexMode::Simplex => "Einseitig",
            DuplexMode::Auto => "Doppelseitig (automatisch)",
            DuplexMode::Manual => "Doppelseitig (manuell wenden)",
        }
    }
}

impl std::str::FromStr for DuplexMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "none" | "simplex" | "einseitig" => Ok(DuplexMode::Simplex),
            "auto" | "automatic" => Ok(DuplexMode::Auto),
            "manual" | "manuell" => Ok(DuplexMode::Manual),
            _ => Err(format!("unbekannter Duplex-Modus: {s}")),
        }
    }
}

/// Kante, um die der Drucker beim automatischen Duplex wendet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlipEdge {
    Long,
    Short,
}

impl FlipEdge {
    /// Buchartiges Umblättern: Hochformat → lange Kante, Querformat → kurze Kante
    pub fn for_orientation(o: Orientation) -> Self {
        match o {
            Orientation::Portrait => FlipEdge::Long,
            Orientation::Landscape => FlipEdge::Short,
        }
    }
    pub fn cups_sides(self) -> &'static str {
        match self {
            FlipEdge::Long => "two-sided-long-edge",
            FlipEdge::Short => "two-sided-short-edge",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AutoParams {
    /// Rückseiten um 180° drehen
    pub rotate_back: bool,
    /// Wurde per Testdruck ermittelt
    pub calibrated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualParams {
    /// Rückseiten in umgekehrter Reihenfolge drucken
    pub reverse_backs: bool,
    /// Rückseiten um 180° drehen
    pub rotate_back: bool,
    pub calibrated: bool,
}

impl Default for ManualParams {
    fn default() -> Self {
        // Häufigster Fall bei Laserdruckern mit Ausgabe „Schrift nach unten“:
        // Stapel umgedreht einlegen, Rückseiten rückwärts drucken.
        Self {
            reverse_backs: true,
            rotate_back: false,
            calibrated: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrinterProfile {
    /// Drucker hat eine Duplexeinheit
    pub has_duplex_unit: bool,
    pub auto_portrait: AutoParams,
    pub auto_landscape: AutoParams,
    pub manual_portrait: ManualParams,
    pub manual_landscape: ManualParams,
    /// Anweisung, wie der Stapel beim manuellen Duplex wieder eingelegt wird
    pub reinsert_hint: String,
}

impl Default for PrinterProfile {
    fn default() -> Self {
        Self {
            has_duplex_unit: false,
            auto_portrait: AutoParams::default(),
            auto_landscape: AutoParams::default(),
            manual_portrait: ManualParams::default(),
            manual_landscape: ManualParams::default(),
            reinsert_hint: DEFAULT_REINSERT_HINT.into(),
        }
    }
}

pub const DEFAULT_REINSERT_HINT: &str =
    "Nimm den bedruckten Stapel aus dem Ausgabefach und lege ihn mit der bedruckten Seite \
     nach oben wieder in das Papierfach ein, ohne ihn zu drehen.";

pub const ALT_REINSERT_HINT: &str =
    "Nimm den bedruckten Stapel aus dem Ausgabefach und lege ihn mit der bedruckten Seite \
     nach unten wieder in das Papierfach ein, ohne ihn zu drehen.";

impl PrinterProfile {
    pub fn auto(&self, o: Orientation) -> AutoParams {
        match o {
            Orientation::Portrait => self.auto_portrait,
            Orientation::Landscape => self.auto_landscape,
        }
    }
    pub fn manual(&self, o: Orientation) -> ManualParams {
        match o {
            Orientation::Portrait => self.manual_portrait,
            Orientation::Landscape => self.manual_landscape,
        }
    }
    pub fn auto_mut(&mut self, o: Orientation) -> &mut AutoParams {
        match o {
            Orientation::Portrait => &mut self.auto_portrait,
            Orientation::Landscape => &mut self.auto_landscape,
        }
    }
    pub fn manual_mut(&mut self, o: Orientation) -> &mut ManualParams {
        match o {
            Orientation::Portrait => &mut self.manual_portrait,
            Orientation::Landscape => &mut self.manual_landscape,
        }
    }
}

/// Alle Druckerprofile, als JSON gespeichert (Schlüssel = Druckername).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileStore {
    pub printers: BTreeMap<String, PrinterProfile>,
}

impl ProfileStore {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
    pub fn get(&self, printer: &str) -> PrinterProfile {
        self.printers.get(printer).cloned().unwrap_or_default()
    }
    pub fn get_mut(&mut self, printer: &str) -> &mut PrinterProfile {
        self.printers.entry(printer.to_string()).or_default()
    }
}

/// Eine Blattseite in einem Druckdurchgang.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassSide {
    /// Index in `Imposition::sides`, `None` = Leerseite
    pub side: Option<usize>,
    pub rotate180: bool,
}

/// Ein Druckauftrag, der an den echten Drucker geht.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintPass {
    pub sides: Vec<PassSide>,
    /// Duplex-Kante für den Drucker (nur bei automatischem Duplex)
    pub duplex: Option<FlipEdge>,
    /// Hinweis, der vor diesem Durchgang angezeigt werden muss
    pub prompt: Option<String>,
}

/// Teilt die angeordneten Blattseiten in Druckdurchgänge auf.
pub fn plan(imp: &Imposition, mode: DuplexMode, profile: &PrinterProfile) -> Vec<PrintPass> {
    let n = imp.sides.len();
    let o = imp.orientation;
    match mode {
        DuplexMode::Simplex => vec![PrintPass {
            sides: (0..n)
                .map(|i| PassSide {
                    side: Some(i),
                    rotate180: false,
                })
                .collect(),
            duplex: None,
            prompt: None,
        }],
        DuplexMode::Auto => {
            let p = profile.auto(o);
            let total = n + n % 2;
            let sides = (0..total)
                .map(|i| PassSide {
                    side: (i < n).then_some(i),
                    rotate180: i % 2 == 1 && p.rotate_back,
                })
                .collect();
            vec![PrintPass {
                sides,
                duplex: Some(FlipEdge::for_orientation(o)),
                prompt: None,
            }]
        }
        DuplexMode::Manual => {
            let p = profile.manual(o);
            let sheets = n.div_ceil(2);
            let fronts: Vec<PassSide> = (0..sheets)
                .map(|s| PassSide {
                    side: Some(2 * s),
                    rotate180: false,
                })
                .collect();
            let mut backs: Vec<PassSide> = (0..sheets)
                .map(|s| PassSide {
                    side: (2 * s + 1 < n).then_some(2 * s + 1),
                    rotate180: p.rotate_back,
                })
                .collect();
            if p.reverse_backs {
                backs.reverse();
            }
            vec![
                PrintPass {
                    sides: fronts,
                    duplex: None,
                    prompt: None,
                },
                PrintPass {
                    sides: backs,
                    duplex: None,
                    prompt: Some(format!(
                        "Vorderseiten ({sheets} Blatt) sind gedruckt.\n\n{}\n\nDanach auf „Weiter“ klicken, um die Rückseiten zu drucken.",
                        profile.reinsert_hint
                    )),
                },
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::SheetSide;

    fn imp(n: usize) -> Imposition {
        Imposition {
            sides: (0..n).map(|_| SheetSide::blank(10.0, 20.0)).collect(),
            orientation: Orientation::Portrait,
            duplex_pairs: false,
        }
    }

    #[test]
    fn manual_reversed_with_odd_count() {
        let mut prof = PrinterProfile::default();
        prof.manual_portrait = ManualParams {
            reverse_backs: true,
            rotate_back: true,
            calibrated: true,
        };
        let passes = plan(&imp(5), DuplexMode::Manual, &prof);
        let f: Vec<_> = passes[0].sides.iter().map(|s| s.side).collect();
        let b: Vec<_> = passes[1].sides.iter().map(|s| s.side).collect();
        assert_eq!(f, vec![Some(0), Some(2), Some(4)]);
        // Blatt 3 hat keine Rückseite → Leerseite, damit der Stapel passt
        assert_eq!(b, vec![None, Some(3), Some(1)]);
        assert!(passes[1].sides.iter().all(|s| s.rotate180));
        assert!(passes[1].prompt.is_some());
    }

    #[test]
    fn auto_pads_and_rotates_backs() {
        let mut prof = PrinterProfile::default();
        prof.auto_portrait.rotate_back = true;
        let p = &plan(&imp(3), DuplexMode::Auto, &prof)[0];
        assert_eq!(p.sides.len(), 4);
        assert_eq!(p.duplex, Some(FlipEdge::Long));
        assert_eq!(
            p.sides.iter().map(|s| s.rotate180).collect::<Vec<_>>(),
            [false, true, false, true]
        );
        assert_eq!(p.sides[3].side, None);
    }
}
