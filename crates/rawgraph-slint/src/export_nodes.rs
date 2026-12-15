//! Export nodes in the Slint app: the destination card of the Controls column (folder, file name;
//! metadata is edited on the Metadata node; the other settings are the generic parameter rows, so every
//! edit is an ordinary undoable graph edit) and File > Run Export nodes.
//!
//! The run happens on a worker thread (`rawgraph_batch::export_node`) with progress and cancel; the UI
//! thread only drains messages from a timer. The plan the worker gets is a snapshot taken when
//! Run is clicked. Pure rules (the list, the problems, the scope, the report text) are at the top and
//! tested; the Slint wiring is below.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use rawgraph_batch::{export_node, ExportItem, ExportProgress, ExportReport, ItemStatus};
use rawgraph_core::{export_spec, CaptureInfo, Catalog, ExportFileFormat, ExportSize, ExportSpec, ExportText, Graph, ImageId, NodeData, NodeId, NodeKind, OutputSpace};
use rawgraph_engine::CancelToken;
use rawgraph_scopes::DisplayTransform;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::app::App;
use crate::{Ctx, ExportNodesState, ExportRow, MainWindow, Shared};

// ------------------------------------------------------------------------------ pure rules

/// Why a combination of the Export node cannot work, if it cannot.
pub fn conflict(format: ExportFileFormat, space: OutputSpace) -> Option<&'static str> {
    (format == ExportFileFormat::Avif && space == OutputSpace::AdobeRgb).then_some("AVIF cannot carry Adobe RGB (1998): choose another colour space or another format")
}

/// Whether the quality setting applies to `format`.
pub fn quality_applies(format: ExportFileFormat) -> bool {
    matches!(format, ExportFileFormat::Jpeg | ExportFileFormat::Avif | ExportFileFormat::Webp | ExportFileFormat::Heic)
}

/// Whether the colour space (and the embedded profile) apply: not for EXR (linear ACEScg) and not for
/// raw values (no colour conversion).
pub fn colour_space_applies(format: ExportFileFormat, raw_values: bool) -> bool {
    format != ExportFileFormat::Exr && !(raw_values && format.has_raw_values())
}

pub const EXR_SPACE_NOTE: &str = "EXR files are linear ACEScg: the colour space and the profile do not apply.";
pub const RAW_VALUES_NOTE: &str = "Raw values: the stored values are written without display transform, colour conversion, profile or metadata.";
pub const NAME_TEMPLATE_HELP: &str = "{name} source name, {index} / {index:04} position, {id} image id, {keywords} last level of each keyword joined with -";

/// Whether parameter `name` of an Export node is left out of the generic rows in the node's current
/// state (`choice(other)` reads another Choice parameter; toggles read as 0 / 1). Used by
/// `controls::hidden`. The rows are listed in Controls order in `EXPORT_PARAMS`: Format, Bit depth
/// (only the current format's, none for JPEG / WebP / HEIC / XMP), Raw values (PNG, TIFF, EXR),
/// Quality, WebP lossless, Size, the size value rows, Allow enlarging (every size but Original),
/// Colour space, Embed profile, If the file exists. The size choice (`EXPORT_SIZES`): 0 Original,
/// 1 Long edge, 2 Percent, 3 Short edge, 4 Width, 5 Height, 6 Fit inside (Max width + Max height),
/// 7 Megapixels.
pub fn param_hidden(name: &str, choice: &dyn Fn(&str) -> usize) -> bool {
    let format = ExportFileFormat::from_index(choice("format"));
    let raw = format.has_raw_values() && choice("raw_values") != 0;
    let size = choice("size");
    let depth_of = |f: ExportFileFormat| f.depth_param().map(|(n, _)| n);
    match name {
        "png_depth" | "tiff_depth" | "avif_depth" | "exr_depth" => depth_of(format) != Some(name),
        "raw_values" => !format.has_raw_values(),
        "quality" => !quality_applies(format),
        "webp_lossless" => format != ExportFileFormat::Webp,
        "long_edge" => size != 1,
        "percent" => size != 2,
        "short_edge" => size != 3,
        "width" => size != 4,
        "height" => size != 5,
        "fit_width" | "fit_height" => size != 6,
        "megapixels" => size != 7,
        "enlarge" => size == 0,
        "color_space" | "profile" => !colour_space_applies(format, raw),
        _ => false,
    }
}

/// The size rule as the node summary and the codec line show it: `2048 px long`, `short 1080 px`,
/// `W 3000 px`, `H 2000 px`, `fit 3840 × 2160`, `12 MP`, `50 %`; `None` for the original size
/// (and 100 %).
pub fn size_label(size: ExportSize) -> Option<String> {
    use crate::controls::format_value_for as f;
    match size {
        ExportSize::Original => None,
        ExportSize::LongEdge(n) => Some(format!("{n} px long")),
        ExportSize::ShortEdge(n) => Some(format!("short {n} px")),
        ExportSize::Width(n) => Some(format!("W {n} px")),
        ExportSize::Height(n) => Some(format!("H {n} px")),
        ExportSize::Fit { width, height } => Some(format!("fit {width} \u{d7} {height}")),
        ExportSize::Megapixels(mp) => Some(format!("{} MP", f(mp, "MP"))),
        ExportSize::Percent(p) if (p - 100.0).abs() < 1e-3 => None,
        ExportSize::Percent(p) => Some(format!("{} %", f(p, "%"))),
    }
}

