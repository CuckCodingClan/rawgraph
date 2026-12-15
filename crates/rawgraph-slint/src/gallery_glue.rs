//! Glue between `gallery.rs` (pure logic) and the Slint global `GalleryState` (ui/gallery_state.slint):
//! filter bar values, keyword filter popup, multi-selection clicks, the tile context menu and the
//! info line. UI thread only. `sync` after every list refresh; `install` once.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use rawgraph_core::ImageId;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::edited_thumbs::{self, Change, Delivery, EditedJob};
use crate::gallery::{self, MenuAction};
use crate::{content_pass, panels, thumbs, Ctx, GalleryState, KwItem, MainWindow, Shared};

/// Shows a finished edited tile on its gallery row (UI thread). Dropped when the project or the
/// plan changed while the tile was in flight, or when the row no longer shows that image.
fn put_edited(ui: &MainWindow, d: &Delivery) {
    let gallery = ui.get_gallery();
    let matches = |row: &crate::GalleryItem| row.id as u64 == d.id.0;
    // The planned row is almost always still right; scan only after a re-sort.
    let index = match gallery.row_data(d.index) {
        Some(row) if matches(&row) => Some(d.index),
        _ => (0..gallery.row_count()).find(|&i| gallery.row_data(i).is_some_and(|r| matches(&r))),
    };
    let Some(index) = index else { return };
    if let Some(mut row) = gallery.row_data(index) {
        row.thumb = thumbs::edited_tile_image(d.id.0, d.sig, &d.rgba);
        row.has_thumb = true;
        gallery.set_row_data(index, row);
    }
}

/// The delivery of the background service: hops to the UI thread and checks the project and plan
/// generation there (`edited_gen` is the counter `Service` bumps on every new plan and cancel).
pub fn edited_deliver(ui: &MainWindow, project_gen: Arc<AtomicU64>, edited_gen: Arc<AtomicU64>) -> edited_thumbs::Deliver {
    let weak = ui.as_weak();
    Arc::new(move |d: Delivery| {
        let (project_gen, edited_gen) = (project_gen.clone(), edited_gen.clone());
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if thumbs::is_current(d.project, &project_gen) && thumbs::is_current(d.generation, &edited_gen) {
                put_edited(&ui, &d);
            }
        });
    })
}

/// Tiles whose graph cannot be rendered in the background (ML, Live Capture, only a Source) go back
/// to the camera preview: the old edited picture would be wrong.
fn revert_edited_tiles(ui: &MainWindow, c: &mut Ctx) {
    let ids: Vec<ImageId> = thumbs::edited_signatures().keys().map(|k| ImageId(*k)).collect();
    if ids.is_empty() {
        return;
    }
    thumbs::invalidate_tiles(&ids);
    let gallery = ui.get_gallery();
    for (index, id) in c.rows.iter().enumerate() {
        if ids.contains(id) {
            if let Some(mut row) = gallery.row_data(index) {
                row.thumb = slint::Image::default();
                row.has_thumb = false;
                gallery.set_row_data(index, row);
            }
        }
    }
    crate::queue_missing_tiles(c);
}

/// Plans the background rendering of the edited gallery tiles (UI thread, from the 250 ms timer;
/// it only compares and queues, the rendering runs on the service's own low-priority threads).
/// Also tells the service whether the viewer is busy (its workers wait then).
pub fn tick_edited(ui: &MainWindow, c: &mut Ctx) {
    c.edited.busy.store(c.renderer.pending() || c.app.gesture, Ordering::Relaxed);
    if c.app.gesture || c.thumb_edit.is_some_and(|when| when.elapsed() < crate::THUMB_QUIET) {
        return;
    }
    c.thumb_edit = None;
    let (Some(graph), Some(node)) = (c.app.graph(), c.app.node) else { return };
    // Quiet time also for edits that never went through `thumbs_stale` (undo, graph edits).
    if !c.edited.settled(graph, crate::THUMB_QUIET) || c.rows.is_empty() {
        return;
    }
    let project = c.project_gen.load(Ordering::SeqCst);
    let lut = rawgraph_core::lut::generation();
    let change = c.edited.change(graph, node, &c.rows, project, lut);
    if change == Change::None {
        return;
    }
    let Some(p) = c.app.project.as_ref() else { return };
    let jobs: Vec<EditedJob> = c
        .rows
        .iter()
        .enumerate()
        .filter_map(|(index, id)| {
            let e = p.image(*id).filter(|e| !e.missing)?;
            Some(EditedJob { index, id: *id, hash: e.content_hash.clone() })
        })
        .collect();
    let shown = thumbs::edited_signatures();
    if change == Change::Rows {
        c.edited.update_rows(jobs, shown, &c.rows);
        return;
    }
    c.edited.service.set_visible(if c.visible.is_empty() { gallery::initial_visible(c.rows.len()) } else { c.visible.clone() });
    let request = edited_thumbs::Request { graph: Arc::new(graph.clone()), node, jobs, shown, project, lut };
    let rows = c.rows.clone();
    if c.edited.submit(request, &rows).is_err() {
        revert_edited_tiles(ui, c);
    }
}

