//! On-image handles (egui `handles.rs`): while a Generator gradient, Vignette or Motion Blur node is selected,
//! knobs on the picture drag the node's own parameters (centre / start / end / angle / radius / rings). The
//! viewer shows the selected node's output, so the picture is the node's frame. Values go through
//! `App::set_params_for` (Individual mode, keyframes behind a Timelapse node work as for a slider) and the drag
//! is one undo step (`gesture` until release). Knobs are drawn by `HandlesOverlay` (ui/viewer_overlay.slint).
//!
//! Not ported: double-click reset, ring / contour outlines, handles of a node seen through Crop / Rotate nodes
//! and the white-balance picker (not in Slint yet).

use std::cell::RefCell;

use rawgraph_core::{ImageId, Node, NodeId, NodeKind};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::app::App;
use crate::handles_logic::{self as logic, Gradient, Part};
use crate::overlay::ImageRect;
use crate::{HandlePoint, HandlesState, MainWindow, Shared};

/// Grab distance of a knob in viewer points.
const HIT: f32 = 10.0;

/// The settings a node's handles stand for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    Gradient(Gradient),
    Vignette { midpoint: f32, feather: f32 },
    Motion { angle: f32 },
}

#[derive(Clone, Copy)]
struct Drag {
    part: Part,
    start: Shape,
    node: NodeId,
    image: ImageId,
    /// Knob position minus the press position (fractions of the picture): the knob does not jump.
    offset: [f32; 2],
}

#[derive(Default)]
struct State {
    drag: Option<Drag>,
    /// Pixel size of the picture shown (reported by the viewer).
    size: [f32; 2],
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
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
        NodeKind::Vignette => Some(Shape::Vignette { midpoint: p("midpoint"), feather: p("feather") }),
        NodeKind::Blur if node.choice("kernel", image) == 3 => Some(Shape::Motion { angle: p("angle") }),
        _ => None,
    }
}

fn parts(model: &Shape) -> &'static [Part] {
    match model {
        Shape::Gradient(g) => g.parts(),
        Shape::Vignette { .. } => &[Part::Midpoint, Part::FeatherOuter, Part::FeatherInner],
        Shape::Motion { .. } => &[Part::Motion],
    }
}

/// Position of a part in fractions of the picture.
fn position(model: &Shape, part: Part, size: [f32; 2]) -> [f32; 2] {
    match model {
        Shape::Gradient(g) => g.position(part),
        Shape::Vignette { midpoint, feather } => {
            let [e0, m, e1] = logic::vignette_rings(*midpoint, *feather);
            let (d, upper) = match part {
                Part::Midpoint => (m, true),
                Part::FeatherInner => (e0, false),
                _ => (e1, false),
            };
            logic::vignette_knob(d, size, upper)
        }
        Shape::Motion { angle } => {
            let v = logic::motion_vector(*angle, size[0].max(size[1]) * 0.2, size);
            [0.5 + v[0], 0.5 + v[1]]
        }
    }
}

/// Parameter values after dragging `part` of `start` to `n` (fractions of the picture).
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
        Shape::Vignette { midpoint, feather } => {
            let (m, f) = logic::vignette_drag(part, logic::vignette_distance(n, size), midpoint, feather);
            vec![("midpoint", m), ("feather", f)]
        }
        Shape::Motion { angle } => vec![("angle", logic::motion_angle(n, size, angle))],
    }
}

/// The node the handles work on, the image shown and the model (None: no handles).
fn current(app: &App) -> Option<(NodeId, ImageId, Shape)> {
    let (id, image) = (app.node?, app.image?);
    let size = ST.with(|st| st.borrow().size);
    if size[0] <= 0.0 || size[1] <= 0.0 {
        return None;
    }
    let n = app.shown_node(id, image)?;
    if n.group().is_some() {
        return None;
    }
    Some((id, image, model_of(&n, image, size)?))
}

/// Pushes the knob positions (fractions of the picture) to the overlay.
pub fn push(ui: &MainWindow, app: &App) {
    let hs = ui.global::<HandlesState>();
    let size = ST.with(|st| st.borrow().size);
    let pts: Vec<HandlePoint> = match current(app) {
        Some((_, _, m)) => parts(&m)
            .iter()
            .map(|&p| {
                let at = position(&m, p, size);
                HandlePoint { fx: at[0], fy: at[1], center: p == Part::Center }
            })
            .collect(),
        None => Vec::new(),
    };
    let cur = hs.get_points();
    if cur.row_count() == pts.len() {
        for (i, p) in pts.into_iter().enumerate() {
            if cur.row_data(i).as_ref() != Some(&p) {
                cur.set_row_data(i, p);
            }
        }
    } else {
        hs.set_points(ModelRc::new(VecModel::from(pts)));
        hs.set_hot(-1);
    }
}

