//! On-image handles: while a Generator gradient or Motion Blur node is selected,
//! knobs on the picture drag the node's own parameters (centre / start / end / angle / radius). The picture is
//! the viewed node's (the selection, or the pinned node): handles show when it is the node's own frame or a node
//! behind it through nothing but Crop / Rotate nodes (`frames::node_frame` maps between the two). Values go
//! through `App::set_params_for` (Individual mode, keyframes behind a Timelapse node work as for a slider) and
//! a drag is one undo step (`gesture` until release). A double-click on a knob resets what it controls. Knobs
//! and the dotted outlines (line, ring / contour) are drawn by `HandlesOverlay` (ui/viewer_overlay.slint).
//!
//! Also the white-balance "Pick neutral" picker of a Develop node: armed from the Develop card
//! (`ViewerState.wb-arm`), a click (or a dragged box) in the viewer averages the node's INPUT there (on a
//! background thread) and sets temperature / tint so that it becomes neutral; one undo step, then the picker
//! turns itself off (Esc cancels).

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use rawgraph_core::{Graph, ImageId, Node, NodeId, NodeKind};
use rawgraph_engine::{CancelToken, Evaluator, ImageProvider, Value};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::app::App;
use crate::frames::{self, NodeFrame};
use crate::handles_logic::{self as logic, Gradient, Part};
use crate::overlay::ImageRect;
use crate::provider::Provider;
use crate::{Ctx, HandlePoint, HandlesState, MainWindow, Shared, ViewerState};

/// Grab distance of a knob in viewer points.
const HIT: f32 = 10.0;
/// Spacing of the outline dots, in fractions of the picture.
const DOT_STEP: f32 = 0.012;

/// The settings a node's handles stand for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    Gradient(Gradient),
    Motion { angle: f32 },
}

#[derive(Clone)]
struct Drag {
    part: Part,
    start: Shape,
    node: NodeId,
    image: ImageId,
    frame: NodeFrame,
    /// Knob position minus the press position (fractions of the node's frame): the knob does not jump.
    offset: [f32; 2],
}

