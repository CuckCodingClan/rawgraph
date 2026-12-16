//! Glue of the Metadata Filter mode of the Timeline (`timeline_filter.rs` is the pure part): while a Metadata
//! Filter is selected, the Timeline shows the filter's INPUT collection over the filter's key with every range as
//! a coloured band (or, for keys with a fixed option list, one bar per option). Drags on the plot create, resize
//! and move ranges; each drag writes the node's range table live (Controls rows follow) and records ONE undo step
//! on release. `timeline_glue::recompute` calls [`begin`] and [`show_axis`] / [`show_choices`]; the callbacks are
//! installed by [`install`]. UI thread only.

use std::cell::RefCell;

use rawgraph_core::edited_content;
use rawgraph_core::{CaptureInfo, ImageId, KeyValue, Measure, Mode, NamedRange, NodeData, NodeId, NodeKind};
use slint::{Color, ComponentHandle, ModelRc, SharedString, VecModel};

use crate::source_controls::ranges_logic;
use crate::timeline::{self, GapMap, Timeline, XAxis};
use crate::timeline_filter::{self as tf, Bounds, FilterView, Grab, PlotMap, Session, Slot, SnapCtx};
use crate::{ControlsState, Ctx, MainWindow, Shared, TimelineState, TmBand, TmBubble, TmCell, TmChart, TmGap, TmKey, TmTick};

/// A drag on the plot in progress.
struct Drag {
    node: NodeId,
    grab: Grab,
    /// The range table when the press happened (every step starts from it, so a drag is one edit).
    start: Vec<NamedRange>,
    /// The grabbed range's bounds at the press.
    bounds: Bounds,
    /// Plot fraction of the press and the plot width in pixels.
    from: f64,
    width: f64,
    /// The pointer moved more than a few pixels (a plain click edits nothing).
    moved: bool,
    /// The table was written at least once during the drag.
    edited: bool,
    /// Choice bars: the option bar pressed.
    option: Option<usize>,
}

