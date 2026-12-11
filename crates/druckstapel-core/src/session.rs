//! Sammelsitzung: abgefangene Druckaufträge, bearbeitete Seitenliste und
//! Erzeugung der fertigen Druck-PDFs.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::duplex::{plan, DuplexMode, PrintPass, PrinterProfile};
use crate::effects::Effects;
use crate::layout::{impose, Imposition, Layout, LayoutSettings, PageItem, Slot};
use crate::pdf::{Composer, PageRef, SheetSide, SourceDoc};
use crate::Error;

/// Metadaten eines Auftrags (liegt als `<name>.json` neben `<name>.pdf`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JobMeta {
    pub title: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub copies: u32,
}

pub struct Job {
    pub path: PathBuf,
    pub meta: JobMeta,
    pub doc: Arc<SourceDoc>,
}

/// Ein Eintrag der bearbeiteten Seitenliste.
#[derive(Debug, Clone, PartialEq)]
pub struct PageEntry {
    pub slot: Slot,
    /// Zum Löschen markiert (bleibt sichtbar, wird nicht gedruckt)
    pub deleted: bool,
}

#[derive(Default)]
pub struct Session {
    pub jobs: Vec<Job>,
    pub pages: Vec<PageEntry>,
    letterhead: std::sync::Mutex<Option<(PathBuf, Arc<SourceDoc>)>>,
}

pub struct RenderedPass {
    pub pass: PrintPass,
    pub pdf: Vec<u8>,
}

impl Session {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fügt ein PDF als neuen Auftrag hinzu; seine Seiten werden hinten angehängt.
    pub fn add_job(&mut self, path: PathBuf, meta: JobMeta) -> Result<usize, Error> {
        let doc = Arc::new(SourceDoc::load(&path)?);
        let idx = self.jobs.len();
        for p in 0..doc.page_count() {
            self.pages.push(PageEntry {
                slot: Some(PageItem::new(PageRef { doc: idx, page: p })),
                deleted: false,
            });
        }
        self.jobs.push(Job { path, meta, doc });
        Ok(idx)
    }

    /// Entfernt einen ganzen Auftrag aus der Seitenliste (Dokument bleibt intern
    /// geladen, damit Indizes stabil bleiben).
    pub fn remove_job_pages(&mut self, job: usize) {
        self.pages
            .retain(|e| e.slot.as_ref().map(|r| r.page.doc != job).unwrap_or(true));
    }

    pub fn toggle_deleted(&mut self, i: usize) {
        if let Some(e) = self.pages.get_mut(i) {
            e.deleted = !e.deleted;
        }
    }

    pub fn insert_blank(&mut self, at: usize) {
        let at = at.min(self.pages.len());
        self.pages.insert(
            at,
            PageEntry {
                slot: None,
                deleted: false,
            },
        );
    }

    pub fn move_page(&mut self, from: usize, to: usize) {
        if from < self.pages.len() && to < self.pages.len() && from != to {
            let e = self.pages.remove(from);
            self.pages.insert(to, e);
        }
    }

    /// Löscht Seiten nach 1-basierter Bereichsangabe wie „2,5-7“.
    pub fn delete_ranges(&mut self, spec: &str) -> Result<(), Error> {
        for i in parse_ranges(spec, self.pages.len())? {
            self.pages[i].deleted = true;
        }
        Ok(())
    }

    pub fn clear(&mut self) {
        self.jobs.clear();
        self.pages.clear();
    }

    pub fn sources(&self) -> Vec<Arc<SourceDoc>> {
        self.jobs.iter().map(|j| j.doc.clone()).collect()
    }

    /// Seitenliste ohne gelöschte Seiten
    pub fn active_slots(&self) -> Vec<Slot> {
        self.pages
            .iter()
            .filter(|e| !e.deleted)
            .map(|e| e.slot.clone())
            .collect()
    }

    /// Darstellungsgröße einer bearbeiteten Seite (Zuschnitt und Drehung berücksichtigt)
    pub fn item_size(&self, item: &PageItem) -> (f64, f64) {
        let info = &self.jobs[item.page.doc].doc.pages[item.page.page];
        let b = item.crop.unwrap_or(info.bbox);
        let (w, h) = (b[2] - b[0], b[3] - b[1]);
        if (info.rotate + item.rotate).rem_euclid(180) == 0 {
            (w, h)
        } else {
            (h, w)
        }
    }

    pub fn page_size(&self, r: PageRef) -> (f64, f64) {
        self.jobs[r.doc].doc.pages[r.page].display_size()
    }

    /// Dreht die Seite an Position `i` um `delta` Grad (Vielfaches von 90).
    pub fn rotate_page(&mut self, i: usize, delta: i64) {
        if let Some(Some(item)) = self.pages.get_mut(i).map(|e| e.slot.as_mut()) {
            item.rotate = (item.rotate + delta).rem_euclid(360);
        }
    }

    pub fn set_crop(&mut self, i: usize, crop: Option<[f64; 4]>) {
        if let Some(Some(item)) = self.pages.get_mut(i).map(|e| e.slot.as_mut()) {
            item.crop = crop;
        }
    }