#[derive(Default)]
struct State {
    drag: Option<Drag>,
    /// Pixel size of the picture shown (reported by the viewer).
    size: [f32; 2],
    /// The selected Develop node whose white-balance picker is armed.
    wb: Option<NodeId>,
    /// A pick is being computed (generation of the newest one).
    pick_gen: u64,
    provider: Option<Arc<Provider>>,
    ctx: Option<Weak<RefCell<Ctx>>>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

/// Size of the picture the viewer shows (0 before the first frame).
pub fn shown_size() -> [f32; 2] {
    ST.with(|st| st.borrow().size)
}

/// Decoded source size of `image` (proxy, else the full size): the start of the Crop / Rotate chain.
fn source_size(image: ImageId) -> Option<(u32, u32)> {
    let provider = ST.with(|st| st.borrow().provider.clone())?;
    provider.proxy_size(image).or_else(|| provider.full_size(image))
}

/// The frame of `node` on the viewed picture (pin applied), with the viewed image. A viewed group stands
/// for the node behind its output (what the viewer renders).
pub fn frame_of(app: &App, node: NodeId) -> Option<(NodeFrame, ImageId)> {
    let (viewed, image) = crate::viewer::viewed(app)?;
    let g = app.graph()?;
    let f = frames::node_frame(g, node, frames::view_leaf(g, viewed).0, image, shown_size(), |_| source_size(image))?;
    Some((f, image))
}

/// Where the white-balance picker reads the colour under the pointer.
#[derive(Clone, Debug, PartialEq)]
enum Sample {
    /// The node's input, the box mapped into the node's frame (only Crop / Rotate in between, or none).
    Input(NodeFrame),
    /// The viewed node `leaf` (output `port`) rendered with `bypass` bypassed: the node's input through the
    /// same geometry as the picture shown (Lens Correction or Stabilize in between, which cannot be mapped
    /// back point by point). The box is taken on the viewed picture as is.
    Replay { leaf: NodeId, port: usize, bypass: Vec<NodeId> },
}

/// How the picker of `node` samples while the viewer shows `viewed` (a group: the node behind its output)
/// for `image` at `shown` pixels. `None`: `node` is not behind the picture shown.
fn sample_plan(graph: &Graph, node: NodeId, viewed: NodeId, image: ImageId, shown: [f32; 2], source: impl FnOnce(NodeId) -> Option<(u32, u32)>) -> Option<Sample> {
    let (leaf, port) = frames::view_leaf(graph, viewed);
    if let Some(f) = frames::node_frame(graph, node, leaf, image, shown, source) {
        return Some(Sample::Input(f));
    }
    if !shown.iter().all(|v| v.is_finite() && *v > 0.0) {
        return None;
    }
    frames::replay_bypass(graph, node, leaf).map(|bypass| Sample::Replay { leaf, port, bypass })
}

/// [`sample_plan`] for the App's viewer, with the viewed image.
fn sample_of(app: &App, node: NodeId) -> Option<(Sample, ImageId)> {
    let (viewed, image) = crate::viewer::viewed(app)?;
    let plan = sample_plan(app.graph()?, node, viewed, image, shown_size(), |_| source_size(image))?;
    Some((plan, image))
}

/// `graph` with `nodes` bypassed (what a replay evaluates).
fn bypassed(graph: &Graph, nodes: &[NodeId]) -> Graph {
    let mut g = graph.clone();
    for id in nodes {
        if let Some(n) = g.node_mut(*id) {
            n.bypassed = true;
        }
    }
    g
}

fn model_of(node: &Node, image: ImageId, size: [f32; 2]) -> Option<Shape> {
    let p = |name: &str| node.param(name, image);
    match node.kind {
        NodeKind::Generator if node.choice("type", image) == 0 => Some(Shape::Gradient(Gradient {
            style: node.choice("gradient_style", image) as u32,
            angle: p("gradient_angle"),
            scale: p("gradient_scale") / 100.0,
            scale_y: p("gradient_scale_y") / 100.0,
            // Frame-relative axes (migrated masks) are fractions of width / height.
            size: if node.toggle("gradient_frame_axes", image) { [1.0, 1.0] } else { size },
            center: [p("gradient_center_x") / 100.0, p("gradient_center_y") / 100.0],
        })),
        NodeKind::Blur if node.choice("kernel", image) == 3 => Some(Shape::Motion { angle: p("angle") }),
        _ => None,
    }
}

fn parts(model: &Shape) -> &'static [Part] {
    match model {
        Shape::Gradient(g) => g.parts(),
        Shape::Motion { .. } => &[Part::Motion],
    }
}

/// Position of a part in fractions of the node's frame.
fn position(model: &Shape, part: Part, size: [f32; 2]) -> [f32; 2] {
    match model {
        Shape::Gradient(g) => g.position(part),
        Shape::Motion { angle } => {
            let v = logic::motion_vector(*angle, size[0].max(size[1]) * 0.2, size);
            [0.5 + v[0], 0.5 + v[1]]
        }
    }
}

/// Parameter values after dragging `part` of `start` to `n` (fractions of the node's frame).
fn drag_values(start: &Shape, part: Part, n: [f32; 2], size: [f32; 2]) -> Vec<(&'static str, f32)> {
    match *start {
        Shape::Gradient(g) => {
            let g = g.drag(part, n);
            match part {
                Part::RadialX => vec![("gradient_scale", g.scale * 100.0)],
                Part::RadialY => vec![("gradient_scale_y", g.scale_y * 100.0)],
                Part::RadialRotate => vec![("gradient_angle", g.angle)],
                Part::Center => vec![("gradient_center_x", g.center[0] * 100.0), ("gradient_center_y", g.center[1] * 100.0)],
                _ => vec![("gradient_angle", g.angle), ("gradient_scale", g.scale * 100.0), ("gradient_center_x", g.center[0] * 100.0), ("gradient_center_y", g.center[1] * 100.0)],
            }
        }
        Shape::Motion { angle } => vec![("angle", logic::motion_angle(n, size, angle))],
    }
}

