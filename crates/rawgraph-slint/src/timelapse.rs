//! Timelapse in the Slint app: the exposure graph (View > Exposure graph), the Timelapse editor of
//! the Controls column (keyframes, interpolation, assistants) and the reference-area tool of the
//! viewer. The rules are in `timelapse_graph.rs`; the maths in `rawgraph-timelapse` and
//! `rawgraph_engine::timelapse`.
//!
//! Measuring renders every frame, so it runs on a worker thread (thumbnail-sized proxies) that
//! reports progress and can be cancelled; the UI thread only polls its messages from a timer, like
//! the Export nodes dialog. Every change of the node goes through `Graph::set_timelapse_data`, so
//! it is an ordinary graph edit: Live Save, Undo and Redo work as for a slider.

use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::Duration;

use rawgraph_core::{ImageId, NodeId, NodeKind, TimelapseData};
use rawgraph_engine::timelapse::{analyze_timelapse, run_deflicker, AnalysisRequest, DeflickerOptions, DeflickerRun, TimelapseAnalysis};
use rawgraph_engine::{CancelToken, EvalError, Evaluator, ImageProvider};
use rawgraph_timelapse as tl;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::app::App;
use crate::crop_logic::{self as cl, CropRect, Handle};
use crate::overlay::ImageRect;
use crate::timelapse_graph::{self as tg, Curve, Measured, Series, View};
use crate::{Ctx, MainWindow, ParamItem, Shared, TimelapseState, TlBand, TlKey, TlLegend, TlTick};

/// Grab distance of the reference rectangle's handles in viewer points.
const GRAB: f32 = 11.0;
/// A reference rectangle smaller than this (fraction of a side) is not stored (a click, not a drag).
const MIN_RECT: f32 = 0.01;
const SLIDER_LABELS: [&str; 6] = ["Smoothing", "Tolerance (EV)", "Keyframes", "Rotate (EV)", "Stretch", "Width (frames)"];

// ------------------------------------------------------------------ pure rules

/// What a key does while a Timelapse node is selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub enum KeyAction {
    /// K: sets the keyframe, or removes it when the image already is one.
    ToggleKeyframe,
    /// Shift+K: removes the keyframe (never sets one).
    RemoveKeyframe,
    NextKeyframe,
    PreviousKeyframe,
}

/// The modifier keys of a key press.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
    pub shift: bool,
}

/// "K" toggles and Shift+K removes a keyframe; Ctrl+Up / Ctrl+Down jump to the previous / next one.
/// The digits are never taken: 0-5 stay the ratings and 6-9 the labels of the gallery. K needs no
/// Ctrl, Alt or Meta, so shortcuts of the system and the menus stay theirs.
pub fn key_action(text: &str, m: Mods) -> Option<KeyAction> {
    const UP: &str = "\u{F700}";
    const DOWN: &str = "\u{F701}";
    if text.eq_ignore_ascii_case("k") {
        return match (m.ctrl || m.alt || m.meta, m.shift) {
            (true, _) => None,
            (false, true) => Some(KeyAction::RemoveKeyframe),
            (false, false) => Some(KeyAction::ToggleKeyframe),
        };
    }
    match (text, m.ctrl && !m.alt && !m.meta) {
        (UP, true) => Some(KeyAction::PreviousKeyframe),
        (DOWN, true) => Some(KeyAction::NextKeyframe),
        _ => None,
    }
}

/// The rectangle dragged from `origin` to `p` (fractions of the picture, both clamped into it),
/// `None` while it is too small to mean anything.
pub fn dragged_rect(origin: [f32; 2], p: [f32; 2]) -> Option<CropRect> {
    let c = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    let (a, b) = ([c(origin[0]), c(origin[1])], [c(p[0]), c(p[1])]);
    let r = CropRect { l: a[0].min(b[0]), t: a[1].min(b[1]), r: a[0].max(b[0]), b: a[1].max(b[1]) };
    (r.w() >= MIN_RECT && r.h() >= MIN_RECT).then_some(r)
}

/// "Whole image" or "x 10 - 80 %, y 20 - 90 %".
pub fn rect_text(rect: Option<[f32; 4]>) -> String {
    match rect {
        None => "Whole image".to_owned(),
        Some([l, t, r, b]) => format!("x {:.0} \u{2013} {:.0} %, y {:.0} \u{2013} {:.0} %", l * 100.0, r * 100.0, t * 100.0, b * 100.0),
    }
}

/// The summary line of the card.
pub fn card_summary(frames: usize, keys: usize, has_input: bool) -> String {
    if !has_input {
        return "Connect an image collection to this node.".to_owned();
    }
    format!("{frames} frame{} \u{b7} {keys} keyframe{}", if frames == 1 { "" } else { "s" }, if keys == 1 { "" } else { "s" })
}

/// The deflicker line: the residual of the run and whether it is small enough.
pub fn deflicker_text(residual: f32, converged: bool, passes: Option<usize>) -> String {
    let passes = passes.map(|p| format!(" after {p} pass{}", if p == 1 { "" } else { "es" })).unwrap_or_default();
    if converged {
        format!("Converged{passes}: residual {residual:.3} EV")
    } else {
        format!("Residual {residual:.3} EV{passes} (target below {:.2}); run Deflicker again to continue", tl::DEFLICKER_THRESHOLD_EV)
    }
}

/// Passes of one Deflicker run (each renders the whole sequence once).
const DEFLICKER_PASSES: usize = 6;

