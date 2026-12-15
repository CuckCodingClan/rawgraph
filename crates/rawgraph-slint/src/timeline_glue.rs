//! Glue between `timeline.rs` (pure) and the Slint global `TimelineState` (ui/timeline.slint): recomputes the
//! histogram when the gallery list changes, handles the axis pickers, hover, range filter and bin click.
//! UI thread only. Cheap (a pass over the capture data, no I/O); skipped while the panel is hidden.

use std::cell::RefCell;

use rawgraph_core::{CaptureInfo, ImageId};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::timeline::{self, GapMap, Scatter, Style, Timeline, XAxis, XRow, ZAxis, ZRow, ZSource};
use crate::timeline_filter::FilterView;
use crate::ui_prefs::{ViewOptions, DEFAULT_Y};
use crate::{Ctx, MainWindow, Shared, TimelineState, TmBubble, TmCell, TmGap, TmKey, TmTick};

/// The gap threshold in seconds while the pill switch is on, else None (true time scale). The switch, the
/// threshold, the axes, the style and the bin choice are remembered across restarts (src/ui_prefs.rs, #147).
/// The Scatter style (index 2) always shows the true scale: its bubbles sit at their real X. Metadata Filter mode
/// draws stacked bars whatever the user's style is.
fn threshold(g: &TimelineState<'_>) -> Option<f64> {
    (g.get_compress() && (g.get_filter_mode() || g.get_style() != 2)).then(|| f64::from(g.get_compress_threshold()))
}

/// Bin choices of the time axis (index = `TimelineState.bin-index`; append only, the index is remembered).
pub const TIME_BINS: [&str; 12] = ["Auto", "1 s", "10 s", "1 min", "5 min", "15 min", "30 min", "1 h", "3 h", "1 d", "1 w", "1 month"];
/// Bin choices of the value axes (append only).
pub const VALUE_BINS: [&str; 4] = ["Auto", "Fine", "Medium", "Coarse"];

/// Bins across the plot (the Slint side reads the same number from `TimelineState.bins`).
const BINS: usize = 80;

/// The user's zoom (time range) and hidden legend keys, put aside during Metadata Filter mode.
type Stash = (Option<(f64, f64)>, Vec<String>);

struct Local {
    x: XAxis,
    /// Y axis of the Scatter style.
    y: XAxis,
    z: ZAxis,
    style: Style,
    width: f64,
    /// Plot height in pixels (bubble sizes and the Scatter grid).
    height: f64,
    hidden: Vec<String>,
    aggregation: usize,
    view: Option<(f64, f64)>,
    overview: Option<Timeline>,
    tl: Option<Timeline>,
    /// The Scatter chart while that style is shown.
    scatter: Option<Scatter>,
    /// Gap threshold the shown chart was drawn with (the Metadata Filter drags map through the same plot).
    shown_threshold: Option<f64>,
    /// Metadata Filter mode: the user's zoom and hidden legend keys, put aside while filter mode shows its own
    /// chart and given back when it ends (`None`: not in filter mode).
    stash: Option<Stash>,
    /// Metadata Filter mode with a Choice key: the hover text of each option bar (the chart has no `tl`).
    choice_hover: Option<Vec<String>>,
}

thread_local! {
    static LOCAL: RefCell<Local> = const { RefCell::new(Local { x: XAxis::Time, y: DEFAULT_Y, z: ZAxis::None, style: Style::Stacked, width: 320.0, height: 120.0, hidden: Vec::new(), aggregation: 0, view: None, overview: None, tl: None, scatter: None, shown_threshold: None, stash: None, choice_hover: None }) };
}

/// Metadata Filter mode started (`fresh`: entered, or switched to another filter node) or ended
/// (`timeline_filter_glue::begin`): on entering, the user's zoom and hidden keys are put aside (filter mode starts
/// fitted), on leaving they come back unchanged. The user's axis, style, breakdown and bin choice are never changed
/// by filter mode (it computes its own, see `timeline_filter::effective`).
pub fn filter_mode_changed(active: bool, fresh: bool) {
    LOCAL.with(|l| {
        let mut l = l.borrow_mut();
        match (active, l.stash.is_some()) {
            (true, false) => {
                let view = l.view.take();
                let hidden = std::mem::take(&mut l.hidden);
                l.stash = Some((view, hidden));
            }
            (true, true) if fresh => l.view = None,
            (true, true) => {}
            (false, _) => {
                if let Some((view, hidden)) = l.stash.take() {
                    l.view = view;
                    l.hidden = hidden;
                }
            }
        }
    });
}

