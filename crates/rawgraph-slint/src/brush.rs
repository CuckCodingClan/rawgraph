//! Brush tool of the viewer for the Draw node. While a Draw node is selected,
//! a left-button drag on the photo paints one stroke (Alt flips paint / erase); the stroke is written to the
//! node (`NodeData::Strokes`) while the pointer moves, so the viewer shows it
//! live, and the undo history gets ONE step on release. Brush settings are the Draw card's (`sections::brush`).
//! Keys `[` `]` (size) and `{` `}` (hardness) are routed from the viewer through `BrushState.key`.
//!
//! The strokes live in the frame of the node the drawing is applied in (the Draw node itself, or the consumer
//! of its control output). When the viewer shows a node behind Crop / Rotate nodes (pinned viewer), the pointer
//! is mapped back through them (`frames::node_frame`); with other geometry in between the brush is off.

use std::cell::RefCell;

use rawgraph_core::{BrushStroke, ImageId, NodeData, NodeId, NodeKind};
use slint::ComponentHandle;

use crate::app::App;
use crate::frames::NodeFrame;
use crate::brush_logic::{self as bl, StrokeBuilder};
use crate::overlay::ImageRect;
use crate::source_controls::sections as sc;
use crate::{BrushState, MainWindow, Shared};

struct Paint {
    node: NodeId,
    image: ImageId,
    /// How the drawing's frame lies on the picture shown.
    frame: NodeFrame,
    /// Strokes that existed when the pointer went down.
    base: Vec<BrushStroke>,
    builder: StrokeBuilder,
}

thread_local! {
    static PAINT: RefCell<Option<Paint>> = const { RefCell::new(None) };
}

/// The Draw node the brush paints into: the selected Draw node, else (a selected group) the first Draw node
/// inside it, so selecting the Liquify group and painting works like painting on the Draw node itself.
pub fn draw_node(app: &App) -> Option<NodeId> {
    let g = app.graph()?;
    let id = app.node?;
    let n = g.node(id)?;
    if n.kind == NodeKind::Draw && n.group().is_none() {
        return Some(id);
    }
    n.group()?;
    g.leaves_of(id).into_iter().find(|m| g.node(*m).is_some_and(|n| n.kind == NodeKind::Draw && n.group().is_none()))
}

/// The selected Draw node, the image its strokes belong to and its frame on the picture shown.
fn target(app: &App) -> Option<(NodeId, ImageId, NodeFrame)> {
    let id = draw_node(app)?;
    let g = app.graph()?;
    let (frame, viewed_image) = crate::handles::frame_of(app, id)?;
    Some((id, sc::draw_image(g, id, viewed_image), frame))
}

/// Stores the stroke list; `false` when the core refuses it (too many strokes or points).
fn set_strokes(app: &mut App, node: NodeId, image: ImageId, strokes: Vec<BrushStroke>) -> bool {
    let ok = app.project.as_mut().and_then(|p| p.graph.node_mut(node)).is_some_and(|n| n.set_data(image, Some(NodeData::Strokes(strokes))));
    if ok {
        app.touch();
    }
    ok
}

/// Shows the tool state for the current selection and brush settings (called from the Controls refresh).
pub fn refresh(ui: &MainWindow, app: &App) {
    let s = ui.global::<BrushState>();
    let active = target(app).is_some();
    s.set_active(active);
    if !active {
        PAINT.with(|p| *p.borrow_mut() = None);
        return;
    }
    s.set_radius(bl::radius_of(sc::brush().size_pct));
    s.set_hardness(sc::brush().hardness);
    s.set_erase(sc::brush().erase);
}

/// Press in the viewer: starts a stroke. `false`: the viewer pans as usual.
fn grab(ui: &MainWindow, c: &mut crate::Ctx, p: [f32; 2], img: ImageRect, alt: bool) -> bool {
    let Some((node, image, frame)) = target(&c.app) else { return false };
    let Some(first) = img.to_frac(p).map(|v| frame.to_frame(v)) else { return false };
    let base = c.app.graph().and_then(|g| g.node(node)).map(|n| sc::strokes_of(n, image)).unwrap_or_default();
    if !bl::can_add_stroke(base.len()) {
        crate::graph_glue::say(ui, c, format!("A drawing holds at most {} strokes", rawgraph_core::graph::MAX_STROKES));
        return false;
    }
    let b = sc::brush();
    let aspect = frame.size[0] / frame.size[1];
    let mut builder = StrokeBuilder::new(b.size_pct, b.hardness, b.flow, b.erase != alt, first, aspect);
    let paint = c.app.controls_node(node).map_or(rawgraph_core::graph::DRAW_PAINT_MASK, |(n, img)| n.choice("paint", img));
    match paint {
        rawgraph_core::graph::DRAW_PAINT_COLOUR => builder.stroke.colour = Some(bl::linear_colour(b.colour, b.opacity)),
        rawgraph_core::graph::DRAW_PAINT_DISPLACEMENT => builder.stroke.tool = b.tool,
        _ => {}
    }
    let live = bl::with_stroke(&base, &builder.stroke);
    PAINT.with(|st| *st.borrow_mut() = Some(Paint { node, image, frame, base, builder }));
    c.app.gesture = true;
    if set_strokes(&mut c.app, node, image, live) {
        crate::request_render(c);
    }
    true
}

/// Pointer events of a stroke: kind 1 move, 2 release.
fn drag(ui: &MainWindow, c: &mut crate::Ctx, kind: i32, p: [f32; 2], img: ImageRect) {
    let Some(mut paint) = PAINT.with(|st| st.borrow_mut().take()) else { return };
    let at = img.to_frac(p).map(|v| paint.frame.to_frame(v));
    let release = kind == 2;
    let mut changed = false;
    if let Some(n) = at {
        changed = if release { paint.builder.finish(n) } else { paint.builder.add(n) };
    }
    if changed {
        let live = bl::with_stroke(&paint.base, &paint.builder.stroke);
        if set_strokes(&mut c.app, paint.node, paint.image, live) {
            crate::request_render(c);
        } else {
            crate::graph_glue::say(ui, c, "This drawing cannot hold more points".to_owned());
        }
    }
    if release {
        c.app.gesture = false;
        // One undo step per stroke.
        crate::graph_glue::commit(c);
        crate::thumbs_stale(c);
        crate::source_controls::refresh(ui, &c.app);
    } else {
        PAINT.with(|st| *st.borrow_mut() = Some(paint));
    }
}

/// Connects the viewer's pointer events and keys to the project.
pub fn wire(ui: &MainWindow, ctx: &Shared) {
    let s = ui.global::<BrushState>();
    s.on_grab({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |x, y, ix, iy, iw, ih, alt| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return false };
            grab(&ui, &mut c, [x, y], ImageRect { x: ix, y: iy, w: iw, h: ih }, alt)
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
            let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return false };
            let handled = sc::brush_key(text.as_str());
            if handled {
                crate::source_controls::refresh(&ui, &c.app);
            }
            handled
        }
    });
}