/// A lean measurement: camera data and the luminance at `node` for each image (no Timelapse node needed).
pub fn measure_lean(
    graph: &rawgraph_core::Graph,
    node: NodeId,
    images: &[ImageId],
    provider: &dyn ImageProvider,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Vec<Measured>, EvalError> {
    let mut ev = Evaluator::new();
    // One query memo for the whole run (captures, membership), not one per image.
    let query = ev.shared_query(provider);
    let mut out = Vec::with_capacity(images.len());
    for (k, image) in images.iter().enumerate() {
        let cap = provider.capture(*image);
        let luma = match ev.eval_image_shared(graph, node, *image, provider, cancel, &query) {
            Ok(img) => Some(tl::measure_luma(img.width(), img.height(), img.data(), None)),
            Err(EvalError::Cancelled) => return Err(EvalError::Cancelled),
            Err(_) => None,
        };
        ev.retain_image(*image);
        out.push(Measured {
            image: *image,
            time_ms: cap.as_ref().and_then(|c| c.captured_unix_ms),
            camera_ev: cap.as_ref().and_then(|c| tl::camera_ev(c.iso, c.shutter_s, c.aperture)),
            luma,
        });
        progress(k + 1, images.len());
    }
    Ok(out)
}

// ------------------------------------------------------------------ state

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum JobKind {
    Graph,
    Suggest,
    HolyGrail,
    Deflicker,
}

enum Work {
    Analyze(Box<AnalysisRequest>),
    Deflicker(Box<DeflickerOptions>),
    Lean { node: NodeId, images: Vec<ImageId> },
}

enum Msg {
    Progress(usize, usize),
    Analysis(Result<TimelapseAnalysis, String>),
    Run(Result<DeflickerRun, String>),
    Lean(Result<Vec<Measured>, String>),
}

struct Job {
    rx: Receiver<Msg>,
    cancel: CancelToken,
    kind: JobKind,
    node: Option<NodeId>,
    project: u64,
    /// `App::token` of the graph the job works on.
    token: u64,
    title: String,
    progress: (usize, usize),
}

struct RectDrag {
    handle: Option<Handle>,
    start: CropRect,
    grab: [f32; 2],
    origin: [f32; 2],
    node: NodeId,
}

struct State {
    series: Option<Series>,
    /// `App::token` of the graph the series was measured on; a series is current while it matches.
    series_token: Option<u64>,
    title: String,
    message: String,
    view: View,
    plot: (f32, f32),
    geo: tg::Geometry,
    hover: Option<usize>,
    job: Option<Job>,
    timer: Option<slint::Timer>,
    status: String,
    df_status: (String, bool),
    /// Residual of the last Deflicker run (the one metric shown on the card and in the graph summary).
    df_residual: Option<f32>,
    /// The Timelapse node that run belongs to: another node shows neither its status nor its residual.
    df_node: Option<NodeId>,
    /// The reference-area drag holds `App::gesture` (reset by `reconcile_gesture` when it is dropped).
    rect_gesture: bool,
    kf_mode: i32,
    tolerance: f32,
    count: f32,
    rect_edit: bool,
    rect_drag: Option<RectDrag>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State {
        series: None,
        series_token: None,
        title: String::new(),
        message: String::new(),
        view: View::default(),
        plot: (400.0, 120.0),
        geo: tg::Geometry::default(),
        hover: None,
        job: None,
        timer: None,
        status: String::new(),
        df_status: (String::new(), false),
        df_residual: None,
        df_node: None,
        rect_gesture: false,
        kf_mode: 0,
        tolerance: 0.15,
        count: 12.0,
        rect_edit: false,
        rect_drag: None,
    });
}

// ------------------------------------------------------------------ access to the graph

/// The selected node when it is a Timelapse node (not inside a group).
pub fn timelapse_node(app: &App) -> Option<NodeId> {
    let id = app.node?;
    app.graph()?.node(id).filter(|n| n.kind == NodeKind::Timelapse && n.group().is_none()).map(|n| n.id)
}

fn data_of(app: &App, node: NodeId) -> Option<TimelapseData> {
    app.graph()?.timelapse_data(node).cloned()
}

/// The sequence of a Timelapse node in capture order (the app keeps the query memo between edits).
fn sequence(app: &App, node: NodeId) -> Vec<ImageId> {
    app.timelapse_sequence(node)
}

fn file_name(app: &App, id: ImageId) -> String {
    app.project.as_ref().and_then(|p| p.image(id)).map_or_else(|| format!("image {}", id.0), |e| e.file_name())
}

/// Writes `f`'s changes into node `node`; true when the node changed (and the project is edited).
fn edit_node(app: &mut App, node: NodeId, f: impl FnOnce(&mut TimelapseData)) -> bool {
    let Some(mut d) = data_of(app, node) else { return false };
    let before = d.clone();
    f(&mut d);
    if d == before {
        return false;
    }
    let ok = app.project.as_mut().is_some_and(|p| p.graph.set_timelapse_data(node, d));
    if ok {
        app.touch();
    }
    ok
}

/// After a stored change: card, graph markers, picture, thumbnails; one undo step for discrete edits.
fn edited(ui: &MainWindow, c: &mut Ctx, node: NodeId, commit: bool) {
    if let Some(keys) = data_of(&c.app, node).map(|d| d.keyframes) {
        ST.with(|st| {
            if let Some(s) = st.borrow_mut().series.as_mut().filter(|s| s.node == Some(node)) {
                s.set_keyframes(&keys);
            }
        });
    }
    refresh(ui, &c.app);
    push_graph(ui);
    crate::request_render(c);
    crate::thumbs_stale(c);
    if commit {
        crate::graph_glue::commit(c);
    }
}

/// Selects `id` (the gallery row when it is listed, else just the viewer).
fn jump_to(ui: &MainWindow, c: &mut Ctx, id: ImageId) {
    if let Some(i) = c.rows.iter().position(|r| *r == id) {
        crate::select_row(ui, c, i);
    } else if c.app.project.as_ref().is_some_and(|p| p.image(id).is_some()) {
        c.app.sel.clear();
        c.app.select(Some(id), None);
        crate::refresh_params(ui, &c.app);
        crate::request_render(c);
    }
}

// ------------------------------------------------------------------ the card

fn slider_item(label: &str, value: f32, min: f32, max: f32, default: f32, log: bool) -> ParamItem {
    ParamItem {
        label: label.into(),
        unit: "".into(),
        kind: 0,
        value,
        minimum: min,
        maximum: max,
        default_value: default,
        choice: "".into(),
        text: crate::controls::format_value(value).into(),
        choices: ModelRc::new(VecModel::from(Vec::<SharedString>::new())),
        logarithmic: log,
        interpolated: false,
        inactive: false,
        inactive_text: "".into(),
    }
}

/// Updates the rows in place when the count is unchanged (a dragged slider keeps its widget).
fn set_sliders(s: &TimelapseState<'_>, items: Vec<ParamItem>) {
    let current = s.get_sliders();
    if current.row_count() == items.len() {
        for (i, it) in items.into_iter().enumerate() {
            if let Some(old) = current.row_data(i) {
                if old.value != it.value || old.text != it.text {
                    current.set_row_data(i, it);
                }
            }
        }
    } else {
        s.set_sliders(ModelRc::new(VecModel::from(items)));
    }
}

/// Pushes the editor card and the reference rectangle for the selected node (called with every Controls refresh).
pub fn refresh(ui: &MainWindow, app: &App) {
    refresh_card(ui, app);
    // A detached viewer draws the reference area too.
    crate::workspaces::mirror_viewer_now();
}

