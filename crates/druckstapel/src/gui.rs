//! Grafische Oberfläche (egui/eframe): Aufträge sammeln, Seiten bearbeiten,
//! Layout und Bearbeitungen wählen, drucken, Drucker kalibrieren, Archiv.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use druckstapel_core::calibration::{
    self, ArrowSeen, CalibrationOutcome, CalibrationTest, LetterSeen,
};
use druckstapel_core::duplex::{
    DuplexMode, FlipEdge, PrintPass, ALT_REINSERT_HINT, DEFAULT_REINSERT_HINT,
};
use druckstapel_core::effects::{Mark, PunchMarks};
use druckstapel_core::layout::{Layout, PageItem};
use druckstapel_core::pdf::PageRef;
use druckstapel_core::session::{list_spool, RenderedPass};
use druckstapel_core::{JobMeta, Paper, ProfileStore, Session};
use eframe::egui;
use egui_phosphor::regular as ph;

use crate::analysis::{self, PageAnalysis};
use crate::render::{Rasterizer, Rgba};
use crate::stats::Stats;
use crate::{archive, capture, paths, printing, AppSettings};

const THUMB_PX: u32 = 240;
const EDITOR_PX: u32 = 1100;

pub fn run(minimized: bool) -> anyhow::Result<()> {
    #[cfg(windows)]
    capture::start_pipe_listener(paths::user_spool());

    // Windows: bei Autostart gar nicht erst sichtbar werden (nur Symbol im Infobereich).
    // Warten Aufträge aus einer früheren Sitzung, öffnet sich das Fenster normal.
    let start_hidden =
        cfg!(windows) && minimized && list_spool(&paths::session_dir()).is_empty();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_visible(!start_hidden)
            .with_app_id("druckstapel")
            .with_title("Druckstapel")
            .with_icon(egui::IconData {
                rgba: app_icon_rgba(64),
                width: 64,
                height: 64,
            })
            .with_inner_size([1280.0, 840.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Druckstapel",
        options,
        Box::new(move |cc| {
            let mut app = App::new(cc);
            // Nur minimieren, wenn keine Aufträge warten
            app.start_minimized = minimized && app.session.jobs.is_empty();
            // Ohne Symbol im Infobereich wäre das versteckte Fenster nicht erreichbar
            #[cfg(windows)]
            if start_hidden && app._tray.is_none() {
                raise_native();
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("Oberfläche konnte nicht gestartet werden: {e}"))
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Pages,
    Result,
}

#[derive(Clone, Copy, PartialEq)]
enum AnalysisAction {
    RemoveBlank,
    Crop,
}

enum Msg {
    Thumb(PageRef, Rgba),
    ResultPage(u64, usize, Rgba),
    PrintDone(Result<(), String>),
    EditorImage(PageRef, Rgba),
    Analysis(AnalysisAction, Vec<(usize, PageRef, PageAnalysis)>),
}

struct PrintFlow {
    passes: Vec<RenderedPass>,
    next: usize,
    round: u32,
    rounds: u32,
    per_job_copies: u32,
    printer: String,
    paper: Paper,
    grayscale: bool,
    busy: bool,
    calibration: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum CalibStep {
    Choose,
    Printing,
    Answer,
}

struct Calib {
    test: CalibrationTest,
    step: CalibStep,
    letter: Option<LetterSeen>,
    arrow: Option<ArrowSeen>,
    both_sides: Option<bool>,
    message: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Tool {
    Pen,
    Text,
    Signature,
}

struct Editor {
    index: usize,
    page: PageRef,
    tex: Option<egui::TextureHandle>,
    tool: Tool,
    color: [f32; 3],
    width: f32,
    text: String,
    text_size: f32,
    current: Vec<[f32; 2]>,
    sig_strokes: Vec<Vec<[f32; 2]>>,
    sig_current: Vec<[f32; 2]>,
    sig_width: f32,
}

type Signature = Vec<Vec<[f32; 2]>>;

fn load_signature() -> Signature {
    std::fs::read(paths::signature_file())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_signature(s: &Signature) {
    let p = paths::signature_file();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, serde_json::to_vec(s).unwrap_or_default());
}

struct App {
    settings: AppSettings,
    store: ProfileStore,
    session: Session,
    printers: Vec<String>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    thumbs: HashMap<PageRef, egui::TextureHandle>,
    requested_thumbs: HashSet<usize>,
    result: Vec<Option<egui::TextureHandle>>,
    result_gen: u64,
    result_dirty: bool,
    tab: Tab,
    selected: Option<usize>,
    status: String,
    last_poll: Instant,
    flow: Option<PrintFlow>,
    calib: Option<Calib>,
    editor: Option<Editor>,
    signature: Signature,
    archive_open: bool,
    about_open: bool,
    about_tab: u8,
    about_icon: Option<egui::TextureHandle>,
    analysing: bool,
    start_minimized: bool,
    stats: Stats,
    /// Fenster nach dem Drucken verstecken (wird in `logic` ausgeführt)
    hide_pending: bool,
    /// Anzahl bisher gelaufener `logic`-Aufrufe
    frames: u32,
    /// (Originalseiten, Blätter) der aktuellen Sammlung
    job_stats: (u64, u64),
    /// Zeitpunkt, zu dem „immer im Vordergrund“ wieder aufgehoben wird
    raise_reset: Option<Instant>,
    /// Symbol im Infobereich der Taskleiste (muss am Leben bleiben)
    #[cfg(any(windows, target_os = "linux"))]
    _tray: Option<TrayHandle>,
    #[cfg(any(windows, target_os = "linux"))]
    was_minimized: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext) -> Self {
        spawn_spool_watcher(cc.egui_ctx.clone());
        setup_style(&cc.egui_ctx);
        let (tx, rx) = channel();
        let mut app = Self {
            settings: AppSettings::load(),
            store: ProfileStore::load(&paths::profiles_file()),
            session: Session::new(),
            printers: printing::target_printers(),
            tx,
            rx,
            thumbs: HashMap::new(),
            requested_thumbs: HashSet::new(),
            result: vec![],
            result_gen: 0,
            result_dirty: true,
            tab: Tab::Pages,
            selected: None,
            status: String::new(),
            last_poll: Instant::now() - Duration::from_secs(10),
            flow: None,
            calib: None,
            editor: None,
            signature: load_signature(),
            archive_open: false,
            about_open: false,
            about_tab: 0,
            about_icon: None,
            analysing: false,
            start_minimized: false,
            stats: Stats::load(),
            hide_pending: false,
            frames: 0,
            job_stats: (0, 0),
            raise_reset: None,
            #[cfg(any(windows, target_os = "linux"))]
            _tray: create_tray(cc.egui_ctx.clone()),
            #[cfg(any(windows, target_os = "linux"))]
            was_minimized: false,
        };
        if app
            .settings
            .printer
            .as_ref()
            .map(|p| !app.printers.contains(p))
            .unwrap_or(true)
        {
            app.settings.printer = printing::default_printer()
                .filter(|p| app.printers.contains(p))
                .or_else(|| app.printers.first().cloned());
        }
        // Aufträge einer früheren Sitzung wieder laden
        for (path, meta) in list_spool(&paths::session_dir()) {
            app.add_path(path, meta);
        }
        app
    }

    /// Minimieren und Schließen verstecken das Fenster im Infobereich.
    #[cfg(any(windows, target_os = "linux"))]
    fn tray_behaviour(&mut self, ctx: &egui::Context) {
        if self._tray.is_none() {
            return; // ohne Symbol darf das Fenster nicht verschwinden
        }
        let (minimized, close) = ctx.input(|i| {
            (
                i.viewport().minimized.unwrap_or(false),
                i.viewport().close_requested(),
            )
        });
        if close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        } else if minimized && !self.was_minimized && self.raise_reset.is_none() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        self.was_minimized = minimized;
    }

    /// Originalseiten und benötigte Blätter der aktuellen Sammlung (für die Statistik).
    fn update_job_stats(&mut self) {
        let pages = self
            .session
            .pages
            .iter()
            .filter(|p| p.slot.is_some())
            .count() as u64;
        if self.session.active_slots().is_empty() {
            self.job_stats = (pages, 0);
            return;
        }
        let n = self
            .session
            .impose(&self.settings.layout, true)
            .sides
            .len();
        let sheets = if self.duplex_active() { n.div_ceil(2) } else { n };
        self.job_stats = (pages, sheets as u64);
    }

    fn duplex_active(&self) -> bool {
        self.settings.duplex != DuplexMode::Simplex || self.settings.layout.layout.requires_duplex()
    }

    fn add_path(&mut self, path: PathBuf, meta: JobMeta) {
        match self.session.add_job(path.clone(), meta) {
            Ok(idx) => {
                self.status = format!("Auftrag „{}“ übernommen", self.session.jobs[idx].meta.title);
                self.result_dirty = true;
            }
            Err(e) => self.status = format!("{}: {e}", path.display()),
        }
    }

    /// PDF-Datei als Kopie in die Sitzung übernehmen
    fn import_file(&mut self, f: &std::path::Path, title: Option<String>) {
        let title = title.unwrap_or_else(|| {
            f.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
        let meta = JobMeta {
            title,
            ..Default::default()
        };
        match std::fs::read(f)
            .map_err(anyhow::Error::from)
            .and_then(|b| capture::store_job(&paths::session_dir(), &b, &meta))
        {
            Ok(dst) => self.add_path(dst, meta),
            Err(e) => self.status = format!("{}: {e}", f.display()),
        }
    }

    /// Neue Aufträge aus den Eingangsverzeichnissen übernehmen.
    fn poll_spool(&mut self, ctx: &egui::Context) {
        if self.last_poll.elapsed() < Duration::from_millis(400) {
            return;
        }
        self.last_poll = Instant::now();
        let mut dirs = vec![paths::user_spool()];
        dirs.extend(paths::system_spool());
        let mut got = false;
        for d in dirs {
            for (p, meta) in list_spool(&d) {
                match capture::take_job(&p, &paths::session_dir()) {
                    Ok(dst) => {
                        self.add_path(dst, meta);
                        got = true;
                    }
                    Err(e) => self.status = format!("Auftrag nicht übernommen: {e}"),
                }
            }
        }
        if got {
            // Fenster hervorholen, sobald ein Druckauftrag eintrifft
            raise_window(ctx);
            self.raise_reset = Some(Instant::now() + Duration::from_millis(1500));
        }
    }

    fn request_thumbs(&mut self) {
        for (idx, job) in self.session.jobs.iter().enumerate() {
            if !self.requested_thumbs.insert(idx) {
                continue;
            }
            let path = job.path.clone();
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let Ok(bytes) = std::fs::read(&path) else {
                    return;
                };
                let Ok(r) = Rasterizer::new(bytes) else {
                    return;
                };
                for p in 0..r.page_count() {
                    let img = r.render_fit(p, THUMB_PX);
                    if tx
                        .send(Msg::Thumb(PageRef { doc: idx, page: p }, img))
                        .is_err()
                    {
                        return;
                    }
                }
            });
        }
    }

    fn refresh_result(&mut self) {
        self.result_dirty = false;
        self.result_gen += 1;
        self.result.clear();
        let pages = self
            .session
            .pages
            .iter()
            .filter(|p| p.slot.is_some())
            .count() as u64;
        if self.session.active_slots().is_empty() {
            self.job_stats = (pages, 0);
            return;
        }
        let duplex = self.duplex_active();
        let pdf = match self.session.render_single(&self.settings.layout, duplex) {
            Ok(p) => p,
            Err(e) => {
                self.status = format!("Fehler beim Anordnen: {e}");
                return;
            }
        };
        let generation = self.result_gen;
        let tx = self.tx.clone();
        let n = self
            .session
            .impose(&self.settings.layout, duplex)
            .sides
            .len();
        self.result = vec![None; n];
        let sheets = if duplex { n.div_ceil(2) } else { n };
        self.job_stats = (pages, sheets as u64);
        std::thread::spawn(move || {
            let Ok(r) = Rasterizer::new(pdf) else { return };
            for i in 0..r.page_count() {
                if tx
                    .send(Msg::ResultPage(generation, i, r.render_fit(i, 700)))
                    .is_err()
                {
                    return;
                }
            }
        });
    }

    fn start_analysis(&mut self, action: AnalysisAction, only: Option<usize>) {
        if self.analysing {
            return;
        }
        let work: Vec<(usize, PageRef, PathBuf, druckstapel_core::pdf::PageInfo)> = self
            .session
            .pages
            .iter()
            .enumerate()
            .filter(|(i, e)| !e.deleted && only.map(|o| o == *i).unwrap_or(true))
            .filter_map(|(i, e)| e.slot.as_ref().map(|it| (i, it.page)))
            .map(|(i, r)| {
                (
                    i,
                    r,
                    self.session.jobs[r.doc].path.clone(),
                    self.session.jobs[r.doc].doc.pages[r.page].clone(),
                )
            })
            .collect();
        self.analysing = true;
        self.status = "Seiten werden analysiert …".into();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let mut rasters: HashMap<PathBuf, Option<Rasterizer>> = HashMap::new();
            let mut out = Vec::new();
            for (i, r, path, info) in work {
                let ras = rasters.entry(path.clone()).or_insert_with(|| {
                    std::fs::read(&path)
                        .ok()
                        .and_then(|b| Rasterizer::new(b).ok())
                });
                if let Some(ras) = ras {
                    out.push((i, r, analysis::analyze(ras, r.page, &info)));
                }
            }
            let _ = tx.send(Msg::Analysis(action, out));
        });
    }

    fn apply_analysis(
        &mut self,
        action: AnalysisAction,
        results: Vec<(usize, PageRef, PageAnalysis)>,
    ) {
        self.analysing = false;
        let mut n = 0;
        for (i, r, a) in results {
            // Seitenliste könnte sich inzwischen geändert haben
            let same = self
                .session
                .pages
                .get(i)
                .and_then(|e| e.slot.as_ref())
                .map(|it| it.page == r)
                .unwrap_or(false);
            if !same {
                continue;
            }
            match action {
                AnalysisAction::RemoveBlank if a.blank => {
                    self.session.pages[i].deleted = true;
                    n += 1;
                }
                AnalysisAction::Crop if a.content.is_some() => {
                    self.session.set_crop(i, a.content);
                    n += 1;
                }
                _ => {}
            }
        }
        self.status = match action {
            AnalysisAction::RemoveBlank => {
                format!("{n} leere Seite(n) entfernt (Doppelklick stellt sie wieder her)")
            }
            AnalysisAction::Crop => format!("{n} Seite(n) zugeschnitten"),
        };
        self.result_dirty = true;
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Thumb(r, img) => {
                    let tex = ctx.load_texture(
                        format!("t{}-{}", r.doc, r.page),
                        to_color_image(&img),
                        Default::default(),
                    );
                    self.thumbs.insert(r, tex);
                }
                Msg::ResultPage(generation, i, img) => {
                    if generation == self.result_gen && i < self.result.len() {
                        self.result[i] = Some(ctx.load_texture(
                            format!("r{generation}-{i}"),
                            to_color_image(&img),
                            Default::default(),
                        ));
                    }
                }
                Msg::EditorImage(r, img) => {
                    if let Some(ed) = &mut self.editor {
                        if ed.page == r {
                            ed.tex = Some(ctx.load_texture(
                                "editor",
                                to_color_image(&img),
                                Default::default(),
                            ));
                        }
                    }
                }
                Msg::Analysis(action, results) => self.apply_analysis(action, results),
                Msg::PrintDone(res) => {
                    if let Some(f) = &mut self.flow {
                        f.busy = false;
                        match res {
                            Ok(()) => f.next += 1,
                            Err(e) => {
                                self.status = format!("Druckfehler: {e}");
                                self.flow = None;
                                if let Some(c) = &mut self.calib {
                                    c.step = CalibStep::Choose;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn start_print(&mut self) {
        let Some(printer) = self.settings.printer.clone() else {
            self.status = "Kein Drucker ausgewählt".into();
            return;
        };
        let mut mode = self.settings.duplex;
        if self.settings.layout.layout.requires_duplex() && mode == DuplexMode::Simplex {
            mode = DuplexMode::Manual;
        }
        let profile = self.store.get(&printer);
        match self.session.render(&self.settings.layout, mode, &profile) {
            Ok(passes) => {
                let copies = self.settings.copies.max(1);
                let (rounds, per_job) = if mode == DuplexMode::Manual {
                    (copies, 1)
                } else {
                    (1, copies)
                };
                self.flow = Some(PrintFlow {
                    passes,
                    next: 0,
                    round: 0,
                    rounds,
                    per_job_copies: per_job,
                    printer,
                    paper: self.settings.layout.paper,
                    grayscale: self.settings.layout.effects.grayscale,
                    busy: false,
                    calibration: false,
                });
            }
            Err(e) => self.status = format!("Fehler: {e}"),
        }
    }

    fn after_print(&mut self) {
        let mut msg = "Druckauftrag gesendet".to_string();
        let copies = self.settings.copies.max(1) as u64;
        self.stats
            .add(self.job_stats.0 * copies, self.job_stats.1 * copies);
        self.stats.save();
        if self.settings.archive_after_print {
            match archive::archive_session(&paths::archive_dir(), &self.session) {
                Ok(_) => msg.push_str(" · archiviert"),
                Err(e) => msg.push_str(&format!(" · Archivieren fehlgeschlagen: {e}")),
            }
        }
        if self.settings.clear_after_print {
            self.clear_all();
        }
        self.status = msg;
        if self.settings.minimize_after_print {
            self.hide_pending = true;
        }
    }

    fn start_calibration_print(&mut self, test: CalibrationTest) {
        let Some(printer) = self.settings.printer.clone() else {
            self.status = "Kein Drucker ausgewählt".into();
            return;
        };
        let paper = self.settings.layout.paper;
        match calibration::build_test(test, paper) {
            Ok(job) => {
                let hint = self.store.get(&printer).reinsert_hint;
                let edge =
                    (!test.is_manual()).then(|| FlipEdge::for_orientation(test.orientation()));
                let passes = job
                    .passes
                    .into_iter()
                    .enumerate()
                    .map(|(i, pdf)| RenderedPass {
                        pass: PrintPass {
                            sides: vec![],
                            duplex: edge,
                            prompt: (i == 1).then(|| {
                                format!("Die zwei Vorderseiten (1 und 2) sind gedruckt.\n\n{hint}\n\nDanach auf „Weiter“ klicken.")
                            }),
                        },
                        pdf,
                    })
                    .collect();
                self.flow = Some(PrintFlow {
                    passes,
                    next: 0,
                    round: 0,
                    rounds: 1,
                    per_job_copies: 1,
                    printer,
                    paper,
                    grayscale: false,
                    busy: false,
                    calibration: true,
                });
                if let Some(c) = &mut self.calib {
                    c.step = CalibStep::Printing;
                }
            }
            Err(e) => self.status = format!("Fehler: {e}"),
        }
    }

    /// Treibt den laufenden Druckvorgang voran (Durchgänge, Wende-Dialog).
    fn step_flow(&mut self, ctx: &egui::Context) {
        let Some(f) = &mut self.flow else { return };
        if f.busy {
            return;
        }
        if f.next >= f.passes.len() {
            f.round += 1;
            if f.round >= f.rounds {
                let was_calib = f.calibration;
                self.flow = None;
                if was_calib {
                    if let Some(c) = &mut self.calib {
                        c.step = CalibStep::Answer;
                    }
                } else {
                    self.after_print();
                }
                return;
            }
            // nächste Kopie: Hinweise wieder anzeigen
            f.next = 0;
        }
        if let Some(prompt) = f.passes[f.next].pass.prompt.clone() {
            let mut go = false;
            let mut cancel = false;
            egui::Modal::new(egui::Id::unique("wenden")).show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.heading("Stapel wenden");
                ui.add_space(6.0);
                ui.label(prompt);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    go = ui.button("Weiter – Rückseiten drucken").clicked();
                    cancel = ui.button("Abbrechen").clicked();
                });
            });
            if cancel {
                self.flow = None;
                self.status = "Druck abgebrochen".into();
                if let Some(c) = &mut self.calib {
                    c.step = CalibStep::Choose;
                }
                return;
            }
            if !go {
                return;
            }
        }
        let pass = &f.passes[f.next];
        f.busy = true;
        let pdf = pass.pdf.clone();
        let duplex = pass.pass.duplex;
        let printer = f.printer.clone();
        let (paper, copies, grayscale) = (f.paper, f.per_job_copies, f.grayscale);
        let tx = self.tx.clone();
        let ctx2 = ctx.clone();
        // Hinweis gilt als bestätigt, sobald der Durchgang startet
        let confirmed_prompt = f.passes[f.next].pass.prompt.take();
        std::thread::spawn(move || {
            let r = printing::print(&printing::PrintRequest {
                printer: &printer,
                title: "Druckstapel",
                pdf: &pdf,
                duplex,
                paper,
                copies,
                grayscale,
            })
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::PrintDone(r));
            ctx2.request_repaint();
        });
        // bei weiteren Kopien erneut fragen
        if let (Some(p), Some(f)) = (confirmed_prompt, &mut self.flow) {
            if f.round + 1 < f.rounds {
                let idx = f.next;
                f.passes[idx].pass.prompt = Some(p);
            }
        }
    }

    fn save_pdf(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .set_file_name("druckstapel.pdf")
            .save_file()
        {
            let duplex = self.duplex_active();
            match self
                .session
                .render_single(&self.settings.layout, duplex)
                .map_err(|e| e.to_string())
                .and_then(|pdf| std::fs::write(&path, pdf).map_err(|e| e.to_string()))
            {
                Ok(()) => self.status = format!("Gespeichert: {}", path.display()),
                Err(e) => self.status = format!("Fehler: {e}"),
            }
        }
    }

    fn clear_all(&mut self) {
        for j in &self.session.jobs {
            let _ = std::fs::remove_file(&j.path);
            let _ = std::fs::remove_file(j.path.with_extension("json"));
        }
        self.session.clear();
        self.thumbs.clear();
        self.requested_thumbs.clear();
        self.selected = None;
        self.editor = None;
        self.result_dirty = true;
        self.status = "Alle Aufträge entfernt".into();
    }

    fn open_editor(&mut self, index: usize) {
        let Some(Some(item)) = self.session.pages.get(index).map(|e| e.slot.clone()) else {
            self.status = "Leerseiten können nicht markiert werden".into();
            return;
        };
        let path = self.session.jobs[item.page.doc].path.clone();
        let r = item.page;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Ok(ras) = std::fs::read(&path)
                .map_err(anyhow::Error::from)
                .and_then(Rasterizer::new)
            {
                let _ = tx.send(Msg::EditorImage(r, ras.render_fit(r.page, EDITOR_PX)));
            }
        });
        let prev = self.editor.take();
        self.editor = Some(Editor {
            index,
            page: item.page,
            tex: None,
            tool: prev.as_ref().map(|p| p.tool).unwrap_or(Tool::Pen),
            color: prev.as_ref().map(|p| p.color).unwrap_or([0.05, 0.15, 0.6]),
            width: prev.as_ref().map(|p| p.width).unwrap_or(1.5),
            text: prev.as_ref().map(|p| p.text.clone()).unwrap_or_default(),
            text_size: prev.as_ref().map(|p| p.text_size).unwrap_or(12.0),
            current: vec![],
            sig_strokes: self.signature.clone(),
            sig_current: vec![],
            sig_width: 1.4,
        });
    }

    // ---------------------------------------------------------------- Panels

    fn ui_jobs(&mut self, ui: &mut egui::Ui) {
        ui.heading("Aufträge");
        ui.add_space(4.0);
        if ui.button(ic(ph::PLUS, "PDF hinzufügen …")).clicked() {
            if let Some(files) = rfd::FileDialog::new()
                .add_filter("PDF", &["pdf"])
                .pick_files()
            {
                for f in files {
                    self.import_file(&f, None);
                }
            }
        }
        ui.separator();
        let mut remove = None;
        for (i, job) in self.session.jobs.iter().enumerate() {
            let in_list = self
                .session
                .pages
                .iter()
                .any(|e| e.slot.as_ref().map(|r| r.page.doc == i).unwrap_or(false));
            if !in_list {
                continue;
            }
            ui.horizontal(|ui| {
                if ui
                    .small_button(ph::X)
                    .on_hover_text("Auftrag entfernen")
                    .clicked()
                {
                    remove = Some(i);
                }
                ui.label(format!("{} ({} S.)", job.meta.title, job.doc.page_count()));
            });
        }
        if let Some(i) = remove {
            self.session.remove_job_pages(i);
            let _ = std::fs::remove_file(&self.session.jobs[i].path);
            self.selected = None;
            self.result_dirty = true;
        }
        if self.session.jobs.is_empty() {
            ui.label(
                egui::RichText::new(
                    "Noch keine Aufträge.\n\nDrucke aus einem beliebigen Programm auf den Drucker „Druckstapel“ oder füge PDFs hinzu.",
                )
                .weak(),
            );
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            if ui.button(ic(ph::TRASH, "Alles leeren")).clicked() {
                self.clear_all();
            }
            if ui.button(ic(ph::INFO, "Über Druckstapel …")).clicked() {
                self.about_open = true;
            }
            if ui.button(ic(ph::ARCHIVE, "Archiv …")).clicked() {
                self.archive_open = true;
            }
            if ui.button(ic(ph::ARCHIVE, "Jetzt archivieren")).clicked() && !self.session.jobs.is_empty() {
                self.status = match archive::archive_session(&paths::archive_dir(), &self.session) {
                    Ok(d) => format!("Archiviert: {}", d.display()),
                    Err(e) => format!("Archivieren fehlgeschlagen: {e}"),
                };
            }
        });
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        let before = serde_json::to_string(&self.settings).unwrap_or_default();
        ui.heading("Layout");
        let l = &mut self.settings.layout;
        egui::ComboBox::from_label("Seiten pro Blatt")
            .selected_text(l.layout.label())
            .show_ui(ui, |ui| {
                for p in Layout::presets() {
                    ui.selectable_value(&mut l.layout, p, p.label());
                }
            });
        egui::ComboBox::from_label("Papier")
            .selected_text(l.paper.label())
            .show_ui(ui, |ui| {
                for p in Paper::all() {
                    ui.selectable_value(&mut l.paper, *p, p.label());
                }
            });
        ui.add(egui::Slider::new(&mut l.margin_mm, 0.0..=25.0).text("Rand (mm)"));
        ui.add(egui::Slider::new(&mut l.gutter_mm, 0.0..=25.0).text("Abstand (mm)"));
        ui.checkbox(&mut l.frames, "Rahmen um Seiten");
        ui.checkbox(&mut l.right_to_left, "Rechts nach links");
        if matches!(l.layout, Layout::NUp(n) if n > 2) {
            ui.checkbox(&mut l.column_major, "Spaltenweise anordnen");
        }

        ui.add_space(6.0);
        egui::CollapsingHeader::new(egui::RichText::new("Bearbeitung").heading())
            .default_open(true)
            .show(ui, |ui| {
                let e = &mut self.settings.layout.effects;
                ui.checkbox(&mut e.grayscale, "Graustufen");
                ui.add(
                    egui::Slider::new(&mut e.lighten, 0.0..=0.8)
                        .text("Tinte sparen")
                        .custom_formatter(|v, _| {
                            if v < 0.01 {
                                "aus".into()
                            } else {
                                format!("{:.0} %", v * 100.0)
                            }
                        }),
                );
                ui.checkbox(&mut e.text_only, "Nur Text (Bilder entfernen)");
                ui.horizontal(|ui| {
                    ui.label("Wasserzeichen");
                    ui.add(
                        egui::TextEdit::singleline(&mut e.watermark)
                            .hint_text("z. B. ENTWURF")
                            .desired_width(130.0),
                    );
                });
                if !e.watermark.trim().is_empty() {
                    ui.add(
                        egui::Slider::new(&mut e.watermark_opacity, 0.05..=0.6).text("Deckkraft"),
                    );
                }
                ui.horizontal(|ui| {
                    ui.label("Briefpapier");
                    match &e.letterhead {
                        Some(p) => {
                            ui.label(
                                egui::RichText::new(
                                    p.file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_default(),
                                )
                                .small(),
                            );
                            if ui.small_button(ph::X).clicked() {
                                e.letterhead = None;
                            }
                        }
                        None => {
                            if ui.small_button("PDF wählen …").clicked() {
                                if let Some(f) = rfd::FileDialog::new()
                                    .add_filter("PDF", &["pdf"])
                                    .pick_file()
                                {
                                    e.letterhead = Some(f);
                                }
                            }
                        }
                    }
                });
                if e.letterhead.is_some() {
                    ui.checkbox(
                        &mut e.letterhead_first_only,
                        "nur unter die erste Seite je Auftrag",
                    );
                }
                let booklet = self.settings.layout.layout == Layout::Booklet;
                ui.add_enabled_ui(!booklet, |ui| {
                    ui.add(
                        egui::Slider::new(&mut e.binding_mm, 0.0..=30.0)
                            .text("Bundrand links (mm)"),
                    );
                    egui::ComboBox::from_label("Lochmarken")
                        .selected_text(e.punch.label())
                        .show_ui(ui, |ui| {
                            for p in [PunchMarks::None, PunchMarks::Two, PunchMarks::Four] {
                                ui.selectable_value(&mut e.punch, p, p.label());
                            }
                        });
                });
            });

        ui.add_space(6.0);
        ui.heading("Drucken");
        let printers = self.printers.clone();
        egui::ComboBox::from_label("Drucker")
            .selected_text(self.settings.printer.clone().unwrap_or_else(|| "–".into()))
            .show_ui(ui, |ui| {
                for p in &printers {
                    ui.selectable_value(&mut self.settings.printer, Some(p.clone()), p);
                }
            });
        ui.horizontal(|ui| {
            if ui
                .small_button(ic(ph::ARROWS_CLOCKWISE, "Liste aktualisieren"))
                .clicked()
            {
                self.printers = printing::target_printers();
            }
            let has_printer = self.settings.printer.is_some();
            if ui
                .add_enabled(
                    has_printer,
                    egui::Button::new(ic(ph::GEAR, "Druckereigenschaften …")).small(),
                )
                .on_hover_text("Papierzufuhr, Qualität und weitere Treiber-Einstellungen")
                .clicked()
            {
                if let Some(p) = self.settings.printer.clone() {
                    if let Err(e) = printing::open_properties(&p) {
                        self.status = format!("Druckereigenschaften nicht verfügbar: {e}");
                    }
                }
            }
        });
        let booklet = self.settings.layout.layout.requires_duplex();
        for m in [DuplexMode::Simplex, DuplexMode::Auto, DuplexMode::Manual] {
            ui.add_enabled_ui(!(booklet && m == DuplexMode::Simplex), |ui| {
                ui.radio_value(&mut self.settings.duplex, m, m.label());
            });
        }
        if booklet && self.settings.duplex == DuplexMode::Simplex {
            self.settings.duplex = DuplexMode::Manual;
        }
        if let Some(p) = &self.settings.printer {
            let prof = self.store.get(p);
            let o = self.session.impose(&self.settings.layout, true).orientation;
            let cal = match self.settings.duplex {
                DuplexMode::Auto => prof.auto(o).calibrated,
                DuplexMode::Manual => prof.manual(o).calibrated,
                DuplexMode::Simplex => true,
            };
            if !cal {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("{}  Duplex für {} noch nicht kalibriert", ph::WARNING, o.label()),
                );
            }
        }
        ui.add(egui::Slider::new(&mut self.settings.copies, 1..=50).text("Kopien"));
        ui.checkbox(
            &mut self.settings.archive_after_print,
            "Nach dem Drucken archivieren",
        );
        ui.checkbox(
            &mut self.settings.clear_after_print,
            "Nach dem Drucken leeren",
        );
        ui.checkbox(
            &mut self.settings.minimize_after_print,
            "Nach dem Drucken minimieren",
        );
        ui.add_space(8.0);
        let can = !self.session.active_slots().is_empty() && self.flow.is_none();
        ui.add_enabled_ui(can, |ui| {
            if ui
                .add(
                    egui::Button::new(egui::RichText::new(ic(ph::PRINTER, "Drucken")).strong().size(16.0).color(egui::Color32::WHITE)).fill(egui::Color32::from_rgb(40, 110, 200))
                        .min_size([180.0, 32.0].into()),
                )
                .clicked()
            {
                self.start_print();
            }
            if ui.button(ic(ph::FLOPPY_DISK, "Als PDF speichern …")).clicked() {
                self.save_pdf();
            }
        });
        ui.add_space(8.0);
        if ui.button(ic(ph::TARGET, "Duplex kalibrieren …")).clicked() {
            self.calib = Some(Calib {
                test: CalibrationTest::ManualPortrait,
                step: CalibStep::Choose,
                letter: None,
                arrow: None,
                both_sides: None,
                message: String::new(),
            });
        }
        let after = serde_json::to_string(&self.settings).unwrap_or_default();
        if before != after {
            self.settings.save();
            self.result_dirty = true;
        }
    }

    fn ui_page_toolbar(&mut self, ui: &mut egui::Ui) {
        let sel = self.selected.filter(|i| *i < self.session.pages.len());
        ui.horizontal(|ui| {
            ui.add_enabled_ui(sel.is_some(), |ui| {
                let i = sel.unwrap_or(0);
                let entry = sel.and_then(|i| self.session.pages.get(i)).cloned();
                let deleted = entry.as_ref().map(|e| e.deleted).unwrap_or(false);
                let has_item = entry.as_ref().map(|e| e.slot.is_some()).unwrap_or(false);
                let typing = ui.ctx().egui_wants_keyboard_input();
                if ui
                    .button(if deleted {
                        ic(ph::ARROW_U_UP_LEFT, "Wiederherstellen")
                    } else {
                        ic(ph::TRASH, "Löschen")
                    })
                    .clicked()
                    || (!typing && ui.input(|inp| inp.key_pressed(egui::Key::Delete)))
                {
                    self.session.toggle_deleted(i);
                    self.result_dirty = true;
                }
                if ui
                    .button(ph::ARROW_COUNTER_CLOCKWISE)
                    .on_hover_text("gegen den Uhrzeigersinn drehen")
                    .clicked()
                {
                    self.session.rotate_page(i, -90);
                    self.result_dirty = true;
                }
                if ui
                    .button(ph::ARROW_CLOCKWISE)
                    .on_hover_text("im Uhrzeigersinn drehen")
                    .clicked()
                {
                    self.session.rotate_page(i, 90);
                    self.result_dirty = true;
                }
                if ui.button(ph::ARROW_LEFT).on_hover_text("nach vorne").clicked() && i > 0 {
                    self.session.move_page(i, i - 1);
                    self.selected = Some(i - 1);
                    self.result_dirty = true;
                }
                if ui.button(ph::ARROW_RIGHT).on_hover_text("nach hinten").clicked()
                    && i + 1 < self.session.pages.len()
                {
                    self.session.move_page(i, i + 1);
                    self.selected = Some(i + 1);
                    self.result_dirty = true;
                }
                if ui.button("Leerseite davor").clicked() {
                    self.session.insert_blank(i);
                    self.result_dirty = true;
                }
                ui.add_enabled_ui(has_item, |ui| {
                    if ui
                        .button(ic(ph::SCISSORS, "Ränder"))
                        .on_hover_text("Weiße Ränder dieser Seite abschneiden")
                        .clicked()
                    {
                        self.start_analysis(AnalysisAction::Crop, Some(i));
                    }
                    let cropped = entry
                        .as_ref()
                        .and_then(|e| e.slot.as_ref())
                        .map(|it| it.crop.is_some())
                        .unwrap_or(false);
                    if cropped && ui.button("Zuschnitt aufheben").clicked() {
                        self.session.set_crop(i, None);
                        self.result_dirty = true;
                    }
                    if ui
                        .button(ic(ph::PENCIL_SIMPLE, "Markieren"))
                        .on_hover_text("Stift, Text und Unterschrift")
                        .clicked()
                    {
                        self.open_editor(i);
                    }
                });
            });
        });
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Alle Seiten:").weak());
            ui.add_enabled_ui(!self.analysing && !self.session.pages.is_empty(), |ui| {
                if ui.button("Leerseiten entfernen").clicked() {
                    self.start_analysis(AnalysisAction::RemoveBlank, None);
                }
                if ui.button(ic(ph::SCISSORS, "Alle Ränder zuschneiden")).clicked() {
                    self.start_analysis(AnalysisAction::Crop, None);
                }
            });
            if self.analysing {
                ui.spinner();
            }
        });
    }

    /// Willkommensansicht, solange keine Aufträge vorliegen.
    fn ui_empty(&mut self, ui: &mut egui::Ui) {
        let accent = ui.visuals().selection.bg_fill;
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.2).max(20.0));
            ui.label(egui::RichText::new(ph::PRINTER).size(88.0).color(accent));
            ui.add_space(8.0);
            ui.heading("Noch keine Druckaufträge gesammelt");
            ui.add_space(6.0);
            ui.label("Drucken Sie aus einem beliebigen Programm auf den Drucker „Druckstapel“,");
            ui.label("oder ziehen Sie PDF-Dateien in dieses Fenster.");
            ui.add_space(16.0);
            if ui
                .add(
                    egui::Button::new(egui::RichText::new(ic(ph::PLUS, "PDF hinzufügen …")).size(15.0))
                        .min_size([200.0, 34.0].into()),
                )
                .clicked()
            {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("PDF", &["pdf"])
                    .pick_files()
                {
                    for f in files {
                        self.import_file(&f, None);
                    }
                }
            }
            ui.add_space(24.0);
            ui.horizontal(|ui| {
                ui.add_space((ui.available_width() / 2.0 - 250.0).max(0.0));
                for (icon, text) in [
                    (ph::FILES, "Seiten sammeln"),
                    (ph::TRASH, "Unnötiges löschen"),
                    (ph::SQUARES_FOUR, "4 auf 1 / Broschüre"),
                    (ph::LEAF, "Papier sparen"),
                ] {
                    ui.vertical(|ui| {
                        ui.set_width(125.0);
                        ui.vertical_centered(|ui| {
                            ui.label(egui::RichText::new(icon).size(30.0).color(accent));
                            ui.label(egui::RichText::new(text).weak());
                        });
                    });
                }
            });
        });
    }

    fn ui_pages(&mut self, ui: &mut egui::Ui) {
        if self.session.jobs.is_empty() {
            self.ui_empty(ui);
            return;
        }
        self.ui_page_toolbar(ui);
        let active = self.session.active_slots().len();
        ui.label(
            egui::RichText::new(format!(
                "{} Seiten, {} werden gedruckt · Klicken = auswählen, Doppelklick = löschen/wiederherstellen, Ziehen = verschieben",
                self.session.pages.len(),
                active
            ))
            .weak()
            .small(),
        );
        ui.separator();

        let mut move_req: Option<(usize, usize)> = None;
        let mut open_editor = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                let pages = self.session.pages.clone();
                let cols = ((ui.available_width() + 8.0) / 150.0).floor().max(1.0) as usize;
                for (row_idx, row) in pages.chunks(cols).enumerate() {
                    ui.horizontal(|ui| {
                        for (k, entry) in row.iter().enumerate() {
                            let i = row_idx * cols + k;
                            let id = egui::Id::unique(("seite", i));
                            let frame_resp = ui.dnd_drag_source(id, i, |ui| {
                                egui::Frame::new()
                                    .stroke(if self.selected == Some(i) {
                                        egui::Stroke::new(2.5, ui.visuals().selection.bg_fill)
                                    } else {
                                        egui::Stroke::new(
                                            1.0,
                                            ui.visuals().widgets.noninteractive.bg_stroke.color,
                                        )
                                    })
                                    .inner_margin(4.0)
                                    .show(ui, |ui| {
                                        ui.vertical(|ui| {
                                            let size = egui::vec2(130.0, 170.0);
                                            let (rect, _) =
                                                ui.allocate_exact_size(size, egui::Sense::hover());
                                            self.paint_thumb(ui, rect, entry.slot.as_ref());
                                            if entry.deleted {
                                                let p = ui.painter();
                                                p.rect_filled(
                                                    rect,
                                                    0.0,
                                                    egui::Color32::from_white_alpha(170),
                                                );
                                                let st = egui::Stroke::new(
                                                    4.0,
                                                    egui::Color32::from_rgb(200, 30, 30),
                                                );
                                                p.line_segment(
                                                    [rect.left_top(), rect.right_bottom()],
                                                    st,
                                                );
                                                p.line_segment(
                                                    [rect.right_top(), rect.left_bottom()],
                                                    st,
                                                );
                                            }
                                            let mut label = match &entry.slot {
                                                Some(it) => format!(
                                                    "{} · A{} S.{}",
                                                    i + 1,
                                                    it.page.doc + 1,
                                                    it.page.page + 1
                                                ),
                                                None => format!("{}", i + 1),
                                            };
                                            if let Some(it) = &entry.slot {
                                                if it.rotate != 0 {
                                                    label.push_str(&format!(" {}{}°", ph::ARROW_CLOCKWISE, it.rotate));
                                                }
                                                if it.crop.is_some() {
                                                    label.push_str(&format!(" {}", ph::SCISSORS));
                                                }
                                                if !it.marks.is_empty() {
                                                    label.push_str(&format!(" {}", ph::PENCIL_SIMPLE));
                                                }
                                            }
                                            ui.label(egui::RichText::new(label).small());
                                        });
                                    })
                            });
                            let resp = ui.interact(
                                frame_resp.response.rect,
                                id.with("klick"),
                                egui::Sense::click(),
                            );
                            if resp.clicked() {
                                self.selected = Some(i);
                            }
                            if resp.double_clicked() {
                                self.session.toggle_deleted(i);
                                self.result_dirty = true;
                            }
                            resp.context_menu(|ui| {
                                if ui.button(ic(ph::SIGNATURE, "Markieren / Unterschreiben")).clicked() {
                                    open_editor = Some(i);
                                    ui.close();
                                }
                                if ui.button(ic(ph::ARROW_CLOCKWISE, "Drehen")).clicked() {
                                    self.session.rotate_page(i, 90);
                                    self.result_dirty = true;
                                    ui.close();
                                }
                                let del_label = if self.session.pages[i].deleted {
                                    ic(ph::ARROW_U_UP_LEFT, "Seite wiederherstellen")
                                } else {
                                    ic(ph::TRASH, "Seite löschen")
                                };
                                if ui.button(del_label).clicked() {
                                    self.session.toggle_deleted(i);
                                    self.result_dirty = true;
                                    ui.close();
                                }
                                if ui.button("Leerseite davor einfügen").clicked() {
                                    self.session.insert_blank(i);
                                    self.result_dirty = true;
                                    ui.close();
                                }
                            });
                            if let Some(from) = frame_resp.response.dnd_release_payload::<usize>() {
                                move_req = Some((*from, i));
                            }
                        }
                    });
                }
            });
        if let Some((from, to)) = move_req {
            self.session.move_page(from, to);
            self.selected = Some(to);
            self.result_dirty = true;
        }
        if let Some(i) = open_editor {
            self.selected = Some(i);
            self.open_editor(i);
        }
    }

    /// Vorschaubild mit Drehung und Zuschnitt-Rahmen zeichnen.
    fn paint_thumb(&self, ui: &egui::Ui, rect: egui::Rect, slot: Option<&PageItem>) {
        let painter = ui.painter();
        let Some(item) = slot else {
            painter.rect_filled(rect.shrink(10.0), 0.0, egui::Color32::WHITE);
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Leerseite",
                egui::FontId::proportional(12.0),
                egui::Color32::GRAY,
            );
            return;
        };
        let Some(t) = self.thumbs.get(&item.page) else {
            painter.rect_filled(rect, 2.0, egui::Color32::from_gray(235));
            return;
        };
        let rot = item.rotate.rem_euclid(360);
        let ts = t.resolution_vec2();
        let ts = if rot % 180 == 0 {
            ts
        } else {
            egui::vec2(ts.y, ts.x)
        };
        let s = (rect.width() / ts.x).min(rect.height() / ts.y);
        let r = egui::Rect::from_center_size(rect.center(), ts * s);
        // Bildschirm-Ecke (normiert) → Textur-Koordinate
        let uv = |sx: f32, sy: f32| -> egui::Pos2 {
            let (u, v) = match rot {
                90 => (sy, 1.0 - sx),
                180 => (1.0 - sx, 1.0 - sy),
                270 => (1.0 - sy, sx),
                _ => (sx, sy),
            };
            egui::pos2(u, v)
        };
        let mut mesh = egui::Mesh::with_texture(t.id());
        for (sx, sy) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            mesh.vertices.push(egui::epaint::Vertex {
                pos: egui::pos2(r.left() + sx * r.width(), r.top() + sy * r.height()),
                uv: uv(sx, sy),
                color: egui::Color32::WHITE,
            });
        }
        mesh.indices.extend([0, 1, 2, 0, 2, 3]);
        painter.add(egui::Shape::mesh(mesh));
        if let Some(c) = item.crop {
            // Zuschnitt (Seitenkoordinaten) → normierte Anzeige → Bildschirm
            let info = &self.session.jobs[item.page.doc].doc.pages[item.page.page];
            if let Some(n) = crop_to_display_norm(info, c) {
                let to_screen = |u: f32, v: f32| {
                    let (sx, sy) = match rot {
                        90 => (1.0 - v, u),
                        180 => (1.0 - u, 1.0 - v),
                        270 => (v, 1.0 - u),
                        _ => (u, v),
                    };
                    egui::pos2(r.left() + sx * r.width(), r.top() + sy * r.height())
                };
                let a = to_screen(n[0], n[1]);
                let b = to_screen(n[2], n[3]);
                let cr = egui::Rect::from_two_pos(a, b);
                let dim = egui::Color32::from_black_alpha(60);
                painter.rect_filled(
                    egui::Rect::from_min_max(r.min, egui::pos2(r.max.x, cr.top())),
                    0.0,
                    dim,
                );
                painter.rect_filled(
                    egui::Rect::from_min_max(egui::pos2(r.min.x, cr.bottom()), r.max),
                    0.0,
                    dim,
                );
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(r.min.x, cr.top()),
                        egui::pos2(cr.left(), cr.bottom()),
                    ),
                    0.0,
                    dim,
                );
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(cr.right(), cr.top()),
                        egui::pos2(r.max.x, cr.bottom()),
                    ),
                    0.0,
                    dim,
                );
                painter.rect_stroke(
                    cr,
                    0.0,
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(0, 120, 220)),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }

    fn ui_result(&mut self, ui: &mut egui::Ui) {
        if self.result_dirty {
            self.refresh_result();
        }
        let duplex = self.duplex_active();
        let n = self.result.len();
        let sheets = if duplex { n.div_ceil(2) } else { n };
        ui.label(format!("{n} Blattseiten · {sheets} Blatt Papier"));
        ui.separator();
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                let cols = ((ui.available_width() + 8.0) / 340.0).floor().max(1.0) as usize;
                let all: Vec<(usize, &Option<egui::TextureHandle>)> =
                    self.result.iter().enumerate().collect();
                for row in all.chunks(cols) {
                    ui.horizontal(|ui| {
                        for &(i, tex) in row {
                            ui.vertical(|ui| {
                                let max = egui::vec2(320.0, 320.0);
                                match tex {
                                    Some(t) => {
                                        let ts = t.resolution_vec2();
                                        let s = (max.x / ts.x).min(max.y / ts.y);
                                        ui.add(
                                            egui::Image::new(egui::load::SizedTexture::new(
                                                t.id(),
                                                ts * s,
                                            ))
                                            .bg_fill(egui::Color32::WHITE),
                                        );
                                    }
                                    None => {
                                        ui.allocate_exact_size(
                                            egui::vec2(226.0, 320.0),
                                            egui::Sense::hover(),
                                        );
                                    }
                                }
                                let label = if duplex {
                                    format!(
                                        "Blatt {} {}",
                                        i / 2 + 1,
                                        if i % 2 == 0 { "vorne" } else { "hinten" }
                                    )
                                } else {
                                    format!("Blatt {}", i + 1)
                                };
                                ui.label(egui::RichText::new(label).small());
                            });
                        }
                    });
                }
            });
    }

    fn ui_editor(&mut self, ctx: &egui::Context) {
        let Some(mut ed) = self.editor.take() else {
            return;
        };
        let mut open = true;
        let mut changed = false;
        let mut save_sig = false;
        egui::Window::new("Seite markieren und unterschreiben")
            .open(&mut open)
            .default_size([620.0, 760.0])
            .max_height(ctx.content_rect().height() - 20.0)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut ed.tool, Tool::Pen, ic(ph::PEN, "Stift"));
                    ui.selectable_value(&mut ed.tool, Tool::Text, "T Text");
                    ui.add_enabled_ui(!self.signature.is_empty(), |ui| {
                        ui.selectable_value(&mut ed.tool, Tool::Signature, ic(ph::SIGNATURE, "Unterschrift")).on_disabled_hover_text("Zuerst unten eine Unterschrift einrichten");
                    });
                    ui.separator();
                    for (c, name) in [([0.0, 0.0, 0.0], "Schwarz"), ([0.05, 0.15, 0.6], "Blau"), ([0.8, 0.05, 0.05], "Rot"), ([0.0, 0.5, 0.15], "Grün")] {
                        let col = egui::Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8);
                        let sel = ed.color == c;
                        if ui.add(egui::Button::new(egui::RichText::new("●").color(col)).selected(sel)).on_hover_text(name).clicked() {
                            ed.color = c;
                        }
                    }
                    ui.separator();
                    if ui.button(ic(ph::ARROW_U_UP_LEFT, "Rückgängig")).clicked() {
                        if let Some(Some(it)) = self.session.pages.get_mut(ed.index).map(|e| e.slot.as_mut()) {
                            it.marks.pop();
                            changed = true;
                        }
                    }
                    if ui.button("Alle entfernen").clicked() {
                        if let Some(Some(it)) = self.session.pages.get_mut(ed.index).map(|e| e.slot.as_mut()) {
                            it.marks.clear();
                            changed = true;
                        }
                    }
                });
                match ed.tool {
                    Tool::Pen => {
                        ui.add(egui::Slider::new(&mut ed.width, 0.5..=6.0).text("Strichstärke (pt)"));
                    }
                    Tool::Text => {
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::multiline(&mut ed.text).hint_text("Text, dann in die Seite klicken").desired_rows(2).desired_width(380.0));
                            ui.add(egui::Slider::new(&mut ed.text_size, 6.0..=48.0).text("Größe"));
                        });
                    }
                    Tool::Signature => {
                        ui.label("In die Seite klicken: die Unterschrift wird dort (linke obere Ecke) eingesetzt.");
                    }
                }
                ui.separator();

                let marks: Vec<Mark> = self
                    .session
                    .pages
                    .get(ed.index)
                    .and_then(|e| e.slot.as_ref())
                    .map(|it| it.marks.clone())
                    .unwrap_or_default();
                let (dw, dh) = self.session.page_size(ed.page);
                // Platz für die Unterschrift-Einrichtung darunter lassen
                let avail = ui.available_size() - egui::vec2(0.0, if self.signature.is_empty() { 230.0 } else { 40.0 });
                let max_h = (ctx.content_rect().height() - if self.signature.is_empty() { 420.0 } else { 260.0 }).max(260.0);
                let s = (avail.x / dw as f32).min(avail.y.clamp(260.0, max_h) / dh as f32);
                let size = egui::vec2(dw as f32 * s, dh as f32 * s);
                let (resp, painter) = ui.allocate_painter(size, egui::Sense::click_and_drag());
                let rect = resp.rect;
                match &ed.tex {
                    Some(t) => {
                        painter.image(t.id(), rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                    }
                    None => {
                        painter.rect_filled(rect, 0.0, egui::Color32::WHITE);
                        painter.text(rect.center(), egui::Align2::CENTER_CENTER, "wird geladen …", egui::FontId::proportional(14.0), egui::Color32::GRAY);
                    }
                }
                let to_screen = |p: [f32; 2]| egui::pos2(rect.left() + p[0] * rect.width(), rect.top() + p[1] * rect.height());
                let to_norm = |p: egui::Pos2| [((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0), ((p.y - rect.top()) / rect.height()).clamp(0.0, 1.0)];
                let px_per_pt = rect.width() / dw as f32;
                let col = |c: [f32; 3]| egui::Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8);
                for m in marks.iter() {
                    match m {
                        Mark::Ink { points, width, color } => {
                            painter.add(egui::Shape::line(points.iter().map(|p| to_screen(*p)).collect(), egui::Stroke::new(width * px_per_pt, col(*color))));
                        }
                        Mark::Text { pos, text, size, color } => {
                            for (k, line) in text.lines().enumerate() {
                                let p = to_screen(*pos) + egui::vec2(0.0, k as f32 * size * 1.2 * px_per_pt);
                                painter.text(p, egui::Align2::LEFT_BOTTOM, line, egui::FontId::proportional(size * px_per_pt * 1.1), col(*color));
                            }
                        }
                    }
                }
                let mut new_mark: Option<Mark> = None;
                match ed.tool {
                    Tool::Pen => {
                        if resp.drag_started() || resp.dragged() {
                            // alle Zeigerpositionen dieses Bildes übernehmen (glatte Linien)
                            for p in pointer_path(ui, &resp) {
                                let n = to_norm(p);
                                if ed.current.last().map(|l| (l[0] - n[0]).abs() + (l[1] - n[1]).abs() > 0.001).unwrap_or(true) {
                                    ed.current.push(n);
                                }
                            }
                        }
                        if !ed.current.is_empty() {
                            painter.add(egui::Shape::line(ed.current.iter().map(|p| to_screen(*p)).collect(), egui::Stroke::new(ed.width * px_per_pt, col(ed.color))));
                        }
                        if resp.drag_stopped() && ed.current.len() > 1 {
                            new_mark = Some(Mark::Ink { points: std::mem::take(&mut ed.current), width: ed.width, color: ed.color });
                        }
                    }
                    Tool::Text => {
                        if resp.clicked() && !ed.text.trim().is_empty() {
                            if let Some(p) = resp.interact_pointer_pos() {
                                new_mark = Some(Mark::Text { pos: to_norm(p), text: ed.text.clone(), size: ed.text_size, color: ed.color });
                            }
                        }
                    }
                    Tool::Signature => {
                        if resp.clicked() {
                            if let Some(p) = resp.interact_pointer_pos() {
                                let o = to_norm(p);
                                // Unterschrift: 30 % der Seitenbreite, Seitenverhältnis 3:1
                                let w = 0.3f32;
                                let h = w * dw as f32 / 3.0 / dh as f32;
                                for stroke in &self.signature {
                                    let pts = stroke.iter().map(|q| [o[0] + q[0] * w, o[1] + q[1] * h]).collect();
                                    self.session.pages.get_mut(ed.index).and_then(|e| e.slot.as_mut()).map(|it| {
                                        it.marks.push(Mark::Ink { points: pts, width: ed.sig_width, color: ed.color })
                                    });
                                }
                                changed = true;
                            }
                        }
                    }
                }
                if let Some(m) = new_mark {
                    if let Some(Some(it)) = self.session.pages.get_mut(ed.index).map(|e| e.slot.as_mut()) {
                        it.marks.push(m);
                        changed = true;
                    }
                }

                ui.add_space(6.0);
                egui::CollapsingHeader::new("Unterschrift einrichten").default_open(self.signature.is_empty()).show(ui, |ui| {
                    ui.label("Mit der Maus (oder dem Stift) in das Feld unterschreiben:");
                    let (resp, painter) = ui.allocate_painter(egui::vec2(360.0, 120.0), egui::Sense::drag());
                    let r = resp.rect;
                    painter.rect_filled(r, 4.0, egui::Color32::WHITE);
                    painter.line_segment([egui::pos2(r.left() + 15.0, r.bottom() - 25.0), egui::pos2(r.right() - 15.0, r.bottom() - 25.0)], egui::Stroke::new(1.0, egui::Color32::LIGHT_GRAY));
                    let ts = |p: [f32; 2]| egui::pos2(r.left() + p[0] * r.width(), r.top() + p[1] * r.height());
                    for st in ed.sig_strokes.iter().chain(std::iter::once(&ed.sig_current)) {
                        if st.len() > 1 {
                            painter.add(egui::Shape::line(st.iter().map(|p| ts(*p)).collect(), egui::Stroke::new(2.0, egui::Color32::from_rgb(10, 30, 120))));
                        }
                    }
                    if resp.drag_started() || resp.dragged() {
                        for p in pointer_path(ui, &resp) {
                            ed.sig_current.push([((p.x - r.left()) / r.width()).clamp(0.0, 1.0), ((p.y - r.top()) / r.height()).clamp(0.0, 1.0)]);
                        }
                    }
                    if resp.drag_stopped() && ed.sig_current.len() > 1 {
                        ed.sig_strokes.push(std::mem::take(&mut ed.sig_current));
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Leeren").clicked() {
                            ed.sig_strokes.clear();
                        }
                        if ui.button("Unterschrift speichern").clicked() && !ed.sig_strokes.is_empty() {
                            save_sig = true;
                        }
                        ui.add(egui::Slider::new(&mut ed.sig_width, 0.6..=3.0).text("Stärke"));
                    });
                });
            });
        if save_sig {
            self.signature = ed.sig_strokes.clone();
            save_signature(&self.signature);
            ed.tool = Tool::Signature;
            self.status = "Unterschrift gespeichert".into();
        }
        if changed {
            self.result_dirty = true;
        }
        if open {
            self.editor = Some(ed);
        }
    }

    /// „Über“-Dialog: Programminfo, Lizenz, Lizenzen der Bibliotheken.
    fn ui_about(&mut self, ctx: &egui::Context) {
        if !self.about_open {
            return;
        }
        if self.about_icon.is_none() {
            let img = egui::ColorImage::from_rgba_unmultiplied([128, 128], &app_icon_rgba(128));
            self.about_icon = Some(ctx.load_texture("about-icon", img, egui::TextureOptions::LINEAR));
        }
        let mut open = true;
        egui::Window::new("Über Druckstapel")
            .open(&mut open)
            .collapsible(false)
            .default_size([560.0, 480.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(t) = &self.about_icon {
                        ui.image((t.id(), egui::vec2(72.0, 72.0)));
                    }
                    ui.vertical(|ui| {
                        ui.heading("Druckstapel");
                        ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                        ui.label("Druckaufträge sammeln, Seiten löschen, mehrere Seiten pro Blatt, Broschüren und Duplex – für Linux und Windows.");
                    });
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.about_tab, 0, "Info");
                    ui.selectable_value(&mut self.about_tab, 1, "Lizenz");
                    ui.selectable_value(&mut self.about_tab, 2, "Bibliotheken");
                });
                ui.separator();
                match self.about_tab {
                    0 => {
                        ui.label("Copyright © 2026 Andreas Weller");
                        ui.hyperlink_to(ic(ph::GLOBE, "www.andreas-weller.de"), "https://www.andreas-weller.de");
                        ui.label("Freie Software, wahlweise unter der MIT-Lizenz oder der Apache-Lizenz 2.0.");
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(
                            "Das Programm wird ohne jede Gewährleistung bereitgestellt.",
                        ).weak());
                        let repo = env!("CARGO_PKG_REPOSITORY");
                        if !repo.is_empty() {
                            ui.add_space(6.0);
                            ui.hyperlink_to(ic(ph::GITHUB_LOGO, "Projektseite auf GitHub"), repo);
                        }
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(format!(
                            "Konfiguration: {}\nArchiv: {}",
                            paths::config_dir().display(),
                            paths::archive_dir().display()
                        )).small().weak());
                    }
                    1 => {
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for (title, text) in [
                                ("MIT-Lizenz", LICENSE_MIT),
                                ("Apache License 2.0", LICENSE_APACHE),
                            ] {
                                egui::CollapsingHeader::new(title)
                                    .default_open(title.starts_with("MIT"))
                                    .show(ui, |ui| {
                                        ui.add(egui::Label::new(egui::RichText::new(text).monospace().small()).wrap());
                                    });
                            }
                        });
                    }
                    _ => {
                        egui::ScrollArea::both().show(ui, |ui| {
                            ui.add(egui::Label::new(
                                egui::RichText::new(THIRD_PARTY).monospace().small(),
                            ).extend());
                        });
                    }
                }
            });
        self.about_open = open;
    }

    fn ui_archive(&mut self, ctx: &egui::Context) {
        if !self.archive_open {
            return;
        }
        let mut open = true;
        let mut reopen: Option<PathBuf> = None;
        let mut delete: Option<PathBuf> = None;
        egui::Window::new("Archiv")
            .open(&mut open)
            .default_size([460.0, 420.0])
            .show(ctx, |ui| {
                let entries = archive::list(&paths::archive_dir());
                if entries.is_empty() {
                    ui.label("Noch nichts archiviert.");
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for e in entries {
                        ui.horizontal(|ui| {
                            if ui
                                .button("Öffnen")
                                .on_hover_text("Aufträge wieder in die Sammlung laden")
                                .clicked()
                            {
                                reopen = Some(e.dir.clone());
                            }
                            if ui
                                .small_button(ph::TRASH)
                                .on_hover_text("Archiveintrag löschen")
                                .clicked()
                            {
                                delete = Some(e.dir.clone());
                            }
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new(&e.label).strong());
                                ui.label(egui::RichText::new(e.titles.join(", ")).small().weak());
                            });
                        });
                        ui.separator();
                    }
                });
                ui.label(
                    egui::RichText::new(format!("Ordner: {}", paths::archive_dir().display()))
                        .small()
                        .weak(),
                );
            });
        if let Some(d) = reopen {
            for (p, meta) in archive::entry_jobs(&d) {
                self.import_file(&p, Some(meta.title));
            }
        }
        if let Some(d) = delete {
            let _ = std::fs::remove_dir_all(d);
        }
        self.archive_open = open;
    }

    fn ui_calibration(&mut self, ctx: &egui::Context) {
        let Some(mut c) = self.calib.take() else {
            return;
        };
        let mut open = true;
        let printer = self.settings.printer.clone().unwrap_or_default();
        let mut start: Option<CalibrationTest> = None;
        egui::Window::new("Duplex kalibrieren").open(&mut open).collapsible(false).default_width(520.0).show(ctx, |ui| {
            ui.label(format!("Drucker: {printer}"));
            let prof = self.store.get(&printer);
            ui.add_space(4.0);
            match c.step {
                CalibStep::Choose => {
                    ui.label("Welche Einstellung soll ermittelt werden? Jeder Test braucht ein bis zwei Blatt Papier.");
                    for t in CalibrationTest::all() {
                        let done = if t.is_manual() { prof.manual(t.orientation()).calibrated } else { prof.auto(t.orientation()).calibrated };
                        ui.radio_value(&mut c.test, t, format!("{}{}", t.label(), if done { "  ✔" } else { "" }));
                    }
                    ui.add_space(6.0);
                    if c.test.is_manual() {
                        ui.label(egui::RichText::new(format!("Einlege-Anweisung: {}", prof.reinsert_hint)).weak());
                    }
                    if !c.message.is_empty() {
                        ui.colored_label(ui.visuals().warn_fg_color, &c.message);
                    }
                    if ui.button("Testseiten drucken").clicked() {
                        c.letter = None;
                        c.arrow = None;
                        c.both_sides = None;
                        c.message.clear();
                        start = Some(c.test);
                    }
                }
                CalibStep::Printing => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Testseiten werden gedruckt …");
                    });
                }
                CalibStep::Answer => {
                    if c.test.is_manual() {
                        ui.label(calibration::question_letter(c.test));
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut c.letter, Some(LetterSeen::A), "A");
                            ui.radio_value(&mut c.letter, Some(LetterSeen::B), "B");
                            ui.radio_value(&mut c.letter, Some(LetterSeen::None), "keiner / Rückseite leer");
                        });
                    } else {
                        ui.label("Wurde das Blatt beidseitig bedruckt?");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut c.both_sides, Some(true), "Ja");
                            ui.radio_value(&mut c.both_sides, Some(false), "Nein, zwei Blätter / eine Seite leer");
                        });
                    }
                    let need_arrow = (c.test.is_manual() && matches!(c.letter, Some(LetterSeen::A | LetterSeen::B)))
                        || (!c.test.is_manual() && c.both_sides == Some(true));
                    if need_arrow {
                        ui.add_space(4.0);
                        ui.label(calibration::QUESTION_ARROW);
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut c.arrow, Some(ArrowSeen::Up), format!("nach oben {}", ph::ARROW_UP));
                            ui.radio_value(&mut c.arrow, Some(ArrowSeen::Down), format!("nach unten {}", ph::ARROW_DOWN));
                        });
                    }
                    let ready = if c.test.is_manual() {
                        c.letter == Some(LetterSeen::None) || (c.letter.is_some() && c.arrow.is_some())
                    } else {
                        c.both_sides == Some(false) || (c.both_sides.is_some() && c.arrow.is_some())
                    };
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(ready, egui::Button::new("Übernehmen")).clicked() {
                            let o = c.test.orientation();
                            let prof = self.store.get_mut(&printer);
                            if c.test.is_manual() {
                                match calibration::evaluate_manual(c.letter.unwrap(), c.arrow.unwrap_or(ArrowSeen::Up)) {
                                    CalibrationOutcome::Ok(p) => {
                                        *prof.manual_mut(o) = p;
                                        c.message = format!(
                                            "Gespeichert: Rückseiten {}, {}.",
                                            if p.reverse_backs { "in umgekehrter Reihenfolge" } else { "in normaler Reihenfolge" },
                                            if p.rotate_back { "um 180° gedreht" } else { "ungedreht" }
                                        );
                                    }
                                    CalibrationOutcome::FlipStackAndRetry => {
                                        prof.reinsert_hint = if prof.reinsert_hint == DEFAULT_REINSERT_HINT {
                                            ALT_REINSERT_HINT.into()
                                        } else {
                                            DEFAULT_REINSERT_HINT.into()
                                        };
                                        c.message = "Der Stapel lag falsch herum. Die Einlege-Anweisung wurde umgestellt – bitte den Test wiederholen.".into();
                                    }
                                }
                            } else if c.both_sides == Some(false) {
                                prof.has_duplex_unit = false;
                                c.message = "Gespeichert: Dieser Drucker kann nicht automatisch wenden. Bitte manuellen Duplex verwenden.".into();
                            } else {
                                prof.has_duplex_unit = true;
                                *prof.auto_mut(o) = calibration::evaluate_auto(c.arrow.unwrap());
                                c.message = format!("Gespeichert: Rückseiten {}.", if prof.auto(o).rotate_back { "um 180° drehen" } else { "nicht drehen" });
                            }
                            if let Err(e) = self.store.save(&paths::profiles_file()) {
                                c.message = format!("Profil nicht gespeichert: {e}");
                            }
                            c.step = CalibStep::Choose;
                            self.result_dirty = true;
                        }
                        if ui.button("Test wiederholen").clicked() {
                            c.step = CalibStep::Choose;
                        }
                    });
                }
            }
            ui.add_space(6.0);
            ui.collapsing("Gespeicherte Werte", |ui| {
                let p = self.store.get(&printer);
                ui.monospace(serde_json::to_string_pretty(&p).unwrap_or_default());
            });
        });
        if open {
            self.calib = Some(c);
        }
        if let Some(t) = start {
            self.start_calibration_print(t);
        }
    }
}

