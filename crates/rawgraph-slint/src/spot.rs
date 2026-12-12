//! Spot Removal tool of the viewer. While a Spot Removal node is selected and its picture is in the viewer
//! (the node's own frame, or a node behind it through nothing but Crop / Rotate nodes: `frames::node_frame`
//! maps between the two), the node's spots are drawn as circles (`SpotOverlay`, ui/spot.slint). A click on the
//! photo adds a spot at the cursor with an automatic source (`rawgraph_engine::auto_source`), a drag of the
//! solid ring moves the destination, a drag of the dashed ring the source, Delete / Backspace or a right
//! click removes a spot, `[` / `]` change the size. Every edit is ONE undo step; a drag writes the live list
//! while the pointer moves and commits on release. The pure rules are in `spot_logic.rs`.

use std::cell::RefCell;

use rawgraph_core::{ImageId, NodeData, NodeId, NodeKind, Spot};
use rawgraph_engine::{CancelToken, Evaluator, Value};
use slint::ComponentHandle;

use crate::app::App;
use crate::frames::NodeFrame;
use crate::overlay::ImageRect;
use crate::provider::BackgroundProvider;
use crate::source_controls::sections::put;
use crate::spot_logic::{self as sl, Part, Settings};
use crate::{controls, Ctx, HandlePoint, MainWindow, Shared, SpotShape, SpotState};

/// Long edge of the picture the automatic source search runs on.
const SEARCH_EDGE: u32 = 512;

/// A circle being dragged.
struct Moving {
    node: NodeId,
    image: ImageId,
    frame: NodeFrame,
    index: usize,
    part: Part,
    base: Vec<Spot>,
    offset: [f32; 2],
}

enum Op {
    /// A press on a circle: the list at the press, and where the circle was relative to the pointer.
    Move(Box<Moving>),
    /// A press on empty picture: a release without movement adds a spot there.
    Add { press: [f32; 2] },
}