/// Outline points in fractions of the node's frame; `true` marks the strong (main) line.
fn outline(model: &Shape, size: [f32; 2]) -> Vec<([f32; 2], bool)> {
    match model {
        Shape::Gradient(g) => {
            let c = g.center;
            match g.style {
                0 => logic::dots(g.position(Part::Start), g.position(Part::End), DOT_STEP).into_iter().map(|p| (p, true)).collect(),
                2 => logic::dots(c, g.position(Part::Direction), DOT_STEP).into_iter().map(|p| (p, true)).collect(),
                3 => {
                    // Reflected: the ramp ends on both sides of the centre line.
                    let e = g.position(Part::Edge);
                    logic::dots([2.0 * c[0] - e[0], 2.0 * c[1] - e[1]], e, DOT_STEP).into_iter().map(|p| (p, true)).collect()
                }
                _ => {
                    let mut v: Vec<([f32; 2], bool)> = logic::closed_dots(&g.contour(72), DOT_STEP).into_iter().map(|p| (p, false)).collect();
                    for part in [Part::RadialX, Part::RadialY, Part::Edge] {
                        if g.parts().contains(&part) {
                            v.extend(logic::dots(c, g.position(part), DOT_STEP * 1.5).into_iter().map(|p| (p, false)));
                        }
                    }
                    v
                }
            }
        }
        Shape::Motion { .. } => logic::dots([0.5, 0.5], position(model, Part::Motion, size), DOT_STEP).into_iter().map(|p| (p, true)).collect(),
    }
}

/// The node the handles work on, the image shown, its frame and the model (None: no handles).
fn current(app: &App) -> Option<(NodeId, ImageId, NodeFrame, Shape)> {
    let id = app.node?;
    let (frame, image) = frame_of(app, id)?;
    let n = app.shown_node(id, image)?;
    if n.group().is_some() {
        return None;
    }
    let model = model_of(&n, image, frame.size)?;
    Some((id, image, frame, model))
}

fn point(f: &NodeFrame, p: [f32; 2], center: bool) -> HandlePoint {
    let v = f.to_viewed(p);
    HandlePoint { fx: v[0], fy: v[1], center }
}

/// Updates a model in place when the row count is unchanged (the overlay keeps its items), else replaces it.
fn set_points(model: ModelRc<HandlePoint>, pts: Vec<HandlePoint>) -> Option<ModelRc<HandlePoint>> {
    if model.row_count() == pts.len() {
        for (i, p) in pts.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&p) {
                model.set_row_data(i, p);
            }
        }
        None
    } else {
        Some(ModelRc::new(VecModel::from(pts)))
    }
}

/// Pushes the knob and outline positions (fractions of the picture shown) to the overlay.
pub fn push(ui: &MainWindow, app: &App) {
    let hs = ui.global::<HandlesState>();
    let (pts, lines): (Vec<HandlePoint>, Vec<HandlePoint>) = match current(app) {
        Some((_, _, f, m)) => (
            parts(&m).iter().map(|&p| point(&f, position(&m, p, f.size), p == Part::Center)).collect(),
            outline(&m, f.size).into_iter().map(|(p, strong)| point(&f, p, strong)).collect(),
        ),
        None => (Vec::new(), Vec::new()),
    };
    if let Some(m) = set_points(hs.get_points(), pts) {
        hs.set_points(m);
        hs.set_hot(-1);
    }
    if let Some(m) = set_points(hs.get_outline(), lines) {
        hs.set_outline(m);
    }
}

/// Called from the Controls refresh.
pub fn refresh(ui: &MainWindow, app: &App) {
    if current(app).is_none() {
        ST.with(|st| st.borrow_mut().drag = None);
    }
    // The picker belongs to the White Balance target: the selected Develop node, or the Develop member of
    // the selected group (its card is open).
    let armed = ST.with(|st| st.borrow().wb);
    if armed.is_some() && armed != app.wb_node() {
        disarm(ui);
    }
    crate::viewer::push(ui, app);
    push(ui, app);
}