/// Called from the Controls refresh.
pub fn refresh(ui: &MainWindow, app: &App) {
    if current(app).is_none() {
        ST.with(|st| st.borrow_mut().drag = None);
    }
    push(ui, app);
}

/// The Controls rows follow a drag (updated in place, the sliders keep their state).
fn sync_rows(ui: &MainWindow, app: &App, names: &[(&'static str, f32)]) {
    for (i, row) in app.params().iter().enumerate() {
        if names.iter().any(|(n, _)| *n == row.name) {
            crate::update_param_row(ui, i, row);
        }
    }
}

fn nearest(model: &Shape, size: [f32; 2], img: ImageRect, p: [f32; 2]) -> Option<(usize, Part)> {
    parts(model)
        .iter()
        .enumerate()
        .map(|(i, &part)| {
            let s = img.to_screen(position(model, part, size));
            (i, part, (s[0] - p[0]).hypot(s[1] - p[1]))
        })
        .filter(|(_, _, d)| *d <= HIT)
        .min_by(|a, b| a.2.total_cmp(&b.2))
        .map(|(i, part, _)| (i, part))
}

/// Press in the viewer: grabs a knob when the pointer is on one. `false`: the viewer pans as usual.
fn grab(ui: &MainWindow, c: &mut crate::Ctx, p: [f32; 2], img: ImageRect) -> bool {
    let Some((node, image, model)) = current(&c.app) else { return false };
    let size = ST.with(|st| st.borrow().size);
    let (Some((i, part)), Some(press)) = (nearest(&model, size, img, p), img.to_frac(p)) else { return false };
    let at = position(&model, part, size);
    ST.with(|st| st.borrow_mut().drag = Some(Drag { part, start: model, node, image, offset: [at[0] - press[0], at[1] - press[1]] }));
    c.app.gesture = true;
    ui.global::<HandlesState>().set_hot(i as i32);
    true
}

/// Pointer events: kind 1 move, 2 release, 3 hover.
fn drag(ui: &MainWindow, c: &mut crate::Ctx, kind: i32, p: [f32; 2], img: ImageRect) {
    let hs = ui.global::<HandlesState>();
    let (size, drag) = ST.with(|st| {
        let st = st.borrow();
        (st.size, st.drag)
    });
    match (kind, drag) {
        (1, Some(d)) => {
            let Some(f) = img.to_frac(p) else { return };
            let n = [f[0] + d.offset[0], f[1] + d.offset[1]];
            let values = drag_values(&d.start, d.part, n, size);
            let differs = c.app.shown_node(d.node, d.image).is_some_and(|node| values.iter().any(|(name, v)| (node.param(name, d.image) - v).abs() > 1e-5));
            if differs && c.app.set_params_for(d.node, d.image, &values).is_some() {
                push(ui, &c.app);
                sync_rows(ui, &c.app, &values);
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
            let hot = current(&c.app).and_then(|(_, _, m)| nearest(&m, size, img, p)).map_or(-1, |(i, _)| i as i32);
            if hs.get_hot() != hot {
                hs.set_hot(hot);
            }
        }
        _ => {}
    }
}

/// Connects the overlay's pointer events to the project.
pub fn wire(ui: &MainWindow, ctx: &Shared) {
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
    hs.on_frame({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |pw, ph| {
            ST.with(|st| st.borrow_mut().size = [pw, ph]);
            if let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) {
                push(&ui, &c.app);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vignette_drag_gives_midpoint_and_feather() {
        let m = Shape::Vignette { midpoint: 0.5, feather: 0.4 };
        let size = [100.0, 100.0];
        let at = position(&m, Part::Midpoint, size);
        let v = drag_values(&m, Part::Midpoint, at, size);
        assert!((v[0].1 - 0.5).abs() < 1e-4 && (v[1].1 - 0.4).abs() < 1e-6);
    }

    #[test]
    fn the_motion_knob_follows_the_angle() {
        let m = Shape::Motion { angle: 0.0 };
        let size = [200.0, 100.0];
        let at = position(&m, Part::Motion, size);
        assert!(at[0] > 0.5 && (at[1] - 0.5).abs() < 1e-6);
        let v = drag_values(&m, Part::Motion, [0.5, 1.0], size);
        assert!((v[0].1 - 90.0).abs() < 1e-3);
    }
}
