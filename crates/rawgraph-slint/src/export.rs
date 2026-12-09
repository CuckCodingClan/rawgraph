//! File > Export… (port of the egui `export.rs` dialog, state, job and report). The pure rules (options ->
//! `rawgraph_batch::ExportSettings`, name preview, item scopes, report text) are tested below; the glue at the end
//! drives `ExportUi` (ui/export.slint). The export itself runs on its own thread (`rawgraph-export`) with a
//! cancel token; the UI thread only polls `progress()` / the finished report from a 100 ms timer and never
//! decodes, renders or writes. Starting clones the graph once (like egui); items and catalog are small id/path lists.
//! Export NODES (Run Export nodes, Export node controls) are not part of this file.

use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rawgraph_batch::{ExportItem, ExportReport, ExportSettings, ExportFormat, ItemStatus, OnConflict};
use rawgraph_core::{ExportSize, ImageId, NodeId, NodeKind, OutputSpace, PortType};
use rawgraph_engine::CancelToken;
use rawgraph_scopes::{DisplayTransform, ToneMap};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{Ctx, ExportUi, MainWindow, ReportLine, Shared};

// ---- options (the dialog's state, kept for the session) ----

/// Which images of the viewed node's collection are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The image shown in the viewer.
    Image,
    /// The Ctrl/Shift gallery selection (the viewed image when nothing else is selected).
    Selection,
    /// Every image of the viewed node's collection (gallery filter ignored), in project order.
    Collection,
}

impl Scope {
    pub fn from_index(i: i32) -> Scope {
        match i {
            1 => Scope::Selection,
            2 => Scope::Collection,
            _ => Scope::Image,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Scope::Image => 0,
            Scope::Selection => 1,
            Scope::Collection => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fmt {
    Jpeg,
    Png,
    Png16,
    Tiff,
    Tiff16,
    Exr,
    Webp,
    /// Needs the operating system's HEVC encoder; the batch crate refuses the run with the reason when it is missing.
    Heic,
}

impl Fmt {
    pub const ALL: [Fmt; 8] = [Fmt::Jpeg, Fmt::Png, Fmt::Png16, Fmt::Tiff, Fmt::Tiff16, Fmt::Exr, Fmt::Webp, Fmt::Heic];

    pub fn from_index(i: i32) -> Fmt {
        usize::try_from(i).ok().and_then(|i| Fmt::ALL.get(i).copied()).unwrap_or(Fmt::Jpeg)
    }

    pub fn index(self) -> i32 {
        Fmt::ALL.iter().position(|f| *f == self).unwrap_or(0) as i32
    }

    pub fn label(self) -> &'static str {
        match self {
            Fmt::Jpeg => "JPEG",
            Fmt::Png => "PNG",
            Fmt::Png16 => "PNG 16-bit",
            Fmt::Tiff => "TIFF",
            Fmt::Tiff16 => "TIFF 16-bit",
            Fmt::Exr => "EXR (linear)",
            Fmt::Webp => "WebP",
            Fmt::Heic => "HEIC",
        }
    }

    /// Whether the colour profile and capture metadata options apply (EXR stays linear and plain).
    pub fn has_profile_options(self) -> bool {
        self != Fmt::Exr
    }
}

/// The Size choices: full size, or this long edge in pixels (never upscales).
pub const SIZES: [Option<u32>; 5] = [None, Some(4096), Some(2048), Some(1600), Some(1024)];

pub fn size_labels() -> Vec<String> {
    SIZES.iter().map(|s| s.map_or_else(|| "Full".to_owned(), |px| format!("{px} px"))).collect()
}

pub fn conflict_from_index(i: i32) -> OnConflict {
    match i {
        0 => OnConflict::Skip,
        2 => OnConflict::Overwrite,
        _ => OnConflict::Rename,
    }
}

pub fn conflict_index(c: OnConflict) -> i32 {
    match c {
        OnConflict::Skip => 0,
        OnConflict::Rename => 1,
        OnConflict::Overwrite => 2,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub scope: Scope,
    pub format: Fmt,
    pub quality: u8,
    pub webp_lossless: bool,
    /// Index into [`SIZES`].
    pub size: usize,
    /// Index into `OutputSpace::ALL`.
    pub space: usize,
    /// Empty until the user picks one: the default is never a source folder.
    pub out_dir: String,
    pub template: String,
    pub on_conflict: OnConflict,
    pub apply_tone_map: bool,
    pub embed_profile: bool,
    pub copy_metadata: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            scope: Scope::Image,
            format: Fmt::Jpeg,
            quality: 92,
            webp_lossless: false,
            size: 0,
            space: 0,
            out_dir: String::new(),
            template: "{name}".to_owned(),
            on_conflict: OnConflict::Rename,
            apply_tone_map: true,
            embed_profile: true,
            copy_metadata: true,
        }
    }
}

impl Options {
    /// The quality slider applies to JPEG, HEIC and lossy WebP.
    pub fn shows_quality(&self) -> bool {
        matches!(self.format, Fmt::Jpeg | Fmt::Heic) || (self.format == Fmt::Webp && !self.webp_lossless)
    }

