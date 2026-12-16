// Release builds (also the `iter` profile of Ctrl+Shift+B) are Windows GUI programs: no console window
// opens with RawGraph (#139). Debug and test builds keep the console. With command-line arguments the
// process attaches to the console of the shell that started it, see `attach_parent_console`.
#![cfg_attr(all(windows, not(debug_assertions), not(test)), windows_subsystem = "windows")]

mod about;
mod ai_content_pass;
mod app;
mod aux_window;
mod bench;
mod build_info;
mod capture;
mod clock;
mod vcam;
mod clean_feed;
mod collection;
mod content_pass;
mod content_rows;
mod compare;
mod context_menu;
mod controls;
mod crop;
mod brush;
mod brush_logic;
mod spot;
mod spot_logic;
mod handles;
mod handles_logic;
mod idle_preview;
mod crop_logic;
mod curve_logic;
pub mod display_profile;
mod develop_text;
mod editor_logic;
mod editors;
mod edited_thumbs;
mod edited_measure;
mod export_nodes;
mod drop_ghost;
mod file_drop;
mod file_cmds;
mod folder_sync;
mod folder_watch;
mod settle;
mod frames;
mod gallery;
mod gallery_glue;
mod gpu;
mod graph_edit;
mod graph_clip;
mod graph_glue;
mod graph_input;
mod insert_ghost;
mod export;
mod graph_nav;
#[cfg(test)]
mod graph_tests;
mod graph_view;
mod group_controls;
mod history;
mod keywords;
mod layout;
mod live_save;
mod main_window;
mod menu;
mod mem_diag;
mod mem_guard;
mod open_path;
mod metadata;
mod meta_node;
mod meta_time;
mod overlay;
mod panels;
mod prefetch;
mod provider;
mod projects;
mod recovery;
mod relink;
mod rename;
mod render;
mod revisions;
mod scopes;
mod scope_frame;
mod settings;
mod shortcuts;
mod shot;
mod splash;
mod source_controls;
mod statusbar;
mod thumbs;
mod similar_groups;
mod timeline;
mod timeline_filter;
mod timeline_filter_glue;
mod titlebar;
mod timeline_glue;
mod timelapse;
mod timelapse_graph;
mod ui_prefs;
mod ui_prefs_glue;
mod viewer;
mod recipes;
mod workspace_model;
mod workspaces;
mod xmp;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rawgraph_core::ImageId;
use rawgraph_engine::ImageProvider;
use rawgraph_project::library::Library;
use slint::{CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

use app::App;
use graph_view::GraphUi;
use layout::{LayoutState, Panel, Split};
use provider::Provider;
use render::Renderer;

slint::include_modules!();

struct Ctx {
    app: App,
    collection: collection::Worker,
    folder_sync: folder_sync::Worker,
    folder_check: std::time::Instant,
    /// OS notifications and per-folder polling of the project's folders (#149).
    folder_watch: folder_watch::FolderWatch,
    /// Background measurement of the content values (src/content_pass.rs, driven by its `tick`).
    content: content_pass::Pass,
    renderer: Renderer,
    provider: Arc<Provider>,
    /// Background thumbnail generation (cache first, then the file); `replace` on every gallery rebuild.
    pool: Arc<thumbs::Pool>,
    /// Image of each gallery row (filtered and sorted).
    rows: Vec<ImageId>,
    graph: GraphUi,
    /// Metadata / keywords panels (src/panels.rs).
    panels: panels::PanelState,
    /// Live Capture runtime (never saved).
    capture: capture::Capture,
    /// Virtual Webcam runtime (never saved).
    vcam: vcam::VcamRuntime,
    /// Time of the last Controls edit: the edited gallery tiles are planned again once the edits stop.
    thumb_edit: Option<std::time::Instant>,
    /// Gallery rows on screen (rendered first by the background edited-tile service).
    visible: std::ops::Range<usize>,
    /// Background generation of edited gallery tiles (src/edited_thumbs.rs, driven by `gallery_glue::tick_edited`).
    edited: edited_thumbs::Edited,
    /// Bumped by `show_project`; pool results and edited tiles of an older project are dropped.
    project_gen: Arc<AtomicU64>,
}

/// Quiet time after the last Controls edit before the thumbnails are re-rendered.
const THUMB_QUIET: Duration = Duration::from_millis(400);

type Shared = Rc<RefCell<Ctx>>;

/// Shows the panel visibility and splitter fractions of `l` in the window.
fn push_layout(ui: &MainWindow, l: &LayoutState) {
    ui.set_show_gallery(l.gallery);
    ui.set_show_scopes(l.scopes);
    ui.set_show_metadata(l.metadata);
    ui.set_show_controls(l.controls);
    ui.set_show_timeline(l.timeline);
    ui.set_timeline_frac(l.timeline_frac);
    ui.set_gallery_frac(l.gallery_frac);
    ui.set_right_frac(l.right_frac);
    ui.set_graph_frac(l.graph_frac);
    ui.set_meta_max_frac(l.meta_max_frac);
    ui.set_scopes_frac(l.scopes_frac);
    ui.set_zoom_percent(l.zoom_percent);
    ui.set_click_zoom(l.click_zoom);
}

thread_local! {
    /// Drag state of the Controls widgets and of the editors, to end a Controls gesture whose widget was destroyed.
    static GESTURES: std::cell::Cell<controls::Gestures> = std::cell::Cell::new(controls::Gestures::default());
}

pub(crate) fn guard_update<R>(f: impl FnOnce(&mut controls::Gestures) -> R) -> R {
    GESTURES.with(|g| {
        let mut v = g.get();
        let r = f(&mut v);
        g.set(v);
        r
    })
}

/// A Controls widget reported a drag start/end (`gesture(bool)`): updates the app flag and the guard.
pub(crate) fn controls_gesture(c: &mut Ctx, down: bool) {
    guard_update(|g| g.controls_gesture(down));
    c.app.gesture = guard_update(|g| g.any_down());
    // The frame the drag ended on may already be on screen (its frame hook skipped the warming).
    if !down { warm_background(c); }
}

/// An editor (curve, gradient, colour picker) reported a drag start/end: only the app flag; a
/// rebuild of the Controls models cannot orphan it.
pub(crate) fn editor_gesture(c: &mut Ctx, down: bool) {
    guard_update(|g| g.editor_gesture(down));
    c.app.gesture = guard_update(|g| g.any_down());
    if !down { warm_background(c); }
}

/// Ends a Controls drag whose widget a model replacement destroyed (no release will arrive).
fn release_orphaned_gesture(c: &mut Ctx) {
    if guard_update(|g| g.take_orphaned_controls()) {
        c.app.gesture = guard_update(|g| g.any_down());
    }
}

/// Updates the values of all rows in place when the row count is unchanged (a colour picker keeps
/// its drag: replacing the model would destroy the widget under the pointer), else rebuilds.
fn refresh_param_values(ui: &MainWindow, app: &App) {
    let rows = app.params();
    if rows.len() != ui.get_params().row_count() {
        refresh_params(ui, app);
        return;
    }
    for (i, row) in rows.iter().enumerate() {
        update_param_row(ui, i, row);
    }
    editors::refresh(ui, app);
}

fn refresh_params(ui: &MainWindow, app: &App) {
    guard_update(|g| g.controls_replaced());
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
            interpolated: p.interpolated,
            inactive: p.inactive,
            inactive_text: p.inactive_text.into(),
        })
        .collect();
    ui.set_params(ModelRc::new(VecModel::from(items)));
    editors::refresh(ui, app);
    crop::refresh(ui, app);
    handles::refresh(ui, app);
    source_controls::refresh(ui, app);
    timelapse::refresh(ui, app);
    let mode = app.mode_info();
    ui.set_mode_shown(mode.shown);
    ui.set_individual(mode.individual);
    ui.set_mode_note(mode.note.into());
    refresh_group(ui, app);
}

