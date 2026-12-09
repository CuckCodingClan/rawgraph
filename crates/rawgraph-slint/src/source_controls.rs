//! Controls extras that are not parameter rows: the Source folder card (folder, picker, image
//! count, include subfolders) and the one-line note of kinds whose egui editor is not ported yet
//! (`controls::note`). The other node sections (LUT, Layer, Metadata Filter / Split, Draw, Capture
//! EV, Lens / Merge notes, publish to group) are in `sections.rs`; the range table rules in
//! `ranges_logic.rs`. Ported from `rawgraph-app/src/node_ui.rs::source_section`. UI state is
//! `ControlsState`.

mod ranges_logic;
pub(crate) mod sections;
mod stabilize;

pub use sections::after_row;

use rawgraph_core::graph::path_in_folder;
use rawgraph_core::{ImageId, Mode, Node, NodeData};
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
}

/// The folder of a Source (All values, whatever its mode) and whether the data is a legacy
/// "all project images" source (no folder data at all).
pub fn folder_of(node: &Node) -> (Option<String>, bool) {
    let mut all = node.clone();
    all.mode = Mode::All;
    match all.data(ImageId(0)) {
        Some(NodeData::Folder(f)) if !f.is_empty() => (Some(f.clone()), false),
        Some(NodeData::Folder(_)) => (None, false),
        _ => (None, true),
    }
}

/// Sets (or clears) the folder of a Source in its All values.
pub fn write_folder(node: &mut Node, folder: Option<String>) -> bool {
    if !node.kind.is_source() {
        return false;
    }
    let mode = node.mode;
    node.mode = Mode::All;
    let ok = node.set_data(ImageId(0), Some(NodeData::Folder(folder.unwrap_or_default())));
    node.mode = mode;
    ok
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
        let recursive = {
            let mut all = node.clone();
            all.mode = Mode::All;
            all.toggle("subfolders", ImageId(0))
        };
        let images = self.project.as_ref().map_or(&[][..], |p| p.images());
        let count = match &folder {
            Some(f) => images.iter().filter(|e| path_in_folder(&e.path.to_string_lossy(), f, recursive)).count(),
            None if legacy => images.len(),
            None => 0,
        };
        Some(SourceView {
            name: folder.as_deref().map_or_else(|| "Source".to_owned(), folder_name),
            path: folder.clone().unwrap_or_default(),
            count: controls::source_count_text(folder.is_some(), legacy, count),
            has_folder: folder.is_some(),
        })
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
    s.on_source_clear({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            if c.app.set_source_folder(None) {
                after_change(&ui, &mut c);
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
}