/// Everything the gallery shows besides the tiles themselves (cheap: no model is replaced).
pub fn sync(ui: &MainWindow, c: &Ctx) {
    let g = ui.global::<GalleryState>();
    let loaded = c.app.collection.as_ref().filter(|(node, _)| Some(*node) == c.app.node).map(|(_, m)| m.len());
    g.set_empty_text(gallery::empty_text(c.app.node.is_some(), loaded.is_some(), loaded.unwrap_or(0), c.rows.len()).into());
    let selected = c.app.selection().len();
    g.set_selected_count(selected as i32);
    let v = &c.app.view;
    g.set_missing_only(v.missing_only);
    g.set_filters_active(v.is_active());
    g.set_keyword_summary(v.keyword_summary().into());
    g.set_keyword_active(v.keyword_filter_active());
    g.set_keyword_all(v.keyword_all);
    g.set_no_keywords(v.no_keywords);
    g.set_similar_text(v.similar.as_ref().map(|s| crate::similar_groups::banner_text(&s.stem, c.rows.len())).unwrap_or_default().into());
    g.set_best_of(v.best_of);
}

/// "Show similar" on the right-clicked tile: restricts the gallery to images close to it (UI thread).
fn show_similar(ui: &MainWindow, c: &mut Ctx, image: ImageId) {
    let found = c.app.project.as_ref().and_then(|p| p.image(image)).map(|e| (e.capture.sim_hash, e.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| e.file_name())));
    let Some((hash, stem)) = found else { return };
    let Some(hash) = hash else {
        crate::graph_glue::say(ui, c, "No similarity data for this image yet (the content analysis has not reached it)".to_owned());
        return;
    };
    c.app.view.similar = Some(crate::similar_groups::SimilarTo { hash, stem });
    filter_edited(ui, c);
}

/// The banner's Clear button.
fn clear_similar(ui: &MainWindow, c: &mut Ctx) {
    c.app.view.similar = None;
    filter_edited(ui, c);
}

/// The "Best of each group" toggle.
fn toggle_best_of(ui: &MainWindow, c: &mut Ctx) {
    c.app.view.best_of = !c.app.view.best_of;
    filter_edited(ui, c);
}

/// Shows the filter bar values of the view (after Clear filters or the menu toggled something; at start-up the
/// remembered ones, src/ui_prefs_glue.rs).
pub(crate) fn push_view(ui: &MainWindow, v: &gallery::View) {
    let g = ui.global::<GalleryState>();
    g.set_min_rating(v.min_rating);
    g.set_flag(v.flag);
    g.set_label(v.label);
    g.set_flash(v.flash);
    g.set_sort(v.sort);
    g.set_descending(v.descending);
    g.set_name_text(v.text.as_str().into());
    g.set_iso_min(v.iso_min.as_str().into());
    g.set_iso_max(v.iso_max.as_str().into());
}

/// The keyword list of the filter popup; rows are updated in place when the list is unchanged.
fn refresh_keyword_rows(ui: &MainWindow, c: &Ctx) {
    let Some(p) = c.app.project.as_ref() else { return };
    let rows: Vec<KwItem> = gallery::keyword_filter_rows(&p.keyword_counts(), &c.app.view.keywords)
        .into_iter()
        .map(|r| KwItem { path: r.path.into(), name: r.name.into(), depth: r.depth as i32, below: r.below as i32, on: r.on })
        .collect();
    let g = ui.global::<GalleryState>();
    let model = g.get_keyword_rows();
    let same = model.row_count() == rows.len() && rows.iter().enumerate().all(|(i, r)| model.row_data(i).is_some_and(|m| m.path == r.path));
    if !same {
        g.set_keyword_rows(ModelRc::new(VecModel::from(rows)));
        return;
    }
    for (i, r) in rows.into_iter().enumerate() {
        if model.row_data(i).is_some_and(|m| m.on != r.on || m.below != r.below) {
            model.set_row_data(i, r);
        }
    }
}

