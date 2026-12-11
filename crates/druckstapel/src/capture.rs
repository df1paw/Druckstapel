//! Abfangen von Druckaufträgen und Einrichten des virtuellen Druckers.
//!
//! Linux: CUPS-Warteschlange „Druckstapel“ mit eigenem Backend
//!        (packaging/linux/druckstapel-backend). Das Backend legt jeden Auftrag
//!        als PDF in /var/spool/druckstapel/<benutzer>/ ab.
//! Windows: Drucker „Druckstapel“ mit dem eingebauten Treiber
//!        „Microsoft Print To PDF“ und einem lokalen Port, der eine Named Pipe ist.
//!        Die laufende App nimmt über die Pipe die PDF-Daten entgegen.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use druckstapel_core::JobMeta;

/// Legt PDF-Daten als neuen Auftrag in `dir` ab (atomar: erst .part, dann umbenennen).
pub fn store_job(dir: &Path, pdf: &[u8], meta: &JobMeta) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let base = dir.join(format!("auftrag-{ts}-{}-{n}", std::process::id()));
    std::fs::write(
        base.with_extension("json"),
        serde_json::to_vec_pretty(meta)?,
    )?;
    let part = base.with_extension("part");
    std::fs::write(&part, pdf)?;
    let pdf_path = base.with_extension("pdf");
    std::fs::rename(&part, &pdf_path)?;
    Ok(pdf_path)
}

/// Verschiebt einen Auftrag aus einem Eingangsverzeichnis in die Sitzung.
pub fn take_job(src: &Path, session_dir: &Path) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(session_dir)?;
    let name = src
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("ungültiger Pfad"))?;
    let dst = session_dir.join(name);
    if std::fs::rename(src, &dst).is_err() {
        // anderes Dateisystem oder fremder Eigentümer: kopieren und löschen
        std::fs::copy(src, &dst)?;
        let _ = std::fs::remove_file(src);
    }
    let meta_src = src.with_extension("json");
    if meta_src.exists() {
        let _ = std::fs::copy(&meta_src, dst.with_extension("json"));
        let _ = std::fs::remove_file(meta_src);
    }
    Ok(dst)
}

#[cfg(unix)]
pub fn install_printer() -> anyhow::Result<String> {
    let st = std::process::Command::new("lpadmin")
        .args([
            "-p",
            crate::paths::VIRTUAL_PRINTER,
            "-E",
            "-v",
            "druckstapel:/",
            "-P",
            "/usr/share/druckstapel/druckstapel.ppd",
            "-D",
            "Druckstapel – Aufträge sammeln",
        ])
        .status()?;
    if !st.success() {
        anyhow::bail!(
            "lpadmin ist fehlgeschlagen. Als root ausführen und prüfen, ob das Backend unter \
             /usr/lib/cups/backend/druckstapel installiert ist."
        );
    }
    Ok("Drucker „Druckstapel“ eingerichtet.".into())
}

#[cfg(unix)]
pub fn uninstall_printer() -> anyhow::Result<String> {
    std::process::Command::new("lpadmin")
        .args(["-x", crate::paths::VIRTUAL_PRINTER])
        .status()?;
    Ok("Drucker „Druckstapel“ entfernt.".into())
}

#[cfg(windows)]
pub fn install_printer() -> anyhow::Result<String> {
    let script = format!(
        "$ErrorActionPreference='Stop';\
         if (-not (Get-PrinterPort -Name '{pipe}' -ErrorAction SilentlyContinue)) {{ Add-PrinterPort -Name '{pipe}' }};\
         if (-not (Get-Printer -Name '{name}' -ErrorAction SilentlyContinue)) {{ \
           Add-Printer -Name '{name}' -DriverName 'Microsoft Print To PDF' -PortName '{pipe}' }}",
        pipe = crate::paths::PIPE_NAME,
        name = crate::paths::VIRTUAL_PRINTER
    );
    run_powershell(&script)?;
    // Programm bei Druckauftrag automatisch starten (Ereignisprotokoll + Aufgabenplaner)
    let exe = std::env::current_exe()?.to_string_lossy().into_owned();
    let xml = task_xml(&exe).replace('\'', "''");
    let task = format!(
        "$ErrorActionPreference='Stop';\
         wevtutil sl Microsoft-Windows-PrintService/Operational /e:true;\
         Register-ScheduledTask -TaskName '{TASK_NAME}' -Xml '{xml}' -Force | Out-Null"
    );
    let note = match run_powershell(&task) {
        Ok(_) => "",
        Err(_) => " (Autostart bei Druckauftrag konnte nicht eingerichtet werden)",
    };
    Ok(format!("Drucker „Druckstapel“ eingerichtet.{note}"))
}

