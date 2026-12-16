//! Top menu bar: the entry table, and ONE dispatcher for the `menu-action(id)`
//! callback of the window. Entries without a Slint implementation are listed greyed out (never a silent no-op).
//! The table and the id -> `Action` mapping are pure, so a test checks that every enabled id has a handler.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::graph_glue;
use crate::layout::{LayoutState, PanelLayout, Panel};
use crate::workspaces::{self, Cmd};
use crate::{Shared, MainWindow, TopMenu, TopMenuItem};

/// What a menu entry does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Runs the `Action` its id maps to.
    Action,
    /// Same, and shows a mark while its panel / window is on.
    Check,
    /// Not implemented in the Slint app yet: shown greyed, cannot be activated.
    #[allow(dead_code)]
    Disabled,
    Separator,
}

#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub id: &'static str,
    pub label: &'static str,
    pub shortcut: &'static str,
    pub kind: Kind,
}

pub struct Menu {
    pub title: &'static str,
    pub items: &'static [Item],
}

const fn act(id: &'static str, label: &'static str, shortcut: &'static str) -> Item {
    Item { id, label, shortcut, kind: Kind::Action }
}
const fn check(id: &'static str, label: &'static str) -> Item {
    Item { id, label, shortcut: "", kind: Kind::Check }
}
/// Not implemented in the Slint app yet: shown greyed, cannot be activated. (No entry uses it at
/// the moment; it stays for the next placeholder.)
#[allow(dead_code)]
const fn off(id: &'static str, label: &'static str, shortcut: &'static str) -> Item {
    Item { id, label, shortcut, kind: Kind::Disabled }
}
const SEP: Item = Item { id: "", label: "", shortcut: "", kind: Kind::Separator };

