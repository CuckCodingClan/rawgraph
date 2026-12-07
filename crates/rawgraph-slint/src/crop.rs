//! Crop tool of the viewer for the Crop / Rotate node (egui `tools.rs` crop part, `tool_panels.rs`
//! `crop_section`). While such a node (with a picture entering it) is selected, the viewer renders
//! the node's picture UNCROPPED (`view_graph` forces the four crop edges to the full picture on a
//! copy of the graph, so the rotation, flips and straightening stay) and `ui/viewer_overlay.slint`
//! draws the crop rectangle, the dimmed outside and the handles on it. The rectangle is edited
//! through the node's own `left` / `top` / `right` / `bottom` parameters (`set_rect`), so Live Save,
//! Individual mode and the undo history (one step per drag) work as for a slider.
//!
//! Because the render graph never changes while the rectangle is dragged, the render request is
//! unchanged (see `render::RequestKey`) and no render restarts during a drag.

use std::cell::RefCell;

use rawgraph_core::{Graph, ImageId, Node, NodeId, NodeKind};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::app::App;
use crate::crop_logic::{self as cl, Aspect, CropRect, Handle};
use crate::overlay::ImageRect;
use crate::{CropState, MainWindow, Shared};

/// Grab distance of the handles in viewer points (as in egui).
const GRAB: f32 = 11.0;

#[derive(Clone, Copy)]
struct Drag {
    handle: Handle,
    start: CropRect,
    grab: [f32; 2],
    node: NodeId,
    image: ImageId,
}

