//! Crop tool of the viewer and the node card of the Crop / Rotate node.
//!
//! While such a node (with a picture entering it) is selected, the viewer renders the node's WHOLE
//! picture: `view_graph` opens the four crop edges and sets the node's `show_all` switch on a copy of
//! the graph, so the engine draws the flipped, turned and rotated picture onto its bounding box
//! (`rawgraph_fx::transform_expanded`, empty corners) instead of cutting it to the inscribed rectangle.
//! The node's crop edges are fractions of that inscribed rectangle (the "frame",
//! `rawgraph_fx::expanded_inner`); this module maps them onto the picture shown and back, and
//! `ui/viewer_overlay.slint` draws the rectangle, the dimmed outside and the handles. Edits go through
//! the node's own `left` / `top` / `right` / `bottom` parameters (`set_rect`), so Live Save, Individual
//! mode and the undo history (one step per drag) work as for a slider.
//!
//! The crop aspect is stored in the node (`aspect`, `aspect_swap`): the bar over the picture and the
//! node card show and edit the same values. The card also has the Orientation buttons, the flips, the
//! Rotate slider with Auto (auto level) and Level (draw a line in the viewer that should be level).
//!
//! Because the render graph never changes while the rectangle is dragged, the render request is
//! unchanged (see `render::RequestKey`) and no render restarts during a drag.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use rawgraph_core::{Graph, ImageId, Node, NodeId, NodeKind};
use rawgraph_engine::{CancelToken, Evaluator, ImageProvider, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::app::App;
use crate::crop_logic::{self as cl, Aspect, CropRect, Handle};
use crate::overlay::ImageRect;
use crate::{CropState, Ctx, MainWindow, Shared};

/// Grab distance of the handles in viewer points.
const GRAB: f32 = 11.0;
/// Auto level looks for lines within this many degrees of horizontal / vertical.
const AUTO_MAX_DEV: f32 = 20.0;

#[derive(Clone, Copy)]
struct Drag {
    handle: Handle,
    start: CropRect,
    grab: [f32; 2],
    node: NodeId,
    image: ImageId,
    /// The frame (fractions of the picture shown) the drag started on.
    inner: [f32; 4],
}

#[derive(Default)]
struct State {
    drag: Option<Drag>,
    /// `swap` the aspect labels were last built for.
    labels_for: Option<bool>,
    /// The Level line tool is armed for this node.
    level: Option<NodeId>,
    /// An auto level is being worked out (generation of the newest one).
    auto_gen: u64,
    auto_busy: bool,
    ctx: Option<Weak<RefCell<Ctx>>>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

/// The node the crop tool works on: `selected` when it is a Crop / Rotate node with a picture entering it.
fn tool_node_in(graph: &Graph, selected: Option<NodeId>) -> Option<NodeId> {
    let id = selected?;
    let n = graph.node(id)?;
    (n.kind == NodeKind::Transform && graph.input_edge(id, 0).is_some()).then_some(id)
}

/// The selected node when the crop tool is active.
pub fn tool_node(app: &App) -> Option<NodeId> {
    tool_node_in(app.graph()?, app.node)
}

/// The selected Crop / Rotate node (the card shows for it, with or without a picture).
fn card_node(app: &App) -> Option<NodeId> {
    let id = app.node?;
    let g = app.graph()?;
    g.node(id).filter(|n| n.kind == NodeKind::Transform && n.group().is_none()).map(|_| id)
}

/// The crop rectangle stored in the node.
pub fn rect_of(n: &Node, image: ImageId) -> CropRect {
    CropRect { l: n.param("left", image), t: n.param("top", image), r: n.param("right", image), b: n.param("bottom", image) }
}

fn aspect_of(n: &Node, image: ImageId) -> (Aspect, bool) {
    (Aspect::from_index(n.choice("aspect", image)), n.toggle("aspect_swap", image))
}

/// Writes the crop rectangle (only when it changed, so an idle tool never edits the project). The
/// comparison uses the values shown for `image` (interpolated behind a Timelapse node); a change on an
/// interpolated image makes it a keyframe (see `App::set_params`).
pub fn set_rect(app: &mut App, node: NodeId, image: ImageId, rect: CropRect) -> bool {
    let Some(now) = app.shown_node(node, image).map(|n| rect_of(&n, image)) else { return false };
    let same = |a: f32, b: f32| (a - b).abs() < 1e-6;
    if same(now.l, rect.l) && same(now.t, rect.t) && same(now.r, rect.r) && same(now.b, rect.b) {
        return false;
    }
    app.set_params_for(node, image, &[("left", rect.l), ("top", rect.t), ("right", rect.r), ("bottom", rect.b)]).is_some()
}

/// `graph` with node `id` showing its whole picture: the crop opened and `show_all` on (the viewer's copy).
fn uncropped(graph: &Graph, id: NodeId, image: ImageId) -> Graph {
    let mut g = graph.clone();
    if let Some(n) = g.node_mut(id) {
        // The aspect only locks the tool's ratio: neutral on the copy, so picking one never re-renders.
        for (name, value) in [("left", 0.0), ("top", 0.0), ("right", 1.0), ("bottom", 1.0), ("show_all", 1.0), ("aspect", 0.0), ("aspect_swap", 0.0)] {
            n.set_param(name, image, value);
        }
    }
    g
}

/// The graph the viewer renders for `selected` showing `image`: the project graph, except that the
/// crop tool shows the whole rotated picture. A clone shares its nodes, so this is cheap.
pub fn view_graph(graph: &Graph, selected: NodeId, image: ImageId) -> Graph {
    match tool_node_in(graph, Some(selected)) {
        Some(id) => uncropped(graph, id, image),
        None => graph.clone(),
    }
}

/// Where the node's frame (what its crop edges are fractions of) lies on the picture shown, which is
/// `shown` pixels and rotated by `angle` degrees.
fn inner_of(angle: f32, shown: [f32; 2]) -> [f32; 4] {
    rawgraph_fx::expanded_inner(shown[0], shown[1], angle)
}

/// The rectangle the frame is drawn in (viewer points), from the rectangle of the picture shown.
fn frame_rect(img: ImageRect, inner: [f32; 4]) -> ImageRect {
    ImageRect { x: img.x + inner[0] * img.w, y: img.y + inner[1] * img.h, w: (inner[2] - inner[0]) * img.w, h: (inner[3] - inner[1]) * img.h }
}

/// Pixel size of the frame on a picture shown at `picture` pixels.
fn frame_px(picture: [f32; 2], inner: [f32; 4]) -> [f32; 2] {
    [picture[0] * (inner[2] - inner[0]), picture[1] * (inner[3] - inner[1])]
}

fn shown_size() -> [f32; 2] {
    crate::handles::shown_size()
}

/// Shows the tool and card state for the current selection (called from `refresh_params`).
pub fn refresh(ui: &MainWindow, app: &App) {
    let cs = ui.global::<CropState>();
    let card = card_node(app);
    cs.set_card_shown(card.is_some());
    if card.is_none() || ST.with(|st| st.borrow().level) != card {
        disarm_level(ui);
    }
    push_card(ui, app);
    let active = tool_node(app).is_some() && app.image.is_some();
    cs.set_active(active);
    if !active {
        ST.with(|st| st.borrow_mut().drag = None);
        cs.set_hot(-1);
        return;
    }
    push(ui, app);
}

/// The card values and the aspect state of the selected Crop / Rotate node.
fn push_card(ui: &MainWindow, app: &App) {
    let cs = ui.global::<CropState>();
    let Some((n, image)) = card_node(app).and_then(|id| app.controls_node(id)) else { return };
    cs.set_orientation((n.choice("rotate", image) % 4) as i32);
    cs.set_flip_h(n.toggle("flip_h", image));
    cs.set_flip_v(n.toggle("flip_v", image));
    if let Some(spec) = n.param_spec("angle") {
        cs.set_angle_row(crate::param_item(&crate::app::param_row(&n, spec, image, None)));
    }
    let (aspect, swap) = aspect_of(&n, image);
    ST.with(|st| {
        let mut st = st.borrow_mut();
        if st.labels_for != Some(swap) {
            st.labels_for = Some(swap);
            let labels: Vec<SharedString> = cl::aspect_labels(swap).into_iter().map(SharedString::from).collect();
            cs.set_aspects(ModelRc::new(VecModel::from(labels)));
        }
        cs.set_auto_busy(st.auto_busy);
    });
    cs.set_aspect(aspect.index() as i32);
    cs.set_can_swap(aspect.can_swap());
    cs.set_swapped(swap && aspect.can_swap());
    cs.set_can_reset(!rect_of(&n, image).is_full());
}

/// Pushes the stored rectangle to the overlay, placed on the picture shown (after an edit of the
/// sliders, undo, selection, a new picture size).
pub fn push(ui: &MainWindow, app: &App) {
    let (Some(id), Some(image)) = (tool_node(app), app.image) else { return };
    let Some(n) = app.shown_node(id, image) else { return };
    let inner = inner_of(n.param("angle", image), shown_size());
    let r = cl::frame_to_shown(inner, rect_of(&n, image));
    let cs = ui.global::<CropState>();
    cs.set_crop_l(r.l);
    cs.set_crop_t(r.t);
    cs.set_crop_r(r.r);
    cs.set_crop_b(r.b);
    cs.set_can_reset(!rect_of(&n, image).is_full());
}

/// The four Controls rows follow a drag (updated in place, the sliders keep their state).
fn sync_rows(ui: &MainWindow, app: &App) {
    for (i, row) in app.params().iter().enumerate() {
        if matches!(row.name, "left" | "top" | "right" | "bottom") {
            crate::update_param_row(ui, i, row);
        }
    }
}

/// After the rectangle changed: overlay, Controls rows, gallery thumbnails.
fn edited(ui: &MainWindow, c: &mut Ctx) {
    push(ui, &c.app);
    push_card(ui, &c.app);
    sync_rows(ui, &c.app);
    crate::thumbs_stale(c);
}

/// (node, image, stored rectangle, frame on the picture shown, aspect, swap).
fn current(c: &Ctx, shown: [f32; 2]) -> Option<(NodeId, ImageId, CropRect, [f32; 4], Aspect, bool)> {
    let (id, image) = (tool_node(&c.app)?, c.app.image?);
    let n = c.app.shown_node(id, image)?;
    let (aspect, swap) = aspect_of(&n, image);
    Some((id, image, rect_of(&n, image), inner_of(n.param("angle", image), shown), aspect, swap))
}

fn rect_array(r: CropRect) -> [f32; 4] {
    [r.l, r.t, r.r, r.b]
}

/// Press in the viewer: grabs a handle (or the inside) when the pointer is on one. `false`: the
/// viewer pans as usual.
fn grab(ui: &MainWindow, c: &mut Ctx, p: [f32; 2], img: ImageRect) -> bool {
    let Some((node, image, rect, inner, _, _)) = current(c, shown_size()) else { return false };
    let frame = frame_rect(img, inner);
    let Some(handle) = cl::hit_handle(frame.rect_to_screen(rect_array(rect)), p, GRAB) else { return false };
    // With the whole frame selected the inside has nothing to move: it pans the picture.
    if handle == Handle::Move && rect.is_full() {
        return false;
    }
    let Some(press) = frame.to_frac(p) else { return false };
    let at = handle.position(rect_array(rect));
    let grab = if handle == Handle::Move { press } else { [press[0] - at[0], press[1] - at[1]] };
    ST.with(|st| st.borrow_mut().drag = Some(Drag { handle, start: rect, grab, node, image, inner }));
    c.app.gesture = true;
    ui.global::<CropState>().set_hot(cl::handle_index(Some(handle)));
    true
}

/// Pointer events of a grabbed drag (kind 1 move, 2 release) and hover (kind 3).
fn drag(ui: &MainWindow, c: &mut Ctx, kind: i32, p: [f32; 2], img: ImageRect, picture: [f32; 2]) {
    let drag = ST.with(|st| st.borrow().drag);
    let cs = ui.global::<CropState>();
    match (kind, drag) {
        (1, Some(d)) => {
            let frame = frame_rect(img, d.inner);
            let aspect = c.app.shown_node(d.node, d.image).map(|n| aspect_of(&n, d.image));
            if let (Some(f), Some((aspect, swap))) = (frame.to_frac(p), aspect) {
                let px = frame_px(picture, d.inner);
                let new = cl::resize_rect(d.start, d.handle, f, d.grab, aspect.ratio(px, swap), px);
                if set_rect(&mut c.app, d.node, d.image, new) {
                    edited(ui, c);
                }
            }
        }
        (2, Some(_)) => {
            ST.with(|st| st.borrow_mut().drag = None);
            c.app.gesture = false;
            // One undo step per drag.
            crate::graph_glue::commit(c);
            cs.set_hot(-1);
        }
        (3, None) => {
            let hot = current(c, picture)
                .and_then(|(_, _, rect, inner, _, _)| cl::hit_handle(frame_rect(img, inner).rect_to_screen(rect_array(rect)), p, GRAB).filter(|h| *h != Handle::Move || !rect.is_full()))
                .map_or(-1, |h| cl::handle_index(Some(h)));
            if cs.get_hot() != hot {
                cs.set_hot(hot);
            }
        }
        _ => {}
    }
}

/// Stores a new aspect (and swap) in the node and fits the rectangle to it: one undo step. `picture`
/// is the size of the picture shown.
fn set_aspect(ui: &MainWindow, c: &mut Ctx, aspect: Aspect, swap: bool, picture: [f32; 2]) {
    let Some(id) = card_node(&c.app) else { return };
    let mut items: Vec<(&str, f32)> = vec![("aspect", aspect.index() as f32), ("aspect_swap", if swap { 1.0 } else { 0.0 })];
    // The rectangle follows when the picture is known (the tool is active).
    if let Some((_, image, rect, inner, _, _)) = current(c, picture) {
        let px = frame_px(picture, inner);
        if let Some(ratio) = aspect.ratio(px, swap) {
            let r = cl::fit_to_ratio(rect, ratio, px);
            items.extend([("left", r.l), ("top", r.t), ("right", r.r), ("bottom", r.b)]);
        }
        c.app.gesture = false;
        if c.app.set_params_for(id, image, &items).is_some() {
            edited(ui, c);
            crate::graph_glue::commit(c);
        }
        return;
    }
    c.app.gesture = false;
    if c.app.set_params(&items).is_some() {
        crate::graph_glue::commit(c);
        push_card(ui, &c.app);
    }
}

fn pick_aspect(ui: &MainWindow, c: &mut Ctx, index: i32, picture: [f32; 2]) {
    let Some((_, swap)) = card_node(&c.app).and_then(|id| c.app.controls_node(id)).map(|(n, image)| aspect_of(&n, image)) else { return };
    set_aspect(ui, c, Aspect::from_index(index.max(0) as usize), swap, picture);
}

fn swap_aspect(ui: &MainWindow, c: &mut Ctx, picture: [f32; 2]) {
    let Some((aspect, swap)) = card_node(&c.app).and_then(|id| c.app.controls_node(id)).map(|(n, image)| aspect_of(&n, image)) else { return };
    if aspect.can_swap() {
        set_aspect(ui, c, aspect, !swap, picture);
    }
}

/// A discrete card edit (orientation, flip, angle typed): one undo step, then everything follows.
fn card_edit(ui: &MainWindow, c: &mut Ctx, items: &[(&str, f32)]) {
    if c.app.set_params(items).is_some() {
        crate::graph_glue::graph_edited(ui, c);
        crate::thumbs_stale(c);
    }
}

// ---- Level line tool ----

fn disarm_level(ui: &MainWindow) {
    ST.with(|st| st.borrow_mut().level = None);
    ui.global::<CropState>().set_level_armed(false);
}

fn arm_level(ui: &MainWindow, c: &mut Ctx) {
    if ST.with(|st| st.borrow().level.is_some()) {
        return disarm_level(ui);
    }
    let Some(id) = tool_node(&c.app).filter(|_| c.app.image.is_some()) else {
        return crate::graph_glue::say(ui, c, "Level needs a picture entering this node".to_owned());
    };
    ST.with(|st| st.borrow_mut().level = Some(id));
    ui.global::<CropState>().set_level_armed(true);
}

/// Release of the level line: the angle that makes it level (one undo step); the tool turns itself off.
fn level_line(ui: &MainWindow, c: &mut Ctx, a: [f32; 2], b: [f32; 2]) {
    let Some(id) = ST.with(|st| st.borrow().level) else { return };
    let Some(image) = c.app.image else { return disarm_level(ui) };
    let current = c.app.shown_node(id, image).map_or(0.0, |n| n.param("angle", image));
    // Viewer points are a uniformly scaled copy of the picture shown, which is rotated by `current`.
    let Some(angle) = cl::level_angle(current, a, b) else {
        return crate::graph_glue::say(ui, c, "Drag a longer line along something that should be level".to_owned());
    };
    disarm_level(ui);
    c.app.gesture = false;
    if c.app.set_params_for(id, image, &[("angle", angle)]).is_some() {
        crate::graph_glue::graph_edited(ui, c);
        crate::thumbs_stale(c);
    }
    crate::graph_glue::say(ui, c, format!("Rotated by {}\u{b0} (level line)", crate::controls::format_value_for(angle - current, "%")));
}

// ---- Auto level ----

/// What auto level found: the camera roll, the lines of the picture, or nothing.
enum Found {
    Roll(f32),
    Lines(f32),
    Nothing(Option<String>),
}

/// Starts auto level for the selected node: the camera roll when the file has one and nothing changes
/// the geometry before the node, else the dominant lines of the node's input (background thread).
fn auto_level(ui: &MainWindow, c: &mut Ctx) {
    let Some(id) = tool_node(&c.app) else {
        return crate::graph_glue::say(ui, c, "Auto level needs a picture entering this node".to_owned());
    };
    let (Some(image), Some(graph)) = (c.app.image, c.app.graph().cloned()) else { return };
    let Some((up, port)) = graph.input_edge(id, 0) else { return };
    let geometry_before = [NodeKind::Transform, NodeKind::LensManual, NodeKind::Stabilize, NodeKind::Panorama].into_iter().any(|k| graph.has_upstream_kind(up, k));
    let provider = c.provider.clone();
    let generation = ST.with(|st| {
        let mut st = st.borrow_mut();
        st.auto_gen += 1;
        st.auto_busy = true;
        st.auto_gen
    });
    ui.global::<CropState>().set_auto_busy(true);
    crate::graph_glue::say(ui, c, "Looking for the horizon\u{2026}".to_owned());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let roll = if geometry_before { None } else { provider.capture(image).and_then(|cap| cap.roll_deg) };
        let found = match roll.and_then(|r| cl::tilt_from_roll(r, AUTO_MAX_DEV)) {
            Some(tilt) => Found::Roll(tilt),
            None => match Evaluator::new().eval_output(&graph, up, port, image, provider.as_ref(), &CancelToken::new()) {
                Ok(Value::Images(img)) => rawgraph_fx::detect_level(&img, AUTO_MAX_DEV).map_or(Found::Nothing(None), Found::Lines),
                Err(e) => Found::Nothing(Some(format!("Auto level could not read the picture: {e}"))),
            },
        };
        let _ = weak.upgrade_in_event_loop(move |ui| finish_auto(&ui, generation, id, image, found));
    });
}

