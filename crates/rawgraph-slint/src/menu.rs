//! Top menu bar (port of the egui `menu_bar`): the entry table, and ONE dispatcher for the `menu-action(id)`
//! callback of the window. Entries without a Slint implementation are listed greyed out (never a silent no-op).
//! The table and the id -> `Action` mapping are pure, so a test checks that every enabled id has a handler.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::graph_glue;
use crate::layout::{LayoutState, Panel};
use crate::{Shared, MainWindow, TopMenu, TopMenuItem};

/// What a menu entry does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Runs the `Action` its id maps to.
    Action,
    /// Same, and shows a mark while its panel / window is on.
    Check,
    /// Not implemented in the Slint app yet: shown greyed, cannot be activated.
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
const fn off(id: &'static str, label: &'static str, shortcut: &'static str) -> Item {
    Item { id, label, shortcut, kind: Kind::Disabled }
}
const SEP: Item = Item { id: "", label: "", shortcut: "", kind: Kind::Separator };

pub static MENUS: &[Menu] = &[
    Menu {
        title: "File",
        items: &[
            act("file.new-project", "New project", ""),
            act("project-library", "Project library…", ""),
            act("file.save", "Save", ""),
            SEP,
            off("file.open-folder", "Open folder…", ""),
            off("file.import", "Import…", ""),
            act("file.import-xmp", "Import ratings and keywords from XMP…", ""),
            act("file.recovery", "Recover unsaved projects…", ""),
            act("file.export", "Export…", "Ctrl+E"),
            act("file.run-export", "Run Export nodes…", ""),
            act("file.rename-files", "Rename files…", ""),
            act("file.undo-rename", "Undo last rename", ""),
            off("file.demo", "Open demo images", ""),
            off("file.clear-thumbs", "Clear thumbnail cache…", ""),
            SEP,
            act("file.quit", "Quit", ""),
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
            off("graph.save-macro", "Save group as macro…", ""),
            off("graph.save-recipe", "Save selection as recipe…", ""),
            off("graph.recipes", "Manage recipes…", ""),
            SEP,
            act("graph.frame-all", "Frame all nodes", ""),
            off("graph.view-selected", "View selected node", ""),
        ],
    },
    Menu {
        title: "View",
        items: &[
            check("view.gallery", "Gallery"),
            check("view.controls", "Controls"),
            check("view.metadata", "Metadata"),
            check("view.scopes", "Scopes"),
            SEP,
            check("view.clean-feed", "Clean feed (default display)"),
            off("view.compare", "Compare", ""),
            off("view.fit", "Fit", ""),
            Item { id: "view.mask-overlay", label: "Show mask overlay", shortcut: "M", kind: Kind::Check },
            check("view.missing-only", "Show missing files only"),
            off("view.scopes-position", "Scopes position", ""),
            SEP,
            act("view.reset-layout", "Reset layout", ""),
            act("view.settings", "Settings…", ""),
        ],
    },
    Menu {
        title: "Library",
        items: &[
            act("project-library", "Project library…", ""),
            off("library.scan-report", "Last scan report", ""),
        ],
    },
    Menu {
        title: "Help",
        items: &[
            act("help.shortcuts", "Shortcuts", ""),
            act("help.about", "About", ""),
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
    Settings,
    Shortcuts,
    About,
    RunExport,
    ImportXmp,
    History,
    Recovery,
    RenameFiles,
    UndoRename,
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
        "graph.group" => Action::Group,
        "graph.ungroup" => Action::Ungroup,
        "graph.open-group" => Action::OpenGroup,
        "graph.up" => Action::UpOneLevel,
        "graph.bypass" => Action::Bypass,
        "graph.frame-all" => Action::FrameAll,
        "view.gallery" => Action::TogglePanel(Panel::Gallery),
        "view.controls" => Action::TogglePanel(Panel::Controls),
        "view.metadata" => Action::TogglePanel(Panel::Metadata),
        "view.scopes" => Action::TogglePanel(Panel::Scopes),
        "view.clean-feed" => Action::CleanFeed,
        "view.missing-only" => Action::MissingOnly,
        "view.mask-overlay" => Action::MaskOverlay,
        "view.reset-layout" => Action::ResetLayout,
        "view.settings" => Action::Settings,
        "help.shortcuts" => Action::Shortcuts,
        "help.about" => Action::About,
        "file.run-export" => Action::RunExport,
        "file.import-xmp" => Action::ImportXmp,
        "edit.history" => Action::History,
        "file.recovery" => Action::Recovery,
        "file.rename-files" => Action::RenameFiles,
        "file.undo-rename" => Action::UndoRename,
        _ => return None,
    })
}

const ROW_H: f32 = 26.0;
const SEP_H: f32 = 9.0;

