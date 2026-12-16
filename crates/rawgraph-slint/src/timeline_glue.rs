//! Glue between `timeline.rs` (pure) and the Slint global `TimelineState` (ui/timeline.slint) of the Stats panel
//! (#161, formerly the Timeline panel). Two views, each with its own zoom, hidden legend keys and plot size:
//! * the Timeline view ([`TIMELINE`]): images over the capture time (X is always the time), breakdown, Stacked /
//!   Lanes, time bins, gap compression and the overview strip;
//! * the Scatter view ([`SCATTER`]): X against a second axis Y (bubbles), or Y = Images (a histogram of X with
//!   automatic bins), coloured by a breakdown.
//!
//! Recomputes both views when the gallery list changes, handles the pickers, hover, the range filter (one active
//! filter for the gallery, set by a drag in either view) and the Metadata Filter mode routing (#159: the view that
//! can show the filter's key takes it, shown temporarily if it is off). UI thread only. Cheap (a pass over the
//! capture data, no I/O); skipped while the panel is hidden.

use std::cell::RefCell;

use rawgraph_core::{CaptureInfo, ImageId};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::timeline::{self, GapMap, Scatter, ScatterGrid, ScatterY, Style, Timeline, XAxis, XRow, ZAxis, ZRow, ZSource};
use crate::timeline_filter::{self as tf, FilterView};
use crate::timeline_filter_glue::Active;
use crate::ui_prefs::ViewOptions;
use crate::{Ctx, MainWindow, Shared, TimelineState, TmBubble, TmCell, TmChart, TmGap, TmKey, TmTick};

/// The Timeline view (X = capture time).
pub const TIMELINE: usize = 0;
/// The Scatter view (X against Y, or a histogram of X).
pub const SCATTER: usize = 1;
/// The views' names as the filter chip shows them.
const VIEW_NAMES: [&str; 2] = ["Timeline", "Scatter"];

/// Bin choices of the Timeline view (index = `TimelineState.bin-index`; append only, the index is remembered).
pub const TIME_BINS: [&str; 12] = ["Auto", "1 s", "10 s", "1 min", "5 min", "15 min", "30 min", "1 h", "3 h", "1 d", "1 w", "1 month"];
/// The step of each `TIME_BINS` choice in seconds (0 = Auto).
const TIME_STEPS: [f64; 12] = [0.0, 1.0, 10.0, 60.0, 300.0, 900.0, 1800.0, 3600.0, 10800.0, 86400.0, 604800.0, 2592000.0];

/// Bins across the plot when nothing else decides (an empty or degenerate range).
const BINS: usize = 80;

/// Each view's zoom and hidden legend keys, put aside during Metadata Filter mode.
type Stash = [(Option<(f64, f64)>, Vec<String>); 2];

/// One view's state.
struct ViewState {
    /// Plot size in pixels.
    width: f64,
    height: f64,
    /// Legend keys switched off.
    hidden: Vec<String>,
    /// The zoom along X (transformed units), `None` = fit.
    view: Option<(f64, f64)>,
    /// The data extent along X (transformed, with the chart margin): zoom and pan stay inside it.
    extent: Option<(f64, f64)>,
    /// Bars on screen (the Timeline view; the Scatter view with Y = Images).
    tl: Option<Timeline>,
    /// Bubbles on screen (the Scatter view with an axis as Y).
    scatter: Option<Scatter>,
    /// Gap threshold the bars were drawn with (the Timeline view only; drags map through the same plot).
    threshold: Option<f64>,
    /// Metadata Filter mode with a Choice key: the hover text of each option bar (the chart has no `tl`).
    choice_hover: Option<Vec<String>>,
}

impl Default for ViewState {
    fn default() -> Self {
        ViewState { width: 320.0, height: 120.0, hidden: Vec::new(), view: None, extent: None, tl: None, scatter: None, threshold: None, choice_hover: None }
    }
}

impl ViewState {
    /// The visible X range (transformed) of the chart on screen.
    fn range(&self) -> Option<(f64, f64)> {
        self.tl.as_ref().map(|t| (t.t0, t.t1)).or_else(|| self.scatter.as_ref().map(|s| (s.x.t0, s.x.t1)))
    }

    /// The X value (transformed) at plot fraction `f`, through the mapping the chart is drawn with.
    fn value_at(&self, f: f64) -> Option<f64> {
        if let Some(tl) = self.tl.as_ref() {
            let map = GapMap::new(tl, self.threshold, self.width);
            return Some(tl.value_at(map.position(f)));
        }
        self.scatter.as_ref().map(|s| s.x.at(f))
    }
}

#[derive(Default)]
struct Local {
    /// The user's options (the remembered ones; filter mode never changes them).
    opts: ViewOptions,
    views: [ViewState; 2],
    /// The Timeline view's overview strip (the whole collection).
    overview: Option<Timeline>,
    /// Metadata Filter mode: the views' zoom and hidden keys, put aside while filter mode shows its own chart and
    /// given back when it ends (`None`: not in filter mode).
    stash: Option<Stash>,
    /// The view Metadata Filter mode draws in (`None`: not in filter mode).
    fm_view: Option<usize>,
    /// The view whose drag marks belong to the active range filter, and whether they are a Lanes box.
    marks_view: Option<usize>,
    marks_box: bool,
    /// Bumped on every change of `marks_view` (the views drop marks that are no longer valid).
    epoch: i32,
}