#[derive(Default)]
struct State {
    settings: Settings,
    selected: Option<usize>,
    /// The node and image `selected` belongs to.
    owner: Option<(NodeId, ImageId)>,
    op: Option<Op>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

/// The selected Spot Removal node, the image its spots belong to and its frame on the picture shown.
fn target(app: &App) -> Option<(NodeId, ImageId, NodeFrame)> {
    let id = app.node?;
    app.graph()?.node(id).filter(|n| n.kind == NodeKind::SpotRemoval && n.group().is_none())?;
    let (frame, image) = crate::handles::frame_of(app, id)?;
    Some((id, image, frame))
}

fn spots_of(app: &App, node: NodeId, image: ImageId) -> Vec<Spot> {
    match app.graph().and_then(|g| g.node(node)).and_then(|n| n.data(image)) {
        Some(NodeData::Spots(v)) => v.clone(),
        _ => Vec::new(),
    }
}

/// Stores the spot list; `false` when the core refuses it.
fn set_spots(app: &mut App, node: NodeId, image: ImageId, spots: Vec<Spot>) -> bool {
    let ok = app.project.as_mut().and_then(|p| p.graph.node_mut(node)).is_some_and(|n| n.set_data(image, Some(NodeData::Spots(spots))));
    if ok {
        app.touch();
    }
    ok
}

fn screens(spots: &[Spot], frame: &NodeFrame, img: ImageRect) -> Vec<sl::Screen> {
    let shown = crate::handles::shown_size();
    sl::screen_spots(spots, |p| frame.to_viewed(p), frame.size, shown, img)
}

/// The settings the tool bar and the card show: the selected spot's, else what new spots start with.
fn shown_settings(spots: &[Spot], selected: Option<usize>, settings: Settings) -> Settings {
    selected.and_then(|i| spots.get(i)).map_or(settings, Settings::of_spot)
}

fn points(v: &[[f32; 2]]) -> Vec<HandlePoint> {
    v.iter().map(|p| HandlePoint { fx: p[0], fy: p[1], center: false }).collect()
}

/// Pushes the tool state for the current selection (called from the Controls refresh and after every edit).
pub fn refresh(ui: &MainWindow, app: &App) {
    let s = ui.global::<SpotState>();
    let node = app.node.and_then(|id| app.graph()?.node(id)).filter(|n| n.kind == NodeKind::SpotRemoval && n.group().is_none());
    s.set_card_shown(node.is_some());
    let Some(node) = node else {
        s.set_active(false);
        ST.with(|st| {
            let mut st = st.borrow_mut();
            st.op = None;
            st.selected = None;
            st.owner = None;
        });
        return;
    };
    let t = target(app);
    s.set_active(t.is_some());
    let image = t.as_ref().map(|t| t.1).or_else(|| app.controls_image(node.id)).unwrap_or(ImageId(0));
    let spots = spots_of(app, node.id, image);
    let (selected, settings) = ST.with(|st| {
        let mut st = st.borrow_mut();
        if st.owner != Some((node.id, image)) {
            st.owner = Some((node.id, image));
            st.selected = None;
            st.op = None;
        }
        st.selected = st.selected.filter(|i| *i < spots.len());
        (st.selected, st.settings)
    });
    let geometry = match &t {
        Some((_, _, frame)) => {
            let shown = crate::handles::shown_size();
            let whole = ImageRect { x: 0.0, y: 0.0, w: shown[0], h: shown[1] };
            sl::geometry(&screens(&spots, frame, whole), shown, selected)
        }
        None => sl::Geometry::default(),
    };
    let shapes = geometry.shapes.iter().map(|g| SpotShape { dx: g.dst[0], dy: g.dst[1], sx: g.src[0], sy: g.src[1], r: g.r, selected: g.selected }).collect();
    if let Some(m) = put(s.get_shapes(), shapes) {
        s.set_shapes(m);
    }
    if let Some(m) = put(s.get_dashes(), points(&geometry.dashes)) {
        s.set_dashes(m);
    }
    if let Some(m) = put(s.get_line(), points(&geometry.line)) {
        s.set_line(m);
    }
    let shown = shown_settings(&spots, selected, settings);
    s.set_clone(shown.mode == rawgraph_core::SpotMode::Clone);
    s.set_size(shown.size_pct);
    s.set_feather(shown.feather_pct);
    s.set_opacity(shown.opacity_pct);
    s.set_size_text(controls::format_value_for(shown.size_pct, "%").into());
    s.set_feather_text(controls::format_value_for(shown.feather_pct, "%").into());
    s.set_opacity_text(controls::format_value_for(shown.opacity_pct, "%").into());
    s.set_has_selection(selected.is_some());
    s.set_has_spots(!spots.is_empty());
    s.set_count(sl::count_text(spots.len()).into());
    let individual = node.mode == rawgraph_core::Mode::Individual;
    s.set_note(
        if individual {
            "Individual mode: the spots belong to this image only. Other images keep their own spots (or none)."
        } else {
            "Mode All: one set of spots is applied to every image (good for sensor dust, which sits at the same place in every shot). Switch the mode to Individual for blemishes."
        }
        .into(),
    );
    s.set_note_warn(false);
    s.set_hint(if t.is_some() { "Click the photo to add a spot, drag a ring to move it (the dashed ring is the source), Delete or right click removes it, [ and ] change the size." } else { "View this node, or a node behind it through Crop / Rotate only, to edit the spots." }.into());
}

/// The node's input at preview size and a source for a spot at `dst` (normalised) with `radius`.
fn find_source(c: &Ctx, node: NodeId, image: ImageId, dst: [f32; 2], radius: f32, size: [f32; 2]) -> [f32; 2] {
    let fallback = sl::fallback_source(dst, radius, size);
    let Some(graph) = c.app.graph() else { return fallback };
    let Some((up, port)) = graph.input_edge(node, 0) else { return fallback };
    let mut eval = Evaluator::new();
    eval.set_view_tone(crate::render::tone());
    let provider = BackgroundProvider(&c.provider);
    match eval.eval_output(graph, up, port, image, &provider, &CancelToken::new()) {
        Ok(Value::Images(img)) => rawgraph_engine::auto_source(&img.downscale_box(SEARCH_EDGE), dst, radius),
        Err(_) => fallback,
    }
}

/// Redraws after an edit of the spots.
fn changed(ui: &MainWindow, c: &mut Ctx) {
    crate::request_render(c);
    crate::thumbs_stale(c);
    refresh(ui, &c.app);
}

/// One finished edit = one undo step.
fn finish(ui: &MainWindow, c: &mut Ctx) {
    c.app.gesture = false;
    crate::graph_glue::commit(c);
    changed(ui, c);
}

/// Press in the viewer. `false`: the viewer pans as usual.
fn grab(ui: &MainWindow, c: &mut Ctx, p: [f32; 2], img: ImageRect, right: bool) -> bool {
    let Some((node, image, frame)) = target(&c.app) else { return false };
    let Some(frac) = img.to_frac(p) else { return false };
    let spots = spots_of(&c.app, node, image);
    let hit = sl::hit(&screens(&spots, &frame, img), p);
    if right {
        let Some((i, _)) = hit else { return false };
        remove(ui, c, node, image, i);
        return true;
    }
    match hit {
        Some((index, part)) => {
            let at = if part == Part::Dst { spots[index].dst } else { spots[index].src };
            let press = frame.to_frame(frac);
            let offset = [at[0] - press[0], at[1] - press[1]];
            ST.with(|st| {
                let mut st = st.borrow_mut();
                st.selected = Some(index);
                st.op = Some(Op::Move(Box::new(Moving { node, image, frame, index, part, base: spots, offset })));
            });
            c.app.gesture = true;
            refresh(ui, &c.app);
        }
        None => ST.with(|st| st.borrow_mut().op = Some(Op::Add { press: p })),
    }
    true
}

/// Pointer events of a gesture: kind 1 move, 2 release.
fn drag(ui: &MainWindow, c: &mut Ctx, kind: i32, p: [f32; 2], img: ImageRect) {
    let Some(op) = ST.with(|st| st.borrow_mut().op.take()) else { return };
    let release = kind == 2;
    match op {
        Op::Move(m) => {
            if let Some(v) = img.to_frac(p) {
                let f = m.frame.to_frame(v);
                let to = [f[0] + m.offset[0], f[1] + m.offset[1]];
                if set_spots(&mut c.app, m.node, m.image, sl::move_part(&m.base, m.index, m.part, to)) {
                    changed(ui, c);
                }
            }
            if release {
                finish(ui, c);
            } else {
                ST.with(|st| st.borrow_mut().op = Some(Op::Move(m)));
            }
        }
        Op::Add { press } => {
            if !release {
                ST.with(|st| st.borrow_mut().op = Some(Op::Add { press }));
            } else if sl::is_click(press, p) {
                add(ui, c, press, img);
            }
        }
    }
}

/// Adds a spot at the viewer point `p` with the settings of the tool and an automatic source.
fn add(ui: &MainWindow, c: &mut Ctx, p: [f32; 2], img: ImageRect) {
    let Some((node, image, frame)) = target(&c.app) else { return };
    let Some(dst) = img.to_frac(p).map(|v| frame.to_frame(v)).filter(|d| d.iter().all(|v| (0.0..=1.0).contains(v))) else { return };
    let settings = ST.with(|st| st.borrow().settings);
    let src = find_source(c, node, image, dst, settings.radius(), frame.size);
    let base = spots_of(&c.app, node, image);
    let Some(list) = sl::with_added(&base, settings.new_spot(dst, src)) else {
        return crate::graph_glue::say(ui, c, format!("A node holds at most {} spots per image", rawgraph_core::graph::MAX_SPOTS));
    };
    let index = list.len() - 1;
    if set_spots(&mut c.app, node, image, list) {
        ST.with(|st| st.borrow_mut().selected = Some(index));
        finish(ui, c);
    }
}

fn remove(ui: &MainWindow, c: &mut Ctx, node: NodeId, image: ImageId, index: usize) {
    let base = spots_of(&c.app, node, image);
    if index >= base.len() || !set_spots(&mut c.app, node, image, sl::without(&base, index)) {
        return;
    }
    ST.with(|st| {
        let mut st = st.borrow_mut();
        st.selected = sl::selection_after_remove(st.selected, index);
    });
    finish(ui, c);
}

/// Keys of the viewer: `[` `]` size, Delete / Backspace removes the selected spot. `true`: handled.
fn key(ui: &MainWindow, c: &mut Ctx, text: &str) -> bool {
    let Some((node, image, _)) = target(&c.app) else { return false };
    match text {
        "[" | "]" => {
            let shown = ST.with(|st| {
                let st = st.borrow();
                shown_settings(&spots_of(&c.app, node, image), st.selected, st.settings)
            });
            set_field(ui, c, 1, sl::step_size(shown.size_pct, text == "]"));
            true
        }
        "\u{7f}" | "\u{8}" => {
            if let Some(i) = ST.with(|st| st.borrow().selected) {
                remove(ui, c, node, image, i);
            }
            true
        }
        _ => false,
    }
}

/// Sets one setting (0 mode, 1 size, 2 feather, 3 opacity): the defaults for new spots and the selected spot.
fn set_field(ui: &MainWindow, c: &mut Ctx, field: i32, v: f32) {
    let selected = ST.with(|st| {
        let mut st = st.borrow_mut();
        st.settings.set(field, v);
        st.selected
    });
    if let (Some(i), Some((node, image, _))) = (selected, target(&c.app)) {
        let mut spots = spots_of(&c.app, node, image);
        if let Some(s) = spots.get_mut(i) {
            sl::set_field(s, field, v);
            if set_spots(&mut c.app, node, image, spots) {
                crate::graph_glue::commit(c);
                changed(ui, c);
                return;
            }
        }
    }
    refresh(ui, &c.app);
}

fn clear_all(ui: &MainWindow, c: &mut Ctx) {
    let Some(node) = c.app.node else { return };
    let Some(image) = target(&c.app).map(|t| t.1).or_else(|| c.app.controls_image(node)) else { return };
    if set_spots(&mut c.app, node, image, Vec::new()) {
        ST.with(|st| st.borrow_mut().selected = None);
        finish(ui, c);
    }
}

/// Connects the viewer's pointer events, the keys and the Controls card to the project.
pub fn wire(ui: &MainWindow, ctx: &Shared) {
    let s = ui.global::<SpotState>();
    s.set_size_min(sl::SIZE_MIN_PCT);
    s.set_size_max(sl::SIZE_MAX_PCT);
    s.on_grab({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |x, y, ix, iy, iw, ih, right| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return false };
            grab(&ui, &mut c, [x, y], ImageRect { x: ix, y: iy, w: iw, h: ih }, right)
        }
    });
    s.on_drag({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |kind, x, y, ix, iy, iw, ih| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            drag(&ui, &mut c, kind, [x, y], ImageRect { x: ix, y: iy, w: iw, h: ih });
        }
    });
    s.on_key({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |text| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return false };
            key(&ui, &mut c, text.as_str())
        }
    });
    s.on_set_field({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |field, v| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            set_field(&ui, &mut c, field, v);
        }
    });
    s.on_set_text({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |field, text| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            match controls::parse_value(text.as_str()) {
                Some(v) => set_field(&ui, &mut c, field, v),
                None => refresh(&ui, &c.app),
            }
        }
    });
    s.on_clear_all({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            clear_all(&ui, &mut c);
        }
    });
    s.on_gesture({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |down| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            crate::controls_gesture(&mut c, down);
            if !down {
                crate::graph_glue::commit(&mut c);
                refresh(&ui, &c.app);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slider_range_in_the_ui_matches_the_core_limits() {
        let ui = include_str!("../ui/spot.slint");
        assert!(ui.contains(&format!("size-min: {}", sl::SIZE_MIN_PCT)), "size-min");
        assert!(ui.contains(&format!("size-max: {}", sl::SIZE_MAX_PCT)), "size-max");
    }

    #[test]
    fn the_overlay_draws_no_symbol_glyphs() {
        let ui = include_str!("../ui/spot.slint");
        assert!(ui.chars().all(|c| c.is_ascii()), "circles are drawn, not typed");
    }

    #[test]
    fn shown_settings_follow_the_selected_spot() {
        let base = Settings::default();
        let spot = Settings { size_pct: 7.0, ..base }.new_spot([0.5; 2], [0.2; 2]);
        assert!((shown_settings(&[spot], Some(0), base).size_pct - 7.0).abs() < 1e-4);
        assert!((shown_settings(&[spot], None, base).size_pct - 2.0).abs() < 1e-4);
        assert!((shown_settings(&[], Some(3), base).size_pct - 2.0).abs() < 1e-4, "a stale selection falls back");
    }
}