/// The Controls of the selected group (empty and hidden for any other node).
fn refresh_group(ui: &MainWindow, app: &App) {
    guard_update(|g| g.controls_replaced());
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
        interpolated: p.interpolated,
        inactive: p.inactive,
        inactive_text: p.inactive_text.clone().into(),
    }
}

fn group_item(r: &group_controls::GroupRow) -> GroupItem {
    let param = r.param.as_ref().map_or_else(
        || ParamItem { label: "".into(), unit: "".into(), kind: 0, value: 0.0, minimum: 0.0, maximum: 1.0, default_value: 0.0, choice: "".into(), text: "".into(), choices: ModelRc::new(VecModel::from(Vec::<SharedString>::new())), logarithmic: false, interpolated: false, inactive: false, inactive_text: "".into() },
        param_item,
    );
    GroupItem { kind: r.kind as i32, label: r.label.clone().into(), open: r.open, bypassed: r.bypassed, published: r.published as i32, param, input: r.input }
}

/// Updates one group Controls row in place (the slider keeps its drag position).
fn update_group_row(ui: &MainWindow, index: usize, row: &group_controls::GroupRow) {
    let items = ui.get_group_items();
    if let (Some(mut item), Some(p)) = (items.row_data(index), row.param.as_ref()) {
        item.param.value = p.value;
        item.param.text = p.text.clone().into();
        item.param.choice = p.choice.clone().into();
        item.param.inactive = p.inactive;
        item.param.inactive_text = p.inactive_text.clone().into();
        items.set_row_data(index, item);
    }
}

/// Updates the values of every group Controls row in place when the row count is unchanged (a White
/// Balance edit changes the other slider and the mode too), else rebuilds.
fn refresh_group_values(ui: &MainWindow, app: &App) {
    let rows = app.group_view().map(|v| v.rows).unwrap_or_default();
    if rows.len() != ui.get_group_items().row_count() {
        refresh_group(ui, app);
        return;
    }
    for (i, row) in rows.iter().enumerate() {
        update_group_row(ui, i, row);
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
        item.interpolated = row.interpolated;
        item.inactive = row.inactive;
        item.inactive_text = row.inactive_text.clone().into();
        params.set_row_data(index, item);
    }
}

/// Applies a Controls edit to row `index` (shown units). A Choice/Toggle that hides or shows other
/// parameters (Blur kernel, Generator type, Metadata measure, Normal Map source) rebuilds the
/// whole list, otherwise the row indices the widgets send back would address another parameter;
/// a plain value only updates its row (a slider keeps its drag position).
fn edit_param_row(ui: &MainWindow, c: &mut Ctx, index: usize, value: f32) {
    let (before, editor) = (c.app.row_signature(), editors::editor_kind(&c.app));
    let Some(row) = c.app.set_row(index, value) else { return };
    if controls::row_edit_action(controls::row_set_changed(&before, &c.app.row_signature()) || editor != editors::editor_kind(&c.app), row.is_some()) == controls::RowEdit::Rebuild {
        refresh_params(ui, &c.app);
    } else if let Some(row) = &row {
        update_param_row(ui, index, row);
    }
    source_controls::after_row(ui, &c.app);
    // A White Balance edit may have switched the mode: the other slider shows its values too.
    if c.app.wb_state().is_some() {
        refresh_param_values(ui, &c.app);
    }
    crop::push(ui, &c.app);
    request_render(c);
    thumbs_stale(c);
}

/// Same for a row of the group Controls.
fn edit_group_row(ui: &MainWindow, c: &mut Ctx, index: usize, value: f32) {
    let before = c.app.group_signature();
    let Some(row) = c.app.set_group_row(index, value) else { return };
    if controls::row_edit_action(controls::row_set_changed(&before, &c.app.group_signature()), row.is_some()) == controls::RowEdit::Rebuild {
        refresh_group(ui, &c.app);
    } else if let Some(row) = &row {
        update_group_row(ui, index, row);
    }
    // A White Balance edit may have switched the mode to Custom: the other slider, the dimming and the
    // card's icon row follow.
    if row.as_ref().and_then(|r| r.param.as_ref()).is_some_and(|p| matches!(p.name, "temperature" | "tint")) && c.app.wb_state().is_some() {
        refresh_group_values(ui, &c.app);
        source_controls::refresh(ui, &c.app);
    }
    request_render(c);
    thumbs_stale(c);
}

fn mark_gallery(ui: &MainWindow, app: &App, rows: &[ImageId]) {
    let gallery = ui.get_gallery();
    for (i, id) in rows.iter().enumerate() {
        if let Some(mut row) = gallery.row_data(i) {
            let selected = gallery::is_selected(app.image, &app.sel, *id);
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
        selected: gallery::is_selected(app.image, &app.sel, id),
        id: id.0 as i32,
        rating: i32::from(e.rating),
        flag: gallery::flag_index(e.flag),
        label: gallery::label_index(e.color_label),
        missing: e.missing,
        pickable: app.source_has_picks(),
        excluded: app.shown_excluded(id),
    })
}

#[derive(Debug, PartialEq, Eq)]
enum GalleryDiff { Same, Changed { keep: Vec<ImageId>, add: Vec<ImageId> } }

fn gallery_diff(old: &[ImageId], new: &[ImageId]) -> GalleryDiff {
    if old == new { return GalleryDiff::Same; }
    let previous: std::collections::HashSet<_> = old.iter().copied().collect();
    let (keep, add) = new.iter().copied().partition(|id| previous.contains(id));
    GalleryDiff::Changed { keep, add }
}

/// Update overlays in place when rows are unchanged, retaining decoded tiles otherwise.
/// Updates selection, rating, flag, label and name of the shown rows in place.
fn refresh_overlays(ui: &MainWindow, c: &Ctx) {
    let gallery = ui.get_gallery();
    for (index, id) in c.rows.iter().enumerate() {
        if let (Some(mut row), Some(fresh)) = (gallery.row_data(index), gallery_row(&c.app, *id)) {
            if row.selected != fresh.selected || row.rating != fresh.rating || row.flag != fresh.flag || row.label != fresh.label || row.name != fresh.name || row.missing != fresh.missing || row.pickable != fresh.pickable || row.excluded != fresh.excluded {
                    row.selected = fresh.selected;
                row.pickable = fresh.pickable;
                row.excluded = fresh.excluded;
                row.rating = fresh.rating;
                row.flag = fresh.flag;
                row.label = fresh.label;
                row.name = fresh.name;
                row.missing = fresh.missing;
                gallery.set_row_data(index, row);
            }
        }
    }
    ui.set_gallery_selected(gallery_position(&c.app, &c.rows));
}

