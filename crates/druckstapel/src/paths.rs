//! Speicherorte für Einstellungen, Profile und Spool-Verzeichnisse.

use std::path::PathBuf;

use directories::ProjectDirs;

fn dirs() -> ProjectDirs {
    ProjectDirs::from("de", "Druckstapel", "Druckstapel").expect("kein Home-Verzeichnis gefunden")
}

pub fn config_dir() -> PathBuf {
    dirs().config_dir().to_path_buf()
}

pub fn profiles_file() -> PathBuf {
    config_dir().join("drucker-profile.json")
}

pub fn settings_file() -> PathBuf {
    config_dir().join("einstellungen.json")
}

/// Eingang für neue Aufträge dieses Benutzers (Windows-Pipe, `druckstapel add`)
pub fn user_spool() -> PathBuf {
    dirs().data_dir().join("eingang")
}

/// Bereits übernommene Aufträge der laufenden Sammelsitzung
pub fn session_dir() -> PathBuf {
    dirs().data_dir().join("sitzung")
}

/// Archiv gedruckter Aufträge
pub fn archive_dir() -> PathBuf {
    dirs().data_dir().join("archiv")
}

/// Dauerhafte Spar-Statistik
pub fn stats_file() -> PathBuf {
    config_dir().join("statistik.json")
}

/// Gespeicherte Unterschrift (Linienzüge)
pub fn signature_file() -> PathBuf {
    config_dir().join("unterschrift.json")
}

/// Systemweiter Eingang, in den das CUPS-Backend schreibt (nur Linux/Unix)
#[cfg(unix)]
pub fn system_spool() -> Option<PathBuf> {
    let user = std::env::var("USER")
        .ok()
        .or_else(|| std::env::var("LOGNAME").ok())?;
    Some(PathBuf::from("/var/spool/druckstapel").join(user))
}

#[cfg(not(unix))]
pub fn system_spool() -> Option<PathBuf> {
    None
}

/// Name der virtuellen Druckerwarteschlange
pub const VIRTUAL_PRINTER: &str = "Druckstapel";
#[cfg(windows)]
pub const PIPE_NAME: &str = r"\\.\pipe\druckstapel";
