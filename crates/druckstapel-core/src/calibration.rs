//! Kalibrierung: Testseiten drucken und aus den Antworten des Benutzers die
//! Duplex-Parameter (Rückseite drehen? Reihenfolge umkehren?) bestimmen.
//!
//! Ablauf manueller Duplex:
//!  1. Durchgang 1 druckt zwei Vorderseiten mit „1“ und „2“ und einem Pfeil nach oben.
//!  2. Der Benutzer legt den Stapel so ein, wie es im Profil beschrieben ist.
//!  3. Durchgang 2 druckt zwei Rückseiten „A“ und „B“ – ungedreht, normale Reihenfolge.
//!  4. Der Benutzer blättert Blatt „1“ wie eine Buchseite um und meldet, welcher
//!     Buchstabe dort steht und wohin der Pfeil zeigt.
//!     B statt A  → Rückseiten in umgekehrter Reihenfolge drucken.
//!     Pfeil unten → Rückseiten um 180° drehen.
//!     kein Buchstabe → Stapel muss anders herum eingelegt werden.
//!
//! Automatischer Duplex: ein Blatt mit „1“ vorne und „A“ hinten; nur die
//! Pfeilrichtung wird abgefragt.

use std::sync::Arc;

use lopdf::Dictionary;
use serde::{Deserialize, Serialize};

use crate::duplex::{AutoParams, ManualParams};
use crate::geometry::{fmt_num, Orientation, Paper};
use crate::pdf::{Composer, SourceDoc};
pub use crate::text::win_ansi;
use crate::text::{font_resources, text_line, FONT_BOLD as F2, FONT_REGULAR as F1};
use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CalibrationTest {
    ManualPortrait,
    ManualLandscape,
    AutoPortrait,
    AutoLandscape,
}

impl CalibrationTest {
    pub fn all() -> [CalibrationTest; 4] {
        [
            CalibrationTest::ManualPortrait,
            CalibrationTest::ManualLandscape,
            CalibrationTest::AutoPortrait,
            CalibrationTest::AutoLandscape,
        ]
    }
    pub fn orientation(self) -> Orientation {
        match self {
            CalibrationTest::ManualPortrait | CalibrationTest::AutoPortrait => {
                Orientation::Portrait
            }
            _ => Orientation::Landscape,
        }
    }
    pub fn is_manual(self) -> bool {
        matches!(
            self,
            CalibrationTest::ManualPortrait | CalibrationTest::ManualLandscape
        )
    }
    pub fn label(self) -> String {
        format!(
            "{} – {}{}",
            if self.is_manual() {
                "Manueller Duplex"
            } else {
                "Automatischer Duplex"
            },
            self.orientation().label(),
            match self.orientation() {
                Orientation::Portrait => " (normale Dokumente, 1/4/9 auf 1)",
                Orientation::Landscape => " (Broschüre, 2/8 auf 1)",
            }
        )
    }
    pub fn key(self) -> &'static str {
        match self {
            CalibrationTest::ManualPortrait => "manual-portrait",
            CalibrationTest::ManualLandscape => "manual-landscape",
            CalibrationTest::AutoPortrait => "auto-portrait",
            CalibrationTest::AutoLandscape => "auto-landscape",
        }
    }
}

impl std::str::FromStr for CalibrationTest {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::all()
            .into_iter()
            .find(|t| t.key() == s)
            .ok_or_else(|| format!("unbekannter Test: {s} (erlaubt: manual-portrait, manual-landscape, auto-portrait, auto-landscape)"))
    }
}

/// Testdruck: ein oder zwei PDF-Dateien, die nacheinander gedruckt werden.
pub struct CalibrationJob {
    /// Durchgänge; jeder Eintrag ist ein fertiges PDF
    pub passes: Vec<Vec<u8>>,
    /// Bei automatischem Test: doppelseitig drucken
    pub duplex: bool,
}

pub fn build_test(test: CalibrationTest, paper: Paper) -> Result<CalibrationJob, Error> {
    let (pw, ph) = paper.size();
    let (w, h) = match test.orientation() {
        Orientation::Portrait => (pw, ph),
        Orientation::Landscape => (ph, pw),
    };
    let what = test.orientation().label();
    if test.is_manual() {
        let front = page_pdf(
            w,
            h,
            &[
                Mark {
                    big: "1",
                    title: &format!("Blatt 1 – Vorderseite ({what})"),
                    note: FRONT_NOTE,
                },
                Mark {
                    big: "2",
                    title: &format!("Blatt 2 – Vorderseite ({what})"),
                    note: FRONT_NOTE,
                },
            ],
        )?;
        let back = page_pdf(
            w,
            h,
            &[
                Mark {
                    big: "A",
                    title: "Rückseite A (zuerst gedruckt)",
                    note: BACK_NOTE,
                },
                Mark {
                    big: "B",
                    title: "Rückseite B (als zweites gedruckt)",
                    note: BACK_NOTE,
                },
            ],
        )?;
        Ok(CalibrationJob {
            passes: vec![front, back],
            duplex: false,
        })
    } else {
        let pdf = page_pdf(
            w,
            h,
            &[
                Mark {
                    big: "1",
                    title: &format!("Vorderseite – automatischer Duplex ({what})"),
                    note: AUTO_NOTE,
                },
                Mark {
                    big: "A",
                    title: "Rückseite",
                    note: BACK_NOTE,
                },
            ],
        )?;
        Ok(CalibrationJob {
            passes: vec![pdf],
            duplex: true,
        })
    }
}

const FRONT_NOTE: &str = "Duplex-Test, Durchgang 1. Nach dem Druck den Stapel wie im Programm beschrieben wieder einlegen.";
const BACK_NOTE: &str =
    "Duplex-Test. Blatt mit der 1 aufrecht hinlegen, seitlich wie eine Buchseite umblättern.";