#[derive(Default)]
struct State {
    session: Session,
    /// The range the Timeline and the Controls highlight (a click on a band, a legend key or a Controls row).
    selected: Option<usize>,
    drag: Option<Drag>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

/// Pointer travel (pixels) before a press counts as a drag.
const DRAG_PX: f64 = 3.0;

/// The selected filter as the Timeline shows it.
pub struct Active {
    pub measure: Measure,
    pub view: FilterView,
    pub ranges: Vec<NamedRange>,
    /// The images entering the filter, in project order, and their capture data (key values as the filter sees
    /// them: content keys measured on the edited picture where the node says so).
    pub ids: Vec<ImageId>,
    pub caps: Vec<CaptureInfo>,
    /// Where the filter sends each image (index-aligned with `ids`).
    pub slots: Vec<Slot>,
}

fn colour([r, g, b]: [u8; 3]) -> Color {
    Color::from_rgb_u8(r, g, b)
}

/// Colours of the legend keys in filter mode: one per range, then the grey Unmatched.
fn key_colours(n: usize) -> ModelRc<Color> {
    ModelRc::new(VecModel::from((0..n).map(|i| colour(tf::range_colour(i))).chain(std::iter::once(colour(tf::UNMATCHED_COLOUR))).collect::<Vec<_>>()))
}

/// The Metadata Filter the Controls show (the selected node, not inside a group view).
fn selected_filter(c: &Ctx) -> Option<NodeId> {
    let id = c.app.node?;
    c.app.graph()?.node(id).filter(|n| n.kind == NodeKind::MetadataSplit && n.group().is_none()).map(|_| id)
}

/// What the Timeline needs of a filter, as the Controls show it (the selected image's values in Individual mode).
struct Filter {
    measure: Measure,
    ranges: Vec<NamedRange>,
    /// Text test "does not contain".
    negate: bool,
    /// "Missing metadata" is Exclude.
    exclude: bool,
    /// The key is measured on the edited picture.
    edited: bool,
}

fn read(c: &Ctx, node: NodeId) -> Option<Filter> {
    let (n, image) = c.app.controls_node(node)?;
    let measure = Measure::from_index(n.choice("measure", image)).unwrap_or(Measure::Iso);
    let ranges = match n.data(image) {
        Some(NodeData::Ranges(r)) => r.clone(),
        _ => Vec::new(),
    };
    Some(Filter {
        measure,
        ranges,
        negate: n.choice("keyword_op", image) == 1,
        exclude: n.choice("missing", image) == 1,
        edited: edited_content::node_uses_edited(&n, image),
    })
}

/// Writes the range table of `node` the way the Controls do (All mode: every image; Individual mode: the selected
/// image). False when refused (invalid, no image in Individual mode, not a filter).
fn write(c: &mut Ctx, node: NodeId, rows: Vec<NamedRange>) -> bool {
    let image = c.app.image;
    let Some(n) = c.app.project.as_mut().and_then(|p| p.graph.node_mut(node)).filter(|n| n.kind == NodeKind::MetadataSplit) else { return false };
    let image = match (n.mode, image) {
        (Mode::Individual, None) => return false,
        (_, i) => i.unwrap_or(ImageId(0)),
    };
    n.set_data(image, Some(NodeData::Ranges(rows)))
}

/// After a finished edit: one undo step, the graph box, the Controls, the gallery and this chart.
fn finish(ui: &MainWindow, c: &mut Ctx) {
    c.app.touch();
    crate::graph_glue::graph_edited(ui, c);
    crate::refresh_gallery(ui, c);
}

fn push_selected(ui: &MainWindow, sel: Option<usize>) {
    let i = sel.map_or(-1, |i| i as i32);
    ui.global::<TimelineState>().set_fm_selected(i);
    ui.global::<ControlsState>().set_split_selected(i);
}

fn set_selected(ui: &MainWindow, sel: Option<usize>) {
    ST.with(|st| st.borrow_mut().selected = sel);
    push_selected(ui, sel);
}

/// Leaves the charts in their normal state (no chip, no bands).
fn set_off(g: &TimelineState<'_>) {
    if g.get_filter_mode() || !g.get_fm_chip().is_empty() || g.get_fm_view() >= 0 {
        g.set_filter_mode(false);
        g.set_fm_view(-1);
        g.set_fm_editable(false);
        g.set_fm_choices(false);
        g.set_fm_chip(SharedString::default());
        g.set_fm_bands(ModelRc::new(VecModel::from(Vec::<TmBand>::new())));
    }
}

/// Called by every Timeline recompute: follows the selection (filter mode on while a Metadata Filter is selected,
/// unless the user left it with the X) and returns what filter mode shows; `None` = the normal Timeline. Text keys
/// keep the normal Timeline with the chip saying they are edited in the Controls.
pub fn begin(ui: &MainWindow, c: &Ctx) -> Option<Active> {
    let g = ui.global::<TimelineState>();
    let filter = selected_filter(c);
    let (changed, active) = ST.with(|st| {
        let mut st = st.borrow_mut();
        let was = st.session.active();
        let now = st.session.update(filter);
        if now != was {
            st.selected = None;
            st.drag = None;
        }
        (now != was, now)
    });
    if changed {
        push_selected(ui, None);
    }
    let Some(node) = active else {
        set_off(&g);
        crate::timeline_glue::filter_mode_changed(false, false);
        return None;
    };
    let Some(Filter { measure, ranges, negate, exclude, edited }) = read(c, node) else {
        set_off(&g);
        crate::timeline_glue::filter_mode_changed(false, false);
        return None;
    };
    let view = tf::view_of(measure);
    crate::timeline_glue::filter_mode_changed(view != FilterView::Controls, changed);
    g.set_filter_mode(!matches!(view, FilterView::Controls));
    // The view that shows the key (#161): capture time = Timeline, values and options = Scatter.
    g.set_fm_view(tf::view_index(view).map_or(-1, |v| v as i32));
    g.set_fm_editable(matches!(view, FilterView::Axis(_)));
    g.set_fm_choices(matches!(view, FilterView::Choices(_)));
    let chip = match view {
        FilterView::Controls => format!("{} (edited in the Controls)", tf::chip_text(measure)),
        _ => tf::chip_text(measure),
    };
    g.set_fm_chip(chip.into());
    g.set_fm_names(ModelRc::new(VecModel::from(ranges.iter().map(|r| SharedString::from(r.name.as_str())).collect::<Vec<_>>())));
    // A selection past the end (a range was removed in the Controls, an undo) is dropped.
    let sel = ST.with(|st| {
        let mut st = st.borrow_mut();
        let kept = st.selected.filter(|i| *i < ranges.len());
        st.selected = kept;
        kept
    });
    push_selected(ui, sel);
    if view == FilterView::Controls {
        g.set_fm_bands(ModelRc::new(VecModel::from(Vec::<TmBand>::new())));
        return None;
    }
    // What enters the filter: the gallery of a selected Metadata Filter lists its input collection.
    let (ids, mut caps) = match (c.app.project.as_ref(), c.app.collection.as_ref().filter(|(n, _)| *n == node)) {
        (Some(p), Some((_, members))) => {
            let ids: Vec<ImageId> = p.images().iter().map(|e| e.id).filter(|id| members.contains(id)).collect();
            let caps = c.app.captures_at(Some(node), &ids);
            (ids, caps)
        }
        _ => (Vec::new(), Vec::new()),
    };
    if let Some(p) = c.app.project.as_ref() {
        // Library state (rating, flag, label) lives in the project, not in the capture record.
        for (id, cap) in ids.iter().zip(caps.iter_mut()) {
            if let Some(e) = p.image(*id) {
                let l = e.lookup_capture();
                (cap.rating, cap.flag, cap.color_label) = (l.rating, l.flag, l.color_label);
            }
        }
    }
    let store = edited_content::global();
    let slots: Vec<Slot> = ids
        .iter()
        .zip(caps.iter_mut())
        .map(|(id, cap)| {
            if edited {
                let v = store.value(node, *id, measure);
                if let FilterView::Axis(x) = view {
                    tf::set_axis_value(x, cap, v);
                }
                tf::slot_of(&ranges, v.map(KeyValue::Num).as_ref(), negate, exclude)
            } else {
                tf::slot_of(&ranges, cap.key_value(measure).as_ref(), negate, exclude)
            }
        })
        .collect();
    Some(Active { measure, view, ranges, ids, caps, slots })
}

/// Axis view: re-splits the bins of `tl` by range (grey Unmatched), pushes the bands with their names and live
/// counts, and returns the tinted chart to draw.
pub fn show_axis(g: &TimelineState<'_>, a: &Active, x: XAxis, tl: &Timeline, map: &GapMap) -> Timeline {
    let points: Vec<(f64, Slot)> = a.caps.iter().zip(&a.slots).filter_map(|(cap, s)| x.value(cap).map(|v| (if x.is_log() { v.ln() } else { v }, *s))).collect();
    let labels: Vec<String> = a.ranges.iter().enumerate().map(|(i, r)| tf::range_label(i, r)).collect();
    let mut tinted = tf::tint_bins(tl, &points, &labels);
    let counts = tf::counts(&a.slots, a.ranges.len());
    // The legend counts every image of the input (also those outside the view or without a value).
    tinted.z_totals = counts.ranges.iter().copied().chain(std::iter::once(counts.unmatched)).collect();
    let pm = PlotMap { tl, gaps: map };
    let bands: Vec<TmBand> = tf::bands(&pm, x, &a.ranges)
        .into_iter()
        .map(|b| TmBand {
            x0: b.x0 as f32,
            x1: b.x1 as f32,
            range: b.range as i32,
            lo_edge: b.lo_edge,
            hi_edge: b.hi_edge,
            label: format!("{} \u{b7} {}", labels[b.range], counts.ranges[b.range]).into(),
            colour: colour(tf::range_colour(b.range)),
        })
        .collect();
    g.set_fm_bands(ModelRc::new(VecModel::from(bands)));
    g.set_fm_colours(key_colours(a.ranges.len()));
    tinted
}

/// Choice keys: one bar per option (coloured by the range holding it, grey when none does), the option names as
/// ticks, the ranges as legend keys, drawn in the Scatter view. Returns the chart and the hover text per bar.
pub fn show_choices(g: &TimelineState<'_>, a: &Active, options: &[&str]) -> (TmChart, Vec<String>) {
    let n = options.len().max(1);
    let values: Vec<Option<usize>> = a.caps.iter().map(|c| match c.key_value(a.measure) {
        Some(KeyValue::Choice(i)) => Some(i),
        _ => None,
    }).collect();
    let bars = tf::choice_bars(options.len(), &values, &a.ranges);
    let max = bars.iter().map(|b| b.count).max().unwrap_or(0);
    let yt = timeline::y_ticks(max);
    let top = yt.last().copied().unwrap_or(1).max(1) as f32;
    let unmatched = a.ranges.len() as i32;
    let cells: Vec<TmCell> = bars
        .iter()
        .filter(|b| b.count > 0)
        .map(|b| TmCell {
            x: (b.option as f32 + 0.15) / n as f32,
            y: 1.0 - b.count as f32 / top,
            w: 0.7 / n as f32,
            h: b.count as f32 / top,
            z: b.range.map_or(unmatched, |r| r as i32),
        })
        .collect();
    let counts = tf::counts(&a.slots, a.ranges.len());
    let labels: Vec<String> = a.ranges.iter().enumerate().map(|(i, r)| tf::range_label(i, r)).collect();
    let keys: Vec<TmKey> = labels
        .iter()
        .zip(&counts.ranges)
        .map(|(l, c)| (l.clone(), *c))
        .chain(std::iter::once(("Unmatched".to_owned(), counts.unmatched)))
        .enumerate()
        .map(|(i, (l, c))| TmKey { label: l.into(), z: i as i32, count: c as i32, visible: true })
        .collect();
    g.set_fm_colours(key_colours(a.ranges.len()));
    g.set_fm_bands(ModelRc::new(VecModel::from(Vec::<TmBand>::new())));
    let sel = ST.with(|st| st.borrow().selected);
    let target = sel.and_then(|i| labels.get(i)).map_or_else(|| "a new range".to_owned(), |l| l.clone());
    let without = if counts.excluded > 0 { format!(" ({} without a value, excluded)", counts.excluded) } else { String::new() };
    let note = format!("{} images{without} \u{b7} click a bar to add it to {target} (click again to remove)", a.ids.len());
    let model = |v: Vec<TmTick>| ModelRc::new(VecModel::from(v));
    let chart = TmChart {
        cells: ModelRc::new(VecModel::from(cells)),
        keys: ModelRc::new(VecModel::from(keys)),
        ticks: model(options.iter().enumerate().map(|(i, o)| TmTick { frac: (i as f32 + 0.5) / n as f32, text: (*o).into() }).collect()),
        y_ticks: model(yt.iter().map(|v| TmTick { frac: *v as f32 / top, text: v.to_string().into() }).collect()),
        edges: ModelRc::new(VecModel::from((0..=n).map(|i| i as f32 / n as f32).collect::<Vec<_>>())),
        gaps: ModelRc::new(VecModel::from(Vec::<TmGap>::new())),
        bubbles: ModelRc::new(VecModel::from(Vec::<TmBubble>::new())),
        has_marker: false,
        marker: 0.0,
        has_marker_y: false,
        marker_y: 0.0,
        marker_label: SharedString::default(),
        note: note.into(),
        scale_text: SharedString::default(),
        bins: n as i32,
        bubble_mode: false,
        lanes: false,
    };
    let hover = bars
        .iter()
        .map(|b| {
            let owner = b.range.and_then(|r| labels.get(r)).map_or("Unmatched", String::as_str);
            format!("{}: {} image{} \u{b7} {owner}", options.get(b.option).copied().unwrap_or(""), b.count, if b.count == 1 { "" } else { "s" })
        })
        .collect();
    (chart, hover)
}

// ------------------------------------------------------------------------------ editing

/// What lies under plot fraction `f` (bands of the current table on the current plot).
fn grab_at(c: &Ctx, node: NodeId, f: f64, width: f64) -> Option<Grab> {
    let Filter { measure, ranges, .. } = read(c, node)?;
    let FilterView::Axis(x) = tf::view_of(measure) else { return None };
    crate::timeline_glue::with_plot(|tl, gaps| tf::hit(&tf::bands(&PlotMap { tl, gaps }, x, &ranges), f, width))
}

fn active_node() -> Option<NodeId> {
    ST.with(|st| st.borrow().session.active())
}

/// Press on the plot.
fn press(ui: &MainWindow, c: &Ctx, f: f64, width: f64) {
    let Some(node) = active_node() else { return };
    let Some(Filter { measure, ranges, .. }) = read(c, node) else { return };
    let (grab, option) = match tf::view_of(measure) {
        FilterView::Axis(_) => {
            let Some(grab) = grab_at(c, node, f, width) else { return };
            (grab, None)
        }
        FilterView::Choices(o) => (Grab::Create, Some(((f * o.len() as f64).floor().max(0.0) as usize).min(o.len().saturating_sub(1)))),
        FilterView::Controls => return,
    };
    let bounds = grab.range().and_then(|i| ranges.get(i)).map_or(Bounds { lo: None, hi: None }, |r| match tf::view_of(measure) {
        FilterView::Axis(x) => tf::bounds_of(x, r),
        _ => Bounds { lo: None, hi: None },
    });
    if let Some(i) = grab.range() {
        set_selected(ui, Some(i));
    }
    ST.with(|st| st.borrow_mut().drag = Some(Drag { node, grab, start: ranges, bounds, from: f, width, moved: false, edited: false, option }));
}

/// Pointer moved with the button down: the new table is written live (no undo step, no render yet).
fn drag_to(ui: &MainWindow, c: &mut Ctx, f: f64) {
    let step = ST.with(|st| {
        let mut st = st.borrow_mut();
        let d = st.drag.as_mut()?;
        if d.option.is_some() {
            return None;
        }
        if !d.moved && (f - d.from).abs() * d.width < DRAG_PX {
            return None;
        }
        d.moved = true;
        Some((d.node, d.grab, d.start.clone(), d.bounds, d.from))
    });
    let Some((node, grab, start, bounds, from)) = step else { return };
    let Some(Filter { measure, ranges: current, .. }) = read(c, node) else { return };
    let FilterView::Axis(x) = tf::view_of(measure) else { return };
    let new = crate::timeline_glue::with_plot(|tl, gaps| {
        let map = PlotMap { tl, gaps };
        let s = SnapCtx { x, step: tf::bin_step(tl), data: &tl.times };
        match grab {
            Grab::Create => tf::create_bounds(&map, s, from, f),
            Grab::Lo(_) => tf::move_edge(&map, s, bounds, true, f),
            Grab::Hi(_) => tf::move_edge(&map, s, bounds, false, f),
            Grab::Body(_) => tf::move_body(&map, s, bounds, from, f),
        }
    });
    let Some(rows) = new.and_then(|b| tf::edited_table(x, &start, grab, b)) else { return };
    if rows == current || ranges_logic::validate(&rows, measure.kind()).is_err() {
        return;
    }
    c.app.gesture = true;
    if write(c, node, rows) {
        // A new token: membership answers memoised for the old table are not reused.
        c.app.touch();
        ST.with(|st| {
            if let Some(d) = st.borrow_mut().drag.as_mut() {
                d.edited = true;
            }
        });
        if grab == Grab::Create {
            set_selected(ui, Some(start.len()));
        }
        crate::source_controls::refresh(ui, &c.app);
        crate::timeline_glue::recompute(ui, c);
    }
}

/// Button released: a drag becomes one undo step; a click on a choice bar toggles the option; a click on empty
/// space clears the selection.
fn release(ui: &MainWindow, c: &mut Ctx) {
    let Some(d) = ST.with(|st| st.borrow_mut().drag.take()) else { return };
    if d.moved {
        c.app.gesture = false;
        if d.edited {
            finish(ui, c);
        }
        return;
    }
    if let Some(option) = d.option {
        let sel = ST.with(|st| st.borrow().selected);
        let Some(rows) = tf::toggle_choice(&d.start, sel, option) else {
            crate::graph_glue::say(ui, c, "A Metadata Filter has at most 12 ranges".into());
            return;
        };
        let added = rows.len() > d.start.len();
        if write(c, d.node, rows) {
            if added {
                set_selected(ui, Some(d.start.len()));
            }
            finish(ui, c);
        }
        return;
    }
    if d.grab == Grab::Create {
        set_selected(ui, None);
        crate::timeline_glue::recompute(ui, c);
    }
}

/// Applies a whole new table from a menu action (delete, rename): one undo step; a refused table says why.
fn apply(ui: &MainWindow, c: &mut Ctx, rows: Vec<NamedRange>) {
    let Some(node) = active_node() else { return };
    let Some(Filter { measure, .. }) = read(c, node) else { return };
    if let Err(e) = ranges_logic::validate(&rows, measure.kind()) {
        crate::graph_glue::say(ui, c, e.to_string());
        return;
    }
    if write(c, node, rows) {
        finish(ui, c);
    }
}

/// Selects range `i` (a click on a legend key or a Controls row): highlighted in both places; the choice bars add
/// options to it. A second click on the same range selects nothing.
pub fn select(ui: &MainWindow, c: &Ctx, i: i32) {
    let cur = ST.with(|st| st.borrow().selected);
    let sel = usize::try_from(i).ok().filter(|i| cur != Some(*i));
    set_selected(ui, sel);
    crate::timeline_glue::recompute(ui, c);
}

pub fn install(ui: &MainWindow, ctx: &Shared) {
    let g = ui.global::<TimelineState>();
    g.on_fm_leave({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            ST.with(|st| {
                let mut st = st.borrow_mut();
                st.session.leave();
                st.drag = None;
            });
            if let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) {
                crate::timeline_glue::recompute(&ui, &c);
            }
        }
    });
    g.on_fm_press({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |f, w| {
            if let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) {
                press(&ui, &c, f64::from(f), f64::from(w));
            }
        }
    });
    g.on_fm_drag({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |f| {
            if let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) {
                drag_to(&ui, &mut c, f64::from(f));
            }
        }
    });
    g.on_fm_release({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            if let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) {
                release(&ui, &mut c);
            }
        }
    });
    // Cursor under the pointer: 0 nothing (create), 1 a band edge, 2 a band body.
    g.on_fm_hover({
        let ctx = ctx.clone();
        move |f, w| {
            let (Some(node), Ok(c)) = (active_node(), ctx.try_borrow()) else { return 0 };
            match grab_at(&c, node, f64::from(f), f64::from(w)) {
                Some(Grab::Lo(_) | Grab::Hi(_)) => 1,
                Some(Grab::Body(_)) => 2,
                _ => 0,
            }
        }
    });
    // The range under the pointer (an edge or the body), -1 = none.
    g.on_fm_range_at({
        let ctx = ctx.clone();
        move |f, w| {
            let (Some(node), Ok(c)) = (active_node(), ctx.try_borrow()) else { return -1 };
            grab_at(&c, node, f64::from(f), f64::from(w)).and_then(Grab::range).map_or(-1, |i| i as i32)
        }
    });
    g.on_fm_select({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            if let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) {
                select(&ui, &c, i);
            }
        }
    });
    g.on_fm_delete({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            let Some(node) = active_node() else { return };
            let Some(rows) = read(&c, node).and_then(|f| tf::delete_range(&f.ranges, usize::try_from(i).ok()?)) else { return };
            set_selected(&ui, None);
            apply(&ui, &mut c, rows);
        }
    });
    g.on_fm_rename({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |i, name| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            let Some(node) = active_node() else { return };
            let Some(rows) = read(&c, node).and_then(|f| tf::rename_range(&f.ranges, usize::try_from(i).ok()?, name.as_str())) else { return };
            apply(&ui, &mut c, rows);
        }
    });
}