    /// The display transform of the export: the viewing exposure is never exported; the view tone only if asked.
    pub fn display(&self, tone: ToneMap) -> DisplayTransform {
        DisplayTransform { exposure_ev: 0.0, tone_map: if self.apply_tone_map { tone } else { ToneMap::Clip } }
    }

    pub fn settings(&self, tone: ToneMap) -> Result<ExportSettings, String> {
        if self.out_dir.trim().is_empty() {
            return Err("Choose an output folder".to_owned());
        }
        let quality = self.quality.clamp(1, 100);
        Ok(ExportSettings {
            out_dir: PathBuf::from(self.out_dir.trim()),
            format: match self.format {
                Fmt::Jpeg => ExportFormat::Jpeg { quality },
                Fmt::Webp => ExportFormat::Webp { quality, lossless: self.webp_lossless },
                Fmt::Heic => ExportFormat::Heic { quality },
                Fmt::Png => ExportFormat::Png,
                Fmt::Tiff => ExportFormat::Tiff,
                Fmt::Exr => ExportFormat::Exr,
                Fmt::Png16 => ExportFormat::Png16,
                Fmt::Tiff16 => ExportFormat::Tiff16,
            },
            name_template: self.template.clone(),
            size: SIZES.get(self.size).copied().flatten().map_or(ExportSize::Original, ExportSize::LongEdge),
            enlarge: false,
            on_conflict: self.on_conflict,
            display: self.display(tone),
            generator_view_tone: tone,
            embed_profile: self.embed_profile,
            copy_metadata: self.copy_metadata,
            space: OutputSpace::from_index(self.space),
            ..Default::default()
        })
    }

    /// File names of the first `n` resulting files (position in the batch = `{index}`), or the reason they cannot
    /// be planned. Works before a folder is chosen (the folder does not change the names).
    pub fn preview_names(&self, items: &[ExportItem], tone: ToneMap, n: usize) -> Result<Vec<String>, String> {
        let mut o = self.clone();
        if o.out_dir.trim().is_empty() {
            o.out_dir = ".".to_owned();
        }
        let settings = o.settings(tone)?;
        if items.is_empty() {
            return Err("There is nothing to export in this scope".to_owned());
        }
        items
            .iter()
            .take(n)
            .enumerate()
            .map(|(i, item)| {
                rawgraph_batch::planned_path(item, i + 1, &settings)
                    .map(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default())
                    .map_err(|e| e.to_string())
            })
            .collect()
    }