/// Runs `f` with the chart on screen and the gap mapping it was drawn with (`None` without a bar chart).
pub fn with_plot<R>(f: impl FnOnce(&Timeline, &GapMap) -> R) -> Option<R> {
    LOCAL.with(|l| {
        let l = l.borrow();
        let tl = l.tl.as_ref()?;
        let gaps = GapMap::new(tl, l.shown_threshold, l.width);
        Some(f(tl, &gaps))
    })
}

/// The remembered options as the chart uses them: x and y axis, breakdown, style, bin choice (src/ui_prefs.rs).
pub fn view_options() -> ViewOptions {
    LOCAL.with(|l| {
        let l = l.borrow();
        ViewOptions { x: l.x, y: l.y, z: l.z, style: l.style, bin: l.aggregation }
    })
}

/// Restores remembered options (start-up, before the first frame): a fresh chart, no zoom, all keys shown.
pub fn set_view_options(v: ViewOptions) {
    LOCAL.with(|l| {
        let mut l = l.borrow_mut();
        l.x = v.x;
        l.y = v.y;
        l.z = v.z;
        l.style = v.style;
        l.aggregation = v.bin;
        l.view = None;
        l.hidden.clear();
    });
}

/// The images the gallery shows, without the Timeline's own range filter (the chart keeps the whole collection).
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