pub static MENUS: &[Menu] = &[
    // The app menu (the first title, bold): what used to be Help, Settings and Quit.
    Menu {
        title: "RawGraph",
        items: &[
            act("help.about", "About RawGraph", ""),
            act("help.shortcuts", "Keyboard shortcuts", ""),
            SEP,
            act("view.settings", "Settings…", ""),
            SEP,
            act("file.quit", "Quit", "Ctrl+Q"),
        ],
    },
    Menu {
        title: "File",
        items: &[
            act("file.new-project", "New project", "Ctrl+N"),
            act("project-library", "Project library…", ""),
            act("file.save", "Save", "Ctrl+S"),
            SEP,
            act("file.open-folder", "Open folder…", "Ctrl+Shift+O"),
            act("file.import-graph", "Import graph…", ""),
            act("file.export-graph", "Export graph…", ""),
            act("file.import-xmp", "Import ratings and keywords from XMP…", ""),
            act("file.recovery", "Recover unsaved projects…", ""),
            act("file.export", "Export…", "Ctrl+E"),
            act("file.run-export", "Run Export nodes…", ""),
            act("file.rename-files", "Rename files…", ""),
            act("file.undo-rename", "Undo last rename", ""),
            act("file.demo", "Open demo images", ""),
            act("file.clear-thumbs", "Clear thumbnail cache…", ""),
        ],
    },
    Menu {
        title: "Edit",
        items: &[
            act("edit.undo", "Undo", "Ctrl+Z"),
            act("edit.redo", "Redo", "Ctrl+Y"),
            SEP,
            act("edit.cut", "Cut", "Ctrl+X"),
            act("edit.copy", "Copy", "Ctrl+C"),
            act("edit.paste", "Paste", "Ctrl+V"),
            SEP,
            act("edit.select-all", "Select all nodes", "Ctrl+A"),
            act("edit.delete", "Delete selected nodes", "Del"),
            act("edit.delete-keep", "Delete, keep connections", "Backspace"),
            SEP,
            act("edit.history", "History…", ""),
        ],
    },
    Menu {
        title: "Graph",
        items: &[
            act("graph.group", "Group selection", "Ctrl+G"),
            act("graph.ungroup", "Ungroup", "Ctrl+Shift+G"),
            act("graph.open-group", "Open group", "Enter"),
            act("graph.up", "Up one level", "Esc"),
            act("graph.bypass", "Bypass / enable selection", "Ctrl+D"),
            SEP,
            act("graph.align-h", "Align selected horizontally", "Shift+H"),
            act("graph.align-v", "Align selected vertically", "Shift+V"),
            act("graph.distribute-h", "Distribute selected horizontally", ""),
            act("graph.distribute-v", "Distribute selected vertically", ""),
            SEP,
            act("graph.save-macro", "Save group as custom node…", ""),
            act("graph.save-recipe", "Save selection as recipe…", ""),
            act("graph.recipes", "Recipes (insert, manage)…", ""),
            SEP,
            act("graph.frame-all", "Frame all nodes", "F"),
            act("graph.view-selected", "View selected node", "V"),
        ],
    },
    Menu {
        title: "View",
        items: &[
            check("view.gallery", "Gallery"),
            check("view.controls", "Controls"),
            check("view.metadata", "Metadata"),
            check("view.scopes", "Scopes"),
            // The Stats panel (#161; formerly Timeline): the id keeps its old name for saved layouts.
            check("view.timeline", "Stats"),
            act("view.exposure-graph", "Exposure graph", ""),
            SEP,
            act("view.ws.single", "Workspace: Single", "Ctrl+Alt+1"),
            act("view.ws.dual", "Workspace: Dual", "Ctrl+Alt+2"),
            act("view.ws.dual-scopes", "Workspace: Dual + Scopes", "Ctrl+Alt+3"),
            act("view.ws.dual-scopes-clean", "Workspace: Dual + Scopes + Clean Feed", "Ctrl+Alt+4"),
            act("view.ws.clean-feed", "Workspace: Clean Feed only", "Ctrl+Alt+5"),
            act("view.ws.save", "Save workspace…", ""),
            act("view.ws.manage", "Manage workspaces…", ""),
            SEP,
            Item { id: "view.scopes-window", label: "Scopes window", shortcut: "Ctrl+Shift+K", kind: Kind::Check },
            Item { id: "view.viewer-window", label: "Detached viewer", shortcut: "Ctrl+Shift+D", kind: Kind::Check },
            Item { id: "view.clean-feed", label: "Clean feed (default display)", shortcut: "Ctrl+Shift+C", kind: Kind::Check },
            act("view.compare", "Compare (split / side by side / off)", "C"),
            act("view.compare-split", "Compare: split view", ""),
            act("view.compare-side", "Compare: side by side", ""),
            act("view.set-reference", "Set viewed image as reference", ""),
            act("view.fit", "Fit", "Ctrl+0"),
            Item { id: "view.mask-overlay", label: "Show mask overlay", shortcut: "M", kind: Kind::Check },
            check("view.missing-only", "Show missing files only"),
            SEP,
            act("view.reset-layout", "Reset layout", ""),
            Item { id: "view.fullscreen", label: "Full screen", shortcut: "F11", kind: Kind::Check },
        ],
    },
    Menu {
        title: "Library",
        items: &[
            act("project-library", "Project library…", ""),
            act("library.scan-report", "Last scan report", ""),
        ],
    },
];

/// Every command the menu can run. `run` matches it exhaustively, so a new variant needs a handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    NewProject,
    ProjectLibrary,
    Save,
    Export,
    Quit,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Delete,
    DeleteKeep,
    Group,
    Ungroup,
    OpenGroup,
    UpOneLevel,
    Bypass,
    FrameAll,
    TogglePanel(Panel),
    CleanFeed,
    MissingOnly,
    MaskOverlay,
    ResetLayout,
    FullScreen,
    Workspace(Cmd),
    Settings,
    Shortcuts,
    About,
    RunExport,
    ExposureGraph,
    ImportXmp,
    History,
    Recovery,
    RenameFiles,
    UndoRename,
    Compare,
    CompareSplit,
    CompareSide,
    SetReference,
    SaveRecipe,
    SaveCustomNode,
    Recipes,
    OpenFolder,
    ImportGraph,
    ExportGraph,
    OpenDemo,
    ClearThumbs,
    ScanReport,
    ViewSelected,
    Fit,
    Arrange(crate::graph_edit::Arrange),
}