thread_local! {
    static LOCAL: RefCell<Local> = RefCell::new(Local::default());
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// The gap threshold in seconds while the pill switch is on, else None (true time scale). The Timeline view only.
fn threshold(g: &TimelineState<'_>) -> Option<f64> {
    g.get_compress().then(|| f64::from(g.get_compress_threshold()))
}

/// Metadata Filter mode started (`fresh`: entered, or switched to another filter node) or ended
/// (`timeline_filter_glue::begin`): on entering, the views' zoom and hidden keys are put aside (filter mode starts
/// fitted), on leaving they come back unchanged. The user's options are never changed by filter mode (it computes
/// its own, see `timeline_filter::effective`).
pub fn filter_mode_changed(active: bool, fresh: bool) {
    LOCAL.with(|l| {
        let mut l = l.borrow_mut();
        match (active, l.stash.is_some()) {
            (true, false) => {
                let [a, b] = &mut l.views;
                let stash = [(a.view.take(), std::mem::take(&mut a.hidden)), (b.view.take(), std::mem::take(&mut b.hidden))];
                l.stash = Some(stash);
            }
            (true, true) if fresh => {
                for v in &mut l.views {
                    v.view = None;
                }
            }
            (true, true) => {}
            (false, _) => {
                if let Some(stash) = l.stash.take() {
                    for (v, (view, hidden)) in l.views.iter_mut().zip(stash) {
                        v.view = view;
                        v.hidden = hidden;
                    }
                }
            }
        }
    });
}

/// Runs `f` with the bars of the view Metadata Filter mode draws in and the gap mapping they were drawn with
/// (`None` outside filter mode or without a bar chart).
pub fn with_plot<R>(f: impl FnOnce(&Timeline, &GapMap) -> R) -> Option<R> {
    LOCAL.with(|l| {
        let l = l.borrow();
        let v = l.views.get(l.fm_view?)?;
        let tl = v.tl.as_ref()?;
        let gaps = GapMap::new(tl, v.threshold, v.width);
        Some(f(tl, &gaps))
    })
}

/// The remembered options as the views use them (src/ui_prefs.rs).
pub fn view_options() -> ViewOptions {
    LOCAL.with(|l| l.borrow().opts)
}

/// Restores remembered options (start-up, before the first frame): fresh charts, no zoom, all keys shown.
pub fn set_view_options(v: ViewOptions) {
    LOCAL.with(|l| {
        let mut l = l.borrow_mut();
        l.opts = v.sanitized();
        for view in &mut l.views {
            view.view = None;
            view.hidden.clear();
        }
    });
}

/// The images the gallery shows, without the Stats panel's own range filter (the charts keep the whole collection).
fn collection_ids(c: &Ctx) -> Vec<ImageId> {
    let Some(p) = c.app.project.as_ref() else { return Vec::new() };
    let Some(members) = c.app.collection.as_ref().filter(|(node, _)| Some(*node) == c.app.node).map(|(_, m)| m) else { return Vec::new() };
    let mut view = c.app.view.clone();
    view.ids = None;
    view.select(p, members)
}

/// The capture info of `ids` as seen at the viewed node (corrected by Metadata nodes upstream, #130).
fn captures(c: &Ctx, ids: &[ImageId]) -> Vec<CaptureInfo> {
    c.app.captures_at(c.app.node, ids)
}

fn items<'a>(ids: &[ImageId], caps: &'a [CaptureInfo]) -> Vec<(ImageId, &'a CaptureInfo)> {
    ids.iter().copied().zip(caps).collect()
}

/// Breakdown sources (rating, label, folder, keywords), index-aligned with `items(ids, caps)`.
fn z_sources<'a>(c: &'a Ctx, ids: &[ImageId], caps: &'a [CaptureInfo]) -> Vec<ZSource<'a>> {
    let Some(p) = c.app.project.as_ref() else { return Vec::new() };
    ids.iter().zip(caps).filter_map(|(id, cap)| p.image(*id).map(|e| ZSource { cap, rating: e.rating, label: e.color_label, path: Some(e.path.as_path()), keywords: &e.keywords })).collect()
}

/// Recomputes the shown views. Call after every gallery list refresh; does nothing while the panel is hidden.
pub fn recompute(ui: &MainWindow, c: &Ctx) {
    let g = ui.global::<TimelineState>();
    if !ui.get_show_timeline() {
        return;
    }
    // The filter was cleared elsewhere (Clear filters, Esc): drop the chip and the drag marks too.
    if c.app.view.ids.is_none() && !g.get_filter_text().is_empty() {
        g.set_filter_text(SharedString::default());
        set_marks(&g, None, false);
    }
    // Metadata Filter mode (#159, #161): the view that can show the filter's key shows the filter's input over the
    // key, its ranges as bands. The user's own options stay as they are and come back when filter mode ends.
    let fm = crate::timeline_filter_glue::begin(ui, c);
    let fm_kind = fm.as_ref().map_or(FilterView::Controls, |a| a.view);
    let fm_view = fm.as_ref().and_then(|a| tf::view_index(a.view));
    LOCAL.with(|l| l.borrow_mut().fm_view = fm_view);
    let shown = tf::effective(view_options(), fm_kind);
    g.set_tl_visible(shown.timeline);
    g.set_sc_visible(shown.scatter);
    let ids = collection_ids(c);
    let caps = captures(c, &ids);
    let current = c.app.image.and_then(|id| c.app.capture_at(c.app.node, id));
    if shown.timeline {
        let a = fm.as_ref().filter(|_| fm_view == Some(TIMELINE));
        let data = a.map_or((ids.as_slice(), caps.as_slice()), |a| (a.ids.as_slice(), a.caps.as_slice()));
        g.set_tl(timeline_view(&g, c, data, shown, a, current.as_ref()));
    }
    if shown.scatter {
        let a = fm.as_ref().filter(|_| fm_view == Some(SCATTER));
        let data = a.map_or((ids.as_slice(), caps.as_slice()), |a| (a.ids.as_slice(), a.caps.as_slice()));
        g.set_sc(scatter_view(&g, c, data, shown, a, current.as_ref()));
    }
}