    /// True when the output folder is the folder of a source file (the batch crate never overwrites a source,
    /// but the user usually wants to know).
    pub fn writes_next_to_sources(&self, items: &[ExportItem]) -> bool {
        let out = PathBuf::from(self.out_dir.trim());
        !self.out_dir.trim().is_empty() && items.iter().any(|i| i.source.parent() == Some(out.as_path()))
    }
}

/// The ids of a scope, from what the window knows (all in the order the export writes them).
pub fn pick_ids(scope: Scope, image: Option<ImageId>, selection: &[ImageId], collection: &[ImageId]) -> Vec<ImageId> {
    match scope {
        Scope::Image => image.into_iter().collect(),
        Scope::Selection => selection.to_vec(),
        Scope::Collection => collection.to_vec(),
    }
}

// ---- report text ----

/// (written, skipped, excluded, failed, cancelled)
pub fn counts(report: &ExportReport) -> (usize, usize, usize, usize, usize) {
    (report.written(), report.skipped(), report.excluded(), report.failed(), report.cancelled())
}

pub fn summarize(report: &ExportReport) -> String {
    let (w, s, x, f, c) = counts(report);
    let merged = match report.merged() {
        0 => String::new(),
        m => format!(", {m} merged into another image"),
    };
    let mut text = format!("Export finished: {w} written, {s} skipped, {x} excluded{merged}, {f} failed, {c} cancelled");
    if let Some((_, first)) = report.warnings.first() {
        text.push_str(&format!("; {} warning(s), e.g. {first}", report.warnings.len()));
    }
    text
}

/// The rows of the report's count table (zero rows of the optional kinds are left out).
pub fn report_rows(report: &ExportReport) -> Vec<(String, usize)> {
    let (w, s, x, f, c) = counts(report);
    let mut rows = vec![("Written".to_owned(), w), ("Skipped (existing)".to_owned(), s), ("Excluded (not in the collection)".to_owned(), x)];
    if report.merged() > 0 {
        rows.push(("Merged into another image (HDR Merge)".to_owned(), report.merged()));
    }
    rows.push(("Failed".to_owned(), f));
    rows.push(("Cancelled".to_owned(), c));
    rows
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// "name.cr3: reason" for every failed item, in batch order.
pub fn failed_lines(report: &ExportReport, items: &[ExportItem]) -> Vec<String> {
    report
        .items
        .iter()
        .filter_map(|(id, st)| match st {
            ItemStatus::Failed(m) => {
                let name = items.iter().find(|i| i.id == *id).map(|i| file_name(&i.source)).unwrap_or_default();
                Some(if name.is_empty() { m.clone() } else { format!("{name}: {m}") })
            }
            _ => None,
        })
        .collect()
}

/// Shortens `text` to at most `max_chars` characters by replacing the middle with an ellipsis, so the start (drive)
/// and the end (the folder itself) stay visible. Never splits a character.
pub fn elide_middle(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars || max_chars < 5 {
        return text.to_owned();
    }
    let keep = max_chars - 1;
    let tail = keep.div_ceil(2) + keep / 8;
    let head = keep - tail;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}\u{2026}{end}")
}

/// Opens a folder in the system file browser.
pub fn open_folder(path: &Path) {
    #[cfg(windows)]
    let program = "explorer";
    #[cfg(not(windows))]
    let program = "xdg-open";
    let _ = std::process::Command::new(program).arg(path).spawn();
}

// ---- progress and the worker thread ----

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub running: bool,
    pub cancelling: bool,
    pub done: usize,
    pub total: usize,
    /// File name of the source the last event concerns.
    pub current: String,
}

static PROGRESS: Mutex<Progress> = Mutex::new(Progress { running: false, cancelling: false, done: 0, total: 0, current: String::new() });
static RESULT: Mutex<Option<Result<ExportReport, String>>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where the running export is (all zero and `running == false` when none runs). Cheap; callable from any thread.
pub fn progress() -> Progress {
    lock(&PROGRESS).clone()
}

pub fn progress_text(p: &Progress) -> String {
    if !p.running {
        return String::new();
    }
    if p.cancelling {
        return "Stopping export…".to_owned();
    }
    if p.current.is_empty() {
        format!("Exporting {} / {}", p.done, p.total)
    } else {
        format!("Exporting {} / {} · {}", p.done, p.total, p.current)
    }
}

/// The status bar's export segment (empty when no export runs).
pub fn status_text() -> String {
    progress_text(&progress())
}

/// What a run needs besides the graph (which is cloned from the project when the run starts).
#[derive(Clone)]
struct Run {
    node: NodeId,
    catalog: Vec<ExportItem>,
    items: Vec<ExportItem>,
    settings: ExportSettings,
}

struct Finished {
    report: ExportReport,
    run: Run,
}

