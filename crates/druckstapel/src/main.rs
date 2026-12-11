#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Druckstapel – virtueller Sammeldrucker für Linux und Windows.

mod analysis;
mod archive;
mod capture;
mod gui;
mod paths;
mod instance;
mod stats;
mod printing;
mod render;

use std::io::{BufRead, Write};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use druckstapel_core::calibration::{self, CalibrationOutcome, CalibrationTest};
use druckstapel_core::duplex::{DuplexMode, ALT_REINSERT_HINT, DEFAULT_REINSERT_HINT};
use druckstapel_core::{JobMeta, Layout, LayoutSettings, Paper, ProfileStore, Session};
use serde::{Deserialize, Serialize};

#[derive(Parser)]
#[command(
    name = "druckstapel",
    version,
    about = "Druckaufträge sammeln, Seiten löschen, N-up/Broschüre drucken"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(clap::Args, Clone)]
struct LayoutArgs {
    /// Seiten pro Blatt (1,2,4,6,8,9,16) oder „booklet“
    #[arg(short, long, default_value = "1")]
    layout: Layout,
    #[arg(short, long, default_value = "a4")]
    paper: Paper,
    /// Zu löschende Seiten, 1-basiert, z. B. „2,5-7“ (nach dem Zusammenfügen)
    #[arg(short, long)]
    delete: Option<String>,
    /// Außenrand in mm
    #[arg(long, default_value_t = 5.0)]
    margin: f64,
    /// Abstand zwischen Seiten in mm
    #[arg(long, default_value_t = 4.0)]
    gutter: f64,
    /// Rahmen um verkleinerte Seiten
    #[arg(long)]
    frames: bool,
    /// Seiten drehen, z. B. „3:90,5:180“ (Seite:Grad im Uhrzeigersinn)
    #[arg(long)]
    rotate: Option<String>,
    /// Leere Seiten automatisch entfernen
    #[arg(long)]
    remove_blank: bool,
    /// Weiße Ränder aller Seiten abschneiden (Inhalt wird größer)
    #[arg(long)]
    autocrop: bool,
    /// In Graustufen drucken
    #[arg(long)]
    gray: bool,
    /// Tinte sparen: Inhalt aufhellen, 0.0–0.8
    #[arg(long, default_value_t = 0.0)]
    lighten: f64,
    /// Bilder entfernen, nur Text/Vektorgrafik
    #[arg(long)]
    text_only: bool,
    /// Wasserzeichen-Text quer über das Blatt
    #[arg(long)]
    watermark: Option<String>,
    /// Briefpapier-PDF (unter die erste Seite jedes Auftrags gelegt)
    #[arg(long)]
    letterhead: Option<PathBuf>,
    /// Briefpapier unter alle Seiten legen
    #[arg(long)]
    letterhead_all: bool,
    /// Bundrand links in mm (Rückseiten bei Duplex rechts)
    #[arg(long, default_value_t = 0.0)]
    binding: f64,
    /// Lochmarken: none, 2, 4
    #[arg(long, default_value = "none")]
    punch: String,
}