fn refresh_gallery(ui: &MainWindow, c: &mut Ctx) {
    // The viewer's node changed and its members are still being computed: keep the rows and the
    // decoded tiles on screen (only selection/overlays update) instead of flashing an empty strip.
    if c.app.members_pending() && !c.rows.is_empty() {
        refresh_overlays(ui, c);
        return;
    }
    refresh_gallery_rows(ui, c);
    timeline_glue::recompute(ui, c);
}

fn refresh_gallery_rows(ui: &MainWindow, c: &mut Ctx) {
    let rows = c.app.visible();
    let diff = gallery_diff(&c.rows, &rows);
    c.rows = rows;
    gallery::prune_selection(&mut c.app.sel, &c.rows);
    if c.app.collection.as_ref().is_some_and(|(node, members)| Some(*node) == c.app.node && c.app.image.is_none_or(|id| !members.contains(&id)))
        && c.app.image != c.rows.first().copied() {
        c.app.select_image(c.rows.first().copied());
        refresh_params(ui, &c.app);
        panels::refresh(ui, &c.app, &mut c.panels);
        graph_glue::image_changed(ui, c);
        request_render(c);
    }
    let total = c.app.collection.as_ref().filter(|(node, _)| Some(*node) == c.app.node).map_or(0, |(_, members)| members.len());
    ui.set_gallery_count(gallery::count_text(c.rows.len(), total).into());
    gallery_glue::sync(ui, c);
    if diff == GalleryDiff::Same {
        refresh_overlays(ui, c);
        return;
    }
    let Some(p) = c.app.project.as_ref() else { return };
    let retained: std::collections::HashSet<u64> = c.rows.iter().map(|id| id.0).collect();
    thumbs::retain_tiles(&retained);
    let items: Vec<GalleryItem> = c.rows.iter().filter_map(|id| {
        let mut row = gallery_row(&c.app, *id)?;
        if let Some(image) = thumbs::retained_image(id.0) { row.thumb = image; row.has_thumb = true; }
        Some(row)
    }).collect();
    ui.set_gallery(ModelRc::new(VecModel::from(items)));
    ui.set_gallery_selected(gallery_position(&c.app, &c.rows));
    let project = c.project_gen.load(Ordering::SeqCst);
    let jobs: Vec<thumbs::Job> = c.rows.iter().enumerate().filter_map(|(index, id)| {
        if thumbs::has_tile(id.0) { return None; }
        let e = p.image(*id).filter(|e| !e.missing)?;
        Some(thumbs::Job { index, id: id.0, path: e.path.clone(), hash: e.content_hash.clone(), project })
    }).collect();
    c.pool.set_visible(gallery::initial_visible(c.rows.len()));
    c.pool.replace(jobs);
}

/// Delivers one finished thumbnail to its gallery row (UI thread). The row must still show the same image.
fn put_thumb(ui: &MainWindow, job: &thumbs::Job, rgba: &thumbs::Rgba) {
    // The edited render of this image arrived first: the camera preview is only the placeholder.
    if thumbs::is_edited(job.id) {
        return;
    }
    let gallery = ui.get_gallery();
    if let Some(mut row) = gallery.row_data(job.index) {
        if row.id as u64 != job.id {
            return;
        }
        row.thumb = thumbs::tile_image(job.id, rgba);
        row.has_thumb = true;
        gallery.set_row_data(job.index, row);
    }
}