fn refresh_card(ui: &MainWindow, app: &App) {
    let s = ui.global::<TimelapseState>();
    let Some(node) = timelapse_node(app) else {
        s.set_card_shown(false);
        s.set_rect_visible(false);
        s.set_rect_edit(false);
        ST.with(|st| {
            let mut st = st.borrow_mut();
            st.rect_edit = false;
            st.rect_drag = None;
        });
        return;
    };
    let Some(d) = data_of(app, node) else { return };
    let has_input = app.graph().is_some_and(|g| g.input_of(node, 0).is_some());
    let order = if has_input { sequence(app, node) } else { Vec::new() };
    let keys = tg::keys_in_order(&order, &d.keyframes);
    let here = app.image;
    let rows: Vec<TlKey> = keys
        .iter()
        .map(|k| {
            let pos = order.iter().position(|o| o == k).map_or("-".to_owned(), |p| (p + 1).to_string());
            TlKey { label: format!("#{pos}  {}", file_name(app, *k)).into(), here: Some(*k) == here }
        })
        .collect();
    s.set_card_shown(true);
    s.set_card_summary(card_summary(order.len(), d.keyframes.len(), has_input).into());
    s.set_keys(ModelRc::new(VecModel::from(rows)));
    s.set_here_key(here.is_some_and(|i| d.keyframes.contains(&i)));
    s.set_can_key(here.is_some_and(|i| order.contains(&i)));
    s.set_interp(tl::Interp::ALL.iter().position(|i| *i == d.interp).unwrap_or(0) as i32);
    s.set_interps(ModelRc::new(VecModel::from(tl::Interp::ALL.iter().map(|i| SharedString::from(i.label())).collect::<Vec<_>>())));
    s.set_hg_on(d.holy_grail);
    s.set_hg_ref(match d.hg_reference {
        Some(r) => format!("Reference: {}", file_name(app, r)),
        None => "Reference: the first image of the sequence".to_owned(),
    }
    .into());
    s.set_df_on(d.deflicker);
    s.set_rect_text(rect_text(d.reference_rect).into());
    s.set_rect_set(d.reference_rect.is_some());
    let (busy, status, df, mode, tol, count, edit) = ST.with(|st| {
        let st = st.borrow();
        let df = if st.df_node == Some(node) { st.df_status.clone() } else { (String::new(), false) };
        (busy_flags(&st).1, st.status.clone(), df, st.kf_mode, st.tolerance, st.count, st.rect_edit)
    });
    s.set_busy(busy);
    s.set_status(status.into());
    s.set_df_status(df.0.into());
    s.set_df_ok(df.1);
    s.set_kf_mode(mode);
    s.set_rect_edit(edit);
    set_sliders(
        &s,
        vec![
            slider_item(SLIDER_LABELS[0], d.smoothing, 0.0, 1.0, 0.0, false),
            slider_item(SLIDER_LABELS[1], tol, 0.02, 1.0, 0.15, false),
            slider_item(SLIDER_LABELS[2], count, 2.0, 200.0, 12.0, false),
            slider_item(SLIDER_LABELS[3], d.hg_rotate, -4.0, 4.0, 0.0, false),
            slider_item(SLIDER_LABELS[4], d.hg_stretch, 0.0, 2.0, 1.0, false),
            slider_item(SLIDER_LABELS[5], d.deflicker_width, 0.5, 200.0, 5.0, true),
        ],
    );
    match d.reference_rect {
        Some([l, t, r, b]) => {
            s.set_rect_l(l);
            s.set_rect_t(t);
            s.set_rect_r(r);
            s.set_rect_b(b);
            s.set_rect_visible(true);
        }
        None => s.set_rect_visible(false),
    }
}

// ------------------------------------------------------------------ the graph panel

/// (graph panel busy, card busy): any job runs / a job of a Timelapse node runs (the card's buttons).
fn busy_flags(st: &State) -> (bool, bool) {
    (st.job.is_some(), st.job.as_ref().is_some_and(|j| j.node.is_some()))
}

/// Progress of the running job only (the timer's tick: no layout, no models).
fn push_progress(ui: &MainWindow) {
    let s = ui.global::<TimelapseState>();
    ST.with(|st| {
        let st = st.borrow();
        let (graph_busy, busy) = busy_flags(&st);
        s.set_graph_busy(graph_busy);
        s.set_busy(busy);
        if let Some(j) = &st.job {
            let (d, t) = j.progress;
            let p = if t == 0 { 0.0 } else { d as f32 / t as f32 };
            s.set_graph_progress(p);
            s.set_progress(p);
            let text = format!("{} {d} / {t}", j.title);
            s.set_graph_busy_text(text.clone().into());
            s.set_busy_text(text.into());
        }
    });
}

/// The hover marker and tooltip only (a mouse move over the plot: the layout is kept).
fn push_hover(ui: &MainWindow) {
    let s = ui.global::<TimelapseState>();
    ST.with(|st| {
        let st = st.borrow();
        let Some(series) = st.series.as_ref().filter(|x| !x.frames.is_empty()) else {
            s.set_hover_on(false);
            return;
        };
        let view = View { by_time: st.view.by_time && tg::has_time_axis(&series.frames), ..st.view };
        match st.hover.filter(|i| *i < series.frames.len() && *i < st.geo.xs.len()) {
            Some(i) => {
                s.set_hover_on(true);
                s.set_hover_x(st.geo.xs[i]);
                s.set_hover_text(tg::hover_text(series, &view, i).into());
            }
            None => s.set_hover_on(false),
        }
    });
}

/// Lays the series out again and pushes everything: after new data, a resized plot or a switched
/// curve or axis. Hover and progress have their own cheaper pushes.
fn push_graph(ui: &MainWindow) {
    push_progress(ui);
    let s = ui.global::<TimelapseState>();
    ST.with(|st| {
        let mut st = st.borrow_mut();
        let st = &mut *st;
        let Some(series) = st.series.as_ref().filter(|x| !x.frames.is_empty()) else {
            s.set_graph_has_data(false);
            s.set_graph_empty(if st.message.is_empty() { "Select at least two images in the gallery, or a Timelapse node, then press Refresh.".into() } else { SharedString::from(st.message.as_str()) });
            s.set_hover_on(false);
            return;
        };
        let time_ok = tg::has_time_axis(&series.frames);
        let view = View { by_time: st.view.by_time && time_ok, ..st.view };
        st.geo = tg::layout(series, &view, st.plot.0, st.plot.1);
        s.set_graph_has_data(true);
        s.set_graph_title(st.title.clone().into());
        s.set_graph_summary(tg::summary(series).into());
        s.set_by_time(view.by_time);
        s.set_can_time(time_ok);
        let legend: Vec<TlLegend> = Curve::ALL
            .iter()
            .map(|c| {
                let [r, g, b] = c.rgb();
                TlLegend { label: c.label(series.lean()).into(), color: slint::Color::from_rgb_u8(r, g, b), on: st.view.on(*c), available: series.available(*c) }
            })
            .collect();
        s.set_legend(ModelRc::new(VecModel::from(legend)));
        s.set_curve_paths(ModelRc::new(VecModel::from(st.geo.curves.iter().map(|p| SharedString::from(p.as_str())).collect::<Vec<_>>())));
        s.set_key_path(st.geo.keys.clone().into());
        s.set_suggested_path(st.geo.suggested.clone().into());
        s.set_jump_path(st.geo.jumps.clone().into());
        s.set_bands(ModelRc::new(VecModel::from(st.geo.gaps.iter().map(|(x, w)| TlBand { x: *x, w: *w }).collect::<Vec<_>>())));
        let ticks = |v: &[(f32, String)]| ModelRc::new(VecModel::from(v.iter().map(|(p, t)| TlTick { pos: *p, text: t.as_str().into() }).collect::<Vec<_>>()));
        s.set_y_ticks(ticks(&st.geo.y_ticks));
        s.set_x_ticks(ticks(&st.geo.x_ticks));
    });
    push_hover(ui);
}