/// The filter changed: re-list incrementally (kept thumbnails stay). A content sort takes the values that
/// have arrived so far (#146: the order is fixed when the user changes the view, never by the analysis).
fn filter_edited(ui: &MainWindow, c: &mut Ctx) {
    refresh_keyword_rows(ui, c);
    gallery::resort_now();
    crate::refresh_gallery(ui, c);
}

/// The key the gallery header reports the analysis of: the content sort key, else the key of the selected
/// Metadata Filter when it is a content / AI key.
fn progress_key(c: &Ctx) -> Option<content_pass::KeyProgress> {
    if let Some(k) = c.app.view.content_key() {
        return Some(content_pass::sort_key_progress(k));
    }
    let n = c.app.graph()?.node(c.app.node?)?;
    if n.kind != rawgraph_core::NodeKind::MetadataSplit {
        return None;
    }
    let image = c.app.image.unwrap_or(ImageId(0));
    rawgraph_core::Measure::from_index(n.choice("measure", image)).and_then(content_pass::measure_progress)
}

/// What the header line was computed for: (key, rows, first and last row, edit token, stored values,
/// sorts); the counts are O(rows) and only recomputed when one of these moves.
type ProgressKey = (Option<content_pass::KeyProgress>, usize, Option<ImageId>, Option<ImageId>, u64, u64, u64);

thread_local! {
    static PROGRESS: std::cell::RefCell<Option<ProgressKey>> = const { std::cell::RefCell::new(None) };
}

/// From the 250 ms timer: the gallery header line \"Brightness: 1,200 / 3,500 measured\" with its bar while
/// listed images lack the value of the content sort / filter key, and the \"Re-sort (n new)\" button while
/// values arrived since the list was sorted (#146). Never re-sorts by itself.
pub fn tick_progress(ui: &MainWindow, c: &Ctx) {
    let key = progress_key(c);
    let stamp: ProgressKey = (key, c.rows.len(), c.rows.first().copied(), c.rows.last().copied(), c.app.token, content_pass::stored_generation(), gallery::sort_generation());
    if PROGRESS.with(|p| p.borrow().as_ref() == Some(&stamp)) {
        return;
    }
    PROGRESS.with(|p| *p.borrow_mut() = Some(stamp));
    let g = ui.global::<GalleryState>();
    let Some(p) = c.app.project.as_ref() else {
        g.set_progress_text(SharedString::default());
        g.set_resort_text(SharedString::default());
        return;
    };
    let line = key.and_then(|k| {
        let (done, total) = content_pass::listed_progress(c.rows.iter().map(|id| p.image(*id).map(|e| (e.missing, e.capture.content_read, e.capture.ai_read))), k.ai);
        let ai = if !k.ai {
            content_pass::AiState::Running
        } else if !crate::ai_content_pass::enabled() {
            content_pass::AiState::Off
        } else if !rawgraph_engine::ai_content::mask_models_present() {
            content_pass::AiState::NoModels
        } else {
            content_pass::AiState::Running
        };
        let text = content_pass::header_text(k, done, total, ai)?;
        Some((text, done as f32 / total.max(1) as f32, content_pass::header_tip(k.ai)))
    });
    match line {
        Some((text, frac, tip)) => {
            g.set_progress_text(text.into());
            g.set_progress_frac(frac);
            g.set_progress_tip(tip.into());
        }
        None => g.set_progress_text(SharedString::default()),
    }
    g.set_resort_text(gallery::resort_text(gallery::new_values(p, c.app.view.content_key(), &c.rows)).into());
}

/// Rating / flag / label edit of the selection (keys and context menu). True when something changed.
pub fn edit(ui: &MainWindow, c: &mut Ctx, cmd: gallery::Command) -> bool {
    let ids = c.app.selection();
    if !c.app.apply(cmd) {
        return false;
    }
    // The renderer's lookup copy follows (a filter on rating / flag / label sees the edit). Only a graph
    // with a node that reads the state moves the provider revision and renders again.
    let rerender = c.app.project.as_ref().is_some_and(|p| {
        let bump = crate::collection::reads_library_state(&p.graph);
        c.provider.set_library_state(ids.iter().filter_map(|id| p.image(*id)), bump) > 0 && bump
    });
    if rerender {
        crate::request_render(c);
    }
    if c.app.view.edit_changes_list() {
        crate::refresh_gallery(ui, c);
    } else {
        for id in ids {
            crate::update_row(ui, c, id);
        }
    }
    true
}

/// View > Show missing files only.
pub fn toggle_missing_only(ui: &MainWindow, c: &mut Ctx) {
    c.app.view.missing_only = !c.app.view.missing_only;
    crate::refresh_gallery(ui, c);
}