    /// Rückseiten werden gespiegelt (Bundrand rechts), wenn doppelseitig gedruckt wird.
    pub fn impose(&self, settings: &LayoutSettings, mirror_backs: bool) -> Imposition {
        let slots = self.active_slots();
        let mut imp = impose(&slots, settings, &|it| self.item_size(it), mirror_backs);
        // Briefpapier unter die Seiten legen
        if settings.effects.letterhead.is_some() {
            let lh = PageRef {
                doc: self.jobs.len(),
                page: 0,
            };
            for side in &mut imp.sides {
                for p in &mut side.placements {
                    if !settings.effects.letterhead_first_only || p.page.page == 0 {
                        p.underlay = Some(lh);
                    }
                }
            }
        }
        imp
    }

    fn sources_with_letterhead(&self, e: &Effects) -> Result<Vec<Arc<SourceDoc>>, Error> {
        let mut sources = self.sources();
        if let Some(path) = &e.letterhead {
            let mut cache = self.letterhead.lock().unwrap();
            let doc = match cache.as_ref() {
                Some((p, d)) if p == path => d.clone(),
                _ => {
                    let d = Arc::new(SourceDoc::load(path).map_err(|err| {
                        Error::Invalid(format!(
                            "Briefpapier {} nicht lesbar: {err}",
                            path.display()
                        ))
                    })?);
                    *cache = Some((path.clone(), d.clone()));
                    d
                }
            };
            sources.push(doc);
        }
        Ok(sources)
    }

    /// Erzeugt die PDFs für alle Druckdurchgänge.
    pub fn render(
        &self,
        settings: &LayoutSettings,
        mode: DuplexMode,
        profile: &PrinterProfile,
    ) -> Result<Vec<RenderedPass>, Error> {
        let mirror = mode != DuplexMode::Simplex;
        let imp = self.impose(settings, mirror);
        let sources = self.sources_with_letterhead(&settings.effects)?;
        plan(&imp, mode, profile)
            .into_iter()
            .map(|pass| {
                let pdf = render_pass(&sources, &imp, &pass, &settings.effects)?;
                Ok(RenderedPass { pass, pdf })
            })
            .collect()
    }

    /// Ein einziges PDF zum Speichern (Seiten in Lesereihenfolge).
    /// `duplex`: Bundrand auf Rückseiten spiegeln.
    pub fn render_single(&self, settings: &LayoutSettings, duplex: bool) -> Result<Vec<u8>, Error> {
        let imp = self.impose(settings, duplex || settings.layout == Layout::Booklet);
        let sources = self.sources_with_letterhead(&settings.effects)?;
        let pass = PrintPass {
            sides: (0..imp.sides.len())
                .map(|i| crate::duplex::PassSide {
                    side: Some(i),
                    rotate180: false,
                })
                .collect(),
            duplex: None,
            prompt: None,
        };
        render_pass(&sources, &imp, &pass, &settings.effects)
    }
}

pub fn render_pass(
    sources: &[Arc<SourceDoc>],
    imp: &Imposition,
    pass: &PrintPass,
    effects: &Effects,
) -> Result<Vec<u8>, Error> {
    let mut c = Composer::new(sources);
    c.set_strip_images(effects.text_only);
    let (w, h) = imp
        .sides
        .first()
        .map(|s| (s.width, s.height))
        .unwrap_or((595.276, 841.89));
    for ps in &pass.sides {
        match ps.side {
            Some(i) => c.add_side(&imp.sides[i], ps.rotate180, effects)?,
            // Leerseiten bleiben leer (kein Wasserzeichen o. Ä.)
            None => c.add_side(&SheetSide::blank(w, h), false, &Effects::default())?,
        }
    }
    c.finish()
}

/// „1,3-5,8-“ → 0-basierte Indizes (offenes Ende = bis zur letzten Seite)
pub fn parse_ranges(spec: &str, len: usize) -> Result<Vec<usize>, Error> {
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let bad = || Error::Invalid(format!("ungültiger Seitenbereich: {part}"));
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => {
                let a: usize = if a.trim().is_empty() {
                    1
                } else {
                    a.trim().parse().map_err(|_| bad())?
                };
                let b: usize = if b.trim().is_empty() {
                    len
                } else {
                    b.trim().parse().map_err(|_| bad())?
                };
                (a, b)
            }
            None => {
                let a: usize = part.parse().map_err(|_| bad())?;
                (a, a)
            }
        };
        if a == 0 || b < a || b > len {
            return Err(bad());
        }
        out.extend((a - 1)..b);
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Aufträge in einem Spool-Verzeichnis (älteste zuerst).
pub fn list_spool(dir: &Path) -> Vec<(PathBuf, JobMeta)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut v: Vec<(SystemTime, PathBuf, JobMeta)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .map(|e| e.eq_ignore_ascii_case("pdf"))
                .unwrap_or(false)
        })
        .map(|p| {
            let meta = std::fs::read(p.with_extension("json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<JobMeta>(&b).ok())
                .unwrap_or_else(|| JobMeta {
                    title: p
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    ..Default::default()
                });
            let t = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            (t, p, meta)
        })
        .collect();
    v.sort_by_key(|(t, _, _)| *t);
    v.into_iter().map(|(_, p, m)| (p, m)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_ranges("1,3-4", 5).unwrap(), vec![0, 2, 3]);
        assert_eq!(parse_ranges("4-", 5).unwrap(), vec![3, 4]);
        assert!(parse_ranges("6", 5).is_err());
        assert!(parse_ranges("0", 5).is_err());
    }
}
