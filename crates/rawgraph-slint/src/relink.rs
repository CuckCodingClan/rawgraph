//! Finding moved files again: "Locate file…" for one image and "Relink folder…" for a whole moved job folder
//! (gallery tile context menu of a missing image). Port of the egui `relink.rs`. Only the project's own paths
//! change; the image files are never touched.
//!
//! The pure rules work on a `Project` and are tested below; the glue at the end drives `RelinkUi`
//! (ui/library_dialogs.slint). A project edit like this is a normal edit: the project is marked unsaved and Live
//! Save writes it.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use rawgraph_core::ImageId;
use rawgraph_project::{Project, ProjectError};
use slint::{ComponentHandle, Model};

use crate::{Ctx, MainWindow, RelinkUi, Shared};

/// Why a relink did not happen.
#[derive(Clone, Debug, PartialEq)]
pub enum RelinkError {
    /// The chosen file differs from the original; the core's message. It can be forced.
    Mismatch(String),
    Other(String),
}

impl RelinkError {
    pub fn message(&self) -> &str {
        match self {
            RelinkError::Mismatch(m) | RelinkError::Other(m) => m,
        }
    }
}

/// Points image `id` at `path`. Without `force` the file must match the original (size and content); with it
/// the entry takes over the new file.
pub fn locate(project: &mut Project, id: ImageId, path: &Path, force: bool) -> Result<(), RelinkError> {
    match project.relink(id, path, force) {
        Ok(()) => Ok(()),
        Err(ProjectError::Mismatch(m)) => Err(RelinkError::Mismatch(ProjectError::Mismatch(m).to_string())),
        Err(e) => Err(RelinkError::Other(e.to_string())),
    }
}

/// "n of m missing files are found there".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderPreview {
    /// Missing entries under the old folder.
    pub missing_total: usize,
    /// Of those, how many exist under the new folder.
    pub missing_found: usize,
    /// Entries under the old folder that are not missing but would be re-pointed too (`Project::relink_folder`
    /// moves every entry below the old folder whose file exists at the new place).
    pub also_moved: usize,
}

impl FolderPreview {
    /// The line next to the Check button.
    pub fn text(&self) -> String {
        format!("{} of {} missing files found there", self.missing_found, self.missing_total)
    }

    pub fn good(&self) -> bool {
        self.missing_found > 0
    }

    /// The warning under it (empty when there is none).
    pub fn note(&self) -> String {
        if self.also_moved > 0 {
            format!("{} more image(s) below the old folder whose file is not missing would be re-pointed too.", self.also_moved)
        } else {
            String::new()
        }
    }

    /// Relink is offered when the check found something to move.
    pub fn can_apply(&self) -> bool {
        self.missing_found > 0 || self.also_moved > 0
    }
}

/// Computes the preview on a copy of the project.
pub fn folder_preview(project: &Project, old: &Path, new: &Path) -> FolderPreview {
    let missing_ids: Vec<ImageId> = project.images().iter().filter(|e| e.missing && under(&e.path, old)).map(|e| e.id).collect();
    let before: Vec<(ImageId, PathBuf)> = project.images().iter().map(|e| (e.id, e.path.clone())).collect();
    let mut copy = project.clone();
    copy.relink_folder(old, new);
    let mut found = 0;
    let mut also = 0;
    for (id, old_path) in before {
        let Some(after) = copy.image(id) else { continue };
        if after.path != old_path {
            if missing_ids.contains(&id) {
                found += 1;
            } else {
                also += 1;
            }
        }
    }
    FolderPreview { missing_total: missing_ids.len(), missing_found: found, also_moved: also }
}

/// Whether `path` lies below `prefix` (case-insensitive, like the project compares paths).
fn under(path: &Path, prefix: &Path) -> bool {
    let key = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
    let (p, f) = (key(path), key(prefix));
    let f = f.trim_end_matches('\\');
    p.len() > f.len() && p.starts_with(f) && p.as_bytes()[f.len()] == b'\\'
}