/// Recomputes the chart and shows it. Call after every gallery list refresh; does nothing while the panel is hidden.
pub fn recompute(ui: &MainWindow, c: &Ctx) {
    let g = ui.global::<TimelineState>();
    if !ui.get_show_timeline() {
        return;
    }
    // The filter was cleared elsewhere (Clear filters, Esc): drop the drag marker too.
    if c.app.view.ids.is_none() && (g.get_sel_a() >= 0 || !g.get_filter_text().is_empty()) {
        clear_marker(&g);
        g.set_filter_text("".into());
    }
    // Metadata Filter mode (#159): the filter's input over the filter's key, its ranges as bands. The user's own
    // options stay as they are and come back when filter mode ends (`timeline_filter::effective`).
    let fm = crate::timeline_filter_glue::begin(ui, c);
    let fm_axis = fm.as_ref().and_then(|a| match a.view {
        FilterView::Axis(x) => Some(x),
        _ => None,
    });
    if let Some(a) = fm.as_ref() {
        if let FilterView::Choices(options) = a.view {
            let hover = crate::timeline_filter_glue::show_choices(&g, a, options);
            LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                l.tl = None;
                l.scatter = None;
                l.overview = None;
                l.choice_hover = Some(hover);
            });
            return;
        }
    }
    LOCAL.with(|l| l.borrow_mut().choice_hover = None);
    let (ids, caps) = match fm.as_ref() {
        Some(a) => (a.ids.clone(), a.caps.clone()),
        None => {
            let ids = collection_ids(c);
            let caps = captures(c, &ids);
            (ids, caps)
        }
    };
    let list = items(&ids, &caps);
    let user = view_options();
    let shown = crate::timeline_filter::effective(user, fm_axis);
    let (x, y, z, style, aggregation) = (shown.x, shown.y, shown.z, shown.style, shown.bin);
    let (width, height, view) = LOCAL.with(|l| {
        let l = l.borrow();
        (l.width, l.height, l.view)
    });
    let n_bins = timeline::adaptive_bin_count(&list, x, width);
    let steps = [0.0, 1.0, 10.0, 60.0, 300.0, 900.0, 1800.0, 3600.0, 10800.0, 86400.0, 604800.0, 2592000.0];
    let fixed = if x == XAxis::Time { steps.get(aggregation).copied().filter(|s| *s > 0.0) } else { None };
    let zs = z_sources(c, &ids, &caps);
    // The overview spans the whole collection; a zoom left over from an earlier collection or zoom step must stay
    // inside it, so the chart never shows empty time before the first or after the last image (#94).
    let overview = timeline::bins(&list, x, ZAxis::None, n_bins);
    let view = view.and_then(|v| timeline::clamp_view((overview.t0, overview.t1), v));
    LOCAL.with(|l| l.borrow_mut().view = view);
    // Auto (#154): the finest nice step whose bars are at least MIN_BAR_PX wide in the visible range at this plot
    // width, not counting gaps that compression hides; recomputed on every zoom, pan and resize. The value axes'
    // Fine / Medium / Coarse use the same rule with other bar widths.
    let min_px = if x == XAxis::Time { (aggregation == 0).then_some(timeline::MIN_BAR_PX) } else { timeline::value_bin_px(aggregation) };
    let auto = min_px.and_then(|px| timeline::auto_step(x, &overview.times, view.unwrap_or((overview.t0, overview.t1)), threshold(&g), width, px));
    let tl = timeline::bins_z(&list, &zs, x, z, n_bins, view, fixed.or(auto));
    let mut names: Vec<String> = if x == XAxis::Time { TIME_BINS.iter().map(|s| s.to_string()).collect() } else { VALUE_BINS.iter().map(|s| s.to_string()).collect() };
    // Auto on the time axis names the step it picked ("Auto (5 min)").
    if let (Some(step), true) = (auto, x == XAxis::Time && aggregation == 0) {
        names[0] = format!("Auto ({})", timeline::gap_duration(step));
    }
    if let (Some(requested), Some(bin)) = (fixed, tl.bins.first()) {
        let actual = bin.hi - bin.lo;
        if actual > requested * 1.001 { names[aggregation] = format!("{} (limited to {})", names[aggregation], timeline::gap_duration(actual)); }
    }
    g.set_bin_names(ModelRc::new(VecModel::from(names.into_iter().map(slint::SharedString::from).collect::<Vec<_>>())));
    let overview_map = timeline::GapMap::new(&overview, threshold(&g), width);
    let overview_cells: Vec<TmCell> = timeline::cells(&overview, Style::Stacked).into_iter().map(|cell| TmCell {
        x: overview_map.x(cell.bin as f64) as f32, y: cell.y,
        w: (overview_map.x((cell.bin + 1) as f64) - overview_map.x(cell.bin as f64)) as f32,
        h: cell.h, z: 0,
    }).collect();
    g.set_overview_cells(ModelRc::new(VecModel::from(overview_cells)));
    let position = |value: f64| overview_map.x(overview.position_of(value)) as f32;
    let range = view.unwrap_or((overview.t0, overview.t1));
    g.set_overview_a(position(range.0));
    g.set_overview_b(position(range.1));
    LOCAL.with(|l| l.borrow_mut().overview = Some(overview));
    let map = timeline::GapMap::new(&tl, threshold(&g), width);
    LOCAL.with(|l| l.borrow_mut().shown_threshold = threshold(&g));
    // Filter mode: the bars split by range (grey Unmatched) and the ranges as bands over them.
    let tl = match fm.as_ref() {
        Some(a) if fm_axis.is_some() => crate::timeline_filter_glue::show_axis(&g, a, x, &tl, &map),
        _ => tl,
    };
    g.set_edges(ModelRc::new(VecModel::from((0..=tl.bins.len()).map(|i| map.x(i as f64) as f32).collect::<Vec<_>>())));
    let gaps: Vec<TmGap> = map.gaps.iter().map(|&(a, b)| {
        let (x0, x1) = (map.x(a as f64), map.x(b as f64));
        let real = tl.edges[b] - tl.edges[a];
        TmGap { x: x0 as f32, w: (x1 - x0) as f32, text: timeline::gap_duration(real).into(), short: timeline::gap_duration_short(real).into() }
    }).collect();
    g.set_gaps(ModelRc::new(VecModel::from(gaps)));
    let marker = c.app.image.and_then(|id| c.app.capture_at(c.app.node, id)).and_then(|cap| x.value(&cap)).and_then(|value| {
        let t = if x.is_log() { value.ln() } else { value };
        (t >= tl.t0 && t <= tl.t1).then(|| map.x(tl.position_of(t)) as f32)
    }).unwrap_or(-1.0);
    g.set_marker(marker);
    let marker_label = c.app.image.and_then(|id| c.app.capture_at(c.app.node, id)).and_then(|cap| x.value(&cap)).map(|v| format!("Current: {}", x.fmt(v))).unwrap_or_default();
    g.set_marker_label(marker_label.into());
    g.set_bins(tl.bins.len().max(1) as i32);
    let hidden = LOCAL.with(|l| l.borrow().hidden.clone());
    let ticks: Vec<TmTick> = timeline::mapped_ticks(&tl, &map).iter().map(|t| TmTick { frac: t.frac, text: t.label.as_str().into() }).collect();
    g.set_ticks(ModelRc::new(VecModel::from(ticks)));
    if style == Style::Scatter {
        // A chosen bin size sets the X grid; Auto lets the Scatter pick its own (cells of a few pixels).
        let x_step = if aggregation == 0 { None } else { fixed.or(auto) };
        let grid = timeline::ScatterGrid { width_px: width, height_px: height, x_step };
        let sc = timeline::scatter(&list, &zs, (x, y), z, (tl.t0, tl.t1), grid);
        let current = c.app.image.and_then(|id| c.app.capture_at(c.app.node, id));
        show_scatter(&g, sc, &hidden, current.as_ref(), height);
        LOCAL.with(|l| l.borrow_mut().tl = Some(tl));
        return;
    }
    LOCAL.with(|l| l.borrow_mut().scatter = None);
    g.set_bubbles(ModelRc::new(VecModel::from(Vec::<TmBubble>::new())));
    g.set_y_grid(ModelRc::new(VecModel::from(Vec::<TmTick>::new())));
    g.set_marker_y(-1.0);
    let mut visible_tl = tl.clone();
    for bin in &mut visible_tl.bins {
        for (i, count) in bin.counts.iter_mut().enumerate() {
            if hidden.contains(&tl.z_keys[i]) { *count = 0; }
        }
        bin.total = bin.counts.iter().sum();
    }
    visible_tl.max_total = visible_tl.bins.iter().map(|b| b.total).max().unwrap_or(0);
    let cells: Vec<TmCell> = timeline::cells(&visible_tl, style)
        .into_iter()
        .map(|cell| TmCell { x: map.x(cell.bin as f64) as f32, y: cell.y, w: (map.x((cell.bin + 1) as f64) - map.x(cell.bin as f64)) as f32, h: cell.h, z: cell.z as i32 })
        .collect();
    g.set_cells(ModelRc::new(VecModel::from(cells)));
    let keys: Vec<TmKey> = tl.z_keys.iter().enumerate().map(|(i, k)| TmKey { label: k.as_str().into(), z: i as i32, count: tl.z_totals[i] as i32, visible: !hidden.contains(k) }).collect();
    g.set_keys(ModelRc::new(VecModel::from(keys)));
    let yt = timeline::y_ticks(visible_tl.max_total);
    let top = yt.last().copied().unwrap_or(1) as f32;
    let yt: Vec<TmTick> = if style == Style::Stacked { yt.into_iter().map(|n| TmTick { frac: n as f32 / top, text: n.to_string().into() }).collect() } else { Vec::new() };
    g.set_y_ticks(ModelRc::new(VecModel::from(yt)));
    let scale = match style {
        Style::Lanes => format!("one lane per key, max {} / bin{}", visible_tl.bins.iter().flat_map(|b| b.counts.iter().copied()).max().unwrap_or(0), if x.is_log() { " · log axis" } else { "" }),
        _ => format!("max {} / bin{}", visible_tl.max_total, if x.is_log() { " · log axis" } else { "" }),
    };
    g.set_scale_text(if tl.used == 0 { "".into() } else { scale.into() });
    let note = if tl.used == 0 && tl.missing == 0 {
        "No images".to_owned()
    } else if tl.used == 0 {
        format!("None of the {} images has {}", tl.missing, x.label().to_lowercase())
    } else if tl.missing > 0 {
        format!("{} images · {} without {} (not shown)", tl.used, tl.missing, x.label().to_lowercase())
    } else {
        format!("{} images", tl.used)
    };
    g.set_note(note.into());
    LOCAL.with(|l| l.borrow_mut().tl = Some(tl));
}

