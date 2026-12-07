//! Finding moved files again: "Locate file…" for one image and "Relink folder…" for a whole moved job folder
//! (gallery tile context menu of a missing image). Port of the egui `relink.rs`. Only the project's own paths
//! change; the image files are never touched.
//!
//! The pure rules work on a `Project` and are tested below; the glue at the end drives `RelinkUi`
//! (ui/library_dialogs.slint). A project edit like this is a normal edit: the project is marked unsaved and Live
//! Save writes it.

use std::cell::RefCell;
use std::collections::HashSet;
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
    /// Of those, how many exist under the new folder (and are the same file).
    pub missing_found: usize,
    /// Entries under the old folder that are not missing but would be re-pointed too (every entry below the old
    /// folder whose file exists at the new place is moved).
    pub also_moved: usize,
    /// Files with the right name at the new place whose size or content is not the project's: another shooting
    /// with the same file names. They are left out.
    pub different: usize,
}

impl FolderPreview {
    /// The line next to the Check button.
    pub fn text(&self) -> String {
        format!("{} of {} missing files found there", self.missing_found, self.missing_total)
    }

    pub fn good(&self) -> bool {
        self.missing_found > 0
    }

    /// The warnings under it (empty when there are none).
    pub fn note(&self) -> String {
        let mut parts = Vec::new();
        if self.also_moved > 0 {
            parts.push(format!("{} more image(s) below the old folder whose file is not missing would be re-pointed too.", self.also_moved));
        }
        if self.different > 0 {
            parts.push(format!("{} file(s) there have the same name but another size or content than the project's and are left out.", self.different));
        }
        parts.join(" ")
    }

    /// Relink is offered when the check found something to move.
    pub fn can_apply(&self) -> bool {
        self.missing_found > 0 || self.also_moved > 0
    }

    /// Why nothing can be relinked.
    pub fn nothing_text(&self) -> &'static str {
        if self.different > 0 {
            "The files in that folder are not the project's files (other size or content). Nothing was changed."
        } else {
            "No file of the project was found in that folder"
        }
    }
}

/// One image to re-point.
#[derive(Clone, Debug, PartialEq)]
pub struct Move {
    pub id: ImageId,
    pub from: PathBuf,
    pub to: PathBuf,
}

/// What a folder relink would do, worked out from a copy of the project (on a worker thread: it looks at every
/// file at the new place).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FolderPlan {
    pub preview: FolderPreview,
    pub moves: Vec<Move>,
}