impl LayoutArgs {
    fn settings(&self) -> anyhow::Result<LayoutSettings> {
        use druckstapel_core::effects::{Effects, PunchMarks};
        let punch = match self.punch.as_str() {
            "none" | "0" => PunchMarks::None,
            "2" => PunchMarks::Two,
            "4" => PunchMarks::Four,
            p => anyhow::bail!("--punch erwartet none, 2 oder 4, nicht {p}"),
        };
        Ok(LayoutSettings {
            layout: self.layout,
            paper: self.paper,
            margin_mm: self.margin,
            gutter_mm: self.gutter,
            frames: self.frames,
            effects: Effects {
                grayscale: self.gray,
                lighten: self.lighten,
                text_only: self.text_only,
                watermark: self.watermark.clone().unwrap_or_default(),
                letterhead: self.letterhead.clone(),
                letterhead_first_only: !self.letterhead_all,
                binding_mm: self.binding,
                punch,
                ..Default::default()
            },
            ..Default::default()
        })
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Grafische Oberfläche starten (Standard)
    Gui {
        /// Minimiert starten (für den Autostart); das Fenster öffnet sich bei neuen Aufträgen
        #[arg(long)]
        minimized: bool,
        /// Vom Windows-Aufgabenplaner bei jedem Druckauftrag gestartet: nur öffnen, wenn ein
        /// Auftrag für „Druckstapel“ wartet (intern)
        #[arg(long, hide = true)]
        on_print: bool,
    },
    /// PDFs zusammenfügen und anordnen, Ergebnis als PDF speichern
    Impose {
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        l: LayoutArgs,
        /// Ausgabe-PDF. Bei --duplex manual entstehen <name>-vorne.pdf und <name>-hinten.pdf
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, default_value = "simplex")]
        duplex: DuplexMode,
        /// Drucker, dessen Kalibrierprofil verwendet wird
        #[arg(long)]
        printer: Option<String>,
    },
    /// PDFs zusammenfügen, anordnen und drucken
    Print {
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        l: LayoutArgs,
        #[arg(long)]
        printer: Option<String>,
        #[arg(long, default_value = "simplex")]
        duplex: DuplexMode,
        #[arg(short = 'n', long, default_value_t = 1)]
        copies: u32,
    },
    /// PDF in den Sammeleingang legen (erscheint in der laufenden Oberfläche)
    Add { inputs: Vec<PathBuf> },
    /// Verfügbare Drucker anzeigen
    Printers,
    /// Duplex-Kalibrierung: Testseiten drucken und Antworten abfragen
    Calibrate {
        /// manual-portrait, manual-landscape, auto-portrait, auto-landscape
        test: CalibrationTest,
        #[arg(long)]
        printer: Option<String>,
        #[arg(short, long, default_value = "a4")]
        paper: Paper,
        /// Testseiten nur als PDF in dieses Verzeichnis schreiben, nicht drucken
        #[arg(long)]
        pdf_dir: Option<PathBuf>,
    },
    /// Gespeicherte Druckerprofile anzeigen
    Profiles,
    /// Programmsymbol als rohe RGBA-Bytes ausgeben (für die Paketierung)
    #[command(hide = true)]
    DebugIcon { size: u32, output: PathBuf },
    /// Seite eines PDFs mit dem eingebauten Renderer als PPM-Bild ausgeben (Diagnose)
    #[command(hide = true)]
    DebugRender {
        input: PathBuf,
        page: usize,
        output: PathBuf,
        #[arg(long, default_value_t = 50.0)]
        dpi: f32,
    },
    /// Virtuellen Drucker im System einrichten (Administratorrechte nötig)
    InstallPrinter,
    /// Virtuellen Drucker entfernen (Administratorrechte nötig)
    UninstallPrinter,
}

/// Dauerhafte Einstellungen der Oberfläche
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub layout: LayoutSettings,
    pub printer: Option<String>,
    pub duplex: DuplexMode,
    pub copies: u32,
    /// Nach dem Drucken die Aufträge ins Archiv kopieren
    pub archive_after_print: bool,
    /// Nach dem Drucken die Sammlung leeren
    pub clear_after_print: bool,
    /// Nach dem Drucken das Fenster wieder verstecken/minimieren
    pub minimize_after_print: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            layout: LayoutSettings::default(),
            printer: None,
            duplex: DuplexMode::Simplex,
            copies: 1,
            archive_after_print: true,
            clear_after_print: true,
            minimize_after_print: true,
        }
    }
}

impl AppSettings {
    pub fn load() -> Self {
        std::fs::read(paths::settings_file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) {
        let p = paths::settings_file();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, serde_json::to_vec_pretty(self).unwrap_or_default());
    }
}

fn main() {
    // Windows-Release ist eine GUI-Anwendung: für Kommandozeilenaufrufe die
    // Konsole des Aufrufers verwenden, damit Ausgaben sichtbar sind.
    #[cfg(windows)]
    if std::env::args().len() > 1 {
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(
                windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
            );
        }
    }
    let cli = Cli::parse();
    let res = match cli.cmd {
        None => start_gui(false, false),
        Some(Cmd::Gui {
            minimized,
            on_print,
        }) => start_gui(minimized, on_print),
        Some(cmd) => run_cli(cmd),
    };
    if let Err(e) = res {
        eprintln!("Fehler: {e:#}");
        std::process::exit(1);
    }
}

