//! Druckstapel – Kernbibliothek
//!
//! Plattformunabhängige Logik: Druckaufträge (PDF) sammeln, Seiten löschen,
//! N-up/Broschüre anordnen, Duplex-Durchgänge planen, Drucker kalibrieren.

pub mod calibration;
pub mod duplex;
pub mod effects;
pub mod geometry;
pub mod layout;
pub mod pdf;
pub mod session;
pub mod text;

pub use duplex::{DuplexMode, PrinterProfile, ProfileStore};
pub use geometry::{Orientation, Paper};
pub use layout::{Layout, LayoutSettings};
pub use session::{JobMeta, Session};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("PDF-Fehler: {0}")]
    Pdf(#[from] lopdf::Error),
    #[error("Ein-/Ausgabefehler: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON-Fehler: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Invalid(String),
}
