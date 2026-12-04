mod app;
mod controls;
mod gallery;
mod gpu;
mod graph_view;
mod group_controls;
mod layout;
mod live_save;
mod provider;
mod render;
mod scopes;
mod thumbs;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rawgraph_core::ImageId;
use rawgraph_project::library::Library;
use slint::{CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use app::App;
use graph_view::{Action, Button, GraphUi};
use layout::{LayoutState, Panel, Split};
use provider::Provider;
use render::Renderer;

slint::include_modules!();

struct Ctx {
    app: App,
    renderer: Renderer,
    provider: Arc<Provider>,
    /// Background thumbnail generation (cache first, then the file); `replace` on every gallery rebuild.
    pool: Arc<thumbs::Pool>,
    /// Image of each gallery row (filtered and sorted).
    rows: Vec<ImageId>,
    graph: GraphUi,
}

type Shared = Rc<RefCell<Ctx>>;

/// Rebuilds the node graph canvas (geometry, then the Slint models) after any graph, selection
/// or view change.
/// Shows the panel visibility and splitter fractions of `l` in the window.
fn push_layout(ui: &MainWindow, l: &LayoutState) {
    ui.set_show_gallery(l.gallery);
    ui.set_show_scopes(l.scopes);
    ui.set_show_metadata(l.metadata);
    ui.set_show_controls(l.controls);
    ui.set_gallery_frac(l.gallery_frac);
    ui.set_right_frac(l.right_frac);
    ui.set_graph_frac(l.graph_frac);
    ui.set_scopes_frac(l.scopes_frac);
    ui.set_metadata_frac(l.metadata_frac);
}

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
            text: p.text.into(),
            choices: ModelRc::new(VecModel::from(p.choices.into_iter().map(SharedString::from).collect::<Vec<_>>())),
            logarithmic: p.logarithmic,
        })
        .collect();
    ui.set_params(ModelRc::new(VecModel::from(items)));
    let mode = app.mode_info();
    ui.set_mode_shown(mode.shown);
    ui.set_individual(mode.individual);
    ui.set_mode_note(mode.note.into());
    refresh_group(ui, app);
}

/// The Controls of the selected group (empty and hidden for any other node).
fn refresh_group(ui: &MainWindow, app: &App) {
    let Some(view) = app.group_view() else {
        ui.set_group_shown(false);
        ui.set_group_items(ModelRc::new(VecModel::from(Vec::<GroupItem>::new())));
        return;
    };
    ui.set_group_shown(true);
    ui.set_group_info(view.info.into());
    ui.set_group_editing(view.editing);
    ui.set_group_items(ModelRc::new(VecModel::from(view.rows.iter().map(group_item).collect::<Vec<_>>())));
}

fn param_item(p: &app::ParamRow) -> ParamItem {
    ParamItem {
        label: p.label.clone().into(),
        unit: p.unit.into(),
        kind: p.kind,
        value: p.value,
        minimum: p.min,
        maximum: p.max,
        default_value: p.default,
        choice: p.choice.clone().into(),
        text: p.text.clone().into(),
        choices: ModelRc::new(VecModel::from(p.choices.iter().map(|c| SharedString::from(c.as_str())).collect::<Vec<_>>())),
        logarithmic: p.logarithmic,
    }
}

fn group_item(r: &group_controls::GroupRow) -> GroupItem {
    let param = r.param.as_ref().map_or_else(
        || ParamItem { label: "".into(), unit: "".into(), kind: 0, value: 0.0, minimum: 0.0, maximum: 1.0, default_value: 0.0, choice: "".into(), text: "".into(), choices: ModelRc::new(VecModel::from(Vec::<SharedString>::new())), logarithmic: false },
        param_item,
    );
    GroupItem { kind: r.kind as i32, label: r.label.clone().into(), open: r.open, bypassed: r.bypassed, published: r.published as i32, param }
}

/// Updates one group Controls row in place (the slider keeps its drag position).
fn update_group_row(ui: &MainWindow, index: usize, row: &group_controls::GroupRow) {
    let items = ui.get_group_items();
    if let (Some(mut item), Some(p)) = (items.row_data(index), row.param.as_ref()) {
        item.param.value = p.value;
        item.param.text = p.text.clone().into();
        item.param.choice = p.choice.clone().into();
        items.set_row_data(index, item);
    }
}

/// Updates one Controls row in place (the slider keeps its drag position; the field shows what
/// the node stored, after its clamp).
fn update_param_row(ui: &MainWindow, index: usize, row: &app::ParamRow) {
    let params = ui.get_params();
    if let Some(mut item) = params.row_data(index) {
        item.value = row.value;
        item.text = row.text.clone().into();
        item.choice = row.choice.clone().into();
        params.set_row_data(index, item);
    }
}