/// `Output: 6000 × 4000 px (24 MP)` for a picture of `full` size, or `None` while that is unknown.
pub fn output_line(full: Option<(u32, u32)>, size: ExportSize, enlarge: bool) -> Option<String> {
    let (w, h) = full.filter(|(w, h)| *w > 0 && *h > 0)?;
    let (ow, oh) = rawgraph_batch::target_dims(w, h, size, enlarge);
    let mp = ow as f64 * oh as f64 / 1e6;
    let mp = if mp >= 10.0 { format!("{mp:.0}") } else { crate::controls::format_value(((mp * 10.0).round() / 10.0) as f32) };
    Some(format!("Output: {ow} \u{d7} {oh} px ({mp} MP)"))
}

/// Why an Export node cannot run, if it cannot (including the checks of the list).
pub fn problem(spec: &ExportSpec, has_input: bool) -> Option<String> {
    if spec.text.out_dir.trim().is_empty() {
        Some("The Export node has no output folder".to_owned())
    } else if !has_input {
        Some("The Export node has no input connected".to_owned())
    } else if spec.format == ExportFileFormat::Xmp {
        Some("XMP sidecars are not yet exported from the Slint app".to_owned())
    } else {
        conflict(spec.format, spec.space).map(str::to_owned)
    }
}

/// One Export node as the Run Export nodes list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub node: NodeId,
    pub label: String,
    pub problem: Option<String>,
    pub checked: bool,
}

/// Every Export node of the graph, in graph order, with a short description.
/// Nodes that cannot run start unchecked.
pub fn entries(g: &Graph, image: ImageId) -> Vec<Entry> {
    g.nodes()
        .filter(|n| n.kind == NodeKind::Export)
        .enumerate()
        .map(|(i, n)| {
            let spec = export_spec(n, image);
            let dir = if spec.text.out_dir.trim().is_empty() { "no folder".to_owned() } else { crate::source_controls::folder_name(&spec.text.out_dir) };
            let problem = problem(&spec, g.input_of(n.id, 0).is_some());
            Entry { node: n.id, label: format!("Export {} \u{2014} {}, {}", i + 1, spec.format_label(), dir), checked: problem.is_none(), problem }
        })
        .collect()
}

/// Which images of a node's collection a run writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Selected,
    Filtered,
    All,
}

impl Scope {
    pub fn from_index(i: i32) -> Scope {
        match i {
            0 => Scope::Selected,
            2 => Scope::All,
            _ => Scope::Filtered,
        }
    }
}

/// The images a node export writes: the node's collection `members` limited to the selected image,
/// to the gallery's filtered list (in its order), or all of it (in the collection's order).
pub fn selection(members: &[ImageId], scope: Scope, selected: Option<ImageId>, visible: &[ImageId]) -> Vec<ImageId> {
    let set: HashSet<ImageId> = members.iter().copied().collect();
    match scope {
        Scope::Selected => selected.filter(|id| set.contains(id)).into_iter().collect(),
        Scope::Filtered => visible.iter().copied().filter(|id| set.contains(id)).collect(),
        Scope::All => members.to_vec(),
    }
}

/// Replaces one text field of the Export node's text (0 folder, 1 file name). Artist, copyright and
/// description live on the Metadata node.
pub fn with_field(mut t: ExportText, field: i32, value: &str) -> ExportText {
    match field {
        0 => t.out_dir = value.to_owned(),
        1 => t.name_template = value.to_owned(),
        _ => {}
    }
    t
}

fn field_label(field: i32) -> &'static str {
    ["Output folder", "File name"].get(field.max(0) as usize).copied().unwrap_or("Text")
}

/// Writes one text field of an Export node for `image` (every image in All mode). Refused text (too
/// long, control characters) leaves the node alone and says so.
pub fn set_text(g: &mut Graph, id: NodeId, image: ImageId, field: i32, value: &str) -> Result<(), String> {
    let Some(n) = g.node_mut(id).filter(|n| n.kind == NodeKind::Export) else { return Err("The node is not an Export node".to_owned()) };
    let text = with_field(export_spec(n, image).text, field, value);
    if n.set_data(image, Some(NodeData::Export(text))) {
        Ok(())
    } else {
        Err(format!("{} was refused: at most 1024 characters, no control characters", field_label(field)))
    }
}

/// The lines the report shows for one node: a summary, then the failures (at most `MAX_FAILURES`).
pub fn report_lines(label: &str, r: &ExportReport, names: &HashMap<ImageId, PathBuf>) -> Vec<String> {
    const MAX_FAILURES: usize = 20;
    let mut parts = vec![format!("{} written", r.written())];
    for (n, what) in [(r.skipped(), "skipped (file exists)"), (r.failed(), "failed"), (r.cancelled(), "cancelled"), (r.excluded(), "not in the collection"), (r.merged(), "merged")] {
        if n > 0 {
            parts.push(format!("{n} {what}"));
        }
    }
    let mut out = vec![format!("{label}: {}", parts.join(", "))];
    let name = |id: &ImageId| names.get(id).and_then(|p| p.file_name()).map_or_else(|| format!("image {}", id.0), |f| f.to_string_lossy().into_owned());
    let failures: Vec<String> = r.items.iter().filter_map(|(id, s)| if let ItemStatus::Failed(e) = s { Some(format!("    {}: {e}", name(id))) } else { None }).collect();
    let more = failures.len().saturating_sub(MAX_FAILURES);
    out.extend(failures.into_iter().take(MAX_FAILURES));
    if more > 0 {
        out.push(format!("    \u{2026} and {more} more failed"));
    }
    if !r.warnings.is_empty() {
        out.push(format!("    {} warning{}: {}", r.warnings.len(), if r.warnings.len() == 1 { "" } else { "s" }, r.warnings[0].1));
    }
    out
}

