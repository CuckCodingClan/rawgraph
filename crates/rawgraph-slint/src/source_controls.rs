//! Controls extras that are not parameter rows: the Source folder card (folder, picker, image
//! count, include subfolders) and the one-line note of kinds whose editor is not implemented yet
//! (`controls::note`). The other node sections (LUT, Layer, Metadata Filter, Draw, Capture
//! EV, Lens / Merge notes, publish to group) are in `sections.rs`; the range table rules in
//! `ranges_logic.rs`. UI state is
//! `ControlsState`.

pub(crate) mod key_order;
pub(crate) mod ranges_logic;
pub(crate) mod sections;
mod stabilize;

pub use sections::after_row;

use rawgraph_core::source_picks::Picks;
use rawgraph_core::{ImageId, Mode, Node, NodeData, NodeId};
use slint::ComponentHandle;

use crate::app::App;
use crate::controls;
use crate::{Ctx, ControlsState, MainWindow, Shared};

/// What the Source card shows.
pub struct SourceView {
    pub name: String,
    pub path: String,
    pub count: String,
    pub has_folder: bool,
    /// The Source has data, so single images can be left out and files added.
    pub picks: bool,
    pub excluded: usize,
}

/// The folder of a Source (All values, whatever its mode) and whether the data is a legacy
/// "all project images" source (no folder data at all). The picks (excluded, extra files) do not
/// matter here.
pub fn folder_of(node: &Node) -> (Option<String>, bool) {
    let mut all = node.clone();
    all.mode = Mode::All;
    match all.data(ImageId(0)).and_then(NodeData::source_folder_str) {
        Some(f) if !f.is_empty() => (Some(f.to_owned()), false),
        Some(_) => (None, false),
        None => (None, true),
    }
}

/// Sets (or clears) the folder of a Source in its All values; excluded images and extra files stay.
pub fn write_folder(node: &mut Node, folder: Option<String>) -> bool {
    if !node.kind.is_source() {
        return false;
    }
    let mode = node.mode;
    node.mode = Mode::All;
    let folder = folder.unwrap_or_default();
    let data = match node.data(ImageId(0)) {
        Some(d) => d.with_source_folder(folder),
        None => NodeData::Folder(folder),
    };
    let ok = node.set_data(ImageId(0), Some(data));
    node.mode = mode;
    ok
}

/// The count line of the Source card: "12 images · 3 excluded · 2 added files".
pub fn count_line(folder_set: bool, legacy: bool, members: usize, excluded: usize, added: usize) -> String {
    if !folder_set && added == 0 {
        return controls::source_count_text(false, legacy, members);
    }
    let mut s = controls::source_count_text(true, false, members);
    if excluded > 0 {
        s.push_str(&format!(" \u{b7} {excluded} excluded"));
    }
    if added > 0 {
        s.push_str(&format!(" \u{b7} {added} added file{}", if added == 1 { "" } else { "s" }));
    }
    s
}

/// The one-line summary of a Source box: the folder name (" − 3" when 3 images are excluded,
/// " + 2" for 2 added files), "12 files" for a hand-made file list, "All images" without data.
pub fn source_summary(data: Option<&NodeData>) -> String {
    let Some((folder, excluded, extra)) = data.and_then(NodeData::source_parts) else { return "All images".to_owned() };
    let left_out = excluded.map_or(0, |e| e.len());
    if folder.is_empty() {
        if extra.is_empty() {
            return "All images".to_owned();
        }
        let live = extra.iter().filter(|p| !excluded.is_some_and(|e| e.contains(&rawgraph_core::normalize_path(p)))).count();
        return format!("{live} file{}", if live == 1 { "" } else { "s" });
    }
    let mut s = folder_name(folder);
    if left_out > 0 {
        s.push_str(&format!(" \u{2212} {left_out}"));
    }
    if !extra.is_empty() {
        s.push_str(&format!(" + {}", extra.len()));
    }
    s
}

/// The Source card's remove button: "Remove 15 missing images".
pub fn missing_label(n: usize) -> String {
    format!("Remove {n} missing image{}", if n == 1 { "" } else { "s" })
}

/// The inline confirmation of the remove button (removal is not undoable).
pub fn missing_question(n: usize) -> String {
    let (img, these) = if n == 1 { ("image", "this image") } else { ("images", "these images") };
    format!("Remove {n} missing {img} from the project? Ratings and edits of {these} are lost.")
}

thread_local! {
    /// The Source whose "Remove n missing images" waits for Remove / Cancel.
    static MISSING_CONFIRM: std::cell::Cell<Option<NodeId>> = const { std::cell::Cell::new(None) };
}

