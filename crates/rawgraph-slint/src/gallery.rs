//! Gallery logic without Slint types: view (filter/sort) state and its mapping to the project
//! crate's `Filter`/`SortKey`, keyboard shortcuts, navigation, the
//! multi-selection rules (Ctrl/Shift click, Ctrl+A) and the keyword filter list.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use rawgraph_core::keywords::{keyword_depth, keyword_key, keyword_leaf, keywords_equal, tree_paths};
use rawgraph_core::{CaptureInfo, ImageId};
use rawgraph_project::{natural_cmp, ColorLabel, Filter, Flag, KeywordCount, KeywordMatch, Project, SortKey};

use crate::similar_groups::{self, Grouping, SimilarTo};

/// Slint `Key` characters (private use area) as delivered in `KeyEvent.text`.
pub const KEY_LEFT: &str = "\u{F702}";
pub const KEY_RIGHT: &str = "\u{F703}";
pub const KEY_HOME: &str = "\u{F729}";
pub const KEY_END: &str = "\u{F72B}";

/// Index 1..=5 of `GalleryItem.label` -> label.
pub const LABELS: [ColorLabel; 5] = [ColorLabel::Red, ColorLabel::Yellow, ColorLabel::Green, ColorLabel::Blue, ColorLabel::Purple];

/// Sort index of the UI -> key (the names are in gallery.slint). Indices 0..6 are the original
/// order and keep their meaning; the content keys are APPENDED after them ([`CONTENT_KEYS`], index
/// `SORT_KEYS.len() + n`). The popup groups the entries (File / Capture / Content) independently of
/// the index order, so a stored index never changes meaning.
pub const SORT_KEYS: [SortKey; 6] = [SortKey::FileName, SortKey::ModifiedDate, SortKey::CaptureDate, SortKey::Iso, SortKey::Ev100, SortKey::Rating];
/// Index of `SortKey::Rating` in [`SORT_KEYS`] (a rating edit reorders the list then).
pub const SORT_RATING: i32 = 5;

/// Content values (#143) the gallery can sort by. Images without the value (not yet analysed, or no
/// person data) always sort last, in both directions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentKey {
    Brightness,
    Saturation,
    /// Hue angle in degrees; images without a dominant hue (strength below [`HUE_MIN_STRENGTH`]) count as missing.
    Hue,
    Contrast,
    Warmth,
    Sharpness,
    Noise,
    Colourfulness,
    Persons,
    SkyShare,
    SubjectBrightness,
}

/// Sort indices `SORT_KEYS.len()..` in this order (append only).
pub const CONTENT_KEYS: [ContentKey; 11] = [
    ContentKey::Brightness,
    ContentKey::Saturation,
    ContentKey::Hue,
    ContentKey::Contrast,
    ContentKey::Warmth,
    ContentKey::Sharpness,
    ContentKey::Noise,
    ContentKey::Colourfulness,
    ContentKey::Persons,
    ContentKey::SkyShare,
    ContentKey::SubjectBrightness,
];

/// Hue strength (0..100) below which an image has no dominant hue and sorts as missing.
pub const HUE_MIN_STRENGTH: f32 = 10.0;

/// While the sort key is a content key, the order is computed from the values the images had when the user
/// picked the sort or changed a filter ([`resort_now`]) and then stays: values that the background pass
/// delivers later never move a thumbnail by themselves (#146). [`new_values`] counts them for the gallery's
/// \"Re-sort (n new)\" button, whose click calls [`resort_now`].
struct Snapshot {
    key: ContentKey,
    /// Project the values belong to (image ids are per project).
    project: String,
    values: HashMap<ImageId, Option<f32>>,
}

thread_local! {
    // UI thread only (the gallery list is built there).
    static SNAPSHOT: RefCell<Option<Snapshot>> = const { RefCell::new(None) };
    static SORTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The sortable value of `c` for `key`; `None` = missing (pending, unknown, or no dominant hue).
pub fn content_value(c: &CaptureInfo, key: ContentKey) -> Option<f32> {
    let v = match key {
        ContentKey::Brightness => c.brightness,
        ContentKey::Saturation => c.saturation,
        ContentKey::Hue => c.hue.filter(|_| c.hue_strength.is_some_and(|s| s >= HUE_MIN_STRENGTH)),
        ContentKey::Contrast => c.contrast,
        ContentKey::Warmth => c.warmth,
        ContentKey::Sharpness => c.sharpness,
        ContentKey::Noise => c.noise,
        ContentKey::Colourfulness => c.colourfulness,
        ContentKey::Persons => c.persons.map(f32::from),
        ContentKey::SkyShare => c.sky_share,
        ContentKey::SubjectBrightness => c.subject_brightness,
    };
    v.filter(|x| x.is_finite())
}

/// Orders `(id, file name, value)` by value; missing values last in both directions; ties by
/// natural file name ascending (also when descending), then id.
fn order_values(mut items: Vec<(ImageId, String, Option<f32>)>, descending: bool) -> Vec<ImageId> {
    use std::cmp::Ordering;
    items.sort_by(|a, b| {
        let by_name = natural_cmp(&a.1, &b.1).then(a.0.cmp(&b.0));
        match (a.2, b.2) {
            (Some(x), Some(y)) => {
                let ord = x.total_cmp(&y);
                (if descending { ord.reverse() } else { ord }).then(by_name)
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => by_name,
        }
    });
    items.into_iter().map(|i| i.0).collect()
}

/// Sorts `ids` by a content value using the frozen snapshot (see [`Snapshot`]); images that were not in
/// the snapshot yet (new in the list) are added with their current value.
fn sort_content(p: &Project, ids: &[ImageId], key: ContentKey, descending: bool) -> Vec<ImageId> {
    let items = SNAPSHOT.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_none_or(|s| s.key != key || s.project != p.uuid()) {
            *slot = Some(Snapshot { key, project: p.uuid().to_owned(), values: HashMap::new() });
        }
        let Some(snap) = slot.as_mut() else { return Vec::new() };
        ids.iter()
            .filter_map(|id| {
                let e = p.image(*id)?;
                let v = *snap.values.entry(*id).or_insert_with(|| content_value(&e.capture, key));
                Some((*id, e.file_name(), v))
            })
            .collect::<Vec<_>>()
    });
    order_values(items, descending)
}

