//! Gallery logic without Slint types: view (filter/sort) state and its mapping to the project
//! crate's `Filter`/`SortKey`, keyboard shortcuts (same keys as the egui app) and navigation.

use rawgraph_project::{ColorLabel, Flag, Filter, SortKey};

/// Slint `Key` characters (private use area) as delivered in `KeyEvent.text`.
pub const KEY_LEFT: &str = "\u{F702}";
pub const KEY_RIGHT: &str = "\u{F703}";
pub const KEY_HOME: &str = "\u{F729}";
pub const KEY_END: &str = "\u{F72B}";

/// Index 1..=5 of `GalleryItem.label` -> label.
pub const LABELS: [ColorLabel; 5] = [ColorLabel::Red, ColorLabel::Yellow, ColorLabel::Green, ColorLabel::Blue, ColorLabel::Purple];

/// An edit of the current image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Rating(u8),
    Flag(Flag),
    /// Sets the label, or clears it when the image already has it.
    ToggleLabel(ColorLabel),
}

/// The filter bar state, as the integers the UI uses.
/// `flag`: 0 any, 1 pick, 2 reject, 3 unflagged. `label`: 0 any, 1..=5 see [`LABELS`].
/// `sort`: 0 file name, 1 capture date, 2 rating.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub min_rating: i32,
    pub flag: i32,
    pub label: i32,
    pub sort: i32,
    pub descending: bool,
}

impl View {
    pub fn filter(&self) -> Filter {
        let flag = match self.flag {
            1 => Some(Flag::Pick),
            2 => Some(Flag::Reject),
            3 => Some(Flag::None),
            _ => None,
        };
        Filter { min_rating: (self.min_rating > 0).then(|| self.min_rating.clamp(1, 5) as u8), flag, include_missing: true, ..Filter::default() }
    }

    pub fn label_filter(&self) -> Option<ColorLabel> {
        label_from_index(self.label)
    }

    pub fn sort_key(&self) -> SortKey {
        match self.sort {
            1 => SortKey::CaptureDate,
            2 => SortKey::Rating,
            _ => SortKey::FileName,
        }
    }

    /// True when an edit of rating/flag/label can change which images are listed or their order.
    pub fn edit_changes_list(&self) -> bool {
        self.min_rating > 0 || self.flag != 0 || self.label != 0 || self.sort == 2
    }
}

pub fn label_from_index(i: i32) -> Option<ColorLabel> {
    usize::try_from(i - 1).ok().and_then(|i| LABELS.get(i)).copied()
}

pub fn label_index(l: Option<ColorLabel>) -> i32 {
    l.and_then(|l| LABELS.iter().position(|x| *x == l)).map_or(0, |i| i as i32 + 1)
}

pub fn flag_index(f: Flag) -> i32 {
    match f {
        Flag::None => 0,
        Flag::Pick => 1,
        Flag::Reject => -1,
    }
}

/// Typed character -> edit: 0-5 rating, P/X/U pick/reject/none, 6-9 red/yellow/green/blue.
pub fn key_command(text: &str) -> Option<Command> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(match c {
        '0'..='5' => Command::Rating(c as u8 - b'0'),
        'p' | 'P' => Command::Flag(Flag::Pick),
        'x' | 'X' => Command::Flag(Flag::Reject),
        'u' | 'U' => Command::Flag(Flag::None),
        '6'..='9' => Command::ToggleLabel(LABELS[(c as u8 - b'6') as usize]),
        _ => return None,
    })
}

/// Navigation key -> index to select in a list of `len` rows (`None`: not a navigation key or
/// nothing to select). With no current row, Left/Right select the first.
pub fn step(text: &str, current: Option<usize>, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match text {
        KEY_LEFT => Some(current.map_or(0, |c| c.saturating_sub(1))),
        KEY_RIGHT => Some(current.map_or(0, |c| (c + 1).min(len - 1))),
        KEY_HOME => Some(0),
        KEY_END => Some(len - 1),
        _ => None,
    }
}