/// The project was switched: a running measurement belongs to the old graph (ImageIds repeat between
/// projects), so it is cancelled and dropped together with everything measured or shown from it.
pub fn project_changed(ui: &MainWindow) {
    ST.with(|st| {
        let mut st = st.borrow_mut();
        if let Some(job) = st.job.take() {
            job.cancel.cancel();
        }
        st.timer = None;
        st.series = None;
        st.series_token = None;
        st.geo = tg::Geometry::default();
        st.hover = None;
        st.title.clear();
        st.message.clear();
        st.status.clear();
        st.df_status = (String::new(), false);
        st.df_residual = None;
        st.df_node = None;
        st.rect_edit = false;
        st.rect_drag = None;
    });
    push_graph(ui);
}

/// Called from the app's timer: drops the `gesture` flag a reference-area drag left behind when its
/// release never came (the node was deselected mid-drag).
pub fn reconcile_gesture(c: &mut Ctx) {
    let stale = ST.with(|st| {
        let mut st = st.borrow_mut();
        let stale = st.rect_gesture && st.rect_drag.is_none();
        if stale {
            st.rect_gesture = false;
        }
        stale
    });
    if stale {
        c.app.gesture = false;
    }
}

fn fill_names(app: &App, series: &mut Series) {
    series.names = series.frames.iter().map(|f| file_name(app, f.image)).collect();
}

// ------------------------------------------------------------------ jobs

fn start(ui: &MainWindow, c: &mut Ctx, ctx: &Shared, kind: JobKind) {
    start_for(ui, c, ctx, kind, None);
}

/// [`start`] for the Timelapse node `node` (the re-measure after a run: the node may no longer be
/// selected); `None` = the selected one.
fn start_for(ui: &MainWindow, c: &mut Ctx, ctx: &Shared, kind: JobKind, node: Option<NodeId>) {
    if ST.with(|st| st.borrow().job.is_some()) {
        return;
    }
    let (Some(graph), Some(_)) = (c.app.graph().cloned(), c.app.project.as_ref()) else { return };
    let tl_node = node.or_else(|| timelapse_node(&c.app)).filter(|n| graph.input_of(*n, 0).is_some());
    let tolerance = ST.with(|st| st.borrow().tolerance);
    let token = c.app.token;
    let (work, node, title) = match (kind, tl_node) {
        (JobKind::Deflicker, Some(n)) => {
            let mut options = DeflickerOptions::new(n);
            options.max_passes = DEFLICKER_PASSES;
            (Work::Deflicker(Box::new(options)), Some(n), "Deflicker")
        }
        (JobKind::Graph, None) => {
            let images = c.app.selection();
            let Some(node) = c.app.node.filter(|_| images.len() >= 2) else {
                ST.with(|st| st.borrow_mut().message = "Select at least two images in the gallery, or a Timelapse node, then press Refresh.".to_owned());
                push_graph(ui);
                return;
            };
            ST.with(|st| st.borrow_mut().title = format!("{} images, measured at {}", images.len(), c.app.node_title()));
            (Work::Lean { node, images }, None, "Measuring")
        }
        (_, Some(n)) => {
            let mut request = AnalysisRequest::new(n);
            request.keyframe_tolerance_ev = tolerance;
            // Every analysis becomes the shown series, so the title follows it whatever started it.
            ST.with(|st| st.borrow_mut().title = format!("Timelapse sequence ({})", c.app.node_title()));
            (Work::Analyze(Box::new(request)), Some(n), "Measuring")
        }
        _ => return,
    };
    let (tx, rx) = channel();
    let cancel = CancelToken::new();
    let provider = c.provider.clone();
    let spawned = std::thread::Builder::new().name("rawgraph-timelapse".into()).spawn({
        let cancel = cancel.clone();
        move || {
            let small = crate::thumbs::SmallProvider(provider);
            let tx_progress = tx.clone();
            let mut progress = move |d: usize, t: usize| {
                let _ = tx_progress.send(Msg::Progress(d, t));
            };
            let text = |e: EvalError| if e == EvalError::Cancelled { "Cancelled".to_owned() } else { e.to_string() };
            let msg = match work {
                Work::Analyze(r) => Msg::Analysis(analyze_timelapse(&graph, &r, &small, &cancel, &mut progress).map_err(text)),
                Work::Deflicker(o) => Msg::Run(run_deflicker(&graph, &o, &small, &cancel, &mut progress).map_err(text)),
                Work::Lean { node, images } => Msg::Lean(measure_lean(&graph, node, &images, &small, &cancel, &mut progress).map_err(text)),
            };
            let _ = tx.send(msg);
        }
    });
    if spawned.is_err() {
        ST.with(|st| st.borrow_mut().status = "The measurement could not be started (no thread)".to_owned());
        return;
    }
    let timer = slint::Timer::default();
    let (weak, shared) = (ui.as_weak(), ctx.clone());
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
        if let (Some(ui), Ok(mut c)) = (weak.upgrade(), shared.try_borrow_mut()) {
            tick(&ui, &mut c, &shared);
        }
    });
    ST.with(|st| {
        let mut st = st.borrow_mut();
        st.job = Some(Job { rx, cancel, kind, node, project: c.project_gen.load(Ordering::SeqCst), token, title: title.to_owned(), progress: (0, 0) });
        st.timer = Some(timer);
        st.status.clear();
        st.message.clear();
    });
    push_graph(ui);
    refresh(ui, &c.app);
}

/// Drains the worker's messages; applies the result when it arrives.
fn tick(ui: &MainWindow, c: &mut Ctx, ctx: &Shared) {
    let mut done: Option<Msg> = None;
    ST.with(|st| {
        let mut st = st.borrow_mut();
        let Some(job) = st.job.as_mut() else { return };
        loop {
            match job.rx.try_recv() {
                Ok(Msg::Progress(d, t)) => job.progress = (d, t),
                Ok(m) => {
                    done = Some(m);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    done = Some(Msg::Lean(Err("The measurement stopped unexpectedly".to_owned())));
                    break;
                }
            }
        }
    });
    let Some(msg) = done else {
        // Only the progress moves while a job runs: no layout, no models.
        push_progress(ui);
        return;
    };
    let job = ST.with(|st| {
        let mut st = st.borrow_mut();
        st.timer = None;
        st.job.take()
    });
    let Some(job) = job else { return };
    if job.project != c.project_gen.load(Ordering::SeqCst) {
        push_graph(ui);
        return;
    }
    finish(ui, c, ctx, &job, msg);
}