/// Last component of a folder path (`D:\Photos\Wedding` -> `Wedding`).
pub fn folder_name(folder: &str) -> String {
    let t = folder.trim_end_matches(['/', '\\']);
    t.rsplit(['/', '\\']).next().filter(|s| !s.is_empty()).unwrap_or(t).to_owned()
}

impl App {
    pub fn source_view(&self) -> Option<SourceView> {
        let node = self.graph()?.node(self.node?).filter(|n| n.kind.is_source())?;
        let (folder, legacy) = folder_of(node);
        let images = self.project.as_ref().map_or(&[][..], |p| p.images());
        let picks = Picks::of(node);
        let (members, excluded, added) = match &picks {
            Some(p) => {
                let c = p.counts(images.iter().map(|e| e.path.to_string_lossy().into_owned()));
                (c.members, c.excluded, p.extra.len())
            }
            None if legacy => (images.len(), 0, 0),
            None => (0, 0, 0),
        };
        let file_list = picks.as_ref().is_some_and(Picks::is_file_list);
        Some(SourceView {
            name: match &folder {
                Some(f) => folder_name(f),
                None if file_list => "Selected files".to_owned(),
                None => "Source".to_owned(),
            },
            path: folder.clone().unwrap_or_default(),
            count: count_line(folder.is_some(), legacy, members, excluded, added),
            has_folder: folder.is_some(),
            picks: picks.is_some(),
            excluded,
        })
    }

    /// Catalog images of the Source `id` whose file is missing, in catalog order: every image the
    /// Source lists (its folder, with subfolders when they are included, and its added files; an
    /// excluded image too, since the gallery shows it while the Source is selected). A legacy Source
    /// without data lists every image. Empty for other nodes.
    pub fn source_missing_ids(&self, id: NodeId) -> Vec<ImageId> {
        let (Some(p), Some(node)) = (self.project.as_ref(), self.graph().and_then(|g| g.node(id))) else { return Vec::new() };
        if !node.kind.is_source() {
            return Vec::new();
        }
        let picks = Picks::of(node);
        let legacy = picks.is_none() && folder_of(node).1;
        p.images()
            .iter()
            .filter(|e| e.missing)
            .filter(|e| match &picks {
                Some(picks) => picks.listed(&e.path.to_string_lossy()),
                None => legacy,
            })
            .map(|e| e.id)
            .collect()
    }

    /// The selected node is a Source whose images can be left out (it has data).
    pub fn source_has_picks(&self) -> bool {
        self.graph().zip(self.node).and_then(|(g, id)| g.node(id)).is_some_and(|n| n.kind.is_source() && n.all_data().is_some())
    }

    /// The picks of the selected Source.
    pub fn source_picks(&self) -> Option<Picks> {
        Picks::of(self.graph()?.node(self.node?)?)
    }

    /// Whether the file of `id` is excluded from the selected Source.
    pub fn is_excluded(&self, id: ImageId) -> bool {
        let (Some(p), Some(picks)) = (self.project.as_ref(), self.source_picks()) else { return false };
        p.image(id).is_some_and(|e| picks.is_excluded(&e.path.to_string_lossy()))
    }

    /// An excluded image the gallery lists dimmed: the selected Source leaves it out.
    pub fn shown_excluded(&self, id: ImageId) -> bool {
        self.is_excluded(id)
    }

    /// Catalog images of the selected Source that are excluded from it (listed by its folder or
    /// file list, left out by the user), in catalog order.
    pub fn excluded_ids(&self) -> Vec<ImageId> {
        let (Some(p), Some(picks)) = (self.project.as_ref(), self.source_picks()) else { return Vec::new() };
        if picks.excluded.is_empty() {
            return Vec::new();
        }
        p.images().iter().filter(|e| {
            let path = e.path.to_string_lossy();
            picks.listed(&path) && picks.is_excluded(&path)
        }).map(|e| e.id).collect()
    }

    /// Leaves the images out of the selected Source (`include == false`) or takes them back in:
    /// one graph edit. True when something changed.
    pub fn set_inclusion(&mut self, ids: &[ImageId], include: bool) -> bool {
        let Some(node_id) = self.node else { return false };
        let Some(p) = self.project.as_mut() else { return false };
        let paths: Vec<String> = ids.iter().filter_map(|i| p.image(*i)).map(|e| e.path.to_string_lossy().into_owned()).collect();
        let Some(node) = p.graph.node_mut(node_id).filter(|n| n.kind.is_source()) else { return false };
        let Some(mut picks) = Picks::of(node) else { return false };
        let refs = paths.iter().map(String::as_str);
        let changed = if include { picks.include(refs) } else { picks.exclude(refs) };
        if changed && picks.write(node) {
            self.touch();
            return true;
        }
        false
    }

