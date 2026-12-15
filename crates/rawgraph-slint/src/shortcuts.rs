//! Help > Shortcuts: the keys the Slint app really handles (graph_glue.rs `key`, gallery.rs `key_command` / `step`,
//! ui/viewer.slint, ui/clean_feed.slint, the menu items). The table is data; the tests tie the gallery rows to
//! the real key handler so a changed key cannot stay listed wrongly.

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{MainWindow, ShortcutRow, ShortcutsState};

/// One group: its title and `(keys, what it does)` rows.
pub struct Group {
    pub title: &'static str,
    pub rows: &'static [(&'static str, &'static str)],
}

pub static GROUPS: &[Group] = &[
    Group {
        title: "Gallery and viewer (the picture or the gallery has focus)",
        rows: &[
            ("Left / Right", "Previous / next image"),
            ("Up / Down", "One gallery row up / down"),
            ("Home / End", "First / last image"),
            ("0 - 5", "Rating (0 clears)"),
            ("P / X / U", "Pick / reject / remove the flag"),
            ("6 7 8 9", "Colour label red / yellow / green / blue (same key again clears)"),
            ("Space", "Source selected: leave the selected images out of it, or take excluded ones back in"),
            ("Click", "Toggle Fit and the zoom of the last chosen preset"),
            ("Double-click", "Fit"),
            ("Mouse wheel", "Previous / next image"),
            ("Ctrl + wheel", "Zoom around the pointer"),
            ("Drag", "Pan (also from Fit)"),
            ("Ctrl+0", "Fit (also View > Fit)"),
            ("Ctrl+1", "100 %"),
            ("Ctrl++ / Ctrl+-", "Zoom in / out"),
            ("K", "Type a keyword: the add field of the Keywords section takes the focus (an image is selected)"),
        ],
    },
    Group {
        title: "Timelapse node selected (picture or gallery has focus)",
        rows: &[
            ("K", "Set the keyframe of this image (again: remove it); takes the place of the keyword K"),
            ("Shift+K", "Remove the keyframe of this image"),
            ("Ctrl+Up / Ctrl+Down", "Previous / next keyframe"),
        ],
    },
    Group {
        title: "Node graph (the graph has focus)",
        rows: &[
            ("Tab", "The add-node prompt: search and add a node at the pointer"),
            ("Ctrl+Space", "Add a node after the selected node (wired from its output, its consumers move behind the new node); on a selected wire: splice it in; nothing selected: like Tab"),
            ("Shift+H / Shift+V", "Align the selected nodes in one row / one column (Graph menu, right-click > Align: also Distribute)"),
            ("Double-click empty space", "The add-node prompt at the pointer"),
            ("Right-click empty space", "Canvas menu: Add node by category, Custom nodes, Recipes, Paste here, Select all, Group selection, Up one level, Frame all (type a letter to search)"),
            ("Right-click a node, group or port", "Node / group menu (Bypass, Copy, Cut, Reset, View, Delete, Rename…, Group colour…) or port menu (Remove port, Expose as group input / output)"),
            ("Up / Down / Right / Left / Enter / Esc", "In a menu: move, open a submenu, go back, choose, close one level"),
            ("Drag from a port", "Connect; drop on empty space to search a compatible node"),
            ("Double-click a wire", "Delete the connection"),
            ("Double-click a group", "Open the group"),
            ("Enter", "Open the selected group"),
            ("V", "View the selected node (viewer and Controls follow it)"),
            ("F", "Frame all nodes"),
            ("Esc", "Drop the wire selection, then leave the open group"),
            ("Shift/Ctrl+click, drag on empty space", "Add to the selection, rubber band"),
            ("Ctrl+A", "Select all nodes"),
            ("Ctrl+C / X / V", "Copy / cut / paste nodes"),
            ("Ctrl+D", "Bypass the selected nodes (on / off)"),
            ("Ctrl+G / Ctrl+Shift+G", "Group / ungroup the selection"),
            ("Delete, Backspace", "Delete the selected wire or nodes"),
            ("Ctrl+Z", "Undo (graph edits)"),
            ("Ctrl+Y, Ctrl+Shift+Z", "Redo"),
            ("Middle-drag, Space+drag, scroll", "Pan the graph (two-finger scroll on a touchpad)"),
            ("Ctrl+scroll, pinch", "Zoom the graph around the pointer"),
        ],
    },
    Group {
        title: "Controls",
        rows: &[
            ("Double-click a slider or dial", "Reset to the default"),
            ("Arrow keys on a slider", "Fine steps"),
            ("Home / End on a slider", "Minimum / maximum"),
        ],
    },
    Group {
        title: "Windows",
        rows: &[
            ("Top bar", "Drag the empty bar to move the window, double-click it to maximise; the buttons at the right minimise, maximise and close"),
            ("F11, Esc", "Full screen on / off (the pointer at the top edge shows the bar; Esc leaves)"),
            ("Ctrl+Q", "Quit"),
            ("Ctrl+N", "New project"),
            ("Ctrl+S", "Save"),
            ("Ctrl+Shift+O", "Open folder: the selected (or a new) Source reads it, the folder is scanned"),
            ("Ctrl+Shift+D", "Detached viewer (dual) on / off"),
            ("Ctrl+Shift+C", "Clean feed on / off"),
            ("Ctrl+Shift+K", "Scopes window on / off"),
            ("Ctrl+Alt+1 ... 5", "Workspace presets: Single, Dual, Dual + Scopes, + Clean Feed, Clean Feed only"),
            ("Esc", "Close Settings, Shortcuts or the project library"),
            ("Top bar buttons", "Show or hide Gallery, Controls, Metadata, Scopes and Timeline; the last one opens the clean feed"),
            ("F, double-click, Esc (clean feed)", "Fullscreen on / off, close the clean feed"),
            ("Top menu", "RawGraph, File, Edit, Graph, View, Library; shortcuts are shown next to the items; once one is open, pointing at another title switches to it; Left / Right / Up / Down / Enter / Esc work too"),
        ],
    },
];

