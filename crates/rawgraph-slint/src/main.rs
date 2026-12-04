mod app;
mod controls;
mod gallery;
mod gpu;
mod graph_edit;
mod graph_glue;
mod graph_input;
mod graph_nav;
#[cfg(test)]
mod graph_tests;
mod graph_view;
mod history;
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
use graph_view::GraphUi;
use provider::Provider;
use render::Renderer;

slint::include_modules!();

struct Ctx {
    app: App,
    renderer: Renderer,
    provider: Arc<Provider>,
    /// Bumped on every project switch; stops the old thumbnail queue.
    epoch: Arc<AtomicU64>,
    /// Image of each gallery row (filtered and sorted).
    rows: Vec<ImageId>,
    /// Thumbnail disk cache shared with the egui app.
    cache: Option<Arc<rawgraph_project::ThumbCache>>,
    graph: GraphUi,
}

type Shared = Rc<RefCell<Ctx>>;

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
    let epoch = c.epoch.fetch_add(1, Ordering::SeqCst) + 1;
    let jobs: Vec<thumbs::Job> = c
        .rows
        .iter()
        .enumerate()
        .filter_map(|(index, id)| {
            let e = p.image(*id).filter(|e| !e.missing)?;
            Some(thumbs::Job { index, path: e.path.clone(), hash: e.content_hash.clone() })
        })
        .collect();
    let (gate, weak) = (c.epoch.clone(), ui.as_weak());
    thumbs::load(
        jobs,
        c.cache.clone(),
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
    graph_glue::project_opened(c);
    graph_glue::refresh_graph(ui, c);
    if c.graph.canvas[0] > 0.0 {
        c.graph.fit_pending = false;
        graph_glue::fit_now(ui, c);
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
    let ctx: Shared = Rc::new(RefCell::new(Ctx {
        app: App::new(library),
        renderer,
        provider,
        epoch: Arc::new(AtomicU64::new(0)),
        rows: Vec::new(),
        cache,
        graph: GraphUi::default(),
    }));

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
            move |kind, button, x, y, mods| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::pointer(&ui, &mut ctx.borrow_mut(), kind, button, [x, y], mods);
            }
        });
        gs.on_scrolled({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |x, y, dy| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::scrolled(&ui, &mut ctx.borrow_mut(), [x, y], dy);
            }
        });
        gs.on_key({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |text, ctrl, shift| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::key(&ui, &mut ctx.borrow_mut(), text.as_str(), ctrl, shift);
            }
        });
        gs.on_key_released({
            let ctx = ctx.clone();
            move |text| graph_glue::key_released(&mut ctx.borrow_mut(), text.as_str())
        });
        gs.on_fit({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move || {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::fit_now(&ui, &mut ctx.borrow_mut());
            }
        });
        gs.on_resized({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |w, h| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::resized(&ui, &mut ctx.borrow_mut(), w, h);
            }
        });
        gs.on_query({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |text| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::set_choices(&ui, &mut ctx.borrow_mut(), text.as_str());
            }
        });
        gs.on_choose({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |index| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::choose(&ui, &mut ctx.borrow_mut(), index.max(0) as usize);
            }
        });
        gs.on_act({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |index| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::menu_action(&ui, &mut ctx.borrow_mut(), index.max(0) as usize);
            }
        });
        gs.on_crumb({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |depth| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::go_to_depth(&ui, &mut ctx.borrow_mut(), depth.max(0) as usize);
            }
        });
        gs.on_close_menu({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move || {
                if let Some(ui) = weak.upgrade() {
                    graph_glue::close_menu(&ui, &mut ctx.borrow_mut());
                }
            }
        });
    }
    // Marching dashes of the wires, and the catch-all undo step (Controls edits).
    let flow_timer = slint::Timer::default();
    flow_timer.start(slint::TimerMode::Repeated, Duration::from_millis(60), {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            if let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) {
                graph_glue::tick(&ui, &mut c);
            }
        }
    });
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
            graph_glue::commit(&mut c);
            if let Some(ui) = weak.upgrade() {
                ui.set_save_state(if c.app.dirty { "Unsaved".into() } else { c.app.status.clone().into() });
            }
        }
    });
    ui.run()?;
    Ok(())
}