    /// Takes every excluded image of the selected Source back in.
    pub fn include_all_again(&mut self) -> bool {
        let Some(node_id) = self.node else { return false };
        let Some(node) = self.project.as_mut().and_then(|p| p.graph.node_mut(node_id)).filter(|n| n.kind.is_source()) else { return false };
        let Some(mut picks) = Picks::of(node) else { return false };
        if picks.include_all() && picks.write(node) {
            self.touch();
            return true;
        }
        false
    }

    /// Adds files to the Source `id`: unsupported ones are skipped; files not in the project yet get
    /// a pending catalog entry (hash and metadata follow in the background, see
    /// `folder_sync::Worker::queue_files`); a file of the Source's folder that was excluded is
    /// included again, any other joins its file list. One graph edit.
    pub fn add_files_to_source(&mut self, id: NodeId, files: &[std::path::PathBuf]) -> Option<FileAdd> {
        let p = self.project.as_mut()?;
        p.graph.node(id).filter(|n| n.kind.is_source())?;
        let supported: Vec<std::path::PathBuf> = files.iter().filter(|f| rawgraph_io::is_supported(f)).cloned().collect();
        let entries = p.add_files_pending(&supported);
        let skipped = files.len() - entries.len();
        let paths: Vec<String> = entries.iter().map(|(path, _)| path.to_string_lossy().into_owned()).collect();
        let node = p.graph.node_mut(id)?;
        let mut picks = Picks::of(node).unwrap_or_default();
        let done = picks.add_files(&paths);
        if done.added + done.reincluded > 0 {
            picks.write(node);
        }
        let ids = entries.iter().map(|(_, i)| *i).collect();
        // New catalog entries change the project too.
        if !entries.is_empty() || done.added + done.reincluded > 0 {
            self.touch();
        }
        Some(FileAdd { added: done.added, reincluded: done.reincluded, skipped, ids })
    }

    /// Chooses (or clears) the folder; the sync worker discovers it asynchronously.
    pub fn set_source_folder(&mut self, folder: Option<String>) -> bool {
        let Some(id) = self.node else { return false };
        self.set_source_folder_for(id, folder)
    }

    pub fn set_source_folder_for(&mut self, id: rawgraph_core::NodeId, folder: Option<String>) -> bool {
        let Some(p) = self.project.as_mut() else { return false };
        if !p.graph.node_mut(id).is_some_and(|n| write_folder(n, folder.clone())) {
            return false;
        }
        self.touch();
        true
    }
}

/// What adding files to a Source did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FileAdd {
    pub added: usize,
    pub reincluded: usize,
    /// Not images (or not readable): left out.
    pub skipped: usize,
    /// Catalog ids of the accepted files (their hash and metadata may still be pending).
    pub ids: Vec<ImageId>,
}

/// Status text of an add: "Added 3 files · 1 file skipped (not images)".
pub fn files_message(r: &FileAdd) -> String {
    let plural = |n: usize| if n == 1 { "file" } else { "files" };
    let mut parts = Vec::new();
    if r.added > 0 {
        parts.push(format!("Added {} {} to the Source", r.added, plural(r.added)));
    }
    if r.reincluded > 0 {
        parts.push(format!("{} {} included again", r.reincluded, plural(r.reincluded)));
    }
    if r.skipped > 0 {
        parts.push(format!("{} {} skipped (not images)", r.skipped, plural(r.skipped)));
    }
    parts.join(" \u{b7} ")
}

/// Adds files to the Source `node` (dropped or chosen): catalog, background indexing, one undo
/// step and the status line. True when the Source changed.
pub fn add_files(ui: &MainWindow, c: &mut Ctx, node: NodeId, files: &[std::path::PathBuf]) -> bool {
    let Some(r) = c.app.add_files_to_source(node, files) else { return false };
    c.folder_sync.queue_files(&r.ids);
    if let Some(p) = c.app.project.as_ref() {
        c.provider.set_images(p.images());
    }
    let text = files_message(&r);
    if !text.is_empty() {
        crate::graph_glue::say(ui, c, text);
    }
    r.added + r.reincluded > 0
}

