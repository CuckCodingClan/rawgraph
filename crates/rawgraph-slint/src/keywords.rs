//! Keywords panel logic (no Slint types): rows of the selection, input parsing, suggestions from
//! the project's keyword set and the edits on a [`Project`]. Ported from the egui app's
//! `keyword_panel.rs`; the Slint frontend has no multi-selection yet, so callers pass the ids
//! (today: the current image) and the counts ("3 of 5") appear as soon as several are passed.

use std::collections::{HashMap, HashSet};

use rawgraph_core::keywords::{keyword_depth, keyword_is_within, keyword_key, keyword_leaf, normalize_keyword, normalize_keywords, tree_paths};
use rawgraph_core::ImageId;
use rawgraph_project::{add_keywords_to_list, remove_keyword_from_list, ImageEntry, KeywordCount, Project};

/// One line of the list: a keyword path of the selection (or an ancestor of one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Full path (`Parent|Child`).
    pub path: String,
    pub depth: usize,
    /// Last level, shown.
    pub name: String,
    /// Selected images that carry this keyword or one below it.
    pub count: usize,
    /// Selected images that carry exactly this keyword (0 for a path that only exists as a parent).
    pub exact: usize,
}

impl Row {
    /// "3 of 5" for a selection of several images, empty for one image.
    pub fn count_text(&self, total: usize) -> String {
        if total <= 1 { String::new() } else { format!("{} of {total}", self.count) }
    }
}

/// The rows for the keywords of `selection`: the tree of all their paths, parents first.
pub fn rows(selection: &[&ImageEntry]) -> Vec<Row> {
    let mut within: HashMap<String, usize> = HashMap::new();
    let mut exact: HashMap<String, usize> = HashMap::new();
    let mut all: Vec<&str> = Vec::new();
    let mut listed: HashSet<&str> = HashSet::new();
    for e in selection {
        let mut seen: HashSet<String> = HashSet::new();
        for k in &e.keywords {
            if listed.insert(k) {
                all.push(k);
            }
            let key = keyword_key(k);
            for (i, _) in key.match_indices('|') {
                if seen.insert(key[..i].to_owned()) {
                    *within.entry(key[..i].to_owned()).or_default() += 1;
                }
            }
            if seen.insert(key.clone()) {
                *within.entry(key.clone()).or_default() += 1;
            }
            *exact.entry(key).or_default() += 1;
        }
    }
    let all: Vec<String> = all.into_iter().map(str::to_owned).collect();
    tree_paths(&normalize_keywords(&all))
        .into_iter()
        .map(|path| {
            let key = keyword_key(&path);
            Row { depth: keyword_depth(&path) - 1, name: keyword_leaf(&path).to_owned(), count: within.get(&key).copied().unwrap_or(0), exact: exact.get(&key).copied().unwrap_or(0), path }
        })
        .collect()
}

/// Text of the add field -> keywords: separated by comma, semicolon or new line; `|` makes levels.
pub fn parse_input(text: &str) -> Vec<String> {
    normalize_keywords(text.split([',', ';', '\n']))
}

/// Keywords of the project that match what is typed (prefix of the path or of its last level
/// first, then any part), leaving out those every selected image carries already.
pub fn suggestions(counts: &[KeywordCount], typed: &str, selection: &[&ImageEntry], limit: usize) -> Vec<String> {
    let needle = keyword_key(typed.rsplit([',', ';']).next().unwrap_or("").trim());
    if needle.is_empty() {
        return Vec::new();
    }
    let mut carried: HashMap<String, usize> = HashMap::new();
    for e in selection {
        for k in &e.keywords {
            *carried.entry(keyword_key(k)).or_default() += 1;
        }
    }
    let carried_by_all = |k: &str| !selection.is_empty() && carried.get(&keyword_key(k)).copied() == Some(selection.len());
    let (mut starts, mut contains): (Vec<&KeywordCount>, Vec<&KeywordCount>) = (Vec::new(), Vec::new());
    for c in counts.iter().filter(|c| !carried_by_all(&c.keyword)) {
        let (path, leaf) = (keyword_key(&c.keyword), keyword_key(keyword_leaf(&c.keyword)));
        if path.starts_with(&needle) || leaf.starts_with(&needle) {
            starts.push(c);
        } else if path.contains(&needle) {
            contains.push(c);
        }
    }
    starts.sort_by_key(|c| std::cmp::Reverse(c.images));
    contains.sort_by_key(|c| std::cmp::Reverse(c.images));
    starts.into_iter().chain(contains).take(limit).map(|c| c.keyword.clone()).collect()
}

/// Replaces the last item of the typed text with `suggestion` (what Tab and a click do).
pub fn complete(typed: &str, suggestion: &str) -> String {
    match typed.rfind([',', ';']) {
        Some(i) => format!("{} {suggestion}", &typed[..=i]),
        None => suggestion.to_owned(),
    }
}

/// "no image selected" / "1 image" / "3 images selected".
pub fn selection_text(total: usize) -> String {
    match total {
        0 => "no image selected".to_owned(),
        1 => "1 image".to_owned(),
        n => format!("{n} images selected"),
    }
}

fn images_text(n: usize) -> String {
    format!("{n} image{}", if n == 1 { "" } else { "s" })
}

// ------------------------------------------------------------------ edits on the project
// Each returns the images that changed; the caller marks the project dirty (Live Save) when
// the result is not empty.

fn edit(project: &mut Project, ids: &[ImageId], f: impl Fn(&mut Vec<String>) -> bool) -> Vec<ImageId> {
    ids.iter().copied().filter(|&id| project.image_mut(id).is_some_and(|e| f(&mut e.keywords))).collect()
}