fn finish_auto(ui: &MainWindow, generation: u64, id: NodeId, image: ImageId, found: Found) {
    let (current, ctx) = ST.with(|st| {
        let mut st = st.borrow_mut();
        let current = st.auto_gen == generation;
        if current {
            st.auto_busy = false;
        }
        (current, st.ctx.as_ref().and_then(Weak::upgrade))
    });
    if !current {
        return;
    }
    ui.global::<CropState>().set_auto_busy(false);
    let Some(ctx) = ctx else { return };
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    let (tilt, source) = match found {
        Found::Roll(t) => (t, "camera level"),
        Found::Lines(t) => (t, "horizon"),
        Found::Nothing(why) => return crate::graph_glue::say(ui, &mut c, why.unwrap_or_else(|| "No clear horizon found".to_owned())),
    };
    let Some(angle) = c.app.shown_node(id, image).map(|n| cl::angle_for_input_tilt(tilt, n.toggle("flip_h", image), n.toggle("flip_v", image))) else { return };
    c.app.gesture = false;
    if c.app.set_params_for(id, image, &[("angle", angle)]).is_some() {
        crate::graph_glue::graph_edited(ui, &mut c);
        crate::thumbs_stale(&mut c);
    }
    crate::graph_glue::say(ui, &mut c, format!("Rotated by {}\u{b0} ({source})", crate::controls::format_value_for(angle, "%")));
}