/// The next content sort uses fresh values (the user picked a sort key, changed the filter or clicked
/// \"Re-sort\").
pub fn resort_now() {
    SNAPSHOT.with(|cell| *cell.borrow_mut() = None);
    SORTS.with(|n| n.set(n.get() + 1));
}

/// Changes with every [`resort_now`] (the gallery header caches its counts by it).
pub fn sort_generation() -> u64 {
    SORTS.with(std::cell::Cell::get)
}

/// How many of the listed images `rows` have another value for the content sort `key` now than the list
/// was sorted with (values the background analysis delivered since): the count of the \"Re-sort (n new)\"
/// button. 0 for a non-content key or before the first content sort. O(rows); the caller caches it.
pub fn new_values(p: &Project, key: Option<ContentKey>, rows: &[ImageId]) -> usize {
    let Some(key) = key else { return 0 };
    SNAPSHOT.with(|cell| {
        let slot = cell.borrow();
        let Some(s) = slot.as_ref().filter(|s| s.key == key && s.project == p.uuid()) else { return 0 };
        rows.iter()
            .filter(|id| {
                let (Some(sorted), Some(e)) = (s.values.get(*id), p.image(**id)) else { return false };
                content_value(&e.capture, key) != *sorted
            })
            .count()
    })
}

/// \"Re-sort (12 new)\"; empty (no button) when nothing new arrived.
pub fn resort_text(new: usize) -> String {
    if new == 0 { String::new() } else { format!("Re-sort ({} new)", crate::statusbar::with_thousands(new)) }
}

/// An edit of the selected images.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Rating(u8),
    Flag(Flag),
    /// Sets the label, or clears it when every selected image already has it.
    ToggleLabel(ColorLabel),
    ClearLabel,
}

/// The filter bar state, as the integers the UI uses.
/// `flag`: 0 any, 1 pick, 2 reject, 3 unflagged. `label`: 0 any, 1..=5 see [`LABELS`].
/// `flash`: 0 any, 1 fired, 2 no flash. `sort`: index into [`SORT_KEYS`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub min_rating: i32,
    pub flag: i32,
    pub label: i32,
    pub flash: i32,
    pub sort: i32,
    pub descending: bool,
    /// Keywords the images must carry (see `keyword_all`); empty = no keyword filter.
    pub keywords: Vec<String>,
    /// All of `keywords` instead of any of them.
    pub keyword_all: bool,
    /// Only images without keywords.
    pub no_keywords: bool,
    /// View > Show missing files only.
    pub missing_only: bool,
    /// Timeline range filter: only these images (set by dragging a range on the Timeline panel).
    pub ids: Option<HashSet<ImageId>>,
    /// "Filter by name": case-insensitive part of the file name; blank = no name filter.
    pub text: String,
    /// ISO bounds as typed; empty or not a number = no bound.
    pub iso_min: String,
    pub iso_max: String,
    /// "Show similar" (#143): only images close to this one, closest first (replaces the sort while set).
    pub similar: Option<SimilarTo>,
    /// "Best of each group" (#143): of every burst / near-duplicate group only the best image is listed.
    pub best_of: bool,
}

