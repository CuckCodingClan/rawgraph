mod app;
mod graph_view;
mod live_save;
mod provider;
mod render;
mod thumbs;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rawgraph_project::library::Library;
use slint::{CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use app::App;
use graph_view::{Action, Button, GraphUi};
use provider::Provider;
use render::Renderer;

slint::include_modules!();

struct Ctx {
    app: App,
    renderer: Renderer,
    provider: Arc<Provider>,
    /// Bumped on every project switch; stops the old thumbnail queue.
    epoch: Arc<AtomicU64>,
    graph: GraphUi,
}

type Shared = Rc<RefCell<Ctx>>;

/// Rebuilds the node graph canvas (geometry, then the Slint models) after any graph, selection
/// or view change.
fn refresh_graph(ui: &MainWindow, c: &mut Ctx) {
    ui.set_node_title(c.app.node_title().into());
    let Some(g) = c.app.graph() else { return };
    c.graph.geo = graph_view::Geometry::from_graph(g, c.app.node);
    push_visuals(ui, c);
}

/// Copies the current screen-space visuals into the canvas models (no geometry rebuild: pan/zoom).
fn push_visuals(ui: &MainWindow, c: &Ctx) {
    let v = c.graph.visuals(c.app.node);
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
                selected: n.selected,
                bypassed: n.bypassed,
                role: n.role,
            })
            .collect::<Vec<_>>(),
    )));
    gs.set_ports(ModelRc::new(VecModel::from(
        v.ports.into_iter().map(|p| GPort { x: p.x, y: p.y, r: p.r, connected: p.connected, output: p.output }).collect::<Vec<_>>(),
    )));
    gs.set_wires(ModelRc::new(VecModel::from(
        v.wires.into_iter().map(|w| GWire { commands: w.commands.into(), selected: w.selected }).collect::<Vec<_>>(),
    )));
    gs.set_preview(v.preview.into());
}

fn close_menu(ui: &MainWindow, c: &mut Ctx) {
    c.graph.menu_at = None;
    c.graph.choices.clear();
    ui.global::<GraphState>().set_menu_open(false);
}

fn set_choices(ui: &MainWindow, c: &mut Ctx, query: &str) {
    c.graph.choices = graph_view::filter_kinds(query).into_iter().take(8).collect();
    let labels: Vec<SharedString> = c.graph.choices.iter().map(|k| k.label().into()).collect();
    ui.global::<GraphState>().set_choices(ModelRc::new(VecModel::from(labels)));
}

/// After an edit that changes what the viewer shows (wiring, removal, bypass, new node).
fn graph_edited(ui: &MainWindow, c: &mut Ctx) {
    refresh_graph(ui, c);
    refresh_params(ui, &c.app);
    request_render(c);
}

fn apply(ui: &MainWindow, c: &mut Ctx, action: Action) {
    match action {
        Action::None => {}
        Action::Select(id) => {
            c.graph.wire = None;
            if c.app.node != Some(id) {
                c.app.select(None, Some(id));
                graph_edited(ui, c);
            } else {
                refresh_graph(ui, c);
            }
        }
        Action::SelectWire(edge) => {
            c.graph.wire = Some(edge);
            push_visuals(ui, c);
        }
        Action::ClearWire => {
            c.graph.wire = None;
            push_visuals(ui, c);
        }
        Action::Move(id, pos) => {
            c.app.set_node_pos(id, pos);
            refresh_graph(ui, c);
        }
        // One write for the whole drag, on release.
        Action::MoveDone(_) => c.app.touch(),
        Action::Connect { from, from_port, to, to_port } => match c.app.connect(from, from_port, to, to_port) {
            Ok(()) => graph_edited(ui, c),
            Err(e) => {
                c.app.status = e.clone();
                ui.set_status(e.into());
            }
        },
        Action::Menu(p) => {
            c.graph.menu_at = Some(c.graph.inter.view.to_graph(p));
            set_choices(ui, c, "");
            let gs = ui.global::<GraphState>();
            gs.set_menu_x(p[0]);
            gs.set_menu_y(p[1]);
            gs.set_menu_open(true);
        }
    }
}

/// Keyboard on the canvas: Delete/Backspace removes the selected wire, else the selected node;
/// Escape drops the wire selection; Ctrl+D toggles bypass (plain letters stay free for tools).
fn graph_key(ui: &MainWindow, c: &mut Ctx, text: &str, ctrl: bool) {
    if ui.global::<GraphState>().get_menu_open() {
        return;
    }
    let is_d = text.eq_ignore_ascii_case("d") || text == "\u{4}";
    if text == "\u{7f}" || text == "\u{8}" {
        if let Some(edge) = c.graph.wire.take() {
            if c.app.disconnect(edge) {
                graph_edited(ui, c);
            }
        } else if let Some(id) = c.app.node {
            if c.app.delete_node(id) {
                graph_edited(ui, c);
            }
        }
    } else if text == "\u{1b}" {
        c.graph.wire = None;
        push_visuals(ui, c);
    } else if ctrl && is_d {
        if let Some(id) = c.app.node {
            if c.app.toggle_bypass(id) {
                graph_edited(ui, c);
            }
        }
    }
}