/// The menus as the window shows them.
fn build() -> Vec<TopMenu> {
    MENUS
        .iter()
        .map(|m| {
            let mut height = 10.0; // 2 * 4 padding + 2 border
            let entries: Vec<TopMenuItem> = m
                .items
                .iter()
                .map(|i| {
                    height += if i.kind == Kind::Separator { SEP_H } else { ROW_H };
                    TopMenuItem {
                        id: i.id.into(),
                        label: i.label.into(),
                        shortcut: i.shortcut.into(),
                        enabled: matches!(i.kind, Kind::Action | Kind::Check),
                        separator: i.kind == Kind::Separator,
                        check: i.kind == Kind::Check,
                    }
                })
                .collect();
            TopMenu { title: m.title.into(), entries: ModelRc::new(VecModel::from(entries)), height }
        })
        .collect()
}

/// Shows the menus and routes `menu-action` to `run`.
pub fn install(ui: &MainWindow, ctx: Shared, layout: Rc<RefCell<LayoutState>>, path: PathBuf) {
    ui.set_menus(ModelRc::new(VecModel::from(build())));
    let weak = ui.as_weak();
    ui.on_menu_action(move |id: SharedString| {
        let (Some(ui), Some(action)) = (weak.upgrade(), parse(id.as_str())) else { return };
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
    if action == Action::Settings {
        ui.global::<crate::SettingsState>().set_open(true);
        return;
    }
    if action == Action::Shortcuts {
        crate::shortcuts::open(ui);
        return;
    }
    // Opens the dialog, which borrows the context itself.
    if action == Action::RunExport {
        crate::export_nodes::open(ui, ctx, None);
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
    // Quitting while a rename runs: it is stopped first, the application is quit by the next request.
    if action == Action::Quit {
        if let Some(text) = crate::rename::close_blocked() {
            return ui.set_status(text.into());
        }
    }
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    let c = &mut *c;
    match action {
        Action::ProjectLibrary | Action::CleanFeed | Action::Settings | Action::Shortcuts | Action::RunExport | Action::ImportXmp | Action::History | Action::Recovery => {}
        Action::Export => crate::export::open(ui, c),
        Action::RenameFiles => crate::rename::open(ui, c),
        Action::UndoRename => crate::rename::undo_command(ui, c),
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
        Action::Quit => {
            crate::clean_feed::shutdown();
            if let Err(e) = c.app.flush() {
                eprintln!("{e}");
            }
            let _ = slint::quit_event_loop();
        }
        Action::Undo => graph_glue::undo(ui, c),
        Action::Redo => graph_glue::redo(ui, c),
        Action::Cut => graph_glue::cut_selection(ui, c),
        Action::Copy => graph_glue::copy_selection(ui, c),
        Action::Paste => graph_glue::paste(ui, c),
        Action::SelectAll => graph_glue::select_all(ui, c),
        Action::Delete => graph_glue::delete_selection(ui, c),
        Action::Group => graph_glue::group_selection(ui, c),
        Action::Ungroup => graph_glue::ungroup_selection(ui, c),
        Action::OpenGroup => graph_glue::open_selected_group(ui, c),
        Action::UpOneLevel => graph_glue::up_one_level(ui, c),
        Action::Bypass => graph_glue::bypass_selection(ui, c),
        Action::FrameAll => graph_glue::fit_now(ui, c),
        Action::TogglePanel(panel) => {
            let mut l = layout.borrow_mut();
            l.toggle(panel);
            crate::push_layout(ui, &l);
            l.save(path);
        }
        Action::ResetLayout => {
            let d = LayoutState::default();
            let mut l = layout.borrow_mut();
            l.gallery = d.gallery;
            l.scopes = d.scopes;
            l.metadata = d.metadata;
            l.controls = d.controls;
            l.gallery_frac = d.gallery_frac;
            l.right_frac = d.right_frac;
            l.graph_frac = d.graph_frac;
            l.meta_max_frac = d.meta_max_frac;
            l.scopes_frac = d.scopes_frac;
            l.clamp_all();
            crate::push_layout(ui, &l);
            l.save(path);
        }
        Action::About => graph_glue::say(ui, c, format!("RawGraph {} (Slint frontend)", env!("CARGO_PKG_VERSION"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn ids_are_unique_per_entry() {
        // `project-library` is deliberately listed under File and Library: same id, same action.
        let mut seen = HashSet::new();
        for item in MENUS.iter().flat_map(|m| m.items).filter(|i| i.kind != Kind::Separator && i.id != "project-library") {
            assert!(seen.insert(item.id), "duplicate id {:?}", item.id);
        }
        assert_eq!(MENUS.iter().flat_map(|m| m.items).filter(|i| i.id == "project-library").count(), 2);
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
