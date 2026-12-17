//! Glue between the specialised Controls editors (curve editor, gradient editor, colour pickers;
//! `ui/editor_types.slint`) and the open project. The rules are in `curve_logic.rs` and
//! `editor_logic.rs`; this file reads the selected node, forwards pointer events to those rules,
//! stores the result through the node's own setters (`set_data` / `set_param`, so the core's
//! validation applies and All/Individual mode is respected) and pushes the visuals back.
//!
//! Edits during a drag keep Live Save quiet through `EditorState.gesture`; the library gets one
//! write after the release (there is no undo history in the Slint frontend yet).

use std::cell::RefCell;
use std::sync::{mpsc, Arc};
use std::time::Instant;

use rawgraph_core::{ImageId, Node, NodeId, NodeKind};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::app::App;
use crate::curve_logic::{self as cl, Event, PlotRect};
use crate::editor_logic as el;
use crate::{EditorLogic, EditorState, MainWindow, Shared};

const BAR_W: usize = 256;
const BAR_H: usize = 24;

struct State {
    curve: cl::Interaction,
    grad: el::GradInteraction,
    pickers: [el::Picker; 3],
    node: Option<NodeId>,
    message: Option<String>,
    start: Instant,
    /// Histogram behind the curve: (curve node, image, path) of the newest finished one.
    hist: Option<(NodeId, ImageId, String)>,
    /// (curve node, image, project token) of the newest histogram request (one per state).
    hist_asked: Option<(NodeId, ImageId, u64)>,
    hist_tx: Option<mpsc::Sender<HistJob>>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State {
        curve: cl::Interaction::default(),
        grad: el::GradInteraction::default(),
        pickers: [el::Picker::default(), el::Picker::default(), el::Picker::default()],
        node: None,
        message: None,
        start: Instant::now(),
        hist: None,
        hist_asked: None,
        hist_tx: None,
    });
}

// ---- histogram of the picture entering the Curves node ----
//
// The scopes' histogram is of the viewed node's display-transformed output, not of the curve's
// input, and it is binned on the display axis. So a small worker of its own evaluates the node's
// input (at the 1600 px preview size, its evaluator cache kept between requests, so dragging the
// curve re-uses it) and bins it on the curve's perceptual axis. The render worker is not involved.

struct HistJob {
    graph: rawgraph_core::Graph,
    node: NodeId,
    image: ImageId,
}

fn spawn_hist_worker(provider: Arc<crate::provider::Provider>, weak: slint::Weak<MainWindow>) -> Option<mpsc::Sender<HistJob>> {
    let (tx, rx) = mpsc::channel::<HistJob>();
    std::thread::Builder::new()
        .name("rawgraph-curve-hist".into())
        .spawn(move || {
            let mut eval = rawgraph_engine::Evaluator::new();
            let mut done: Option<(NodeId, ImageId, u64)> = None;
            while let Ok(mut job) = rx.recv() {
                // Latest wins.
                while let Ok(newer) = rx.try_recv() {
                    job = newer;
                }
                if crate::idle_preview::skipped(&job.graph) {
                    continue;
                }
                let source = crate::provider::PreviewProvider(provider.as_ref());
                let Some((up, port)) = job.graph.input_edge(job.node, 0) else { continue };
                let Ok(fp) = eval.fingerprint(&job.graph, up, job.image, &source) else { continue };
                let key = (job.node, job.image, fp ^ (port as u64).rotate_left(17));
                if done == Some(key) {
                    continue;
                }
                let cancel = rawgraph_engine::CancelToken::new();
                let Ok(rawgraph_engine::Value::Images(img)) = eval.eval_output(&job.graph, up, port, job.image, &source, &cancel) else { continue };
                let pixels = img.width() as usize * img.height() as usize;
                let path = cl::hist_path(&cl::hist_heights(&cl::luminance_counts(img.data(), pixels)));
                done = Some(key);
                let (node, image) = (job.node, job.image);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    let show = ST.with(|st| {
                        let mut st = st.borrow_mut();
                        st.hist = Some((node, image, path.clone()));
                        st.node == Some(node)
                    });
                    if show && ui.global::<EditorState>().get_curve_channel() == 0 {
                        ui.global::<EditorState>().set_curve_hist_path(path.into());
                    }
                });
            }
        })
        .ok()?;
    Some(tx)
}