fn refresh_params(ui: &MainWindow, app: &App) {
    let items: Vec<ParamItem> = app
        .params()
        .into_iter()
        .map(|p| ParamItem {
            label: p.label.into(),
            unit: p.unit.into(),
            kind: p.kind,
            value: p.value,
            minimum: p.min,
            maximum: p.max,
            default_value: p.default,
            choice: p.choice.into(),
        })
        .collect();
    ui.set_params(ModelRc::new(VecModel::from(items)));
}

fn mark_gallery(ui: &MainWindow, app: &App) {
    let (Some(p), gallery) = (app.project.as_ref(), ui.get_gallery()) else { return };
    for (i, e) in p.images().iter().enumerate() {
        if let Some(mut row) = gallery.row_data(i) {
            let selected = app.image == Some(e.id);
            if row.selected != selected {
                row.selected = selected;
                gallery.set_row_data(i, row);
            }
        }
    }
}

fn request_render(c: &Ctx) {
    if let (Some(g), Some(node), Some(image)) = (c.app.graph(), c.app.node, c.app.image) {
        c.renderer.request(g.clone(), node, image);
    }
}

fn show_project(ui: &MainWindow, c: &mut Ctx) {
    let Some(p) = c.app.project.as_ref() else { return };
    c.provider.set_images(p.images());
    ui.set_project_name(c.app.name.clone().into());
    let items: Vec<GalleryItem> = p
        .images()
        .iter()
        .map(|e| GalleryItem { thumb: Image::default(), has_thumb: false, name: e.file_name().into(), selected: c.app.image == Some(e.id) })
        .collect();
    ui.set_gallery(ModelRc::new(VecModel::from(items)));
    let epoch = c.epoch.fetch_add(1, Ordering::SeqCst) + 1;
    let jobs: Vec<thumbs::Job> = p.images().iter().enumerate().filter(|(_, e)| !e.missing).map(|(index, e)| thumbs::Job { index, path: e.path.clone() }).collect();
    let (gate, weak) = (c.epoch.clone(), ui.as_weak());
    thumbs::load(
        jobs,
        {
            let gate = gate.clone();
            move || gate.load(Ordering::SeqCst) != epoch
        },
        move |index, w, h, rgba| {
            let gate = gate.clone();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if gate.load(Ordering::SeqCst) != epoch {
                    return;
                }
                let gallery = ui.get_gallery();
                if let Some(mut row) = gallery.row_data(index) {
                    row.thumb = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h));
                    row.has_thumb = true;
                    gallery.set_row_data(index, row);
                }
            });
        },
    );
    c.graph.wire = None;
    c.graph.fit_pending = true;
    c.graph.inter.drag = graph_view::Drag::Idle;
    refresh_graph(ui, c);
    if c.graph.canvas[0] > 0.0 {
        c.graph.fit_pending = false;
        c.graph.inter.fit(&c.graph.geo, c.graph.canvas);
        push_visuals(ui, c);
    }
    refresh_params(ui, &c.app);
    ui.set_picking(false);
    request_render(c);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut data_dir = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a == "--data-dir" {
            data_dir = Some(PathBuf::from(args.next().ok_or("--data-dir needs a folder")?));
        }
    }
    let path = app::library_path(data_dir);
    let library = Library::open(&path).map_err(|e| format!("Project library unavailable ({}): {e}", path.display()))?;
    let ui = MainWindow::new()?;
    let provider = Arc::new(Provider::default());
    let renderer = Renderer::spawn(provider.clone(), ui.as_weak());
    let ctx: Shared = Rc::new(RefCell::new(Ctx { app: App::new(library), renderer, provider, epoch: Arc::new(AtomicU64::new(0)), graph: GraphUi::default() }));

    let refresh_projects = {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            match ctx.borrow().app.list() {
                Ok(list) => {
                    let items: Vec<ProjectItem> = list.into_iter().map(|p| ProjectItem { id: p.id.into(), name: p.name.into(), revision: p.revision as i32 }).collect();
                    ui.set_projects(ModelRc::new(VecModel::from(items)));
                }
                Err(e) => ui.set_status(e.into()),
            }
        }
    };
    refresh_projects();

    // Reopen the last project (same "last opened" the egui app keeps).
    {
        let mut c = ctx.borrow_mut();
        if let Ok(Some(id)) = c.app.library.last_opened() {
            let name = c.app.list().ok().and_then(|l| l.into_iter().find(|p| p.id == id)).map(|p| p.name).unwrap_or_default();
            if c.app.open(&id, &name).is_ok() {
                show_project(&ui, &mut c);
            }
        }
    }

    ui.on_show_picker({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            if let Some(ui) = weak.upgrade() {
                let _ = ctx.borrow_mut().app.flush();
                refresh_projects();
                ui.set_picking(true);
            }
        }
    });
    ui.on_open_project({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |id: SharedString| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let name = c.app.list().ok().and_then(|l| l.into_iter().find(|p| p.id == id.as_str())).map(|p| p.name).unwrap_or_default();
            match c.app.open(&id, &name) {
                Ok(()) => show_project(&ui, &mut c),
                Err(e) => ui.set_status(e.into()),
            }
        }
    });
    ui.on_select_image({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let id = c.app.project.as_ref().and_then(|p| p.images().get(index as usize).map(|e| e.id));
            c.app.select(id, None);
            mark_gallery(&ui, &c.app);
            refresh_params(&ui, &c.app);
            request_render(&c);
        }
    });
    {
        let gs = ui.global::<GraphState>();
        gs.on_pointer({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |kind, button, x, y| {
                let Some(ui) = weak.upgrade() else { return };
                let mut c = ctx.borrow_mut();
                let (p, g) = ([x, y], &mut c.graph);
                let action = match kind {
                    0 => match button {
                        0 => g.inter.press(&g.geo, p, Button::Left),
                        1 => g.inter.press(&g.geo, p, Button::Middle),
                        2 => g.inter.press(&g.geo, p, Button::Right),
                        _ => Action::None,
                    },
                    1 => g.inter.moved(&g.geo, p),
                    _ => g.inter.release(&g.geo, p),
                };
                // Pan and the wire preview change the view only; apply() refreshes for the rest.
                let view_only = matches!(action, Action::None);
                apply(&ui, &mut c, action);
                if view_only {
                    push_visuals(&ui, &c);
                }
                // A drag edits the graph: keep Live Save from writing mid-gesture.
                let dragging = matches!(c.graph.inter.drag, graph_view::Drag::Node { moved: true, .. });
                c.app.gesture = dragging;
            }
        });
        gs.on_scrolled({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |x, y, dy| {
                let Some(ui) = weak.upgrade() else { return };
                let mut c = ctx.borrow_mut();
                c.graph.inter.scroll([x, y], dy);
                push_visuals(&ui, &c);
            }
        });
        gs.on_key({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |text, ctrl| {
                let Some(ui) = weak.upgrade() else { return };
                graph_key(&ui, &mut ctx.borrow_mut(), text.as_str(), ctrl);
            }
        });
        gs.on_fit({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move || {
                let Some(ui) = weak.upgrade() else { return };
                let mut c = ctx.borrow_mut();
                let (geo, canvas) = (c.graph.geo.clone(), c.graph.canvas);
                c.graph.inter.fit(&geo, canvas);
                push_visuals(&ui, &c);
            }
        });
        gs.on_resized({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |w, h| {
                let Some(ui) = weak.upgrade() else { return };
                let mut c = ctx.borrow_mut();
                c.graph.canvas = [w, h];
                if c.graph.fit_pending && w > 0.0 && h > 0.0 && !c.graph.geo.nodes.is_empty() {
                    c.graph.fit_pending = false;
                    let geo = c.graph.geo.clone();
                    c.graph.inter.fit(&geo, [w, h]);
                    push_visuals(&ui, &c);
                }
            }
        });
        gs.on_query({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |text| {
                let Some(ui) = weak.upgrade() else { return };
                set_choices(&ui, &mut ctx.borrow_mut(), text.as_str());
            }
        });
        gs.on_choose({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |index| {
                let Some(ui) = weak.upgrade() else { return };
                let mut c = ctx.borrow_mut();
                let (kind, at) = (c.graph.choices.get(index as usize).copied(), c.graph.menu_at);
                if let (Some(kind), Some(at)) = (kind, at) {
                    if c.app.add_node(kind, [at[0].round(), at[1].round()]).is_some() {
                        graph_edited(&ui, &mut c);
                    }
                }
                close_menu(&ui, &mut c);
            }
        });
        gs.on_close_menu({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move || {
                if let Some(ui) = weak.upgrade() {
                    close_menu(&ui, &mut ctx.borrow_mut());
                }
            }
        });
    }
    ui.on_set_param({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index, value| {
            let mut c = ctx.borrow_mut();
            let Some(name) = c.app.params().get(index as usize).map(|p| p.name) else { return };
            if let Some(stored) = c.app.set_param(name, value) {
                // Only this row's value changes (the slider keeps its own drag position; the
                // label shows what the node stored, after its clamp).
                if let Some(ui) = weak.upgrade() {
                    let params = ui.get_params();
                    if let Some(mut row) = params.row_data(index as usize) {
                        row.value = stored;
                        params.set_row_data(index as usize, row);
                    }
                }
                request_render(&c);
            }
        }
    });
    ui.on_gesture({
        let ctx = ctx.clone();
        move |down| ctx.borrow_mut().app.gesture = down
    });
    ui.window().on_close_requested({
        let ctx = ctx.clone();
        move || {
            if let Err(e) = ctx.borrow_mut().app.flush() {
                eprintln!("{e}");
            }
            CloseRequestResponse::HideWindow
        }
    });
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let mut c = ctx.borrow_mut();
            c.app.live_step();
            if let Some(ui) = weak.upgrade() {
                ui.set_save_state(if c.app.dirty { "Unsaved".into() } else { c.app.status.clone().into() });
            }
        }
    });
    ui.run()?;
    Ok(())
}