/// The Controls rows follow a drag (updated in place, the sliders keep their state).
fn sync_rows(ui: &MainWindow, app: &App, names: &[&str]) {
    for (i, row) in app.params().iter().enumerate() {
        if names.contains(&row.name) {
            crate::update_param_row(ui, i, row);
        }
    }
}

fn nearest(model: &Shape, f: &NodeFrame, img: ImageRect, p: [f32; 2]) -> Option<(usize, Part)> {
    parts(model)
        .iter()
        .enumerate()
        .map(|(i, &part)| {
            let s = img.to_screen(f.to_viewed(position(model, part, f.size)));
            (i, part, (s[0] - p[0]).hypot(s[1] - p[1]))
        })
        .filter(|(_, _, d)| *d <= HIT)
        .min_by(|a, b| a.2.total_cmp(&b.2))
        .map(|(i, part, _)| (i, part))
}

/// Press in the viewer: grabs a knob when the pointer is on one. `false`: the viewer pans as usual.
fn grab(ui: &MainWindow, c: &mut Ctx, p: [f32; 2], img: ImageRect) -> bool {
    let Some((node, image, frame, model)) = current(&c.app) else { return false };
    let (Some((i, part)), Some(press)) = (nearest(&model, &frame, img, p), img.to_frac(p)) else { return false };
    let at = position(&model, part, frame.size);
    let press = frame.to_frame(press);
    let offset = [at[0] - press[0], at[1] - press[1]];
    ST.with(|st| st.borrow_mut().drag = Some(Drag { part, start: model, node, image, frame, offset }));
    c.app.gesture = true;
    ui.global::<HandlesState>().set_hot(i as i32);
    true
}

/// Pointer events: kind 1 move, 2 release, 3 hover.
fn drag(ui: &MainWindow, c: &mut Ctx, kind: i32, p: [f32; 2], img: ImageRect) {
    let hs = ui.global::<HandlesState>();
    let drag = ST.with(|st| st.borrow().drag.clone());
    match (kind, drag) {
        (1, Some(d)) => {
            let Some(v) = img.to_frac(p) else { return };
            let f = d.frame.to_frame(v);
            let n = [f[0] + d.offset[0], f[1] + d.offset[1]];
            let values = drag_values(&d.start, d.part, n, d.frame.size);
            let differs = c.app.shown_node(d.node, d.image).is_some_and(|node| values.iter().any(|(name, v)| (node.param(name, d.image) - v).abs() > 1e-5));
            if differs && c.app.set_params_for(d.node, d.image, &values).is_some() {
                push(ui, &c.app);
                sync_rows(ui, &c.app, &values.iter().map(|(n, _)| *n).collect::<Vec<_>>());
                crate::request_render(c);
                crate::thumbs_stale(c);
            }
        }
        (2, Some(_)) => {
            ST.with(|st| st.borrow_mut().drag = None);
            c.app.gesture = false;
            // One undo step per drag.
            crate::graph_glue::commit(c);
            hs.set_hot(-1);
        }
        (3, None) => {
            let hot = current(&c.app).and_then(|(_, _, f, m)| nearest(&m, &f, img, p)).map_or(-1, |(i, _)| i as i32);
            if hs.get_hot() != hot {
                hs.set_hot(hot);
            }
        }
        _ => {}
    }
}

/// The parameters a double-click on knob `part` of `model` resets.
fn reset_names(model: &Shape, part: Part) -> &'static [&'static str] {
    match model {
        Shape::Gradient(_) => logic::gradient_reset_names(part),
        Shape::Motion { .. } => &["angle"],
    }
}