/// Shows the Scatter chart `sc` (bubbles of `hidden` legend keys left out) and keeps it for hover and selection.
/// `current`: the viewed image's capture data (its X/Y point is marked).
fn show_scatter(g: &TimelineState<'_>, mut sc: Scatter, hidden: &[String], current: Option<&CaptureInfo>, height: f64) {
    let max_px = timeline::bubble_max_px(height);
    let keys: Vec<TmKey> = sc.z_keys.iter().enumerate().map(|(i, k)| TmKey { label: k.as_str().into(), z: i as i32, count: sc.z_totals[i] as i32, visible: !hidden.contains(k) }).collect();
    g.set_keys(ModelRc::new(VecModel::from(keys)));
    // The size scale stays that of all keys, so hiding one does not inflate the others.
    let z_keys = sc.z_keys.clone();
    sc.bubbles.retain(|b| z_keys.get(b.z).is_some_and(|k| !hidden.contains(k)));
    let bubbles: Vec<TmBubble> = sc
        .bubbles
        .iter()
        .map(|b| TmBubble { x: b.fx as f32, y: (1.0 - b.fy) as f32, r: timeline::bubble_radius(b.count, sc.max_count, max_px) as f32, z: b.z as i32 })
        .collect();
    g.set_bubbles(ModelRc::new(VecModel::from(bubbles)));
    g.set_cells(ModelRc::new(VecModel::from(Vec::<TmCell>::new())));
    g.set_y_ticks(ModelRc::new(VecModel::from(Vec::<TmTick>::new())));
    g.set_y_grid(ModelRc::new(VecModel::from(sc.y.ticks.iter().map(|t| TmTick { frac: t.frac, text: t.label.as_str().into() }).collect::<Vec<_>>())));
    let marker_y = current
        .and_then(|cap| sc.y.axis.value(cap))
        .map(|v| if sc.y.axis.is_log() { v.ln() } else { v })
        .map(|t| 1.0 - sc.y.frac(t))
        .filter(|f| (0.0..=1.0).contains(f))
        .unwrap_or(-1.0);
    g.set_marker_y(marker_y as f32);
    let (x, y) = (sc.x.axis, sc.y.axis);
    let log = |a: XAxis| if a.is_log() { " (log)" } else { "" };
    let scale = format!("Y: {}{} · bubble area = images, largest {}", y.label(), log(y), sc.max_count);
    g.set_scale_text(if sc.used == 0 { "".into() } else { scale.into() });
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
    g.set_note(note.into());
    LOCAL.with(|l| l.borrow_mut().scatter = Some(sc));
}