/// Re-points everything below `old` to `new`. Returns the ids that changed.
pub fn relink_folder(project: &mut Project, old: &Path, new: &Path) -> Result<Vec<ImageId>, RelinkError> {
    let before: Vec<(ImageId, PathBuf)> = project.images().iter().map(|e| (e.id, e.path.clone())).collect();
    if project.relink_folder(old, new) == 0 {
        return Err(RelinkError::Other("No file of the project was found in that folder".to_owned()));
    }
    Ok(before.into_iter().filter(|(id, p)| project.image(*id).is_some_and(|e| e.path != *p)).map(|(id, _)| id).collect())
}

/// The folder the Relink dialog starts with: the folder of the missing image.
pub fn old_folder_of(project: &Project, id: ImageId) -> String {
    project.image(id).and_then(|e| e.path.parent().map(|p| p.display().to_string())).unwrap_or_default()
}

/// Why the relink commands are refused right now (`None`: fine). A folder scan works on a copy of the project
/// and hands it back; relinking meanwhile would be overwritten by it.
pub fn refusal(has_project: bool, scanning: bool) -> Option<&'static str> {
    if !has_project {
        Some("No project is open")
    } else if scanning {
        Some("Wait until the folder scan has finished")
    } else {
        None
    }
}

// ------------------------------------------------------------------ glue (UI thread)

#[derive(Default)]
struct State {
    /// The file of the "not the same file" question.
    pending: Option<(ImageId, PathBuf)>,
    preview: Option<FolderPreview>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// What a relink changed: the project provider, the tiles of the changed images and everything that shows them.
fn after_change(ui: &MainWindow, c: &mut Ctx, changed: &[ImageId]) {
    c.app.touch();
    if let Some(p) = c.app.project.as_ref() {
        c.provider.set_images(p.images());
    }
    crate::thumbs::invalidate_tiles(changed);
    let model = ui.get_gallery();
    for (index, id) in c.rows.iter().enumerate() {
        if changed.contains(id) {
            if let Some(mut row) = model.row_data(index) {
                row.thumb = slint::Image::default();
                row.has_thumb = false;
                model.set_row_data(index, row);
            }
        }
    }
    crate::refresh_gallery(ui, c);
    if let Some(p) = c.app.project.as_ref() {
        let project = c.project_gen.load(std::sync::atomic::Ordering::SeqCst);
        let jobs = c
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, id)| {
                if crate::thumbs::has_tile(id.0) {
                    return None;
                }
                let e = p.image(*id).filter(|e| !e.missing)?;
                Some(crate::thumbs::Job { index, id: id.0, path: e.path.clone(), hash: e.content_hash.clone(), project })
            })
            .collect();
        c.pool.replace(jobs);
    }
    crate::refresh_params(ui, &c.app);
    crate::panels::refresh(ui, &c.app, &mut c.panels);
    if c.app.image.is_some_and(|id| changed.contains(&id)) {
        crate::request_render(c);
    }
}

fn refused(c: &Ctx) -> Option<&'static str> {
    refusal(c.app.project.is_some(), c.folder_sync.busy)
}

/// The viewed image when its file is missing.
fn missing_viewed(c: &Ctx) -> Option<ImageId> {
    let id = c.app.image?;
    c.app.project.as_ref()?.image(id).filter(|e| e.missing).map(|_| id)
}

/// Gallery context menu: "Locate file…". The file dialog runs without the context borrowed (timers keep
/// running while it is open).
pub fn locate_viewed(ui: &MainWindow, ctx: &Shared) {
    let start = {
        let Ok(mut c) = ctx.try_borrow_mut() else { return };
        if let Some(why) = refused(&c) {
            return crate::graph_glue::say(ui, &mut c, why.to_owned());
        }
        let Some(id) = missing_viewed(&c) else {
            return crate::graph_glue::say(ui, &mut c, "Select an image whose file is missing".to_owned());
        };
        let folder = c.app.project.as_ref().and_then(|p| p.image(id)).and_then(|e| e.path.parent().map(Path::to_path_buf));
        (id, folder)
    };
    let mut dialog = rfd::FileDialog::new().set_title("Locate the file");
    if let Some(dir) = start.1.filter(|d| d.is_dir()) {
        dialog = dialog.set_directory(dir);
    }
    let Some(path) = dialog.pick_file() else { return };
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    try_locate(ui, &mut c, start.0, &path, false);
}