/// The multi-selection changed; `primary` is the image to view. Only a change of the viewed image renders.
fn apply_selection(ui: &MainWindow, c: &mut Ctx, primary: Option<rawgraph_core::ImageId>) {
    let image_changed = primary != c.app.image;
    c.app.select(primary, None);
    crate::mark_gallery(ui, &c.app, &c.rows);
    sync(ui, c);
    crate::timeline_glue::recompute(ui, c);
    if image_changed {
        crate::refresh_params(ui, &c.app);
        crate::request_render(c);
    }
    panels::refresh(ui, &c.app, &mut c.panels);
}

/// Leaves the selection out of the selected Source (or takes it back in): one undo step. `image`
/// is the right-clicked / ticked tile; the whole selection is used when it is part of it.
fn set_inclusion(ui: &MainWindow, c: &mut Ctx, image: ImageId, include: bool) {
    let mut ids = c.app.selection();
    if !ids.contains(&image) {
        ids = vec![image];
    }
    if !c.app.set_inclusion(&ids, include) {
        return;
    }
    crate::graph_glue::graph_edited(ui, c);
    crate::refresh_gallery(ui, c);
    crate::refresh_params(ui, &c.app);
    let n = ids.len();
    let what = if include { "Included in" } else { "Excluded from" };
    crate::graph_glue::say(ui, c, format!("{what} the Source: {n} image{}", if n == 1 { "" } else { "s" }));
}

/// Space in the gallery / viewer: takes the selection back into the selected Source when one of the
/// images is excluded, otherwise leaves the selection out. False (the key is not used) without a Source
/// that can pick single images or without a selected image.
pub(crate) fn toggle_inclusion(ui: &MainWindow, c: &mut Ctx) -> bool {
    let Some(image) = c.app.image else { return false };
    if !c.app.source_has_picks() {
        return false;
    }
    let ids = c.app.selection();
    let include = ids.iter().any(|id| c.app.is_excluded(*id));
    set_inclusion(ui, c, image, include);
    true
}

fn reveal(ui: &MainWindow, c: &mut Ctx) {
    let path = c.app.image.and_then(|id| c.app.project.as_ref()?.image(id)).map(|e| e.path.clone());
    if let Some(Err(e)) = path.map(|p| gallery::reveal(&p)) {
        crate::graph_glue::say(ui, c, e);
    }
}

/// "Remove from project" (missing files only): catalog entries, files are never touched.
fn remove_selected(ui: &MainWindow, c: &mut Ctx) {
    let ids = c.app.selection();
    remove_images(ui, c, &ids, false);
}

/// Removes those of `ids` whose file is missing from the project (files are never touched): the
/// gallery's "Remove from project" and the Source card's "Remove n missing images" (`all_missing`:
/// the status says "missing images"). Refused with a status message while removal is blocked (a
/// rename runs or one was interrupted). Not undoable (the undo history holds the graph only); a
/// removed image whose file comes back returns with the next folder sync, without its ratings and
/// edits. Returns how many were removed.
pub(crate) fn remove_images(ui: &MainWindow, c: &mut Ctx, ids: &[ImageId], all_missing: bool) -> usize {
    let blocked = crate::rename::removal_blocked(c);
    let removed = match c.app.remove_missing_checked(ids, blocked) {
        Ok(removed) => removed,
        Err(why) => {
            crate::graph_glue::say(ui, c, why);
            return 0;
        }
    };
    if let Some(p) = c.app.project.as_ref() {
        c.provider.set_images(p.images());
    }
    crate::thumbs::invalidate_tiles(&removed);
    if c.app.image.is_some_and(|id| removed.contains(&id)) {
        c.app.image = None;
    }
    crate::refresh_gallery(ui, c);
    crate::refresh_params(ui, &c.app);
    panels::refresh(ui, &c.app, &mut c.panels);
    crate::request_render(c);
    crate::graph_glue::say(ui, c, removed_message(removed.len(), all_missing));
    removed.len()
}

/// "Removed 15 images from the project (files untouched)"; `missing`: "15 missing images".
pub(crate) fn removed_message(n: usize, missing: bool) -> String {
    format!("Removed {n} {}image{} from the project (files untouched)", if missing { "missing " } else { "" }, if n == 1 { "" } else { "s" })
}