/// Filters the gallery to `ids` (the Timeline's range filter) with the chip text "N images, `label`"; an empty
/// selection clears the filter.
fn apply_filter(ui: &MainWindow, c: &mut Ctx, ids: Vec<ImageId>, label: &str) {
    if ids.is_empty() {
        clear_filter(ui, c);
        return;
    }
    let text = format!("{} images, {label}", ids.len());
    c.app.view.ids = Some(ids.into_iter().collect());
    ui.global::<TimelineState>().set_filter_text(text.into());
    crate::refresh_gallery(ui, c);
}

/// The bubble under the pointer (`px`, `py` in a plot `w` x `h` pixels, y from the top) and its hover text.
fn scatter_hover(px: f32, py: f32, w: f32, h: f32) -> (i32, String) {
    LOCAL.with(|l| {
        let l = l.borrow();
        let Some(sc) = l.scatter.as_ref() else { return (-1, String::new()) };
        match timeline::bubble_at(&sc.bubbles, sc.max_count, (f64::from(px), f64::from(py)), (f64::from(w), f64::from(h))) {
            Some(i) => (i as i32, timeline::bubble_text(sc, &sc.bubbles[i])),
            None => (-1, String::new()),
        }
    })
}

fn hover_text(bin: i32) -> String {
    LOCAL.with(|l| {
        let l = l.borrow();
        // Filter mode with a Choice key: one bar per option.
        if let Some(h) = l.choice_hover.as_ref() {
            return usize::try_from(bin).ok().and_then(|i| h.get(i)).cloned().unwrap_or_default();
        }
        let Some(tl) = l.tl.as_ref() else { return String::new() };
        let Some(b) = usize::try_from(bin).ok().and_then(|i| tl.bins.get(i)) else { return String::new() };
        let total: u32 = tl.z_keys.iter().zip(&b.counts).filter(|(k, _)| !l.hidden.contains(k)).map(|(_, n)| *n).sum();
        if total == 0 {
            return format!("0 images · {}", timeline::range_label(tl, bin as usize, bin as usize));
        }
        let mut text = format!("{} image{} · {}", total, if total == 1 { "" } else { "s" }, timeline::range_label(tl, bin as usize, bin as usize));
        // A breakdown, or the ranges of a Metadata Filter (filter mode keeps the user's options in `stash`).
        if tl.z != ZAxis::None || l.stash.is_some() {
            let parts: Vec<String> = tl.z_keys.iter().zip(&b.counts).filter(|(k, n)| **n > 0 && !l.hidden.contains(k)).map(|(k, n)| format!("{k} {n}")).collect();
            text.push_str(" · ");
            text.push_str(&parts.join(", "));
        }
        text
    })
}

/// Drops the drag marker (bins and, in Lanes, the lane range; the Scatter box).
fn clear_marker(g: &TimelineState<'_>) {
    g.set_sel_a(-1);
    g.set_sel_b(-1);
    g.set_scatter_box(false);
    g.set_sel_lane_a(-1);
    g.set_sel_lane_b(-1);
}

/// Clears the range filter and the drag marker.
fn clear_filter(ui: &MainWindow, c: &mut Ctx) {
    let g = ui.global::<TimelineState>();
    clear_marker(&g);
    g.set_filter_text("".into());
    if c.app.view.ids.take().is_some() {
        crate::refresh_gallery(ui, c);
    }
}