/// The Timeline view: images over the capture time, split by the breakdown, Stacked or Lanes, in the chosen time
/// bins (Auto: the finest whose bars are 3 px wide), gaps compressed; the overview strip below it.
fn timeline_view(g: &TimelineState<'_>, c: &Ctx, data: (&[ImageId], &[CaptureInfo]), shown: ViewOptions, fm: Option<&Active>, current: Option<&CaptureInfo>) -> TmChart {
    let (ids, caps) = data;
    let list = items(ids, caps);
    let x = XAxis::Time;
    let (z, style, aggregation) = (shown.tz, shown.style, shown.bin);
    let threshold = threshold(g);
    let (width, view, hidden) = LOCAL.with(|l| {
        let l = l.borrow();
        let v = &l.views[TIMELINE];
        (v.width, v.view, v.hidden.clone())
    });
    let n_bins = timeline::adaptive_bin_count(&list, x, width);
    let fixed = TIME_STEPS.get(aggregation).copied().filter(|s| *s > 0.0);
    let zs = z_sources(c, ids, caps);
    // The overview spans the whole collection; a zoom left over from an earlier collection or zoom step must stay
    // inside it, so the chart never shows empty time before the first or after the last image (#94).
    let overview = timeline::bins(&list, x, ZAxis::None, n_bins);
    let view = view.and_then(|v| timeline::clamp_view((overview.t0, overview.t1), v));
    // Auto (#154): the finest nice step whose bars are at least MIN_BAR_PX wide in the visible range at this plot
    // width, not counting gaps that compression hides; recomputed on every zoom, pan and resize.
    let auto = if aggregation == 0 { timeline::auto_step(x, &overview.times, view.unwrap_or((overview.t0, overview.t1)), threshold, width, timeline::MIN_BAR_PX) } else { None };
    let tl = timeline::bins_z(&list, &zs, x, z, n_bins, view, fixed.or(auto));
    let mut names: Vec<String> = TIME_BINS.iter().map(|s| s.to_string()).collect();
    // Auto names the step it picked ("Auto (5 min)").
    if let (Some(step), true) = (auto, aggregation == 0) {
        names[0] = format!("Auto ({})", timeline::gap_duration(step));
    }
    if let (Some(requested), Some(bin)) = (fixed, tl.bins.first()) {
        let actual = bin.hi - bin.lo;
        if actual > requested * 1.001 {
            names[aggregation] = format!("{} (limited to {})", names[aggregation], timeline::gap_duration(actual));
        }
    }
    g.set_bin_names(model(names.into_iter().map(SharedString::from).collect()));
    let overview_map = GapMap::new(&overview, threshold, width);
    let overview_cells: Vec<TmCell> = timeline::cells(&overview, Style::Stacked)
        .into_iter()
        .map(|cell| TmCell { x: overview_map.x(cell.bin as f64) as f32, y: cell.y, w: (overview_map.x((cell.bin + 1) as f64) - overview_map.x(cell.bin as f64)) as f32, h: cell.h, z: 0 })
        .collect();
    g.set_overview_cells(model(overview_cells));
    let position = |value: f64| overview_map.x(overview.position_of(value)) as f32;
    let range = view.unwrap_or((overview.t0, overview.t1));
    g.set_overview_a(position(range.0));
    g.set_overview_b(position(range.1));
    let map = GapMap::new(&tl, threshold, width);
    // Filter mode: the bars split by range (grey Unmatched) and the ranges as bands over them.
    let tl = match fm {
        Some(a) => crate::timeline_filter_glue::show_axis(g, a, x, &tl, &map),
        None => tl,
    };
    let chart = bars_chart(&tl, &map, style, &hidden, current, fm.is_some());
    LOCAL.with(|l| {
        let mut l = l.borrow_mut();
        l.views[TIMELINE] = ViewState { view, extent: Some((overview.t0, overview.t1)), tl: Some(tl), threshold, ..std::mem::take(&mut l.views[TIMELINE]) };
        l.overview = Some(overview);
    });
    chart
}

/// The Scatter view: X against Y as bubbles, or (Y = Images) a histogram of X with automatic bins; both coloured
/// by the breakdown. Metadata Filter mode on a value key draws the histogram of its key with the ranges as bands;
/// on a key with options, one bar per option.
fn scatter_view(g: &TimelineState<'_>, c: &Ctx, data: (&[ImageId], &[CaptureInfo]), shown: ViewOptions, fm: Option<&Active>, current: Option<&CaptureInfo>) -> TmChart {
    if let Some(a) = fm {
        if let FilterView::Choices(options) = a.view {
            let (chart, hover) = crate::timeline_filter_glue::show_choices(g, a, options);
            with_view(SCATTER, |v| (v.tl, v.scatter, v.extent, v.choice_hover) = (None, None, None, Some(hover)));
            return chart;
        }
    }
    let (ids, caps) = data;
    let list = items(ids, caps);
    let x = shown.x;
    let (width, height, view, hidden) = with_view(SCATTER, |v| (v.width, v.height, v.view, v.hidden.clone()));
    let zs = z_sources(c, ids, caps);
    // The data extent along X (with the chart margin); a zoom stays inside it.
    let probe = timeline::bins(&list, x, ZAxis::None, BINS);
    let extent = (probe.t0, probe.t1);
    let view = if probe.used == 0 { None } else { view.and_then(|v| timeline::clamp_view(extent, v)) };
    let chart = match shown.y {
        ScatterY::Images => {
            let step = timeline::histogram_step(x, view.unwrap_or(extent), width);
            let tl = timeline::bins_z(&list, &zs, x, shown.sz, BINS, view, step);
            let map = GapMap::new(&tl, None, width);
            let tl = match fm {
                Some(a) => crate::timeline_filter_glue::show_axis(g, a, x, &tl, &map),
                None => tl,
            };
            let chart = bars_chart(&tl, &map, Style::Stacked, &hidden, current, fm.is_some());
            with_view(SCATTER, |v| (v.tl, v.scatter, v.threshold) = (Some(tl), None, None));
            chart
        }
        ScatterY::Axis(y) => {
            let sc = timeline::scatter(&list, &zs, (x, y), shown.sz, view.unwrap_or(extent), ScatterGrid { width_px: width, height_px: height });
            let chart = bubbles_chart(&sc, &hidden, current, height);
            with_view(SCATTER, |v| (v.tl, v.scatter, v.threshold) = (None, Some(sc), None));
            chart
        }
    };
    with_view(SCATTER, |v| (v.view, v.extent, v.choice_hover) = (view, Some(extent), None));
    chart
}

