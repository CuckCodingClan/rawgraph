//! Glue between the node graph canvas (`graph.slint`), its pure logic (`graph_view`, `graph_input`,
//! `graph_edit`, `graph_nav`, `history`) and the app state. Everything Slint-specific about the
//! canvas that is not in `main.rs` lives here.

use std::sync::OnceLock;
use std::time::Instant;

use rawgraph_core::{NodeId, NodeKind};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::context_menu::{self, CanvasCtx, Cmd, Entry};
use crate::graph_clip;
use crate::graph_edit::{self, Anchor};
use crate::graph_input::{ctrl_letter, Action, Button, Drag, Mods};
use crate::graph_view::{self, Conn, MenuTarget};
use crate::{capture, refresh_params, request_render, Ctx, GNode, GPort, GRow, GStub, GWire, GraphState, MainWindow, MenuRow};

pub const HINT: &str = "Click: select (shows its Controls)\nDouble-click a wire: delete it\nDouble-click a group: open it\nDouble-click empty space / Tab: add node (type to search, Up/Down, Enter; a ghost shows where it goes)\nCtrl+Space: add a node after the selected node (its consumers move behind it)\nDrag from a port to empty space: add a connected node\nSelect a wire, Ctrl+Space: insert a node into it\nShift+H / Shift+V: align the selected nodes\nDrag empty space: box select\nShift+drag a node: pull it out of its wire (drop on another wire to insert)\nSpace + drag / middle-drag / scroll: pan\nCtrl+scroll / pinch: zoom · Fit button: show all\nRight-click: menu (canvas, node, group, port)\nBlue + in a title bar: add an image input · red +: add a channel output\nCtrl+D bypass · Ctrl+G group · F2 rename\nCtrl+C / Ctrl+V copy / paste\nCtrl+Z / Ctrl+Y undo / redo\nBackspace: remove, keep the chain connected · Delete: remove\nEsc: leave group\nMarching wires bring the viewed image to the viewed node; dim wires feed it other images";

fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn strings(list: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(list.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

/// Timings a render delivered (UI thread), taken in by the next [`tick`].
type Timings = (Vec<rawgraph_engine::NodeTiming>, bool);
thread_local! {
    static PENDING_TIMINGS: std::cell::RefCell<Option<Timings>> = const { std::cell::RefCell::new(None) };
}

/// Canvas menu > Debug > per-node CPU timing: the render worker profiles while it is on, the pills
/// show the last profiled render. Turning it off stops the profiling clocks and hides the pills.
pub fn toggle_timing(ui: &MainWindow, c: &mut Ctx) {
    let on = !c.graph.timing_on;
    c.graph.timing_on = on;
    c.graph.timings = None;
    crate::render::set_timing_sink(|rows, gpu_tail| PENDING_TIMINGS.with(|p| *p.borrow_mut() = Some((rows, gpu_tail))));
    crate::render::set_node_timing(on);
    if on {
        // Profile the picture on screen now instead of waiting for the next edit.
        c.renderer.invalidate();
        request_render(c);
    }
    push_visuals(ui, c);
    say(ui, c, if on { "Per-node CPU timing on: the pills show the last preview".into() } else { "Per-node CPU timing off".into() });
}

/// Rebuilds the geometry from the graph (after any graph, selection or level change) and the models.
pub fn refresh_graph(ui: &MainWindow, c: &mut Ctx) {
    ui.set_node_title(c.app.node_title().into());
    capture::refresh_panel(ui, c);
    let Some(g) = c.app.graph() else { return };
    c.graph.viewed = c.app.node;
    c.graph.image = c.app.image;
    c.graph.rebuild(g);
    update_carrying(c);
    let Some(g) = c.app.graph() else { return };
    let crumbs = c.graph.nav.crumbs(g);
    ui.global::<GraphState>().set_crumbs(strings(crumbs));
    push_visuals(ui, c);
}

/// Works out which wires carry the viewed image to the viewed node (the others on its path are drawn
/// muted), once per edit, image and node. Returns whether the answer changed.
fn update_carrying(c: &mut Ctx) -> bool {
    let key = (c.app.token, c.app.image, c.app.node);
    if c.graph.carrying_key == Some(key) {
        return false;
    }
    c.graph.carrying_key = Some(key);
    let carrying = match (c.app.graph(), c.app.node, c.app.image) {
        (Some(g), Some(node), Some(image)) => c.app.with_catalog(|cat| graph_view::image_path_edges(g, node, image, cat)).flatten(),
        _ => None,
    };
    let changed = carrying != c.graph.carrying;
    c.graph.carrying = carrying;
    changed
}

/// Another image was selected: only the image's own path into the viewed node marches.
pub fn image_changed(ui: &MainWindow, c: &mut Ctx) {
    if update_carrying(c) {
        push_visuals(ui, c);
    }
}

/// Rebuilds the geometry for the open level without touching any model (the caller pushes the visuals).
fn rebuild_geometry(c: &mut Ctx) {
    let Some(g) = c.app.graph() else { return };
    c.graph.viewed = c.app.node;
    c.graph.image = c.app.image;
    c.graph.rebuild(g);
    update_carrying(c);
}

/// Copies the screen-space visuals into the canvas models (no geometry rebuild: pan, zoom, band).
pub fn push_visuals(ui: &MainWindow, c: &Ctx) {
    let v = c.graph.visuals();
    let gs = ui.global::<GraphState>();
    gs.set_nodes(ModelRc::new(VecModel::from(
        v.nodes
            .into_iter()
            .map(|n| GNode {
                x: n.x,
                y: n.y,
                w: n.w,
                h: n.h,
                title_h: n.title_h,
                font: n.font,
                label: n.label.into(),
                accent: slint::Color::from_rgb_u8(n.accent[0], n.accent[1], n.accent[2]),
                selected: n.selected,
                bypassed: n.bypassed,
                role: n.role,
                rows: ModelRc::new(VecModel::from(n.rows.into_iter().map(|r| GRow { label: r.label.into(), value: r.value.into(), own: r.own }).collect::<Vec<_>>())),
                rows_y: n.rows_y,
                row_h: n.row_h,
                row_font: n.row_font,
                link: n.link,
                tab: n.tab,
                in_tab_x: n.in_tab_x,
                out_tab_x: n.out_tab_x,
                mode: n.mode,
                mode_x: n.mode_x,
                count: n.count.into(),
                count_x: n.count_x,
                count_w: n.count_w,
                warn_x: n.warn_x,
                badge_font: n.badge_font,
                text_x: n.text_x,
                text_w: n.text_w,
                pill: n.pill.into(),
                pill_level: n.pill_level,
                pill_w: n.pill_w,
                pill_h: n.pill_h,
            })
            .collect::<Vec<_>>(),
    )));
    gs.set_ports(ModelRc::new(VecModel::from(
        v.ports
            .into_iter()
            .map(|p| GPort { x: p.x, y: p.y, r: p.r, connected: p.connected, output: p.output, label: p.label.into(), font: p.font, label_w: p.label_w })
            .collect::<Vec<_>>(),
    )));
    gs.set_wires(ModelRc::new(VecModel::from(
        v.wires.into_iter().map(|w| GWire { commands: w.commands.into(), selected: w.selected, target: w.target, active: w.active, muted: w.muted }).collect::<Vec<_>>(),
    )));
    gs.set_stubs(ModelRc::new(VecModel::from(
        v.stubs.into_iter().map(|s| GStub { x: s.x, y: s.y, w: s.w, h: s.h, font: s.font, label: s.label.into(), output: s.output }).collect::<Vec<_>>(),
    )));
    gs.set_flow(strings(c.graph.flow()));
    gs.set_preview(v.preview.into());
    gs.set_band_x(v.band[0]);
    gs.set_band_y(v.band[1]);
    gs.set_band_w(v.band[2]);
    gs.set_band_h(v.band[3]);
    let gh = &v.ghost;
    gs.set_ins_ghost_x(gh.x);
    gs.set_ins_ghost_y(gh.y);
    gs.set_ins_ghost_w(gh.w);
    gs.set_ins_ghost_h(gh.h);
    gs.set_ins_ghost_title_h(gh.title_h);
    gs.set_ins_ghost_font(gh.font);
    gs.set_ins_ghost_label(gh.label.as_str().into());
    gs.set_ins_ghost_outline(gh.outline.as_str().into());
    gs.set_ins_ghost_wires(gh.wires.as_str().into());
    gs.set_ins_ghost_moved(gh.moved.as_str().into());
    gs.set_hint(HINT.into());
}

/// Whether the marching dashes are worth drawing: only for a window somebody can see.
pub fn animation_wanted(visible: bool, minimized: bool) -> bool {
    visible && !minimized
}

/// Animation tick (about 15 times a second): moves the marching dashes and takes in the per-node
/// timings the render worker delivered since the last tick.
pub fn tick(ui: &MainWindow, c: &mut Ctx) {
    if let Some((rows, gpu_tail)) = PENDING_TIMINGS.with(|p| p.borrow_mut().take()) {
        if c.graph.timing_on {
            c.graph.timings = Some(graph_view::NodeTimings::new(&rows, gpu_tail));
            push_visuals(ui, c);
        }
    }
    if !c.graph.has_flow() {
        return;
    }
    c.graph.phase = (c.graph.phase + 1.6) % 16.0;
    ui.global::<GraphState>().set_flow(strings(c.graph.flow()));
}

/// Records an undo step when the graph differs from the last one (also called from a timer so
/// Controls edits are caught without a call; a slider drag is one step because the timer skips
/// gestures).
pub fn commit(c: &mut Ctx) {
    if c.app.gesture || c.graph.inter.is_dragging() {
        return;
    }
    if let Some(g) = c.app.project.as_ref().map(|p| &p.graph) {
        c.graph.history.commit(g);
    }
}

pub fn close_menu(ui: &MainWindow, c: &mut Ctx) {
    c.graph.search = None;
    c.graph.menu_target = MenuTarget::None;
    c.graph.choices.clear();
    let had_ghost = c.graph.insert_ghost.take().is_some();
    ui.global::<GraphState>().set_menu_open(false);
    if had_ghost {
        push_visuals(ui, c);
    }
}

pub fn set_choices(ui: &MainWindow, c: &mut Ctx, query: &str) {
    let level = c.graph.nav.level();
    let (conn, splice) = c.graph.search.map_or((None, None), |p| (p.conn(), p.splice()));
    c.graph.choices = c.app.graph().map_or_else(Vec::new, |g| graph_view::search_choices_with(g, query, conn, splice, level, &crate::recipes::custom_choices(), &crate::recipes::recipe_stems()));
    if query.trim().is_empty() {
        // The full list reads as category groups; a typed query keeps its relevance order.
        context_menu::group_by_category(&mut c.graph.choices);
    }
    let labels: Vec<String> = c.graph.choices.iter().map(|k| k.label()).collect();
    let cats: Vec<String> = c.graph.choices.iter().map(|k| k.tag().to_owned()).collect();
    let gs = ui.global::<GraphState>();
    gs.set_choices(strings(labels));
    gs.set_choice_cats(strings(cats));
    gs.set_menu_sel(0);
    update_ghost(ui, c, 0);
}

/// The ghost of the add-node prompt for its row `index`: where that node would go, its wires and the
/// nodes it would push aside (see `insert_ghost.rs`). Read-only: the graph is not changed.
fn update_ghost(ui: &MainWindow, c: &mut Ctx, index: usize) {
    let level = c.graph.nav.level();
    let ghost = match (c.app.graph(), c.graph.search, c.graph.choices.get(index)) {
        (Some(g), Some(place), Some(choice)) => crate::insert_ghost::insert_ghost(g, level, place, choice),
        _ => None,
    };
    if ghost != c.graph.insert_ghost {
        c.graph.insert_ghost = ghost;
        push_visuals(ui, c);
    }
}

/// The highlighted row of the add-node prompt changed (Up / Down): its ghost follows.
pub fn highlight(ui: &MainWindow, c: &mut Ctx, index: i32) {
    if c.graph.search.is_some() {
        update_ghost(ui, c, index.max(0) as usize);
    }
}

/// Screen point of the add-node prompt for `place`: just under the ghost, so the ghost stays visible.
fn prompt_at(c: &Ctx, place: graph_edit::Place) -> [f32; 2] {
    let pos = c.app.graph().map_or([0.0, 0.0], |g| place.pos(g));
    c.graph.inter.view.to_screen([pos[0], pos[1] + graph_view::node_size(1, 1, true)[1] + 12.0])
}

/// Opens the add-node prompt (the only search UI); the chosen node is placed and wired as `place` says.
/// `seed` is the text the field starts with (a letter typed in the canvas menu).
fn open_search_with(ui: &MainWindow, c: &mut Ctx, place: graph_edit::Place, seed: &str) {
    c.graph.search = Some(place);
    c.graph.menu_target = MenuTarget::None;
    let p = prompt_at(c, place);
    set_choices(ui, c, seed);
    let gs = ui.global::<GraphState>();
    gs.set_search_seed(seed.into());
    gs.set_menu_mode(0);
    gs.set_menu_x(p[0]);
    gs.set_menu_y(p[1]);
    gs.set_menu_open(true);
}

fn open_search(ui: &MainWindow, c: &mut Ctx, place: graph_edit::Place) {
    open_search_with(ui, c, place, "");
}

/// Shows the right-click menu `entries` at screen point `p` for `target`.
fn show_menu(ui: &MainWindow, c: &mut Ctx, p: [f32; 2], entries: &[Entry], target: MenuTarget) {
    let flat = context_menu::flatten(entries);
    let rows: Vec<MenuRow> = flat
        .rows
        .into_iter()
        .map(|r| MenuRow {
            label: r.label.into(),
            shortcut: r.shortcut.into(),
            kind: r.kind.code(),
            id: r.id.into(),
            owner: r.owner,
            depth: r.depth,
            y: r.y,
            h: r.h,
            next: r.next,
            prev: r.prev,
            first_child: r.first_child,
            child_h: r.child_h,
        })
        .collect();
    c.graph.search = None;
    c.graph.menu_target = target;
    let gs = ui.global::<GraphState>();
    gs.set_menu_rows(ModelRc::new(VecModel::from(rows)));
    gs.set_menu_top_h(flat.top_h);
    gs.set_menu_top_first(flat.top_first);
    gs.set_menu_mode(1);
    gs.set_menu_x(p[0]);
    gs.set_menu_y(p[1]);
    gs.set_menu_open(true);
}

fn open_canvas_menu(ui: &MainWindow, c: &mut Ctx, p: [f32; 2]) {
    let at = c.graph.inter.view.to_graph(p);
    let ctx = CanvasCtx {
        can_paste: c.graph.clip.is_some() || c.graph.last_copy.is_some() || graph_clip::read().is_some_and(|t| t.trim_start().starts_with('{')),
        has_selection: !c.graph.sel.ids().is_empty(),
        selected: c.graph.sel.ids().len(),
        inside_group: c.graph.nav.depth() > 0,
        timing: c.graph.timing_on,
        custom: crate::recipes::custom_choices(),
        recipes: crate::recipes::recipe_stems(),
    };
    show_menu(ui, c, p, &context_menu::canvas_menu(&ctx), MenuTarget::Canvas(at));
}

fn open_node_menu(ui: &MainWindow, c: &mut Ctx, id: NodeId, p: [f32; 2]) {
    if !c.graph.sel.contains(id) {
        c.graph.sel.replace(id);
        refresh_graph(ui, c);
    }
    let Some(g) = c.app.graph() else { return };
    let entries = context_menu::node_menu(g, id, c.graph.sel.ids().len());
    show_menu(ui, c, p, &entries, MenuTarget::Node(id));
}

/// Opens the Add Input (`output` false) / Add Output list of box `id` under the tab at screen point `p`.
fn open_tab_menu(ui: &MainWindow, c: &mut Ctx, id: NodeId, output: bool, p: [f32; 2]) {
    if !c.graph.sel.contains(id) {
        c.graph.sel.replace(id);
        refresh_graph(ui, c);
        sync_primary(ui, c);
    }
    let Some(g) = c.app.graph() else { return };
    let mut entries = context_menu::tab_menu(g, id, output);
    if entries.is_empty() {
        entries.push(Entry::disabled(if output { "Every channel is already an output" } else { "Every input is already added" }, ""));
    }
    show_menu(ui, c, p, &entries, MenuTarget::Node(id));
}

fn open_port_menu(ui: &MainWindow, c: &mut Ctx, node: NodeId, port: usize, output: bool, p: [f32; 2]) {
    let Some(g) = c.app.graph() else { return };
    let entries = context_menu::port_menu(g, c.graph.nav.level(), node, port, output);
    if entries.is_empty() {
        // Nothing port specific to offer: the box's own menu.
        return open_node_menu(ui, c, node, p);
    }
    show_menu(ui, c, p, &entries, MenuTarget::Port { node, port, output });
}

/// Pointer position for a keyboard-opened search: the cursor when it is over the canvas, else the centre.
fn key_anchor(c: &Ctx) -> [f32; 2] {
    let size = c.graph.canvas;
    c.graph.mouse.filter(|m| m[0] >= 0.0 && m[1] >= 0.0 && m[0] <= size[0] && m[1] <= size[1]).unwrap_or([size[0] / 2.0, size[1] / 2.0])
}

/// Tab: add-node search at the cursor. Ctrl+Space: on a selected wire the new node is spliced into it;
/// with a selected node it is appended after it (from the output last dragged from, else its first image
/// output; its consumers move behind the new node); with neither, like Tab.
fn search_from_key(ui: &MainWindow, c: &mut Ctx, ctrl: bool) {
    if ctrl {
        if let Some(edge) = c.graph.wire {
            let mid = c.graph.geo.wires.iter().position(|w| w.edge == edge).and_then(|i| c.graph.geo.wire_curve(i)).map(|cv| graph_view::bezier_at(&cv, 0.5));
            if let Some(mid) = mid {
                open_search(ui, c, graph_edit::Place::Splice { mid, edge });
                return;
            }
        }
        let last = c.graph.last_port;
        let after = c.graph.sel.primary().and_then(|node| c.app.graph().and_then(|g| graph_edit::append_port(g, node, last)).map(|port| (node, port)));
        if let Some((node, port)) = after {
            open_search(ui, c, graph_edit::Place::After { node, port });
            return;
        }
    }
    let p = key_anchor(c);
    open_search(ui, c, graph_edit::Place::At(c.graph.inter.view.to_graph(p)));
}

pub fn say(ui: &MainWindow, c: &mut Ctx, text: String) {
    c.app.status = text.clone();
    ui.set_status(text.into());
}

/// After an edit that changes what the viewer shows: records the undo step and refreshes everything.
pub fn graph_edited(ui: &MainWindow, c: &mut Ctx) {
    commit(c);
    refresh_graph(ui, c);
    refresh_params(ui, &c.app);
    request_render(c);
}

/// The primary selected box drives the viewer and Controls.
fn sync_primary(ui: &MainWindow, c: &mut Ctx) {
    if let Some(p) = c.graph.sel.primary() {
        if c.app.node != Some(p) {
            c.app.select(None, Some(p));
            crate::refresh_gallery(ui, c);
            ui.set_node_title(c.app.node_title().into());
            refresh_graph(ui, c);
            refresh_params(ui, &c.app);
            request_render(c);
        }
    }
}

/// Opens the Source folder / Export destination of box `id` in the file manager (click on its summary line).
fn open_node_folder(ui: &MainWindow, c: &mut Ctx, id: NodeId) {
    let Some(folder) = c.app.graph().and_then(|g| g.node(id)).and_then(graph_view::node_folder) else { return };
    let dir = std::path::PathBuf::from(&folder);
    let result = crate::open_path::open_folder(&dir);
    if let Some(msg) = crate::open_path::open_message(&dir, &result) {
        say(ui, c, msg);
    }
}

pub fn pointer(ui: &MainWindow, c: &mut Ctx, kind: i32, button: i32, p: [f32; 2], mods: i32) {
    // A plain left press on an Add Input / Add Output tab opens its list instead of selecting or dragging.
    if kind == 0 && button == 0 && mods == 0 && !c.graph.inter.pan_key {
        if let Some((id, output)) = c.graph.geo.tab_at(&c.graph.inter.view, p) {
            ui.global::<GraphState>().set_tip(SharedString::default());
            open_tab_menu(ui, c, id, output, p);
            return;
        }
    }
    let mods = Mods { shift: mods & 1 != 0, ctrl: mods & 2 != 0 };
    let g = &mut c.graph;
    let mut open_link = None;
    let action = match kind {
        0 => {
            ui.global::<GraphState>().set_tip(SharedString::default());
            let b = match button {
                0 => Some(Button::Left),
                1 => Some(Button::Middle),
                2 => Some(Button::Right),
                _ => None,
            };
            let a = b.map_or(Action::None, |b| {
                ui.global::<GraphState>().set_link_hover(-1);
                g.link_press(p, b == Button::Left && mods == Mods::default());
                g.inter.press(&g.geo, &g.sel, p, b, mods, now_ms())
            });
            if matches!(g.inter.drag, Drag::Pan { .. }) {
                g.view_touched = true;
            }
            a
        }
        1 => {
            g.mouse = Some(p);
            if matches!(g.inter.drag, Drag::Idle) {
                // Plain hover: nothing on screen depends on the pointer, so no model is rebuilt
                // (only the link-hover index of the folder summary lines and the badge tooltip).
                let gs = ui.global::<GraphState>();
                gs.set_link_hover(g.link_hover(p));
                let tip = g.tip_at(p);
                if gs.get_tip().as_str() != tip {
                    gs.set_tip_x(p[0]);
                    gs.set_tip_y(p[1]);
                    gs.set_tip(tip.into());
                }
                return;
            }
            g.inter.moved(&g.geo, p)
        }
        _ => {
            open_link = g.link_release(p, button == 0);
            g.inter.release(&g.geo, p)
        }
    };
    if kind == 2 {
        // The gesture is over: the undo step and Live Save may proceed.
        c.app.gesture = false;
    }
    let view_only = matches!(action, Action::None);
    apply(ui, c, action);
    if view_only {
        push_visuals(ui, c);
    }
    if kind == 2 {
        c.graph.drop_target = None;
    }
    if kind != 1 {
        sync_primary(ui, c);
    }
    if let Some(id) = open_link {
        open_node_folder(ui, c, id);
    }
    // A drag edits the graph: keep Live Save from writing mid-gesture.
    c.app.gesture = matches!(c.graph.inter.drag, Drag::Nodes { moved: true, .. });
}

fn apply(ui: &MainWindow, c: &mut Ctx, action: Action) {
    match action {
        Action::None => {}
        Action::Select(id) => {
            c.graph.wire = None;
            c.graph.sel.replace(id);
            refresh_graph(ui, c);
        }
        Action::Toggle(id) => {
            c.graph.wire = None;
            c.graph.sel.toggle(id);
            refresh_graph(ui, c);
        }
        Action::SetSelection(ids) => {
            c.graph.sel.set(ids);
            refresh_graph(ui, c);
        }
        Action::ClearSelection => {
            c.graph.wire = None;
            c.graph.sel.clear();
            refresh_graph(ui, c);
        }
        Action::SelectWire(edge) => {
            c.graph.wire = Some(edge);
            c.graph.sel.clear();
            refresh_graph(ui, c);
        }
        Action::ExtractStart(ids) => {
            // Part of the drag gesture: `commit` is skipped until the release, so this edit, the
            // moves and an insert on drop end up in ONE undo step.
            c.graph.wire = None;
            c.graph.drop_target = None;
            match c.app.edit_graph(|g| graph_edit::extract(g, &ids)) {
                Ok(_) => {
                    rebuild_geometry(c);
                    push_visuals(ui, c);
                }
                Err(e) => say(ui, c, e),
            }
        }
        Action::Move(list) => {
            for (id, pos) in &list {
                c.app.set_node_pos(*id, *pos);
            }
            // Only the geometry changes while a box is dragged: no title or Live Capture panel refresh.
            rebuild_geometry(c);
            // A single free node over a wire would be inserted into it: highlight that wire.
            c.graph.drop_target = match list.as_slice() {
                [(id, _)] => c.graph.geo.insert_target(*id).and_then(|i| c.graph.geo.wires.get(i)).map(|w| w.edge),
                _ => None,
            };
            push_visuals(ui, c);
        }
        Action::MoveDone(ids) => {
            let target = c.graph.drop_target.take();
            c.app.touch();
            if let (Some(edge), [id]) = (target, ids.as_slice()) {
                let level = c.graph.nav.level();
                let result = c.app.edit_graph(|g| {
                    graph_edit::insert_on_wire(g, edge, *id)?;
                    graph_edit::make_room(g, level, *id);
                    Ok(())
                });
                if let Err(e) = result {
                    say(ui, c, e);
                }
            }
            graph_edited(ui, c);
        }
        Action::Connect { from, from_port, to, to_port } => match c.app.connect(from, from_port, to, to_port) {
            Ok(()) => {
                c.graph.last_port = Some((from, from_port));
                graph_edited(ui, c)
            }
            Err(e) => say(ui, c, e),
        },
        Action::Open(id) => open_group(ui, c, id),
        Action::DeleteWire(edge) => {
            c.graph.wire = None;
            if c.app.disconnect(edge) {
                graph_edited(ui, c);
            } else {
                refresh_graph(ui, c);
            }
        }
        Action::Search(p) => {
            let at = c.graph.inter.view.to_graph(p);
            open_search(ui, c, graph_edit::Place::At(at));
        }
        Action::WireToBlank { node, port, output, at } => {
            let conn = if output { Conn::FromOutput { node, port } } else { Conn::FromInput { node, port } };
            if output {
                c.graph.last_port = Some((node, port));
            }
            let g = c.graph.inter.view.to_graph(at);
            open_search(ui, c, graph_edit::Place::Wire { at: g, conn });
            push_visuals(ui, c);
        }
        Action::Menu(p) => open_canvas_menu(ui, c, p),
        Action::NodeMenu(id, p) => open_node_menu(ui, c, id, p),
        Action::PortMenu { node, port, output, at } => open_port_menu(ui, c, node, port, output, at),
    }
}

pub fn open_group(ui: &MainWindow, c: &mut Ctx, id: NodeId) {
    let Some(g) = c.app.graph() else { return };
    if !c.graph.nav.open(g, id) {
        return;
    }
    c.graph.saved_views.push(c.graph.inter.view);
    c.graph.sel.clear();
    c.graph.wire = None;
    refresh_graph(ui, c);
    fit_now(ui, c);
}

/// Back to `depth` open groups (0 = the root); restores the view the level had.
pub fn go_to_depth(ui: &MainWindow, c: &mut Ctx, depth: usize) {
    let mut restored = None;
    while c.graph.nav.depth() > depth {
        c.graph.nav.up();
        restored = c.graph.saved_views.pop();
    }
    c.graph.sel.clear();
    c.graph.wire = None;
    refresh_graph(ui, c);
    match restored {
        Some(v) => {
            c.graph.inter.view = v;
            push_visuals(ui, c);
        }
        None => fit_now(ui, c),
    }
}

/// Fit all into the panel (button, group open, project open). Same cap as the initial view: never above 100 %
/// ([`crate::graph_view::FIT_MAX_ZOOM`], #155); zoom in further with Ctrl+scroll.
pub fn fit_now(ui: &MainWindow, c: &mut Ctx) {
    let (geo, canvas) = (c.graph.geo.clone(), c.graph.canvas);
    if canvas[0] > 0.0 && canvas[1] > 0.0 {
        c.graph.inter.fit(&geo, canvas);
        c.graph.view_touched = false;
    }
    push_visuals(ui, c);
}

/// The panel changed size: fit again until the user took the view into their own hands.
pub fn resized(ui: &MainWindow, c: &mut Ctx, w: f32, h: f32) {
    c.graph.canvas = [w, h];
    if w > 0.0 && h > 0.0 && !c.graph.geo.nodes.is_empty() && (c.graph.fit_pending || !c.graph.view_touched) {
        c.graph.fit_pending = false;
        let geo = c.graph.geo.clone();
        c.graph.inter.fit(&geo, [w, h]);
        push_visuals(ui, c);
    }
}

/// Wheel / touchpad: plain scroll pans, Ctrl+scroll (and pinch, which arrives as Ctrl+wheel) zooms.
pub fn scrolled(ui: &MainWindow, c: &mut Ctx, p: [f32; 2], delta: [f32; 2], zoom: bool) {
    c.graph.inter.scroll(p, delta, zoom);
    c.graph.view_touched = true;
    push_visuals(ui, c);
}

pub fn key_released(c: &mut Ctx, text: &str) {
    if text == " " {
        c.graph.inter.pan_key = false;
    }
}

/// Keyboard on the canvas. Unmodified keys are tools (Space pans), except V (view the selected
/// node) and F (frame all); commands need Ctrl: D bypass,
/// Z undo, Shift+Z / Y redo, C/V copy/paste, G group, A select all. Delete removes the selected
/// wire or boxes; Escape drops the wire selection, then leaves the open group.
pub fn key(ui: &MainWindow, c: &mut Ctx, text: &str, ctrl: bool, shift: bool) {
    if ui.global::<GraphState>().get_menu_open() {
        return;
    }
    if text == "rename-node" {
        if let Some(id) = c.graph.sel.primary() {
            let p = key_anchor(c);
            open_rename(ui, c, id, p);
        }
        return;
    }
    // Ctrl+Space (some platforms deliver NUL): add-node search; with a selected wire it splices.
    if ctrl && (text == " " || text == "\u{0}") {
        search_from_key(ui, c, true);
        return;
    }
    if text == "\t" {
        search_from_key(ui, c, false);
        return;
    }
    // Ctrl+E: File > Export… (Windows delivers the control character).
    if ctrl && (text == "e" || text == "E" || text == "\u{5}") {
        crate::export::open(ui, c);
        return;
    }
    if text == " " {
        c.graph.inter.pan_key = true;
        return;
    }
    if text == "\u{7f}" {
        delete_selection(ui, c);
    } else if text == "\u{8}" {
        delete_selection_keep_chain(ui, c);
    } else if text == "\u{1b}" {
        if c.graph.wire.take().is_some() {
            push_visuals(ui, c);
        } else if let Some(up) = c.graph.nav.depth().checked_sub(1) {
            go_to_depth(ui, c, up);
        }
    } else if text == "\n" || text == "\r" {
        open_selected_group(ui, c);
    } else if !ctrl && shift && text.eq_ignore_ascii_case("h") {
        // Shift+H: align the selected nodes in one row (Shift+V: one column).
        arrange_selection(ui, c, graph_edit::Arrange::AlignH);
    } else if !ctrl && shift && text.eq_ignore_ascii_case("v") {
        arrange_selection(ui, c, graph_edit::Arrange::AlignV);
    } else if !ctrl && !shift && text.eq_ignore_ascii_case("v") {
        // V: view the selected node (viewer and Controls follow it).
        match c.graph.sel.primary() {
            Some(id) => view_node(ui, c, id),
            None => say(ui, c, "Select a node to view".into()),
        }
    } else if !ctrl && !shift && text.eq_ignore_ascii_case("f") {
        // F: frame all nodes of the open level.
        fit_now(ui, c);
    } else if ctrl {
        match ctrl_letter(text) {
            Some('d') => bypass_selection(ui, c),
            Some('z') if shift => redo(ui, c),
            Some('z') => undo(ui, c),
            Some('y') => redo(ui, c),
            Some('c') => copy_selection(ui, c),
            Some('v') => paste(ui, c),
            Some('g') if shift => ungroup_selection(ui, c),
            Some('g') => group_selection(ui, c),
            Some('x') => cut_selection(ui, c),
            Some('a') => select_all(ui, c),
            _ => {}
        }
    }
}

/// Aligns or distributes the selected boxes (Shift+H / Shift+V, Graph menu, node menu): one undo step.
pub fn arrange_selection(ui: &MainWindow, c: &mut Ctx, how: graph_edit::Arrange) {
    let ids = c.graph.sel.ids().to_vec();
    let primary = c.graph.sel.primary();
    match c.app.edit_graph(|g| graph_edit::arrange(g, &ids, primary, how)) {
        Ok(_) => graph_edited(ui, c),
        Err(e) => say(ui, c, e),
    }
}

/// Copies the selected boxes, then removes them.
pub fn cut_selection(ui: &MainWindow, c: &mut Ctx) {
    copy_selection(ui, c);
    delete_selection(ui, c);
}

/// Selects every box of the open level (Ctrl+A, Edit menu).
pub fn select_all(ui: &MainWindow, c: &mut Ctx) {
    let ids: Vec<NodeId> = c.graph.geo.nodes.iter().map(|n| n.id).collect();
    c.graph.sel.set(ids);
    refresh_graph(ui, c);
    sync_primary(ui, c);
}

/// Dissolves the selected group (Graph menu); says why when the selection is not one group.
pub fn ungroup_selection(ui: &MainWindow, c: &mut Ctx) {
    let Some(id) = c.graph.sel.primary().filter(|id| c.app.graph().and_then(|g| g.node(*id)).is_some_and(|n| n.group().is_some())) else {
        return say(ui, c, "Select a group to ungroup".into());
    };
    match c.app.edit_graph(|g| graph_edit::ungroup(g, id)) {
        Ok(members) => {
            c.graph.sel.set(members);
            graph_edited(ui, c);
        }
        Err(e) => say(ui, c, e),
    }
}

/// Opens the selected group (Graph menu, Enter); says why when the selection is not one group.
pub fn open_selected_group(ui: &MainWindow, c: &mut Ctx) {
    match c.graph.sel.primary().filter(|id| c.app.graph().and_then(|g| g.node(*id)).is_some_and(|n| n.group().is_some())) {
        Some(id) => open_group(ui, c, id),
        None => say(ui, c, "Select a group to open".into()),
    }
}

/// Leaves the open group (Graph menu, Esc).
pub fn up_one_level(ui: &MainWindow, c: &mut Ctx) {
    if let Some(up) = c.graph.nav.depth().checked_sub(1) {
        go_to_depth(ui, c, up);
    }
}

pub fn delete_selection(ui: &MainWindow, c: &mut Ctx) {
    if let Some(edge) = c.graph.wire.take() {
        if c.app.disconnect(edge) {
            graph_edited(ui, c);
        }
        return;
    }
    let ids = c.graph.sel.ids().to_vec();
    let mut any = false;
    for id in ids {
        any |= c.app.delete_node(id);
    }
    if any {
        c.graph.sel.clear();
        graph_edited(ui, c);
    }
}

/// Backspace: like [`delete_selection`], but the wires around the removed boxes are joined (one undo
/// step). A selected wire is disconnected as with Delete.
pub fn delete_selection_keep_chain(ui: &MainWindow, c: &mut Ctx) {
    if c.graph.wire.is_some() {
        return delete_selection(ui, c);
    }
    let ids = c.graph.sel.ids().to_vec();
    if ids.is_empty() {
        return;
    }
    match c.app.delete_nodes_keep_chain(&ids) {
        Ok(()) => {
            c.graph.sel.clear();
            graph_edited(ui, c);
        }
        Err(e) => say(ui, c, e),
    }
}

pub fn bypass_selection(ui: &MainWindow, c: &mut Ctx) {
    // All selected boxes get the opposite of the primary one's state.
    let ids = c.graph.sel.ids().to_vec();
    let Some(now) = c.graph.sel.primary().and_then(|p| c.app.graph().map(|g| g.is_bypassed(p))) else { return };
    let mut any = false;
    for id in ids {
        let state = c.app.graph().is_some_and(|g| g.is_bypassed(id));
        if state == now {
            any |= c.app.toggle_bypass(id);
        }
    }
    if any {
        graph_edited(ui, c);
    }
}

pub fn undo(ui: &MainWindow, c: &mut Ctx) {
    // Edits not yet committed (a slider moved a moment ago) become their own step first.
    if let Some(g) = c.app.project.as_ref().map(|p| &p.graph) {
        c.graph.history.commit(g);
    }
    match c.graph.history.undo() {
        Some(g) => {
            c.app.replace_graph(g);
            graph_edited_restored(ui, c);
        }
        None => say(ui, c, "Nothing to undo".into()),
    }
}

pub fn redo(ui: &MainWindow, c: &mut Ctx) {
    match c.graph.history.redo() {
        Some(g) => {
            c.app.replace_graph(g);
            graph_edited_restored(ui, c);
        }
        None => say(ui, c, "Nothing to redo".into()),
    }
}

/// After undo/redo: the history already holds this state, so no new step is recorded.
fn graph_edited_restored(ui: &MainWindow, c: &mut Ctx) {
    refresh_graph(ui, c);
    refresh_params(ui, &c.app);
    request_render(c);
}

/// Copies the selected boxes as text to the system clipboard (the egui format, so they paste into another
/// project or app instance) and into the internal clip (used when the system clipboard cannot be read).
pub fn copy_selection(ui: &MainWindow, c: &mut Ctx) {
    let Some(g) = c.app.graph() else { return };
    match graph_edit::copy(g, c.graph.sel.ids()) {
        Some(sub) => {
            let n = sub.node_count();
            let text = sub.to_json();
            let system = graph_clip::write(&text);
            c.graph.last_copy = Some(text);
            c.graph.clip = Some(sub);
            c.graph.paste_count = 0;
            say(ui, c, if system { format!("Copied {n} node(s)") } else { format!("Copied {n} node(s) (this window only: no system clipboard)") });
        }
        None => say(ui, c, "Select nodes first".into()),
    }
}

pub fn paste(ui: &MainWindow, c: &mut Ctx) {
    // Under the pointer when it is over the canvas, else shifted from the originals.
    let inside = c.graph.mouse.filter(|m| m[0] >= 0.0 && m[1] >= 0.0 && m[0] <= c.graph.canvas[0] && m[1] <= c.graph.canvas[1]);
    let anchor = inside.map_or(Anchor::Offset(c.graph.paste_count), |m| Anchor::At(c.graph.inter.view.to_graph(m)));
    paste_at(ui, c, anchor);
}

/// Pastes the clipboard with its anchor at a graph point (or offset from the originals): RawGraph nodes in
/// the system clipboard first (also from another project or instance), else the internal clip.
fn paste_at(ui: &MainWindow, c: &mut Ctx, anchor: Anchor) {
    let system = graph_clip::read();
    let chosen = graph_clip::choose(system.as_deref(), c.graph.last_copy.as_deref(), c.graph.clip.as_ref());
    let (sub, notes) = match chosen {
        Ok(graph_clip::Source::System { sub, notes, own }) => {
            if !own {
                // Another copy: repeated pastes of it start from the first offset again.
                c.graph.last_copy = system;
                c.graph.paste_count = 0;
            }
            (sub, notes)
        }
        Ok(graph_clip::Source::Internal(sub)) => (sub, Vec::new()),
        Err(e) => return say(ui, c, e),
    };
    let anchor = match anchor {
        Anchor::Offset(_) => Anchor::Offset(c.graph.paste_count),
        at => at,
    };
    let level = c.graph.nav.level();
    match c.app.edit_graph(|g| graph_edit::paste(g, &sub, anchor, level)) {
        Ok(ids) => {
            c.graph.paste_count += 1;
            c.graph.sel.set(ids);
            graph_edited(ui, c);
            sync_primary(ui, c);
            let mut text = format!("Pasted {} node(s)", sub.node_count());
            if let Some(first) = notes.first() {
                text.push_str(&format!(" ({first})"));
            }
            say(ui, c, text);
        }
        Err(e) => say(ui, c, e),
    }
}

pub fn group_selection(ui: &MainWindow, c: &mut Ctx) {
    let ids = c.graph.sel.ids().to_vec();
    match c.app.edit_graph(|g| graph_edit::group(g, &ids)) {
        Ok(id) => {
            c.graph.sel.replace(id);
            graph_edited(ui, c);
            sync_primary(ui, c);
        }
        Err(e) => say(ui, c, e),
    }
}

/// A row of the right-click menu was chosen (`id` from `context_menu.rs`).
pub fn menu_pick(ui: &MainWindow, c: &mut Ctx, id: &str) {
    let (target, p) = (c.graph.menu_target, [ui.global::<GraphState>().get_menu_x(), ui.global::<GraphState>().get_menu_y()]);
    close_menu(ui, c);
    let Some(cmd) = context_menu::parse(id) else { return };
    match (cmd, target) {
        (Cmd::Add(kind), MenuTarget::Canvas(at)) => add_kind_at(ui, c, kind, at),
        (Cmd::AddDevelop, MenuTarget::Canvas(at)) => add_develop_at(ui, c, at),
        (Cmd::AddPreset(p), MenuTarget::Canvas(at)) => add_preset_placed(ui, c, p, graph_edit::Place::At(at)),
        (Cmd::Custom(stem), MenuTarget::Canvas(at)) => {
            crate::recipes::insert_node_at(ui, c, &stem, [at[0].round(), at[1].round()]);
            sync_primary(ui, c);
        }
        (Cmd::Recipe(stem), MenuTarget::Canvas(at)) => crate::recipes::insert_recipe_at(ui, c, &stem, at),
        (Cmd::Paste, MenuTarget::Canvas(at)) => paste_at(ui, c, Anchor::At(at)),
        (Cmd::SelectAll, _) => select_all(ui, c),
        (Cmd::GroupSelection, _) => group_selection(ui, c),
        (Cmd::UpOneLevel, _) => up_one_level(ui, c),
        (Cmd::FrameAll, _) => fit_now(ui, c),
        (Cmd::Bypass, _) => bypass_selection(ui, c),
        (Cmd::Copy, _) => copy_selection(ui, c),
        (Cmd::Cut, _) => cut_selection(ui, c),
        (Cmd::Delete, _) => delete_selection(ui, c),
        (Cmd::DeleteKeep, _) => delete_selection_keep_chain(ui, c),
        (Cmd::SaveRecipe, _) => crate::recipes::open_save(ui, c),
        (Cmd::SaveNode, _) => crate::recipes::open_save_node(ui, c),
        (Cmd::Timing, _) => toggle_timing(ui, c),
        (Cmd::Arrange(how), _) => arrange_selection(ui, c, how),
        (cmd, MenuTarget::Node(node)) => node_command(ui, c, cmd, node, p),
        (cmd, MenuTarget::Port { node, port, output }) => port_command(ui, c, cmd, node, port, output),
        _ => {}
    }
}

/// A command of a node or group menu that needs the box it was opened on.
fn node_command(ui: &MainWindow, c: &mut Ctx, cmd: Cmd, id: NodeId, p: [f32; 2]) {
    match cmd {
        Cmd::Open => open_group(ui, c, id),
        Cmd::Ungroup => match c.app.edit_graph(|g| graph_edit::ungroup(g, id)) {
            Ok(members) => {
                c.graph.sel.set(members);
                graph_edited(ui, c);
            }
            Err(e) => say(ui, c, e),
        },
        Cmd::RenameGroup => open_rename(ui, c, id, p),
        Cmd::Color(i) => {
            let color = context_menu::GROUP_COLORS.get(i).and_then(|(_, col)| *col);
            match c.app.edit_graph(|g| g.set_group_color(id, color).map_err(|e| e.to_string())) {
                Ok(()) => graph_edited(ui, c),
                Err(e) => say(ui, c, e),
            }
        }
        Cmd::Reset => reset_node(ui, c, id),
        Cmd::View => view_node(ui, c, id),
        Cmd::ExposeInput(parameter) => match c.app.edit_graph(|g| graph_edit::expose_input(g, id, &parameter)) {
            Ok(_) => graph_edited(ui, c),
            Err(e) => say(ui, c, e),
        },
        Cmd::ExposeOutput(label) => match c.app.edit_graph(|g| graph_edit::expose_channel(g, id, &label)) {
            Ok(_) => graph_edited(ui, c),
            Err(e) => say(ui, c, e),
        },
        Cmd::RemoveExposed { output, port } => {
            let removed = c.app.edit_graph(|g| {
                let ok = if output { g.remove_exposed_output(id, port) } else { g.remove_exposed_input(id, port) };
                if ok {
                    Ok(())
                } else {
                    Err("That port cannot be removed".to_owned())
                }
            });
            match removed {
                Ok(()) => graph_edited(ui, c),
                Err(e) => say(ui, c, e),
            }
        }
        _ => {}
    }
}

/// A command of a port menu.
fn port_command(ui: &MainWindow, c: &mut Ctx, cmd: Cmd, node: NodeId, port: usize, output: bool) {
    let level = c.graph.nav.level();
    let result = c.app.edit_graph(|g| match cmd {
        Cmd::PortRemoveGroup => g.remove_group_port(node, !output, port).map_err(|e| e.to_string()),
        Cmd::PortRemoveExposed => {
            let ok = if output { g.remove_exposed_output(node, port) } else { g.remove_exposed_input(node, port) };
            if ok {
                Ok(())
            } else {
                Err("That port cannot be removed".to_owned())
            }
        }
        Cmd::PortExpose => match level {
            Some(open) => g.expose_group_port(open, !output, node, port).map(|_| ()).map_err(|e| e.to_string()),
            None => Err("Open a group first".to_owned()),
        },
        _ => Ok(()),
    });
    match result {
        Ok(()) => graph_edited(ui, c),
        Err(e) => say(ui, c, e),
    }
}

/// A key typed while the right-click menu is open: a letter on the canvas menu switches to the add-node prompt
/// with that letter already typed (fast path).
pub fn menu_typed(ui: &MainWindow, c: &mut Ctx, text: &str) {
    let MenuTarget::Canvas(at) = c.graph.menu_target else { return };
    let Some(seed) = context_menu::typed_query(text, true) else { return };
    close_menu(ui, c);
    open_search_with(ui, c, graph_edit::Place::At(at), &seed);
}

/// Opens the small rename prompt of group `id` at screen point `p`.
fn open_rename(ui: &MainWindow, c: &mut Ctx, id: NodeId, p: [f32; 2]) {
    let Some(label) = c.app.graph().and_then(|g| g.node(id)).map(|n| n.display_name().to_owned()) else { return };
    c.graph.menu_target = MenuTarget::Rename(id);
    let gs = ui.global::<GraphState>();
    gs.set_rename_text(label.into());
    gs.set_menu_mode(2);
    gs.set_menu_x(p[0]);
    gs.set_menu_y(p[1]);
    gs.set_menu_open(true);
}

/// Enter in the rename prompt.
pub fn rename_accept(ui: &MainWindow, c: &mut Ctx, name: &str) {
    let MenuTarget::Rename(id) = c.graph.menu_target else { return };
    close_menu(ui, c);
    match c.app.edit_graph(|g| g.rename_node(id, name).map_err(|e| e.to_string())) {
        Ok(()) => graph_edited(ui, c),
        Err(e) => say(ui, c, e),
    }
}

/// Every setting of the node back to its default (one undo step; wiring and folders stay).
pub fn reset_node(ui: &MainWindow, c: &mut Ctx, id: NodeId) {
    let label = c.app.graph().and_then(|g| g.node(id)).map(|n| n.kind.label().to_owned());
    let Some(label) = label else { return };
    let res = c.app.edit_graph(|g| match g.node_mut(id) {
        Some(n) => {
            n.reset_settings();
            Ok(())
        }
        None => Err("Node not found".to_owned()),
    });
    match res {
        Ok(()) => {
            graph_edited(ui, c);
            say(ui, c, format!("Reset {label}"));
        }
        Err(e) => say(ui, c, e),
    }
}

/// Makes the node the viewed one (viewer and Controls follow it).
pub fn view_node(ui: &MainWindow, c: &mut Ctx, id: NodeId) {
    c.app.select(None, Some(id));
    c.graph.sel.replace(id);
    crate::refresh_gallery(ui, c);
    refresh_graph(ui, c);
    refresh_params(ui, &c.app);
    request_render(c);
}

/// Adds the built-in Develop group at graph point `at` (inside the open group), selected: one undo step.
fn add_develop_at(ui: &MainWindow, c: &mut Ctx, at: [f32; 2]) {
    add_group_placed(ui, c, graph_edit::Place::At(at), graph_edit::add_develop_group);
}

/// Adds a built-in Grain or Vignette group like the Develop group.
fn add_preset_placed(ui: &MainWindow, c: &mut Ctx, preset: graph_view::Preset, place: graph_edit::Place) {
    match preset {
        graph_view::Preset::Grain => add_group_placed(ui, c, place, graph_edit::add_grain_group),
        graph_view::Preset::Vignette => add_group_placed(ui, c, place, graph_edit::add_vignette_group),
        graph_view::Preset::Liquify => add_group_placed(ui, c, place, graph_edit::add_liquify_group),
    }
}

/// Adds a built-in group (Grain, Vignette) to a graph at a position and level.
type AddGroup = fn(&mut rawgraph_core::Graph, [f32; 2], Option<NodeId>) -> Result<NodeId, String>;

fn add_group_placed(ui: &MainWindow, c: &mut Ctx, place: graph_edit::Place, add: AddGroup) {
    let level = c.graph.nav.level();
    match c.app.edit_graph(|g| {
        let backup = g.clone();
        let pos = place.pos(g);
        let id = add(g, pos, level)?;
        let linked = graph_edit::link_group(g, id, place.conn(), place.splice());
        if linked {
            if let Err(e) = place.finish(g, level, id) {
                *g = backup;
                return Err(e);
            }
        }
        Ok((id, linked))
    }) {
        Ok((id, linked)) => {
            c.graph.wire = None;
            c.graph.sel.replace(id);
            graph_edited(ui, c);
            sync_primary(ui, c);
            if !linked { say(ui, c, "Group inserted unconnected: no compatible ports".into()); }
        }
        Err(e) => say(ui, c, e),
    }
}

/// Adds a node of `kind` at graph point `at` (plain add from the canvas menu), selected: one undo step.
fn add_kind_at(ui: &MainWindow, c: &mut Ctx, kind: NodeKind, at: [f32; 2]) {
    add_kind_placed(ui, c, kind, graph_edit::Place::At(at));
}

/// Adds a node of `kind` placed and wired as `place` says (making room for it), selected: one undo step.
fn add_kind_placed(ui: &MainWindow, c: &mut Ctx, kind: NodeKind, place: graph_edit::Place) {
    let level = c.graph.nav.level();
    match c.app.edit_graph(|g| graph_edit::insert_kind(g, kind, place, level)) {
        Ok(id) => {
            c.graph.wire = None;
            c.graph.sel.replace(id);
            graph_edited(ui, c);
            sync_primary(ui, c);
        }
        Err(e) => say(ui, c, e),
    }
}

/// Adds the entry chosen in the add-node prompt where its ghost showed it (inside the open group); a
/// dragged connection, a selected wire or the node appended to wires it in (one undo step).
pub fn choose(ui: &MainWindow, c: &mut Ctx, index: usize) {
    let (choice, place) = (c.graph.choices.get(index).cloned(), c.graph.search);
    close_menu(ui, c);
    let (Some(choice), Some(place)) = (choice, place) else { return };
    match choice {
        graph_view::Choice::Kind(k) => add_kind_placed(ui, c, k, place),
        graph_view::Choice::DevelopGroup => add_group_placed(ui, c, place, graph_edit::add_develop_group),
        graph_view::Choice::Preset(p) => add_preset_placed(ui, c, p, place),
        graph_view::Choice::Custom { stem, .. } => {
            crate::recipes::insert_node_placed(ui, c, &stem, place);
            sync_primary(ui, c);
        }
        graph_view::Choice::Recipe { stem } => {
            let at = c.app.graph().map_or([0.0, 0.0], |g| place.pos(g));
            crate::recipes::insert_recipe_linked(ui, c, &stem, at, place.conn(), place.splice());
            sync_primary(ui, c);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum DropAction {
    SetSourceFolder,
    NewSource,
    /// An image file onto a Source: it joins that Source's file list.
    AddFiles,
    /// An image file onto empty canvas: a new Source of exactly the dropped files.
    NewFileSource,
    Ignore,
}

/// What a dropped path does, from the kind of node under it (`None` = empty canvas), whether it
/// is a folder, and whether it is a file of a supported image type.
fn drop_action(hit: Option<NodeKind>, is_dir: bool, image: bool) -> DropAction {
    let on_source = hit.is_some_and(|k| k.is_source());
    match (is_dir, image) {
        (true, _) if on_source => DropAction::SetSourceFolder,
        // On any other node (or a drop placed at the canvas centre over one): a new Source, never
        // a silently ignored drop.
        (true, _) => DropAction::NewSource,
        (false, true) if on_source => DropAction::AddFiles,
        (false, true) => DropAction::NewFileSource,
        (false, false) => DropAction::Ignore,
    }
}

/// Dropped paths: folders as before, image files as a Source of exactly those files (empty canvas)
/// or added to the Source under the cursor. `on_canvas` is false when the drop landed elsewhere
/// (gallery, viewer, panels): files then join the selected Source, if there is one. On the canvas
/// every NEW Source (folder or file list) is autoconnected like the ghost previewed; adding files
/// to an existing Source or setting its folder creates no wire.
pub fn drop_paths(ui: &MainWindow, c: &mut Ctx, paths: &[std::path::PathBuf], position: [f32; 2], on_canvas: bool) {
    let (dirs, files): (Vec<_>, Vec<_>) = paths.iter().cloned().partition(|p| p.is_dir());
    if !dirs.is_empty() {
        drop_folders(ui, c, &dirs, position, on_canvas);
    }
    if !files.is_empty() {
        drop_files(ui, c, &files, position, on_canvas);
    }
}

fn drop_files(ui: &MainWindow, c: &mut Ctx, files: &[std::path::PathBuf], position: [f32; 2], on_canvas: bool) {
    use graph_view::Hit;
    let hit = if on_canvas {
        match c.graph.geo.hit(&c.graph.inter.view, position) {
            Hit::Node(id) | Hit::Port { node: id, .. } => Some(id),
            _ => None,
        }
    } else {
        c.app.node.filter(|id| c.app.graph().and_then(|g| g.node(*id)).is_some_and(|n| n.kind.is_source()))
    };
    let kind = hit.and_then(|id| c.app.graph()?.node(id).map(|node| node.kind));
    let images = files.iter().filter(|f| rawgraph_io::is_supported(f)).count();
    if images == 0 {
        let text = crate::source_controls::files_message(&crate::source_controls::FileAdd { skipped: files.len(), ..Default::default() });
        say(ui, c, text);
        return;
    }
    match drop_action(kind, false, true) {
        DropAction::AddFiles => {
            let Some(id) = hit else { return };
            if !crate::source_controls::add_files(ui, c, id, files) {
                return;
            }
            c.graph.sel.replace(id);
        }
        DropAction::NewFileSource => {
            let at = c.graph.inter.view.to_graph(position);
            let Some(id) = c.app.add_node(NodeKind::Source, at) else { return };
            if let Some(group) = c.graph.nav.level() {
                if let Err(e) = c.app.edit_graph(|g| g.adopt(group, &[id]).map_err(|e| e.to_string())) {
                    say(ui, c, e);
                }
            }
            // A new Source lists every image until it has data: make it an (empty) file list first.
            c.app.set_source_folder_for(id, None);
            c.graph.sel.replace(id);
            crate::source_controls::add_files(ui, c, id, files);
            if on_canvas {
                autoconnect_first_source(ui, c, Some(id));
            }
        }
        _ => return,
    }
    graph_edited(ui, c);
    sync_primary(ui, c);
    crate::refresh_gallery(ui, c);
    crate::refresh_params(ui, &c.app);
    request_render(c);
}

/// Wires the first new Source of a drop to the input the ghost previewed (same rule, same undo
/// step: the caller commits once after the node creation). A rejected wire leaves the graph as is.
fn autoconnect_first_source(ui: &MainWindow, c: &mut Ctx, first: Option<NodeId>) {
    let Some(id) = first else { return };
    let level = c.graph.nav.level();
    if let Err(e) = c.app.edit_graph(|g| crate::drop_ghost::autoconnect_dropped(g, level, id)) {
        say(ui, c, e);
    }
}

/// Import folders at a canvas-local position, using the same Source path as the picker.
/// `on_canvas`: the drop landed on the canvas (not the centre fallback), so the first new Source
/// is connected to the input under it.
pub fn drop_folders(ui: &MainWindow, c: &mut Ctx, paths: &[std::path::PathBuf], position: [f32; 2], on_canvas: bool) {
    use graph_view::Hit;
    let hit = match c.graph.geo.hit(&c.graph.inter.view, position) {
        Hit::Node(id) | Hit::Port { node: id, .. } => Some(id),
        _ => None,
    };
    let kind = hit.and_then(|id| c.app.graph()?.node(id).map(|node| node.kind));
    let at = c.graph.inter.view.to_graph(position);
    let mut created = 0;
    let mut changed = false;
    let mut first_new = None;
    for path in paths {
        let folder = Some(path.to_string_lossy().into_owned());
        match drop_action(kind, path.is_dir(), false) {
            DropAction::SetSourceFolder => {
                if let Some(id) = hit {
                    changed |= c.app.set_source_folder_for(id, folder);
                }
            }
            DropAction::NewSource => {
                let Some(id) = c.app.add_node(NodeKind::Source, [at[0], at[1] + created as f32 * 160.0]) else { continue };
                if let Some(group) = c.graph.nav.level() {
                    if let Err(e) = c.app.edit_graph(|g| g.adopt(group, &[id]).map_err(|e| e.to_string())) {
                        say(ui, c, e);
                    }
                }
                c.app.set_source_folder_for(id, folder);
                c.graph.sel.replace(id);
                first_new.get_or_insert(id);
                created += 1;
                changed = true;
            }
            DropAction::Ignore | DropAction::AddFiles | DropAction::NewFileSource => {}
        }
    }
    if on_canvas {
        autoconnect_first_source(ui, c, first_new);
    }
    if changed {
        graph_edited(ui, c);
        if created > 0 {
            sync_primary(ui, c);
        }
        crate::refresh_gallery(ui, c);
        request_render(c);
    }
}

/// Project opened: level, selection, history and view start over.
pub fn project_opened(c: &mut Ctx) {
    c.graph.wire = None;
    c.graph.nav.clear();
    c.graph.saved_views.clear();
    c.graph.sel.clear();
    if let Some(n) = c.app.node {
        c.graph.sel.replace(n);
    }
    c.graph.drop_target = None;
    c.graph.fit_pending = true;
    c.graph.view_touched = false;
    c.graph.inter.drag = Drag::Idle;
    c.graph.inter.pan_key = false;
    if let Some(g) = c.app.project.as_ref().map(|p| &p.graph) {
        c.graph.history.reset(g);
    }
}

#[cfg(test)]
mod drop_tests {
    use super::*;

    #[test]
    fn drop_action_by_node_kind_folder_and_image_file() {
        let src = Some(NodeKind::Source);
        // Folders: as before.
        assert_eq!(drop_action(src, true, false), DropAction::SetSourceFolder);
        assert_eq!(drop_action(None, true, false), DropAction::NewSource);
        assert_eq!(drop_action(Some(NodeKind::Exposure), true, false), DropAction::NewSource);
        // Image files: onto a Source they join it, anywhere else they make a new file-list Source.
        assert_eq!(drop_action(src, false, true), DropAction::AddFiles);
        assert_eq!(drop_action(None, false, true), DropAction::NewFileSource);
        assert_eq!(drop_action(Some(NodeKind::Exposure), false, true), DropAction::NewFileSource);
        // Anything else that is not a folder is ignored (and counted as skipped).
        assert_eq!(drop_action(None, false, false), DropAction::Ignore);
        assert_eq!(drop_action(src, false, false), DropAction::Ignore);
    }

    /// A mixed drop is split by `is_dir` alone; each part then takes its own action.
    #[test]
    fn mixed_drop_folders_and_files_take_their_own_actions() {
        let drop = [("folder", true, false), ("a.jpg", false, true), ("notes.txt", false, false)];
        let actions: Vec<_> = drop.iter().map(|(_, dir, img)| drop_action(None, *dir, *img)).collect();
        assert_eq!(actions, vec![DropAction::NewSource, DropAction::NewFileSource, DropAction::Ignore]);
    }

    #[test]
    fn dashes_animate_only_for_a_visible_window() {
        assert!(animation_wanted(true, false));
        assert!(!animation_wanted(true, true), "minimised");
        assert!(!animation_wanted(false, false), "hidden");
    }
}