pub fn install(ui: &MainWindow, ctx: &Shared) {
    let g = ui.global::<GalleryState>();
    g.on_filter_changed({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let g = ui.global::<GalleryState>();
            let v = &mut c.app.view;
            v.min_rating = g.get_min_rating();
            v.flag = g.get_flag();
            v.label = g.get_label();
            v.flash = g.get_flash();
            v.sort = g.get_sort();
            v.descending = g.get_descending();
            v.text = g.get_name_text().to_string();
            v.iso_min = g.get_iso_min().to_string();
            v.iso_max = g.get_iso_max().to_string();
            // A user action: a content sort takes the values that have arrived so far (#143).
            gallery::resort_now();
            crate::refresh_gallery(&ui, &mut c);
        }
    });
    g.on_clear_filters({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            c.app.view = c.app.view.cleared();
            push_view(&ui, &c.app.view);
            filter_edited(&ui, &mut c);
        }
    });
    // "Re-sort (n new)" (#146): the content sort takes the values that arrived since it was sorted.
    g.on_resort({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            gallery::resort_now();
            crate::refresh_gallery(&ui, &mut c);
            tick_progress(&ui, &c);
        }
    });
    g.on_toggle_best_of({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            toggle_best_of(&ui, &mut ctx.borrow_mut());
        }
    });
    g.on_clear_similar({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            clear_similar(&ui, &mut ctx.borrow_mut());
        }
    });
    g.on_toggle_missing_only({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            toggle_missing_only(&ui, &mut ctx.borrow_mut());
        }
    });
    g.on_tile_click({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index, ctrl, shift| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let index = index.max(0) as usize;
            if !ctrl && !shift {
                crate::select_row(&ui, &mut c, index);
                return;
            }
            let Some(id) = c.rows.get(index).copied() else { return };
            let rows = c.rows.clone();
            let mut primary = c.app.image;
            gallery::click_select(&mut primary, &mut c.app.sel, id, ctrl, shift, &rows);
            apply_selection(&ui, &mut c, primary);
        }
    });
    g.on_toggle_include({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let Some(id) = c.rows.get(index.max(0) as usize).copied() else { return };
            // The box shows the state of its own tile: an excluded one takes the selection back in.
            let include = c.app.is_excluded(id);
            set_inclusion(&ui, &mut c, id, include);
        }
    });
    g.on_select_all({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let rows = c.rows.clone();
            let mut primary = c.app.image;
            gallery::select_all(&mut primary, &mut c.app.sel, &rows);
            apply_selection(&ui, &mut c, primary);
        }
    });
    g.on_menu_action({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |code| {
            let Some(ui) = weak.upgrade() else { return };
            // The relink commands open a file dialog: they must not hold the context while it is open. They act
            // on the tile that was right-clicked.
            let image = rawgraph_core::ImageId(u64::try_from(ui.global::<GalleryState>().get_menu_image()).unwrap_or(0));
            match gallery::menu_action(code) {
                Some(MenuAction::Locate) => return crate::relink::locate_tile(&ui, &ctx, image),
                Some(MenuAction::RelinkFolder) => return crate::relink::open_folder(&ui, &ctx, image),
                _ => {}
            }
            let mut c = ctx.borrow_mut();
            match gallery::menu_action(code) {
                Some(MenuAction::Command(cmd)) => {
                    edit(&ui, &mut c, cmd);
                }
                Some(MenuAction::Reveal) => reveal(&ui, &mut c),
                Some(MenuAction::SetReference) => crate::compare::set_reference_tile(&ui, &c, image),
                Some(MenuAction::ShowSimilar) => show_similar(&ui, &mut c, image),
                Some(MenuAction::ExcludeFromSource) => set_inclusion(&ui, &mut c, image, false),
                Some(MenuAction::IncludeInSource) => set_inclusion(&ui, &mut c, image, true),
                Some(MenuAction::Remove) => remove_selected(&ui, &mut c),
                Some(MenuAction::Locate | MenuAction::RelinkFolder) | None => {}
            }
        }
    });
    g.on_keyword_open({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            refresh_keyword_rows(&ui, &ctx.borrow());
        }
    });
    g.on_keyword_toggle({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |path| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            c.app.view.toggle_keyword(&path);
            filter_edited(&ui, &mut c);
        }
    });
    g.on_set_keyword_all({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |all| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            c.app.view.keyword_all = all;
            filter_edited(&ui, &mut c);
        }
    });
    g.on_set_no_keywords({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |on| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            c.app.view.no_keywords = on;
            if on {
                c.app.view.keywords.clear();
            }
            filter_edited(&ui, &mut c);
        }
    });
    g.on_clear_keywords({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            c.app.view.keywords.clear();
            c.app.view.no_keywords = false;
            filter_edited(&ui, &mut c);
        }
    });
}