// ------------------------------------------------------------------------------ HEIC encoder check

/// Result of the last HEIC encoder probe (a trial encode on a worker thread, so the Controls never
/// stall): `None` while the first one runs. A success stays; a failure is probed again in the
/// background once it is 30 seconds old (the extensions can be installed while RawGraph runs) and
/// with "Check HEIC again".
struct HeicProbe {
    result: Option<Result<(), String>>,
    checked: Option<std::time::Instant>,
    probing: bool,
}

static HEIC: std::sync::Mutex<HeicProbe> = std::sync::Mutex::new(HeicProbe { result: None, checked: None, probing: false });

/// Seconds after which a failed probe is repeated by itself.
const HEIC_RECHECK_SECS: u64 = 30;

fn start_heic_probe(s: &mut HeicProbe) {
    if s.probing {
        return;
    }
    s.probing = true;
    let spawned = std::thread::Builder::new().name("rawgraph-heic-probe".into()).spawn(|| {
        let result = rawgraph_io::heic_available();
        let mut s = HEIC.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        s.result = Some(result);
        s.checked = Some(std::time::Instant::now());
        s.probing = false;
    });
    if spawned.is_err() {
        s.probing = false;
    }
}

/// Whether this computer can write HEIC (`None`: the check is still running).
pub fn heic_status() -> Option<Result<(), String>> {
    let mut s = HEIC.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let stale = matches!(s.result, Some(Err(_))) && s.checked.is_none_or(|t| t.elapsed().as_secs() > HEIC_RECHECK_SECS);
    if s.result.is_none() || stale {
        start_heic_probe(&mut s);
    }
    s.result.clone()
}

/// "Check HEIC again": probes the encoder now.
pub fn heic_recheck() {
    let mut s = HEIC.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    start_heic_probe(&mut s);
}

/// The HEIC line of the Export card for `format` and the probe result: (text, is a warning, shows
/// "Check HEIC again"). Nothing for other formats or a working encoder.
pub fn heic_line(format: ExportFileFormat, status: Option<&Result<(), String>>) -> Option<(String, bool, bool)> {
    if format != ExportFileFormat::Heic {
        return None;
    }
    match status {
        None => Some(("Checking whether this computer can write HEIC\u{2026}".to_owned(), false, false)),
        Some(Ok(())) => None,
        Some(Err(why)) => Some((why.clone(), true, true)),
    }
}

// ------------------------------------------------------------------------------ the worker

/// Everything the worker needs, a snapshot taken when Run is clicked.
struct Plan {
    graph: Graph,
    catalog: Vec<ExportItem>,
    captures: HashMap<ImageId, CaptureInfo>,
    display: DisplayTransform,
    nodes: Vec<(NodeId, String)>,
    scope: Scope,
    selected: Option<ImageId>,
    visible: Vec<ImageId>,
}

enum Msg {
    Progress { node: usize, done: usize, total: usize },
    Node { node: usize, lines: Vec<String>, failed: bool },
    Finished,
}

fn work(plan: Plan, cancel: CancelToken, stop: Arc<AtomicBool>, tx: Sender<Msg>) {
    let ids: Vec<ImageId> = plan.catalog.iter().map(|i| i.id).collect();
    let names: HashMap<ImageId, PathBuf> = plan.catalog.iter().map(|i| (i.id, i.source.clone())).collect();
    let capture = |id: ImageId| plan.captures.get(&id).cloned();
    for (k, (node, label)) in plan.nodes.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            let _ = tx.send(Msg::Node { node: k, lines: vec![format!("{label}: cancelled")], failed: false });
            continue;
        }
        let members = {
            let catalog = Catalog { images: &ids, capture: &capture, memo: None };
            plan.graph.members(*node, 0, &catalog)
        };
        let chosen = selection(&members, plan.scope, plan.selected, &plan.visible);
        if chosen.is_empty() {
            let _ = tx.send(Msg::Node { node: k, lines: vec![format!("{label}: no images in the chosen scope")], failed: false });
            continue;
        }
        let result = export_node(&plan.graph, *node, &plan.catalog, &chosen, plan.display, &cancel, &mut |p: &ExportProgress| {
            let _ = tx.send(Msg::Progress { node: k, done: p.done, total: p.total });
        });
        let msg = match result {
            Ok(r) => Msg::Node { node: k, lines: report_lines(label, &r, &names), failed: r.failed() > 0 },
            Err(e) => Msg::Node { node: k, lines: vec![format!("{label}: {e}")], failed: true },
        };
        let _ = tx.send(msg);
    }
    let _ = tx.send(Msg::Finished);
}

/// Overall progress 0..1: finished nodes plus the share of the running one.
pub fn overall(node: usize, nodes: usize, done: usize, total: usize) -> f32 {
    if nodes == 0 {
        return 0.0;
    }
    let part = if total == 0 { 0.0 } else { done as f32 / total as f32 };
    ((node as f32 + part) / nodes as f32).clamp(0.0, 1.0)
}

// ------------------------------------------------------------------------------ the dialog state

