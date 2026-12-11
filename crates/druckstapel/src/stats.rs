//! Dauerhafte Statistik über eingesparte Papierseiten.

use serde::{Deserialize, Serialize};

use crate::paths;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    /// Seiten, die ohne Druckstapel (einseitig, 1 pro Blatt, ungelöscht) gedruckt worden wären
    pub pages_total: u64,
    /// tatsächlich verbrauchte Blätter
    pub sheets_total: u64,
    pub jobs_printed: u64,
}

impl Stats {
    pub fn load() -> Self {
        std::fs::read(paths::stats_file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let f = paths::stats_file();
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(b) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(f, b);
        }
    }

    pub fn saved_total(&self) -> u64 {
        self.pages_total.saturating_sub(self.sheets_total)
    }

    pub fn add(&mut self, pages: u64, sheets: u64) {
        self.pages_total += pages;
        self.sheets_total += sheets;
        self.jobs_printed += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_pages_are_summed() {
        let mut s = Stats::default();
        s.add(20, 5);
        s.add(4, 4);
        assert_eq!(s.saved_total(), 15);
        assert_eq!(s.jobs_printed, 2);
    }
}