/// Asks for the histogram of the input of Curves node `node` for `image` (once per project state).
fn request_hist(app: &App, st: &mut State, node: NodeId, image: ImageId) {
    let key = (node, image, app.token);
    if st.hist_asked == Some(key) {
        return;
    }
    let Some(graph) = app.graph() else { return };
    if let Some(tx) = &st.hist_tx {
        if tx.send(HistJob { graph: graph.clone(), node, image }).is_ok() {
            st.hist_asked = Some(key);
        }
    }
}

fn now_ms(st: &State) -> u64 {
    st.start.elapsed().as_millis() as u64
}

/// The node the editors work on: the selected node, or for a selected group the Curves node
/// whose section the group shows (the curve editor then edits that child).
fn target(app: &App) -> Option<NodeId> {
    app.group_curve_node().or(app.node)
}

/// Which editor the selected node shows: 1 curves, 2 gradient, 0 none.
pub fn editor_kind(app: &App) -> i32 {
    let Some((n, image)) = target(app).and_then(|id| app.controls_node(id)) else { return 0 };
    if crate::controls::has_editor(n.kind, n.choice("type", image)) { i32::from(n.kind == NodeKind::PointCurve) + 2 * i32::from(n.kind == NodeKind::Generator) } else { 0 }
}

/// Runs `f` on the selected node and the current image; marks the project edited when `f` says so.
fn edit<R>(app: &mut App, f: impl FnOnce(&mut Node, ImageId) -> (R, bool)) -> Option<R> {
    let id = target(app)?;
    let valid = app.controls_image(id);
    let image = valid.unwrap_or(ImageId(0));
    let n = app.project.as_mut()?.graph.node_mut(id)?;
    let mode = n.mode;
    if valid.is_none() { n.mode = rawgraph_core::Mode::All; }
    let (r, changed) = f(n, image);
    n.mode = mode;
    if changed {
        app.touch();
    }
    Some(r)
}

fn color(rgb: [f32; 3]) -> slint::Color {
    slint::Color::from_rgb_u8(el::to_u8(rgb[0]), el::to_u8(rgb[1]), el::to_u8(rgb[2]))
}

fn picker_state(p: &el::Picker, rgb: [f32; 3]) -> crate::PickerState {
    let shown = rgb.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
    let [r, g, b, hh, ss, vv] = p.field_texts(shown).map(slint::SharedString::from);
    crate::PickerState { color: color(shown), h: p.hsv[0], s: p.hsv[1], v: p.hsv[2], hex: el::hex(shown).into(), previous: color(p.previous), r, g, b, hh, ss, vv }
}

fn solid_rgb(n: &Node, image: ImageId) -> [f32; 3] {
    ["solid_r", "solid_g", "solid_b"].map(|k| n.param(k, image))
}

/// Pushes everything the editors show for the current selection. Called after every selection or
/// parameter refresh (`refresh_params`) and after each editor event.
pub fn refresh(ui: &MainWindow, app: &App) {
    let kind = editor_kind(app);
    let es = ui.global::<EditorState>();
    es.set_kind(kind);
    ST.with(|st| {
        let mut st = st.borrow_mut();
        let tid = target(app);
        if st.node != tid {
            st.node = tid;
            crate::guard_update(|g| g.editor_target_changed());
            st.curve = cl::Interaction::default();
            st.grad = el::GradInteraction::default();
            st.message = None;
        }
        if let Some((n, image)) = tid.and_then(|id| app.controls_node(id)) {
            if kind == 1 {
                push_curve(&es, &n, image, &st);
                // The histogram of the picture entering the node (L channel). A curve drag changes the
                // token but not the input: the worker sees the same fingerprint and skips the work.
                let channel = cl::visible_channel(&n, image);
                let shown = st.hist.as_ref().filter(|(node, img, _)| Some(*node) == tid && *img == image).map(|(_, _, p)| p.clone());
                es.set_curve_hist_path(shown.filter(|_| channel == 0).unwrap_or_default().into());
                if let (Some(id), Some(valid)) = (tid, tid.and_then(|id| app.controls_image(id))) {
                    if channel == 0 {
                        request_hist(app, &mut st, id, valid);
                    }
                }
            } else if kind == 2 {
                push_gradient(&es, &n, image, &mut st);
            }
            if n.kind == NodeKind::Generator && n.choice("type", image) == 3 {
                let rgb = solid_rgb(&n, image);
                st.pickers[0].sync(rgb);
                es.set_solid(picker_state(&st.pickers[0], rgb));
            }
        }
        // The brush colour of a Draw node in Colour mode (also the Draw inside a selected group).
        let rgb = crate::source_controls::sections::brush().colour;
        st.pickers[2].sync(rgb);
        es.set_brush(picker_state(&st.pickers[2], rgb));
    });
}