/// Runs `f` on view `i`'s state.
fn with_view<R>(i: usize, f: impl FnOnce(&mut ViewState) -> R) -> R {
    LOCAL.with(|l| {
        let mut l = l.borrow_mut();
        f(&mut l.views[i])
    })
}

/// A bar chart (`tl` through `map`) as the view draws it: bars of the shown keys, edges, collapsed gaps, ticks,
/// the current image's marker, count ticks (Stacked), legend, scale and note. `fm`: Metadata Filter mode (keys are
/// ranges; no lanes).
fn bars_chart(tl: &Timeline, map: &GapMap, style: Style, hidden: &[String], current: Option<&CaptureInfo>, fm: bool) -> TmChart {
    let x = tl.x;
    let edges: Vec<f32> = (0..=tl.bins.len()).map(|i| map.x(i as f64) as f32).collect();
    let gaps: Vec<TmGap> = map
        .gaps
        .iter()
        .map(|&(a, b)| {
            let (x0, x1) = (map.x(a as f64), map.x(b as f64));
            let real = tl.edges[b] - tl.edges[a];
            TmGap { x: x0 as f32, w: (x1 - x0) as f32, text: timeline::gap_duration(real).into(), short: timeline::gap_duration_short(real).into() }
        })
        .collect();
    let value = current.and_then(|cap| x.value(cap));
    let marker = value.and_then(|v| {
        let t = if x.is_log() { v.ln() } else { v };
        (t >= tl.t0 && t <= tl.t1).then(|| map.x(tl.position_of(t)) as f32)
    });
    let marker_label = value.map(|v| format!("Current: {}", x.fmt_display(v))).unwrap_or_default();
    let ticks: Vec<TmTick> = timeline::mapped_ticks(tl, map).iter().map(|t| TmTick { frac: t.frac, text: t.label.as_str().into() }).collect();
    let mut visible = tl.clone();
    for bin in &mut visible.bins {
        for (i, count) in bin.counts.iter_mut().enumerate() {
            if hidden.contains(&tl.z_keys[i]) {
                *count = 0;
            }
        }
        bin.total = bin.counts.iter().sum();
    }
    visible.max_total = visible.bins.iter().map(|b| b.total).max().unwrap_or(0);
    let cells: Vec<TmCell> = timeline::cells(&visible, style)
        .into_iter()
        .map(|cell| TmCell { x: map.x(cell.bin as f64) as f32, y: cell.y, w: (map.x((cell.bin + 1) as f64) - map.x(cell.bin as f64)) as f32, h: cell.h, z: cell.z as i32 })
        .collect();
    let keys: Vec<TmKey> = tl.z_keys.iter().enumerate().map(|(i, k)| TmKey { label: k.as_str().into(), z: i as i32, count: tl.z_totals[i] as i32, visible: !hidden.contains(k) }).collect();
    let yt = timeline::y_ticks(visible.max_total);
    let top = yt.last().copied().unwrap_or(1).max(1) as f32;
    let y_ticks: Vec<TmTick> = if style == Style::Stacked { yt.into_iter().map(|n| TmTick { frac: n as f32 / top, text: n.to_string().into() }).collect() } else { Vec::new() };
    let log = if x.is_log() { " · log axis" } else { "" };
    let scale = match style {
        Style::Lanes => format!("one lane per key, max {} / bin{log}", visible.bins.iter().flat_map(|b| b.counts.iter().copied()).max().unwrap_or(0)),
        Style::Stacked => format!("max {} / bin{log}", visible.max_total),
    };
    let note = if tl.used == 0 && tl.missing == 0 {
        "No images".to_owned()
    } else if tl.used == 0 {
        format!("None of the {} images has {}", tl.missing, x.label().to_lowercase())
    } else if tl.missing > 0 {
        format!("{} images · {} without {} (not shown)", tl.used, tl.missing, x.label().to_lowercase())
    } else {
        format!("{} images", tl.used)
    };
    TmChart {
        cells: model(cells),
        keys: model(keys),
        ticks: model(ticks),
        y_ticks: model(y_ticks),
        edges: model(edges),
        gaps: model(gaps),
        bubbles: model(Vec::new()),
        has_marker: marker.is_some(),
        marker: marker.unwrap_or(0.0),
        has_marker_y: false,
        marker_y: 0.0,
        marker_label: marker_label.into(),
        note: note.into(),
        scale_text: if tl.used == 0 { SharedString::default() } else { scale.into() },
        bins: tl.bins.len().max(1) as i32,
        bubble_mode: false,
        lanes: style == Style::Lanes && !fm,
    }
}