/// The pure dispatch table: menu id -> command (`None` for disabled or unknown ids).
pub fn parse(id: &str) -> Option<Action> {
    Some(match id {
        "file.new-project" => Action::NewProject,
        "project-library" => Action::ProjectLibrary,
        "file.save" => Action::Save,
        "file.export" => Action::Export,
        "file.quit" => Action::Quit,
        "edit.undo" => Action::Undo,
        "edit.redo" => Action::Redo,
        "edit.cut" => Action::Cut,
        "edit.copy" => Action::Copy,
        "edit.paste" => Action::Paste,
        "edit.select-all" => Action::SelectAll,
        "edit.delete" => Action::Delete,
        "edit.delete-keep" => Action::DeleteKeep,
        "graph.group" => Action::Group,
        "graph.ungroup" => Action::Ungroup,
        "graph.open-group" => Action::OpenGroup,
        "graph.up" => Action::UpOneLevel,
        "graph.bypass" => Action::Bypass,
        "graph.frame-all" => Action::FrameAll,
        "graph.align-h" => Action::Arrange(crate::graph_edit::Arrange::AlignH),
        "graph.align-v" => Action::Arrange(crate::graph_edit::Arrange::AlignV),
        "graph.distribute-h" => Action::Arrange(crate::graph_edit::Arrange::DistributeH),
        "graph.distribute-v" => Action::Arrange(crate::graph_edit::Arrange::DistributeV),
        "view.gallery" => Action::TogglePanel(Panel::Gallery),
        "view.controls" => Action::TogglePanel(Panel::Controls),
        "view.metadata" => Action::TogglePanel(Panel::Metadata),
        "view.scopes" => Action::TogglePanel(Panel::Scopes),
        "view.timeline" => Action::TogglePanel(Panel::Timeline),
        "view.clean-feed" => Action::CleanFeed,
        "view.missing-only" => Action::MissingOnly,
        "view.mask-overlay" => Action::MaskOverlay,
        "view.reset-layout" => Action::ResetLayout,
        "view.settings" => Action::Settings,
        "view.fullscreen" => Action::FullScreen,
        "help.shortcuts" => Action::Shortcuts,
        "help.about" => Action::About,
        "file.run-export" => Action::RunExport,
        "view.exposure-graph" => Action::ExposureGraph,
        "file.import-xmp" => Action::ImportXmp,
        "edit.history" => Action::History,
        "file.recovery" => Action::Recovery,
        "file.rename-files" => Action::RenameFiles,
        "file.undo-rename" => Action::UndoRename,
        "view.compare" => Action::Compare,
        "view.compare-split" => Action::CompareSplit,
        "view.compare-side" => Action::CompareSide,
        "view.set-reference" => Action::SetReference,
        "graph.save-recipe" => Action::SaveRecipe,
        "graph.save-macro" => Action::SaveCustomNode,
        "graph.recipes" => Action::Recipes,
        "file.open-folder" => Action::OpenFolder,
        "file.import-graph" => Action::ImportGraph,
        "file.export-graph" => Action::ExportGraph,
        "file.demo" => Action::OpenDemo,
        "file.clear-thumbs" => Action::ClearThumbs,
        "library.scan-report" => Action::ScanReport,
        "graph.view-selected" => Action::ViewSelected,
        "view.fit" => Action::Fit,
        _ => return workspaces::parse_menu(id).map(Action::Workspace),
    })
}