fn abs(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Paths compare case-insensitively on Windows, like the project does.
fn key(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

/// The part of `path` below `prefix` (components compared case-insensitively), if there is one.
fn below(path: &Path, prefix: &Path) -> Option<PathBuf> {
    let comp = |c: &std::path::Component<'_>| c.as_os_str().to_string_lossy().to_lowercase();
    let mut pc = path.components();
    for p in prefix.components() {
        if comp(&pc.next()?) != comp(&p) {
            return None;
        }
    }
    let rest = pc.as_path().to_path_buf();
    (!rest.as_os_str().is_empty()).then_some(rest)
}

/// Whether `path` lies below `prefix`.
#[cfg(test)]
fn under(path: &Path, prefix: &Path) -> bool {
    below(path, prefix).is_some()
}

/// The file at `to` is the project's file for `e`: same size and, when the project knows it, the same (partial)
/// content hash. Nothing but the name is not enough: another shooting has the same file names.
fn same_file(e: &rawgraph_project::ImageEntry, to: &Path) -> bool {
    if std::fs::metadata(to).map(|m| m.len()).ok() != Some(e.file_size) {
        return false;
    }
    e.content_hash.is_empty() || rawgraph_project::content_hash(to).is_ok_and(|(hash, _)| hash == e.content_hash)
}

/// Works out the relink of everything below `old` to `new` without changing anything.
pub fn plan_folder(project: &Project, old: &Path, new: &Path) -> FolderPlan {
    let (old, new) = (abs(old), abs(new));
    let mut used: HashSet<String> = project.images().iter().map(|e| key(&e.path)).collect();
    let mut plan = FolderPlan::default();
    for e in project.images() {
        let Some(rel) = below(&e.path, &old) else { continue };
        if e.missing {
            plan.preview.missing_total += 1;
        }
        let to = new.join(rel);
        let k = key(&to);
        if !to.is_file() || k == key(&e.path) || used.contains(&k) {
            continue;
        }
        if !same_file(e, &to) {
            plan.preview.different += 1;
            continue;
        }
        used.remove(&key(&e.path));
        used.insert(k);
        if e.missing {
            plan.preview.missing_found += 1;
        } else {
            plan.preview.also_moved += 1;
        }
        plan.moves.push(Move { id: e.id, from: e.path.clone(), to });
    }
    plan
}

/// Re-points the images of a plan (only the project's paths; the files are not touched). An entry that changed
/// since the plan was made is left alone. Returns the ids that changed.
pub fn apply_plan(project: &mut Project, plan: &FolderPlan) -> Result<Vec<ImageId>, RelinkError> {
    let mut used: HashSet<String> = project.images().iter().map(|e| key(&e.path)).collect();
    let mut changed = Vec::new();
    for m in &plan.moves {
        let Some(e) = project.image(m.id) else { continue };
        let k = key(&m.to);
        if e.path != m.from || used.contains(&k) {
            continue;
        }
        used.remove(&key(&m.from));
        used.insert(k);
        if let Some(e) = project.image_mut(m.id) {
            e.path.clone_from(&m.to);
            e.missing = false;
            changed.push(m.id);
        }
    }
    if changed.is_empty() {
        return Err(RelinkError::Other(plan.preview.nothing_text().to_owned()));
    }
    Ok(changed)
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

/// The last checked plan with what it was made for.
struct Checked {
    uuid: String,
    old: PathBuf,
    new: PathBuf,
    plan: FolderPlan,
}

/// The checked plan may be applied without looking at the files again: same project and same folders. (Entries
/// that changed since are skipped by `apply_plan`.)
pub fn reusable(checked_for: (&str, &Path, &Path), uuid: &str, old: &Path, new: &Path) -> bool {
    checked_for.0 == uuid && checked_for.1 == old && checked_for.2 == new
}

#[derive(Default)]
struct State {
    /// The "not the same file" question: image, project it belongs to, chosen file.
    pending: Option<(ImageId, String, PathBuf)>,
    /// The plan of the last Check (what the preview showed), for the Relink button.
    checked: Option<Checked>,
    /// The context, for the answers of the worker threads (they arrive on the UI thread).
    ctx: Option<std::rc::Weak<RefCell<Ctx>>>,
    /// Number of the newest folder request; an older answer is dropped (the folders were edited or the window
    /// closed meanwhile).
    job: u64,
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
    // Only a folder scan that is really running blocks it (it works on a copy of the project and hands it
    // back); the quiet fingerprint check every few seconds does not.
    if crate::rename::running() {
        // A rename moves the very files a relink would point to: wait for it.
        return Some("A rename is running; relink when it has finished");
    }
    refusal(c.app.project.is_some(), c.folder_sync.progress.snapshot().is_some())
}

fn project_uuid(c: &Ctx) -> Option<String> {
    c.app.project.as_ref().map(|p| p.uuid().to_owned())
}

/// The project of `id` when that image is missing.
fn missing_tile(c: &Ctx, id: ImageId) -> Option<(ImageId, String)> {
    let p = c.app.project.as_ref()?;
    p.image(id).filter(|e| e.missing)?;
    Some((id, p.uuid().to_owned()))
}

/// Gallery context menu: "Locate file..." for the clicked tile. The file dialog runs without the context
/// borrowed (timers keep running while it is open).
pub fn locate_tile(ui: &MainWindow, ctx: &Shared, image: ImageId) {
    let (id, uuid, name, folder) = {
        let Ok(mut c) = ctx.try_borrow_mut() else { return };
        if let Some(why) = refused(&c) {
            return crate::graph_glue::say(ui, &mut c, why.to_owned());
        }
        let Some((id, uuid)) = missing_tile(&c, image) else {
            return crate::graph_glue::say(ui, &mut c, "That image is not missing".to_owned());
        };
        let e = c.app.project.as_ref().and_then(|p| p.image(id));
        (id, uuid, e.map(|e| e.file_name()).unwrap_or_default(), e.and_then(|e| e.path.parent().map(Path::to_path_buf)))
    };
    let mut dialog = rfd::FileDialog::new().set_title(format!("Locate {name}"));
    if let Some(dir) = folder.filter(|d| d.is_dir()) {
        dialog = dialog.set_directory(dir);
    }
    let Some(path) = dialog.pick_file() else { return };
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    try_locate(ui, &mut c, id, &uuid, &path, false);
}

/// Whether image `id` of project `uuid` can still be relinked: the same project is open and the file is still
/// missing (the dialog may have been open for a long time).
pub fn still_missing(project: Option<&Project>, uuid: &str, id: ImageId) -> Result<(), &'static str> {
    let Some(p) = project.filter(|p| p.uuid() == uuid) else { return Err("The project was switched while the dialog was open. Nothing was changed.") };
    if p.image(id).is_some_and(|e| e.missing) {
        Ok(())
    } else {
        Err("That image is not missing any more. Nothing was changed.")
    }
}

fn try_locate(ui: &MainWindow, c: &mut Ctx, id: ImageId, uuid: &str, path: &Path, force: bool) {
    if let Some(why) = refused(c) {
        return crate::graph_glue::say(ui, c, why.to_owned());
    }
    if let Err(why) = still_missing(c.app.project.as_ref(), uuid, id) {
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
            STATE.with(|s| s.borrow_mut().pending = Some((id, uuid.to_owned(), path.to_path_buf())));
            let g = ui.global::<RelinkUi>();
            g.set_mismatch_message(message.into());
            g.set_mismatch_path(path.display().to_string().into());
            g.set_mismatch_confirm(false);
            g.set_mismatch_open(true);
        }
        Err(RelinkError::Other(m)) => crate::graph_glue::say(ui, c, m),
    }
}

/// Gallery context menu: "Relink folder..." for the clicked tile.
pub fn open_folder(ui: &MainWindow, ctx: &Shared, image: ImageId) {
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    if let Some(why) = refused(&c) {
        return crate::graph_glue::say(ui, &mut c, why.to_owned());
    }
    let Some((id, _)) = missing_tile(&c, image) else {
        return crate::graph_glue::say(ui, &mut c, "That image is not missing".to_owned());
    };
    let old = c.app.project.as_ref().map(|p| old_folder_of(p, id)).unwrap_or_default();
    let g = ui.global::<RelinkUi>();
    g.set_old_folder(old.into());
    g.set_new_folder("".into());
    clear_preview(ui);
    g.set_folder_open(true);
}

/// The folder fields changed (or the window closed): any answer still on its way is dropped.
fn clear_preview(ui: &MainWindow) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.checked = None;
        s.job += 1;
    });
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Check,
    Apply,
}