/// A bubble chart as the view draws it (bubbles of `hidden` legend keys left out). `current`: the viewed image's
/// capture data (its X / Y point is marked).
fn bubbles_chart(sc: &Scatter, hidden: &[String], current: Option<&CaptureInfo>, height: f64) -> TmChart {
    let max_px = timeline::bubble_max_px(height);
    let keys: Vec<TmKey> = sc.z_keys.iter().enumerate().map(|(i, k)| TmKey { label: k.as_str().into(), z: i as i32, count: sc.z_totals[i] as i32, visible: !hidden.contains(k) }).collect();
    // The size scale stays that of all keys, so hiding one does not inflate the others.
    let bubbles: Vec<TmBubble> = sc
        .bubbles
        .iter()
        .filter(|b| sc.z_keys.get(b.z).is_some_and(|k| !hidden.contains(k)))
        .map(|b| TmBubble { x: b.fx as f32, y: (1.0 - b.fy) as f32, r: timeline::bubble_radius(b.count, sc.max_count, max_px) as f32, z: b.z as i32 })
        .collect();
    let tf_of = |a: XAxis, v: f64| if a.is_log() { v.ln() } else { v };
    let (x, y) = (sc.x.axis, sc.y.axis);
    let marker = current.and_then(|cap| x.value(cap)).map(|v| sc.x.frac(tf_of(x, v))).filter(|f| (0.0..=1.0).contains(f));
    let marker_y = current.and_then(|cap| y.value(cap)).map(|v| 1.0 - sc.y.frac(tf_of(y, v))).filter(|f| (0.0..=1.0).contains(f));
    let marker_label = current.and_then(|cap| x.value(cap).zip(y.value(cap))).map(|(a, b)| format!("Current: {} · {}", x.fmt_display(a), y.fmt_display(b))).unwrap_or_default();
    let tick = |t: &timeline::Tick| TmTick { frac: t.frac, text: t.label.as_str().into() };
    let log = |a: XAxis| if a.is_log() { " (log)" } else { "" };
    let scale = format!("Y: {}{} · bubble area = images, largest {}", y.label(), log(y), sc.max_count);
    let without = format!("without {} or {}", x.label().to_lowercase(), y.label().to_lowercase());
    let note = if sc.used == 0 && sc.missing == 0 {
        "No images".to_owned()
    } else if sc.used == 0 {
        format!("No image in view has both {} and {} ({} {})", x.label().to_lowercase(), y.label().to_lowercase(), sc.missing, without)
    } else if sc.missing > 0 {
        format!("{} images · {} {} (not shown)", sc.used, sc.missing, without)
    } else {
        format!("{} images", sc.used)
    };
    TmChart {
        cells: model(Vec::new()),
        keys: model(keys),
        ticks: model(sc.x.ticks.iter().map(tick).collect()),
        y_ticks: model(sc.y.ticks.iter().map(tick).collect()),
        edges: model(Vec::new()),
        gaps: model(Vec::new()),
        bubbles: model(bubbles),
        has_marker: marker.is_some(),
        marker: marker.unwrap_or(0.0) as f32,
        has_marker_y: marker_y.is_some(),
        marker_y: marker_y.unwrap_or(0.0) as f32,
        marker_label: marker_label.into(),
        note: note.into(),
        scale_text: if sc.used == 0 { SharedString::default() } else { scale.into() },
        bins: 1,
        bubble_mode: true,
        lanes: false,
    }
}

/// Filters the gallery to `ids` (the Stats panel's range filter) with the chip "View: N images · `label`"; the drag
/// marks of `view` stay (`lanes_box`: they are a Lanes box), those of the other view go. An empty selection clears
/// the filter.
fn apply_filter(ui: &MainWindow, c: &mut Ctx, ids: Vec<ImageId>, view: usize, label: &str, lanes_box: bool) {
    if ids.is_empty() {
        clear_filter(ui, c);
        return;
    }
    let text = timeline::filter_chip(VIEW_NAMES[view], ids.len(), label);
    c.app.view.ids = Some(ids.into_iter().collect());
    let g = ui.global::<TimelineState>();
    g.set_filter_text(text.into());
    set_marks(&g, Some(view), lanes_box);
    crate::refresh_gallery(ui, c);
}

/// Which view's drag marks are valid (`None`: none); the other view drops its marks.
fn set_marks(g: &TimelineState<'_>, view: Option<usize>, lanes_box: bool) {
    let epoch = LOCAL.with(|l| {
        let mut l = l.borrow_mut();
        l.marks_view = view;
        l.marks_box = lanes_box && view.is_some();
        l.epoch = l.epoch.wrapping_add(1);
        l.epoch
    });
    g.set_marks_view(view.map_or(-1, |v| v as i32));
    g.set_mark_epoch(epoch);
}

/// Clears the range filter and every drag mark.
fn clear_filter(ui: &MainWindow, c: &mut Ctx) {
    let g = ui.global::<TimelineState>();
    set_marks(&g, None, false);
    g.set_filter_text(SharedString::default());
    if c.app.view.ids.take().is_some() {
        crate::refresh_gallery(ui, c);
    }
}

/// The bubble under the pointer (`px`, `py` in a plot `w` x `h` pixels, y from the top) and its hover text.
fn scatter_hover(px: f32, py: f32, w: f32, h: f32) -> (i32, String) {
    LOCAL.with(|l| {
        let l = l.borrow();
        let Some(sc) = l.views[SCATTER].scatter.as_ref() else { return (-1, String::new()) };
        let hidden = &l.views[SCATTER].hidden;
        // Only drawn bubbles (keys not hidden) can be under the pointer; the index is that of the drawn list.
        let drawn: Vec<timeline::Bubble> = sc.bubbles.iter().filter(|b| sc.z_keys.get(b.z).is_some_and(|k| !hidden.contains(k))).cloned().collect();
        match timeline::bubble_at(&drawn, sc.max_count, (f64::from(px), f64::from(py)), (f64::from(w), f64::from(h))) {
            Some(i) => (i as i32, timeline::bubble_text(sc, &drawn[i])),
            None => (-1, String::new()),
        }
    })
}