/// GUI starten – aber nur einmal. Weitere Starts holen das vorhandene Fenster nach vorn.
fn start_gui(minimized: bool, on_print: bool) -> anyhow::Result<()> {
    if !instance::acquire() {
        if !minimized && !on_print {
            instance::request_raise();
        }
        return Ok(());
    }
    if on_print && !capture::virtual_job_pending() {
        return Ok(());
    }
    gui::run(minimized || on_print)
}

fn load_session(inputs: &[PathBuf], l: &LayoutArgs) -> anyhow::Result<Session> {
    let delete = l.delete.as_deref();
    if inputs.is_empty() {
        anyhow::bail!("keine Eingabedateien angegeben");
    }
    let mut s = Session::new();
    for p in inputs {
        let title = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        s.add_job(
            p.clone(),
            JobMeta {
                title,
                ..Default::default()
            },
        )
        .map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
    }
    // Bearbeitungen beziehen sich auf die Seitennummern nach dem Zusammenfügen
    if let Some(spec) = &l.rotate {
        for part in spec.split(',').filter(|p| !p.trim().is_empty()) {
            let (page, deg) = part
                .split_once(':')
                .ok_or_else(|| anyhow::anyhow!("--rotate erwartet Seite:Grad, z. B. 3:90"))?;
            let page: usize = page.trim().parse()?;
            let deg: i64 = deg.trim().parse()?;
            if page == 0 || page > s.pages.len() || deg % 90 != 0 {
                anyhow::bail!("ungültige Drehung: {part}");
            }
            s.rotate_page(page - 1, deg);
        }
    }
    if l.remove_blank || l.autocrop {
        apply_analysis(&mut s, l.remove_blank, l.autocrop, None)?;
    }
    if let Some(d) = delete {
        s.delete_ranges(d)?;
    }
    Ok(s)
}

/// Leerseiten markieren und/oder Ränder zuschneiden (`only` = nur diese Position).
pub fn apply_analysis(
    s: &mut Session,
    remove_blank: bool,
    crop: bool,
    only: Option<usize>,
) -> anyhow::Result<usize> {
    let mut rasters: std::collections::HashMap<usize, render::Rasterizer> = Default::default();
    let mut changed = 0;
    for i in 0..s.pages.len() {
        if only.is_some_and(|o| o != i) || s.pages[i].deleted {
            continue;
        }
        let Some(item) = s.pages[i].slot.clone() else {
            continue;
        };
        let doc = item.page.doc;
        if !rasters.contains_key(&doc) {
            rasters.insert(
                doc,
                render::Rasterizer::new(std::fs::read(&s.jobs[doc].path)?)?,
            );
        }
        let info = s.jobs[doc].doc.pages[item.page.page].clone();
        let a = analysis::analyze(&rasters[&doc], item.page.page, &info);
        if remove_blank && a.blank {
            s.pages[i].deleted = true;
            changed += 1;
        } else if crop && a.content.is_some() {
            s.set_crop(i, a.content);
            changed += 1;
        }
    }
    Ok(changed)
}

fn pick_printer(p: Option<String>) -> anyhow::Result<String> {
    p.or_else(|| AppSettings::load().printer)
        .or_else(printing::default_printer)
        .filter(|p| !p.eq_ignore_ascii_case(paths::VIRTUAL_PRINTER))
        .or_else(|| printing::target_printers().into_iter().next())
        .ok_or_else(|| anyhow::anyhow!("kein Drucker gefunden – mit --printer angeben"))
}

fn wait_enter(prompt: &str) -> bool {
    println!("\n{prompt}\n[Enter] = weiter, „q“ + Enter = abbrechen");
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    !line.trim().eq_ignore_ascii_case("q")
}

fn ask(prompt: &str, choices: &[&str]) -> String {
    loop {
        print!("{prompt} [{}]: ", choices.join("/"));
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        let l = line.trim().to_ascii_lowercase();
        if choices.contains(&l.as_str()) {
            return l;
        }
    }
}