fn mark_gallery(ui: &MainWindow, app: &App, rows: &[ImageId]) {
    let gallery = ui.get_gallery();
    for (i, id) in rows.iter().enumerate() {
        if let Some(mut row) = gallery.row_data(i) {
            let selected = app.image == Some(*id);
            if row.selected != selected {
                row.selected = selected;
                gallery.set_row_data(i, row);
            }
        }
    }
    ui.set_gallery_selected(gallery_position(app, rows));
}

fn gallery_position(app: &App, rows: &[ImageId]) -> i32 {
    app.image.and_then(|id| rows.iter().position(|r| *r == id)).map_or(-1, |i| i as i32)
}

/// A gallery row without its thumbnail.
fn gallery_row(app: &App, id: ImageId) -> Option<GalleryItem> {
    let e = app.project.as_ref()?.image(id)?;
    Some(GalleryItem {
        thumb: Image::default(),
        has_thumb: false,
        name: e.file_name().into(),
        selected: app.image == Some(id),
        id: id.0 as i32,
        rating: i32::from(e.rating),
        flag: gallery::flag_index(e.flag),
        label: gallery::label_index(e.color_label),
    })
}

/// Rebuilds the gallery from the filter/sort and restarts the thumbnail queue (a cache hit is cheap).
fn refresh_gallery(ui: &MainWindow, c: &mut Ctx) {
    c.rows = c.app.visible();
    let Some(p) = c.app.project.as_ref() else { return };
    let items: Vec<GalleryItem> = c.rows.iter().filter_map(|id| gallery_row(&c.app, *id)).collect();
    ui.set_gallery(ModelRc::new(VecModel::from(items)));
    ui.set_gallery_count(format!("{} / {}", c.rows.len(), p.images().len()).into());
    ui.set_gallery_selected(gallery_position(&c.app, &c.rows));
    let jobs: Vec<thumbs::Job> = c
        .rows
        .iter()
        .enumerate()
        .filter_map(|(index, id)| {
            let e = p.image(*id).filter(|e| !e.missing)?;
            Some(thumbs::Job { index, id: id.0, path: e.path.clone(), hash: e.content_hash.clone() })
        })
        .collect();
    c.pool.replace(jobs);
}

/// Delivers one finished thumbnail to its gallery row (UI thread). The row must still show the same image.
fn put_thumb(ui: &MainWindow, job: &thumbs::Job, rgba: &thumbs::Rgba) {
    let gallery = ui.get_gallery();
    if let Some(mut row) = gallery.row_data(job.index) {
        if row.id as u64 != job.id {
            return;
        }
        let (w, h, data) = rgba;
        row.thumb = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(data, *w, *h));
        row.has_thumb = true;
        gallery.set_row_data(job.index, row);
    }
}

/// The background pool that fills the gallery; results hop to the UI thread.
fn thumb_pool(ui: &MainWindow, cache: Option<Arc<rawgraph_project::ThumbCache>>) -> Arc<thumbs::Pool> {
    let weak = ui.as_weak();
    let failures = Arc::new(AtomicU64::new(0));
    Arc::new(thumbs::Pool::new(
        cache,
        Arc::new(move |job, outcome| match outcome {
            thumbs::Outcome::Ready(t) => {
                let _ = weak.upgrade_in_event_loop(move |ui| put_thumb(&ui, &job, &t));
            }
            thumbs::Outcome::Failed(e) => {
                // Visible in the console; the tile keeps its file name.
                if failures.fetch_add(1, Ordering::Relaxed) < 10 {
                    eprintln!("thumbnail {}: {e}", job.path.display());
                }
            }
        }),
    ))
}

/// Updates the overlays of one row after an edit (keeps its thumbnail).
fn update_row(ui: &MainWindow, c: &Ctx, id: ImageId) {
    let (Some(index), Some(fresh)) = (c.rows.iter().position(|r| *r == id), gallery_row(&c.app, id)) else { return };
    let gallery = ui.get_gallery();
    if let Some(mut row) = gallery.row_data(index) {
        row.rating = fresh.rating;
        row.flag = fresh.flag;
        row.label = fresh.label;
        gallery.set_row_data(index, row);
    }
}

fn request_render(c: &Ctx) {
    if let (Some(g), Some(node), Some(image)) = (c.app.graph(), c.app.node, c.app.image) {
        c.renderer.request(g.clone(), node, image);
    }
}