/// Alle Zeigerpositionen dieses Bildes während eines Ziehens (inkl. Startpunkt).
fn pointer_path(ui: &egui::Ui, resp: &egui::Response) -> Vec<egui::Pos2> {
    let mut pts: Vec<egui::Pos2> = Vec::new();
    if resp.drag_started() {
        if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
            pts.push(p);
        }
    }
    ui.input(|i| {
        for e in &i.events {
            if let egui::Event::PointerMoved(p) = e {
                pts.push(*p);
            }
        }
    });
    if pts.is_empty() {
        pts.extend(resp.interact_pointer_pos());
    }
    pts
}

/// Zuschnitt in Seitenkoordinaten → normierte Anzeigekoordinaten (oben links) [u0,v0,u1,v1]
fn crop_to_display_norm(info: &druckstapel_core::pdf::PageInfo, c: [f64; 4]) -> Option<[f32; 4]> {
    use druckstapel_core::geometry::Affine;
    let [x0, y0, x1, y1] = info.bbox;
    let (rot, dw, dh) = Affine::rotate_box_cw(info.rotate, x1 - x0, y1 - y0);
    let d = Affine::translate(-x0, -y0).then(rot).map_rect(c);
    Some([
        (d[0] / dw) as f32,
        (1.0 - d[3] / dh) as f32,
        (d[2] / dw) as f32,
        (1.0 - d[1] / dh) as f32,
    ])
}