/// Double-click on knob `index`: resets what it controls (one undo step).
fn reset(ui: &MainWindow, c: &mut Ctx, index: usize) {
    let Some((node, image, _, model)) = current(&c.app) else { return };
    let Some(&part) = parts(&model).get(index) else { return };
    let Some(kind) = c.app.graph().and_then(|g| g.node(node)).map(|n| n.kind) else { return };
    let names = reset_names(&model, part);
    let values: Vec<(&str, f32)> = names.iter().filter_map(|name| kind.param_spec(name).map(|s| (*name, s.default))).collect();
    c.app.gesture = false;
    if c.app.set_params_for(node, image, &values).is_some() {
        crate::graph_glue::commit(c);
        push(ui, &c.app);
        sync_rows(ui, &c.app, names);
        crate::request_render(c);
        crate::thumbs_stale(c);
    }
}

// ---- white-balance picker ----

fn disarm(ui: &MainWindow) {
    ST.with(|st| {
        let mut st = st.borrow_mut();
        st.wb = None;
        st.pick_gen += 1;
    });
    ui.global::<ViewerState>().set_wb_armed(false);
}

/// "Pick neutral" of the Develop card: arms the picker for the selected Develop node (again: disarms).
fn arm(ui: &MainWindow, c: &mut Ctx) {
    if ST.with(|st| st.borrow().wb.is_some()) {
        return disarm(ui);
    }
    let Some(node) = c.app.wb_node() else { return };
    if sample_of(&c.app, node).is_none() {
        return crate::graph_glue::say(ui, c, "Pick neutral needs this node's picture in the viewer (unpin the viewer or view a node behind it)".to_owned());
    }
    ST.with(|st| st.borrow_mut().wb = Some(node));
    ui.global::<ViewerState>().set_wb_armed(true);
}