const AUTO_NOTE: &str =
    "Duplex-Test. Blatt seitlich wie eine Buchseite umblättern und die Rückseite prüfen.";

/// Fragen, die nach dem Testdruck gestellt werden.
pub fn question_letter(test: CalibrationTest) -> String {
    format!(
        "Lege Blatt „1“ so vor dich, dass die 1 aufrecht steht. Blättere es seitlich wie eine \
         Buchseite um ({}). Welcher Buchstabe steht auf der Rückseite?",
        match test.orientation() {
            Orientation::Portrait => "Drehachse ist die lange Kante",
            Orientation::Landscape => "Drehachse ist die kurze Kante",
        }
    )
}

pub const QUESTION_ARROW: &str =
    "Zeigt der Pfeil auf der Rückseite (nach dem Umblättern) nach oben oder nach unten?";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LetterSeen {
    A,
    B,
    /// Die Rückseite von Blatt 1 ist leer (A/B landeten auf der Vorderseite oder fehlen)
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArrowSeen {
    Up,
    Down,
}

impl std::str::FromStr for LetterSeen {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "a" => Ok(LetterSeen::A),
            "b" => Ok(LetterSeen::B),
            "none" | "leer" | "keiner" => Ok(LetterSeen::None),
            _ => Err(format!("erwartet a, b oder none, nicht {s}")),
        }
    }
}

impl std::str::FromStr for ArrowSeen {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "up" | "oben" => Ok(ArrowSeen::Up),
            "down" | "unten" => Ok(ArrowSeen::Down),
            _ => Err(format!("erwartet up oder down, nicht {s}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalibrationOutcome<T> {
    Ok(T),
    /// Der Stapel wurde falsch herum eingelegt: andere Einlege-Anweisung
    /// verwenden und den Test wiederholen.
    FlipStackAndRetry,
}

pub fn evaluate_manual(letter: LetterSeen, arrow: ArrowSeen) -> CalibrationOutcome<ManualParams> {
    match letter {
        LetterSeen::None => CalibrationOutcome::FlipStackAndRetry,
        l => CalibrationOutcome::Ok(ManualParams {
            reverse_backs: l == LetterSeen::B,
            rotate_back: arrow == ArrowSeen::Down,
            calibrated: true,
        }),
    }
}

pub fn evaluate_auto(arrow: ArrowSeen) -> AutoParams {
    AutoParams {
        rotate_back: arrow == ArrowSeen::Down,
        calibrated: true,
    }
}

struct Mark<'a> {
    big: &'a str,
    title: &'a str,
    note: &'a str,
}

fn page_pdf(w: f64, h: f64, marks: &[Mark]) -> Result<Vec<u8>, Error> {
    let sources: Vec<Arc<SourceDoc>> = vec![];
    let mut c = Composer::new(&sources);
    for m in marks {
        let mut s = Vec::<u8>::new();
        let min = w.min(h);
        // Rahmen
        s.extend(
            format!(
                "0.6 G 1 w 20 20 {} {} re S\n",
                fmt_num(w - 40.0),
                fmt_num(h - 40.0)
            )
            .as_bytes(),
        );
        // Pfeil nach oben, mittig im oberen Bereich
        let cx = w / 2.0;
        let top = h - 60.0;
        let len = min * 0.28;
        let head = len * 0.45;
        let shaft = head * 0.35;
        let pts = [
            (cx, top),
            (cx + head * 0.6, top - head),
            (cx + shaft / 2.0, top - head),
            (cx + shaft / 2.0, top - len),
            (cx - shaft / 2.0, top - len),
            (cx - shaft / 2.0, top - head),
            (cx - head * 0.6, top - head),
        ];
        s.extend(b"0 g\n");
        for (i, (x, y)) in pts.iter().enumerate() {
            s.extend(
                format!(
                    "{} {} {}\n",
                    fmt_num(*x),
                    fmt_num(*y),
                    if i == 0 { "m" } else { "l" }
                )
                .as_bytes(),
            );
        }
        s.extend(b"h f\n");
        s.extend(text_line(cx, top - len - 24.0, 18.0, F2, "OBEN", true));
        // Großes Zeichen
        let big_size = min * 0.38;
        let big_y = (top - len - 40.0) / 2.0 - big_size * 0.2 + 30.0;
        s.extend(text_line(cx, big_y.max(80.0), big_size, F2, m.big, true));
        // Titel und Hinweis
        s.extend(text_line(cx, 70.0, 14.0, F2, m.title, true));
        s.extend(text_line(cx, 48.0, 9.0, F1, m.note, true));
        c.push_raw_page(w, h, s, Dictionary::new(), Some(font_resources()))?;
    }
    c.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_evaluation() {
        assert_eq!(
            evaluate_manual(LetterSeen::B, ArrowSeen::Down),
            CalibrationOutcome::Ok(ManualParams {
                reverse_backs: true,
                rotate_back: true,
                calibrated: true
            })
        );
        assert_eq!(
            evaluate_manual(LetterSeen::A, ArrowSeen::Up),
            CalibrationOutcome::Ok(ManualParams {
                reverse_backs: false,
                rotate_back: false,
                calibrated: true
            })
        );
        assert_eq!(
            evaluate_manual(LetterSeen::None, ArrowSeen::Up),
            CalibrationOutcome::FlipStackAndRetry
        );
    }

    #[test]
    fn test_pdfs_are_valid() {
        for t in CalibrationTest::all() {
            let job = build_test(t, Paper::A4).unwrap();
            for p in &job.passes {
                let d = SourceDoc::load_mem(p).unwrap();
                assert_eq!(d.page_count(), 2);
            }
        }
    }
}