fn try_locate(ui: &MainWindow, c: &mut Ctx, id: ImageId, path: &Path, force: bool) {
    if let Some(why) = refused(c) {
        return crate::graph_glue::say(ui, c, why.to_owned());
    }
    let Some(p) = c.app.project.as_mut() else { return };
    match locate(p, id, path, force) {
        Ok(()) => {
            after_change(ui, c, &[id]);
            let text = if force { format!("Relinked to {} although it differs from the original", path.display()) } else { format!("Relinked to {}", path.display()) };
            crate::graph_glue::say(ui, c, text);
        }
        Err(RelinkError::Mismatch(message)) => {
            STATE.with(|s| s.borrow_mut().pending = Some((id, path.to_path_buf())));
            let g = ui.global::<RelinkUi>();
            g.set_mismatch_message(message.into());
            g.set_mismatch_path(path.display().to_string().into());
            g.set_mismatch_confirm(false);
            g.set_mismatch_open(true);
        }
        Err(RelinkError::Other(m)) => crate::graph_glue::say(ui, c, m),
    }
}

/// Gallery context menu: "Relink folder…".
pub fn open_folder(ui: &MainWindow, ctx: &Shared) {
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    if let Some(why) = refused(&c) {
        return crate::graph_glue::say(ui, &mut c, why.to_owned());
    }
    let Some(id) = missing_viewed(&c) else {
        return crate::graph_glue::say(ui, &mut c, "Select an image whose file is missing".to_owned());
    };
    let old = c.app.project.as_ref().map(|p| old_folder_of(p, id)).unwrap_or_default();
    STATE.with(|s| s.borrow_mut().preview = None);
    let g = ui.global::<RelinkUi>();
    g.set_old_folder(old.into());
    g.set_new_folder("".into());
    clear_preview(ui);
    g.set_folder_open(true);
}

fn clear_preview(ui: &MainWindow) {
    STATE.with(|s| s.borrow_mut().preview = None);
    let g = ui.global::<RelinkUi>();
    g.set_preview_text("".into());
    g.set_preview_good(false);
    g.set_preview_note("".into());
    g.set_folder_error("".into());
    g.set_can_apply(false);
    let ready = !g.get_old_folder().trim().is_empty() && !g.get_new_folder().trim().is_empty();
    g.set_can_check(ready);
}

fn folders(ui: &MainWindow) -> (PathBuf, PathBuf) {
    let g = ui.global::<RelinkUi>();
    (PathBuf::from(g.get_old_folder().trim()), PathBuf::from(g.get_new_folder().trim()))
}

fn check(ui: &MainWindow, ctx: &Shared) {
    let (old, new) = folders(ui);
    let Ok(c) = ctx.try_borrow() else { return };
    let Some(p) = c.app.project.as_ref() else { return };
    let preview = folder_preview(p, &old, &new);
    let g = ui.global::<RelinkUi>();
    g.set_preview_text(preview.text().into());
    g.set_preview_good(preview.good());
    g.set_preview_note(preview.note().into());
    g.set_folder_error("".into());
    g.set_can_apply(preview.can_apply());
    STATE.with(|s| s.borrow_mut().preview = Some(preview));
}