fn push_curve(es: &EditorState<'_>, n: &Node, image: ImageId, st: &State) {
    es.set_curve_mode(n.choice("curve_mode", image) as i32);
    let channel = cl::visible_channel(n, image);
    let points = cl::curve_for(n, image, channel);
    es.set_curve_channel(i32::from(channel));
    es.set_curve_modified(ModelRc::new(VecModel::from(cl::modified_channels(n, image).to_vec())));
    es.set_curve_path(cl::curve_path(&points).into());
    es.set_curve_ref_path(cl::reference_path(channel).into());
    es.set_curve_grid_path(cl::grid_path().into());
    es.set_curve_hue_strip(matches!(channel, 5 | 6));
    let sel = st.curve.selected.filter(|i| *i < points.len());
    es.set_curve_readout(sel.and_then(|i| cl::y_readout(channel, points[i][1])).unwrap_or_default().into());
    let fields = cl::point_fields(&points, sel);
    es.set_curve_point_shown(fields.is_some());
    let (x, y) = fields.unwrap_or_default();
    es.set_curve_point_in(x.into());
    es.set_curve_point_out(y.into());
    es.set_curve_message(st.message.clone().unwrap_or_default().into());
    let pts: Vec<crate::CurvePt> = points.iter().enumerate().map(|(i, p)| crate::CurvePt { x: p[0], y: p[1], selected: Some(i) == sel }).collect();
    es.set_curve_points(ModelRc::new(VecModel::from(pts)));
}

fn smoothness(n: &Node, image: ImageId) -> f32 {
    if n.choice("ramp_interpolation", image) == 1 { n.param("ramp_smoothness", image) / 100.0 } else { 0.0 }
}

fn push_gradient(es: &EditorState<'_>, n: &Node, image: ImageId, st: &mut State) {
    let ramp = el::ramp_of(n, image);
    let px = el::ramp_pixels(&ramp, smoothness(n, image), BAR_W, BAR_H);
    es.set_grad_bar(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&px, BAR_W as u32, BAR_H as u32)));
    let lane = st.grad.lane;
    let sel = st.grad.selected.filter(|i| *i < el::positions(&ramp, lane).len());
    let mut stops = Vec::new();
    for (i, s) in ramp.colors.iter().enumerate() {
        stops.push(crate::GradStop { pos: s.position, lane: 0, selected: lane == 0 && sel == Some(i), color: color(s.color.map(|v| v.clamp(0.0, 1.0))) });
    }
    for (i, s) in ramp.opacities.iter().enumerate() {
        stops.push(crate::GradStop { pos: s.position, lane: 1, selected: lane == 1 && sel == Some(i), color: color([s.opacity; 3]) });
    }
    es.set_grad_stops(ModelRc::new(VecModel::from(stops)));
    match sel {
        Some(i) => {
            let len = el::positions(&ramp, lane).len();
            es.set_grad_lane(lane as i32);
            es.set_grad_position(el::positions(&ramp, lane)[i]);
            es.set_grad_has_midpoint(i + 1 < len);
            if lane == el::LANE_COLOR {
                es.set_grad_midpoint(ramp.colors[i].midpoint);
                st.pickers[1].sync(ramp.colors[i].color);
                es.set_stop(picker_state(&st.pickers[1], ramp.colors[i].color));
            } else {
                es.set_grad_opacity(ramp.opacities[i].opacity);
                es.set_grad_midpoint(ramp.opacities[i].midpoint);
            }
        }
        None => es.set_grad_lane(-1),
    }
}

fn curve_event(ui: &MainWindow, c: &mut crate::Ctx, code: i32, x: f32, y: f32, w: f32, h: f32) {
    let Some(ev) = Event::from_code(code) else { return };
    let Some((n, image)) = target(&c.app).and_then(|id| c.app.controls_node(id)) else { return };
    let channel = cl::visible_channel(&n, image);
    let mut points = cl::curve_for(&n, image, channel);
    drop(n);
    let out = ST.with(|st| {
        let mut st = st.borrow_mut();
        let now = now_ms(&st);
        let out = st.curve.handle(&mut points, ev, [x, y], PlotRect::sized(w, h), channel, now);
        if out.message.is_some() || out.changed || ev == Event::Down {
            st.message = out.message.clone();
        }
        out
    });
    if out.changed {
        let stored = edit(&mut c.app, |n, image| {
            let r = cl::store_channel(n, image, channel, points);
            let ok = r.is_ok();
            (r, ok)
        });
        if let Some(Err(e)) = stored {
            ST.with(|st| st.borrow_mut().message = Some(e));
        }
        crate::request_render(c);
        crate::thumbs_stale(c);
    }
    refresh(ui, &c.app);
}