/// Check and Relink: the plan looks at every file at the new place (size, hash), so it runs on a worker thread
/// from a copy of the project; the answer arrives in `plan_done`.
fn start_plan(ui: &MainWindow, ctx: &Shared, kind: Request) {
    let (old, new) = folders(ui);
    let g = ui.global::<RelinkUi>();
    if !new.is_dir() {
        g.set_folder_error("The new folder does not exist.".into());
        return;
    }
    let Ok(c) = ctx.try_borrow() else { return };
    if let Some(why) = refused(&c) {
        g.set_folder_error(why.into());
        return;
    }
    let Some(p) = c.app.project.as_ref() else { return };
    let (project, uuid) = (p.clone(), p.uuid().to_owned());
    drop(c);
    if kind == Request::Apply {
        // The Check already looked at every file: apply that plan (cheap, only the project's paths change).
        let again = STATE.with(|s| s.borrow_mut().checked.take().filter(|k| reusable((&k.uuid, &k.old, &k.new), &uuid, &old, &new)));
        if let Some(k) = again {
            return apply_now(ui, ctx, &uuid, &k.plan);
        }
    }
    let job = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.job += 1;
        s.job
    });
    g.set_folder_error("".into());
    g.set_preview_text(if kind == Request::Check { "Checking..." } else { "Relinking..." }.into());
    g.set_preview_good(false);
    g.set_preview_note("".into());
    g.set_can_apply(false);
    g.set_can_check(false);
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new().name("rawgraph-relink-plan".into()).spawn(move || {
        let plan = plan_folder(&project, &old, &new);
        let _ = weak.upgrade_in_event_loop(move |ui| plan_done(&ui, job, kind, &uuid, plan));
    });
    if spawned.is_err() {
        g.set_folder_error("Cannot start the background check".into());
        g.set_can_check(true);
    }
}