fn finish(ui: &MainWindow, c: &mut Ctx, ctx: &Shared, job: &Job, msg: Msg) {
    let fail = |e: String| {
        ST.with(|st| {
            let mut st = st.borrow_mut();
            if e != "Cancelled" {
                st.message = e.clone();
            }
            st.status = if e == "Cancelled" { "Cancelled".to_owned() } else { e };
        });
    };
    match msg {
        Msg::Progress(..) => {}
        Msg::Lean(Err(e)) | Msg::Analysis(Err(e)) | Msg::Run(Err(e)) => fail(e),
        Msg::Lean(Ok(items)) => {
            let mut s = Series::from_measurements(items);
            fill_names(&c.app, &mut s);
            ST.with(|st| {
                let mut st = st.borrow_mut();
                st.series = Some(s);
                st.series_token = None;
            });
        }
        Msg::Analysis(Ok(a)) => {
            let node = job.node.unwrap_or(a.node);
            let mut s = Series::from_analysis(&a);
            fill_names(&c.app, &mut s);
            let (tolerance, count, mode) = ST.with(|st| {
                let st = st.borrow();
                (st.tolerance, st.count, st.kf_mode)
            });
            let mut status = String::new();
            let mut changed = false;
            match job.kind {
                JobKind::Suggest => {
                    let keys = if mode == 0 { s.suggest_by_tolerance(tolerance) } else { s.suggest_by_count(count.round() as usize) };
                    let n = keys.len();
                    changed = edit_node(&mut c.app, node, |d| d.keyframes = keys);
                    status = format!("{n} keyframe{} suggested (replaces the old ones; Undo restores them)", if n == 1 { "" } else { "s" });
                }
                JobKind::HolyGrail => {
                    changed = edit_node(&mut c.app, node, |d| a.apply_holy_grail(d));
                    status = "Holy Grail compensation stored and switched on".to_owned();
                }
                // A pure measurement (the graph, the re-measure after a Deflicker run) stores nothing.
                JobKind::Graph | JobKind::Deflicker => {}
            }
            s.set_keyframes(&data_of(&c.app, node).map(|d| d.keyframes).unwrap_or_default());
            ST.with(|st| {
                let mut st = st.borrow_mut();
                // One residual everywhere: the Deflicker run's (the analysis measures another metric).
                s.residual = st.df_residual.filter(|_| st.df_node == Some(node));
                st.series = Some(s);
                // The series is current for the graph as it is now; an edit made by this job moved it on.
                st.series_token = (!changed && job.token == c.app.token).then_some(job.token);
                if !status.is_empty() {
                    st.status = status;
                }
            });
            edited(ui, c, node, changed);
        }
        Msg::Run(Ok(run)) => {
            if let Some(node) = job.node {
                let changed = edit_node(&mut c.app, node, |d| run.apply(d));
                let text = deflicker_text(run.residual, run.converged, Some(run.passes));
                // The graph shows the curves before and after the run only when it was already measured.
                let remeasure = ST.with(|st| {
                    let mut st = st.borrow_mut();
                    st.df_status = (text, run.converged);
                    st.df_residual = Some(run.residual);
                    st.df_node = Some(node);
                    st.status = "Deflicker offsets stored and switched on".to_owned();
                    if let Some(s) = st.series.as_mut().filter(|s| s.node == Some(node)) {
                        s.residual = Some(run.residual);
                    }
                    st.series.as_ref().is_some_and(|s| s.node == Some(node))
                });
                edited(ui, c, node, changed);
                if remeasure {
                    // The After and Target curves belong to the old offsets: measure them again.
                    start_for(ui, c, ctx, JobKind::Graph, Some(node));
                }
            }
        }
    }
    push_graph(ui);
    refresh(ui, &c.app);
}

// ------------------------------------------------------------------ keys and commands

/// Sets (`Some(true)`), removes (`Some(false)`) or toggles (`None`) the keyframe of the viewed image.
/// False when nothing was done because there is no such image / node, or the image is not in the
/// sequence (then the status line says so and the key is not swallowed).
fn set_keyframe(ui: &MainWindow, c: &mut Ctx, on: Option<bool>) -> bool {
    let (Some(node), Some(image)) = (timelapse_node(&c.app), c.app.image) else { return false };
    let Some(keys) = data_of(&c.app, node).map(|d| d.keyframes) else { return false };
    if !sequence(&c.app, node).contains(&image) {
        crate::graph_glue::say(ui, c, "This image is not in the Timelapse sequence, so it cannot be a keyframe".to_owned());
        return false;
    }
    let on = on.unwrap_or(!keys.contains(&image));
    if let Some(new) = tg::with_keyframe(&keys, image, on) {
        // A new key keeps the picture as shown (the interpolated values become the key's own); a removed
        // key drops them, so the image follows the curve again instead of staying a one-frame outlier.
        if on {
            c.app.freeze_for_keyframe(node, image);
        } else {
            c.app.clear_keyframe_values(node, image);
        }
        if !edit_node(&mut c.app, node, |d| d.keyframes = new) {
            c.app.touch();
        }
        edited(ui, c, node, true);
        crate::refresh_params(ui, &c.app);
    }
    true
}

/// Called from the app's timer: an edit made the viewed image a keyframe by itself
/// (`App::prepare_param_edit`). Brings the rows (no longer interpolated), the graph markers and the
/// status line up to date.
pub fn reconcile_auto_keyframe(ui: &MainWindow, c: &mut Ctx) {
    let Some(node) = c.app.take_auto_keyframe() else { return };
    edited(ui, c, node, false);
    // In place, not rebuilt: the slider that made the key may still be dragged (same rows, new flags).
    for (i, row) in c.app.params().iter().enumerate() {
        crate::update_param_row(ui, i, row);
    }
    let text = c.app.status.clone();
    crate::graph_glue::say(ui, c, text);
}

fn step_key(ui: &MainWindow, c: &mut Ctx, dir: i32) -> bool {
    let (Some(node), Some(image)) = (timelapse_node(&c.app), c.app.image) else { return false };
    let Some(keys) = data_of(&c.app, node).map(|d| d.keyframes) else { return false };
    if let Some(next) = tg::step_keyframe(&sequence(&c.app, node), &keys, image, dir) {
        jump_to(ui, c, next);
    }
    true
}

/// A key press of the viewer or the gallery: handled only while a Timelapse node is selected and the
/// key means something there.
fn on_key(ui: &MainWindow, c: &mut Ctx, text: &str, m: Mods) -> bool {
    let Some(action) = key_action(text, m) else { return false };
    if timelapse_node(&c.app).is_none() {
        return false;
    }
    match action {
        KeyAction::ToggleKeyframe => set_keyframe(ui, c, None),
        KeyAction::RemoveKeyframe => set_keyframe(ui, c, Some(false)),
        KeyAction::NextKeyframe => step_key(ui, c, 1),
        KeyAction::PreviousKeyframe => step_key(ui, c, -1),
    }
}