/// A typed in (`field` 0) or out (1) value of the selected point.
fn curve_point_set(ui: &MainWindow, c: &mut crate::Ctx, field: i32, text: &str) {
    let Some((n, image)) = target(&c.app).and_then(|id| c.app.controls_node(id)) else { return };
    let channel = cl::visible_channel(&n, image);
    let mut points = cl::curve_for(&n, image, channel);
    drop(n);
    let Some(i) = ST.with(|st| st.borrow().curve.selected).filter(|i| *i < points.len()) else { return };
    if cl::set_point_field(&mut points, i, field, text, channel) {
        let stored = edit(&mut c.app, |n, image| {
            let r = cl::store_channel(n, image, channel, points);
            let ok = r.is_ok();
            (r, ok)
        });
        ST.with(|st| st.borrow_mut().message = stored.and_then(Result::err));
        crate::request_render(c);
        crate::thumbs_stale(c);
    }
    refresh(ui, &c.app);
}

fn gradient_event(ui: &MainWindow, c: &mut crate::Ctx, code: i32, x: f32, y: f32, w: f32, h: f32) {
    let Some(ev) = Event::from_code(code) else { return };
    let Some((mut ramp, smooth)) = c.app.node.and_then(|id| c.app.controls_node(id)).map(|(n, image)| (el::ramp_of(&n, image), smoothness(&n, image))) else { return };
    let changed = ST.with(|st| {
        let mut st = st.borrow_mut();
        let now = now_ms(&st);
        st.grad.handle(&mut ramp, ev, x, y, w, h, smooth, now)
    });
    if changed {
        edit(&mut c.app, |n, image| ((), el::store_ramp(n, image, ramp)));
        crate::request_render(c);
        crate::thumbs_stale(c);
    }
    refresh(ui, &c.app);
}

/// A field of the selected stop: 0 position, 1 opacity, 2 midpoint.
fn gradient_set(ui: &MainWindow, c: &mut crate::Ctx, field: i32, v: f32) {
    let Some(mut ramp) = c.app.node.and_then(|id| c.app.controls_node(id)).map(|(n, image)| el::ramp_of(&n, image)) else { return };
    let (lane, sel) = ST.with(|st| (st.borrow().grad.lane, st.borrow().grad.selected));
    let Some(i) = sel.filter(|i| *i < el::positions(&ramp, lane).len()) else { return };
    if !v.is_finite() {
        return;
    }
    match field {
        0 => el::move_stop(&mut ramp, lane, i, v),
        1 if lane == el::LANE_OPACITY => ramp.opacities[i].opacity = v.clamp(0.0, 1.0),
        2 => {
            let m = v.clamp(0.01, 0.99);
            if lane == el::LANE_COLOR { ramp.colors[i].midpoint = m } else { ramp.opacities[i].midpoint = m }
        }
        _ => return,
    }
    edit(&mut c.app, |n, image| ((), el::store_ramp(n, image, ramp)));
    crate::request_render(c);
    crate::thumbs_stale(c);
    refresh(ui, &c.app);
}

/// Current colour of picker `target` (0 solid colour, 1 selected gradient stop, 2 brush colour).
fn current_rgb(app: &App, target: i32) -> Option<[f32; 3]> {
    if target == 2 {
        return Some(crate::source_controls::sections::brush().colour);
    }
    let (n, image) = app.controls_node(app.node?)?;
    if target == 0 {
        return Some(solid_rgb(&n, image));
    }
    let i = ST.with(|st| st.borrow().grad.selected)?;
    el::ramp_of(&n, image).colors.get(i).map(|s| s.color)
}

fn apply_color(app: &mut App, target: i32, rgb: [f32; 3]) -> bool {
    if target == 2 {
        crate::source_controls::sections::set_brush_colour(rgb);
        return true;
    }
    if target == 0 {
        return app.set_params(&[("solid_r", rgb[0]), ("solid_g", rgb[1]), ("solid_b", rgb[2])]).is_some();
    }
    let Some(i) = ST.with(|st| st.borrow().grad.selected) else { return false };
    let Some(shown) = self::target(app).and_then(|id| app.controls_node(id)).map(|(n, image)| el::ramp_of(&n, image)) else { return false };
    edit(app, |n, image| {
        let mut ramp = shown;
        let Some(stop) = ramp.colors.get_mut(i) else { return (false, false) };
        stop.color = rgb;
        let ok = el::store_ramp(n, image, ramp);
        (ok, ok)
    })
    .unwrap_or(false)
}

