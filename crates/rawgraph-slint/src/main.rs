mod app;
mod gpu;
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

use rawgraph_project::library::Library;
use slint::{CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use app::App;
use provider::Provider;
use render::Renderer;

slint::include_modules!();

struct Ctx {
    app: App,
    renderer: Renderer,
    provider: Arc<Provider>,
    /// Bumped on every project switch; stops the old thumbnail queue.
    epoch: Arc<AtomicU64>,
}

type Shared = Rc<RefCell<Ctx>>;

/// Top-level nodes in graph order (left to right by editor position).
fn node_ids(app: &App) -> Vec<rawgraph_core::NodeId> {
    let Some(g) = app.graph() else { return Vec::new() };
    let mut ids = g.children(None);
    ids.sort_by(|a, b| {
        let x = |id: &rawgraph_core::NodeId| g.node(*id).map_or(0.0, |n| n.pos[0]);
        x(a).total_cmp(&x(b))
    });
    ids
}

fn refresh_nodes(ui: &MainWindow, app: &App) {
    let Some(g) = app.graph() else { return };
    let items: Vec<NodeItem> = node_ids(app)
        .into_iter()
        .filter_map(|id| {
            let n = g.node(id)?;
            let label = n.group().map_or_else(|| n.kind.label().to_owned(), |d| d.label.clone());
            Some(NodeItem { label: label.into(), selected: app.node == Some(id), bypassed: g.is_bypassed(id) })
        })
        .collect();
    ui.set_nodes(ModelRc::new(VecModel::from(items)));
    ui.set_node_title(app.node_title().into());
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
    refresh_nodes(ui, &c.app);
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
    let ctx: Shared = Rc::new(RefCell::new(Ctx { app: App::new(library), renderer, provider, epoch: Arc::new(AtomicU64::new(0)) }));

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
    ui.on_select_node({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let id = node_ids(&c.app).get(index as usize).copied();
            c.app.select(None, id);
            refresh_nodes(&ui, &c.app);
            refresh_params(&ui, &c.app);
            request_render(&c);
        }
    });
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