pub fn install(ui: &MainWindow, ctx: &Shared) {
    let g = ui.global::<TimelineState>();
    g.set_x_names(ModelRc::new(VecModel::from(timeline::X_MENU.iter().map(|r| match r { XRow::Header(h) => (*h).into(), XRow::Item(x) => x.label().into() }).collect::<Vec<slint::SharedString>>())));
    g.set_x_headers(ModelRc::new(VecModel::from(timeline::X_MENU.iter().map(|r| matches!(r, XRow::Header(_))).collect::<Vec<bool>>())));
    g.set_x_index(timeline::X_MENU.iter().position(|r| *r == XRow::Item(XAxis::Time)).unwrap_or(1) as i32);
    g.set_y_index(timeline::X_MENU.iter().position(|r| *r == XRow::Item(DEFAULT_Y)).unwrap_or(2) as i32);
    g.set_z_names(ModelRc::new(VecModel::from(timeline::Z_MENU.iter().map(|r| match r { ZRow::Header(h) => (*h).into(), ZRow::Item(z) => z.label().into() }).collect::<Vec<slint::SharedString>>())));
    g.set_z_headers(ModelRc::new(VecModel::from(timeline::Z_MENU.iter().map(|r| matches!(r, ZRow::Header(_))).collect::<Vec<bool>>())));
    g.set_bins(BINS as i32);
    g.set_threshold_label(timeline::fmt_threshold(f64::from(g.get_compress_threshold())).into());
    g.on_toggle_series({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let key = match l.scatter.as_ref() {
                    // Scatter has its own legend (images with both values).
                    Some(sc) => usize::try_from(i).ok().and_then(|i| sc.z_keys.get(i)).cloned(),
                    None => l.tl.as_ref().and_then(|tl| usize::try_from(i).ok().and_then(|i| tl.z_keys.get(i))).cloned(),
                };
                if let Some(key) = key {
                    if let Some(i) = l.hidden.iter().position(|k| *k == key) { l.hidden.remove(i); }
                    else { l.hidden.push(key); }
                }
            });
            if let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) { recompute(&ui, &c); }
        }
    });
    g.on_zoom({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |x, delta| {
            let Some(ui) = weak.upgrade() else { return };
            LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let Some(tl) = l.tl.as_ref() else { return };
                let map = timeline::GapMap::new(tl, threshold(&ui.global::<TimelineState>()), l.width);
                let anchor = (tl.value_at(map.position(f64::from(x))) - tl.t0) / (tl.t1 - tl.t0);
                let view = timeline::zoom_range((tl.t0, tl.t1), anchor, timeline::wheel_zoom_factor(f64::from(delta)));
                let extent = l.overview.as_ref().map(|o| (o.t0, o.t1)).unwrap_or(view);
                l.view = timeline::clamp_view(extent, view);
            });
            clear_marker(&ui.global::<TimelineState>());
            if let Ok(c) = ctx.try_borrow() { recompute(&ui, &c); }
        }
    });
    g.on_pan({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |delta| {
            let Some(ui) = weak.upgrade() else { return };
            LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let Some(tl) = l.tl.as_ref() else { return };
                let shift = f64::from(delta) * (tl.t1 - tl.t0);
                let view = (tl.t0 - shift, tl.t1 - shift);
                let extent = l.overview.as_ref().map(|o| (o.t0, o.t1)).unwrap_or(view);
                l.view = timeline::clamp_view(extent, view);
            });
            clear_marker(&ui.global::<TimelineState>());
            if let Ok(c) = ctx.try_borrow() { recompute(&ui, &c); }
        }
    });
    g.on_overview_drag({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |mode, from, to| {
            let Some(ui) = weak.upgrade() else { return };
            LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let Some(overview) = l.overview.as_ref() else { return };
                if overview.bins.is_empty() { return; }
                let map = timeline::GapMap::new(overview, threshold(&ui.global::<TimelineState>()), l.width);
                let extent = (overview.t0, overview.t1);
                let value = |x: f32| overview.value_at(map.position(f64::from(x)));
                let range = l.view.unwrap_or(extent);
                let min_span = l.tl.as_ref().map(|t| (t.t1 - t.t0) / t.bins.len().max(1) as f64).unwrap_or(1.0);
                let delta = if mode == 3 { value(to) - (range.0 + range.1) / 2.0 } else { value(to) - value(from) };
                l.view = Some(timeline::navigator_range(extent, range, delta, mode, min_span));
            });
            if let Ok(c) = ctx.try_borrow() { recompute(&ui, &c); }
        }
    });
    g.on_fit({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            LOCAL.with(|l| l.borrow_mut().view = None);
            if let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) { recompute(&ui, &c); }
        }
    });
    g.on_hit({
        let weak = ui.as_weak();
        move |x| {
            let threshold = weak.upgrade().and_then(|ui| threshold(&ui.global::<TimelineState>()));
            LOCAL.with(|l| {
                let l = l.borrow();
                if let Some(h) = l.choice_hover.as_ref() {
                    let n = h.len().max(1);
                    return ((f64::from(x) * n as f64).floor().max(0.0) as usize).min(n - 1) as i32;
                }
                l.tl.as_ref().map(|tl| (timeline::GapMap::new(tl, threshold, l.width).position(f64::from(x)).floor() as usize).min(tl.bins.len().saturating_sub(1)) as i32).unwrap_or(0)
            })
        }
    });
    g.on_toggle_compress({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || { if let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) { recompute(&ui, &c); } }
    });
    // Typed threshold ("30s", "1h30m", ...): invalid text leaves the value alone (the box shows it again).
    g.on_threshold_typed({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |text| {
            let Some(ui) = weak.upgrade() else { return };
            let g = ui.global::<TimelineState>();
            if let Some(seconds) = timeline::parse_duration(text.as_str()) { g.set_compress_threshold(seconds as f32); }
            g.set_threshold_label(timeline::fmt_threshold(f64::from(g.get_compress_threshold())).into());
            if let Ok(c) = ctx.try_borrow() { recompute(&ui, &c); }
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
            if let Ok(c) = ctx.try_borrow() { recompute(&ui, &c); }
        }
    });
    g.on_resized({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |width| {
            if width <= 0.0 { return; }
            LOCAL.with(|l| l.borrow_mut().width = f64::from(width));
            let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) else { return };
            recompute(&ui, &c);
        }
    });
    g.on_opened({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) else { return };
            recompute(&ui, &c);
        }
    });
    g.on_set_bin({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            LOCAL.with(|l| l.borrow_mut().aggregation = i.max(0) as usize);
            if let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) { recompute(&ui, &c); }
        }
    });
    g.on_set_x({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(x) = timeline::x_from_menu(i.max(0) as usize) else { return };
            let mut c = ctx.borrow_mut();
            LOCAL.with(|l| { let mut l = l.borrow_mut(); l.x = x; l.view = None; l.aggregation = 0; });
            ui.global::<TimelineState>().set_bin_index(0);
            // A bin range of the old axis means nothing on the new one.
            clear_filter(&ui, &mut c);
            recompute(&ui, &c);
        }
    });
    g.on_set_z({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            // Rows are looked up in the menu list (headers are not selectable); a stale index changes nothing.
            let Some(z) = timeline::z_from_menu(i.max(0) as usize) else { return };
            LOCAL.with(|l| { let mut l = l.borrow_mut(); l.z = z; l.hidden.clear(); });
            // A lane box of the old breakdown means nothing on the new one (a plain bin range still does).
            let mut c = ctx.borrow_mut();
            if ui.global::<TimelineState>().get_sel_lane_a() >= 0 { clear_filter(&ui, &mut c); }
            recompute(&ui, &c);
        }
    });
    g.on_set_style({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let style = Style::from_index(i.max(0) as usize);
            let old = LOCAL.with(|l| std::mem::replace(&mut l.borrow_mut().style, style));
            let mut c = ctx.borrow_mut();
            let g = ui.global::<TimelineState>();
            // Stacked has no lanes to show a box on: drop it. A Scatter box (X and Y) means nothing on the bars
            // and a bin range nothing on the bubbles: switching to or from Scatter drops the filter.
            let scatter_switch = (old == Style::Scatter) != (style == Style::Scatter);
            if (style != Style::Lanes && g.get_sel_lane_a() >= 0) || (scatter_switch && !g.get_filter_text().is_empty()) { clear_filter(&ui, &mut c); }
            g.set_scatter_box(false);
            recompute(&ui, &c);
        }
    });
    g.on_set_y({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(y) = timeline::x_from_menu(i.max(0) as usize) else { return };
            LOCAL.with(|l| l.borrow_mut().y = y);
            // A box of the old Y axis means nothing on the new one.
            let mut c = ctx.borrow_mut();
            if ui.global::<TimelineState>().get_scatter_box() { clear_filter(&ui, &mut c); }
            recompute(&ui, &c);
        }
    });
    g.on_resized_height({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |height| {
            if height <= 0.0 { return; }
            let changed = LOCAL.with(|l| {
                let mut l = l.borrow_mut();
                let changed = (l.height - f64::from(height)).abs() > 0.5;
                l.height = f64::from(height);
                changed && l.style == Style::Scatter
            });
            if !changed { return; }
            let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) else { return };
            recompute(&ui, &c);
        }
    });
    // Scatter: the bubble under the pointer (pixels in the plot, y from the top); -1 = none.
    g.on_scatter_hover({
        let weak = ui.as_weak();
        move |x, y, w, h| {
            let Some(ui) = weak.upgrade() else { return };
            let (i, text) = scatter_hover(x, y, w, h);
            let g = ui.global::<TimelineState>();
            g.set_hover_bubble(i);
            g.set_hover_text(text.into());
        }
    });
    // Scatter: a click (a == b) selects the images of the bubble under it (nothing there: clears the filter); a drag
    // selects every shown image inside the box. Points are fractions of the plot, y from the top.
    g.on_scatter_select({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |x0, y0, x1, y1, w, h| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let click = (x1 - x0).abs() * w < 3.0 && (y1 - y0).abs() * h < 3.0;
            let picked = LOCAL.with(|l| {
                let l = l.borrow();
                let sc = l.scatter.as_ref()?;
                let ids = collection_ids(&c);
                let caps = captures(&c, &ids);
                let list = items(&ids, &caps);
                let zs = z_sources(&c, &ids, &caps);
                if click {
                    let b = timeline::bubble_at(&sc.bubbles, sc.max_count, (f64::from(x0 * w), f64::from(y0 * h)), (f64::from(w), f64::from(h)))?;
                    let b = &sc.bubbles[b];
                    return Some((timeline::ids_in_bubble(&list, &zs, sc, b), timeline::bubble_label(sc, b)));
                }
                let xs = (sc.x.at(f64::from(x0.min(x1))), sc.x.at(f64::from(x0.max(x1))));
                let ys = (sc.y.at(1.0 - f64::from(y0.max(y1))), sc.y.at(1.0 - f64::from(y0.min(y1))));
                let label = format!("{} · {}", sc.x.range_text(xs), sc.y.range_text(ys));
                Some((timeline::ids_in_scatter(&list, &zs, sc, xs, ys, None, &l.hidden), label))
            });
            let g = ui.global::<TimelineState>();
            let Some((ids, label)) = picked else {
                g.set_scatter_box(false);
                clear_filter(&ui, &mut c);
                return;
            };
            // The box stays drawn while the gallery is filtered to it (a click: no box, the bubble is the mark).
            g.set_scatter_box(!click && !ids.is_empty());
            apply_filter(&ui, &mut c, ids, &label);
        }
    });
    g.on_hover({
        let weak = ui.as_weak();
        move |bin| {
            let Some(ui) = weak.upgrade() else { return };
            ui.global::<TimelineState>().set_hover_text(hover_text(bin).into());
        }
    });
    g.on_range({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |a, b| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let (a, b) = (a.max(0) as usize, b.max(0) as usize);
            let picked = LOCAL.with(|l| {
                let l = l.borrow();
                let tl = l.tl.as_ref()?;
                let ids = collection_ids(&c);
                let caps = captures(&c, &ids);
                let list = items(&ids, &caps);
                Some((timeline::ids_in_bins(&list, tl, a, b), timeline::range_label(tl, a, b)))
            });
            let Some((ids, label)) = picked else { return };
            apply_filter(&ui, &mut c, ids, &label);
        }
    });
    // Lanes box: bins a..=b and keys ka..=kb (indices into the legend keys); hidden keys are not drawn, so not picked.
    g.on_box_select({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |a, b, ka, kb| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let (bins, keys) = ((a.max(0) as usize, b.max(0) as usize), (ka.max(0) as usize, kb.max(0) as usize));
            let picked = LOCAL.with(|l| {
                let l = l.borrow();
                let tl = l.tl.as_ref()?;
                let ids = collection_ids(&c);
                let caps = captures(&c, &ids);
                let list = items(&ids, &caps);
                let zs = z_sources(&c, &ids, &caps);
                Some((timeline::ids_in_box(&list, &zs, tl, bins, keys, &l.hidden), timeline::box_label(tl, bins, keys)))
            });
            let Some((ids, label)) = picked else { return };
            apply_filter(&ui, &mut c, ids, &label);
        }
    });
    g.on_bin_click({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |bin| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let first = LOCAL.with(|l| l.borrow().tl.as_ref().and_then(|tl| tl.bins.get(usize::try_from(bin).ok()?)?.first));
            let Some(id) = first else { return };
            if let Some(index) = c.rows.iter().position(|r| *r == id) {
                crate::select_row(&ui, &mut c, index);
            }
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
