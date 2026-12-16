//! Glue of the remembered view options (src/ui_prefs.rs, #147): applies them at start-up to the Slint globals
//! (`TimelineState`, `GalleryState`, `MetadataState`) AND the Rust state they mirror (gallery `View`, Timeline
//! chart options, Metadata panel state), and writes them to `layout.json` about a second after the last change
//! and on close. Changes are found by comparing the current options with the stored ones on a short timer, so
//! the panels' own handlers need no save calls. UI thread only.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::ComponentHandle;

use crate::layout::LayoutState;
use crate::timeline::{self, XRow, ZRow};
use crate::ui_prefs::{self, Debounce, GalleryPrefs, MetadataPrefs, TimelinePrefs, UiPrefs, ViewerPrefs};
use crate::{gallery_glue, overlay, timeline_glue, Ctx, MainWindow, MetadataState, Shared, TimelineState};

/// How often the options are compared with the stored ones (a struct compare, no I/O).
const POLL: Duration = Duration::from_millis(250);

/// The gallery's sort and filters, the Metadata panel's switches and the mask overlay toggle. Call before the
/// last project reopens, so its first gallery list is already the filtered one.
pub fn apply_gallery_and_metadata(ui: &MainWindow, c: &mut Ctx, prefs: &UiPrefs) {
    prefs.gallery.apply_to(&mut c.app.view);
    gallery_glue::push_view(ui, &c.app.view);
    // Keyword, Best of and missing-only state of the filter bar (the tiles follow with the first list).
    gallery_glue::sync(ui, c);
    c.panels.meta.show_all = prefs.metadata.show_all;
    c.panels.meta.include_raw = prefs.metadata.include_raw;
    let m = ui.global::<MetadataState>();
    m.set_show_all(prefs.metadata.show_all);
    m.set_include_raw(prefs.metadata.include_raw);
    overlay::set_mask(ui, prefs.viewer.mask_overlay);
}

/// The Stats panel's options. Call after `timeline_glue::install` (it sets the pickers to their defaults).
pub fn apply_timeline(ui: &MainWindow, t: &TimelinePrefs) {
    let t = t.sanitized();
    let v = t.view();
    timeline_glue::set_view_options(v);
    let g = ui.global::<TimelineState>();
    g.set_compress(t.compress);
    g.set_compress_threshold(t.threshold() as f32);
    g.set_threshold_label(timeline::fmt_threshold(t.threshold()).into());
    g.set_tl_visible(v.timeline);
    g.set_sc_visible(v.scatter);
    // The pickers count menu rows (with section headers); every axis has exactly one row.
    g.set_x_index(timeline::X_MENU.iter().position(|r| *r == XRow::Item(v.x)).unwrap_or(1) as i32);
    g.set_y_index(timeline::y_menu_row(v.y) as i32);
    g.set_z_index(timeline::Z_MENU.iter().position(|r| *r == ZRow::Item(v.tz)).unwrap_or(0) as i32);
    g.set_sz_index(timeline::Z_MENU.iter().position(|r| *r == ZRow::Item(v.sz)).unwrap_or(0) as i32);
    g.set_style(ui_prefs::style_index(v.style));
    g.set_bin_index(v.bin as i32);
}

/// The options as the window shows them now.
fn current(ui: &MainWindow, c: &Ctx) -> UiPrefs {
    let g = ui.global::<TimelineState>();
    UiPrefs {
        timeline: TimelinePrefs::of(timeline_glue::view_options(), g.get_compress(), f64::from(g.get_compress_threshold())),
        gallery: GalleryPrefs::of(&c.app.view),
        metadata: MetadataPrefs { show_all: c.panels.meta.show_all, include_raw: c.panels.meta.include_raw },
        viewer: ViewerPrefs { mask_overlay: overlay::mask_enabled() },
    }
}

/// Watches the options and writes `layout.json` `SAVE_DELAY` after the last change. Keep the timer alive.
pub fn install(ui: &MainWindow, ctx: Shared, layout: Rc<RefCell<LayoutState>>, path: PathBuf) -> slint::Timer {
    let timer = slint::Timer::default();
    let weak = ui.as_weak();
    let mut debounce = Debounce::new(ui_prefs::SAVE_DELAY);
    timer.start(slint::TimerMode::Repeated, POLL, move || {
        let Some(ui) = weak.upgrade() else { return };
        let now = Instant::now();
        let prefs = match ctx.try_borrow() {
            Ok(c) => current(&ui, &c),
            Err(_) => return,
        };
        let Ok(mut l) = layout.try_borrow_mut() else { return };
        if l.view_prefs != prefs {
            l.view_prefs = prefs;
            debounce.changed(now);
        }
        if debounce.due(now) {
            l.save(&path);
        }
    });
    timer
}

/// On close: the options as they are now, written at once (a change of the last second is not lost).
pub fn flush(ui: &MainWindow, ctx: &Shared, layout: &RefCell<LayoutState>, path: &std::path::Path) {
    let prefs = match ctx.try_borrow() {
        Ok(c) => current(ui, &c),
        Err(_) => return,
    };
    let Ok(mut l) = layout.try_borrow_mut() else { return };
    l.view_prefs = prefs;
    l.save(path);
}