fn picker_event(ui: &MainWindow, c: &mut crate::Ctx, target: i32, f: impl FnOnce(&mut el::Picker) -> Option<[f32; 3]>) {
    let slot = target.clamp(0, 2) as usize;
    if let Some(rgb) = ST.with(|st| f(&mut st.borrow_mut().pickers[slot])) {
        if apply_color(&mut c.app, target, rgb) {
            // The brush colour is only the next stroke's colour: nothing to render.
            if target != 2 {
                crate::request_render(c);
                crate::thumbs_stale(c);
            }
        }
    }
    // In place: rebuilding the model would destroy the picker being dragged.
    crate::refresh_param_values(ui, &c.app);
}

/// Connects the editors' callbacks. Call once after the window and the shared context exist.
pub fn wire(ui: &MainWindow, ctx: &Shared) {
    let es = ui.global::<EditorState>();
    let provider = ctx.borrow().provider.clone();
    let tx = spawn_hist_worker(provider, ui.as_weak());
    ST.with(|st| st.borrow_mut().hist_tx = tx);
    macro_rules! on {
        ($setter:ident, |$c:ident, $ui:ident $(, $a:ident)*| $body:block) => {{
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            es.$setter(move |$($a),*| {
                let Some($ui) = weak.upgrade() else { return };
                let mut $c = ctx.borrow_mut();
                let $c = &mut *$c;
                $body
            });
        }};
    }
    on!(on_curve_event, |c, ui, code, x, y, w, h| { curve_event(&ui, c, code, x, y, w, h) });
    on!(on_grad_event, |c, ui, code, x, y, w, h| { gradient_event(&ui, c, code, x, y, w, h) });
    on!(on_grad_set, |c, ui, field, v| { gradient_set(&ui, c, field, v) });
    on!(on_curve_mode_picked, |c, ui, mode| {
        edit(&mut c.app, |n, image| { n.set_param("curve_mode", image, mode.clamp(0, 1) as f32); ((), true) });
        crate::request_render(c);
        crate::thumbs_stale(c);
        crate::refresh_params(&ui, &c.app);
    });
    on!(on_curve_channel_picked, |c, ui, channel| {
        let channel = channel.clamp(0, 6) as u8;
        edit(&mut c.app, |n, image| {
            cl::select_channel(n, image, channel);
            ((), true)
        });
        ST.with(|st| {
            let mut st = st.borrow_mut();
            st.curve = cl::Interaction::default();
            st.message = None;
        });
        refresh(&ui, &c.app);
    });
    on!(on_picker_open, |c, ui, target| {
        let slot = target.clamp(0, 2) as usize;
        if let Some(rgb) = current_rgb(&c.app, target) {
            ST.with(|st| st.borrow_mut().pickers[slot].open(rgb));
        }
        refresh(&ui, &c.app);
    });
    on!(on_picker_hsv, |c, ui, target, h, s, v| { picker_event(&ui, c, target, |p| Some(p.set_hsv(h, s, v))) });
    on!(on_picker_hex, |c, ui, target, text| { picker_event(&ui, c, target, |p| el::parse_hex(&text).map(|rgb| p.set_rgb(rgb))) });
    on!(on_picker_field, |c, ui, target, field, text| {
        let current = current_rgb(&c.app, target).unwrap_or_default();
        picker_event(&ui, c, target, |p| p.set_field(current, field, &text))
    });
    on!(on_curve_point_set, |c, ui, field, text| { curve_point_set(&ui, c, field, &text) });
    on!(on_picker_previous, |c, ui, target| {
        picker_event(&ui, c, target, |p| {
            let prev = p.previous;
            Some(p.set_rgb(prev))
        })
    });
    {
        let ctx = ctx.clone();
        es.on_gesture(move |down| crate::editor_gesture(&mut ctx.borrow_mut(), down));
    }
    let logic = ui.global::<EditorLogic>();
    logic.on_pointer_angle(el::pointer_angle);
    logic.on_key_angle(el::key_angle);
    logic.on_jog_drag(|v, dx, mult, unit, min, max| el::jog_drag(v, dx, mult, &unit, min, max));
    logic.on_jog_round(|v, unit, min, max| el::jog_round(v, &unit, min, max));
    logic.on_jog_step(|v, up, unit, min, max| el::jog_step(v, up, &unit, min, max));
}