/// Whether the series in `st` is the measurement of `node` on the graph state `token`.
fn series_is_current(st: &State, node: NodeId, token: u64) -> bool {
    st.job.is_none() && st.series_token == Some(token) && st.series.as_ref().is_some_and(|s| s.node == Some(node) && !s.frames.is_empty())
}

/// View > Exposure graph and the card's button.
pub fn toggle_graph(ui: &MainWindow, ctx: &Shared) {
    let s = ui.global::<TimelapseState>();
    if s.get_graph_open() {
        s.set_graph_open(false);
        return;
    }
    s.set_graph_open(true);
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    // Opening measures the current selection once; later changes ask for Refresh. A series of the
    // selected Timelapse node that was measured on the graph as it is now is shown as it is.
    let current = timelapse_node(&c.app).is_some_and(|n| ST.with(|st| series_is_current(&st.borrow(), n, c.app.token)));
    if !current {
        start(ui, &mut c, ctx, JobKind::Graph);
    }
    push_graph(ui);
}

// ------------------------------------------------------------------ reference area tool

fn rect_of(app: &App, node: NodeId) -> Option<[f32; 4]> {
    data_of(app, node)?.reference_rect
}

fn rect_grab(ui: &MainWindow, c: &mut Ctx, p: [f32; 2], img: ImageRect) -> bool {
    if !ST.with(|st| st.borrow().rect_edit) {
        return false;
    }
    let Some(node) = timelapse_node(&c.app) else { return false };
    let Some(f) = img.to_frac(p).filter(|f| (0.0..=1.0).contains(&f[0]) && (0.0..=1.0).contains(&f[1])) else { return false };
    let existing = rect_of(&c.app, node);
    let hit = existing.and_then(|r| cl::hit_handle(img.rect_to_screen(r), p, GRAB).map(|h| (h, r)));
    let drag = match hit {
        Some((h, r)) => {
            let start = CropRect { l: r[0], t: r[1], r: r[2], b: r[3] };
            let at = h.position(r);
            let grab = if h == Handle::Move { f } else { [f[0] - at[0], f[1] - at[1]] };
            RectDrag { handle: Some(h), start, grab, origin: f, node }
        }
        None => RectDrag { handle: None, start: CropRect::FULL, grab: [0.0, 0.0], origin: f, node },
    };
    ST.with(|st| {
        let mut st = st.borrow_mut();
        st.rect_drag = Some(drag);
        st.rect_gesture = true;
    });
    c.app.gesture = true;
    ui.global::<TimelapseState>().set_rect_hot(cl::handle_index(hit.map(|h| h.0)));
    true
}

fn rect_drag(ui: &MainWindow, c: &mut Ctx, kind: i32, p: [f32; 2], img: ImageRect) {
    let s = ui.global::<TimelapseState>();
    let (drag_info, edit) = ST.with(|st| {
        let st = st.borrow();
        (st.rect_drag.as_ref().map(|d| (d.handle, d.start, d.grab, d.origin, d.node)), st.rect_edit)
    });
    match (kind, drag_info) {
        (1, Some((handle, start, grab, origin, node))) => {
            let Some(f) = img.to_frac(p) else { return };
            let new = match handle {
                Some(h) => Some(cl::resize_rect(start, h, f, grab, None, [img.w, img.h])),
                None => dragged_rect(origin, f),
            };
            if let Some(r) = new {
                let rect = [r.l, r.t, r.r, r.b];
                if edit_node(&mut c.app, node, |d| d.reference_rect = Some(rect)) {
                    refresh(ui, &c.app);
                    crate::request_render(c);
                    crate::thumbs_stale(c);
                }
            }
        }
        (2, Some(_)) => {
            ST.with(|st| {
                let mut st = st.borrow_mut();
                st.rect_drag = None;
                st.rect_gesture = false;
            });
            c.app.gesture = false;
            crate::graph_glue::commit(c);
            s.set_rect_hot(-1);
        }
        (3, None) if edit => {
            let hot = timelapse_node(&c.app)
                .and_then(|n| rect_of(&c.app, n))
                .and_then(|r| cl::hit_handle(img.rect_to_screen(r), p, GRAB))
                .map_or(-1, |h| cl::handle_index(Some(h)));
            if s.get_rect_hot() != hot {
                s.set_rect_hot(hot);
            }
        }
        _ => {}
    }
}

// ------------------------------------------------------------------ wiring

fn with_ctx(ctx: &Shared, weak: &slint::Weak<MainWindow>, f: impl FnOnce(&MainWindow, &mut Ctx)) {
    if let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) {
        f(&ui, &mut c);
    }
}

fn set_slider(ui: &MainWindow, c: &mut Ctx, index: i32, v: f32) {
    let Some(node) = timelapse_node(&c.app) else { return };
    if !v.is_finite() {
        return;
    }
    match index {
        1 => ST.with(|st| st.borrow_mut().tolerance = v.clamp(0.02, 1.0)),
        2 => ST.with(|st| st.borrow_mut().count = v.round().clamp(2.0, 200.0)),
        _ => {
            let changed = edit_node(&mut c.app, node, |d| match index {
                0 => d.smoothing = v.clamp(0.0, 1.0),
                3 => d.hg_rotate = v,
                4 => d.hg_stretch = v,
                5 => d.deflicker_width = v,
                _ => {}
            });
            if changed {
                edited(ui, c, node, false);
            }
            return;
        }
    }
    refresh(ui, &c.app);
}