#[derive(Default)]
struct State {
    aspect: Aspect,
    swap: bool,
    drag: Option<Drag>,
    /// `swap` the aspect labels were last built for.
    labels_for: Option<bool>,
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

/// The crop rectangle stored in the node.
pub fn rect_of(n: &Node, image: ImageId) -> CropRect {
    CropRect { l: n.param("left", image), t: n.param("top", image), r: n.param("right", image), b: n.param("bottom", image) }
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

/// `graph` with the crop of `id` opened to the whole picture (the picture the crop edges refer to).
fn uncropped(graph: &Graph, id: NodeId, image: ImageId) -> Graph {
    let mut g = graph.clone();
    if let Some(n) = g.node_mut(id) {
        for (name, value) in [("left", 0.0), ("top", 0.0), ("right", 1.0), ("bottom", 1.0)] {
            n.set_param(name, image, value);
        }
    }
    g
}

/// The graph the viewer renders for `selected` showing `image`: the project graph, except that the
/// crop tool shows the picture uncropped. A clone shares its nodes, so this is cheap.
pub fn view_graph(graph: &Graph, selected: NodeId, image: ImageId) -> Graph {
    match tool_node_in(graph, Some(selected)) {
        Some(id) => uncropped(graph, id, image),
        None => graph.clone(),
    }
}

/// Shows the tool state for the current selection (called from `refresh_params`).
pub fn refresh(ui: &MainWindow, app: &App) {
    let cs = ui.global::<CropState>();
    let active = tool_node(app).is_some() && app.image.is_some();
    cs.set_active(active);
    if !active {
        ST.with(|st| st.borrow_mut().drag = None);
        cs.set_hot(-1);
        return;
    }
    ST.with(|st| show_aspect(&cs, &mut st.borrow_mut()));
    push(ui, app);
}

/// Aspect menu entries (rebuilt only when the portrait / landscape swap changed: replacing the model
/// would close an open menu).
fn show_aspect(cs: &CropState<'_>, st: &mut State) {
    if st.labels_for != Some(st.swap) {
        st.labels_for = Some(st.swap);
        let labels: Vec<SharedString> = cl::aspect_labels(st.swap).into_iter().map(SharedString::from).collect();
        cs.set_aspects(ModelRc::new(VecModel::from(labels)));
    }
    cs.set_aspect(Aspect::ALL.iter().position(|a| *a == st.aspect).unwrap_or(0) as i32);
    cs.set_can_swap(st.aspect.can_swap());
    cs.set_swapped(st.swap && st.aspect.can_swap());
}

/// Pushes the stored rectangle to the overlay (after an edit of the sliders, undo, selection).
pub fn push(ui: &MainWindow, app: &App) {
    let (Some(id), Some(image)) = (tool_node(app), app.image) else { return };
    let Some(n) = app.shown_node(id, image) else { return };
    let r = rect_of(&n, image);
    let cs = ui.global::<CropState>();
    cs.set_crop_l(r.l);
    cs.set_crop_t(r.t);
    cs.set_crop_r(r.r);
    cs.set_crop_b(r.b);
    cs.set_can_reset(!r.is_full());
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
fn edited(ui: &MainWindow, c: &mut crate::Ctx) {
    push(ui, &c.app);
    sync_rows(ui, &c.app);
    crate::thumbs_stale(c);
}

fn current(c: &crate::Ctx) -> Option<(NodeId, ImageId, CropRect)> {
    let (id, image) = (tool_node(&c.app)?, c.app.image?);
    let shown = c.app.shown_node(id, image)?;
    let rect = rect_of(&shown, image);
    Some((id, image, rect))
}

fn rect_array(r: CropRect) -> [f32; 4] {
    [r.l, r.t, r.r, r.b]
}

/// Press in the viewer: grabs a handle (or the inside) when the pointer is on one. `false`: the
/// viewer pans as usual.
fn grab(ui: &MainWindow, c: &mut crate::Ctx, p: [f32; 2], img: ImageRect) -> bool {
    let Some((node, image, rect)) = current(c) else { return false };
    let Some(handle) = cl::hit_handle(img.rect_to_screen(rect_array(rect)), p, GRAB) else { return false };
    // With the whole picture selected the inside has nothing to move: it pans the picture.
    if handle == Handle::Move && rect.is_full() {
        return false;
    }
    let Some(press) = img.to_frac(p) else { return false };
    let at = handle.position(rect_array(rect));
    let grab = if handle == Handle::Move { press } else { [press[0] - at[0], press[1] - at[1]] };
    ST.with(|st| st.borrow_mut().drag = Some(Drag { handle, start: rect, grab, node, image }));
    c.app.gesture = true;
    ui.global::<CropState>().set_hot(cl::handle_index(Some(handle)));
    true
}

/// Pointer events of a grabbed drag (kind 1 move, 2 release) and hover (kind 3).
fn drag(ui: &MainWindow, c: &mut crate::Ctx, kind: i32, p: [f32; 2], img: ImageRect, picture: [f32; 2]) {
    let (aspect, swap, drag) = ST.with(|st| {
        let st = st.borrow();
        (st.aspect, st.swap, st.drag)
    });
    let cs = ui.global::<CropState>();
    match (kind, drag) {
        (1, Some(d)) => {
            if let Some(f) = img.to_frac(p) {
                let new = cl::resize_rect(d.start, d.handle, f, d.grab, aspect.ratio(picture, swap), picture);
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
            let hot = current(c)
                .and_then(|(_, _, rect)| cl::hit_handle(img.rect_to_screen(rect_array(rect)), p, GRAB).filter(|h| *h != Handle::Move || !rect.is_full()))
                .map_or(-1, |h| cl::handle_index(Some(h)));
            if cs.get_hot() != hot {
                cs.set_hot(hot);
            }
        }
        _ => {}
    }
}

/// Fits the stored rectangle to the chosen ratio (after another aspect or a swap).
fn fit(ui: &MainWindow, c: &mut crate::Ctx, picture: [f32; 2]) {
    let (aspect, swap) = ST.with(|st| {
        let st = st.borrow();
        (st.aspect, st.swap)
    });
    let (Some((node, image, rect)), Some(ratio)) = (current(c), aspect.ratio(picture, swap)) else { return };
    if set_rect(&mut c.app, node, image, cl::fit_to_ratio(rect, ratio, picture)) {
        edited(ui, c);
        crate::graph_glue::commit(c);
    }
}

/// Connects the overlay's pointer events and the toolbar to the project.
pub fn wire(ui: &MainWindow, ctx: &Shared) {
    let cs = ui.global::<CropState>();
    cs.on_grab({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |x, y, ix, iy, iw, ih| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return false };
            grab(&ui, &mut c, [x, y], ImageRect { x: ix, y: iy, w: iw, h: ih })
        }
    });
    cs.on_drag({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |kind, x, y, ix, iy, iw, ih, pw, ph| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            drag(&ui, &mut c, kind, [x, y], ImageRect { x: ix, y: iy, w: iw, h: ih }, [pw, ph]);
        }
    });
    cs.on_pick_aspect({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index, pw, ph| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            ST.with(|st| {
                let mut st = st.borrow_mut();
                st.aspect = Aspect::ALL.get(index.max(0) as usize).copied().unwrap_or_default();
                show_aspect(&ui.global::<CropState>(), &mut st);
            });
            fit(&ui, &mut c, [pw, ph]);
        }
    });
    cs.on_swap({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |pw, ph| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            ST.with(|st| {
                let mut st = st.borrow_mut();
                if st.aspect.can_swap() {
                    st.swap = !st.swap;
                }
                show_aspect(&ui.global::<CropState>(), &mut st);
            });
            fit(&ui, &mut c, [pw, ph]);
        }
    });
    cs.on_reset({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            let Some((node, image, _)) = current(&c) else { return };
            if set_rect(&mut c.app, node, image, CropRect::FULL) {
                edited(&ui, &mut c);
                crate::graph_glue::commit(&mut c);
            }
        }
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
    fn the_viewer_shows_the_picture_uncropped_without_touching_the_project() {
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
        let shown = uncropped(&g, crop, IMG);
        let n = shown.node(crop).unwrap();
        assert_eq!(rect_of(n, IMG), CropRect::FULL);
        assert_eq!(n.param("angle", IMG), 3.0, "the straightening stays");
        assert!(n.toggle("flip_h", IMG), "the flips stay");
        let kept = rect_of(g.node(crop).unwrap(), IMG);
        assert_eq!(kept, CropRect { l: 0.1, t: 0.2, r: 0.7, b: 0.9 }, "the project keeps its crop");
        // The shown graph does not depend on the rectangle: dragging it never restarts a render.
        let mut other = g.clone();
        other.node_mut(crop).unwrap().set_param("left", IMG, 0.3);
        assert!(uncropped(&other, crop, IMG) == shown);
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
}