impl eframe::App for App {
    /// Läuft auch, wenn das Fenster minimiert ist: Eingang prüfen, Nachrichten verarbeiten.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frames = self.frames.saturating_add(1);
        // erst nach den ersten Bildern: eframe blendet das Fenster nach dem ersten Bild selbst ein
        if self.frames >= 4 && std::mem::take(&mut self.start_minimized) {
            #[cfg(any(windows, target_os = "linux"))]
            let has_tray = self._tray.is_some();
            #[cfg(not(any(windows, target_os = "linux")))]
            let has_tray = false;
            // Mit Symbol im Infobereich ganz verstecken, sonst minimieren
            ctx.send_viewport_cmd(if has_tray {
                egui::ViewportCommand::Visible(false)
            } else {
                egui::ViewportCommand::Minimized(true)
            });
        }
        #[cfg(any(windows, target_os = "linux"))]
        self.tray_behaviour(ctx);
        if std::mem::take(&mut self.hide_pending) {
            #[cfg(any(windows, target_os = "linux"))]
            let has_tray = self._tray.is_some();
            #[cfg(not(any(windows, target_os = "linux")))]
            let has_tray = false;
            if has_tray {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
        self.poll_spool(ctx);
        if self.raise_reset.map(|t| Instant::now() >= t).unwrap_or(false) {
            self.raise_reset = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::Normal,
            ));
        }
        self.update_job_stats();
        self.handle_messages(ctx);
        self.request_thumbs();
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Dateien per Drag & Drop ins Fenster ziehen
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        for f in dropped {
            if f.extension()
                .map(|e| e.eq_ignore_ascii_case("pdf"))
                .unwrap_or(false)
            {
                self.import_file(&f, None);
            }
        }
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                if self.flow.as_ref().map(|f| f.busy).unwrap_or(false) || self.analysing {
                    ui.spinner();
                }
                ui.label(&self.status);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (pages, sheets) = self.job_stats;
                    let saved = pages.saturating_sub(sheets);
                    ui.label(format!(
                        "{}  Gesparte Seiten – dieser Auftrag: {saved} ({pages} → {sheets} Blatt) · insgesamt: {}",
                        ph::LEAF,
                        self.stats.saved_total()
                    ))
                    .on_hover_text(format!(
                        "Gedruckte Aufträge bisher: {} · {} Blatt statt {} Seiten",
                        self.stats.jobs_printed, self.stats.sheets_total, self.stats.pages_total
                    ));
                });
            });
        });
        egui::Panel::left("auftraege")
            .default_size(230.0)
            .show(ui, |ui| self.ui_jobs(ui));
        egui::Panel::right("einstellungen")
            .default_size(300.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.ui_settings(ui));
            });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Pages, ic(ph::FILES, "Seiten bearbeiten"));
                ui.selectable_value(&mut self.tab, Tab::Result, ic(ph::EYE, "Druckvorschau"));
            });
            ui.separator();
            match self.tab {
                Tab::Pages => self.ui_pages(ui),
                Tab::Result => self.ui_result(ui),
            }
        });
        self.ui_editor(&ctx);
        self.ui_archive(&ctx);
        self.ui_about(&ctx);
        self.ui_calibration(&ctx);
        self.step_flow(&ctx);
    }
}