const ROW_H: f32 = 26.0;
const SEP_H: f32 = 9.0;

/// Label, id prefix and the (label, selected) choices of one window's display submenu.
pub type DisplayChoices = (String, String, Vec<(String, bool, bool)>);

/// What changes while the program runs: the saved workspaces, the active one and the display choices of the windows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dynamic {
    pub saved: Vec<String>,
    /// Slug of the preset or name of the saved workspace the current layout equals.
    pub active: Option<String>,
    /// Per open window: its name, the id prefix and the choices (label, checked); the first is "Automatic".
    pub displays: Vec<DisplayChoices>,
}

fn row(id: String, label: String, shortcut: &str, check: bool) -> TopMenuItem {
    TopMenuItem { id: id.into(), label: label.into(), shortcut: shortcut.into(), enabled: true, separator: false, check, marked: false }
}

/// The menus as the window shows them. The current workspace and display choices are `marked` (a drawn dot,
/// never a check-mark glyph in the label: the UI font has none).
fn build(dynamic: &Dynamic) -> Vec<TopMenu> {
    MENUS
        .iter()
        .map(|m| {
            let mut entries: Vec<TopMenuItem> = Vec::new();
            for i in m.items {
                let mut e = TopMenuItem {
                    id: i.id.into(),
                    label: i.label.into(),
                    shortcut: i.shortcut.into(),
                    enabled: matches!(i.kind, Kind::Action | Kind::Check),
                    separator: i.kind == Kind::Separator,
                    check: i.kind == Kind::Check,
                    marked: false,
                };
                if let Some(slug) = i.id.strip_prefix("view.ws.") {
                    e.marked = dynamic.active.as_deref() == Some(slug);
                }
                entries.push(e);
                if m.title == "View" {
                    if i.id == "view.ws.clean-feed" {
                        for name in &dynamic.saved {
                            let mut entry = row(format!("view.wsuser.{name}"), format!("Workspace: {name}"), "", false);
                            entry.marked = dynamic.active.as_deref() == Some(name.as_str());
                            entries.push(entry);
                        }
                    }
                    if i.id == "view.viewer-window" {
                        for (window, prefix, choices) in &dynamic.displays {
                            for (n, (label, on, enabled)) in choices.iter().enumerate() {
                                let key = if n == 0 { "auto".to_owned() } else { (n - 1).to_string() };
                                let mut entry = row(format!("view.disp.{prefix}.{key}"), format!("{window} display: {label}"), "", false);
                                entry.enabled = *enabled;
                                entry.marked = *on;
                                entries.push(entry);
                            }
                        }
                    }
                }
            }
            let height = 10.0 + entries.iter().map(|e| if e.separator { SEP_H } else { ROW_H }).sum::<f32>();
            TopMenu { title: m.title.into(), entries: ModelRc::new(VecModel::from(entries)), height }
        })
        .collect()
}

/// Shows the menus with the current saved workspaces and display choices.
pub fn rebuild(ui: &MainWindow, dynamic: &Dynamic) {
    ui.set_menus(ModelRc::new(VecModel::from(build(dynamic))));
}

/// Shows the menus and routes `menu-action` to `run`.
pub fn install(ui: &MainWindow, ctx: Shared, layout: Rc<RefCell<LayoutState>>, path: PathBuf) {
    rebuild(ui, &Dynamic::default());
    let weak = ui.as_weak();
    ui.on_menu_action(move |id: SharedString| {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(dynamic) = workspaces::parse_dynamic(id.as_str()) {
            workspaces::run_dynamic(&ui, dynamic);
            return;
        }
        let Some(action) = parse(id.as_str()) else { return };
        run(&ui, &ctx, &layout, &path, action);
    });
}

/// Keeps the project manager's list current (the new project appears in it).
fn show_projects(ui: &MainWindow, c: &crate::Ctx) {
    crate::projects::refresh(ui, c);
}