/// Extensions of the "Add files…" dialog: every RAW and rendered format the app reads.
fn image_extensions() -> Vec<&'static str> {
    rawgraph_io::RAW_EXTENSIONS.iter().chain(rawgraph_io::RENDERED_EXTENSIONS).copied().collect()
}

pub(crate) fn folder_of_recursive(node: &Node) -> bool {
    let mut all = node.clone();
    all.mode = Mode::All;
    all.toggle("subfolders", ImageId(0))
}

/// Pushes the Source card and the note of the selected node.
pub fn refresh(ui: &MainWindow, app: &App) {
    let s = ui.global::<ControlsState>();
    match app.source_view() {
        Some(v) => {
            s.set_source_shown(true);
            s.set_source_name(v.name.into());
            s.set_source_path(v.path.into());
            s.set_source_count(v.count.into());
            s.set_source_has_folder(v.has_folder);
            s.set_source_recursive(app.graph().zip(app.node).and_then(|(g, id)| g.node(id)).is_some_and(folder_of_recursive));
            s.set_source_picks(v.picks);
            s.set_source_has_excluded(v.excluded > 0);
            let missing = app.node.map_or(0, |id| app.source_missing_ids(id).len());
            let confirm = missing > 0 && MISSING_CONFIRM.with(std::cell::Cell::get).is_some_and(|id| app.node == Some(id));
            s.set_source_missing(i32::try_from(missing).unwrap_or(i32::MAX));
            s.set_source_missing_label(missing_label(missing).into());
            s.set_source_missing_confirm(confirm);
            s.set_source_missing_question(missing_question(missing).into());
            s.set_source_order(app.graph().zip(app.node).and_then(|(g, id)| g.node(id)).map_or(0, |n| { let mut n = n.clone(); n.mode = rawgraph_core::Mode::All; n.choice("order", rawgraph_core::ImageId(0)) as i32 }));
        }
        None => s.set_source_shown(false),
    }
    let note = app.node.and_then(|id| app.graph()?.node(id)).filter(|n| n.group().is_none()).and_then(|n| controls::note(n.kind));
    s.set_note(note.unwrap_or("").into());
    crate::export_nodes::refresh(ui, app);
    crate::meta_node::refresh(ui, app);
    sections::refresh(ui, app);
    stabilize::refresh(ui, app);
}

fn after_change(ui: &MainWindow, c: &mut Ctx) {
    crate::graph_glue::graph_edited(ui, c);
    crate::refresh_gallery(ui, c);
    crate::refresh_params(ui, &c.app);
    crate::request_render(c);
}