/// Adds the keywords in `text` to every image in `ids`.
pub fn add(project: &mut Project, ids: &[ImageId], text: &str) -> Vec<ImageId> {
    let new = parse_input(text);
    if new.is_empty() { Vec::new() } else { edit(project, ids, |list| add_keywords_to_list(list, &new)) }
}

/// Removes a keyword and everything below it.
pub fn remove(project: &mut Project, ids: &[ImageId], path: &str) -> Vec<ImageId> {
    edit(project, ids, |list| {
        let before = list.len();
        list.retain(|k| !keyword_is_within(k, path));
        list.len() != before
    })
}

/// Removes exactly one keyword path (not what is below it).
pub fn remove_exact(project: &mut Project, ids: &[ImageId], path: &str) -> Vec<ImageId> {
    edit(project, ids, |list| remove_keyword_from_list(list, path))
}

/// Renames a keyword in the whole project (the new name may be a path); empty/unchanged = nothing.
pub fn rename_everywhere(project: &mut Project, from: &str, to: &str) -> Vec<ImageId> {
    match normalize_keyword(to) {
        Some(to) if keyword_key(&to) != keyword_key(from) || to != from => {
            let ids: Vec<ImageId> = project.images().iter().map(|e| e.id).collect();
            edit(project, &ids, |list| rawgraph_core::keywords::rename_in_list(list, from, &to))
        }
        _ => Vec::new(),
    }
}

pub fn added_note(typed: &str, changed: usize) -> String {
    match (parse_input(typed).len(), changed) {
        (0, _) => String::new(),
        (_, 0) => "Already there".to_owned(),
        (_, n) => format!("Added to {}", images_text(n)),
    }
}

pub fn removed_note(path: &str, changed: usize) -> String {
    format!("Removed \"{}\" from {}", keyword_leaf(path), images_text(changed))
}

pub fn renamed_note(changed: usize) -> String {
    format!("Renamed in {}", images_text(changed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(id: u64, keywords: &[&str]) -> ImageEntry {
        ImageEntry {
            id: ImageId(id),
            uuid: format!("{id:032x}"),
            path: PathBuf::from(format!("img{id}.png")),
            content_hash: String::new(),
            file_size: 0,
            modified_unix_ms: None,
            capture: Default::default(),
            rating: 0,
            flag: rawgraph_project::Flag::None,
            color_label: None,
            keywords: normalize_keywords(keywords.iter().copied()),
            missing: false,
        }
    }

    fn texts(rows: &[Row]) -> Vec<(String, usize, usize, usize)> {
        rows.iter().map(|r| (r.path.clone(), r.depth, r.count, r.exact)).collect()
    }

    #[test]
    fn rows_count_the_selection_and_show_the_hierarchy() {
        let (a, b, c) = (entry(1, &["Reise|Italien|Rom", "Food"]), entry(2, &["Reise|Italien", "food"]), entry(3, &[]));
        let r = rows(&[&a, &b, &c]);
        assert_eq!(
            texts(&r),
            vec![("Food".into(), 0, 2, 2), ("Reise".into(), 0, 2, 0), ("Reise|Italien".into(), 1, 2, 1), ("Reise|Italien|Rom".into(), 2, 1, 1)]
        );
        assert_eq!(r[3].name, "Rom");
        assert_eq!(r[3].count_text(3), "1 of 3");
        assert_eq!(r[3].count_text(1), "");
        assert!(rows(&[&c]).is_empty());
    }

    #[test]
    fn input_is_split_and_normalised() {
        assert_eq!(parse_input(" Reise | Graz , food;  FOOD\nneu "), vec!["food".to_owned(), "neu".to_owned(), "Reise|Graz".to_owned()]);
        assert!(parse_input(" , ; ").is_empty());
    }

    #[test]
    fn suggestions_prefer_prefixes_and_skip_what_everyone_has() {
        let counts = vec![
            KeywordCount { keyword: "Food".into(), images: 9 },
            KeywordCount { keyword: "Reise|Rom".into(), images: 2 },
            KeywordCount { keyword: "Roman".into(), images: 5 },
            KeywordCount { keyword: "Wiese".into(), images: 7 },
            KeywordCount { keyword: "Reise|Prom".into(), images: 1 },
        ];
        let a = entry(1, &["Food"]);
        assert_eq!(suggestions(&counts, "ro", &[&a], 10), vec!["Roman", "Reise|Rom", "Reise|Prom"]);
        assert!(suggestions(&counts, "FO", &[&a], 10).is_empty());
        assert_eq!(suggestions(&counts, "FO", &[], 10), vec!["Food"]);
        assert_eq!(suggestions(&counts, "x, ro", &[&a], 1), vec!["Roman"]);
        assert!(suggestions(&counts, "  ", &[&a], 5).is_empty());
        assert_eq!(complete("x, ro", "Roman"), "x, Roman");
        assert_eq!(complete("ro", "Roman"), "Roman");
    }

    #[test]
    fn texts_for_selection_and_notes() {
        assert_eq!(selection_text(0), "no image selected");
        assert_eq!(selection_text(1), "1 image");
        assert_eq!(selection_text(4), "4 images selected");
        assert_eq!(added_note("a", 0), "Already there");
        assert_eq!(added_note(" ; ", 0), "");
        assert_eq!(added_note("a", 2), "Added to 2 images");
        assert_eq!(removed_note("Reise|Rom", 1), "Removed \"Rom\" from 1 image");
        assert_eq!(renamed_note(3), "Renamed in 3 images");
    }
}