fn ic(icon: &str, text: &str) -> String {
    format!("{icon}  {text}")
}

/// Schriften (Phosphor-Icons) und ein moderneres Erscheinungsbild.
fn setup_style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
    ctx.all_styles_mut(|st| {
        st.spacing.item_spacing = [8.0, 6.0].into();
        st.spacing.button_padding = [10.0, 5.0].into();
        let r = egui::CornerRadius::same(6);
        st.visuals.widgets.noninteractive.corner_radius = r;
        st.visuals.widgets.inactive.corner_radius = r;
        st.visuals.widgets.hovered.corner_radius = r;
        st.visuals.widgets.active.corner_radius = r;
        st.visuals.widgets.open.corner_radius = r;
        st.visuals.window_corner_radius = egui::CornerRadius::same(10);
        st.visuals.selection.bg_fill = egui::Color32::from_rgb(40, 110, 200);
    });
}

/// Anwendungssymbol: blaues, abgerundetes Quadrat mit zwei gestapelten Blättern.
const LICENSE_MIT: &str = include_str!("../../../LICENSE-MIT");
const LICENSE_APACHE: &str = include_str!("../../../LICENSE-APACHE");
const THIRD_PARTY: &str = include_str!("../../../THIRD-PARTY-LICENSES.txt");