pub fn wire(ui: &MainWindow, ctx: &Shared) {
    sections::wire(ui, ctx);
    stabilize::wire(ui, ctx);
    let s = ui.global::<ControlsState>();
    s.set_file_manager(crate::open_path::file_manager_name(std::env::consts::OS).into());
    s.on_source_open_folder({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let dir = std::path::PathBuf::from(ui.global::<ControlsState>().get_source_path().as_str());
            let result = crate::open_path::open_folder(&dir);
            if let Some(msg) = crate::open_path::open_message(&dir, &result) {
                ui.set_status(msg.into());
            }
        }
    });
    s.on_source_pick({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let Some(dir) = rfd::FileDialog::new().set_title("Choose the Source folder").pick_folder() else { return };
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            if c.app.set_source_folder(Some(dir.to_string_lossy().into_owned())) {
                after_change(&ui, &mut c);
            }
        }
    });
    s.on_source_add_files({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            // The dialog must not run while the context is borrowed.
            let Some(files) = rfd::FileDialog::new()
                .set_title("Add image files to the Source")
                .add_filter("Images", &image_extensions())
                .pick_files()
            else {
                return;
            };
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            let Some(node) = c.app.node else { return };
            if add_files(&ui, &mut c, node, &files) {
                after_change(&ui, &mut c);
            }
        }
    });
    s.on_source_include_all({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            if c.app.include_all_again() {
                after_change(&ui, &mut c);
            }
        }
    });
    s.on_source_clear({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            if c.app.set_source_folder(None) {
                after_change(&ui, &mut c);
            }
        }
    });
    // "Remove n missing images": asks first (catalog removal is not an undo step).
    s.on_source_remove_missing({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) else { return };
            MISSING_CONFIRM.with(|m| m.set(c.app.node));
            refresh(&ui, &c.app);
        }
    });
    s.on_source_remove_missing_cancel({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let (Some(ui), Ok(c)) = (weak.upgrade(), ctx.try_borrow()) else { return };
            MISSING_CONFIRM.with(|m| m.set(None));
            refresh(&ui, &c.app);
        }
    });
    s.on_source_remove_missing_yes({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            let asked = MISSING_CONFIRM.with(std::cell::Cell::take);
            let Some(node) = c.app.node.filter(|n| asked == Some(*n)) else {
                refresh(&ui, &c.app);
                return;
            };
            // The missing images as they are now (a folder check may have found some again).
            let ids = c.app.source_missing_ids(node);
            if crate::gallery_glue::remove_images(&ui, &mut c, &ids, true) == 0 {
                refresh(&ui, &c.app);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::{Graph, NodeKind};

    #[test]
    fn folder_round_trips_through_the_all_values_and_names_the_last_part() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let n = g.node_mut(id).unwrap();
        assert!(write_folder(n, Some("D:\\Photos\\Wedding\\".to_owned())));
        assert_eq!(folder_of(n).0.as_deref(), Some("D:\\Photos\\Wedding\\"));
        assert_eq!(folder_name("D:\\Photos\\Wedding\\"), "Wedding");
        assert_eq!(folder_name("/a/b/c"), "c");
        assert!(write_folder(n, None));
        assert_eq!(folder_of(n), (None, false), "cleared: no folder, not legacy");
        let other = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        assert!(!write_folder(g.node_mut(other).unwrap(), Some("x".to_owned())));
    }

    #[test]
    fn choosing_a_folder_keeps_the_picks() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let n = g.node_mut(id).unwrap();
        let mut p = Picks::of_files(vec!["D:/x/a.jpg".into()]);
        p.excluded.insert(rawgraph_core::normalize_path("D:/y/b.jpg"));
        assert!(p.write(n));
        assert!(write_folder(n, Some("D:/y".into())));
        let after = Picks::of(n).unwrap();
        assert_eq!((after.folder.as_str(), after.extra.len(), after.excluded.len()), ("D:/y", 1, 1));
        assert!(write_folder(n, None));
        assert!(Picks::of(n).unwrap().is_file_list(), "clearing the folder leaves the file list");
    }

    #[test]
    fn summary_text_of_a_source_box() {
        let folder = |f: &str| NodeData::Folder(f.to_owned());
        assert_eq!(source_summary(None), "All images");
        assert_eq!(source_summary(Some(&folder(""))), "All images");
        assert_eq!(source_summary(Some(&folder("D:\\Photos\\Wedding\\"))), "Wedding");
        let set = |f: &str, ex: &[&str], extra: &[&str]| NodeData::source(f.to_owned(), ex.iter().map(|p| rawgraph_core::normalize_path(p)).collect(), extra.iter().map(|p| (*p).to_owned()).collect());
        assert_eq!(source_summary(Some(&set("D:/Photos/Wedding", &["D:/Photos/Wedding/a.jpg", "D:/Photos/Wedding/b.jpg", "D:/Photos/Wedding/c.jpg"], &[]))), "Wedding \u{2212} 3");
        assert_eq!(source_summary(Some(&set("D:/Photos/Wedding", &[], &["E:/x.jpg"]))), "Wedding + 1");
        let files: Vec<String> = (0..12).map(|i| format!("D:/f/{i}.jpg")).collect();
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        assert_eq!(source_summary(Some(&set("", &[], &refs))), "12 files");
        assert_eq!(source_summary(Some(&set("", &[], &refs[..1]))), "1 file");
        assert_eq!(source_summary(Some(&set("", &["D:/f/0.jpg"], &refs[..3]))), "2 files", "excluded files are not counted");
    }

    #[test]
    fn card_count_line_and_status_message() {
        assert_eq!(count_line(true, false, 12, 0, 0), "12 images");
        assert_eq!(count_line(true, false, 12, 3, 2), "12 images \u{b7} 3 excluded \u{b7} 2 added files");
        assert_eq!(count_line(true, false, 1, 0, 1), "1 image \u{b7} 1 added file");
        assert_eq!(count_line(false, false, 5, 0, 5), "5 images \u{b7} 5 added files", "a file list has no folder");
        assert_eq!(count_line(false, true, 9, 0, 0), "All project images (legacy)");
        assert_eq!(count_line(false, false, 0, 0, 0), "No folder selected");
        let r = FileAdd { added: 3, reincluded: 1, skipped: 2, ids: vec![] };
        assert_eq!(files_message(&r), "Added 3 files to the Source \u{b7} 1 file included again \u{b7} 2 files skipped (not images)");
        assert_eq!(files_message(&FileAdd { skipped: 1, ..Default::default() }), "1 file skipped (not images)");
    }
}
