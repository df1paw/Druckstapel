//! Nur eine laufende Instanz: Sperrdatei im Konfigurationsordner.
//! Weitere Starts melden sich per Datei „raise.flag“ bei der laufenden Instanz und beenden sich.

use std::fs::{File, OpenOptions, TryLockError};
use std::sync::OnceLock;

use crate::paths;

static LOCK: OnceLock<File> = OnceLock::new();

/// `true`, wenn dieser Prozess die einzige Instanz ist (und bleibt, solange er läuft).
pub fn acquire() -> bool {
    let dir = paths::config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let Ok(f) = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("instanz.lock"))
    else {
        return true; // lieber doppelt starten als gar nicht
    };
    match f.try_lock() {
        Ok(()) => {
            let _ = std::fs::remove_file(dir.join("raise.flag"));
            let _ = LOCK.set(f);
            true
        }
        Err(TryLockError::WouldBlock) => false,
        Err(_) => true,
    }
}

/// Bittet die laufende Instanz, ihr Fenster zu zeigen.
pub fn request_raise() {
    let _ = std::fs::write(paths::config_dir().join("raise.flag"), b"1");
}

/// Wurde ein Öffnen angefordert? (löscht die Anforderung)
pub fn take_raise_request() -> bool {
    std::fs::remove_file(paths::config_dir().join("raise.flag")).is_ok()
}