pub fn app_icon_rgba(n: u32) -> Vec<u8> {
    fn sdf_box(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let (hx, hy) = ((x1 - x0) / 2.0 - r, (y1 - y0) / 2.0 - r);
        let (dx, dy) = ((px - cx).abs() - hx, (py - cy).abs() - hy);
        let (ox, oy) = (dx.max(0.0), dy.max(0.0));
        (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0) - r
    }
    let nf = n as f32;
    let mut out = Vec::with_capacity((n * n * 4) as usize);
    const SS: u32 = 3;
    for y in 0..n {
        for x in 0..n {
            let (mut r, mut g, mut b, mut a) = (0.0f32, 0.0, 0.0, 0.0);
            for sy in 0..SS {
                for sx in 0..SS {
                    let u = (x as f32 + (sx as f32 + 0.5) / SS as f32) / nf;
                    let v = (y as f32 + (sy as f32 + 0.5) / SS as f32) / nf;
                    let mut c = [0.0f32; 4];
                    if sdf_box(u, v, 0.02, 0.02, 0.98, 0.98, 0.22) < 0.0 {
                        let t = v;
                        c = [
                            (70.0 + (25.0 - 70.0) * t) / 255.0,
                            (150.0 + (85.0 - 150.0) * t) / 255.0,
                            (240.0 + (170.0 - 240.0) * t) / 255.0,
                            1.0,
                        ];
                        // hinteres Blatt
                        if sdf_box(u, v, 0.34, 0.16, 0.80, 0.72, 0.03) < 0.0 {
                            c = [0.78, 0.87, 0.98, 1.0];
                        }
                        // vorderes Blatt
                        if sdf_box(u, v, 0.22, 0.28, 0.68, 0.86, 0.03) < 0.0 {
                            c = [1.0, 1.0, 1.0, 1.0];
                            for ly in [0.42, 0.52, 0.62, 0.72] {
                                if (v - ly).abs() < 0.021 && u > 0.30 && u < 0.60 {
                                    c = [0.35, 0.55, 0.85, 1.0];
                                }
                            }
                        }
                    }
                    r += c[0] * c[3];
                    g += c[1] * c[3];
                    b += c[2] * c[3];
                    a += c[3];
                }
            }
            let k = (SS * SS) as f32;
            if a > 0.0 {
                out.push((r / a * 255.0) as u8);
                out.push((g / a * 255.0) as u8);
                out.push((b / a * 255.0) as u8);
            } else {
                out.extend_from_slice(&[0, 0, 0]);
            }
            out.push((a / k * 255.0) as u8);
        }
    }
    out
}