fn plan_done(ui: &MainWindow, job: u64, kind: Request, uuid: &str, plan: FolderPlan) {
    let Some(ctx) = STATE.with(|s| {
        let s = s.borrow();
        (s.job == job).then(|| s.ctx.as_ref().and_then(std::rc::Weak::upgrade)).flatten()
    }) else {
        return;
    };
    let g = ui.global::<RelinkUi>();
    g.set_can_check(true);
    g.set_preview_text(plan.preview.text().into());
    g.set_preview_good(plan.preview.good());
    g.set_preview_note(plan.preview.note().into());
    g.set_can_apply(plan.preview.can_apply());
    if kind == Request::Check {
        let (old, new) = folders(ui);
        STATE.with(|s| s.borrow_mut().checked = Some(Checked { uuid: uuid.to_owned(), old, new, plan }));
        return;
    }
    apply_now(ui, &ctx, uuid, &plan);
}

/// Applies a plan to the open project (UI thread; no file access).
fn apply_now(ui: &MainWindow, ctx: &Shared, uuid: &str, plan: &FolderPlan) {
    let g = ui.global::<RelinkUi>();
    let Ok(mut c) = ctx.try_borrow_mut() else {
        g.set_folder_error("The program was busy. Press Relink again.".into());
        return;
    };
    if let Some(why) = refused(&c) {
        g.set_folder_error(why.into());
        return;
    }
    if project_uuid(&c).as_deref() != Some(uuid) {
        g.set_folder_error("The project was switched meanwhile. Nothing was changed.".into());
        return;
    }
    let Some(p) = c.app.project.as_mut() else { return };
    match apply_plan(p, plan) {
        Ok(changed) => {
            after_change(ui, &mut c, &changed);
            g.set_folder_open(false);
            let new = folders(ui).1;
            crate::graph_glue::say(ui, &mut c, format!("Relinked {} file(s) to {}", changed.len(), new.display()));
        }
        Err(e) => g.set_folder_error(e.message().into()),
    }
}