/// The background pool that fills the gallery; results hop to the UI thread.
fn thumb_pool(ui: &MainWindow, cache: Option<Arc<rawgraph_project::ThumbCache>>, project_gen: Arc<AtomicU64>) -> Arc<thumbs::Pool> {
    let weak = ui.as_weak();
    let failures = Arc::new(AtomicU64::new(0));
    Arc::new(thumbs::Pool::new(
        cache,
        Arc::new(move |job, outcome| match outcome {
            thumbs::Outcome::Ready(t) => {
                let project_gen = project_gen.clone();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if thumbs::is_current(job.project, &project_gen) {
                        put_thumb(&ui, &job, &t);
                    }
                });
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

/// Remembers that a Controls edit changed the pictures: running background renders of the edited
/// gallery tiles stop at once and the service plans again once the edits stop
/// (`gallery_glue::tick_edited`; All mode: every row, Individual: the signature of the other rows
/// does not move, so only the current image is rendered again).
pub(crate) fn thumbs_stale(c: &mut Ctx) {
    c.thumb_edit = Some(std::time::Instant::now());
    c.edited.reset();
}

/// Plans the edited gallery tiles (UI thread, from the timer; no rendering here).
fn refresh_thumbs(ui: &MainWindow, c: &mut Ctx) {
    gallery_glue::tick_edited(ui, c);
}

fn request_render(c: &Ctx) {
    if let (Some(g), Some(node)) = (c.app.graph(), c.app.node) {
        // A Live Capture view shows its own generated picture, not the selected photo.
        let Some(image) = capture::view_image(g, node, c.app.image, &c.provider) else { c.renderer.clear_target(); return };
        // The crop tool shows the picture uncropped; the mask overlay names the port to tint.
        let shown = crop::view_graph(g, node, image);
        c.renderer.request(shown, node, image, overlay::request_port(g, node));
    } else {
        c.renderer.clear_target();
    }
}

/// Background work after the picture of the wanted image is shown: decode the neighbours into the
/// cache and make viewer-size previews of the images likely to be opened next (`Renderer::warm`).
/// Cheap on the UI thread: the graph clone shares its nodes and the lists are small.
fn warm_background(c: &Ctx) {
    // While a slider / editor / tool is dragged the next tick's render follows at once: warming would
    // only be cancelled again and compete with it for the CPU. The release warms (`controls_gesture`).
    if c.app.gesture { return; }
    let (Some(g), Some(node), Some(image)) = (c.app.graph(), c.app.node, c.app.image) else { return };
    // A Live Capture view shows its own generated picture, not a photo of the gallery.
    if capture::view_image(g, node, c.app.image, &c.provider) != Some(image) { return; }
    let shown = crop::view_graph(g, node, image);
    let previews = shown == *g;
    c.renderer.warm(&shown, node, image, &c.rows, c.visible.clone(), previews);
}

/// Selects the image of gallery row `index` and shows it.
fn select_row(ui: &MainWindow, c: &mut Ctx, index: usize) {
    let id = c.rows.get(index).copied();
    c.app.sel.clear();
    c.app.select(id, None);
    mark_gallery(ui, &c.app, &c.rows);
    gallery_glue::sync(ui, c);
    timeline_glue::recompute(ui, c);
    refresh_params(ui, &c.app);
    panels::refresh(ui, &c.app, &mut c.panels);
    graph_glue::image_changed(ui, c);
    request_render(c);
}

/// Folders the project draws from with their urgency (`folder_watch::Tier`), most urgent first: the folder of
/// the viewed Source (`viewed`), the folders of the other Source nodes, then the project's scanned folders.
fn watched_folders(p: &rawgraph_project::Project, viewed: Option<rawgraph_core::NodeId>) -> Vec<(folder_sync::Folder, folder_watch::Tier)> {
    let folder_of = |node: &rawgraph_core::Node| -> Option<folder_sync::Folder> {
        let folder = source_controls::folder_of(node).0?;
        // Without a trailing separator, like the project's folder list.
        let path: PathBuf = std::path::Path::new(&folder).components().collect();
        Some((path, source_controls::folder_of_recursive(node)))
    };
    let viewed = viewed.and_then(|id| p.graph.node(id)).filter(|n| n.kind.is_source()).and_then(folder_of);
    let sources = p.graph.nodes().filter(|n| n.kind.is_source()).filter_map(folder_of).collect();
    let project = p.folders().iter().map(|f| (f.path.clone(), f.recursive)).collect();
    folder_watch::tiers(viewed, sources, project)
}

/// The same folders in that order (what the folder sync checks and scans).
fn source_folders(tiers: &[(folder_sync::Folder, folder_watch::Tier)]) -> Vec<folder_sync::Folder> {
    tiers.iter().map(|(f, _)| f.clone()).collect()
}

/// Queues a thumbnail job for every gallery row that has no tile yet. An empty content hash (the
/// hash is still being computed) only means the tile is not stored in the disk cache.
fn queue_missing_tiles(c: &mut Ctx) {
    let Some(p) = c.app.project.as_ref() else { return };
    let project = c.project_gen.load(Ordering::SeqCst);
    let jobs = c
        .rows
        .iter()
        .enumerate()
        .filter_map(|(index, id)| {
            if thumbs::has_tile(id.0) {
                return None;
            }
            let e = p.image(*id).filter(|e| !e.missing)?;
            Some(thumbs::Job { index, id: id.0, path: e.path.clone(), hash: e.content_hash.clone(), project })
        })
        .collect();
    c.pool.replace(jobs);
}

/// The files of these images changed (moved, other content): their tiles are dropped and decoded again.
fn requeue_tiles(ui: &MainWindow, c: &mut Ctx, changed: &[ImageId]) {
    thumbs::invalidate_tiles(changed);
    let set: std::collections::HashSet<ImageId> = changed.iter().copied().collect();
    let gallery = ui.get_gallery();
    for (index, id) in c.rows.iter().enumerate() {
        if set.contains(id) {
            if let Some(mut row) = gallery.row_data(index) {
                row.thumb = Image::default();
                row.has_thumb = false;
                gallery.set_row_data(index, row);
            }
        }
    }
    queue_missing_tiles(c);
}

/// The stage of a streamed folder scan a batch belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanStage {
    Listed,
    Hashed,
    Metadata,
}

/// Merges one streamed batch of the running scan into the live project (UI thread, no disk work).
/// Only what changed is refreshed: new images reach the gallery through the collection worker
/// (the touch below changes its key), a hash arriving changes nothing visible, so it neither
/// touches the provider (that would restart a running render) nor the gallery.
fn apply_scan_batch(ui: &MainWindow, c: &mut Ctx, stage: ScanStage, batch: &folder_sync::Batch) {
    let Some(p) = c.app.project.as_mut().filter(|p| p.uuid() == batch.project) else { return };
    let (added, moved, updated) = if stage == ScanStage::Metadata {
        (Vec::new(), Vec::new(), p.merge_capture(&batch.entries, &c.folder_sync.listed))
    } else {
        let m = p.merge_scanned(&batch.entries, &mut c.folder_sync.listed);
        (m.added, m.moved, m.updated)
    };
    if added.is_empty() && moved.is_empty() && updated.is_empty() {
        return;
    }
    // The renderer must know every project image (paths for new ones, metadata for the filters). New
    // images are appended (a listing streams them in small batches); a moved file resets the list.
    if !moved.is_empty() {
        c.provider.set_images(p.images());
    } else if !added.is_empty() {
        c.provider.add_images(added.iter().filter_map(|id| p.image(*id)));
    } else if stage == ScanStage::Metadata {
        c.provider.set_captures(updated.iter().filter_map(|id| p.image(*id)));
    }
    let shown = !added.is_empty() || !moved.is_empty();
    if c.folder_sync.dirty_due(true, shown) {
        c.app.touch();
    }
    if !moved.is_empty() {
        requeue_tiles(ui, c, &moved);
    }
    let viewed = c.app.image.is_some_and(|id| moved.contains(&id) || (stage == ScanStage::Metadata && updated.contains(&id)));
    if viewed {
        refresh_params(ui, &c.app);
        panels::refresh(ui, &c.app, &mut c.panels);
        request_render(c);
    }
}

/// The scan ended (finished or cancelled): remember its folders and show the summary.
fn finish_folder_scan(ui: &MainWindow, c: &mut Ctx, result: &folder_sync::ScanResult) {
    c.folder_sync.listed.clear();
    let live = c.app.project.as_ref().map(|p| p.uuid().to_owned());
    if !c.folder_sync.accept(live.as_deref(), result) {
        return;
    }
    let Some(p) = c.app.project.as_mut() else { return };
    // `missing` comes from the worker's refresh_missing: no file is touched on the UI thread.
    let mut flagged = false;
    for e in &result.missing {
        if let Some(live) = p.image_mut(e.id).filter(|l| l.path == e.path && l.missing != e.missing) {
            live.missing = e.missing;
            flagged = true;
        }
    }
    if c.folder_sync.dirty_due(flagged, true) {
        c.app.touch();
    }
    if flagged {
        refresh_overlays(ui, c);
        // The Source card's "Remove n missing images" follows the new count.
        source_controls::refresh(ui, &c.app);
    }
    let text = folder_sync::summary(result);
    if !text.is_empty() {
        ui.set_status(text.into());
    }
}

/// Tells the scan which images to hash first: the viewed one, then the gallery rows on screen and
/// a few screens ahead.
fn prioritize_scan(c: &Ctx) {
    if c.folder_sync.progress.snapshot().is_none() {
        return;
    }
    let range = if c.visible.is_empty() { gallery::initial_visible(c.rows.len()) } else { c.visible.clone() };
    let end = (range.end + 60).min(c.rows.len());
    let start = range.start.min(end);
    let mut wanted: Vec<ImageId> = c.app.image.into_iter().collect();
    wanted.extend(c.rows[start..end].iter().copied().take(600));
    c.folder_sync.progress.prioritize(&wanted);
}

/// Keeps Source folders in sync (UI timer). The UI never scans: the worker checks fingerprints
/// every few seconds (or at once when the folder list changed: a folder was dropped or chosen)
/// and scans only folders that changed.
fn sync_folders(ui: &MainWindow, c: &mut Ctx) {
    // A running rename must not meet a scan that looks at half-renamed files.
    if rename::running() {
        return;
    }
    // Safety net: the renderer must know every project image. A list that lags behind (images
    // added by any path that forgot set_images) made new images look "filtered out" at a Source.
    if let Some(p) = c.app.project.as_ref() {
        if c.provider.image_count() != p.images().len() {
            c.provider.set_images(p.images());
            request_render(c);
        }
    }
    // Listed batches of one tick are merged as one (the collection, and with it the gallery count,
    // follows on this 250 ms tick: at most four updates a second however fast the folder is read).
    let mut listed: Vec<rawgraph_project::ImageEntry> = Vec::new();
    let mut listed_for = String::new();
    for reply in c.folder_sync.drain() {
        if let folder_sync::Reply::Listed(b) = reply {
            if !listed.is_empty() && listed_for != b.project {
                flush_listed(ui, c, &mut listed, &listed_for);
            }
            listed_for = b.project;
            listed.extend(b.entries);
            continue;
        }
        flush_listed(ui, c, &mut listed, &listed_for);
        match reply {
            folder_sync::Reply::Changed { project, folders } => {
                if let Some(p) = c.app.project.as_ref().filter(|p| p.uuid() == project && !folders.is_empty()) {
                    c.folder_sync.scan(p, folders);
                }
            }
            folder_sync::Reply::Listed(_) => {}
            folder_sync::Reply::Hashed(b) => apply_scan_batch(ui, c, ScanStage::Hashed, &b),
            folder_sync::Reply::Metadata(b) => apply_scan_batch(ui, c, ScanStage::Metadata, &b),
            folder_sync::Reply::Gone(b) => apply_gone(ui, c, &b),
            // Handled by the worker (`drain`): the folder is listed again shortly.
            folder_sync::Reply::Held { .. } => {}
            folder_sync::Reply::Finished(result) => finish_folder_scan(ui, c, &result),
        }
    }
    flush_listed(ui, c, &mut listed, &listed_for);
    prioritize_scan(c);
    // Hashing keeps to two threads while gallery thumbnails wait for a decode (both read the disk).
    c.folder_sync.progress.set_thumbs_waiting(c.pool.queued() > 0);
    let Some(p) = c.app.project.as_ref() else { return };
    let tiers = watched_folders(p, c.app.node);
    let folders = source_folders(&tiers);
    // New files in known folders (#149): OS notifications and per-folder polling report the folders that
    // changed; they are listed for what is new, also while a scan runs (it takes them in at once).
    let now = std::time::Instant::now();
    c.folder_watch.set(p.uuid(), tiers);
    let uuid = p.uuid().to_owned();
    let sync = &c.folder_sync;
    let mut changed = c.folder_watch.changed(now, &|f: &folder_sync::Folder| sync.known_fingerprint(&uuid, f));
    changed.extend(c.folder_sync.held_due(now));
    c.folder_sync.changed(changed);
    if c.folder_sync.busy {
        // A Source that got a folder while a scan runs: listed by that scan as soon as possible.
        c.folder_sync.add_while_scanning(&folders);
        return;
    }
    // Files added by hand (dropped or chosen) are hashed and read in the background like folder files.
    if !c.folder_sync.queued.is_empty() {
        c.folder_sync.start_queued(p);
        return;
    }
    // A check only reports folders never scanned (no directory walk), so it can run often.
    if !folder_sync::same_folders(&folders, &c.folder_sync.last) || c.folder_check.elapsed() >= Duration::from_secs(3) {
        c.folder_check = now;
        c.folder_sync.check(p.uuid(), folders);
        return;
    }
    c.folder_sync.start_changed(p);
}

/// Catalog files a delta listing no longer found (`folder_sync::Reply::Gone`): flagged missing in the live
/// project, like the missing check at the end of a full scan (`finish_folder_scan`).
fn apply_gone(ui: &MainWindow, c: &mut Ctx, batch: &folder_sync::Batch) {
    let Some(p) = c.app.project.as_mut().filter(|p| p.uuid() == batch.project) else { return };
    let mut flagged = false;
    for e in &batch.entries {
        if let Some(live) = p.image_mut(e.id).filter(|l| l.path == e.path && !l.missing) {
            live.missing = true;
            flagged = true;
        }
    }
    if flagged {
        if c.folder_sync.dirty_due(true, true) {
            c.app.touch();
        }
        refresh_overlays(ui, c);
    }
}

/// Merges the listed entries gathered this tick (one batch, see `sync_folders`).
fn flush_listed(ui: &MainWindow, c: &mut Ctx, entries: &mut Vec<rawgraph_project::ImageEntry>, project: &str) {
    if entries.is_empty() {
        return;
    }
    let batch = folder_sync::Batch { project: project.to_owned(), entries: std::mem::take(entries) };
    apply_scan_batch(ui, c, ScanStage::Listed, &batch);
}

fn show_project(ui: &MainWindow, c: &mut Ctx) {
    // Warmed pictures belong to the old project (ImageIds repeat between projects).
    c.renderer.forget_warm();
    // Pending/running thumbnail re-renders belong to the old project's graph; ImageIds repeat
    // between projects, so a late result would land on the wrong picture.
    c.edited.reset();
    c.project_gen.fetch_add(1, Ordering::SeqCst);
    c.thumb_edit = None;
    crate::compare::forget(ui);
    // A scan of the old project must not keep the worker busy (its batches are dropped anyway).
    c.folder_sync.progress.cancel();
    c.folder_sync.listed.clear();
    // A running timelapse measurement belongs to the old graph.
    timelapse::project_changed(ui);
    // Widgets of the old project are gone: no drag of theirs will report its end.
    guard_update(|g| *g = controls::Gestures::default());
    c.app.gesture = false;
    capture::stop_all(c);
    vcam::stop_all(c);
    c.pool.replace(Vec::new());
    thumbs::clear_tiles();
    c.rows.clear();
    ui.set_gallery(ModelRc::new(VecModel::from(Vec::<GalleryItem>::new())));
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
    panels::refresh(ui, &c.app, &mut c.panels);
    request_render(c);
    rename::project_shown(ui, c);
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

/// A GUI-subsystem program has no console. Started from a terminal with arguments (benchmarks, `--dump-frame`,
/// errors of a bad flag), its output should still appear there: attach to the parent's console before the
/// first output. A start from Explorer or a shortcut (no arguments, or no parent console) creates none.
fn attach_parent_console() {
    #[cfg(all(windows, not(debug_assertions)))]
    if std::env::args_os().nth(1).is_some() {
        // SAFETY: plain Win32 call without pointers; failure (no parent console) is harmless.
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    attach_parent_console();
    // The start window is a helper process (src/splash.rs): it must come up before anything heavy.
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if splash::is_child(&raw_args) {
        return splash::run_child();
    }
    let mut splash = splash::Splash::start(&raw_args);
    let bench_args = bench::args();
    if let Some(code) = bench::headless(&bench_args) {
        std::process::exit(code);
    }
    let mut data_dir = None;
    let mut screenshot = None;
    let mut workspace = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a == "--data-dir" {
            data_dir = Some(PathBuf::from(args.next().ok_or("--data-dir needs a folder")?));
        } else if a == "--workspace" {
            workspace = Some(args.next().ok_or("--workspace needs a name")?.to_string_lossy().into_owned());
        } else if a == "--screenshot" {
            screenshot = Some(PathBuf::from(args.next().ok_or("--screenshot needs a .png path")?));
        }
    }
    let path = app::library_path(bench::data_dir(&bench_args, data_dir));
    // RAWGRAPH_DEBUG_MEM=1: a memory line every 2 s on stderr and in mem.log next to the library (src/mem_diag.rs).
    mem_diag::start(path.with_file_name("mem.log"));
    splash.stage(splash::Stage::Library);
    let library = Library::open(&path).map_err(|e| format!("Project library unavailable ({}): {e}", path.display()))?;
    // GPU first: our own wgpu device shared with Slint (femtovg-wgpu renderer) and rawgraph-gpu.
    // No adapter, or Slint refusing the device: software renderer and CPU viewer.
    splash.stage(splash::Stage::Gpu);
    let (gpu_ctx, backend_note) = select_backend();
    splash.stage(splash::Stage::Editor);
    let ui = MainWindow::new()?;
    scopes::init(&ui, path.with_file_name("scopes.json"));
    eprintln!("rawgraph-slint: {backend_note}");
    let provider = Arc::new(Provider::default());
    let renderer = Renderer::spawn(provider.clone(), ui.as_weak(), gpu_ctx);
    thumbs::set_window(ui.as_weak());
    crate::display_profile::on_change(|p| thumbs::set_display_profile(p.clone()));
    let cache = thumbs::open_cache(&app::thumbs_dir(&path));
    let app_thumb_cache = cache.clone();
    let project_gen = Arc::new(AtomicU64::new(0));
    let pool = thumb_pool(&ui, cache.clone(), project_gen.clone());
    let busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let edited_gen = Arc::new(AtomicU64::new(0));
    let edited = edited_thumbs::Edited::new(
        edited_thumbs::Service::real(edited_gen.clone(), cache, provider.clone(), busy.clone(), gallery_glue::edited_deliver(&ui, project_gen.clone(), edited_gen)),
        busy,
    );
    let ctx: Shared = Rc::new(RefCell::new(Ctx {
        app: App::new(library),
        collection: collection::Worker::new(),
        folder_sync: folder_sync::Worker::new(),
        folder_check: std::time::Instant::now() - Duration::from_secs(3),
        folder_watch: folder_watch::FolderWatch::new(),
        content: content_pass::Pass::new(),
        renderer,
        provider,
        pool: pool.clone(),
        rows: Vec::new(),
        graph: GraphUi::default(),
        panels: panels::PanelState::default(),
        capture: capture::Capture::default(),
        vcam: vcam::VcamRuntime::default(),
        thumb_edit: None,
        visible: 0..0,
        edited,
        project_gen,
    }));
    file_drop::install(&ui, &ctx);
    render::set_render_hook({
        let ctx = Rc::downgrade(&ctx);
        move || {
            if let Some(ctx) = ctx.upgrade() {
                if let Ok(c) = ctx.try_borrow() { request_render(&c); }
            }
        }
    });
    display_profile::on_change(|p| render::set_viewer_profile(p.clone()));
    // The shown picture is done and the renderer idle: prefetch the neighbours, warm previews.
    render::set_frame_hook({
        let ctx = Rc::downgrade(&ctx);
        move || {
            if let Some(ctx) = ctx.upgrade() {
                if let Ok(c) = ctx.try_borrow() { warm_background(&c); }
            }
        }
    });
    // Choosing a frequency scope needs every pixel: render the current image again.
    scopes::set_resample_hook({
        let ctx = ctx.clone();
        move || {
            if let Ok(c) = ctx.try_borrow() {
                request_render(&c);
            }
        }
    });
    panels::wire(&ui, &ctx);

    // Poll only cheap viewer geometry; wait for 150 ms of stable input before decoding.
    let detail_timer = slint::Timer::default();
    let mut previous = (0.0_f32, 0.0_f32, 0.0_f32, false);
    let mut changed_at = std::time::Instant::now();
    detail_timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), {
        let weak = ui.as_weak();
        let ctx = Rc::downgrade(&ctx);
        move || {
            let (Some(ui), Some(ctx)) = (weak.upgrade(), ctx.upgrade()) else { return };
            let logic = ui.global::<ViewerLogic>();
            let state = (logic.get_detail_demand(), logic.get_detail_zoom(), logic.get_detail_shown(), logic.get_detail_dragging());
            if state != previous { previous = state; changed_at = std::time::Instant::now(); }
            if state.3 || changed_at.elapsed() < Duration::from_millis(150) { return; }
            let Ok(c) = ctx.try_borrow() else { return };
            let (Some(g), Some(node)) = (c.app.graph(), c.app.node) else { return };
            let Some(image) = capture::view_image(g, node, c.app.image, &c.provider) else { return };
            let Some((w, h)) = c.provider.full_size(image) else { return };
            if c.renderer.pending() && state.1 > 1.0005 { return; }
            let wanted = viewer::detail_coverage(state.0, 1.0, 1.0);
            let current = c.renderer.detail();
            let next = if state.1 <= 1.0005 { None } else {
                let requested = viewer::detail_step(provider::PROXY, state.2 as u32, wanted, w.max(h), c.renderer.max_texture());
                match (requested, current) {
                    (Some(size), Some(old)) if size <= old && wanted > state.2 * 1.1 => {
                        Some(old.saturating_mul(2).min(w.max(h)).min(c.renderer.max_texture()))
                    }
                    (Some(size), _) => Some(size),
                    (None, _) => current,
                }
            };
            if next != current {
                c.renderer.set_detail(next);
                request_render(&c);
            }
        }
    });
    Box::leak(Box::new(detail_timer));

    // Window layout (panel toggles, splitters) and the remembered view options (#147), saved as layout.json next
    // to the library. Loaded before the last project reopens, so its gallery opens with the remembered sort and
    // filters.
    let layout_path = path.with_file_name("layout.json");
    let layout = Rc::new(RefCell::new(LayoutState::load(&layout_path)));
    push_layout(&ui, &layout.borrow());
    {
        let prefs = layout.borrow().view_prefs.clone();
        ui_prefs_glue::apply_gallery_and_metadata(&ui, &mut ctx.borrow_mut(), &prefs);
    }

    // The rename logs' home is known before the last project is reopened (its interrupted-run check needs it).
    rename::set_root(path.parent().map(PathBuf::from));
    // Reopen the last project (the library's "last opened").
    splash.stage(splash::Stage::Project);
    {
        let mut c = ctx.borrow_mut();
        if let Ok(Some(id)) = c.app.library.last_opened() {
            let name = c.app.list().ok().and_then(|l| l.into_iter().find(|p| p.id == id)).map(|p| p.name).unwrap_or_default();
            match c.app.library.load(&id) {
                Ok(p) if p.needs_upgrade() => { /* The manager asks before opening it. */ }
                Ok(_) => {
                    if c.app.open(&id, &name).is_ok() { show_project(&ui, &mut c); }
                }
                Err(e) => ui.set_status(format!("Cannot open the project: {e}").into()),
            }
        }
    }

    ui.on_zoom_settings_changed({
        let (layout, path) = (layout.clone(), layout_path.clone());
        move |percent, zoom| {
            let mut l = layout.borrow_mut();
            l.zoom_percent = percent;
            l.click_zoom = zoom;
            l.clamp_all();
            l.save(&path);
        }
    });
    display_profile::set_enabled(layout.borrow().cm_enabled);
    let profile_watch = Rc::new(RefCell::new(display_profile::ProfileWatch::new()));
    ui.on_toggle_cm({
        let (layout, path, weak, watch) = (layout.clone(), layout_path.clone(), ui.as_weak(), profile_watch.clone());
        move || {
            let mut l = layout.borrow_mut();
            l.cm_enabled = !l.cm_enabled;
            display_profile::set_enabled(l.cm_enabled);
            l.save(&path);
            if let Some(ui) = weak.upgrade() {
                let watch = watch.borrow();
                ui.set_cm_text(if l.cm_enabled { format!("Display: {}", watch.current().name).into() } else { "CM off".into() });
                ui.set_cm_warn(l.cm_enabled && !watch.note().is_empty());
            }
        }
    });
    let cm_timer = slint::Timer::default();
    cm_timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), {
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let mut watch = profile_watch.borrow_mut();
                if let Some(p) = watch.poll(ui.window()) {
                    display_profile::notify_main(&p);
                    ui.set_cm_text(if display_profile::enabled() { format!("Display: {}", watch.current().name).into() } else { "CM off".into() });
                    ui.set_cm_warn(display_profile::enabled() && !watch.note().is_empty());
                }
            }
        }
    });
    let _clean_feed_timer = clean_feed::install(&ui, ctx.clone(), layout.clone(), layout_path.clone());
    let _workspaces_timer = workspaces::install(&ui, ctx.clone(), layout.clone(), layout_path.clone(), workspace, screenshot.is_some() || bench_args.automated());
    // The main window opens maximized the first time and then the way it was left (src/main_window.rs).
    // Automated runs keep the fixed size, never maximize and never record (`armed` stays false).
    let window_armed: main_window::Armed = Rc::new(std::cell::Cell::new(false));
    let _main_window_timer = (screenshot.is_none() && !bench_args.automated()).then(|| {
        main_window::restore_at_start(&ui, layout.borrow().main_window.as_ref(), &window_armed);
        main_window::install_tracker(&ui, layout.clone(), layout_path.clone(), window_armed.clone())
    });
    recipes::set_root(path.parent().map(PathBuf::from));
    recipes::install(&ui, ctx.clone());
    menu::install(&ui, ctx.clone(), layout.clone(), layout_path.clone());
    ui.on_toggle_panel({
        let (layout, weak, layout_path) = (layout.clone(), ui.as_weak(), layout_path.clone());
        move |index| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(panel) = Panel::from_index(index) {
                // While the Scopes are in a window, the toggle closes it and docks the panel again.
                if panel == Panel::Scopes && workspaces::intercept_scopes_toggle() {
                    return;
                }
                let mut l = layout.borrow_mut();
                l.toggle(panel);
                push_layout(&ui, &l);
                l.save(&layout_path);
            }
        }
    });
    ui.on_distribute_right(|body, scopes, controls, scopes_frac| {
        let h = layout::distribute(body, scopes, controls, scopes_frac);
        RightColumn { controls: h.controls, scopes: h.scopes }
    });
    ui.on_split_left(|body, gallery, meta, meta_content, meta_max| {
        let h = layout::split_left(body, gallery, meta, meta_content, meta_max);
        LeftColumn { meta: h.meta, gallery: h.gallery }
    });
    ui.on_set_panel_max({
        let (layout, weak, layout_path) = (layout.clone(), ui.as_weak(), layout_path.clone());
        move |index, frac| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(split) = Split::from_index(index) {
                let mut l = layout.borrow_mut();
                let before = l.clone();
                l.set_panel_max(split, frac);
                push_layout(&ui, &l);
                if *l != before {
                    l.save(&layout_path);
                }
            }
        }
    });
    ui.on_drag_split({
        let (layout, weak, layout_path) = (layout.clone(), ui.as_weak(), layout_path.clone());
        move |index, delta| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(split) = Split::from_index(index) {
                let mut l = layout.borrow_mut();
                let before = l.clone();
                l.drag(split, delta);
                push_layout(&ui, &l);
                // A drag fires many times: write only when the value moved (a few KB/s at most).
                if *l != before {
                    l.save(&layout_path);
                }
            }
        }
    });
    ui.on_show_picker({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            if let Some(ui) = weak.upgrade() {
                projects::open(&ui, &ctx);
            }
        }
    });
    projects::install(&ui, &ctx, &path, app_thumb_cache.clone());
    file_cmds::install(&ui, &ctx, &path, app_thumb_cache.clone());
    settings::install(&ui, &ctx, &path, app_thumb_cache);
    shortcuts::install(&ui);
    about::install(&ui);
    titlebar::install(&ui);
    compare::install(&ui);
    statusbar::install(&ui, &ctx);
    // No project reopened: the manager is already showing (`picking` starts true), fill it.
    if ctx.borrow().app.project.is_none() {
        projects::open(&ui, &ctx);
    }
    ui.on_select_image({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            select_row(&ui, &mut c, index.max(0) as usize);
        }
    });
    ui.on_viewer_navigate({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |step| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let current = c.app.image.and_then(|id| c.rows.iter().position(|r| *r == id));
            if let Some(next) = viewer::step_index(current, step, c.rows.len()) {
                if Some(next) != current {
                    select_row(&ui, &mut c, next);
                }
            }
        }
    });
    ui.on_gallery_key({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |text| {
            let Some(ui) = weak.upgrade() else { return false };
            if workspaces::key_command(&ui, text.as_str()) {
                return true;
            }
            let mut c = ctx.borrow_mut();
            if text.as_str() == " " && gallery_glue::toggle_inclusion(&ui, &mut c) {
                return true;
            }
            if let Some(cmd) = gallery::key_command(&text) {
                // Always handled (the key is ours), even when nothing changes.
                if c.app.image.is_none() {
                    return true;
                }
                gallery_glue::edit(&ui, &mut c, cmd);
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
    ui.on_gallery_visible_range({
        let ctx = ctx.clone();
        move |first, last| {
            let range = first.max(0) as usize..last.max(0) as usize;
            pool.set_visible(range.clone());
            if let Ok(mut c) = ctx.try_borrow_mut() {
                c.edited.service.set_visible(range.clone());
                c.visible = range;
            }
        }
    });
    gallery_glue::install(&ui, &ctx);
    timeline_glue::install(&ui, &ctx);
    timeline_filter_glue::install(&ui, &ctx);
    // The remembered Timeline options replace the pickers' defaults set by `install` (#147).
    ui_prefs_glue::apply_timeline(&ui, &layout.borrow().view_prefs.timeline);
    timeline_glue::recompute(&ui, &ctx.borrow());
    let _ui_prefs_timer = ui_prefs_glue::install(&ui, ctx.clone(), layout.clone(), layout_path.clone());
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
            move |x, y, dx, dy, zoom| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::scrolled(&ui, &mut ctx.borrow_mut(), [x, y], [dx, dy], zoom);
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
        gs.on_highlight({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |index| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::highlight(&ui, &mut ctx.borrow_mut(), index);
            }
        });
        gs.on_menu_pick({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |id| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::menu_pick(&ui, &mut ctx.borrow_mut(), id.as_str());
            }
        });
        gs.on_menu_typed({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |text| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::menu_typed(&ui, &mut ctx.borrow_mut(), text.as_str());
            }
        });
        gs.on_rename_accept({
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            move |name| {
                let Some(ui) = weak.upgrade() else { return };
                graph_glue::rename_accept(&ui, &mut ctx.borrow_mut(), name.as_str());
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
                // Nobody sees the dashes of a minimised or hidden window: no model rebuild then.
                if graph_glue::animation_wanted(ui.window().is_visible(), ui.window().is_minimized()) {
                    graph_glue::tick(&ui, &mut c);
                }
            }
        }
    });
    ui.on_set_param({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index, value| {
            if let Some(ui) = weak.upgrade() {
                edit_param_row(&ui, &mut ctx.borrow_mut(), index as usize, value);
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
            if let Some(ui) = weak.upgrade() {
                edit_param_row(&ui, &mut ctx.borrow_mut(), index as usize, value);
            }
        }
    });
    // Group Controls: edits go to the real child nodes (same Live Save / render path as a node).
    let group_edit = {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        Rc::new(move |index: i32, value: f32| {
            if let Some(ui) = weak.upgrade() {
                edit_group_row(&ui, &mut ctx.borrow_mut(), index as usize, value);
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
                    // The White Balance card follows the open state of its section.
                    source_controls::refresh(&ui, &c.app);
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
                    graph_glue::graph_edited(&ui, &mut c);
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
                    source_controls::refresh(&ui, &c.app);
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
                    graph_glue::refresh_graph(&ui, &mut c);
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
        logic.on_is_header(|label| controls::is_header(&label));
        logic.on_row_shown(|label, query| controls::row_shown(&label, &query));
        logic.on_title(|label| controls::header_title(&label).into());
    }
    ui.on_gesture({
        let ctx = ctx.clone();
        move |down| controls_gesture(&mut ctx.borrow_mut(), down)
    });
    editors::wire(&ui, &ctx);
    crop::wire(&ui, &ctx);
    brush::wire(&ui, &ctx);
    spot::wire(&ui, &ctx);
    handles::wire(&ui, &ctx);
    overlay::wire(&ui, &ctx);
    viewer::wire(&ui);
    source_controls::wire(&ui, &ctx);
    export_nodes::wire(&ui, &ctx);
    meta_node::wire(&ui, &ctx);
    meta_time::wire(&ui, &ctx);
    timelapse::wire(&ui, &ctx);
    relink::install(&ui, &ctx);
    let _xmp_timer = xmp::install(&ui, &ctx);
    let _history_timer = revisions::install(&ui, &ctx);
    let _recovery_timer = recovery::install(&ui, &ctx, &path);
    ui.window().on_close_requested({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        let (layout, layout_path, window_armed) = (layout.clone(), layout_path.clone(), window_armed.clone());
        move || {
            // Last look at the window while it is still shown: the state the next start restores.
            if let Some(ui) = weak.upgrade() {
                main_window::record(&ui, &layout, &layout_path, &window_armed);
                ui_prefs_glue::flush(&ui, &ctx, &layout, &layout_path);
            }
            workspaces::shutdown();
            // A running rename is stopped (every file is put back); the window stays until it has finished.
            if let Some(text) = rename::close_blocked() {
                if let Some(ui) = weak.upgrade() {
                    ui.set_status(text.into());
                }
                return CloseRequestResponse::KeepWindowShown;
            }
            clean_feed::shutdown();
            if let Ok(mut c) = ctx.try_borrow_mut() { c.vcam.vcam.shutdown(); }
            if let Err(e) = ctx.borrow_mut().app.flush() {
                eprintln!("{e}");
            }
            CloseRequestResponse::HideWindow
        }
    });
    let _ai_content_timer = ai_content_pass::install(&ctx);
    let _capture_timer = capture::install(&ui, &ctx);
    let _vcam_timer = vcam::install(&ui, &ctx);
    let _export_timer = export::install(&ui, &ctx);
    let _rename_timer = rename::install(&ui, &ctx, path.parent().map(PathBuf::from));
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let mut c = ctx.borrow_mut();
            release_orphaned_gesture(&mut c);
            timelapse::reconcile_gesture(&mut c);
            c.app.live_step();
            graph_glue::commit(&mut c);
            if let Some(ui) = weak.upgrade() {
                let c = &mut *c;
                timelapse::reconcile_auto_keyframe(&ui, c);
                sync_folders(&ui, c);
                content_pass::tick(&ui, c);
                // The membership key serialises the graph and every image's metadata (O(images)): not on every
                // drag tick. The tick after the release catches up (the edit token has moved).
                if !c.app.gesture && c.collection.update(c.app.project.as_ref(), c.app.node, c.app.token) {
                    c.app.collection = c.collection.members(c.app.node).map(|m| (c.app.node.expect("membership has a node"), m.clone()));
                    refresh_gallery(&ui, c);
                }
                panels::tick(&ui, &c.app, &mut c.panels);
                // Content sort / filter progress line and the "Re-sort (n new)" button (#146); the list never
                // re-sorts by itself while values arrive.
                gallery_glue::tick_progress(&ui, c);
                ui.set_save_state(if c.app.dirty { "Unsaved".into() } else { c.app.status.clone().into() });
                refresh_thumbs(&ui, c);
                edited_measure::tick(&ui, c);
                statusbar::tick(&ui, c);
                if mem_diag::active() {
                    mem_diag::publish(c);
                }
            }
        }
    });
    let _shot_timer = screenshot.map(|p| shot::install(&ui, p));
    let _bench_timer = bench::install(&ui, &ctx, &bench_args);
    // The start window closes with the main window's first frame.
    splash::close_on_first_frame(splash, &ui);
    let ran = ui.run();
    // A clean close (everything saved) removes this session's recovery copies; the lock goes either way.
    recovery::shutdown(ctx.try_borrow().is_ok_and(|c| !c.app.dirty));
    ran?;
    bench::finish(&bench_args);
    Ok(())
}

#[cfg(test)]
mod gallery_diff_tests {
    use super::*;

    #[test]
    fn same_rows_and_retained_ids() {
        let a = ImageId(1);
        let b = ImageId(2);
        let c = ImageId(3);
        assert_eq!(gallery_diff(&[a, b], &[a, b]), GalleryDiff::Same);
        assert_eq!(gallery_diff(&[a, b], &[b, c]), GalleryDiff::Changed { keep: vec![b], add: vec![c] });
    }
}