/// Fenster aus dem Minimiert-Zustand holen und in den Vordergrund bringen.
/// Fokus-Anfragen allein werden von Fenstermanagern oft ignoriert; kurzzeitig
/// „immer im Vordergrund“ funktioniert zuverlässiger.
fn raise_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
        egui::WindowLevel::AlwaysOnTop,
    ));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
        egui::UserAttentionType::Informational,
    ));
    ctx.request_repaint();
}

#[cfg(windows)]
type TrayHandle = tray_icon::TrayIcon;
#[cfg(target_os = "linux")]
type TrayHandle = ksni::blocking::Handle<LinuxTray>;

/// Linux: Symbol im Infobereich per StatusNotifierItem (KDE, GNOME mit AppIndicator-Erweiterung, XFCE …).
#[cfg(target_os = "linux")]
struct LinuxTray {
    ctx: egui::Context,
}

#[cfg(target_os = "linux")]
impl ksni::Tray for LinuxTray {
    fn id(&self) -> String {
        "druckstapel".into()
    }
    fn title(&self) -> String {
        "Druckstapel".into()
    }
    fn icon_name(&self) -> String {
        String::new()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // RGBA → ARGB (Netzwerk-Byte-Reihenfolge)
        [48u32, 24]
            .iter()
            .map(|&n| {
                let mut data = app_icon_rgba(n);
                for px in data.chunks_exact_mut(4) {
                    px.rotate_right(1);
                }
                ksni::Icon {
                    width: n as i32,
                    height: n as i32,
                    data,
                }
            })
            .collect()
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        raise_window(&self.ctx);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        vec![
            StandardItem {
                label: "Druckstapel öffnen".into(),
                activate: Box::new(|t: &mut Self| raise_window(&t.ctx)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Beenden".into(),
                activate: Box::new(|_| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

#[cfg(target_os = "linux")]
fn create_tray(ctx: egui::Context) -> Option<TrayHandle> {
    use ksni::blocking::TrayMethods;
    // DRUCKSTAPEL_ASSUME_TRAY=1: Symbol auch ohne erkannten Infobereich anmelden (Tests)
    let assume = std::env::var_os("DRUCKSTAPEL_ASSUME_TRAY").is_some();
    LinuxTray { ctx }.assume_sni_available(assume).spawn().ok()
}

/// Windows: Symbol im Infobereich. Klick öffnet das Fenster, Rechtsklick zeigt „Öffnen“ / „Beenden“.
#[cfg(windows)]
fn create_tray(ctx: egui::Context) -> Option<tray_icon::TrayIcon> {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let rgba = app_icon_rgba(32);
    let icon = Icon::from_rgba(rgba, 32, 32).ok()?;
    let menu = Menu::new();
    menu.append(&MenuItem::with_id("open", "Druckstapel öffnen", true, None))
        .ok()?;
    menu.append(&MenuItem::with_id("quit", "Beenden", true, None))
        .ok()?;
    let c1 = ctx.clone();
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| match e {
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        }
        | TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        } => {
            raise_native();
            raise_window(&c1);
        }
        _ => {}
    }));
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| match e.id.0.as_str() {
        "open" => {
            raise_native();
            raise_window(&ctx);
        }
        "quit" => std::process::exit(0),
        _ => {}
    })));
    TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("Druckstapel")
        .with_icon(icon)
        .build()
        .ok()
}

