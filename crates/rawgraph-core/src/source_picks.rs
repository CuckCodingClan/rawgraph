//! Single-image picks of a Source: excluded images and extra files (see `NodeData::SourceSet`).
//!
//! `Picks` is the editable form of a Source's data. It is read from the node, changed by pure
//! methods (every method answers whether something changed) and written back, so each edit is
//! one graph change (one undo step). Paths are compared normalised (`normalize_path`: case,
//! separators), so a pick survives a re-import or relink exactly like the folder does.

use std::collections::{BTreeSet, HashSet};

use crate::capture::{normalize_path, path_in_folder};
use crate::graph::{ImageId, Mode, Node, NodeData};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picks {
    pub folder: String,
    pub recursive: bool,
    /// Normalised paths left out of the Source.
    pub excluded: BTreeSet<String>,
    /// Absolute paths of files added by hand, in their order.
    pub extra: Vec<String>,
}

/// How many of the given catalog files the Source lists / leaves out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub members: usize,
    pub excluded: usize,
}

/// What [`Picks::add_files`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Added {
    /// New entries of the file list.
    pub added: usize,
    /// Files that were excluded and are part of the Source again.
    pub reincluded: usize,
}

impl Picks {
    /// The picks of a Source node (All values); `None` for other nodes and for a legacy Source
    /// without data (it lists every image).
    pub fn of(node: &Node) -> Option<Picks> {
        if !node.kind.is_source() {
            return None;
        }
        let (folder, excluded, extra) = node.all_data()?.source_parts()?;
        Some(Picks {
            folder: folder.to_owned(),
            recursive: node.all_toggle("subfolders"),
            excluded: excluded.cloned().unwrap_or_default(),
            extra: extra.to_vec(),
        })
    }

    /// Stores the picks in the All values of `node` (plain `Folder` data when there are none).
    pub fn write(&self, node: &mut Node) -> bool {
        if !node.kind.is_source() {
            return false;
        }
        let mode = node.mode;
        node.mode = Mode::All;
        let ok = node.set_data(ImageId(0), Some(NodeData::source(self.folder.clone(), self.excluded.clone(), self.extra.clone())));
        node.mode = mode;
        ok
    }

    /// A Source of exactly these files (no folder).
    pub fn of_files(files: Vec<String>) -> Picks {
        Picks { extra: files, ..Picks::default() }
    }

    /// True for a Source that is a hand-made list of files (no folder).
    pub fn is_file_list(&self) -> bool {
        self.folder.is_empty() && !self.extra.is_empty()
    }

    pub fn in_folder(&self, path: &str) -> bool {
        !self.folder.is_empty() && path_in_folder(path, &self.folder, self.recursive)
    }

    pub fn in_extra(&self, path: &str) -> bool {
        let k = normalize_path(path);
        self.extra.iter().any(|e| normalize_path(e) == k)
    }

    /// The Source would list the file if it were not excluded.
    pub fn listed(&self, path: &str) -> bool {
        self.in_folder(path) || self.in_extra(path)
    }

    pub fn is_excluded(&self, path: &str) -> bool {
        !self.excluded.is_empty() && self.excluded.contains(&normalize_path(path))
    }

    /// The file is a member of the Source.
    pub fn includes(&self, path: &str) -> bool {
        self.listed(path) && !self.is_excluded(path)
    }