pub fn wire(ui: &MainWindow, ctx: &Shared) {
    let s = ui.global::<TimelapseState>();
    let w = ui.as_weak();
    macro_rules! on {
        ($setter:ident, |$ui:ident, $c:ident $(, $a:ident)*| $body:expr) => {
            s.$setter({
                let (ctx, weak) = (ctx.clone(), w.clone());
                move |$($a),*| with_ctx(&ctx, &weak, |$ui, $c| $body)
            });
        };
    }
    on!(on_key_set, |ui, c| { set_keyframe(ui, c, Some(true)); });
    on!(on_key_remove, |ui, c| { set_keyframe(ui, c, Some(false)); });
    on!(on_key_prev, |ui, c| { step_key(ui, c, -1); });
    on!(on_key_next, |ui, c| { step_key(ui, c, 1); });
    on!(on_key_clear, |ui, c| {
        if let Some(node) = timelapse_node(&c.app) {
            if edit_node(&mut c.app, node, |d| d.keyframes.clear()) {
                edited(ui, c, node, true);
            }
        }
    });
    on!(on_key_jump, |ui, c, i| {
        if let Some(node) = timelapse_node(&c.app) {
            let order = sequence(&c.app, node);
            let keys = data_of(&c.app, node).map(|d| tg::keys_in_order(&order, &d.keyframes)).unwrap_or_default();
            if let Some(k) = keys.get(i.max(0) as usize).copied() {
                jump_to(ui, c, k);
            }
        }
    });
    on!(on_key_remove_at, |ui, c, i| {
        if let Some(node) = timelapse_node(&c.app) {
            let order = sequence(&c.app, node);
            let keys = data_of(&c.app, node).map(|d| tg::keys_in_order(&order, &d.keyframes)).unwrap_or_default();
            if let Some(k) = keys.get(i.max(0) as usize).copied() {
                if edit_node(&mut c.app, node, |d| d.keyframes.retain(|x| *x != k)) {
                    edited(ui, c, node, true);
                }
            }
        }
    });
    on!(on_interp_picked, |ui, c, i| {
        if let Some(node) = timelapse_node(&c.app) {
            let Some(kind) = tl::Interp::ALL.get(i.max(0) as usize).copied() else { return };
            if edit_node(&mut c.app, node, |d| d.interp = kind) {
                edited(ui, c, node, true);
            }
        }
    });
    on!(on_slider_set, |ui, c, i, v| set_slider(ui, c, i, v));
    on!(on_slider_text, |ui, c, i, t| match crate::controls::parse_value(&t) {
        Some(v) => set_slider(ui, c, i, v),
        None => refresh(ui, &c.app),
    });
    s.on_gesture({
        let ctx = ctx.clone();
        move |down| {
            if let Ok(mut c) = ctx.try_borrow_mut() {
                crate::controls_gesture(&mut c, down);
            }
        }
    });
    on!(on_kf_mode_set, |ui, c, m| {
        ST.with(|st| st.borrow_mut().kf_mode = m.clamp(0, 1));
        refresh(ui, &c.app);
    });
    s.on_kf_suggest({
        let (ctx, weak) = (ctx.clone(), w.clone());
        move || with_ctx(&ctx, &weak, |ui, c| start(ui, c, &ctx, JobKind::Suggest))
    });
    on!(on_hg_toggle, |ui, c, on| {
        if let Some(node) = timelapse_node(&c.app) {
            if edit_node(&mut c.app, node, |d| d.holy_grail = on) {
                edited(ui, c, node, true);
            }
        }
    });
    on!(on_hg_reference, |ui, c| {
        if let (Some(node), Some(image)) = (timelapse_node(&c.app), c.app.image) {
            if !sequence(&c.app, node).contains(&image) {
                crate::graph_glue::say(ui, c, "This image is not in the Timelapse sequence, so it cannot be the reference".to_owned());
                return;
            }
            if edit_node(&mut c.app, node, |d| d.hg_reference = Some(image)) {
                edited(ui, c, node, true);
            }
        }
    });
    s.on_hg_run({
        let (ctx, weak) = (ctx.clone(), w.clone());
        move || with_ctx(&ctx, &weak, |ui, c| start(ui, c, &ctx, JobKind::HolyGrail))
    });
    on!(on_df_toggle, |ui, c, on| {
        if let Some(node) = timelapse_node(&c.app) {
            if edit_node(&mut c.app, node, |d| d.deflicker = on) {
                edited(ui, c, node, true);
            }
        }
    });
    s.on_df_run({
        let (ctx, weak) = (ctx.clone(), w.clone());
        move || with_ctx(&ctx, &weak, |ui, c| start(ui, c, &ctx, JobKind::Deflicker))
    });
    on!(on_rect_edit_toggle, |ui, c| {
        ST.with(|st| {
            let mut st = st.borrow_mut();
            st.rect_edit = !st.rect_edit;
        });
        refresh(ui, &c.app);
    });
    on!(on_rect_clear, |ui, c| {
        if let Some(node) = timelapse_node(&c.app) {
            if edit_node(&mut c.app, node, |d| d.reference_rect = None) {
                edited(ui, c, node, true);
            }
        }
    });
    s.on_cancel(|| ST.with(|st| st.borrow().job.as_ref().map(|j| j.cancel.cancel()).unwrap_or_default()));
    s.on_graph_cancel(|| ST.with(|st| st.borrow().job.as_ref().map(|j| j.cancel.cancel()).unwrap_or_default()));
    s.on_key({
        let (ctx, weak) = (ctx.clone(), w.clone());
        move |text, ctrl, alt, meta, shift| match (weak.upgrade(), ctx.try_borrow_mut()) {
            (Some(ui), Ok(mut c)) => on_key(&ui, &mut c, &text, Mods { ctrl, alt, meta, shift }),
            _ => false,
        }
    });
    s.on_rect_grab({
        let (ctx, weak) = (ctx.clone(), w.clone());
        move |x, y, ix, iy, iw, ih| match (weak.upgrade(), ctx.try_borrow_mut()) {
            (Some(ui), Ok(mut c)) => rect_grab(&ui, &mut c, [x, y], ImageRect { x: ix, y: iy, w: iw, h: ih }),
            _ => false,
        }
    });
    s.on_rect_drag({
        let (ctx, weak) = (ctx.clone(), w.clone());
        move |kind, x, y, ix, iy, iw, ih| with_ctx(&ctx, &weak, |ui, c| rect_drag(ui, c, kind, [x, y], ImageRect { x: ix, y: iy, w: iw, h: ih }))
    });
    // Graph panel.
    s.on_graph_toggle({
        let (ctx, weak) = (ctx.clone(), w.clone());
        move || {
            if let Some(ui) = weak.upgrade() {
                toggle_graph(&ui, &ctx);
            }
        }
    });
    s.on_graph_close({
        let weak = w.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<TimelapseState>().set_graph_open(false);
            }
        }
    });
    s.on_graph_refresh({
        let (ctx, weak) = (ctx.clone(), w.clone());
        move || with_ctx(&ctx, &weak, |ui, c| start(ui, c, &ctx, JobKind::Graph))
    });
    s.on_graph_resized({
        let weak = w.clone();
        move |pw, ph| {
            ST.with(|st| st.borrow_mut().plot = (pw.max(1.0), ph.max(1.0)));
            if let Some(ui) = weak.upgrade() {
                push_graph(&ui);
            }
        }
    });
    s.on_graph_hover({
        let weak = w.clone();
        move |x| {
            let changed = ST.with(|st| {
                let mut st = st.borrow_mut();
                let now = tg::nearest(&st.geo.xs, x);
                std::mem::replace(&mut st.hover, now) != now
            });
            if let (true, Some(ui)) = (changed, weak.upgrade()) {
                push_hover(&ui);
            }
        }
    });
    s.on_graph_leave({
        let weak = w.clone();
        move || {
            ST.with(|st| st.borrow_mut().hover = None);
            if let Some(ui) = weak.upgrade() {
                push_hover(&ui);
            }
        }
    });
    on!(on_graph_click, |ui, c, x| {
        let image = ST.with(|st| {
            let st = st.borrow();
            let i = tg::nearest(&st.geo.xs, x)?;
            st.series.as_ref()?.frames.get(i).map(|f| f.image)
        });
        if let Some(id) = image {
            jump_to(ui, c, id);
        }
    });
    on!(on_toggle_curve, |ui, c, i| {
        let _ = c;
        if let Some(curve) = Curve::ALL.get(i.max(0) as usize) {
            ST.with(|st| st.borrow_mut().view.toggle(*curve));
            push_graph(ui);
        }
    });
    on!(on_set_by_time, |ui, c, on| {
        let _ = c;
        ST.with(|st| st.borrow_mut().view.by_time = on);
        push_graph(ui);
    });
    push_graph(ui);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::{CaptureInfo, Graph, ImageBuf};
    use std::sync::Arc;

    fn m(ctrl: bool, alt: bool, meta: bool, shift: bool) -> Mods {
        Mods { ctrl, alt, meta, shift }
    }

    #[test]
    fn k_toggles_shift_k_removes_and_the_digits_stay_ratings() {
        let none = Mods::default();
        assert_eq!(key_action("k", none), Some(KeyAction::ToggleKeyframe));
        assert_eq!(key_action("K", m(false, false, false, true)), Some(KeyAction::RemoveKeyframe));
        assert_eq!(key_action("k", m(false, false, false, true)), Some(KeyAction::RemoveKeyframe), "Shift decides, not the case of the text");
        assert_eq!(key_action("K", none), Some(KeyAction::ToggleKeyframe), "Caps Lock alone is still K");
        for d in ["0", "1", "2", "3", "4", "5", "6", "9"] {
            assert_eq!(key_action(d, none), None, "{d} belongs to the gallery (rating / label)");
        }
        assert_eq!(key_action("k", m(true, false, false, false)), None, "Ctrl+K is not ours");
        assert_eq!(key_action("k", m(false, true, false, false)), None);
        assert_eq!(key_action("k", m(false, false, true, true)), None);
        assert_eq!(key_action("kk", none), None);
    }

    #[test]
    fn ctrl_arrows_step_between_keyframes_only_with_ctrl_alone() {
        assert_eq!(key_action("\u{F700}", m(true, false, false, false)), Some(KeyAction::PreviousKeyframe));
        assert_eq!(key_action("\u{F701}", m(true, false, false, false)), Some(KeyAction::NextKeyframe));
        assert_eq!(key_action("\u{F700}", Mods::default()), None, "plain arrows stay with the gallery");
        assert_eq!(key_action("\u{F701}", m(true, true, false, false)), None);
    }

    #[test]
    fn a_dragged_reference_rectangle_is_normalised_clamped_and_never_tiny() {
        let r = dragged_rect([0.8, 0.9], [0.2, 0.1]).unwrap();
        assert_eq!((r.l, r.t, r.r, r.b), (0.2, 0.1, 0.8, 0.9));
        let r = dragged_rect([0.5, 0.5], [1.7, -3.0]).unwrap();
        assert_eq!((r.l, r.t, r.r, r.b), (0.5, 0.0, 1.0, 0.5));
        assert!(dragged_rect([0.5, 0.5], [0.505, 0.9]).is_none(), "a click is not a rectangle");
        assert!(dragged_rect([f32::NAN, 0.0], [0.5, 0.5]).is_some(), "bad input is clamped, not propagated");
    }

    #[test]
    fn texts() {
        assert_eq!(rect_text(None), "Whole image");
        assert_eq!(rect_text(Some([0.1, 0.2, 0.8, 0.9])), "x 10 \u{2013} 80 %, y 20 \u{2013} 90 %");
        assert_eq!(card_summary(1, 0, true), "1 frame \u{b7} 0 keyframes");
        assert_eq!(card_summary(10, 1, true), "10 frames \u{b7} 1 keyframe");
        assert!(card_summary(0, 0, false).contains("image collection"));
        assert!(deflicker_text(0.01, true, Some(2)).starts_with("Converged after 2 passes"));
        let open = deflicker_text(0.2, false, Some(6));
        assert!(open.contains("after 6 passes") && open.contains("Deflicker again") && !open.contains("Refine"), "{open}");
    }

    struct Synth;
    impl ImageProvider for Synth {
        fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
            if id.0 == 3 {
                return Err("broken".to_owned());
            }
            let g = 0.1 * id.0 as f32;
            let mut img = ImageBuf::new(4, 4);
            for p in img.data_mut().as_chunks_mut::<4>().0 {
                p.copy_from_slice(&[g, g, g, 1.0]);
            }
            Ok(Arc::new(img))
        }
        fn capture(&self, id: ImageId) -> Option<CaptureInfo> {
            Some(CaptureInfo { iso: Some(100.0), shutter_s: Some(0.01 * id.0 as f32), aperture: Some(4.0), captured_unix_ms: Some(id.0 as i64 * 1000), ..Default::default() })
        }
        fn images(&self) -> Vec<ImageId> {
            (1..=4).map(ImageId).collect()
        }
    }

    #[test]
    fn a_lean_measurement_reads_capture_data_and_the_luminance_at_the_node() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let ids: Vec<ImageId> = (1..=4).map(ImageId).collect();
        let mut seen = Vec::new();
        let out = measure_lean(&g, src, &ids, &Synth, &CancelToken::new(), &mut |d, t| seen.push((d, t))).unwrap();
        assert_eq!(out.len(), 4);
        assert_eq!(seen.last(), Some(&(4, 4)));
        assert!(out[1].luma.unwrap() > out[0].luma.unwrap(), "brighter picture, higher luminance");
        assert_eq!(out[2].luma, None, "an image that cannot be rendered is unmeasured, not an error");
        assert!(out[0].camera_ev.is_some() && out[0].time_ms == Some(1000));
        let s = Series::from_measurements(out);
        assert!(s.lean() && s.available(Curve::After) && s.available(Curve::CameraEv));
        let cancel = CancelToken::new();
        cancel.cancel();
        assert_eq!(measure_lean(&g, src, &ids, &Synth, &cancel, &mut |_, _| {}), Err(EvalError::Cancelled));
    }

    #[test]
    fn a_timelapse_edit_is_a_graph_change_and_a_second_identical_one_is_not() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let node = g.add_node(NodeKind::Timelapse, [200.0, 0.0]);
        g.connect(src, node, 0).unwrap();
        let before = g.clone();
        let mut d = g.timelapse_data(node).unwrap().clone();
        d.keyframes = vec![ImageId(2)];
        d.reference_rect = Some([0.1, 0.1, 0.9, 0.9]);
        assert!(g.set_timelapse_data(node, d.clone()));
        assert!(g != before, "history sees the change and records a step");
        let mut again = g.clone();
        assert!(again.set_timelapse_data(node, d));
        assert!(again == g, "storing the same data records nothing");
    }
}