/// Parameter values to set and an optional note (the colour lies beyond the ranges).
pub type NeutralValues = (Vec<(&'static str, f32)>, Option<String>);

/// Parameter values of a Develop node that make the colour `c` of its input neutral, and a note when the
/// colour lies beyond the ranges.
pub fn values_for_sample(n: &Node, image: ImageId, capture: Option<&rawgraph_core::CaptureInfo>, c: [f32; 3]) -> Result<NeutralValues, String> {
    if c.iter().any(|v| !v.is_finite() || *v <= 1e-6) {
        return Err("Pick a grey area: every channel must be above black".to_owned());
    }
    let (values, error) = match n.kind {
        NodeKind::Develop if n.toggle("wb_relative", image) => {
            let ((t, tn), e) = logic::neutral_shift(c, (n.param("shift_temp", image), n.param("shift_tint", image))).ok_or("No neutral setting found")?;
            (vec![("shift_temp", t), ("shift_tint", tn)], e)
        }
        NodeKind::Develop => {
            let s = rawgraph_core::develop_settings(n, image, capture);
            let ((k, tn), e) = logic::neutral_absolute(c, s.as_shot, s.effective).ok_or("No neutral setting found")?;
            (vec![("wb", 1.0), ("temperature", k), ("tint", tn)], e)
        }
        _ => return Err("This node has no white balance".to_owned()),
    };
    Ok((values, logic::beyond_range(error).then(|| "This colour is beyond the white-balance range; the closest setting was used".to_owned())))
}

/// The box (fractions of the node's input) of a click / drag from `a` to `b` (viewer points); a click takes
/// an 18-point square around the pointer.
fn pick_box(frame: &NodeFrame, img: ImageRect, a: [f32; 2], b: [f32; 2]) -> Option<([f32; 2], [f32; 2])> {
    let (a, b) = if (a[0] - b[0]).hypot(a[1] - b[1]) <= 3.0 { ([b[0] - 9.0, b[1] - 9.0], [b[0] + 9.0, b[1] + 9.0]) } else { (a, b) };
    let corners = [[a[0], a[1]], [b[0], a[1]], [a[0], b[1]], [b[0], b[1]]];
    let mut lo = [f32::INFINITY; 2];
    let mut hi = [f32::NEG_INFINITY; 2];
    for p in corners {
        let f = frame.to_frame(img.to_frac(p)?);
        for k in 0..2 {
            lo[k] = lo[k].min(f[k]);
            hi[k] = hi[k].max(f[k]);
        }
    }
    (hi[0] > 0.0 && hi[1] > 0.0 && lo[0] < 1.0 && lo[1] < 1.0).then_some((lo, hi))
}

/// Release of the picker in the viewer: samples the node's input in a background thread, then sets the values.
fn pick(ui: &MainWindow, c: &mut Ctx, a: [f32; 2], b: [f32; 2], img: ImageRect) {
    let Some(node) = ST.with(|st| st.borrow().wb) else { return };
    let Some((plan, image)) = sample_of(&c.app, node) else { return disarm(ui) };
    // A replay renders the picture shown, so the box is taken on it as is.
    let frame = match &plan {
        Sample::Input(f) => f.clone(),
        Sample::Replay { .. } => NodeFrame::unmapped(shown_size()),
    };
    let Some((lo, hi)) = pick_box(&frame, img, a, b) else {
        return crate::graph_glue::say(ui, c, "Click on the picture to pick a neutral point".to_owned());
    };
    let (Some(graph), Some(provider)) = (c.app.graph().cloned(), ST.with(|st| st.borrow().provider.clone())) else { return };
    let Some((up, port)) = graph.input_edge(node, 0) else {
        return crate::graph_glue::say(ui, c, "Connect an image to pick a neutral point".to_owned());
    };
    // What to evaluate: the node's input, or the viewed node with the colour nodes from `node` on bypassed.
    let (eval_graph, eval_node, eval_port) = match plan {
        Sample::Input(_) => (graph.clone(), up, port),
        Sample::Replay { leaf, port, bypass } => (bypassed(&graph, &bypass), leaf, port),
    };
    let generation = ST.with(|st| {
        let mut st = st.borrow_mut();
        st.pick_gen += 1;
        st.pick_gen
    });
    crate::graph_glue::say(ui, c, "Picking the neutral point\u{2026}".to_owned());
    let weak = ui.as_weak();
    let tone = crate::render::tone();
    std::thread::spawn(move || {
        let mut eval = Evaluator::new();
        eval.set_view_tone(tone);
        let sample = match eval.eval_output(&eval_graph, eval_node, eval_port, image, provider.as_ref(), &CancelToken::new()) {
            Ok(Value::Images(img)) => Ok(logic::mean_in_box(img.data(), img.width(), img.height(), lo, hi)),
            Err(e) => Err(format!("The neutral point could not be read: {e}")),
        };
        let capture = provider.capture(image);
        let _ = weak.upgrade_in_event_loop(move |ui| finish_pick(&ui, generation, node, image, graph, capture, sample));
    });
}

fn finish_pick(ui: &MainWindow, generation: u64, node: NodeId, image: ImageId, graph: Graph, capture: Option<rawgraph_core::CaptureInfo>, sample: Result<[f32; 3], String>) {
    let (current, ctx) = ST.with(|st| {
        let st = st.borrow();
        (st.pick_gen == generation && st.wb == Some(node), st.ctx.as_ref().and_then(Weak::upgrade))
    });
    let (true, Some(ctx)) = (current, ctx) else { return };
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    let result = sample.and_then(|rgb| {
        let n = graph.node(node).ok_or("The node no longer exists")?;
        values_for_sample(n, image, capture.as_ref(), rgb)
    });
    match result {
        Ok((values, note)) => {
            disarm(ui);
            c.app.gesture = false;
            if c.app.set_params_for(node, image, &values).is_some() {
                crate::graph_glue::commit(&mut c);
                crate::refresh_params(ui, &c.app);
                crate::request_render(&c);
                crate::thumbs_stale(&mut c);
            }
            crate::graph_glue::say(ui, &mut c, note.unwrap_or_else(|| "White balance set from the picked area".to_owned()));
        }
        // The picker stays armed: another click may find a grey area.
        Err(e) => crate::graph_glue::say(ui, &mut c, e),
    }
}

/// Connects the overlay's pointer events, the picker and the viewer bar to the project.
pub fn wire(ui: &MainWindow, ctx: &Shared) {
    ST.with(|st| {
        let mut st = st.borrow_mut();
        st.ctx = Some(Rc::downgrade(ctx));
        st.provider = ctx.try_borrow().ok().map(|c| c.provider.clone());
    });
    crate::viewer::wire_state(ui, ctx);
    let hs = ui.global::<HandlesState>();
    hs.on_grab({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |x, y, ix, iy, iw, ih| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return false };
            grab(&ui, &mut c, [x, y], ImageRect { x: ix, y: iy, w: iw, h: ih })
        }
    });
    hs.on_drag({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |kind, x, y, ix, iy, iw, ih| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            drag(&ui, &mut c, kind, [x, y], ImageRect { x: ix, y: iy, w: iw, h: ih });
        }
    });
    hs.on_reset({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            if index >= 0 {
                reset(&ui, &mut c, index as usize);
            }
        }
    });
    hs.on_frame({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |pw, ph| {
            ST.with(|st| st.borrow_mut().size = [pw, ph]);
            if let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) {
                push(&ui, &c.app);
                // The crop rectangle is placed on the picture shown (its frame depends on the size).
                crate::crop::push(&ui, &c.app);
                crate::brush::refresh(&ui, &c.app);
                crate::spot::refresh(&ui, &c.app);
            }
        }
    });
    let vs = ui.global::<ViewerState>();
    vs.on_exposure_from_track(crate::viewer::exposure_from_track);
    vs.on_wb_arm({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            arm(&ui, &mut c);
        }
    });
    vs.on_wb_cancel({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                disarm(&ui);
            }
        }
    });
    vs.on_wb_pick({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |ax, ay, bx, by, ix, iy, iw, ih| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            pick(&ui, &mut c, [ax, ay], [bx, by], ImageRect { x: ix, y: iy, w: iw, h: ih });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_motion_knob_follows_the_angle() {
        let m = Shape::Motion { angle: 0.0 };
        let size = [200.0, 100.0];
        let at = position(&m, Part::Motion, size);
        assert!(at[0] > 0.5 && (at[1] - 0.5).abs() < 1e-6);
        let v = drag_values(&m, Part::Motion, [0.5, 1.0], size);
        assert!((v[0].1 - 90.0).abs() < 1e-3);
        assert!(!outline(&m, size).is_empty(), "the arrow shaft is outlined");
        assert_eq!(reset_names(&m, Part::Motion), &["angle"]);
    }

    #[test]
    fn every_reset_name_is_a_parameter_of_the_node() {
        let g = Gradient { style: 1, angle: 0.0, scale: 0.5, scale_y: 0.5, size: [1.0, 1.0], center: [0.5, 0.5] };
        for style in 0..5 {
            let m = Shape::Gradient(Gradient { style, ..g });
            for &part in parts(&m) {
                for name in reset_names(&m, part) {
                    assert!(NodeKind::Generator.param_spec(name).is_some(), "{name}");
                }
            }
            if style != 0 && style != 2 {
                assert!(!outline(&m, [100.0, 100.0]).is_empty(), "style {style} has an outline");
            }
        }
        assert!(NodeKind::Blur.param_spec("angle").is_some());
    }

    #[test]
    fn a_develop_pick_sets_custom_white_balance_that_neutralises_the_patch() {
        let mut g = Graph::default();
        let id = g.add_node(NodeKind::Develop, [0.0, 0.0]);
        let n = g.node(id).unwrap().clone();
        let (values, note) = values_for_sample(&n, ImageId(1), None, [0.24, 0.18, 0.12]).unwrap();
        assert_eq!(values[0], ("wb", 1.0), "Custom");
        assert_eq!(values.iter().map(|v| v.0).collect::<Vec<_>>(), ["wb", "temperature", "tint"]);
        assert!(note.is_none());
        assert!(values_for_sample(&n, ImageId(1), None, [0.0, 0.2, 0.2]).is_err(), "black channel");
        let mut rel = n;
        rel.set_param("wb_relative", ImageId(1), 1.0);
        let (values, _) = values_for_sample(&rel, ImageId(1), None, [0.2, 0.18, 0.15]).unwrap();
        assert_eq!(values.iter().map(|v| v.0).collect::<Vec<_>>(), ["shift_temp", "shift_tint"]);
        let exposure = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let other = g.node(exposure).unwrap().clone();
        assert!(values_for_sample(&other, ImageId(1), None, [0.2, 0.2, 0.2]).is_err());
    }

    #[test]
    fn the_pick_button_has_a_themed_eyedropper_icon() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let svg = std::fs::read_to_string(root.join("../../assets/icons/eyedropper.svg")).expect("assets/icons/eyedropper.svg");
        assert!(svg.contains("viewBox=\"0 0 24 24\"") && svg.contains("stroke=\"currentColor\""), "the shared icon grid, tinted");
        let widgets = std::fs::read_to_string(root.join("ui/widgets.slint")).unwrap();
        assert!(widgets.contains("eyedropper: @image-url(\"../../../assets/icons/eyedropper.svg\")"), "registered in Icons");
        let card = std::fs::read_to_string(root.join("ui/node_sections.slint")).unwrap();
        assert!(card.contains("source: Icons.eyedropper"), "the White Balance card shows it");
    }

    /// Source -> Develop group (Develop -> ... -> Lens Correction); returns the graph, the group and its members.
    fn develop_group() -> (Graph, NodeId, Vec<NodeId>) {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let group = g.insert_macro(&rawgraph_core::graph::develop_preset().unwrap(), [200.0, 0.0]).unwrap();
        let members = g.node(group).unwrap().group().unwrap().members.clone();
        g.connect(src, members[0], 0).unwrap();
        (g, group, members)
    }

    #[test]
    fn the_picker_works_with_the_develop_group_viewed_through_its_lens_correction() {
        let (g, group, members) = develop_group();
        let (dev, lens) = (members[0], *members.last().unwrap());
        assert_eq!(g.node(lens).unwrap().kind, NodeKind::LensManual);
        let shown = [300.0, 200.0];
        // The group itself has no wires: without resolving it nothing is upstream of it.
        assert_eq!(frames::handle_chain(&g, dev, group), None);
        match sample_plan(&g, dev, group, ImageId(1), shown, |_| Some((300, 200))) {
            Some(Sample::Replay { leaf, port, bypass }) => {
                assert_eq!((leaf, port), (lens, 0), "the node behind the group's output");
                assert!(bypass.contains(&dev), "the Develop node's own correction is left out");
                assert!(!bypass.contains(&lens), "the lens geometry stays, so the box matches the picture");
                assert_eq!(bypass.len(), members.len() - 1, "every colour node from Develop on");
                // The replayed graph bypasses exactly those nodes.
                let r = bypassed(&g, &bypass);
                assert!(r.node(dev).unwrap().is_bypassed() && !r.node(lens).unwrap().is_bypassed());
                assert!(!g.node(dev).unwrap().is_bypassed(), "the project graph is untouched");
            }
            other => panic!("expected a replay, got {other:?}"),
        }
        assert!(sample_plan(&g, dev, group, ImageId(1), [0.0, 0.0], |_| None).is_none(), "no picture yet");
    }

    #[test]
    fn the_picker_samples_the_input_directly_when_nothing_unmappable_lies_in_between() {
        let (g, _, members) = develop_group();
        let dev = members[0];
        // The Develop node selected (inside or outside a group): its own picture, unchanged.
        let own = sample_plan(&g, dev, dev, ImageId(1), [300.0, 200.0], |_| None);
        assert_eq!(own, Some(Sample::Input(NodeFrame::unmapped([300.0, 200.0]))));
        // A colour node behind it is viewed: still the plain input.
        assert!(matches!(sample_plan(&g, dev, members[1], ImageId(1), [300.0, 200.0], |_| None), Some(Sample::Input(_))));
        // A node upstream of the Develop node shows nothing of it.
        assert_eq!(sample_plan(&g, members[1], dev, ImageId(1), [300.0, 200.0], |_| None), None);
    }
}