fn apply(ui: &MainWindow, ctx: &Shared) {
    let (old, new) = folders(ui);
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    if let Some(why) = refused(&c) {
        ui.global::<RelinkUi>().set_folder_error(why.into());
        return;
    }
    let Some(p) = c.app.project.as_mut() else { return };
    match relink_folder(p, &old, &new) {
        Ok(changed) => {
            after_change(ui, &mut c, &changed);
            ui.global::<RelinkUi>().set_folder_open(false);
            crate::graph_glue::say(ui, &mut c, format!("Relinked {} file(s) to {}", changed.len(), new.display()));
        }
        Err(e) => ui.global::<RelinkUi>().set_folder_error(e.message().into()),
    }
}

pub fn install(ui: &MainWindow, ctx: &Shared) {
    let g = ui.global::<RelinkUi>();
    g.on_mismatch_use_anyway({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            let Some(ui) = w.upgrade() else { return };
            let pending = STATE.with(|s| s.borrow_mut().pending.take());
            ui.global::<RelinkUi>().set_mismatch_open(false);
            if let (Some((id, path)), Ok(mut c)) = (pending, c.try_borrow_mut()) {
                try_locate(&ui, &mut c, id, &path, true);
            }
        }
    });
    g.on_mismatch_close({
        let w = ui.as_weak();
        move || {
            STATE.with(|s| s.borrow_mut().pending = None);
            if let Some(ui) = w.upgrade() {
                ui.global::<RelinkUi>().set_mismatch_open(false);
            }
        }
    });
    g.on_folder_browse({
        let w = ui.as_weak();
        move || {
            let Some(ui) = w.upgrade() else { return };
            let Some(dir) = rfd::FileDialog::new().set_title("Choose the folder the files are in now").pick_folder() else { return };
            ui.global::<RelinkUi>().set_new_folder(dir.display().to_string().into());
            clear_preview(&ui);
        }
    });
    g.on_folder_edited({
        let w = ui.as_weak();
        move || {
            if let Some(ui) = w.upgrade() {
                clear_preview(&ui);
            }
        }
    });
    g.on_folder_check({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                check(&ui, &c);
            }
        }
    });
    g.on_folder_apply({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                apply(&ui, &c);
            }
        }
    });
    g.on_folder_close({
        let w = ui.as_weak();
        move || {
            if let Some(ui) = w.upgrade() {
                ui.global::<RelinkUi>().set_folder_open(false);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rawgraph-slint-relink-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_png(path: &Path, shade: u8) {
        rawgraph_io::save_srgb8(path, 16, 12, &vec![shade; 16 * 12 * 3], 90, true).unwrap();
    }

    /// Project of three PNGs in `job`, plus the ids in file order.
    fn setup(root: &Path) -> (Project, PathBuf, Vec<ImageId>) {
        let job = root.join("job");
        std::fs::create_dir_all(&job).unwrap();
        for (i, n) in ["a.png", "b.png", "c.png"].iter().enumerate() {
            write_png(&job.join(n), 20 + i as u8 * 40);
        }
        let mut p = Project::new();
        p.scan_folder(&job, false, &rawgraph_io::is_supported, &|_| None);
        let ids = p.images().iter().map(|e| e.id).collect();
        (p, job, ids)
    }

    #[test]
    fn locating_the_same_file_elsewhere_succeeds_and_keeps_the_edits() {
        let tmp = scratch("locate");
        let (mut p, job, ids) = setup(&tmp);
        p.image_mut(ids[0]).unwrap().rating = 4;
        let moved = tmp.join("moved");
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::rename(job.join("a.png"), moved.join("renamed.png")).unwrap();
        p.refresh_missing();
        assert!(p.image(ids[0]).unwrap().missing);
        locate(&mut p, ids[0], &moved.join("renamed.png"), false).unwrap();
        let e = p.image(ids[0]).unwrap();
        assert!(!e.missing && e.rating == 4, "id, rating and the rest are kept");
        assert!(e.path.ends_with("renamed.png"));
        assert!(moved.join("renamed.png").is_file(), "the file itself is not touched");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_different_file_is_a_mismatch_that_can_be_forced() {
        let tmp = scratch("mismatch");
        let (mut p, job, ids) = setup(&tmp);
        let other = tmp.join("other.png");
        write_png(&other, 250);
        std::fs::remove_file(job.join("a.png")).unwrap();
        p.refresh_missing();
        let err = locate(&mut p, ids[0], &other, false).unwrap_err();
        match &err {
            RelinkError::Mismatch(m) => assert!(m.contains("differs from the original"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert!(p.image(ids[0]).unwrap().missing, "nothing changed on a mismatch");
        locate(&mut p, ids[0], &other, true).unwrap();
        let e = p.image(ids[0]).unwrap();
        assert!(!e.missing && e.path.ends_with("other.png"));
        // A path used by another entry, a directory and a missing file are refused.
        assert!(matches!(locate(&mut p, ids[1], &other, true), Err(RelinkError::Mismatch(_))), "already used by another image");
        assert!(matches!(locate(&mut p, ids[1], &tmp, true), Err(RelinkError::Other(_))));
        assert!(matches!(locate(&mut p, ids[1], &tmp.join("nope.png"), false), Err(RelinkError::Other(_))));
        // No image with that id.
        assert!(locate(&mut p, ImageId(999), &other, true).is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn the_folder_preview_counts_missing_files_found_there() {
        let tmp = scratch("preview");
        let (mut p, job, ids) = setup(&tmp);
        let new = tmp.join("archive");
        std::fs::create_dir_all(&new).unwrap();
        // a and b moved to the new place, c is gone for good.
        std::fs::rename(job.join("a.png"), new.join("a.png")).unwrap();
        std::fs::rename(job.join("b.png"), new.join("b.png")).unwrap();
        std::fs::remove_file(job.join("c.png")).unwrap();
        p.refresh_missing();
        let pre = folder_preview(&p, &job, &new);
        assert_eq!(pre, FolderPreview { missing_total: 3, missing_found: 2, also_moved: 0 });
        assert_eq!(pre.text(), "2 of 3 missing files found there");
        assert!(pre.good() && pre.can_apply() && pre.note().is_empty());
        // The preview did not change the project.
        assert!(p.images().iter().all(|e| e.missing && e.path.starts_with(&job)));
        let changed = relink_folder(&mut p, &job, &new).unwrap();
        assert_eq!(changed, vec![ids[0], ids[1]]);
        assert!(!p.image(ids[0]).unwrap().missing && p.image(ids[2]).unwrap().missing);
        // A folder that holds none of the files is reported, not applied.
        assert!(relink_folder(&mut p, &job, &tmp.join("empty")).is_err());
        let nothing = folder_preview(&p, &job, &tmp.join("empty"));
        assert!(!nothing.good() && !nothing.can_apply());
        // Paths that merely start with the same letters are not "below" the folder.
        assert!(!under(&tmp.join("job2").join("x.png"), &job));
        assert!(under(&job.join("x.png"), &job));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn live_files_below_the_old_folder_are_reported_as_also_moved() {
        let tmp = scratch("also");
        let (mut p, job, _ids) = setup(&tmp);
        let new = tmp.join("copy");
        std::fs::create_dir_all(&new).unwrap();
        for n in ["a.png", "b.png", "c.png"] {
            std::fs::copy(job.join(n), new.join(n)).unwrap();
        }
        std::fs::remove_file(job.join("a.png")).unwrap();
        p.refresh_missing();
        let pre = folder_preview(&p, &job, &new);
        assert_eq!((pre.missing_total, pre.missing_found, pre.also_moved), (1, 1, 2));
        assert!(pre.note().starts_with("2 more image(s)"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn the_dialog_starts_with_the_folder_of_the_image_and_refuses_while_scanning() {
        let tmp = scratch("misc");
        let (p, job, ids) = setup(&tmp);
        assert_eq!(old_folder_of(&p, ids[0]), job.display().to_string());
        assert_eq!(old_folder_of(&p, ImageId(999)), "");
        assert_eq!(refusal(true, false), None);
        assert!(refusal(true, true).unwrap().contains("scan"));
        assert!(refusal(false, false).is_some());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