struct Run {
    rx: Receiver<Msg>,
    cancel: CancelToken,
    stop: Arc<AtomicBool>,
    nodes: usize,
    lines: Vec<String>,
    failed: bool,
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    scope: i32,
    phase: i32,
    status: String,
    progress: f32,
    lines: Vec<String>,
    run: Option<Run>,
    timer: Option<slint::Timer>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State { scope: 1, ..State::default() });
    /// The image provider, for the full size of the selected image (the live Output line of the card).
    static PROVIDER: RefCell<Option<Arc<crate::provider::Provider>>> = const { RefCell::new(None) };
}

fn push_card(ui: &MainWindow, app: &App) {
    let s = ui.global::<ExportNodesState>();
    let sel = app.graph().zip(app.node).zip(app.image).and_then(|((g, id), image)| Some((g, g.node(id)?, id, image))).filter(|(_, n, _, _)| n.kind == NodeKind::Export && n.group().is_none());
    let Some((g, n, id, image)) = sel else {
        s.set_card_shown(false);
        return;
    };
    let spec = export_spec(n, image);
    let blocker = problem(&spec, g.input_of(id, 0).is_some());
    let (note, warn) = match (conflict(spec.format, spec.space), colour_space_applies(spec.format, spec.raw_values)) {
        (Some(c), _) => (c.to_owned(), true),
        (None, false) if spec.raw_values => (RAW_VALUES_NOTE.to_owned(), false),
        (None, false) if spec.format == ExportFileFormat::Exr => (EXR_SPACE_NOTE.to_owned(), false),
        _ => (String::new(), false),
    };
    s.set_card_folder(spec.text.out_dir.clone().into());
    s.set_card_template(spec.text.name_template.clone().into());
    s.set_card_help(NAME_TEMPLATE_HELP.into());
    s.set_card_note(note.into());
    s.set_card_note_warn(warn);
    s.set_card_blocker(blocker.unwrap_or_default().into());
    // Output size of the selected image (needs its decoded full size; silent while unknown).
    let full = PROVIDER.with(|p| p.borrow().as_ref().and_then(|p| rawgraph_engine::ImageProvider::full_size(&**p, image)));
    s.set_card_output(output_line(full, spec.size, spec.enlarge).unwrap_or_default().into());
    push_heic(ui, spec.format);
    s.set_card_shown(true);
}

/// The HEIC line of the card; while the encoder check runs, looks again shortly.
fn push_heic(ui: &MainWindow, format: ExportFileFormat) {
    let s = ui.global::<ExportNodesState>();
    // The probe (a trial encode) only runs once a node is set to HEIC.
    let status = if format == ExportFileFormat::Heic { heic_status() } else { Some(Ok(())) };
    let (text, warn, recheck) = heic_line(format, status.as_ref()).unwrap_or_default();
    s.set_card_heic(text.into());
    s.set_card_heic_warn(warn);
    s.set_card_heic_recheck(recheck);
    let probing = HEIC.lock().map(|h| h.probing).unwrap_or(false);
    s.set_card_heic_format(format == ExportFileFormat::Heic);
    if format == ExportFileFormat::Heic && (status.is_none() || probing) && !HEIC_POLL.swap(true, Ordering::Relaxed) {
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(300), move || {
            HEIC_POLL.store(false, Ordering::Relaxed);
            if let Some(ui) = weak.upgrade() {
                // Only while the card still shows a HEIC node.
                if ui.global::<ExportNodesState>().get_card_shown() && ui.global::<ExportNodesState>().get_card_heic_format() {
                    push_heic(&ui, ExportFileFormat::Heic);
                }
            }
        });
    }
}

/// A re-poll of the HEIC line is scheduled (one at a time).
static HEIC_POLL: AtomicBool = AtomicBool::new(false);

/// Pushes the destination card of the selected Export node (called from `source_controls::refresh`).
pub fn refresh(ui: &MainWindow, app: &App) {
    push_card(ui, app);
}

fn push_dialog(ui: &MainWindow) {
    let s = ui.global::<ExportNodesState>();
    ST.with(|st| {
        let st = st.borrow();
        let rows: Vec<ExportRow> = st.entries.iter().map(|e| ExportRow { label: e.label.clone().into(), problem: e.problem.clone().unwrap_or_default().into(), checked: e.checked }).collect();
        let current = s.get_entries();
        if current.row_count() == rows.len() {
            for (i, r) in rows.into_iter().enumerate() {
                if current.row_data(i).as_ref() != Some(&r) {
                    current.set_row_data(i, r);
                }
            }
        } else {
            s.set_entries(ModelRc::new(VecModel::from(rows)));
        }
        s.set_scope(st.scope);
        s.set_phase(st.phase);
        s.set_status(st.status.clone().into());
        s.set_progress(st.progress);
        s.set_can_start(st.run.is_none() && st.entries.iter().any(|e| e.checked && e.problem.is_none()));
        s.set_report(ModelRc::new(VecModel::from(st.lines.iter().map(|l| SharedString::from(l.as_str())).collect::<Vec<_>>())));
    });
}

/// Opens the dialog; `only` pre-checks just that node ("Run this node" of the Controls).
pub fn open(ui: &MainWindow, ctx: &Shared, only: Option<NodeId>) {
    let running = ST.with(|st| st.borrow().run.is_some());
    if !running {
        let Ok(c) = ctx.try_borrow() else { return };
        let list = c.app.graph().map(|g| entries(g, c.app.image.unwrap_or(ImageId(0)))).unwrap_or_default();
        ST.with(|st| {
            let mut st = st.borrow_mut();
            st.entries = list
                .into_iter()
                .map(|mut e| {
                    if let Some(n) = only {
                        e.checked = e.node == n && e.problem.is_none();
                    }
                    e
                })
                .collect();
            st.phase = 0;
            st.progress = 0.0;
            st.status.clear();
            st.lines.clear();
        });
    }
    push_dialog(ui);
    ui.global::<ExportNodesState>().set_open(true);
}