pub fn install(ui: &MainWindow, ctx: &Shared) {
    STATE.with(|s| s.borrow_mut().ctx = Some(std::rc::Rc::downgrade(ctx)));
    let g = ui.global::<RelinkUi>();
    g.on_mismatch_use_anyway({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            let Some(ui) = w.upgrade() else { return };
            let pending = STATE.with(|s| s.borrow_mut().pending.take());
            ui.global::<RelinkUi>().set_mismatch_open(false);
            if let (Some((id, uuid, path)), Ok(mut c)) = (pending, c.try_borrow_mut()) {
                try_locate(&ui, &mut c, id, &uuid, &path, true);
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
                start_plan(&ui, &c, Request::Check);
            }
        }
    });
    g.on_folder_apply({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                start_plan(&ui, &c, Request::Apply);
            }
        }
    });
    g.on_folder_close({
        let w = ui.as_weak();
        move || {
            STATE.with(|s| s.borrow_mut().job += 1);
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

    fn folder_preview(p: &Project, old: &Path, new: &Path) -> FolderPreview {
        plan_folder(p, old, new).preview
    }

    fn relink_folder(p: &mut Project, old: &Path, new: &Path) -> Result<Vec<ImageId>, RelinkError> {
        let plan = plan_folder(p, old, new);
        apply_plan(p, &plan)
    }

    #[test]
    fn another_shooting_with_the_same_file_names_is_not_taken_for_the_moved_one() {
        let tmp = scratch("shooting");
        let (mut p, job, ids) = setup(&tmp);
        let other = tmp.join("other-shooting");
        std::fs::create_dir_all(&other).unwrap();
        // a: the real file moved. b: another size. c: same size, other content (a byte flipped at the start).
        std::fs::rename(job.join("a.png"), other.join("a.png")).unwrap();
        rawgraph_io::save_srgb8(&other.join("b.png"), 40, 30, &vec![200; 40 * 30 * 3], 90, true).unwrap();
        let mut bytes = std::fs::read(job.join("c.png")).unwrap();
        std::fs::remove_file(job.join("c.png")).unwrap();
        std::fs::remove_file(job.join("b.png")).unwrap();
        bytes[40] ^= 0xff;
        std::fs::write(other.join("c.png"), &bytes).unwrap();
        p.refresh_missing();
        let b_size = p.image(ids[1]).unwrap().file_size;
        assert_ne!(std::fs::metadata(other.join("b.png")).unwrap().len(), b_size, "test setup: b differs in size");
        assert_eq!(std::fs::metadata(other.join("c.png")).unwrap().len(), p.image(ids[2]).unwrap().file_size, "test setup: c has the same size");
        let plan = plan_folder(&p, &job, &other);
        assert_eq!(plan.preview, FolderPreview { missing_total: 3, missing_found: 1, also_moved: 0, different: 2 });
        assert!(plan.preview.note().contains("2 file(s) there have the same name"));
        assert_eq!(plan.moves.len(), 1);
        let changed = apply_plan(&mut p, &plan).unwrap();
        assert_eq!(changed, vec![ids[0]]);
        assert!(p.image(ids[1]).unwrap().missing && p.image(ids[2]).unwrap().missing, "the wrong files are not linked");
        // Only wrong files there: nothing to do, and the message says why.
        let only_wrong = plan_folder(&p, &job, &other);
        assert!(!only_wrong.preview.can_apply());
        let e = apply_plan(&mut p, &only_wrong).unwrap_err();
        assert!(e.message().contains("not the project's files"), "{}", e.message());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_checked_plan_is_reused_only_for_the_same_project_and_folders() {
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        assert!(reusable(("u", a, b), "u", a, b));
        assert!(!reusable(("u", a, b), "v", a, b));
        assert!(!reusable(("u", a, b), "u", b, a));
        assert!(!reusable(("u", a, b), "u", a, Path::new("/c")));
    }

    #[test]
    fn an_entry_that_changed_after_the_plan_is_left_alone() {
        let tmp = scratch("stale-plan");
        let (mut p, job, ids) = setup(&tmp);
        let new = tmp.join("archive");
        std::fs::create_dir_all(&new).unwrap();
        for n in ["a.png", "b.png"] {
            std::fs::rename(job.join(n), new.join(n)).unwrap();
        }
        p.refresh_missing();
        let plan = plan_folder(&p, &job, &new);
        assert_eq!(plan.moves.len(), 2);
        // Meanwhile a was relinked elsewhere.
        let elsewhere = tmp.join("elsewhere.png");
        std::fs::copy(new.join("a.png"), &elsewhere).unwrap();
        locate(&mut p, ids[0], &elsewhere, false).unwrap();
        let changed = apply_plan(&mut p, &plan).unwrap();
        assert_eq!(changed, vec![ids[1]]);
        assert!(p.image(ids[0]).unwrap().path.ends_with("elsewhere.png"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_dialog_that_stayed_open_cannot_relink_into_another_project_or_a_found_image() {
        let tmp = scratch("stillmissing");
        let (mut p, job, ids) = setup(&tmp);
        std::fs::remove_file(job.join("a.png")).unwrap();
        p.refresh_missing();
        let uuid = p.uuid().to_owned();
        assert_eq!(still_missing(Some(&p), &uuid, ids[0]), Ok(()));
        assert!(still_missing(Some(&p), &uuid, ids[1]).unwrap_err().contains("not missing any more"));
        assert!(still_missing(Some(&p), "another-project", ids[0]).unwrap_err().contains("switched"));
        assert!(still_missing(None, &uuid, ids[0]).is_err());
        let _ = std::fs::remove_dir_all(&tmp);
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
        assert_eq!(pre, FolderPreview { missing_total: 3, missing_found: 2, also_moved: 0, different: 0 });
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