fn run_cli(cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Gui { .. } => unreachable!(),
        Cmd::Impose {
            inputs,
            l,
            output,
            duplex,
            printer,
        } => {
            let s = load_session(&inputs, &l)?;
            let store = ProfileStore::load(&paths::profiles_file());
            let profile = printer.as_deref().map(|p| store.get(p)).unwrap_or_default();
            let passes = s.render(&l.settings()?, duplex, &profile)?;
            if passes.len() == 1 {
                std::fs::write(&output, &passes[0].pdf)?;
                println!("{} geschrieben", output.display());
            } else {
                let stem = output.with_extension("");
                for (p, suffix) in passes.iter().zip(["vorne", "hinten"]) {
                    let f = PathBuf::from(format!("{}-{suffix}.pdf", stem.display()));
                    std::fs::write(&f, &p.pdf)?;
                    println!("{} geschrieben", f.display());
                }
            }
        }
        Cmd::Print {
            inputs,
            l,
            printer,
            duplex,
            copies,
        } => {
            let s = load_session(&inputs, &l)?;
            let printer = pick_printer(printer)?;
            let profile = ProfileStore::load(&paths::profiles_file()).get(&printer);
            let settings = l.settings()?;
            let duplex = if settings.layout.requires_duplex() && duplex == DuplexMode::Simplex {
                eprintln!("Hinweis: Broschüren brauchen Duplex – verwende manuellen Duplex.");
                DuplexMode::Manual
            } else {
                duplex
            };
            let passes = s.render(&settings, duplex, &profile)?;
            // Bei manuellem Duplex Kopien einzeln durchlaufen, damit der Stapel stimmt
            let (rounds, per_job) = if duplex == DuplexMode::Manual {
                (copies.max(1), 1)
            } else {
                (1, copies)
            };
            for _ in 0..rounds {
                for p in &passes {
                    if let Some(prompt) = &p.pass.prompt {
                        if !wait_enter(prompt) {
                            return Ok(());
                        }
                    }
                    printing::print(&printing::PrintRequest {
                        printer: &printer,
                        title: "Druckstapel",
                        pdf: &p.pdf,
                        duplex: p.pass.duplex,
                        paper: settings.paper,
                        copies: per_job,
                        grayscale: settings.effects.grayscale,
                    })?;
                }
            }
            println!("An „{printer}“ gesendet.");
        }
        Cmd::Add { inputs } => {
            for p in inputs {
                let bytes = std::fs::read(&p)?;
                let title = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let dst = capture::store_job(
                    &paths::user_spool(),
                    &bytes,
                    &JobMeta {
                        title,
                        ..Default::default()
                    },
                )?;
                println!("{} → {}", p.display(), dst.display());
            }
        }
        Cmd::Printers => {
            let def = printing::default_printer();
            for p in printing::list_printers() {
                let mark = if Some(&p) == def.as_ref() {
                    " (Standard)"
                } else {
                    ""
                };
                println!("{p}{mark}");
            }
        }
        Cmd::Profiles => {
            let store = ProfileStore::load(&paths::profiles_file());
            println!("{}", serde_json::to_string_pretty(&store)?);
            println!("(Datei: {})", paths::profiles_file().display());
        }
        Cmd::Calibrate {
            test,
            printer,
            paper,
            pdf_dir,
        } => calibrate_cli(test, printer, paper, pdf_dir)?,
        Cmd::DebugIcon { size, output } => std::fs::write(output, gui::app_icon_rgba(size))?,
        Cmd::DebugRender {
            input,
            page,
            output,
            dpi,
        } => {
            let r = render::Rasterizer::new(std::fs::read(input)?)?;
            let img = r.render_dpi(page.saturating_sub(1), dpi);
            let mut out = format!("P6\n{} {}\n255\n", img.width, img.height).into_bytes();
            for px in img.pixels.chunks_exact(4) {
                out.extend_from_slice(&px[..3]);
            }
            std::fs::write(output, out)?;
        }
        Cmd::InstallPrinter => println!("{}", capture::install_printer()?),
        Cmd::UninstallPrinter => println!("{}", capture::uninstall_printer()?),
    }
    Ok(())
}