/// Connects the overlay's pointer events, the bar over the picture and the node card to the project.
pub fn wire(ui: &MainWindow, ctx: &Shared) {
    ST.with(|st| st.borrow_mut().ctx = Some(Rc::downgrade(ctx)));
    let cs = ui.global::<CropState>();
    macro_rules! on {
        ($setter:ident, |$c:ident, $ui:ident $(, $a:ident)*| $body:block) => {{
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            cs.$setter(move |$($a),*| {
                let (Some($ui), Ok(mut guard)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
                let $c = &mut *guard;
                $body
            });
        }};
    }
    cs.on_grab({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |x, y, ix, iy, iw, ih| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return false };
            grab(&ui, &mut c, [x, y], ImageRect { x: ix, y: iy, w: iw, h: ih })
        }
    });
    on!(on_drag, |c, ui, kind, x, y, ix, iy, iw, ih, pw, ph| {
        drag(&ui, c, kind, [x, y], ImageRect { x: ix, y: iy, w: iw, h: ih }, [pw, ph]);
    });
    on!(on_pick_aspect, |c, ui, index, pw, ph| {
        pick_aspect(&ui, c, index, [pw, ph]);
    });
    on!(on_swap, |c, ui, pw, ph| {
        swap_aspect(&ui, c, [pw, ph]);
    });
    on!(on_card_aspect, |c, ui, index| {
        pick_aspect(&ui, c, index, shown_size());
    });
    on!(on_card_swap, |c, ui| {
        swap_aspect(&ui, c, shown_size());
    });
    on!(on_reset, |c, ui| {
        let Some((node, image, _, _, _, _)) = current(c, shown_size()) else { return };
        c.app.gesture = false;
        if set_rect(&mut c.app, node, image, CropRect::FULL) {
            edited(&ui, c);
            crate::graph_glue::commit(c);
        }
    });
    on!(on_orient, |c, ui, turns| {
        card_edit(&ui, c, &[("rotate", turns.clamp(0, 3) as f32)]);
    });
    on!(on_flip, |c, ui, axis| {
        let name = if axis == 0 { "flip_h" } else { "flip_v" };
        let Some(on) = card_node(&c.app).and_then(|id| c.app.controls_node(id)).map(|(n, image)| n.toggle(name, image)) else { return };
        card_edit(&ui, c, &[(name, if on { 0.0 } else { 1.0 })]);
    });
    // The Rotate slider: a drag is one undo step (the Controls gesture pauses the commit timer).
    on!(on_angle_edited, |c, ui, v| {
        if c.app.set_params(&[("angle", v)]).is_some() {
            push_card(&ui, &c.app);
            push(&ui, &c.app);
            crate::graph_glue::refresh_graph(&ui, c);
            crate::request_render(c);
            crate::thumbs_stale(c);
        }
    });
    on!(on_angle_text, |c, ui, text| {
        match crate::controls::parse_value(&text) {
            Some(v) => card_edit(&ui, c, &[("angle", v)]),
            None => push_card(&ui, &c.app),
        }
    });
    on!(on_auto_level, |c, ui| {
        auto_level(&ui, c);
    });
    on!(on_level_arm, |c, ui| {
        arm_level(&ui, c);
    });
    cs.on_level_cancel({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                disarm_level(&ui);
            }
        }
    });
    on!(on_level_line, |c, ui, ax, ay, bx, by, _ix, _iy, _iw, _ih| {
        level_line(&ui, c, [ax, ay], [bx, by]);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMG: ImageId = ImageId(1);

    fn graph() -> (Graph, NodeId, NodeId) {
        let mut g = Graph::new();
        let source = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let crop = g.add_node(NodeKind::Transform, [200.0, 0.0]);
        g.connect(source, crop, 0).unwrap();
        (g, source, crop)
    }

    #[test]
    fn the_tool_needs_a_selected_crop_node_with_a_picture_entering_it() {
        let (mut g, source, crop) = graph();
        assert_eq!(tool_node_in(&g, Some(crop)), Some(crop));
        assert_eq!(tool_node_in(&g, Some(source)), None, "another kind of node");
        assert_eq!(tool_node_in(&g, None), None);
        let lone = g.add_node(NodeKind::Transform, [0.0, 100.0]);
        assert_eq!(tool_node_in(&g, Some(lone)), None, "nothing enters it");
        assert_eq!(tool_node_in(&g, Some(NodeId(9999))), None);
    }

    #[test]
    fn the_viewer_shows_the_whole_picture_without_touching_the_project() {
        let (mut g, _, crop) = graph();
        {
            let n = g.node_mut(crop).unwrap();
            n.set_param("left", IMG, 0.1);
            n.set_param("top", IMG, 0.2);
            n.set_param("right", IMG, 0.7);
            n.set_param("bottom", IMG, 0.9);
            n.set_param("angle", IMG, 3.0);
            n.set_param("flip_h", IMG, 1.0);
        }
        let shown = view_graph(&g, crop, IMG);
        let n = shown.node(crop).unwrap();
        assert_eq!(rect_of(n, IMG), CropRect::FULL);
        assert!(n.toggle("show_all", IMG), "the engine draws the whole rotated picture");
        assert_eq!(n.param("angle", IMG), 3.0, "the rotation stays");
        assert!(n.toggle("flip_h", IMG), "the flips stay");
        let kept = g.node(crop).unwrap();
        assert_eq!(rect_of(kept, IMG), CropRect { l: 0.1, t: 0.2, r: 0.7, b: 0.9 }, "the project keeps its crop");
        assert!(!kept.toggle("show_all", IMG), "the project never shows everything");
        // The shown graph does not depend on the rectangle: dragging it never restarts a render.
        let mut other = g.clone();
        other.node_mut(crop).unwrap().set_param("left", IMG, 0.3);
        other.node_mut(crop).unwrap().set_param("aspect", IMG, 2.0);
        assert!(view_graph(&other, crop, IMG) == shown);
    }

    #[test]
    fn the_rectangle_round_trips_through_the_node_parameters() {
        let (mut g, _, crop) = graph();
        let r = CropRect { l: 0.25, t: 0.125, r: 0.75, b: 0.875 };
        let n = g.node_mut(crop).unwrap();
        for (name, v) in [("left", r.l), ("top", r.t), ("right", r.r), ("bottom", r.b)] {
            assert!(n.set_param(name, IMG, v));
        }
        assert_eq!(rect_of(n, IMG), r);
        let fresh = g.add_node(NodeKind::Transform, [0.0, 50.0]);
        assert!(rect_of(g.node(fresh).unwrap(), IMG).is_full(), "a new node keeps everything");
    }

    #[test]
    fn the_aspect_lives_in_the_node_and_defaults_to_free() {
        let (mut g, _, crop) = graph();
        assert_eq!(aspect_of(g.node(crop).unwrap(), IMG), (Aspect::Free, false));
        let n = g.node_mut(crop).unwrap();
        n.set_param("aspect", IMG, Aspect::R16x9.index() as f32);
        n.set_param("aspect_swap", IMG, 1.0);
        assert_eq!(aspect_of(n, IMG), (Aspect::R16x9, true));
    }

    #[test]
    fn the_frame_is_placed_on_the_whole_picture_shown() {
        // No rotation: the frame is the picture.
        let img = ImageRect { x: 10.0, y: 20.0, w: 300.0, h: 200.0 };
        assert_eq!(inner_of(0.0, [300.0, 200.0]), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(frame_rect(img, [0.0, 0.0, 1.0, 1.0]), img);
        // Rotated: a centred frame inside, and its pixel size follows.
        let p = rawgraph_fx::TransformParams { angle_deg: 8.0, ..Default::default() };
        let (bw, bh) = rawgraph_fx::expanded_size(3000, 2000, &p);
        let inner = inner_of(8.0, [bw as f32, bh as f32]);
        let f = frame_rect(ImageRect { x: 0.0, y: 0.0, w: bw as f32, h: bh as f32 }, inner);
        let (tw, th) = rawgraph_fx::transform_size(3000, 2000, &p);
        assert!((f.w - tw as f32).abs() < 3.0 && (f.h - th as f32).abs() < 3.0, "{f:?} vs {tw} x {th}");
        let px = frame_px([bw as f32, bh as f32], inner);
        assert!((px[0] - f.w).abs() < 1e-3 && (px[1] - f.h).abs() < 1e-3);
    }
}