    /// Leaves the files out (files the Source does not list are ignored). True if something changed.
    pub fn exclude<'a>(&mut self, paths: impl IntoIterator<Item = &'a str>) -> bool {
        let mut changed = false;
        for p in paths {
            if self.listed(p) {
                changed |= self.excluded.insert(normalize_path(p));
            }
        }
        changed
    }

    /// Takes the files back in. True if something changed.
    pub fn include<'a>(&mut self, paths: impl IntoIterator<Item = &'a str>) -> bool {
        let mut changed = false;
        for p in paths {
            changed |= self.excluded.remove(&normalize_path(p));
        }
        changed
    }

    /// Takes every excluded file back in.
    pub fn include_all(&mut self) -> bool {
        let changed = !self.excluded.is_empty();
        self.excluded.clear();
        changed
    }

    /// Adds files: a file of the folder (or of the list) that was excluded is included again,
    /// one the Source already lists is left alone, any other joins the file list.
    pub fn add_files(&mut self, paths: &[String]) -> Added {
        let mut out = Added::default();
        let mut keys: HashSet<String> = self.extra.iter().map(|e| normalize_path(e)).collect();
        for p in paths {
            let k = normalize_path(p);
            if self.excluded.contains(&k) && self.listed(p) {
                self.excluded.remove(&k);
                out.reincluded += 1;
            } else if self.in_folder(p) || keys.contains(&k) {
                // Already a member.
            } else {
                self.excluded.remove(&k);
                keys.insert(k);
                self.extra.push(p.clone());
                out.added += 1;
            }
        }
        out
    }

    /// Counts the given catalog files (paths) the Source lists and leaves out.
    pub fn counts<S: AsRef<str>>(&self, paths: impl IntoIterator<Item = S>) -> Counts {
        let extra: HashSet<String> = self.extra.iter().map(|e| normalize_path(e)).collect();
        let mut c = Counts::default();
        for p in paths {
            let p = p.as_ref();
            if self.in_folder(p) || (!extra.is_empty() && extra.contains(&normalize_path(p))) {
                if self.is_excluded(p) {
                    c.excluded += 1;
                } else {
                    c.members += 1;
                }
            }
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{Graph, NodeKind};

    fn picks(folder: &str, recursive: bool) -> Picks {
        Picks { folder: folder.to_owned(), recursive, ..Picks::default() }
    }

    #[test]
    fn exclude_and_include_use_normalised_paths_and_ignore_foreign_files() {
        let mut p = picks("C:/Photos", false);
        assert!(p.exclude(["c:\\photos\\A.jpg", "D:/elsewhere/x.jpg"]));
        assert_eq!(p.excluded.len(), 1, "a file the Source does not list is ignored");
        assert!(p.is_excluded("C:/Photos/a.JPG"));
        assert!(!p.includes("C:/Photos/a.jpg"));
        assert!(!p.exclude(["C:/Photos/a.jpg"]), "already excluded: no change");
        assert!(p.include(["C:/PHOTOS/a.jpg"]));
        assert!(p.includes("C:/Photos/a.jpg"));
        assert!(!p.include(["C:/Photos/a.jpg"]));
        assert!(p.exclude(["C:/Photos/a.jpg", "C:/Photos/b.jpg"]));
        assert!(p.include_all());
        assert!(!p.include_all());
    }

    #[test]
    fn add_files_reincludes_folder_files_and_never_duplicates() {
        let mut p = picks("C:/Photos", false);
        p.exclude(["C:/Photos/a.jpg"]);
        let out = p.add_files(&["C:/photos/A.JPG".into(), "C:/Photos/b.jpg".into(), "D:/x/c.jpg".into(), "d:\\x\\C.jpg".into(), "D:/x/d.jpg".into()]);
        assert_eq!(out, Added { added: 2, reincluded: 1 });
        assert_eq!(p.extra, vec!["D:/x/c.jpg".to_owned(), "D:/x/d.jpg".to_owned()]);
        assert!(p.excluded.is_empty());
        // An excluded extra file comes back through add_files too.
        p.exclude(["D:/x/c.jpg"]);
        assert_eq!(p.add_files(&["D:/x/c.jpg".into()]), Added { added: 0, reincluded: 1 });
        assert_eq!(p.add_files(&["D:/x/c.jpg".into()]), Added::default());
    }

    #[test]
    fn counts_split_members_and_excluded_and_file_lists_have_no_folder() {
        let mut p = picks("C:/Photos", true);
        p.extra.push("D:/x/c.jpg".into());
        p.exclude(["C:/Photos/sub/b.jpg"]);
        let files = ["C:/Photos/a.jpg", "C:/Photos/sub/b.jpg", "D:/x/c.jpg", "E:/other.jpg"];
        assert_eq!(p.counts(files), Counts { members: 2, excluded: 1 });
        assert!(!p.is_file_list());
        let l = Picks::of_files(vec!["D:/x/c.jpg".into()]);
        assert!(l.is_file_list());
        assert_eq!(l.counts(files), Counts { members: 1, excluded: 0 });
    }

    #[test]
    fn round_trip_through_the_node_keeps_plain_folders_plain() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Source, [0.0, 0.0]);
        assert_eq!(Picks::of(g.node(id).unwrap()), None, "legacy Source: no data");
        let n = g.node_mut(id).unwrap();
        assert!(picks("C:/Photos", true).write(n));
        assert_eq!(n.data(ImageId(0)), Some(&NodeData::Folder("C:/Photos".into())));
        let mut p = Picks::of(n).unwrap();
        assert!(p.exclude(["C:/Photos/a.jpg"]));
        assert!(p.write(n));
        assert!(matches!(n.data(ImageId(0)), Some(NodeData::SourceSet { .. })));
        assert_eq!(Picks::of(n).unwrap(), p);
        assert!(p.include_all() && p.write(n));
        assert_eq!(n.data(ImageId(0)), Some(&NodeData::Folder("C:/Photos".into())), "no picks left: the old form again");
        let other = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        assert!(!p.write(g.node_mut(other).unwrap()));
    }
}