fn calibrate_cli(
    test: CalibrationTest,
    printer: Option<String>,
    paper: Paper,
    pdf_dir: Option<PathBuf>,
) -> anyhow::Result<()> {
    let job = calibration::build_test(test, paper)?;
    if let Some(dir) = pdf_dir {
        std::fs::create_dir_all(&dir)?;
        for (i, p) in job.passes.iter().enumerate() {
            let f = dir.join(format!("kalibrierung-{}-{}.pdf", test.key(), i + 1));
            std::fs::write(&f, p)?;
            println!("{} geschrieben", f.display());
        }
        return Ok(());
    }
    let printer = pick_printer(printer)?;
    let path = paths::profiles_file();
    let mut store = ProfileStore::load(&path);
    println!("Kalibrierung: {} auf „{printer}“", test.label());
    let orientation = test.orientation();
    if test.is_manual() {
        loop {
            let hint = store.get(&printer).reinsert_hint;
            printing::print(&printing::PrintRequest {
                printer: &printer,
                title: "Druckstapel Test 1",
                pdf: &job.passes[0],
                duplex: None,
                paper,
                copies: 1,
                grayscale: false,
            })?;
            if !wait_enter(&format!("Zwei Vorderseiten werden gedruckt.\n\n{hint}")) {
                return Ok(());
            }
            printing::print(&printing::PrintRequest {
                printer: &printer,
                title: "Druckstapel Test 2",
                pdf: &job.passes[1],
                duplex: None,
                paper,
                copies: 1,
                grayscale: false,
            })?;
            wait_enter("Rückseiten werden gedruckt. Wenn beide Blätter fertig sind:");
            let letter: calibration::LetterSeen =
                ask(&calibration::question_letter(test), &["a", "b", "none"])
                    .parse()
                    .unwrap();
            let arrow = if letter == calibration::LetterSeen::None {
                calibration::ArrowSeen::Up
            } else {
                ask(calibration::QUESTION_ARROW, &["up", "down"])
                    .parse()
                    .unwrap()
            };
            match calibration::evaluate_manual(letter, arrow) {
                CalibrationOutcome::Ok(params) => {
                    *store.get_mut(&printer).manual_mut(orientation) = params;
                    store.save(&path)?;
                    println!(
                        "Gespeichert: Rückseiten {}, {}.",
                        if params.reverse_backs {
                            "rückwärts"
                        } else {
                            "vorwärts"
                        },
                        if params.rotate_back {
                            "um 180° gedreht"
                        } else {
                            "ungedreht"
                        }
                    );
                    return Ok(());
                }
                CalibrationOutcome::FlipStackAndRetry => {
                    let prof = store.get_mut(&printer);
                    prof.reinsert_hint = if prof.reinsert_hint == DEFAULT_REINSERT_HINT {
                        ALT_REINSERT_HINT.into()
                    } else {
                        DEFAULT_REINSERT_HINT.into()
                    };
                    store.save(&path)?;
                    println!(
                        "Der Stapel lag falsch herum. Die Anweisung wurde angepasst – Test wird wiederholt."
                    );
                }
            }
        }
    } else {
        printing::print(&printing::PrintRequest {
            printer: &printer,
            title: "Druckstapel Test",
            pdf: &job.passes[0],
            duplex: Some(druckstapel_core::duplex::FlipEdge::for_orientation(
                orientation,
            )),
            paper,
            copies: 1,
            grayscale: false,
        })?;
        wait_enter("Ein Testblatt wird doppelseitig gedruckt. Wenn es fertig ist:");
        let ok = ask("Wurde das Blatt beidseitig bedruckt?", &["j", "n"]);
        let prof = store.get_mut(&printer);
        if ok == "n" {
            prof.has_duplex_unit = false;
            store.save(&path)?;
            println!("Gespeichert: kein automatischer Duplex – bitte manuellen Duplex verwenden.");
            return Ok(());
        }
        let arrow: calibration::ArrowSeen = ask(calibration::QUESTION_ARROW, &["up", "down"])
            .parse()
            .unwrap();
        prof.has_duplex_unit = true;
        *prof.auto_mut(orientation) = calibration::evaluate_auto(arrow);
        store.save(&path)?;
        println!("Gespeichert.");
    }
    Ok(())
}