fn start(ui: &MainWindow, ctx: &Shared) {
    if let Some(why) = crate::rename::running_reason() {
        return ui.set_status(why.into());
    }
    let Ok(c) = ctx.try_borrow() else { return };
    let (Some(p), Some(graph)) = (c.app.project.as_ref(), c.app.graph()) else { return };
    let (nodes, scope) = ST.with(|st| {
        let st = st.borrow();
        (st.entries.iter().filter(|e| e.checked && e.problem.is_none()).map(|e| (e.node, e.label.clone())).collect::<Vec<_>>(), Scope::from_index(st.scope))
    });
    if nodes.is_empty() || ST.with(|st| st.borrow().run.is_some()) {
        return;
    }
    let plan = Plan {
        graph: graph.clone(),
        catalog: p.images().iter().map(|e| ExportItem { id: e.id, source: e.path.clone(), keywords: e.keywords.clone() }).collect(),
        captures: p.images().iter().map(|e| (e.id, e.lookup_capture())).collect(),
        display: DisplayTransform { exposure_ev: 0.0, tone_map: crate::render::tone() },
        nodes,
        scope,
        selected: c.app.image,
        visible: c.app.visible(),
    };
    drop(c);
    let (tx, rx) = channel();
    let (cancel, stop) = (CancelToken::new(), Arc::new(AtomicBool::new(false)));
    let n = plan.nodes.len();
    let spawned = std::thread::Builder::new().name("rawgraph-export-nodes".into()).spawn({
        let (cancel, stop) = (cancel.clone(), stop.clone());
        move || work(plan, cancel, stop, tx)
    });
    if spawned.is_err() {
        ST.with(|st| st.borrow_mut().status = "The export could not be started (no thread)".to_owned());
        push_dialog(ui);
        return;
    }
    ST.with(|st| {
        let mut st = st.borrow_mut();
        st.run = Some(Run { rx, cancel, stop, nodes: n, lines: Vec::new(), failed: false });
        st.phase = 1;
        st.progress = 0.0;
        st.lines.clear();
        st.status = format!("Exporting through {n} node{}\u{2026}", if n == 1 { "" } else { "s" });
        let timer = slint::Timer::default();
        let weak = ui.as_weak();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(120), move || {
            if let Some(ui) = weak.upgrade() {
                tick(&ui);
            }
        });
        st.timer = Some(timer);
    });
    push_dialog(ui);
}

/// Drains the worker's messages; the report appears when it finishes.
fn tick(ui: &MainWindow) {
    let mut finished = false;
    ST.with(|st| {
        let mut st = st.borrow_mut();
        let mut progress = None;
        let mut status = None;
        let mut new_lines: Vec<String> = Vec::new();
        let mut failed = false;
        let mut nodes = 0;
        if let Some(run) = st.run.as_ref() {
            nodes = run.nodes;
            loop {
                match run.rx.try_recv() {
                    Ok(Msg::Progress { node, done, total }) => {
                        progress = Some(overall(node, run.nodes, done, total));
                        status = Some(format!("Node {} of {}: {done} of {total} images", node + 1, run.nodes));
                    }
                    Ok(Msg::Node { node, lines, failed: f }) => {
                        progress = Some(overall(node + 1, run.nodes, 0, 0));
                        new_lines.extend(lines);
                        failed |= f;
                    }
                    Ok(Msg::Finished) | Err(TryRecvError::Disconnected) => {
                        finished = true;
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
        }
        if let Some(run) = st.run.as_mut() {
            run.lines.extend(new_lines);
            run.failed |= failed;
        }
        if let Some(p) = progress {
            st.progress = p;
        }
        if let Some(s) = status {
            st.status = s;
        }
        if finished {
            let (lines, failed) = st.run.take().map(|r| (r.lines, r.failed)).unwrap_or_default();
            st.status = if failed { "Finished with failures".to_owned() } else { format!("Finished ({nodes} node{})", if nodes == 1 { "" } else { "s" }) };
            st.lines = lines;
            st.phase = 2;
            st.progress = 1.0;
            st.timer = None;
        }
    });
    push_dialog(ui);
    if finished {
        // The report comes back even when the window was hidden meanwhile.
        ui.global::<ExportNodesState>().set_open(true);
        let text = ST.with(|st| st.borrow().status.clone());
        ui.set_status(format!("Export nodes: {text}").into());
    }
}

pub fn wire(ui: &MainWindow, ctx: &Shared) {
    if let Ok(c) = ctx.try_borrow() {
        PROVIDER.with(|p| *p.borrow_mut() = Some(c.provider.clone()));
    }
    let s = ui.global::<ExportNodesState>();

    // Controls card: text fields (one undoable graph edit per commit).
    s.on_card_commit({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |field, text| {
            let (Some(ui), Ok(mut guard)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            edit_text(&ui, &mut guard, field, &text);
        }
    });
    s.on_card_pick_folder({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            // The dialog is modal: it runs before the project is borrowed.
            let Some(dir) = rfd::FileDialog::new().set_title("Choose the export folder").pick_folder() else { return };
            let (Some(ui), Ok(mut guard)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            edit_text(&ui, &mut guard, 0, &dir.to_string_lossy());
        }
    });
    s.set_file_manager(crate::open_path::file_manager_name(std::env::consts::OS).into());
    s.on_card_open_folder({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let dir = PathBuf::from(ui.global::<ExportNodesState>().get_card_folder().as_str());
            let result = crate::open_path::open_folder(&dir);
            if let Some(msg) = crate::open_path::open_message(&dir, &result) {
                ui.set_status(msg.into());
            }
        }
    });
    s.on_card_run({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let node = ctx.try_borrow().ok().and_then(|c| c.app.node);
            open(&ui, &ctx, node);
        }
    });
    s.on_card_heic_check({
        let weak = ui.as_weak();
        move || {
            heic_recheck();
            if let Some(ui) = weak.upgrade() {
                push_heic(&ui, ExportFileFormat::Heic);
            }
        }
    });

    // Run Export nodes dialog.
    s.on_toggled({
        let weak = ui.as_weak();
        move |i, on| {
            ST.with(|st| {
                if let Some(e) = st.borrow_mut().entries.get_mut(i.max(0) as usize).filter(|e| e.problem.is_none()) {
                    e.checked = on;
                }
            });
            if let Some(ui) = weak.upgrade() {
                push_dialog(&ui);
            }
        }
    });
    s.on_scope_picked({
        let weak = ui.as_weak();
        move |i| {
            ST.with(|st| st.borrow_mut().scope = i.clamp(0, 2));
            if let Some(ui) = weak.upgrade() {
                push_dialog(&ui);
            }
        }
    });
    s.on_start({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            if let Some(ui) = weak.upgrade() {
                start(&ui, &ctx);
            }
        }
    });
    s.on_cancel(|| {
        ST.with(|st| {
            if let Some(run) = st.borrow().run.as_ref() {
                run.stop.store(true, Ordering::Relaxed);
                run.cancel.cancel();
            }
        });
    });
    s.on_close({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<ExportNodesState>().set_open(false);
            }
        }
    });
}