/// Hintergrund-Thread: bemerkt neue Aufträge auch dann, wenn das Fenster minimiert ist
/// und keine Bilder mehr gezeichnet werden.
fn spawn_spool_watcher(ctx: egui::Context) {
    std::thread::spawn(move || {
        let mut had = false;
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let mut dirs = vec![paths::user_spool()];
            dirs.extend(paths::system_spool());
            let pending = dirs.iter().any(|d| !list_spool(d).is_empty());
            if crate::instance::take_raise_request() {
                #[cfg(windows)]
                raise_native();
                raise_window(&ctx);
            }
            if pending && !had {
                #[cfg(windows)]
                raise_native();
                raise_window(&ctx);
            }
            if pending {
                ctx.request_repaint();
            }
            had = pending;
        }
    });
}

/// Windows: Fenster „Druckstapel“ direkt über die Win32-API wiederherstellen und nach vorn holen.
#[cfg(windows)]
fn raise_native() {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let title: Vec<u16> = "Druckstapel\0".encode_utf16().collect();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if hwnd.is_null() {
            return;
        }
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }
        // Kurz „immer oben“ umgeht die Vordergrund-Sperre von Windows
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        SetForegroundWindow(hwnd);
    }
}

fn to_color_image(img: &Rgba) -> egui::ColorImage {
    egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.pixels)
}