fn spawn(graph: rawgraph_core::Graph, run: &Run, cancel: CancelToken) -> Result<(), String> {
    *lock(&PROGRESS) = Progress { running: true, total: run.items.len(), ..Progress::default() };
    *lock(&RESULT) = None;
    let Run { node, catalog, items, settings } = run.clone();
    let spawned = std::thread::Builder::new().name("rawgraph-export".into()).spawn(move || {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            rawgraph_batch::export_catalog(&graph, node, &catalog, &items, &settings, &cancel, &mut |p| {
                let mut g = lock(&PROGRESS);
                g.done = p.done;
                g.total = p.total;
                g.current = file_name(&p.current);
            })
        }));
        let result = match outcome {
            Ok(Ok(report)) => Ok(report),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err("internal error in the export".to_owned()),
        };
        *lock(&RESULT) = Some(result);
    });
    if let Err(e) = spawned {
        lock(&PROGRESS).running = false;
        return Err(format!("cannot start the export: {e}"));
    }
    Ok(())
}

// ---- window glue (UI thread) ----

thread_local! {
    static OPTS: RefCell<Options> = RefCell::new(Options::default());
    static RUN: RefCell<Option<(Run, CancelToken)>> = const { RefCell::new(None) };
    static FINISHED: RefCell<Option<Finished>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct Ids {
    image: Option<ImageId>,
    selection: Vec<ImageId>,
    collection: Vec<ImageId>,
}

/// Cheap: id lists only (no disk, no pixels).
fn ids(c: &Ctx) -> Ids {
    let Some(p) = c.app.project.as_ref() else { return Ids::default() };
    let collection = match c.app.collection.as_ref().filter(|(n, _)| Some(*n) == c.app.node) {
        Some((_, members)) => p.images().iter().map(|e| e.id).filter(|id| members.contains(id)).collect(),
        None => Vec::new(),
    };
    Ids { image: c.app.image.filter(|id| p.image(*id).is_some()), selection: c.app.selection(), collection }
}

fn items_of(c: &Ctx, ids: &[ImageId]) -> Vec<ExportItem> {
    let Some(p) = c.app.project.as_ref() else { return Vec::new() };
    ids.iter().filter_map(|id| p.image(*id)).map(|e| ExportItem { id: e.id, source: e.path.clone(), keywords: e.keywords.clone() }).collect()
}

/// The viewed node when it delivers images.
fn export_node(c: &Ctx) -> Option<NodeId> {
    let node = c.app.node?;
    let n = c.app.project.as_ref()?.graph.node(node)?;
    (n.kind == NodeKind::Output || n.kind.output() == Some(PortType::Images)).then_some(node)
}

fn node_text(c: &Ctx) -> String {
    match (export_node(c), c.app.project.as_ref()) {
        (Some(node), Some(p)) => p.graph.node(node).map_or_else(String::new, |n| n.kind.label().to_owned()),
        _ => String::new(),
    }
}

fn options() -> Options {
    OPTS.with(|o| o.borrow().clone())
}

/// Shows the options and the derived texts (counts, preview, problems) in the dialog. Does not touch the two text
/// fields (they are two-way bound; see `push_texts`).
fn refresh(ui: &MainWindow, c: &Ctx) {
    let o = options();
    let tone = crate::render::tone();
    let g = ui.global::<ExportUi>();
    let all = ids(c);
    let items = items_of(c, &pick_ids(o.scope, all.image, &all.selection, &all.collection));
    g.set_n_image(i32::from(all.image.is_some()));
    g.set_n_selection(all.selection.len() as i32);
    g.set_n_collection(all.collection.len() as i32);
    g.set_node_text(node_text(c).into());
    g.set_scope(o.scope.index());
    g.set_format(o.format.index());
    g.set_quality(i32::from(o.quality));
    g.set_show_quality(o.shows_quality());
    g.set_show_lossless(o.format == Fmt::Webp);
    g.set_lossless(o.webp_lossless);
    g.set_size(o.size as i32);
    g.set_space(o.space as i32);
    g.set_conflict(conflict_index(o.on_conflict));
    g.set_profile_enabled(o.format.has_profile_options());
    g.set_embed_profile(o.embed_profile);
    g.set_copy_metadata(o.copy_metadata);
    g.set_tone_map(o.apply_tone_map);
    let settings = o.settings(tone);
    let names = o.preview_names(&items, tone, 3);
    g.set_preview(names.as_ref().map(|n| n.join("\n")).unwrap_or_default().into());
    let problem = settings.err().or_else(|| names.err()).unwrap_or_default();
    g.set_warning(if o.writes_next_to_sources(&items) { "Note: the output folder is also a source folder." } else { "" }.into());
    let running = progress().running;
    g.set_can_start(problem.is_empty() && !items.is_empty() && !running);
    g.set_problem(problem.into());
    g.set_start_text(format!("Export {} image{}", items.len(), if items.len() == 1 { "" } else { "s" }).into());
}

fn push_texts(ui: &MainWindow) {
    let o = options();
    let g = ui.global::<ExportUi>();
    g.set_dir(o.out_dir.into());
    g.set_template(o.template.into());
}

fn update(ui: &MainWindow, ctx: &Shared, f: impl FnOnce(&mut Options)) {
    OPTS.with(|o| f(&mut o.borrow_mut()));
    if let Ok(c) = ctx.try_borrow() {
        refresh(ui, &c);
    }
}

/// File > Export…
pub fn open(ui: &MainWindow, c: &Ctx) {
    if c.app.project.is_none() {
        return ui.set_status("Open a project first".into());
    }
    if export_node(c).is_none() {
        return ui.set_status("Export needs a viewed image node: select a node that delivers images".into());
    }
    let g = ui.global::<ExportUi>();
    g.set_report_open(false);
    g.set_open(true);
    push_texts(ui);
    refresh(ui, c);
}

/// Builds the run of the dialog's options for the scope (UI thread: id lists and one settings struct).
fn build_run(c: &Ctx, o: &Options) -> Result<Run, String> {
    let node = export_node(c).ok_or("Export needs a viewed image node")?;
    let p = c.app.project.as_ref().ok_or("Open a project first")?;
    let all = ids(c);
    let items = items_of(c, &pick_ids(o.scope, all.image, &all.selection, &all.collection));
    if items.is_empty() {
        return Err("There is nothing to export in this scope".to_owned());
    }
    let settings = o.settings(crate::render::tone())?;
    let catalog = p.images().iter().map(|e| ExportItem { id: e.id, source: e.path.clone(), keywords: e.keywords.clone() }).collect();
    Ok(Run { node, catalog, items, settings })
}

fn launch(ui: &MainWindow, c: &Ctx, run: Run) {
    let Some(p) = c.app.project.as_ref() else { return };
    let cancel = CancelToken::new();
    match spawn(p.graph.clone(), &run, cancel.clone()) {
        Ok(()) => {
            RUN.with(|r| *r.borrow_mut() = Some((run, cancel)));
            let g = ui.global::<ExportUi>();
            g.set_report_open(false);
            g.set_running(true);
            g.set_open(true);
            refresh(ui, c);
        }
        Err(e) => ui.set_status(e.into()),
    }
}

fn start(ui: &MainWindow, ctx: &Shared) {
    if progress().running {
        return;
    }
    if let Some(why) = crate::rename::running_reason() {
        return ui.set_status(why.into());
    }
    let Ok(c) = ctx.try_borrow() else { return };
    match build_run(&c, &options()) {
        Ok(run) => launch(ui, &c, run),
        Err(e) => ui.set_status(e.into()),
    }
}

fn retry(ui: &MainWindow, ctx: &Shared) {
    if progress().running {
        return;
    }
    if let Some(why) = crate::rename::running_reason() {
        return ui.set_status(why.into());
    }
    let Ok(c) = ctx.try_borrow() else { return };
    let Some(fin) = FINISHED.with(|f| f.borrow_mut().take()) else { return };
    let items = fin.report.retry_items(&fin.run.items);
    if items.is_empty() {
        return;
    }
    launch(ui, &c, Run { items, ..fin.run });
}

fn show_report(ui: &MainWindow, fin: Finished) {
    let g = ui.global::<ExportUi>();
    let rows: Vec<ReportLine> = report_rows(&fin.report).into_iter().map(|(label, n)| ReportLine { label: label.into(), value: n.to_string().into() }).collect();
    g.set_report_rows(ModelRc::new(VecModel::from(rows)));
    let failed: Vec<SharedString> = failed_lines(&fin.report, &fin.run.items).into_iter().map(Into::into).collect();
    g.set_report_failed(ModelRc::new(VecModel::from(failed)));
    g.set_retry_count(fin.report.retry_items(&fin.run.items).len() as i32);
    g.set_report_folder(elide_middle(&fin.run.settings.out_dir.display().to_string(), 70).into());
    g.set_report_summary(summarize(&fin.report).into());
    ui.set_status(summarize(&fin.report).into());
    g.set_open(false);
    g.set_report_open(true);
    FINISHED.with(|f| *f.borrow_mut() = Some(fin));
}

/// 100 ms timer: shows the progress and hands a finished run to the report.
fn poll(ui: &MainWindow) {
    let finished = lock(&RESULT).take();
    if let Some(result) = finished {
        lock(&PROGRESS).running = false;
        let run = RUN.with(|r| r.borrow_mut().take()).map(|(run, _)| run);
        let g = ui.global::<ExportUi>();
        g.set_running(false);
        match (result, run) {
            (Ok(report), Some(run)) => show_report(ui, Finished { report, run }),
            (Err(e), _) => {
                g.set_open(true);
                ui.set_status(format!("Export failed: {e}").into());
                g.set_problem(e.into());
            }
            (Ok(_), None) => {}
        }
        return;
    }
    let p = progress();
    let g = ui.global::<ExportUi>();
    if g.get_running() != p.running {
        g.set_running(p.running);
    }
    if p.running {
        g.set_frac(if p.total == 0 { 0.0 } else { (p.done as f32 / p.total as f32).clamp(0.0, 1.0) });
        g.set_progress_text(progress_text(&p).into());
    }
}

macro_rules! hook {
    ($ui:expr, $ctx:expr, $on:ident, |$o:ident, $v:ident| $body:expr) => {{
        let (w, c) = ($ui.as_weak(), $ctx.clone());
        $ui.global::<ExportUi>().$on(move |$v| {
            if let Some(ui) = w.upgrade() {
                update(&ui, &c, |$o| {
                    $body;
                });
            }
        });
    }};
}

/// Wires the dialog and returns the progress timer (keep it alive).
pub fn install(ui: &MainWindow, ctx: &Shared) -> slint::Timer {
    let g = ui.global::<ExportUi>();
    let model = |v: Vec<String>| ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()));
    g.set_formats(model(Fmt::ALL.iter().map(|f| f.label().to_owned()).collect()));
    g.set_sizes(model(size_labels()));
    g.set_spaces(model(OutputSpace::ALL.iter().map(|s| s.label().to_owned()).collect()));

    hook!(ui, ctx, on_choose_scope, |o, v| o.scope = Scope::from_index(v));
    hook!(ui, ctx, on_choose_format, |o, v| o.format = Fmt::from_index(v));
    hook!(ui, ctx, on_choose_quality, |o, v| o.quality = v.clamp(1, 100) as u8);
    hook!(ui, ctx, on_choose_lossless, |o, v| o.webp_lossless = v);
    hook!(ui, ctx, on_choose_size, |o, v| o.size = usize::try_from(v).unwrap_or(0).min(SIZES.len() - 1));
    hook!(ui, ctx, on_choose_space, |o, v| o.space = usize::try_from(v).unwrap_or(0).min(OutputSpace::ALL.len() - 1));
    hook!(ui, ctx, on_choose_conflict, |o, v| o.on_conflict = conflict_from_index(v));
    hook!(ui, ctx, on_choose_embed, |o, v| o.embed_profile = v);
    hook!(ui, ctx, on_choose_metadata, |o, v| o.copy_metadata = v);
    hook!(ui, ctx, on_choose_tone, |o, v| o.apply_tone_map = v);
    hook!(ui, ctx, on_template_edited, |o, v| o.template = v.to_string());
    hook!(ui, ctx, on_dir_edited, |o, v| o.out_dir = v.to_string());

    g.on_pick_folder({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            let Some(dir) = rfd::FileDialog::new().set_title("Choose the export folder").pick_folder() else { return };
            if let Some(ui) = w.upgrade() {
                update(&ui, &c, |o| o.out_dir = dir.display().to_string());
                push_texts(&ui);
            }
        }
    });
    g.on_start({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                start(&ui, &c);
            }
        }
    });
    g.on_cancel(|| {
        RUN.with(|r| {
            if let Some((_, cancel)) = r.borrow().as_ref() {
                cancel.cancel();
                lock(&PROGRESS).cancelling = true;
            }
        });
    });
    g.on_close({
        let w = ui.as_weak();
        move || {
            if let Some(ui) = w.upgrade() {
                ui.global::<ExportUi>().set_open(false);
            }
        }
    });
    g.on_retry({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                retry(&ui, &c);
            }
        }
    });
    g.on_open_folder(|| {
        FINISHED.with(|f| {
            if let Some(fin) = f.borrow().as_ref() {
                open_folder(&fin.run.settings.out_dir);
            }
        });
    });
    g.on_close_report({
        let w = ui.as_weak();
        move || {
            if let Some(ui) = w.upgrade() {
                ui.global::<ExportUi>().set_report_open(false);
            }
        }
    });

    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), {
        let w = ui.as_weak();
        move || {
            if let Some(ui) = w.upgrade() {
                poll(&ui);
            }
        }
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u32, path: &str) -> ExportItem {
        ExportItem::new(ImageId(id.into()), PathBuf::from(path))
    }

    fn with_dir() -> Options {
        Options { out_dir: "/out".to_owned(), ..Options::default() }
    }

    #[test]
    fn options_map_to_batch_settings() {
        let o = Options { format: Fmt::Webp, webp_lossless: true, quality: 0, size: 2, space: 1, on_conflict: OnConflict::Skip, apply_tone_map: false, embed_profile: false, ..with_dir() };
        let s = o.settings(ToneMap::Aces2).unwrap();
        assert_eq!(s.out_dir, PathBuf::from("/out"));
        assert_eq!(s.format, ExportFormat::Webp { quality: 1, lossless: true }, "quality is clamped to 1..=100");
        assert_eq!(s.size, ExportSize::LongEdge(2048));
        assert!(!s.enlarge);
        assert_eq!(s.on_conflict, OnConflict::Skip);
        assert_eq!(s.space, OutputSpace::DisplayP3);
        assert!(!s.embed_profile && s.copy_metadata);
        assert_eq!(s.display.exposure_ev, 0.0, "the viewing exposure is never exported");
        assert_eq!(s.display.tone_map, ToneMap::Clip);
        assert_eq!(with_dir().settings(ToneMap::Aces2).unwrap().display.tone_map, ToneMap::Aces2);
        assert_eq!(with_dir().settings(ToneMap::Aces2).unwrap().size, ExportSize::Original, "Full size");
        assert_eq!(Options { format: Fmt::Exr, ..with_dir() }.settings(ToneMap::Clip).unwrap().format, ExportFormat::Exr);
    }

    #[test]
    fn a_folder_is_required_and_trimmed() {
        assert_eq!(Options::default().settings(ToneMap::Clip).unwrap_err(), "Choose an output folder");
        let o = Options { out_dir: "  /x  ".to_owned(), ..Options::default() };
        assert_eq!(o.settings(ToneMap::Clip).unwrap().out_dir, PathBuf::from("/x"));
    }

    #[test]
    fn indices_round_trip_and_clamp() {
        for (i, f) in Fmt::ALL.iter().enumerate() {
            assert_eq!(Fmt::from_index(i as i32), *f);
            assert_eq!(f.index(), i as i32);
        }
        assert_eq!(Fmt::from_index(-1), Fmt::Jpeg);
        assert_eq!(Fmt::from_index(99), Fmt::Jpeg);
        for c in [OnConflict::Skip, OnConflict::Rename, OnConflict::Overwrite] {
            assert_eq!(conflict_from_index(conflict_index(c)), c);
        }
        assert_eq!(size_labels()[0], "Full");
        assert_eq!(size_labels()[1], "4096 px");
        assert!(!Options { format: Fmt::Webp, webp_lossless: true, ..Options::default() }.shows_quality());
        assert!(Options::default().shows_quality());
    }

    #[test]
    fn preview_names_follow_the_template_and_batch_position() {
        let items = vec![item(1, "/photos/IMG_0001.cr3"), item(2, "/photos/IMG_0002.cr3"), item(3, "/photos/IMG_0003.cr3"), item(4, "/photos/IMG_0004.cr3")];
        let o = Options { template: "{name}_{index:04}".to_owned(), ..Options::default() };
        // No folder chosen yet: the names are still shown.
        assert_eq!(o.preview_names(&items, ToneMap::Clip, 3).unwrap(), ["IMG_0001_0001.jpg", "IMG_0002_0002.jpg", "IMG_0003_0003.jpg"]);
        let png = Options { format: Fmt::Png16, ..with_dir() };
        assert_eq!(png.preview_names(&items[..1], ToneMap::Clip, 3).unwrap(), ["IMG_0001.png"]);
        assert!(with_dir().preview_names(&[], ToneMap::Clip, 3).unwrap_err().contains("nothing to export"));
        let bad = Options { template: "{nope}".to_owned(), ..with_dir() };
        assert!(bad.preview_names(&items, ToneMap::Clip, 3).is_err());
    }

    #[test]
    fn writing_next_to_a_source_is_flagged() {
        let items = vec![item(1, "/photos/a.cr3")];
        assert!(Options { out_dir: "/photos".to_owned(), ..Options::default() }.writes_next_to_sources(&items));
        assert!(!with_dir().writes_next_to_sources(&items));
        assert!(!Options::default().writes_next_to_sources(&items));
    }

    #[test]
    fn scopes_pick_their_ids() {
        let (a, b, c) = (ImageId(1), ImageId(2), ImageId(3));
        assert_eq!(pick_ids(Scope::Image, Some(b), &[a, b], &[a, b, c]), [b]);
        assert!(pick_ids(Scope::Image, None, &[a], &[a]).is_empty());
        assert_eq!(pick_ids(Scope::Selection, Some(b), &[a, b], &[a, b, c]), [a, b]);
        assert_eq!(pick_ids(Scope::Collection, Some(b), &[a, b], &[a, b, c]), [a, b, c]);
        assert_eq!(Scope::from_index(Scope::Collection.index()), Scope::Collection);
    }

    fn report() -> ExportReport {
        let (a, b, c, d) = (ImageId(1), ImageId(2), ImageId(3), ImageId(4));
        ExportReport {
            items: vec![
                (a, ItemStatus::Written { path: PathBuf::from("/out/a.jpg"), width: 10, height: 10 }),
                (b, ItemStatus::SkippedExisting(PathBuf::from("/out/b.jpg"))),
                (c, ItemStatus::Failed("decoding failed".to_owned())),
                (d, ItemStatus::Cancelled),
            ],
            warnings: Vec::new(),
        }
    }

    #[test]
    fn report_text_counts_and_failures() {
        let r = report();
        assert_eq!(counts(&r), (1, 1, 0, 1, 1));
        assert_eq!(summarize(&r), "Export finished: 1 written, 1 skipped, 0 excluded, 1 failed, 1 cancelled");
        let rows = report_rows(&r);
        assert_eq!(rows.first().unwrap(), &("Written".to_owned(), 1));
        assert_eq!(rows.len(), 5, "no merged row without merged images");
        let items = vec![item(1, "/p/a.cr3"), item(2, "/p/b.cr3"), item(3, "/p/c.cr3"), item(4, "/p/d.cr3")];
        assert_eq!(failed_lines(&r, &items), ["c.cr3: decoding failed"]);
        let retry: Vec<_> = r.retry_items(&items).iter().map(|i| i.id).collect();
        assert_eq!(retry, [ImageId(3), ImageId(4)], "failed and cancelled are retried");
    }

    #[test]
    fn elide_keeps_both_ends() {
        assert_eq!(elide_middle("short", 20), "short");
        let long = "/mnt/very/long/path/to/some/export/folder";
        let e = elide_middle(long, 20);
        assert_eq!(e.chars().count(), 20);
        assert!(e.starts_with("/mnt") && e.ends_with("folder") && e.contains('\u{2026}'), "{e}");
    }

    #[test]
    fn progress_text_only_while_running() {
        assert_eq!(progress_text(&Progress::default()), "");
        let p = Progress { running: true, done: 3, total: 10, current: "a.cr3".to_owned(), cancelling: false };
        assert_eq!(progress_text(&p), "Exporting 3 / 10 · a.cr3");
        assert_eq!(progress_text(&Progress { current: String::new(), ..p.clone() }), "Exporting 3 / 10");
        assert_eq!(progress_text(&Progress { cancelling: true, ..p }), "Stopping export…");
    }
}
