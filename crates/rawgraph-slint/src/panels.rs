//! Glue between `metadata.rs` / `keywords.rs` and the Slint globals `MetadataState` and
//! `KeywordsState` (ui/metadata.slint, ui/keywords.slint). UI thread only.
//! Wiring in main.rs: `panels::wire` once, `panels::refresh` after an image/project change,
//! `panels::tick` from the 250 ms timer, and `KeywordsState.focus-request = true` for the K key.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rawgraph_core::ImageId;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::app::App;
use crate::keywords as kw;
use crate::metadata::{self as meta, MetaState};
use crate::{Ctx, KeywordRow, KeywordsState, MainWindow, MetaRow, MetadataState};

#[derive(Default)]
pub struct PanelState {
    pub meta: MetaState,
    /// Typed text of the keyword add field (for suggestions).
    pub note: String,
}

fn meta_row(r: meta::Row) -> MetaRow {
    let note = if r.derived { "derived" } else { "" };
    let [c1, c2, c3] = r.swatches.unwrap_or_default().map(|c| slint::Color::from_rgb_u8(c[0], c[1], c[2]));
    MetaRow {
        icon: r.icon.into(),
        label: r.label.into(),
        value: r.value.into(),
        note: note.into(),
        header: r.header,
        swatch: r.swatches.is_some(),
        c1,
        c2,
        c3,
    }
}

fn rows_model(rows: Vec<meta::Row>) -> ModelRc<MetaRow> {
    ModelRc::new(VecModel::from(rows.into_iter().map(meta_row).collect::<Vec<_>>()))
}

/// How long "Copied" stays next to a clicked metadata value.
const COPIED_FEEDBACK: Duration = Duration::from_millis(1500);

thread_local! {
    static COPIED_CLEAR: slint::Timer = slint::Timer::default();
}

/// Shows "Copied" next to row `index` of the visible list for `COPIED_FEEDBACK`.
fn show_copied(ui: &MainWindow, index: i32) {
    ui.global::<MetadataState>().set_copied(index);
    let weak = ui.as_weak();
    COPIED_CLEAR.with(|t| {
        t.start(slint::TimerMode::SingleShot, COPIED_FEEDBACK, move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<MetadataState>().set_copied(-1);
            }
        });
    });
}

/// Everything that follows the current image: summary, full list, capture info, keywords.
pub fn refresh(ui: &MainWindow, app: &App, st: &mut PanelState) {
    refresh_metadata(ui, app, st);
    refresh_keywords(ui, app, st);
}

/// The summary rows of `entry`, the Date row corrected as seen at the viewed node (#130).
fn summary_at(app: &App, entry: &rawgraph_project::ImageEntry, data: Option<&rawgraph_io::InspectedMetadata>) -> Vec<meta::Row> {
    let mut rows = meta::summary_rows(entry, data);
    let corrected = app.capture_time_at(app.node, entry.id);
    meta::apply_corrected_date(&mut rows, entry.capture.captured_unix_ms, corrected);
    // The measured picture content (#143) of the one selected image.
    rows.extend(crate::content_rows::content_rows(&[&entry.capture]));
    rows
}

pub fn refresh_metadata(ui: &MainWindow, app: &App, st: &mut PanelState) {
    let g = ui.global::<MetadataState>();
    // New rows: a "Copied" index would point at another value.
    g.set_copied(-1);
    let entry = app.image.and_then(|id| app.project.as_ref()?.image(id));
    let Some(entry) = entry else {
        g.set_has_image(false);
        g.set_status("".into());
        g.set_summary(rows_model(Vec::new()));
        g.set_detail(rows_model(Vec::new()));
        return;
    };
    g.set_has_image(true);
    // The reader thread stats and reads the file; meanwhile the UI shows what is cached for the path.
    let data = st.meta.cache.get_path(&entry.path);
    st.meta.request(&entry.path);
    // The summary shows the catalog's facts at once; the file's dimensions/GPS follow when read.
    g.set_summary(rows_model(summary_at(app, entry, data.as_deref())));
    match data.as_deref() {
        Some(d) => {
            g.set_status("".into());
            g.set_detail(rows_model(meta::detail_rows(d, &st.meta.search, st.meta.include_raw)));
        }
        None => {
            g.set_status("Reading metadata…".into());
            g.set_detail(rows_model(Vec::new()));
        }
    }
}

/// Entries of the selected images (the Ctrl/Shift selection, else the viewed image).
fn c_selection(app: &App) -> Vec<&rawgraph_project::ImageEntry> {
    let Some(p) = app.project.as_ref() else { return Vec::new() };
    app.selection().into_iter().filter_map(|id| p.image(id)).collect()
}

pub fn refresh_keywords(ui: &MainWindow, app: &App, st: &mut PanelState) {
    let g = ui.global::<KeywordsState>();
    let sel: Vec<&rawgraph_project::ImageEntry> = c_selection(app);
    g.set_enabled(!sel.is_empty());
    g.set_header(kw::selection_text(sel.len()).into());
    let rows: Vec<KeywordRow> = kw::rows(&sel)
        .into_iter()
        .map(|r| {
            let count = r.count_text(sel.len());
            KeywordRow { dim: r.exact == 0, path: r.path.into(), name: r.name.into(), depth: r.depth as i32, count: count.into() }
        })
        .collect();
    g.set_rows(ModelRc::new(VecModel::from(rows)));
    g.set_note(st.note.clone().into());
    let typed = g.get_input().to_string();
    let offers: Vec<SharedString> = match (&app.project, typed.trim().is_empty()) {
        (Some(p), false) => kw::suggestions(&p.keyword_counts(), &typed, &sel, 6).into_iter().map(SharedString::from).collect(),
        _ => Vec::new(),
    };
    g.set_offers(ModelRc::new(VecModel::from(offers)));
}