/// Selects the image of gallery row `index` and shows it.
fn select_row(ui: &MainWindow, c: &mut Ctx, index: usize) {
    let id = c.rows.get(index).copied();
    c.app.select(id, None);
    mark_gallery(ui, &c.app, &c.rows);
    refresh_params(ui, &c.app);
    request_render(c);
}

fn show_project(ui: &MainWindow, c: &mut Ctx) {
    let Some(p) = c.app.project.as_ref() else { return };
    c.provider.set_images(p.images());
    ui.set_project_name(c.app.name.clone().into());
    refresh_gallery(ui, c);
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

/// Picks the Slint backend. Returns the `rawgraph-gpu` context when Slint renders through the wgpu
/// device we created, `None` when the software renderer is used (and says why in the note).
fn select_backend() -> (Option<Arc<rawgraph_gpu::GpuContext>>, String) {
    let software = || slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select();
    if std::env::var_os("RAWGRAPH_SOFTWARE").is_some() {
        return match software() {
            Ok(()) => (None, "software renderer (RAWGRAPH_SOFTWARE)".into()),
            Err(e) => (None, format!("default Slint backend ({e})")),
        };
    }
    let setup = match gpu::GpuSetup::new() {
        Ok(s) => s,
        Err(e) => {
            let note = match software() {
                Ok(()) => format!("software renderer ({e})"),
                Err(e2) => format!("default Slint backend ({e}; {e2})"),
            };
            return (None, note);
        }
    };
    match slint::BackendSelector::new().require_wgpu_30(setup.configuration()).select() {
        Ok(()) => (Some(setup.context()), format!("GPU {}", setup.summary())),
        Err(e) => {
            // `select` fails without having installed a backend, so the software one can still be set.
            let note = match software() {
                Ok(()) => format!("software renderer (Slint wgpu: {e})"),
                Err(e2) => format!("default Slint backend (Slint wgpu: {e}; {e2})"),
            };
            (None, note)
        }
    }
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
    // GPU first: our own wgpu device shared with Slint (femtovg-wgpu renderer) and rawgraph-gpu.
    // No adapter, or Slint refusing the device: software renderer and CPU viewer.
    let (gpu_ctx, backend_note) = select_backend();
    let ui = MainWindow::new()?;
    scopes::init(&ui);
    eprintln!("rawgraph-slint: {backend_note}");
    let provider = Arc::new(Provider::default());
    let renderer = Renderer::spawn(provider.clone(), ui.as_weak(), gpu_ctx);
    let cache = thumbs::open_cache(&app::thumbs_dir(&path));
    let pool = thumb_pool(&ui, cache);
    let ctx: Shared = Rc::new(RefCell::new(Ctx {
        app: App::new(library),
        renderer,
        provider,
        pool: pool.clone(),
        rows: Vec::new(),
        graph: GraphUi::default(),
    }));
    // Choosing a frequency scope needs every pixel: render the current image again.
    scopes::set_resample_hook({
        let ctx = ctx.clone();
        move || {
            if let Ok(c) = ctx.try_borrow() {
                request_render(&c);
            }
        }
    });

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

    // Window layout (panel toggles, splitters); in memory only for now.
    let layout = Rc::new(RefCell::new(LayoutState::default()));
    push_layout(&ui, &layout.borrow());
    ui.on_toggle_panel({
        let (layout, weak) = (layout.clone(), ui.as_weak());
        move |index| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(panel) = Panel::from_index(index) {
                let mut l = layout.borrow_mut();
                l.toggle(panel);
                push_layout(&ui, &l);
            }
        }
    });
    ui.on_drag_split({
        let (layout, weak) = (layout.clone(), ui.as_weak());
        move |index, delta| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(split) = Split::from_index(index) {
                let mut l = layout.borrow_mut();
                l.drag(split, delta);
                push_layout(&ui, &l);
            }
        }
    });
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
            select_row(&ui, &mut c, index.max(0) as usize);
        }
    });
    ui.on_gallery_key({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |text| {
            let Some(ui) = weak.upgrade() else { return false };
            let mut c = ctx.borrow_mut();
            if let Some(cmd) = gallery::key_command(&text) {
                // Always handled (the key is ours), even when nothing changes.
                let Some(id) = c.app.image else { return true };
                if c.app.apply(cmd) {
                    if c.app.view.edit_changes_list() {
                        refresh_gallery(&ui, &mut c);
                    } else {
                        update_row(&ui, &c, id);
                    }
                }
                return true;
            }
            let current = c.app.image.and_then(|id| c.rows.iter().position(|r| *r == id));
            if let Some(next) = gallery::step(&text, current, c.rows.len()) {
                if Some(next) != current {
                    select_row(&ui, &mut c, next);
                }
                return true;
            }
            false
        }
    });
    // Rows on screen first (the Gallery component reports them while scrolling or resizing).
    ui.on_gallery_visible_range(move |first, last| pool.set_visible(first.max(0) as usize..last.max(0) as usize));
    ui.on_gallery_filter({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |min_rating, flag, label, sort, descending| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            c.app.view = gallery::View { min_rating, flag, label, sort, descending };
            refresh_gallery(&ui, &mut c);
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
            if let Some(row) = c.app.set_row(index as usize, value) {
                if let Some(ui) = weak.upgrade() {
                    update_param_row(&ui, index as usize, &row);
                }
                request_render(&c);
            }
        }
    });
    // A value typed into the field of a slider (shown units; `,` is accepted as the decimal point).
    ui.on_set_param_text({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index, text| {
            let Some(value) = controls::parse_value(&text) else {
                // Unreadable: put the stored text back.
                if let Some(ui) = weak.upgrade() {
                    refresh_params(&ui, &ctx.borrow().app);
                }
                return;
            };
            let mut c = ctx.borrow_mut();
            if let Some(row) = c.app.set_row(index as usize, value) {
                if let Some(ui) = weak.upgrade() {
                    update_param_row(&ui, index as usize, &row);
                }
                request_render(&c);
            }
        }
    });
    // Group Controls: edits go to the real child nodes (same Live Save / render path as a node).
    let group_edit = {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        Rc::new(move |index: i32, value: f32| {
            let mut c = ctx.borrow_mut();
            if let Some(row) = c.app.set_group_row(index as usize, value) {
                if let Some(ui) = weak.upgrade() {
                    update_group_row(&ui, index as usize, &row);
                }
                request_render(&c);
            }
        })
    };
    ui.on_group_set_param({
        let edit = group_edit.clone();
        move |i, v| edit(i, v)
    });
    ui.on_group_set_param_text(move |i, t| {
        if let Some(v) = controls::parse_value(&t) {
            group_edit(i, v);
        }
    });
    ui.on_group_toggle_section({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index| {
            let mut c = ctx.borrow_mut();
            if c.app.toggle_group_section(index as usize) {
                if let Some(ui) = weak.upgrade() {
                    refresh_group(&ui, &c.app);
                }
            }
        }
    });
    ui.on_group_bypass({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index| {
            let mut c = ctx.borrow_mut();
            if c.app.toggle_group_bypass(index as usize) {
                if let Some(ui) = weak.upgrade() {
                    graph_edited(&ui, &mut c);
                }
            }
        }
    });
    ui.on_group_toggle_edit({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let mut c = ctx.borrow_mut();
            if c.app.toggle_group_edit() {
                if let Some(ui) = weak.upgrade() {
                    refresh_group(&ui, &c.app);
                }
            }
        }
    });
    ui.on_group_rename({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |name| {
            let mut c = ctx.borrow_mut();
            if c.app.rename_group(&name) {
                if let Some(ui) = weak.upgrade() {
                    refresh_graph(&ui, &mut c);
                }
            }
        }
    });
    ui.on_group_unpublish({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |published| {
            let mut c = ctx.borrow_mut();
            if c.app.unpublish_group_entry(published as usize) {
                if let Some(ui) = weak.upgrade() {
                    refresh_group(&ui, &c.app);
                }
            }
        }
    });
    ui.on_set_individual({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |on| {
            let mut c = ctx.borrow_mut();
            if c.app.set_individual(on) {
                if let Some(ui) = weak.upgrade() {
                    refresh_params(&ui, &c.app);
                }
                request_render(&c);
            }
        }
    });
    // Type-ahead of the choice dropdown: the rules are in controls.rs.
    {
        let logic = ui.global::<DropdownLogic>();
        logic.on_matches(|label, query| controls::matches(&label, &query));
        let labels = |m: ModelRc<SharedString>| -> Vec<String> { m.iter().map(|s| s.to_string()).collect() };
        logic.on_pick(move |m, active, query| controls::pick(&labels(m), active, &query));
        logic.on_step(move |m, active, query, dir| controls::step(&labels(m), active, &query, dir));
        logic.on_edit_query(|query, key| controls::edit_query(&query, &key).into());
        logic.on_visible_index(move |m, index, query| controls::visible_index(&labels(m), index, &query));
    }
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