/// The flat rows the window shows (a header row before every group).
pub fn rows() -> Vec<ShortcutRow> {
    let mut out = Vec::new();
    for g in GROUPS {
        out.push(ShortcutRow { header: true, keys: "".into(), what: g.title.into() });
        for (keys, what) in g.rows {
            out.push(ShortcutRow { header: false, keys: (*keys).into(), what: (*what).into() });
        }
    }
    out
}

/// Fills the window's rows; called once.
pub fn install(ui: &MainWindow) {
    ui.global::<ShortcutsState>().set_rows(ModelRc::new(VecModel::from(rows())));
}

/// Help > Shortcuts.
pub fn open(ui: &MainWindow) {
    ui.global::<ShortcutsState>().set_open(true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gallery::{key_command, step, Command, KEY_END, KEY_HOME, KEY_LEFT, KEY_RIGHT};
    use rawgraph_project::{ColorLabel, Flag};

    #[test]
    fn every_group_and_row_has_text() {
        assert!(!GROUPS.is_empty());
        for g in GROUPS {
            assert!(!g.title.is_empty() && !g.rows.is_empty());
            for (k, d) in g.rows {
                assert!(!k.is_empty() && !d.is_empty(), "{k:?} / {d:?}");
            }
        }
    }

    #[test]
    fn rows_have_one_header_per_group() {
        let flat = rows();
        assert_eq!(flat.iter().filter(|r| r.header).count(), GROUPS.len());
        assert_eq!(flat.len(), GROUPS.len() + GROUPS.iter().map(|g| g.rows.len()).sum::<usize>());
        assert!(flat[0].header);
    }

    #[test]
    fn listed_timelapse_keys_are_the_real_ones() {
        use crate::timelapse::{key_action, KeyAction, Mods};
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        assert_eq!(key_action("k", Mods::default()), Some(KeyAction::ToggleKeyframe));
        assert_eq!(key_action("K", Mods { shift: true, ..Mods::default() }), Some(KeyAction::RemoveKeyframe));
        assert_eq!(key_action("\u{F700}", ctrl), Some(KeyAction::PreviousKeyframe));
        assert_eq!(key_action("\u{F701}", ctrl), Some(KeyAction::NextKeyframe));
        // Every key the gallery lists stays the gallery's: none of them is a Timelapse key.
        for k in ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "p", "x", "u", "m", " "] {
            assert_eq!(key_action(k, Mods::default()), None, "{k}");
        }
    }

    #[test]
    fn listed_gallery_keys_are_the_real_ones() {
        for n in 0..=5u8 {
            assert!(matches!(key_command(&n.to_string()), Some(Command::Rating(r)) if r == n), "rating {n}");
        }
        assert!(matches!(key_command("p"), Some(Command::Flag(Flag::Pick))));
        assert!(matches!(key_command("x"), Some(Command::Flag(Flag::Reject))));
        assert!(matches!(key_command("u"), Some(Command::Flag(Flag::None))));
        let labels: Vec<_> = ["6", "7", "8", "9"].iter().map(|k| key_command(k)).collect();
        let want = [ColorLabel::Red, ColorLabel::Yellow, ColorLabel::Green, ColorLabel::Blue];
        for (got, want) in labels.iter().zip(want) {
            assert!(matches!(got, Some(Command::ToggleLabel(l)) if *l == want));
        }
        assert!(key_command("7").is_some() && key_command("a").is_none(), "only the listed keys are commands");
        assert_eq!(step(KEY_LEFT, Some(2), 5), Some(1));
        assert_eq!(step(KEY_RIGHT, Some(2), 5), Some(3));
        assert_eq!(step(KEY_HOME, Some(2), 5), Some(0));
        assert_eq!(step(KEY_END, Some(2), 5), Some(4));
    }

    #[test]
    fn listed_window_keys_are_the_real_ones() {
        use crate::file_cmds::{window_key, KEYWORDS_KEY};
        let listed = |keys: &str| GROUPS.iter().flat_map(|g| g.rows).any(|(k, _)| *k == keys);
        let cases = [
            ("Ctrl+N", "n", true, false, "file.new-project"),
            ("Ctrl+S", "s", true, false, "file.save"),
            ("Ctrl+Shift+O", "O", true, true, "file.open-folder"),
            ("Ctrl+Shift+D", "D", true, true, "view.viewer-window"),
            ("Ctrl+Shift+C", "C", true, true, "view.clean-feed"),
            ("Ctrl+Shift+K", "K", true, true, "view.scopes-window"),
            ("K", "k", false, false, KEYWORDS_KEY),
        ];
        for (keys, text, ctrl, shift, id) in cases {
            assert!(listed(keys), "{keys} is not listed");
            assert_eq!(window_key(text, ctrl, shift, false), Some(id), "{keys}");
        }
        // Ctrl+Alt+digits are listed and are the viewer's workspace keys, not window keys.
        assert!(listed("Ctrl+Alt+1 ... 5"));
        assert_eq!(window_key("2", true, false, true), None);
    }

    #[test]
    fn graph_v_and_f_are_listed_with_the_menu_entries_that_show_them() {
        let graph = GROUPS.iter().find(|g| g.title.starts_with("Node graph")).expect("graph group");
        assert!(graph.rows.iter().any(|(k, _)| *k == "V"));
        assert!(graph.rows.iter().any(|(k, _)| *k == "F"));
        let shortcut = |id: &str| crate::menu::MENUS.iter().flat_map(|m| m.items).find(|i| i.id == id).map(|i| i.shortcut);
        assert_eq!(shortcut("graph.view-selected"), Some("V"));
        assert_eq!(shortcut("graph.frame-all"), Some("F"));
        assert!(graph.rows.iter().any(|(k, _)| *k == "Shift+H / Shift+V"));
        assert_eq!(shortcut("graph.align-h"), Some("Shift+H"));
        assert_eq!(shortcut("graph.align-v"), Some("Shift+V"));
        // Shift+V aligns; it is no window shortcut that could fire as well.
        assert_eq!(crate::file_cmds::window_key("V", false, true, false), None);
        assert_eq!(crate::file_cmds::window_key("H", false, true, false), None);
    }
}