/// Called every 250 ms: shows a finished background read.
pub fn tick(ui: &MainWindow, app: &App, st: &mut PanelState) {
    if st.meta.finished().is_some() {
        refresh_metadata(ui, app, st);
    }
    // The selected file is stat-checked again every few seconds (on the reader thread).
    if let Some(entry) = app.image.and_then(|id| app.project.as_ref()?.image(id)) {
        st.meta.request(&entry.path);
    }
}

fn after_edit(ui: &MainWindow, c: &mut Ctx, changed: &[ImageId]) {
    if !changed.is_empty() {
        // Keywords reach the graph (Metadata nodes) through the provider; Live Save writes them.
        if let Some(p) = c.app.project.as_ref() {
            c.provider.set_keywords(p.images().iter().filter(|e| changed.contains(&e.id)));
        }
        c.app.touch();
        // The provider revision moved: Metadata nodes that filter on keywords must be evaluated again.
        crate::request_render(c);
    }
    refresh_keywords(ui, &c.app, &mut c.panels);
    // A keyword filter or the keyword list of the filter popup depends on the keywords.
    if !changed.is_empty() && c.app.view.keyword_filter_active() {
        crate::refresh_gallery(ui, c);
    }
}

fn current(c: &Ctx) -> Vec<ImageId> {
    c.app.selection()
}

pub fn wire(ui: &MainWindow, ctx: &Rc<RefCell<Ctx>>) {
    let m = ui.global::<MetadataState>();
    m.on_search({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |text| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            c.panels.meta.search = text.to_string();
            let c = &mut *c;
            refresh_metadata(&ui, &c.app, &mut c.panels);
        }
    });
    m.on_set_show_all({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |on| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            c.panels.meta.show_all = on;
            ui.global::<MetadataState>().set_show_all(on);
            let c = &mut *c;
            refresh_metadata(&ui, &c.app, &mut c.panels);
        }
    });
    m.on_set_include_raw({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |on| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            c.panels.meta.include_raw = on;
            ui.global::<MetadataState>().set_include_raw(on);
            let c = &mut *c;
            refresh_metadata(&ui, &c.app, &mut c.panels);
        }
    });
    m.on_reload({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let c = &mut *c;
            if let Some(e) = c.app.image.and_then(|id| c.app.project.as_ref()?.image(id)) {
                c.panels.meta.cache.forget_path(&e.path);
                c.panels.meta.requested = None;
            }
            refresh_metadata(&ui, &c.app, &mut c.panels);
        }
    });

    m.on_copy_all({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let c = &mut *c;
            let Some(e) = c.app.image.and_then(|id| c.app.project.as_ref()?.image(id)) else { return };
            let data = c.panels.meta.cache.get(&meta::key_of(&e.path));
            let rows = match data.as_deref() {
                Some(d) if c.panels.meta.show_all => meta::detail_rows(d, &c.panels.meta.search, c.panels.meta.include_raw),
                other => {
                    let mut rows = meta::summary_rows(e, other);
                    rows.extend(crate::content_rows::content_rows(&[&e.capture]));
                    rows
                }
            };
            let text = meta::copy_text(&rows);
            let note = match meta::copy_to_clipboard(&text) {
                Ok(()) => format!("Copied {} line{}", text.lines().count(), if text.lines().count() == 1 { "" } else { "s" }),
                Err(e) => e,
            };
            c.app.status = note.clone();
            ui.set_status(note.into());
        }
    });
    m.on_copy_value({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |index, value| {
            let Some(ui) = weak.upgrade() else { return };
            match meta::copy_to_clipboard(&value) {
                // "Copied" next to the value, cleared after COPIED_FEEDBACK (like the About dialog).
                Ok(()) => show_copied(&ui, index),
                Err(e) => {
                    ui.global::<MetadataState>().set_copied(-1);
                    ctx.borrow_mut().app.status = e.clone();
                    ui.set_status(e.into());
                }
            }
        }
    });

    let k = ui.global::<KeywordsState>();
    k.on_edited({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |_| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let c = &mut *c;
            refresh_keywords(&ui, &c.app, &mut c.panels);
        }
    });
    k.on_add({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |text| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let ids = current(&c);
            let changed = c.app.project.as_mut().map(|p| kw::add(p, &ids, &text)).unwrap_or_default();
            c.panels.note = kw::added_note(&text, changed.len());
            ui.global::<KeywordsState>().set_input("".into());
            after_edit(&ui, &mut c, &changed);
        }
    });
    k.on_complete({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let g = ui.global::<KeywordsState>();
            if let Some(first) = g.get_offers().row_data(0) {
                g.set_input(kw::complete(&g.get_input(), &first).into());
            }
            let c = &mut *c;
            refresh_keywords(&ui, &c.app, &mut c.panels);
        }
    });
    k.on_remove({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |path| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let ids = current(&c);
            let changed = c.app.project.as_mut().map(|p| kw::remove(p, &ids, &path)).unwrap_or_default();
            c.panels.note = kw::removed_note(&path, changed.len());
            after_edit(&ui, &mut c, &changed);
        }
    });
    k.on_remove_exact({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |path| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let ids = current(&c);
            let changed = c.app.project.as_mut().map(|p| kw::remove_exact(p, &ids, &path)).unwrap_or_default();
            c.panels.note = kw::removed_note(&path, changed.len());
            after_edit(&ui, &mut c, &changed);
        }
    });
    k.on_rename({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |from, to| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            let changed = c.app.project.as_mut().map(|p| kw::rename_everywhere(p, &from, &to)).unwrap_or_default();
            c.panels.note = kw::renamed_note(changed.len());
            after_edit(&ui, &mut c, &changed);
        }
    });
}