fn edit_text(ui: &MainWindow, c: &mut Ctx, field: i32, text: &str) {
    let (Some(id), Some(image)) = (c.app.node, c.app.image) else {
        return crate::graph_glue::say(ui, c, "No image selected".to_owned());
    };
    let Some(p) = c.app.project.as_mut() else { return };
    match set_text(&mut p.graph, id, image, field, text) {
        Ok(()) => {
            c.app.touch();
            crate::graph_glue::graph_edited(ui, c);
        }
        Err(e) => {
            crate::graph_glue::say(ui, c, e);
            crate::refresh_params(ui, &c.app);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMG: ImageId = ImageId(1);

    #[test]
    fn the_heic_line_names_the_reason_and_offers_a_new_check_only_after_a_failure() {
        assert_eq!(heic_line(ExportFileFormat::Jpeg, None), None);
        assert_eq!(heic_line(ExportFileFormat::Jpeg, Some(&Err("x".into()))), None, "only for HEIC");
        assert_eq!(heic_line(ExportFileFormat::Heic, Some(&Ok(()))), None, "a working encoder needs no line");
        let (text, warn, recheck) = heic_line(ExportFileFormat::Heic, None).unwrap();
        assert!(text.starts_with("Checking") && !warn && !recheck);
        let why = rawgraph_io::HEIC_MISSING_MESSAGE.to_owned();
        assert_eq!(heic_line(ExportFileFormat::Heic, Some(&Err(why.clone()))), Some((why, true, true)));
    }

    fn export_graph() -> (Graph, NodeId, NodeId) {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let a = g.add_node(NodeKind::Export, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Export, [0.0, 0.0]);
        g.connect(src, a, 0).unwrap();
        (g, a, b)
    }

    #[test]
    fn list_has_every_export_node_and_unchecks_the_ones_that_cannot_run() {
        let (mut g, a, b) = export_graph();
        let list = entries(&g, IMG);
        assert_eq!(list.iter().map(|e| e.node).collect::<Vec<_>>(), [a, b]);
        assert_eq!(list[0].problem.as_deref(), Some("The Export node has no output folder"));
        assert!(!list[0].checked && !list[1].checked);
        set_text(&mut g, a, IMG, 0, "D:\\Out\\Web").unwrap();
        let list = entries(&g, IMG);
        assert!(list[0].problem.is_none() && list[0].checked, "folder set and connected");
        assert_eq!(list[0].label, "Export 1 \u{2014} JPEG, Web");
        // Folder set but no input.
        set_text(&mut g, b, IMG, 0, "/out").unwrap();
        assert_eq!(entries(&g, IMG)[1].problem.as_deref(), Some("The Export node has no input connected"));
    }

    #[test]
    fn problems_name_the_conflicts() {
        let mut spec = ExportSpec::default();
        spec.text.out_dir = "/x".to_owned();
        assert_eq!(problem(&spec, true), None);
        spec.format = ExportFileFormat::Avif;
        spec.space = OutputSpace::AdobeRgb;
        assert!(problem(&spec, true).unwrap().starts_with("AVIF cannot carry"));
        spec.format = ExportFileFormat::Xmp;
        assert!(problem(&spec, true).unwrap().starts_with("XMP"));
        spec.text.out_dir = "  ".to_owned();
        assert!(problem(&spec, true).unwrap().contains("no output folder"));
    }

    #[test]
    fn rows_follow_the_format_and_size() {
        let at = |pairs: &'static [(&'static str, usize)]| move |n: &str| pairs.iter().find(|(k, _)| *k == n).map_or(0, |(_, v)| *v);
        let jpeg = at(&[]);
        assert!(!param_hidden("quality", &jpeg) && param_hidden("webp_lossless", &jpeg) && param_hidden("long_edge", &jpeg) && param_hidden("percent", &jpeg));
        let png_long = at(&[("format", 1), ("size", 1)]);
        assert!(param_hidden("quality", &png_long) && !param_hidden("long_edge", &png_long) && !param_hidden("color_space", &png_long));
        // Each size choice shows exactly its own rows; Allow enlarging shows for every choice but Original.
        let rows = ["long_edge", "percent", "short_edge", "width", "height", "fit_width", "fit_height", "megapixels"];
        let shown = |size: usize| -> Vec<&str> {
            let c = move |n: &str| if n == "size" { size } else { 0 };
            rows.iter().copied().chain(["enlarge"]).filter(|r| !param_hidden(r, &c)).collect()
        };
        assert!(shown(0).is_empty(), "Original: no size rows, no enlarging");
        assert_eq!(shown(1), ["long_edge", "enlarge"]);
        assert_eq!(shown(2), ["percent", "enlarge"]);
        assert_eq!(shown(3), ["short_edge", "enlarge"]);
        assert_eq!(shown(4), ["width", "enlarge"]);
        assert_eq!(shown(5), ["height", "enlarge"]);
        assert_eq!(shown(6), ["fit_width", "fit_height", "enlarge"]);
        assert_eq!(shown(7), ["megapixels", "enlarge"]);
    }

    /// The visible Export rows in Controls order for these choices (unset ones read as 0).
    fn visible(pairs: &[(&str, usize)]) -> Vec<&'static str> {
        let c = |n: &str| pairs.iter().find(|(k, _)| *k == n).map_or(0, |(_, v)| *v);
        NodeKind::Export.params().iter().map(|s| s.name).filter(|n| !param_hidden(n, &c)).collect()
    }

    #[test]
    fn each_format_shows_its_own_bit_depth_raw_values_and_quality_rows() {
        // Format index (graph 11): 0 JPEG, 1 PNG, 2 TIFF, 3 EXR, 4 AVIF, 5 WebP, 6 HEIC, 7 XMP.
        let base = ["format", "size", "collision"];
        let cases: [(usize, &[&str]); 8] = [
            (0, &["quality", "color_space", "profile"]),
            (1, &["png_depth", "raw_values", "color_space", "profile"]),
            (2, &["tiff_depth", "raw_values", "color_space", "profile"]),
            (3, &["exr_depth", "raw_values"]),
            (4, &["avif_depth", "quality", "color_space", "profile"]),
            (5, &["quality", "webp_lossless", "color_space", "profile"]),
            (6, &["quality", "color_space", "profile"]),
            (7, &["color_space", "profile"]),
        ];
        for (format, extra) in cases {
            let mut want: Vec<&str> = base.iter().chain(extra).copied().collect();
            let mut got = visible(&[("format", format)]);
            want.sort_unstable();
            got.sort_unstable();
            assert_eq!(got, want, "format {format}");
        }
        // Raw values hides the colour space and the profile (PNG, TIFF), not on formats without it.
        assert!(!visible(&[("format", 1), ("raw_values", 1)]).contains(&"color_space"));
        assert!(!visible(&[("format", 2), ("raw_values", 1)]).contains(&"profile"));
        assert!(visible(&[("format", 0), ("raw_values", 1)]).contains(&"color_space"), "JPEG has no raw values");
    }

    #[test]
    fn allow_enlarging_sits_right_after_the_size_rows_and_metadata_switches_are_gone() {
        let rows = visible(&[("format", 1), ("size", 6)]);
        assert_eq!(rows, ["format", "png_depth", "raw_values", "size", "fit_width", "fit_height", "enlarge", "color_space", "profile", "collision"]);
        let rows = visible(&[("format", 0), ("size", 1)]);
        assert_eq!(rows, ["format", "quality", "size", "long_edge", "enlarge", "color_space", "profile", "collision"]);
        for name in NodeKind::Export.params().iter().map(|s| s.name) {
            assert!(!name.starts_with("meta_"), "{name}: metadata is the Metadata Edit node's job");
        }
    }

    #[test]
    fn size_lines_name_every_variant() {
        assert_eq!(size_label(ExportSize::Original), None);
        assert_eq!(size_label(ExportSize::Percent(100.0)), None);
        assert_eq!(size_label(ExportSize::LongEdge(2048)).as_deref(), Some("2048 px long"));
        assert_eq!(size_label(ExportSize::ShortEdge(1080)).as_deref(), Some("short 1080 px"));
        assert_eq!(size_label(ExportSize::Width(3000)).as_deref(), Some("W 3000 px"));
        assert_eq!(size_label(ExportSize::Height(2000)).as_deref(), Some("H 2000 px"));
        assert_eq!(size_label(ExportSize::Fit { width: 3840, height: 2160 }).as_deref(), Some("fit 3840 \u{d7} 2160"));
        assert_eq!(size_label(ExportSize::Megapixels(12.0)).as_deref(), Some("12 MP"));
        assert_eq!(size_label(ExportSize::Percent(50.0)).as_deref(), Some("50 %"));
        assert_eq!(size_label(ExportSize::Percent(33.333)).as_deref(), Some("33.33 %"));
    }

    #[test]
    fn the_output_line_uses_the_batch_size_rule() {
        assert_eq!(output_line(Some((6000, 4000)), ExportSize::Original, false).as_deref(), Some("Output: 6000 \u{d7} 4000 px (24 MP)"));
        assert_eq!(output_line(Some((6000, 4000)), ExportSize::LongEdge(3000), false).as_deref(), Some("Output: 3000 \u{d7} 2000 px (6 MP)"));
        assert_eq!(output_line(Some((6000, 4000)), ExportSize::LongEdge(9000), false).as_deref(), Some("Output: 6000 \u{d7} 4000 px (24 MP)"), "never enlarged");
        assert_eq!(output_line(Some((6000, 4000)), ExportSize::LongEdge(9000), true).as_deref(), Some("Output: 9000 \u{d7} 6000 px (54 MP)"));
        assert_eq!(output_line(None, ExportSize::Original, false), None, "unknown size: no line");
        assert_eq!(output_line(Some((0, 0)), ExportSize::Original, false), None);
    }

    #[test]
    fn exr_and_webp_rows_follow_the_format() {
        let at = |pairs: &'static [(&'static str, usize)]| move |n: &str| pairs.iter().find(|(k, _)| *k == n).map_or(0, |(_, v)| *v);
        let exr = at(&[("format", 3), ("size", 2)]);
        assert!(param_hidden("color_space", &exr) && param_hidden("profile", &exr) && !param_hidden("percent", &exr));
        let webp = at(&[("format", 5)]);
        assert!(!param_hidden("webp_lossless", &webp) && !param_hidden("quality", &webp));
    }

    #[test]
    fn text_fields_are_written_per_field_and_refused_when_invalid() {
        let (mut g, a, _) = export_graph();
        set_text(&mut g, a, IMG, 1, "{index:04}_{name}").unwrap();
        set_text(&mut g, a, IMG, 0, "/out").unwrap();
        let t = export_spec(g.node(a).unwrap(), IMG).text;
        assert_eq!((t.name_template.as_str(), t.out_dir.as_str()), ("{index:04}_{name}", "/out"));
        assert!(set_text(&mut g, a, IMG, 1, &"x".repeat(2000)).is_err());
        assert_eq!(export_spec(g.node(a).unwrap(), IMG).text.name_template, "{index:04}_{name}");
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        assert!(set_text(&mut g, src, IMG, 0, "x").is_err());
    }

    #[test]
    fn the_card_has_only_folder_and_file_name_and_metadata_text_is_left_alone() {
        let before = ExportText { name_template: "{name}".to_owned(), out_dir: "/keep".to_owned(), ..ExportText::default() };
        for field in [2, 3, 4, 99, -1] {
            let after = with_field(before.clone(), field, "x");
            assert_eq!((after.name_template.as_str(), after.out_dir.as_str()), ("{name}", "/keep"), "field {field} is no longer an Export field");
        }
        assert_eq!(with_field(before.clone(), 0, "/o").out_dir, "/o");
        assert_eq!(with_field(before.clone(), 1, "{index}").name_template, "{index}");
        assert_eq!(field_label(0), "Output folder");
        assert_eq!(field_label(1), "File name");
        assert_eq!(field_label(2), "Text");
        // The destination card pushes no metadata state: the globals have no artist / copyright rows.
        let slint = include_str!("../ui/export_nodes.slint");
        for gone in ["card-artist", "card-copyright", "card-description", "Artist", "Copyright"] {
            assert!(!slint.contains(gone), "{gone} moved to the Metadata node");
        }
    }

    #[test]
    fn scope_limits_the_collection() {
        let ids: Vec<ImageId> = (1..=4).map(ImageId).collect();
        let visible = [ImageId(4), ImageId(2), ImageId(9)];
        assert_eq!(selection(&ids, Scope::All, Some(ImageId(2)), &visible), ids);
        assert_eq!(selection(&ids, Scope::Selected, Some(ImageId(2)), &visible), [ImageId(2)]);
        assert!(selection(&ids, Scope::Selected, Some(ImageId(9)), &visible).is_empty(), "not in the collection");
        assert_eq!(selection(&ids, Scope::Filtered, None, &visible), [ImageId(4), ImageId(2)], "gallery order, members only");
        assert_eq!(Scope::from_index(0), Scope::Selected);
        assert_eq!(Scope::from_index(2), Scope::All);
    }

    #[test]
    fn report_counts_and_lists_failures() {
        let names: HashMap<ImageId, PathBuf> = [(ImageId(1), PathBuf::from("/p/a.nef")), (ImageId(2), PathBuf::from("/p/b.nef"))].into();
        let r = ExportReport {
            items: vec![
                (ImageId(1), ItemStatus::Written { path: PathBuf::from("/o/a.jpg"), width: 1, height: 1 }),
                (ImageId(2), ItemStatus::Failed("disk full".to_owned())),
                (ImageId(3), ItemStatus::Failed("bad".to_owned())),
                (ImageId(4), ItemStatus::Excluded),
            ],
            warnings: Vec::new(),
        };
        let lines = report_lines("Export 1", &r, &names);
        assert_eq!(lines[0], "Export 1: 1 written, 2 failed, 1 not in the collection");
        assert_eq!(lines[1], "    b.nef: disk full");
        assert_eq!(lines[2], "    image 3: bad");
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn progress_spans_the_nodes() {
        assert_eq!(overall(0, 2, 0, 10), 0.0);
        assert_eq!(overall(0, 2, 5, 10), 0.25);
        assert_eq!(overall(1, 2, 10, 10), 1.0);
        assert_eq!(overall(0, 0, 1, 1), 0.0);
        assert_eq!(overall(0, 1, 0, 0), 0.0);
    }
}
