//! Archiv gedruckter Aufträge: Kopien der Original-PDFs mit Zeitstempel.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use druckstapel_core::{JobMeta, Session};

pub struct ArchiveEntry {
    pub dir: PathBuf,
    pub label: String,
    pub titles: Vec<String>,
}

/// Lokale Zeit wäre schöner, UTC ist aber eindeutig und braucht keine Zeitzonen-Datenbank.
pub fn timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Kalenderdatum aus Tagen seit 1970 (Algorithmus von H. Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}_{:02}-{:02}-{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Kopiert alle Aufträge der Sitzung, die noch Seiten in der Liste haben, ins Archiv.
pub fn archive_session(root: &Path, s: &Session) -> anyhow::Result<PathBuf> {
    let mut dir = root.join(timestamp());
    let mut n = 1;
    while dir.exists() {
        n += 1;
        dir = root.join(format!("{}-{n}", timestamp()));
    }
    std::fs::create_dir_all(&dir)?;
    for (i, job) in s.jobs.iter().enumerate() {
        let used = s
            .pages
            .iter()
            .any(|e| e.slot.as_ref().map(|it| it.page.doc == i).unwrap_or(false));
        if !used {
            continue;
        }
        let name = format!("{:02}.pdf", i + 1);
        std::fs::copy(&job.path, dir.join(&name))?;
        std::fs::write(
            dir.join(&name).with_extension("json"),
            serde_json::to_vec_pretty(&job.meta)?,
        )?;
    }
    Ok(dir)
}

pub fn list(root: &Path) -> Vec<ArchiveEntry> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return vec![];
    };
    let mut v: Vec<ArchiveEntry> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| {
            let dir = e.path();
            let mut titles: Vec<(PathBuf, String)> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|f| f.path())
                .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
                .map(|p| {
                    let t = std::fs::read(&p)
                        .ok()
                        .and_then(|b| serde_json::from_slice::<JobMeta>(&b).ok())
                        .map(|m| m.title)
                        .unwrap_or_default();
                    (p, t)
                })
                .collect();
            titles.sort();
            ArchiveEntry {
                label: e
                    .file_name()
                    .to_string_lossy()
                    .replace('_', " ")
                    .replacen('-', ":", 0),
                titles: titles.into_iter().map(|t| t.1).collect(),
                dir,
            }
        })
        .collect();
    v.sort_by(|a, b| b.dir.cmp(&a.dir));
    v
}

/// PDFs eines Archiveintrags (sortiert) mit Metadaten
pub fn entry_jobs(dir: &Path) -> Vec<(PathBuf, JobMeta)> {
    let mut v: Vec<(PathBuf, JobMeta)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|f| f.path())
        .filter(|p| p.extension().map(|x| x == "pdf").unwrap_or(false))
        .map(|p| {
            let meta = std::fs::read(p.with_extension("json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            (p, meta)
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

#[cfg(test)]
mod tests {
    #[test]
    fn timestamp_format() {
        let t = super::timestamp();
        assert_eq!(t.len(), 19, "{t}");
        assert!(t.starts_with("20"));
    }
}