fn run(ui: &MainWindow, ctx: &Shared, layout: &Rc<RefCell<LayoutState>>, path: &std::path::Path, action: Action) {
    // The project picker has its own handler (it borrows the context): call it before borrowing here.
    if action == Action::ProjectLibrary {
        ui.invoke_show_picker();
        return;
    }
    if action == Action::CleanFeed {
        if ui.get_feed_open() {
            ui.invoke_feed_close();
        } else {
            ui.invoke_feed_select("".into());
        }
        return;
    }
    if let Action::Workspace(cmd) = action {
        workspaces::run_command(ui, cmd);
        return;
    }
    if action == Action::Settings {
        ui.global::<crate::SettingsState>().set_open(true);
        return;
    }
    if action == Action::Shortcuts {
        crate::shortcuts::open(ui);
        return;
    }
    if action == Action::FullScreen {
        crate::titlebar::toggle_fullscreen(ui);
        return;
    }
    // About opens the build dialog; it needs no project (nor the context).
    if action == Action::About {
        crate::about::open(ui);
        return;
    }
    // Quitting while a rename runs: it is stopped first, the application is quit by the next request.
    // Same path as the window's close request (unsaved changes flushed, rename stopped, feed shut down).
    if action == Action::Quit {
        crate::titlebar::request_close(ui);
        return;
    }
    // Opens the dialog, which borrows the context itself.
    if action == Action::RunExport {
        crate::export_nodes::open(ui, ctx, None);
        return;
    }
    if action == Action::ExposureGraph {
        crate::timelapse::toggle_graph(ui, ctx);
        return;
    }
    if action == Action::ImportXmp {
        crate::xmp::open(ui);
        return;
    }
    if action == Action::Recovery {
        crate::recovery::reopen(ui);
        return;
    }
    // The window reads the project itself.
    if action == Action::History {
        crate::revisions::open(ui, ctx);
        return;
    }
    // File dialogs and windows of src/file_cmds.rs: they borrow the context themselves (never
    // while a native dialog is open).
    match action {
        Action::OpenFolder => return crate::file_cmds::open_folder(ui, ctx),
        Action::ImportGraph => return crate::file_cmds::import_graph(ui, ctx),
        Action::ExportGraph => return crate::file_cmds::export_graph(ui, ctx),
        Action::OpenDemo => return crate::file_cmds::open_demo(ui),
        Action::ClearThumbs => return crate::file_cmds::open_clear_thumbs(ui),
        Action::ScanReport => return crate::file_cmds::open_report(ui, ctx),
        Action::Fit => return crate::file_cmds::fit_viewer(ui),
        _ => {}
    }
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    let c = &mut *c;
    match action {
        Action::ProjectLibrary | Action::CleanFeed | Action::Workspace(_) | Action::Settings | Action::Shortcuts | Action::RunExport | Action::ImportXmp | Action::History | Action::Recovery | Action::ExposureGraph | Action::FullScreen | Action::About | Action::Quit => {}
        Action::OpenFolder | Action::ImportGraph | Action::ExportGraph | Action::OpenDemo | Action::ClearThumbs | Action::ScanReport | Action::Fit => {}
        Action::ViewSelected => match c.graph.sel.primary() {
            Some(id) => graph_glue::view_node(ui, c, id),
            None => graph_glue::say(ui, c, "Select a node to view".into()),
        },
        Action::SaveRecipe => crate::recipes::open_save(ui, c),
        Action::SaveCustomNode => crate::recipes::open_save_node(ui, c),
        Action::Recipes => crate::recipes::open_manage(ui, c),
        Action::Export => crate::export::open(ui, c),
        Action::RenameFiles => crate::rename::open(ui, c),
        Action::UndoRename => crate::rename::undo_command(ui, c),
        Action::Compare => crate::compare::cycle(ui),
        Action::CompareSplit => crate::compare::choose(ui, crate::compare::Mode::Split),
        Action::CompareSide => crate::compare::choose(ui, crate::compare::Mode::Side),
        Action::SetReference => crate::compare::set_reference_viewed(ui, c),
        Action::MissingOnly => crate::gallery_glue::toggle_missing_only(ui, c),
        Action::MaskOverlay => crate::overlay::toggle(ui, c),
        Action::NewProject => {
            if let Some(why) = crate::rename::running_reason() {
                return ui.set_status(why.into());
            }
            if let Err(e) = c.app.flush() {
                return ui.set_status(e.into());
            }
            let name = format!("Project {}", c.app.list().map_or(0, |l| l.len()) + 1);
            let opened = c.app.library.create(&name).map_err(|e| e.to_string()).and_then(|p| c.app.open(p.uuid(), &name));
            match opened {
                Ok(()) => {
                    crate::show_project(ui, c);
                    show_projects(ui, c);
                    graph_glue::say(ui, c, format!("Created {name}"));
                }
                Err(e) => ui.set_status(e.into()),
            }
        }
        Action::Save => {
            let was_dirty = c.app.dirty;
            let text = match c.app.flush() {
                Ok(()) if was_dirty => c.app.status.clone(),
                Ok(()) => "Nothing to save".to_owned(),
                Err(e) => e,
            };
            ui.set_status(text.into());
        }
        Action::Undo => graph_glue::undo(ui, c),
        Action::Redo => graph_glue::redo(ui, c),
        Action::Cut => graph_glue::cut_selection(ui, c),
        Action::Copy => graph_glue::copy_selection(ui, c),
        Action::Paste => graph_glue::paste(ui, c),
        Action::SelectAll => graph_glue::select_all(ui, c),
        Action::Delete => graph_glue::delete_selection(ui, c),
        Action::DeleteKeep => graph_glue::delete_selection_keep_chain(ui, c),
        Action::Group => graph_glue::group_selection(ui, c),
        Action::Ungroup => graph_glue::ungroup_selection(ui, c),
        Action::OpenGroup => graph_glue::open_selected_group(ui, c),
        Action::UpOneLevel => graph_glue::up_one_level(ui, c),
        Action::Bypass => graph_glue::bypass_selection(ui, c),
        Action::FrameAll => graph_glue::fit_now(ui, c),
        Action::Arrange(how) => graph_glue::arrange_selection(ui, c, how),
        Action::TogglePanel(panel) => {
            // While the Scopes are in a window, the toggle closes it and docks the panel again.
            if panel == Panel::Scopes && workspaces::intercept_scopes_toggle() {
                return;
            }
            let mut l = layout.borrow_mut();
            l.toggle(panel);
            crate::push_layout(ui, &l);
            l.save(path);
        }
        Action::ResetLayout => {
            // The default layout docks the Scopes: a Scopes window closes.
            workspaces::intercept_scopes_toggle();
            let mut l = layout.borrow_mut();
            l.apply_panels(&PanelLayout::default());
            crate::push_layout(ui, &l);
            l.save(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;
    use std::collections::HashSet;

    #[test]
    fn enabled_entries_have_a_handler_and_disabled_ones_do_not() {
        for item in MENUS.iter().flat_map(|m| m.items) {
            match item.kind {
                Kind::Action | Kind::Check => assert!(parse(item.id).is_some(), "enabled entry {:?} has no handler", item.id),
                Kind::Disabled => assert!(parse(item.id).is_none(), "disabled entry {:?} has a handler", item.id),
                Kind::Separator => assert!(item.id.is_empty()),
            }
        }
    }

    #[test]
    fn the_view_menu_lists_every_workspace_command() {
        let view = MENUS.iter().find(|m| m.title == "View").expect("View menu");
        let ids: Vec<&str> = view.items.iter().map(|i| i.id).collect();
        for preset in crate::workspace_model::Preset::ALL {
            assert!(ids.contains(&preset.menu_id().as_str()), "no entry for {}", preset.name());
            assert_eq!(parse(&preset.menu_id()), Some(Action::Workspace(Cmd::Apply(preset))));
        }
        for id in ["view.ws.save", "view.ws.manage", "view.scopes-window", "view.viewer-window"] {
            assert!(ids.contains(&id), "no entry {id}");
            assert!(matches!(parse(id), Some(Action::Workspace(_))));
        }
        // The old placeholders for these two are gone.
        assert!(!ids.contains(&"view.scopes-position"));
    }

    #[test]
    fn dynamic_entries_are_listed_and_marked() {
        let dynamic = Dynamic {
            saved: vec!["Grading".into()],
            active: Some("Grading".into()),
            displays: vec![("Viewer".into(), "viewer".into(), vec![("Automatic".into(), true, true), ("DELL".into(), false, true)])],
        };
        let menus = build(&dynamic);
        let view = menus.iter().find(|m| m.title == "View").unwrap();
        let rows: Vec<TopMenuItem> = view.entries.iter().collect();
        let find = |id: &str| rows.iter().find(|r| r.id == id).unwrap_or_else(|| panic!("no entry {id}"));
        assert_eq!(find("view.wsuser.Grading").label, "Workspace: Grading");
        assert!(find("view.wsuser.Grading").marked);
        assert_eq!(find("view.disp.viewer.auto").label, "Viewer display: Automatic");
        assert!(find("view.disp.viewer.auto").marked);
        assert_eq!(find("view.disp.viewer.0").label, "Viewer display: DELL");
        assert!(!find("view.disp.viewer.0").marked);
        assert_eq!(find("view.ws.dual").shortcut, "Ctrl+Alt+2");
        // Without dynamic entries nothing extra is listed; the height always matches the rows.
        let plain = build(&Dynamic::default());
        assert!(plain.iter().flat_map(|m| m.entries.iter()).all(|e| !e.id.starts_with("view.wsuser.")));
        let h = |m: &TopMenu| 10.0 + m.entries.iter().map(|e| if e.separator { SEP_H } else { ROW_H }).sum::<f32>();
        assert!(menus.iter().all(|m| (m.height - h(m)).abs() < 0.01));
        let active = Dynamic { active: Some("dual".into()), ..Dynamic::default() };
        let view = build(&active).into_iter().find(|m| m.title == "View").unwrap();
        assert!(view.entries.iter().any(|e| e.label == "Workspace: Dual" && e.marked));
        assert!(view.entries.iter().all(|e| !e.label.contains('\u{2713}')), "no check-mark glyph in a label");
    }

    #[test]
    fn ids_are_unique_per_entry() {
        // `project-library` is deliberately listed under File and Library: same id, same action.
        let mut seen = HashSet::new();
        for item in MENUS.iter().flat_map(|m| m.items).filter(|i| i.kind != Kind::Separator && i.id != "project-library") {
            assert!(seen.insert(item.id), "duplicate id {:?}", item.id);
        }
        assert_eq!(MENUS.iter().flat_map(|m| m.items).filter(|i| i.id == "project-library").count(), 2);
    }

    #[test]
    fn the_app_menu_is_first_and_holds_about_shortcuts_settings_and_quit() {
        let app = &MENUS[0];
        assert_eq!(app.title, "RawGraph");
        let ids: Vec<&str> = app.items.iter().filter(|i| i.kind != Kind::Separator).map(|i| i.id).collect();
        assert_eq!(ids, ["help.about", "help.shortcuts", "view.settings", "file.quit"]);
        assert_eq!(parse("help.about"), Some(Action::About));
        assert_eq!(parse("help.shortcuts"), Some(Action::Shortcuts));
        assert_eq!(parse("view.settings"), Some(Action::Settings));
        assert_eq!(parse("file.quit"), Some(Action::Quit));
        assert_eq!(app.items.iter().find(|i| i.id == "file.quit").map(|i| i.shortcut), Some("Ctrl+Q"));
        // The moved items are not listed twice.
        for m in MENUS.iter().skip(1) {
            assert!(m.items.iter().all(|i| !matches!(i.id, "help.about" | "help.shortcuts" | "view.settings" | "file.quit")), "{} still lists one", m.title);
        }
    }

    #[test]
    fn about_is_an_enabled_app_menu_action_that_needs_no_project() {
        let item = MENUS[0].items.iter().find(|i| i.id == "help.about").expect("About item");
        assert_eq!(item.kind, Kind::Action);
        assert_eq!(parse("help.about"), Some(Action::About));
    }

    #[test]
    fn every_menu_entry_is_wired_and_the_former_placeholders_work() {
        assert!(MENUS.iter().flat_map(|m| m.items).all(|i| i.kind != Kind::Disabled), "no greyed placeholder is left");
        let want = [
            ("file.open-folder", Action::OpenFolder),
            ("file.import-graph", Action::ImportGraph),
            ("file.export-graph", Action::ExportGraph),
            ("file.demo", Action::OpenDemo),
            ("file.clear-thumbs", Action::ClearThumbs),
            ("library.scan-report", Action::ScanReport),
            ("graph.view-selected", Action::ViewSelected),
            ("view.fit", Action::Fit),
        ];
        for (id, action) in want {
            assert_eq!(parse(id), Some(action), "{id}");
            assert!(MENUS.iter().flat_map(|m| m.items).any(|i| i.id == id), "{id} is listed");
        }
        assert_eq!(parse("file.import"), None, "the old id is gone");
        // The labels say "Custom node", never "Macro".
        assert!(MENUS.iter().flat_map(|m| m.items).all(|i| !i.label.to_lowercase().contains("macro")));
    }

    #[test]
    fn shown_shortcuts_are_the_window_and_graph_keys() {
        let shortcut = |id: &str| MENUS.iter().flat_map(|m| m.items).find(|i| i.id == id).map(|i| i.shortcut);
        assert_eq!(shortcut("file.new-project"), Some("Ctrl+N"));
        assert_eq!(shortcut("file.save"), Some("Ctrl+S"));
        assert_eq!(shortcut("file.open-folder"), Some("Ctrl+Shift+O"));
        assert_eq!(shortcut("view.viewer-window"), Some("Ctrl+Shift+D"));
        assert_eq!(shortcut("view.clean-feed"), Some("Ctrl+Shift+C"));
        assert_eq!(shortcut("view.scopes-window"), Some("Ctrl+Shift+K"));
        assert_eq!(shortcut("graph.frame-all"), Some("F"));
        assert_eq!(shortcut("graph.view-selected"), Some("V"));
        assert_eq!(shortcut("view.fit"), Some("Ctrl+0"));
        // Each listed Ctrl shortcut of these entries is what the window key handler runs.
        use crate::file_cmds::window_key;
        assert_eq!(window_key("n", true, false, false), Some("file.new-project"));
        assert_eq!(window_key("o", true, true, false), Some("file.open-folder"));
        assert_eq!(window_key("k", true, true, false), Some("view.scopes-window"));
    }

    #[test]
    fn full_screen_is_a_checkable_view_item_with_f11() {
        let view = MENUS.iter().find(|m| m.title == "View").unwrap();
        let item = view.items.iter().find(|i| i.id == "view.fullscreen").expect("Full screen item");
        assert_eq!((item.kind, item.shortcut), (Kind::Check, "F11"));
        assert_eq!(parse("view.fullscreen"), Some(Action::FullScreen));
    }

    #[test]
    fn menus_have_titles_and_no_edge_separators() {
        for m in MENUS {
            assert!(!m.title.is_empty());
            assert_ne!(m.items.first().map(|i| i.kind), Some(Kind::Separator));
            assert_ne!(m.items.last().map(|i| i.kind), Some(Kind::Separator));
        }
    }
}