/// Rows assumed on screen before the UI reports its range (first screenful, 3 columns x ~12 rows).
pub fn initial_visible(len: usize) -> std::ops::Range<usize> {
    0..len.min(36)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::ImageId;
    use rawgraph_project::{ImageEntry, Project};
    use std::path::PathBuf;

    fn project_with(n: u64) -> Project {
        let found: Vec<ImageEntry> = (1..=n)
            .map(|id| ImageEntry {
                id: ImageId(id),
                uuid: format!("{id:032x}"),
                path: PathBuf::from(format!("img{id}.cr3")),
                content_hash: String::new(),
                file_size: 0,
                modified_unix_ms: None,
                capture: Default::default(),
                rating: 0,
                flag: Flag::None,
                color_label: None,
                keywords: Vec::new(),
                missing: false,
            })
            .collect();
        let mut p = Project::new();
        p.merge_found(&found);
        p
    }

    #[test]
    fn unfiltered_gallery_has_one_row_per_image() {
        for n in [0u64, 1, 7, 1326] {
            let p = project_with(n);
            let v = View::default();
            let ids = p.sorted(&p.filter(&v.filter()), v.sort_key(), v.descending);
            assert_eq!(ids.len(), n as usize);
        }
    }

    #[test]
    fn initial_visible_range_is_not_empty_with_images() {
        assert!(!initial_visible(1326).is_empty());
        assert_eq!(initial_visible(5), 0..5);
        assert!(initial_visible(0).is_empty());
    }

    #[test]
    fn default_view_is_unfiltered_by_name() {
        let v = View::default();
        let f = v.filter();
        assert_eq!((f.min_rating, f.flag), (None, None));
        assert!(f.include_missing);
        assert_eq!(v.sort_key(), SortKey::FileName);
        assert_eq!(v.label_filter(), None);
        assert!(!v.edit_changes_list());
    }

    #[test]
    fn view_maps_indices() {
        let v = View { min_rating: 3, flag: 2, label: 4, sort: 2, descending: true };
        let f = v.filter();
        assert_eq!(f.min_rating, Some(3));
        assert_eq!(f.flag, Some(Flag::Reject));
        assert_eq!(v.label_filter(), Some(ColorLabel::Blue));
        assert_eq!(v.sort_key(), SortKey::Rating);
        assert!(v.edit_changes_list());
        assert_eq!(View { flag: 1, ..View::default() }.filter().flag, Some(Flag::Pick));
        assert_eq!(View { flag: 3, ..View::default() }.filter().flag, Some(Flag::None));
        assert_eq!(View { sort: 1, ..View::default() }.sort_key(), SortKey::CaptureDate);
    }

    #[test]
    fn label_and_flag_indices_round_trip() {
        for (i, l) in LABELS.iter().enumerate() {
            assert_eq!(label_index(Some(*l)), i as i32 + 1);
            assert_eq!(label_from_index(i as i32 + 1), Some(*l));
        }
        assert_eq!(label_index(None), 0);
        assert_eq!(label_from_index(0), None);
        assert_eq!(label_from_index(6), None);
        assert_eq!((flag_index(Flag::None), flag_index(Flag::Pick), flag_index(Flag::Reject)), (0, 1, -1));
    }

    #[test]
    fn keys_map_like_the_egui_app() {
        assert_eq!(key_command("0"), Some(Command::Rating(0)));
        assert_eq!(key_command("5"), Some(Command::Rating(5)));
        assert_eq!(key_command("p"), Some(Command::Flag(Flag::Pick)));
        assert_eq!(key_command("X"), Some(Command::Flag(Flag::Reject)));
        assert_eq!(key_command("u"), Some(Command::Flag(Flag::None)));
        assert_eq!(key_command("6"), Some(Command::ToggleLabel(ColorLabel::Red)));
        assert_eq!(key_command("9"), Some(Command::ToggleLabel(ColorLabel::Blue)));
        assert_eq!(key_command("a"), None);
        assert_eq!(key_command("55"), None);
        assert_eq!(key_command(""), None);
        assert_eq!(key_command(KEY_LEFT), None);
    }

    #[test]
    fn step_moves_and_clamps() {
        assert_eq!(step(KEY_RIGHT, Some(1), 3), Some(2));
        assert_eq!(step(KEY_RIGHT, Some(2), 3), Some(2));
        assert_eq!(step(KEY_LEFT, Some(0), 3), Some(0));
        assert_eq!(step(KEY_LEFT, Some(2), 3), Some(1));
        assert_eq!(step(KEY_RIGHT, None, 3), Some(0));
        assert_eq!(step(KEY_HOME, Some(2), 3), Some(0));
        assert_eq!(step(KEY_END, Some(0), 3), Some(2));
        assert_eq!(step(KEY_END, Some(0), 0), None);
        assert_eq!(step("a", Some(0), 3), None);
    }
}