#[cfg(windows)]
pub fn uninstall_printer() -> anyhow::Result<String> {
    let script = format!(
        "Unregister-ScheduledTask -TaskName '{TASK_NAME}' -Confirm:$false -ErrorAction SilentlyContinue;\
         Remove-Printer -Name '{name}' -ErrorAction SilentlyContinue;\
         Remove-PrinterPort -Name '{pipe}' -ErrorAction SilentlyContinue",
        pipe = crate::paths::PIPE_NAME,
        name = crate::paths::VIRTUAL_PRINTER
    );
    run_powershell(&script)?;
    Ok("Drucker „Druckstapel“ entfernt.".into())
}

#[cfg(windows)]
fn run_powershell(script: &str) -> anyhow::Result<()> {
    let out = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .output()?;
    if !out.status.success() {
        anyhow::bail!(
            "PowerShell-Fehler (Administratorrechte nötig?): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Startet den Empfang über die Named Pipe in einem Hintergrund-Thread.
/// Jede Verbindung des Druckerspoolers ist ein Auftrag.
#[cfg(windows)]
pub fn start_pipe_listener(spool: PathBuf) {
    std::thread::spawn(move || {
        if let Err(e) = pipe_loop(&spool) {
            eprintln!("Pipe-Empfang beendet: {e}");
        }
    });
}

#[cfg(windows)]
fn pipe_loop(spool: &Path) -> anyhow::Result<()> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{ReadFile, PIPE_ACCESS_INBOUND};
    use windows_sys::Win32::System::Pipes::*;

    let name: Vec<u16> = crate::paths::PIPE_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    loop {
        // Standard-DACL: Ersteller, SYSTEM (Spooler) und Administratoren haben Zugriff
        let h = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_INBOUND,
                PIPE_TYPE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                0,
                1 << 20,
                0,
                null(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            anyhow::bail!("Named Pipe konnte nicht angelegt werden (läuft die App schon?)");
        }
        let connected = unsafe { ConnectNamedPipe(h, null_mut()) } != 0
            || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
        if connected {
            let mut data = Vec::new();
            let mut buf = vec![0u8; 1 << 16];
            loop {
                let mut read = 0u32;
                let ok = unsafe {
                    ReadFile(h, buf.as_mut_ptr(), buf.len() as u32, &mut read, null_mut())
                };
                if ok == 0 || read == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..read as usize]);
            }
            if data.starts_with(b"%PDF") {
                let meta = JobMeta {
                    title: "Druckauftrag".into(),
                    ..Default::default()
                };
                if let Err(e) = store_job(spool, &data, &meta) {
                    eprintln!("Auftrag nicht gespeichert: {e}");
                }
            } else if !data.is_empty() {
                eprintln!(
                    "Empfangene Daten sind kein PDF ({} Bytes) – Treiber prüfen",
                    data.len()
                );
            }
        }
        unsafe {
            DisconnectNamedPipe(h);
            CloseHandle(h);
        }
    }
}

/// Wartet im System-Spooler ein Auftrag für „Druckstapel“? (Windows; sonst immer `true`)
#[cfg(not(windows))]
pub fn virtual_job_pending() -> bool {
    true
}

#[cfg(windows)]
pub fn virtual_job_pending() -> bool {
    use std::os::windows::process::CommandExt;
    let script = format!(
        "(Get-PrintJob -PrinterName '{}' -ErrorAction SilentlyContinue | Measure-Object).Count",
        crate::paths::VIRTUAL_PRINTER
    );
    // Der Auftrag taucht kurz nach dem Ereignis auf: einige Sekunden lang nachsehen
    for _ in 0..6 {
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output();
        match out {
            Ok(o) => {
                let n: u32 = String::from_utf8_lossy(&o.stdout).trim().parse().unwrap_or(1);
                if n > 0 {
                    return true;
                }
            }
            Err(_) => return true,
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    false
}

#[cfg(windows)]
const TASK_NAME: &str = "Druckstapel Start bei Druckauftrag";

/// Aufgabenplaner-Eintrag: bei jedem Spool-Ereignis (ID 800) `druckstapel gui --on-print` starten.
#[cfg(windows)]
fn task_xml(exe: &str) -> String {
    let exe = exe.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <EventTrigger>
      <Enabled>true</Enabled>
      <Subscription>&lt;QueryList&gt;&lt;Query Id="0" Path="Microsoft-Windows-PrintService/Operational"&gt;&lt;Select Path="Microsoft-Windows-PrintService/Operational"&gt;*[System[Provider[@Name='Microsoft-Windows-PrintService'] and (EventID=800)]]&lt;/Select&gt;&lt;/Query&gt;&lt;/QueryList&gt;</Subscription>
    </EventTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <GroupId>S-1-5-32-545</GroupId>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT5M</ExecutionTimeLimit>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>gui --on-print</Arguments>
    </Exec>
  </Actions>
</Task>"#
    )
}