fn hover_text(view: usize, bin: i32) -> String {
    LOCAL.with(|l| {
        let l = l.borrow();
        let Some(v) = l.views.get(view) else { return String::new() };
        // Filter mode with a Choice key: one bar per option.
        if let Some(h) = v.choice_hover.as_ref() {
            return usize::try_from(bin).ok().and_then(|i| h.get(i)).cloned().unwrap_or_default();
        }
        let Some(tl) = v.tl.as_ref() else { return String::new() };
        let Some(b) = usize::try_from(bin).ok().and_then(|i| tl.bins.get(i)) else { return String::new() };
        let total: u32 = tl.z_keys.iter().zip(&b.counts).filter(|(k, _)| !v.hidden.contains(k)).map(|(_, n)| *n).sum();
        let range = timeline::range_label(tl, bin as usize, bin as usize);
        if total == 0 {
            return format!("0 images · {range}");
        }
        let mut text = format!("{} image{} · {range}", total, if total == 1 { "" } else { "s" });
        // A breakdown, or the ranges of a Metadata Filter.
        if tl.z != ZAxis::None || l.fm_view == Some(view) {
            let parts: Vec<String> = tl.z_keys.iter().zip(&b.counts).filter(|(k, n)| **n > 0 && !v.hidden.contains(k)).map(|(k, n)| format!("{k} {n}")).collect();
            text.push_str(" · ");
            text.push_str(&parts.join(", "));
        }
        text
    })
}

/// The view index of a callback argument (anything else: the Timeline view).
fn view_of(i: i32) -> usize {
    if i == SCATTER as i32 {
        SCATTER
    } else {
        TIMELINE
    }
}

/// Drops the drag marks after a zoom or pan of `view` (the bins moved; the gallery filter stays).
fn drop_marks_of(ui: &MainWindow, view: usize) {
    if LOCAL.with(|l| l.borrow().marks_view) == Some(view) {
        set_marks(&ui.global::<TimelineState>(), None, false);
    }
}