/// A typed ISO bound: a finite number >= 0, else no bound.
pub fn parse_iso_bound(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

impl View {
    pub fn filter(&self) -> Filter {
        let flag = match self.flag {
            1 => Some(Flag::Pick),
            2 => Some(Flag::Reject),
            3 => Some(Flag::None),
            _ => None,
        };
        let flash_fired = match self.flash {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        };
        let text = self.text.trim();
        Filter {
            iso_min: parse_iso_bound(&self.iso_min),
            iso_max: parse_iso_bound(&self.iso_max),
            text: (!text.is_empty()).then(|| text.to_owned()),
            min_rating: (self.min_rating > 0).then(|| self.min_rating.clamp(1, 5) as u8),
            flag,
            flash_fired,
            keywords: self.keywords.clone(),
            keyword_match: if self.keyword_all { KeywordMatch::All } else { KeywordMatch::Any },
            no_keywords: self.no_keywords,
            // Missing files stay listed (with a badge) so they can be relinked; `missing_only` narrows below.
            include_missing: true,
        }
    }

    pub fn label_filter(&self) -> Option<ColorLabel> {
        label_from_index(self.label)
    }

    /// The project-level sort key; a content key (see [`View::content_key`]) maps to `FileName` here.
    pub fn sort_key(&self) -> SortKey {
        usize::try_from(self.sort).ok().and_then(|i| SORT_KEYS.get(i)).copied().unwrap_or(SortKey::FileName)
    }

    /// The content value the list is sorted by, for the appended sort indices.
    pub fn content_key(&self) -> Option<ContentKey> {
        usize::try_from(self.sort).ok().and_then(|i| i.checked_sub(SORT_KEYS.len())).and_then(|i| CONTENT_KEYS.get(i)).copied()
    }

    /// The images of `members` that pass the filters, in sort order.
    pub fn select(&self, p: &Project, members: &HashSet<ImageId>) -> Vec<ImageId> {
        self.select_inner(p, members, false).0
    }

    /// [`View::select`] plus the burst / near-duplicate grouping of the listed images (for the tile badges).
    /// Order of the steps: filters, Timeline range, sort, "Show similar" (re-orders by distance), grouping,
    /// "Best of each group" (drops the other images of every group). The grouping covers the list before
    /// the last step, so a survivor still knows the size of its group.
    pub fn select_grouped(&self, p: &Project, members: &HashSet<ImageId>) -> (Vec<ImageId>, Grouping) {
        self.select_inner(p, members, true)
    }

    fn select_inner(&self, p: &Project, members: &HashSet<ImageId>, want_groups: bool) -> (Vec<ImageId>, Grouping) {
        let mut ids = p.filter(&self.filter());
        ids.retain(|id| members.contains(id));
        if let Some(label) = self.label_filter() {
            ids.retain(|id| p.image(*id).is_some_and(|e| e.color_label == Some(label)));
        }
        if self.missing_only {
            ids.retain(|id| p.image(*id).is_some_and(|e| e.missing));
        }
        if let Some(keep) = &self.ids {
            ids.retain(|id| keep.contains(id));
        }
        let mut ids = match self.content_key() {
            Some(key) => sort_content(p, &ids, key, self.descending),
            None => p.sorted(&ids, self.sort_key(), self.descending),
        };
        if let Some(s) = &self.similar {
            let candidates: Vec<(ImageId, Option<u64>)> = ids.iter().map(|id| (*id, p.image(*id).and_then(|e| e.capture.sim_hash))).collect();
            ids = similar_groups::similar_order(&ids, &similar_groups::similar_to(s.hash, &candidates));
        }
        let grouping = if want_groups || self.best_of { similar_groups::analyse(&similar_groups::shots(p, &ids), self.best_of) } else { Grouping::default() };
        if self.best_of {
            ids.retain(|id| !grouping.rejected.contains(id));
        }
        (ids, grouping)
    }

    /// A filter other than the sort is set (enables "Clear filters").
    pub fn is_active(&self) -> bool {
        self.similar.is_some()
            || self.best_of
            || self.min_rating > 0
            || self.flag != 0
            || self.label != 0
            || self.flash != 0
            || self.missing_only
            || self.ids.is_some()
            || self.keyword_filter_active()
            || self.text_filter_active()
    }

    /// Name or ISO filter typed (whitespace-only text does not count).
    pub fn text_filter_active(&self) -> bool {
        !self.text.trim().is_empty() || !self.iso_min.trim().is_empty() || !self.iso_max.trim().is_empty()
    }

    /// True when an edit of rating/flag/label/keywords can change which images are listed or their order.
    pub fn edit_changes_list(&self) -> bool {
        self.is_active() || self.sort == SORT_RATING
    }

    /// A keyword filter is set (selected keywords or "no keywords").
    pub fn keyword_filter_active(&self) -> bool {
        self.no_keywords || !self.keywords.is_empty()
    }

    /// Adds or removes a keyword of the filter (case-insensitive); returns whether it is selected now.
    pub fn toggle_keyword(&mut self, keyword: &str) -> bool {
        let key = keyword_key(keyword);
        let before = self.keywords.len();
        self.keywords.retain(|k| keyword_key(k) != key);
        if self.keywords.len() == before {
            self.keywords.push(keyword.to_owned());
            self.no_keywords = false;
            return true;
        }
        false
    }

    /// The text of the keyword filter button.
    pub fn keyword_summary(&self) -> String {
        if self.no_keywords {
            "No keywords".to_owned()
        } else {
            match self.keywords.len() {
                0 => "Keywords".to_owned(),
                1 => keyword_leaf(&self.keywords[0]).to_owned(),
                n => format!("{n} keywords ({})", if self.keyword_all { "all" } else { "any" }),
            }
        }
    }

    /// "Clear filters": everything off except the sort (the missing-only mode is a filter too).
    pub fn cleared(&self) -> View {
        View { sort: self.sort, descending: self.descending, ..View::default() }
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

/// The label a label key sets on a selection: cleared when every image has it already, else set on all.
pub fn label_target(current: impl IntoIterator<Item = Option<ColorLabel>>, label: ColorLabel) -> Option<ColorLabel> {
    let mut any = false;
    let all_have = current.into_iter().all(|l| {
        any = true;
        l == Some(label)
    });
    if any && all_have { None } else { Some(label) }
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

// ------------------------------------------------------------------ multi-selection
// `primary` is the viewed image (App.image); `set` holds the Ctrl/Shift selection, including the
// primary one while it applies.

/// A click on image `id` of the list `ids`: plain = only this one, Ctrl = toggle it in the
/// selection, Shift = everything between the primary image and this one.
pub fn click_select(primary: &mut Option<ImageId>, set: &mut BTreeSet<ImageId>, id: ImageId, ctrl: bool, shift: bool, ids: &[ImageId]) {
    // A set the primary image left (arrow keys, collection change) no longer applies.
    if primary.is_none_or(|p| !set.contains(&p)) {
        set.clear();
    }
    if shift {
        let anchor = primary.and_then(|s| ids.iter().position(|x| *x == s));
        let to = ids.iter().position(|x| *x == id);
        if let (Some(a), Some(b)) = (anchor, to) {
            set.extend(ids[a.min(b)..=a.max(b)].iter().copied());
            return;
        }
    }
    if ctrl {
        if set.is_empty() {
            set.extend(*primary);
        }
        if !set.remove(&id) {
            set.insert(id);
        }
        if set.contains(&id) {
            *primary = Some(id);
        } else if *primary == Some(id) {
            *primary = set.iter().next().copied().or(Some(id));
        }
        if set.len() <= 1 {
            // One image left: back to the plain selection.
            set.clear();
        }
        return;
    }
    set.clear();
    *primary = Some(id);
}

/// The selected images: the multi-selection while the primary image is in it, else the primary image.
pub fn effective_selection(primary: Option<ImageId>, set: &BTreeSet<ImageId>) -> Vec<ImageId> {
    match primary {
        Some(p) if set.contains(&p) => set.iter().copied().collect(),
        Some(p) => vec![p],
        None => Vec::new(),
    }
}

pub fn is_selected(primary: Option<ImageId>, set: &BTreeSet<ImageId>, id: ImageId) -> bool {
    match primary {
        Some(p) if set.len() > 1 && set.contains(&p) => set.contains(&id),
        _ => primary == Some(id),
    }
}

/// Keeps only listed images in the selection; a selection of one is no multi-selection.
pub fn prune_selection(set: &mut BTreeSet<ImageId>, ids: &[ImageId]) {
    if set.is_empty() {
        return;
    }
    let listed: HashSet<ImageId> = ids.iter().copied().collect();
    set.retain(|id| listed.contains(id));
    if set.len() <= 1 {
        set.clear();
    }
}

/// Ctrl+A: every listed image; the primary image stays when it is listed.
pub fn select_all(primary: &mut Option<ImageId>, set: &mut BTreeSet<ImageId>, ids: &[ImageId]) {
    set.clear();
    if ids.len() > 1 {
        set.extend(ids.iter().copied());
    }
    if primary.is_none_or(|p| !ids.contains(&p)) {
        *primary = ids.first().copied();
    }
}

// ------------------------------------------------------------------ keyword filter list

/// One line of the keyword filter popup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KwRow {
    pub path: String,
    pub name: String,
    pub depth: usize,
    /// Images carrying this keyword or one below it.
    pub below: usize,
    pub on: bool,
}

/// The tree of all keywords of the project (parents first) with counts; `selected` are the filter's keywords.
pub fn keyword_filter_rows(counts: &[KeywordCount], selected: &[String]) -> Vec<KwRow> {
    let mut below: HashMap<String, usize> = HashMap::new();
    for c in counts {
        let key = keyword_key(&c.keyword);
        for (i, _) in key.match_indices('|') {
            *below.entry(key[..i].to_owned()).or_default() += c.images;
        }
        *below.entry(key).or_default() += c.images;
    }
    let all: Vec<String> = counts.iter().map(|c| c.keyword.clone()).collect();
    tree_paths(&all)
        .into_iter()
        .map(|path| KwRow {
            depth: keyword_depth(&path).saturating_sub(1),
            name: keyword_leaf(&path).to_owned(),
            below: below.get(&keyword_key(&path)).copied().unwrap_or(0),
            on: selected.iter().any(|k| keywords_equal(k, &path)),
            path,
        })
        .collect()
}

// ------------------------------------------------------------------ texts

/// Header count: `visible / collection`.
pub fn count_text(shown: usize, total: usize) -> String {
    format!("{shown} / {total}")
}

/// What a context-menu entry of a tile does (codes are the ones gallery.slint sends):
/// 100..=105 rating 0..5, 110 pick, 111 reject, 112 unflag, 120 clear label, 121..=125 label,
/// 200 reveal in the file manager, 210 remove from the project, 220 locate the file, 221 relink the folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    Command(Command),
    Reveal,
    Remove,
    Locate,
    RelinkFolder,
    SetReference,
    /// 250: "Show similar" to the right-clicked image.
    ShowSimilar,
    /// 240 / 241: leave the selection out of the selected Source / take it back in.
    ExcludeFromSource,
    IncludeInSource,
}

pub fn menu_action(code: i32) -> Option<MenuAction> {
    Some(match code {
        240 => MenuAction::ExcludeFromSource,
        250 => MenuAction::ShowSimilar,
        241 => MenuAction::IncludeInSource,
        100..=105 => MenuAction::Command(Command::Rating((code - 100) as u8)),
        110 => MenuAction::Command(Command::Flag(Flag::Pick)),
        111 => MenuAction::Command(Command::Flag(Flag::Reject)),
        112 => MenuAction::Command(Command::Flag(Flag::None)),
        120 => MenuAction::Command(Command::ClearLabel),
        121..=125 => MenuAction::Command(Command::ToggleLabel(label_from_index(code - 120)?)),
        200 => MenuAction::Reveal,
        210 => MenuAction::Remove,
        220 => MenuAction::Locate,
        221 => MenuAction::RelinkFolder,
        230 => MenuAction::SetReference,
        _ => return None,
    })
}

/// What the empty gallery says (empty when there are rows).
pub fn empty_text(has_node: bool, loaded: bool, total: usize, shown: usize) -> &'static str {
    if shown > 0 {
        ""
    } else if !has_node {
        "Select a node to see its images."
    } else if !loaded {
        "Loading node collection…"
    } else if total == 0 {
        "No images in this node."
    } else {
        "No images in this node match the filters."
    }
}

/// Program and arguments that show `path` in the file manager of `os` (`std::env::consts::OS`).
pub fn reveal_args(os: &str, path: &Path) -> (String, Vec<String>) {
    match os {
        "windows" => ("explorer".to_owned(), vec![format!("/select,{}", path.display())]),
        "macos" => ("open".to_owned(), vec!["-R".to_owned(), path.display().to_string()]),
        _ => ("xdg-open".to_owned(), vec![path.parent().unwrap_or(path).display().to_string()]),
    }
}

/// Shows the file in the system file manager (does not wait for it).
pub fn reveal(path: &Path) -> Result<(), String> {
    let (program, args) = reveal_args(std::env::consts::OS, path);
    std::process::Command::new(&program).args(&args).spawn().map(|_| ()).map_err(|e| format!("Cannot open the file manager ({program}): {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_project::ImageEntry;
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

    fn all(p: &Project) -> HashSet<ImageId> {
        p.images().iter().map(|e| e.id).collect()
    }

    fn ids(v: &[u64]) -> Vec<ImageId> {
        v.iter().map(|i| ImageId(*i)).collect()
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
        assert_eq!((f.min_rating, f.flag, f.flash_fired), (None, None, None));
        assert!(f.include_missing && f.keywords.is_empty() && !f.no_keywords);
        assert_eq!(v.sort_key(), SortKey::FileName);
        assert_eq!(v.label_filter(), None);
        assert!(!v.edit_changes_list() && !v.is_active());
    }

    #[test]
    fn view_maps_indices() {
        let v = View { min_rating: 3, flag: 2, label: 4, flash: 1, sort: 5, descending: true, ..View::default() };
        let f = v.filter();
        assert_eq!(f.min_rating, Some(3));
        assert_eq!(f.flag, Some(Flag::Reject));
        assert_eq!(f.flash_fired, Some(true));
        assert_eq!(v.label_filter(), Some(ColorLabel::Blue));
        assert_eq!(v.sort_key(), SortKey::Rating);
        assert!(v.edit_changes_list());
        assert_eq!(View { flag: 1, ..View::default() }.filter().flag, Some(Flag::Pick));
        assert_eq!(View { flag: 3, ..View::default() }.filter().flag, Some(Flag::None));
        assert_eq!(View { flash: 2, ..View::default() }.filter().flash_fired, Some(false));
    }

    #[test]
    fn every_sort_index_maps_to_the_egui_order() {
        let keys: Vec<SortKey> = (0..6).map(|sort| View { sort, ..View::default() }.sort_key()).collect();
        assert_eq!(keys, SORT_KEYS.to_vec());
        assert_eq!(SORT_KEYS[SORT_RATING as usize], SortKey::Rating);
        assert_eq!(View { sort: 99, ..View::default() }.sort_key(), SortKey::FileName);
        assert_eq!(View { sort: -1, ..View::default() }.sort_key(), SortKey::FileName);
        assert!(View { sort: SORT_RATING, ..View::default() }.edit_changes_list());
        assert!(!View { sort: 2, ..View::default() }.edit_changes_list());
    }

    #[test]
    fn select_applies_flash_keywords_missing_label_and_collection() {
        let mut p = project_with(4);
        p.image_mut(ImageId(1)).unwrap().capture.flash_fired = Some(true);
        p.image_mut(ImageId(2)).unwrap().capture.flash_fired = Some(false);
        p.image_mut(ImageId(1)).unwrap().keywords = vec!["Reise|Graz".to_owned()];
        p.image_mut(ImageId(2)).unwrap().keywords = vec!["Food".to_owned(), "Reise|Rom".to_owned()];
        p.image_mut(ImageId(3)).unwrap().missing = true;
        p.image_mut(ImageId(4)).unwrap().color_label = Some(ColorLabel::Red);
        let members = all(&p);
        let sel = |v: View| v.select(&p, &members);
        assert_eq!(sel(View::default()), ids(&[1, 2, 3, 4]), "missing files stay listed");
        assert_eq!(sel(View { flash: 1, ..View::default() }), ids(&[1]));
        assert_eq!(sel(View { flash: 2, ..View::default() }), ids(&[2]));
        assert_eq!(sel(View { keywords: vec!["Reise".into()], ..View::default() }), ids(&[1, 2]), "a parent keyword matches its children");
        assert_eq!(sel(View { keywords: vec!["Food".into(), "Reise|Graz".into()], ..View::default() }), ids(&[1, 2]));
        assert_eq!(sel(View { keywords: vec!["Food".into(), "Reise|Graz".into()], keyword_all: true, ..View::default() }), Vec::<ImageId>::new());
        assert_eq!(sel(View { keywords: vec!["Food".into(), "Reise".into()], keyword_all: true, ..View::default() }), ids(&[2]));
        assert_eq!(sel(View { no_keywords: true, ..View::default() }), ids(&[3, 4]));
        assert_eq!(sel(View { missing_only: true, ..View::default() }), ids(&[3]));
        assert_eq!(sel(View { label: 1, ..View::default() }), ids(&[4]));
        let some: HashSet<ImageId> = [ImageId(2), ImageId(3)].into_iter().collect();
        assert_eq!(View::default().select(&p, &some), ids(&[2, 3]), "the node collection comes first");
    }

    #[test]
    fn name_and_iso_filters() {
        let mut p = project_with(4);
        p.image_mut(ImageId(1)).unwrap().capture.iso = Some(100.0);
        p.image_mut(ImageId(2)).unwrap().capture.iso = Some(800.0);
        p.image_mut(ImageId(3)).unwrap().capture.iso = Some(3200.0);
        let members = all(&p);
        let sel = |v: View| v.select(&p, &members);
        assert_eq!(sel(View { text: "IMG2".into(), ..View::default() }), ids(&[2]), "name filter is case-insensitive");
        assert_eq!(sel(View { text: "  ".into(), ..View::default() }), ids(&[1, 2, 3, 4]), "blank text is no filter");
        assert_eq!(sel(View { iso_min: "800".into(), ..View::default() }), ids(&[2, 3]), "bounds are inclusive; unknown ISO never matches");
        assert_eq!(sel(View { iso_max: "800".into(), ..View::default() }), ids(&[1, 2]));
        assert_eq!(sel(View { iso_min: "200".into(), iso_max: "1600".into(), ..View::default() }), ids(&[2]));
        assert_eq!(sel(View { iso_min: "abc".into(), ..View::default() }), ids(&[1, 2, 3, 4]), "not a number = no bound");
        assert_eq!((parse_iso_bound(" 400 "), parse_iso_bound("-1"), parse_iso_bound("inf"), parse_iso_bound("")), (Some(400.0), None, None, None));
        assert!(View { text: "a".into(), ..View::default() }.is_active());
        assert!(View { iso_max: "6400".into(), ..View::default() }.is_active());
        assert!(!View { text: " ".into(), ..View::default() }.is_active());
    }

    #[test]
    fn old_sort_indices_keep_their_meaning_and_content_keys_are_appended() {
        let old = [SortKey::FileName, SortKey::ModifiedDate, SortKey::CaptureDate, SortKey::Iso, SortKey::Ev100, SortKey::Rating];
        for (i, key) in old.iter().enumerate() {
            let v = View { sort: i as i32, ..View::default() };
            assert_eq!((v.sort_key(), v.content_key()), (*key, None), "index {i}");
        }
        assert_eq!(View { sort: 6, ..View::default() }.content_key(), Some(ContentKey::Brightness));
        assert_eq!(View { sort: 8, ..View::default() }.content_key(), Some(ContentKey::Hue));
        assert_eq!(View { sort: 16, ..View::default() }.content_key(), Some(ContentKey::SubjectBrightness));
        assert_eq!(View { sort: 17, ..View::default() }.content_key(), None, "past the end");
        assert_eq!(View { sort: 17, ..View::default() }.sort_key(), SortKey::FileName);
        assert_eq!(View { sort: -1, ..View::default() }.content_key(), None);
        assert!(!View { sort: 6, ..View::default() }.edit_changes_list());
    }

    fn ids_by(sort: i32, descending: bool, p: &Project) -> Vec<u64> {
        resort_now();
        View { sort, descending, ..View::default() }.select(p, &all(p)).iter().map(|i| i.0).collect()
    }

    #[test]
    fn content_sort_puts_missing_last_in_both_directions_and_ties_by_name() {
        // 1: 50, 2: missing, 3: 20, 4: 50 (tie with 1), 5: missing
        let mut p = project_with(5);
        for (id, v) in [(1, 50.0), (3, 20.0), (4, 50.0)] {
            p.image_mut(ImageId(id)).unwrap().capture.brightness = Some(v);
        }
        assert_eq!(ids_by(6, false, &p), [3, 1, 4, 2, 5]);
        assert_eq!(ids_by(6, true, &p), [1, 4, 3, 2, 5], "ties keep ascending name order when descending");
    }

    #[test]
    fn hue_sorts_by_angle_and_weak_hue_counts_as_missing() {
        let mut p = project_with(4);
        for (id, hue, strength) in [(1, 200.0, 40.0), (2, 10.0, 9.9), (3, 30.0, 10.0)] {
            let c = &mut p.image_mut(ImageId(id)).unwrap().capture;
            c.hue = Some(hue);
            c.hue_strength = Some(strength);
        }
        // 2 has hue_strength < 10 (missing), 4 has nothing.
        assert_eq!(ids_by(8, false, &p), [3, 1, 2, 4]);
        assert_eq!(ids_by(8, true, &p), [1, 3, 2, 4]);
    }

    #[test]
    fn persons_sort_numerically() {
        let mut p = project_with(3);
        p.image_mut(ImageId(1)).unwrap().capture.persons = Some(3);
        p.image_mut(ImageId(2)).unwrap().capture.persons = Some(0);
        assert_eq!(ids_by(14, false, &p), [2, 1, 3]);
        assert_eq!(ids_by(14, true, &p), [1, 2, 3]);
    }

    #[test]
    fn content_sort_never_reshuffles_by_itself_while_values_arrive() {
        let mut p = project_with(3);
        p.image_mut(ImageId(1)).unwrap().capture.sharpness = Some(10.0);
        p.image_mut(ImageId(2)).unwrap().capture.sharpness = Some(20.0);
        let v = View { sort: 11, ..View::default() };
        let first = |p: &Project| v.select(p, &all(p)).iter().map(|i| i.0).collect::<Vec<_>>();
        resort_now();
        assert_eq!(first(&p), [1, 2, 3]);
        // A value arrives that would move image 3 to the front; refreshes of the list (any number) keep the order.
        p.image_mut(ImageId(3)).unwrap().capture.sharpness = Some(1.0);
        for _ in 0..5 {
            assert_eq!(first(&p), [1, 2, 3], "the list keeps the values it was sorted with");
        }
        // Even a changed value of an image that had one does not move it.
        p.image_mut(ImageId(2)).unwrap().capture.sharpness = Some(0.5);
        assert_eq!(first(&p), [1, 2, 3]);
    }

    #[test]
    fn the_resort_button_counts_new_values_of_listed_images() {
        let mut p = project_with(4);
        p.image_mut(ImageId(1)).unwrap().capture.noise = Some(5.0);
        let v = View { sort: 12, ..View::default() };
        let key = v.content_key();
        resort_now();
        let rows = v.select(&p, &all(&p));
        assert_eq!(new_values(&p, key, &rows), 0, "nothing new right after the sort");
        p.image_mut(ImageId(2)).unwrap().capture.noise = Some(1.0);
        p.image_mut(ImageId(3)).unwrap().capture.noise = Some(9.0);
        assert_eq!(new_values(&p, key, &rows), 2);
        assert_eq!(new_values(&p, key, &rows[..2]), 1, "only listed images count");
        assert_eq!(new_values(&p, None, &rows), 0, "never for a non-content key");
        assert_eq!(new_values(&p, Some(ContentKey::Brightness), &rows), 0, "another key than the sorted one");
        assert_eq!(resort_text(0), "");
        assert_eq!(resort_text(2), "Re-sort (2 new)");
        assert_eq!(resort_text(1200), "Re-sort (1,200 new)");
    }

    #[test]
    fn a_click_on_resort_puts_the_new_values_in_place_and_clears_the_count() {
        let mut p = project_with(3);
        p.image_mut(ImageId(1)).unwrap().capture.noise = Some(5.0);
        let v = View { sort: 12, ..View::default() };
        let list = |p: &Project| v.select(p, &all(p));
        resort_now();
        assert_eq!(list(&p), ids(&[1, 2, 3]));
        p.image_mut(ImageId(3)).unwrap().capture.noise = Some(1.0);
        let before = sort_generation();
        let rows = list(&p);
        assert_eq!((rows.clone(), new_values(&p, v.content_key(), &rows)), (ids(&[1, 2, 3]), 1));
        // The click (gallery_glue: resort_now + refresh).
        resort_now();
        assert_ne!(sort_generation(), before, "the header recounts after the click");
        let rows = list(&p);
        assert_eq!(rows, ids(&[3, 1, 2]), "measured images in place, the one without a value last");
        assert_eq!(new_values(&p, v.content_key(), &rows), 0);
    }

    #[test]
    fn images_new_in_the_list_take_their_current_value() {
        let mut p = project_with(3);
        p.image_mut(ImageId(1)).unwrap().capture.noise = Some(5.0);
        p.image_mut(ImageId(3)).unwrap().capture.noise = Some(1.0);
        resort_now();
        let two: Vec<ImageId> = ids(&[1, 2]);
        assert_eq!(sort_content(&p, &two, ContentKey::Noise, false), ids(&[1, 2]));
        // Image 3 joins the list later (a filter was relaxed without resort_now): sorted by its value.
        assert_eq!(sort_content(&p, &ids(&[1, 2, 3]), ContentKey::Noise, false), ids(&[3, 1, 2]));
        p.image_mut(ImageId(2)).unwrap().capture.noise = Some(0.1);
        assert_eq!(sort_content(&p, &ids(&[1, 2, 3]), ContentKey::Noise, false), ids(&[3, 1, 2]), "2 stays frozen");
    }

    #[test]
    fn show_similar_lists_close_images_nearest_first_and_best_of_thins_groups() {
        let mut p = project_with(5);
        let hashes = [0u64, 0b1, u64::MAX, 0b11, 0];
        for (i, h) in hashes.iter().enumerate() {
            let c = &mut p.image_mut(ImageId(i as u64 + 1)).unwrap().capture;
            c.sim_hash = Some(*h);
            c.captured_unix_ms = Some(i as i64 * 3_600_000);
        }
        p.image_mut(ImageId(1)).unwrap().capture.sharpness = Some(10.0);
        p.image_mut(ImageId(2)).unwrap().capture.sharpness = Some(50.0);
        p.image_mut(ImageId(5)).unwrap().capture.sharpness = Some(30.0);
        p.image_mut(ImageId(5)).unwrap().capture.eyes_closed = Some(1);
        let members = all(&p);
        let similar = SimilarTo { hash: 0, stem: "img1".into() };
        let v = View { similar: Some(similar), ..View::default() };
        assert_eq!(v.select(&p, &members), ids(&[1, 5, 2, 4]), "distance 0 (name order), 1, 2; the far image 3 is out");
        assert!(v.is_active());
        assert_eq!(v.cleared().similar, None);
        // Best of each group: 1, 2, 4, 5 are one near-duplicate group (3 stands alone); 5 has a closed eye, 2 is the sharpest.
        let (rows, grouping) = View { best_of: true, ..View::default() }.select_grouped(&p, &members);
        assert_eq!(rows, ids(&[2, 3]));
        assert_eq!(grouping.members[&ImageId(2)], (0, 4), "the survivor keeps the size of its group");
        let (all_rows, g) = View::default().select_grouped(&p, &members);
        assert_eq!(all_rows, ids(&[1, 2, 3, 4, 5]));
        assert_eq!(similar_groups::badges(&all_rows, &g).into_iter().collect::<Vec<_>>(), vec![(ImageId(1), 4)]);
    }

    #[test]
    fn sorting_by_rating_and_direction() {
        let mut p = project_with(3);
        p.image_mut(ImageId(2)).unwrap().rating = 5;
        p.image_mut(ImageId(3)).unwrap().rating = 2;
        let members = all(&p);
        let by = |v: View| v.select(&p, &members);
        assert_eq!(by(View { sort: SORT_RATING, descending: true, ..View::default() }), ids(&[2, 3, 1]));
        assert_eq!(by(View { sort: 0, descending: true, ..View::default() }), ids(&[3, 2, 1]));
    }

    #[test]
    fn keyword_filter_toggles_summarises_and_clears() {
        let mut v = View::default();
        assert!(!v.keyword_filter_active());
        assert_eq!(v.keyword_summary(), "Keywords");
        assert!(v.toggle_keyword("Reise|Graz"));
        assert!(v.toggle_keyword("Food"));
        assert!(!v.toggle_keyword("reise|graz"), "case-insensitive: the same keyword again removes it");
        assert_eq!(v.keywords, vec!["Food".to_owned()]);
        assert_eq!(v.keyword_summary(), "Food");
        v.no_keywords = true;
        assert_eq!(v.keyword_summary(), "No keywords");
        assert!(v.toggle_keyword("Other"), "adding a keyword leaves \"no keywords\" off");
        assert!(!v.no_keywords);
        assert_eq!(v.keyword_summary(), "2 keywords (any)");
        v.keyword_all = true;
        assert_eq!(v.keyword_summary(), "2 keywords (all)");
    }

    #[test]
    fn clear_filters_keeps_only_the_sort() {
        let v = View { min_rating: 2, flag: 1, label: 3, flash: 2, sort: 3, descending: true, keywords: vec!["a".into()], keyword_all: true, no_keywords: false, missing_only: true, ids: None, text: "img".into(), iso_min: "100".into(), iso_max: "800".into(), similar: Some(SimilarTo { hash: 0, stem: "a".into() }), best_of: true };
        assert!(v.is_active());
        let c = v.cleared();
        assert_eq!(c, View { sort: 3, descending: true, ..View::default() });
        assert!(!c.is_active());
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
    fn label_key_on_a_selection_sets_all_or_clears_all() {
        let red = ColorLabel::Red;
        assert_eq!(label_target([None, None], red), Some(red));
        assert_eq!(label_target([Some(red), None], red), Some(red), "mixed: set on all");
        assert_eq!(label_target([Some(red), Some(red)], red), None, "all have it: clear");
        assert_eq!(label_target([Some(ColorLabel::Blue)], red), Some(red));
        assert_eq!(label_target([], red), Some(red));
    }

    #[test]
    fn context_menu_codes_map_to_actions() {
        assert_eq!(menu_action(100), Some(MenuAction::Command(Command::Rating(0))));
        assert_eq!(menu_action(105), Some(MenuAction::Command(Command::Rating(5))));
        assert_eq!(menu_action(110), Some(MenuAction::Command(Command::Flag(Flag::Pick))));
        assert_eq!(menu_action(111), Some(MenuAction::Command(Command::Flag(Flag::Reject))));
        assert_eq!(menu_action(112), Some(MenuAction::Command(Command::Flag(Flag::None))));
        assert_eq!(menu_action(120), Some(MenuAction::Command(Command::ClearLabel)));
        assert_eq!(menu_action(121), Some(MenuAction::Command(Command::ToggleLabel(ColorLabel::Red))));
        assert_eq!(menu_action(125), Some(MenuAction::Command(Command::ToggleLabel(ColorLabel::Purple))));
        assert_eq!((menu_action(200), menu_action(210)), (Some(MenuAction::Reveal), Some(MenuAction::Remove)));
        assert_eq!((menu_action(220), menu_action(221)), (Some(MenuAction::Locate), Some(MenuAction::RelinkFolder)));
        assert_eq!((menu_action(106), menu_action(126), menu_action(0), menu_action(-1)), (None, None, None, None));
        assert_eq!(menu_action(250), Some(MenuAction::ShowSimilar));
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

    fn set(v: &[u64]) -> BTreeSet<ImageId> {
        v.iter().map(|i| ImageId(*i)).collect()
    }

    #[test]
    fn plain_click_selects_one() {
        let list = ids(&[1, 2, 3, 4, 5]);
        let (mut primary, mut sel) = (Some(ImageId(1)), set(&[1, 2]));
        click_select(&mut primary, &mut sel, ImageId(3), false, false, &list);
        assert_eq!((primary, sel.len()), (Some(ImageId(3)), 0));
        assert_eq!(effective_selection(primary, &sel), ids(&[3]));
    }

    #[test]
    fn ctrl_click_toggles_and_the_last_one_falls_back_to_plain() {
        let list = ids(&[1, 2, 3, 4, 5]);
        let (mut primary, mut sel) = (Some(ImageId(1)), BTreeSet::new());
        click_select(&mut primary, &mut sel, ImageId(3), true, false, &list);
        assert_eq!((primary, &sel), (Some(ImageId(3)), &set(&[1, 3])));
        assert_eq!(effective_selection(primary, &sel), ids(&[1, 3]));
        assert!(is_selected(primary, &sel, ImageId(1)) && is_selected(primary, &sel, ImageId(3)) && !is_selected(primary, &sel, ImageId(2)));
        click_select(&mut primary, &mut sel, ImageId(4), true, false, &list);
        assert_eq!(sel, set(&[1, 3, 4]));
        click_select(&mut primary, &mut sel, ImageId(4), true, false, &list);
        assert_eq!(sel, set(&[1, 3]));
        click_select(&mut primary, &mut sel, ImageId(3), true, false, &list);
        assert!(sel.is_empty(), "one image left is a plain selection");
        assert_eq!(primary, Some(ImageId(1)));
        assert!(is_selected(primary, &sel, ImageId(1)) && !is_selected(primary, &sel, ImageId(3)));
    }

    #[test]
    fn shift_click_selects_the_range_from_the_primary_image() {
        let list = ids(&[1, 2, 3, 4, 5]);
        let (mut primary, mut sel) = (Some(ImageId(4)), BTreeSet::new());
        click_select(&mut primary, &mut sel, ImageId(2), false, true, &list);
        assert_eq!((primary, &sel), (Some(ImageId(4)), &set(&[2, 3, 4])));
        // Without a primary image (or one outside the list) shift behaves like a plain click.
        let (mut none, mut empty) = (None, BTreeSet::new());
        click_select(&mut none, &mut empty, ImageId(3), false, true, &list);
        assert_eq!((none, empty.len()), (Some(ImageId(3)), 0));
    }

    #[test]
    fn a_selection_the_primary_image_left_is_dropped() {
        let list = ids(&[1, 2, 3, 4, 5]);
        let (mut primary, mut sel) = (Some(ImageId(5)), set(&[1, 2]));
        assert_eq!(effective_selection(primary, &sel), ids(&[5]));
        assert!(!is_selected(primary, &sel, ImageId(1)));
        click_select(&mut primary, &mut sel, ImageId(3), true, false, &list);
        assert_eq!(sel, set(&[3, 5]));
    }

    #[test]
    fn prune_and_select_all() {
        let mut sel = set(&[1, 2, 3]);
        prune_selection(&mut sel, &ids(&[2, 3, 9]));
        assert_eq!(sel, set(&[2, 3]));
        prune_selection(&mut sel, &ids(&[2]));
        assert!(sel.is_empty());
        let (mut primary, mut sel) = (None, BTreeSet::new());
        let list = ids(&[7, 8, 9]);
        select_all(&mut primary, &mut sel, &list);
        assert_eq!((primary, &sel), (Some(ImageId(7)), &set(&[7, 8, 9])));
        primary = Some(ImageId(8));
        select_all(&mut primary, &mut sel, &list);
        assert_eq!(primary, Some(ImageId(8)), "the viewed image stays");
        select_all(&mut primary, &mut sel, &ids(&[3]));
        assert_eq!((primary, sel.len()), (Some(ImageId(3)), 0), "one image is no multi-selection");
        select_all(&mut primary, &mut sel, &[]);
        assert_eq!(primary, None);
    }

    #[test]
    fn keyword_rows_form_a_tree_with_counts_and_marks() {
        let counts = vec![KeywordCount { keyword: "Reise|Graz".into(), images: 2 }, KeywordCount { keyword: "Food".into(), images: 1 }];
        let rows = keyword_filter_rows(&counts, &["reise|graz".to_owned()]);
        let got: Vec<(&str, usize, usize, bool)> = rows.iter().map(|r| (r.path.as_str(), r.depth, r.below, r.on)).collect();
        assert_eq!(got, vec![("Food", 0, 1, false), ("Reise", 0, 2, false), ("Reise|Graz", 1, 2, true)]);
        assert_eq!(rows[2].name, "Graz");
        assert!(keyword_filter_rows(&[], &[]).is_empty());
    }

    #[test]
    fn texts() {
        assert_eq!(count_text(3, 10), "3 / 10");
        assert_eq!(empty_text(true, true, 5, 2), "");
        assert_eq!(empty_text(false, false, 0, 0), "Select a node to see its images.");
        assert_eq!(empty_text(true, false, 0, 0), "Loading node collection…");
        assert_eq!(empty_text(true, true, 0, 0), "No images in this node.");
        assert_eq!(empty_text(true, true, 4, 0), "No images in this node match the filters.");
    }

    #[test]
    fn reveal_command_per_os() {
        let p = Path::new("/photos/a/img1.cr3");
        let (prog, args) = reveal_args("windows", p);
        assert_eq!(prog, "explorer");
        assert!(args[0].starts_with("/select,") && args[0].ends_with("img1.cr3"));
        let (prog, args) = reveal_args("macos", p);
        assert_eq!((prog.as_str(), args[0].as_str()), ("open", "-R"));
        let (prog, args) = reveal_args("linux", p);
        assert_eq!(prog, "xdg-open");
        assert!(args[0].ends_with("a") && !args[0].ends_with("img1.cr3"), "the folder, not the file");
    }
}
