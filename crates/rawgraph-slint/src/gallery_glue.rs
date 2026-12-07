//! Glue between `gallery.rs` (pure logic) and the Slint global `GalleryState` (ui/gallery_state.slint):
//! filter bar values, keyword filter popup, multi-selection clicks, the tile context menu and the
//! info line. UI thread only. `sync` after every list refresh; `install` once.

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::gallery::{self, MenuAction};
use crate::{panels, Ctx, GalleryState, KwItem, MainWindow, Shared};

/// Everything the gallery shows besides the tiles themselves (cheap: no model is replaced).
pub fn sync(ui: &MainWindow, c: &Ctx) {
    let g = ui.global::<GalleryState>();
    let loaded = c.app.collection.as_ref().filter(|(node, _)| Some(*node) == c.app.node).map(|(_, m)| m.len());
    g.set_empty_text(gallery::empty_text(c.app.node.is_some(), loaded.is_some(), loaded.unwrap_or(0), c.rows.len()).into());
    let selected = c.app.selection().len();
    g.set_selected_count(selected as i32);
    let missing = c.app.image.and_then(|id| c.app.project.as_ref()?.image(id)).is_some_and(|e| e.missing);
    g.set_info_line(gallery::info_line(selected, missing).into());
    let v = &c.app.view;
    g.set_missing_only(v.missing_only);
    g.set_filters_active(v.is_active());
    g.set_keyword_summary(v.keyword_summary().into());
    g.set_keyword_active(v.keyword_filter_active());
    g.set_keyword_all(v.keyword_all);
    g.set_no_keywords(v.no_keywords);
}

/// Shows the filter bar values of the view (after Clear filters or the menu toggled something).
fn push_view(ui: &MainWindow, v: &gallery::View) {
    let g = ui.global::<GalleryState>();
    g.set_min_rating(v.min_rating);
    g.set_flag(v.flag);
    g.set_label(v.label);
    g.set_flash(v.flash);
    g.set_sort(v.sort);
    g.set_descending(v.descending);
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

/// The filter changed: re-list incrementally (kept thumbnails stay).
fn filter_edited(ui: &MainWindow, c: &mut Ctx) {
    refresh_keyword_rows(ui, c);
    crate::refresh_gallery(ui, c);
}

/// Rating / flag / label edit of the selection (keys and context menu). True when something changed.
pub fn edit(ui: &MainWindow, c: &mut Ctx, cmd: gallery::Command) -> bool {
    let ids = c.app.selection();
    if !c.app.apply(cmd) {
        return false;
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
    if image_changed {
        crate::refresh_params(ui, &c.app);
        crate::request_render(c);
    }
    panels::refresh(ui, &c.app, &mut c.panels);
}

fn reveal(ui: &MainWindow, c: &mut Ctx) {
    let path = c.app.image.and_then(|id| c.app.project.as_ref()?.image(id)).map(|e| e.path.clone());
    if let Some(Err(e)) = path.map(|p| gallery::reveal(&p)) {
        crate::graph_glue::say(ui, c, e);
    }
}

/// "Remove from project" (missing files only): catalog entries, files are never touched.
fn remove_selected(ui: &MainWindow, c: &mut Ctx) {
    if let Some(why) = crate::rename::removal_blocked(c) {
        crate::graph_glue::say(ui, c, why);
        return;
    }
    let removed = c.app.remove_selected();
    if removed.is_empty() {
        crate::graph_glue::say(ui, c, "Only images whose file is missing can be removed".to_owned());
        return;
    }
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
    crate::graph_glue::say(ui, c, format!("Removed {} image{} from the project (files untouched)", removed.len(), if removed.len() == 1 { "" } else { "s" }));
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