pub fn install(ui: &MainWindow, ctx: &Shared) {
    let g = ui.global::<TimelineState>();
    let x_names: Vec<SharedString> = timeline::X_MENU.iter().map(|r| match r { XRow::Header(h) => (*h).into(), XRow::Item(x) => x.label().into() }).collect();
    let x_headers: Vec<bool> = timeline::X_MENU.iter().map(|r| matches!(r, XRow::Header(_))).collect();
    g.set_y_names(model(std::iter::once(SharedString::from(ScatterY::Images.label())).chain(x_names.iter().cloned()).collect()));
    g.set_y_headers(model(std::iter::once(false).chain(x_headers.iter().copied()).collect()));
    g.set_x_names(model(x_names));
    g.set_x_headers(model(x_headers));
    let d = ViewOptions::default();
    g.set_x_index(timeline::X_MENU.iter().position(|r| *r == XRow::Item(d.x)).unwrap_or(1) as i32);
    g.set_y_index(timeline::y_menu_row(d.y) as i32);
    g.set_z_names(model(timeline::Z_MENU.iter().map(|r| match r { ZRow::Header(h) => (*h).into(), ZRow::Item(z) => z.label().into() }).collect()));
    g.set_z_headers(model(timeline::Z_MENU.iter().map(|r| matches!(r, ZRow::Header(_))).collect()));
    g.set_threshold_label(timeline::fmt_threshold(f64::from(g.get_compress_threshold())).into());
    let redraw = |ctx: &Shared, weak: &slint::Weak<MainWindow>| {
        if let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) {
            recompute(&ui, &c);
        }
    };
    g.on_toggle_view({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let (marks, now) = LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let toggled = l.opts.toggled(usize::try_from(i).unwrap_or(9));
                l.opts = toggled;
                (l.marks_view, toggled)
            });
            let mut c = ctx.borrow_mut();
            // The filter of a view that was switched off has no marks left to show: it goes too.
            let off = |v: usize| if v == TIMELINE { !now.timeline } else { !now.scatter };
            if marks.is_some_and(off) {
                clear_filter(&ui, &mut c);
            }
            recompute(&ui, &c);
        }
    });
    g.on_toggle_series({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |view, i| {
            let view = view_of(view);
            LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let v = &mut l.views[view];
                let key = match (v.scatter.as_ref(), v.tl.as_ref()) {
                    (Some(sc), _) => usize::try_from(i).ok().and_then(|i| sc.z_keys.get(i)).cloned(),
                    (None, Some(tl)) => usize::try_from(i).ok().and_then(|i| tl.z_keys.get(i)).cloned(),
                    (None, None) => None,
                };
                if let Some(key) = key {
                    if let Some(p) = v.hidden.iter().position(|k| *k == key) {
                        v.hidden.remove(p);
                    } else {
                        v.hidden.push(key);
                    }
                }
            });
            redraw(&ctx, &weak);
        }
    });
    g.on_zoom({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |view, x, delta| {
            let Some(ui) = weak.upgrade() else { return };
            let view = view_of(view);
            LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let v = &mut l.views[view];
                let (Some((t0, t1)), Some(at)) = (v.range(), v.value_at(f64::from(x))) else { return };
                let anchor = (at - t0) / (t1 - t0);
                let zoomed = timeline::zoom_range((t0, t1), anchor, timeline::wheel_zoom_factor(f64::from(delta)));
                let extent = v.extent.unwrap_or(zoomed);
                v.view = timeline::clamp_view(extent, zoomed);
            });
            drop_marks_of(&ui, view);
            if let Ok(c) = ctx.try_borrow() {
                recompute(&ui, &c);
            }
        }
    });
    g.on_pan({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |view, delta| {
            let Some(ui) = weak.upgrade() else { return };
            let view = view_of(view);
            LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let v = &mut l.views[view];
                let Some((t0, t1)) = v.range() else { return };
                let shift = f64::from(delta) * (t1 - t0);
                let panned = (t0 - shift, t1 - shift);
                let extent = v.extent.unwrap_or(panned);
                v.view = timeline::clamp_view(extent, panned);
            });
            drop_marks_of(&ui, view);
            if let Ok(c) = ctx.try_borrow() {
                recompute(&ui, &c);
            }
        }
    });
    g.on_overview_drag({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |mode, from, to| {
            let Some(ui) = weak.upgrade() else { return };
            LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let min_span = l.views[TIMELINE].tl.as_ref().map(|t| (t.t1 - t.t0) / t.bins.len().max(1) as f64).unwrap_or(1.0);
                let (width, range) = (l.views[TIMELINE].width, l.views[TIMELINE].view);
                let Some(overview) = l.overview.as_ref() else { return };
                if overview.bins.is_empty() {
                    return;
                }
                let map = GapMap::new(overview, threshold(&ui.global::<TimelineState>()), width);
                let extent = (overview.t0, overview.t1);
                let value = |x: f32| overview.value_at(map.position(f64::from(x)));
                let range = range.unwrap_or(extent);
                let delta = if mode == 3 { value(to) - (range.0 + range.1) / 2.0 } else { value(to) - value(from) };
                l.views[TIMELINE].view = Some(timeline::navigator_range(extent, range, delta, mode, min_span));
            });
            drop_marks_of(&ui, TIMELINE);
            if let Ok(c) = ctx.try_borrow() {
                recompute(&ui, &c);
            }
        }
    });
    g.on_fit({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |view| {
            LOCAL.with(|l| l.borrow_mut().views[view_of(view)].view = None);
            redraw(&ctx, &weak);
        }
    });
    g.on_hit(move |view, x| {
        LOCAL.with(|l| {
            let l = l.borrow();
            let v = &l.views[view_of(view)];
            if let Some(h) = v.choice_hover.as_ref() {
                let n = h.len().max(1);
                return ((f64::from(x) * n as f64).floor().max(0.0) as usize).min(n - 1) as i32;
            }
            v.tl.as_ref().map_or(0, |tl| (GapMap::new(tl, v.threshold, v.width).position(f64::from(x)).floor() as usize).min(tl.bins.len().saturating_sub(1)) as i32)
        })
    });
    g.on_toggle_compress({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || redraw(&ctx, &weak)
    });
    // Typed threshold ("30s", "1h30m", ...): invalid text leaves the value alone (the box shows it again).
    g.on_threshold_typed({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |text| {
            let Some(ui) = weak.upgrade() else { return };
            let g = ui.global::<TimelineState>();
            if let Some(seconds) = timeline::parse_duration(text.as_str()) {
                g.set_compress_threshold(seconds as f32);
            }
            g.set_threshold_label(timeline::fmt_threshold(f64::from(g.get_compress_threshold())).into());
            if let Ok(c) = ctx.try_borrow() {
                recompute(&ui, &c);
            }
        }
    });
    // Drag / wheel on the box: that many rungs up (positive) or down the ladder.
    g.on_threshold_step({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |steps| {
            let Some(ui) = weak.upgrade() else { return };
            let g = ui.global::<TimelineState>();
            let next = timeline::step_threshold(f64::from(g.get_compress_threshold()), steps);
            g.set_compress_threshold(next as f32);
            g.set_threshold_label(timeline::fmt_threshold(next).into());
            if let Ok(c) = ctx.try_borrow() {
                recompute(&ui, &c);
            }
        }
    });
    g.on_resized({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |view, width, height| {
            if width <= 0.0 || height <= 0.0 {
                return;
            }
            let changed = LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let v = &mut l.views[view_of(view)];
                let changed = (v.width - f64::from(width)).abs() > 0.5 || (v.height - f64::from(height)).abs() > 0.5;
                (v.width, v.height) = (f64::from(width), f64::from(height));
                changed
            });
            if changed {
                redraw(&ctx, &weak);
            }
        }
    });
    g.on_opened({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || redraw(&ctx, &weak)
    });
    g.on_set_bin({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            LOCAL.with(|l| l.borrow_mut().opts.bin = usize::try_from(i).unwrap_or(0));
            redraw(&ctx, &weak);
        }
    });
    // Scatter X: a Y equal to the new X swaps with the old X (X against itself is no scatter).
    g.on_set_x({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(x) = timeline::x_from_menu(usize::try_from(i).unwrap_or(0)) else { return };
            let (opts, marks) = LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let old = l.opts;
                if old.y == ScatterY::Axis(x) {
                    l.opts.y = ScatterY::Axis(old.x);
                }
                l.opts.x = x;
                l.views[SCATTER].view = None;
                l.views[SCATTER].hidden.clear();
                (l.opts, l.marks_view)
            });
            let g = ui.global::<TimelineState>();
            g.set_y_index(timeline::y_menu_row(opts.y) as i32);
            let mut c = ctx.borrow_mut();
            // A range of the old axis means nothing on the new one.
            if marks == Some(SCATTER) {
                clear_filter(&ui, &mut c);
            }
            recompute(&ui, &c);
        }
    });
    // Scatter Y: Images (histogram) or an axis; an axis equal to X swaps with the old Y (or moves X off it).
    g.on_set_y({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(y) = timeline::y_from_menu(usize::try_from(i).unwrap_or(0)) else { return };
            let (opts, marks) = LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let old = l.opts;
                if y == ScatterY::Axis(old.x) {
                    l.opts.x = match old.y {
                        ScatterY::Axis(a) => a,
                        ScatterY::Images => timeline::default_y(old.x),
                    };
                    l.views[SCATTER].view = None;
                }
                l.opts.y = y;
                (l.opts, l.marks_view)
            });
            let g = ui.global::<TimelineState>();
            g.set_x_index(timeline::X_MENU.iter().position(|r| *r == XRow::Item(opts.x)).unwrap_or(1) as i32);
            let mut c = ctx.borrow_mut();
            if marks == Some(SCATTER) {
                clear_filter(&ui, &mut c);
            }
            recompute(&ui, &c);
        }
    });
    g.on_set_z({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            // Rows are looked up in the menu list (headers are not selectable); a stale index changes nothing.
            let Some(z) = timeline::z_from_menu(usize::try_from(i).unwrap_or(0)) else { return };
            let lanes_box = LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                l.opts.tz = z;
                l.views[TIMELINE].hidden.clear();
                l.marks_box
            });
            // A lane box of the old breakdown means nothing on the new one (a plain bin range still does).
            let mut c = ctx.borrow_mut();
            if lanes_box {
                clear_filter(&ui, &mut c);
            }
            recompute(&ui, &c);
        }
    });
    g.on_set_sz({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            let Some(z) = timeline::z_from_menu(usize::try_from(i).unwrap_or(0)) else { return };
            LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                l.opts.sz = z;
                l.views[SCATTER].hidden.clear();
            });
            redraw(&ctx, &weak);
        }
    });
    g.on_set_style({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let style = Style::from_index(usize::try_from(i).unwrap_or(0));
            let lanes_box = LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                l.opts.style = style;
                l.marks_box
            });
            let mut c = ctx.borrow_mut();
            // Stacked has no lanes to show a box on: drop it.
            if style != Style::Lanes && lanes_box {
                clear_filter(&ui, &mut c);
            }
            recompute(&ui, &c);
        }
    });
    // Scatter bubbles: the bubble under the pointer (pixels in the plot, y from the top); -1 = none.
    g.on_scatter_hover({
        let weak = ui.as_weak();
        move |x, y, w, h| {
            let Some(ui) = weak.upgrade() else { return };
            let (i, text) = scatter_hover(x, y, w, h);
            let g = ui.global::<TimelineState>();
            g.set_hover_bubble(i);
            g.set_hover_view(SCATTER as i32);
            g.set_hover_text(text.into());
        }
    });
    // Scatter bubbles: a click (a == b) selects the images of the bubble under it (nothing there: clears the
    // filter); a drag selects every shown image inside the box. Points are fractions of the plot, y from the top.
    g.on_scatter_select({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |x0, y0, x1, y1, w, h| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let click = (x1 - x0).abs() * w < 3.0 && (y1 - y0).abs() * h < 3.0;
            let picked = LOCAL.with(|l| {
                let l = l.borrow();
                let v = &l.views[SCATTER];
                let sc = v.scatter.as_ref()?;
                let ids = collection_ids(&c);
                let caps = captures(&c, &ids);
                let list = items(&ids, &caps);
                let zs = z_sources(&c, &ids, &caps);
                if click {
                    let drawn: Vec<timeline::Bubble> = sc.bubbles.iter().filter(|b| sc.z_keys.get(b.z).is_some_and(|k| !v.hidden.contains(k))).cloned().collect();
                    let b = timeline::bubble_at(&drawn, sc.max_count, (f64::from(x0 * w), f64::from(y0 * h)), (f64::from(w), f64::from(h)))?;
                    let b = &drawn[b];
                    return Some((timeline::ids_in_bubble(&list, &zs, sc, b), timeline::bubble_label(sc, b)));
                }
                let xs = (sc.x.at(f64::from(x0.min(x1))), sc.x.at(f64::from(x0.max(x1))));
                let ys = (sc.y.at(1.0 - f64::from(y0.max(y1))), sc.y.at(1.0 - f64::from(y0.min(y1))));
                Some((timeline::ids_in_scatter(&list, &zs, sc, xs, ys, None, &v.hidden), timeline::xy_label(sc, xs, ys)))
            });
            match picked {
                Some((ids, label)) => apply_filter(&ui, &mut c, ids, SCATTER, &label, false),
                None => clear_filter(&ui, &mut c),
            }
        }
    });
    g.on_hover({
        let weak = ui.as_weak();
        move |view, bin| {
            let Some(ui) = weak.upgrade() else { return };
            let g = ui.global::<TimelineState>();
            let text = hover_text(view_of(view), bin);
            if bin < 0 {
                g.set_hover_bubble(-1);
            }
            g.set_hover_view(if text.is_empty() { -1 } else { view });
            g.set_hover_text(text.into());
        }
    });
    // A dragged range of bins (a plain click: one bin): the Timeline view's time range, or the Scatter view's
    // X range on the Images histogram.
    g.on_range({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |view, a, b| {
            let Some(ui) = weak.upgrade() else { return };
            let view = view_of(view);
            let mut c = ctx.borrow_mut();
            let (a, b) = (usize::try_from(a).unwrap_or(0), usize::try_from(b).unwrap_or(0));
            let picked = LOCAL.with(|l| {
                let l = l.borrow();
                let tl = l.views[view].tl.as_ref()?;
                let ids = collection_ids(&c);
                let caps = captures(&c, &ids);
                let list = items(&ids, &caps);
                let range = timeline::range_label(tl, a, b);
                let label = if view == SCATTER { format!("X: {range}") } else { range };
                Some((timeline::ids_in_bins(&list, tl, a, b), label))
            });
            let Some((ids, label)) = picked else { return };
            apply_filter(&ui, &mut c, ids, view, &label, false);
        }
    });
    // Lanes box (Timeline view): bins a..=b and keys ka..=kb (indices into the legend keys); hidden keys are not
    // drawn, so not picked.
    g.on_box_select({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |a, b, ka, kb| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let to = |i: i32| usize::try_from(i).unwrap_or(0);
            let (bins, keys) = ((to(a), to(b)), (to(ka), to(kb)));
            let picked = LOCAL.with(|l| {
                let l = l.borrow();
                let v = &l.views[TIMELINE];
                let tl = v.tl.as_ref()?;
                let ids = collection_ids(&c);
                let caps = captures(&c, &ids);
                let list = items(&ids, &caps);
                let zs = z_sources(&c, &ids, &caps);
                Some((timeline::ids_in_box(&list, &zs, tl, bins, keys, &v.hidden), timeline::box_label(tl, bins, keys)))
            });
            let Some((ids, label)) = picked else { return };
            apply_filter(&ui, &mut c, ids, TIMELINE, &label, true);
        }
    });
    g.on_clear({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            clear_filter(&ui, &mut c);
        }
    });
}
