//! Safety of the automated runs: the photo folder is only read. A snapshot of the tree before and
//! after proves it, and `validate` refuses settings that could write into it or disturb real data.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Files (size, modification time), directories (modification time, which changes when an entry
/// is added or removed) and unreadable directories of a folder tree.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub files: Vec<(PathBuf, u64, Option<SystemTime>)>,
    pub dirs: Vec<(PathBuf, Option<SystemTime>)>,
    pub unreadable: Vec<PathBuf>,
}

/// Records the tree below `root` (sorted), to prove that the run did not write there.
pub fn folder_snapshot(root: &Path) -> Snapshot {
    let mut out = Snapshot::default();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        out.dirs.push((dir.clone(), std::fs::metadata(&dir).and_then(|m| m.modified()).ok()));
        let Ok(read) = std::fs::read_dir(&dir) else {
            out.unreadable.push(dir);
            continue;
        };
        for entry in read {
            let Ok(entry) = entry else {
                out.unreadable.push(dir.clone());
                continue;
            };
            let path = entry.path();
            match entry.metadata() {
                Ok(m) if m.is_dir() => stack.push(path),
                Ok(m) => out.files.push((path, m.len(), m.modified().ok())),
                Err(_) => out.unreadable.push(path),
            }
        }
    }
    out.files.sort_by(|a, b| a.0.cmp(&b.0));
    out.dirs.sort_by(|a, b| a.0.cmp(&b.0));
    out.unreadable.sort();
    out
}

fn inside(inner: &Path, outer: &Path) -> bool {
    // Canonical form of the nearest existing ancestor plus the missing rest (a data folder that
    // does not exist yet must compare in the same form as the photo folder).
    let canon = |p: &Path| {
        let mut rest = Vec::new();
        let mut base = p.to_path_buf();
        loop {
            if let Ok(c) = std::fs::canonicalize(&base) {
                return rest.iter().rev().fold(c, |acc, part: &std::ffi::OsString| acc.join(part));
            }
            match (base.file_name().map(std::ffi::OsString::from), base.parent().map(Path::to_path_buf)) {
                (Some(name), Some(parent)) if !parent.as_os_str().is_empty() => {
                    rest.push(name);
                    base = parent;
                }
                _ => return p.to_path_buf(),
            }
        }
    };
    canon(inner).starts_with(canon(outer))
}

fn has_entries(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut r| r.next().is_some())
}

/// Refuses settings that could write into the photo folder or disturb real user data: a missing
/// folder, a data folder inside the photo folder or one that already holds recovery copies or
/// recipes, and an output file (`out_flag` names its flag) inside the photo folder.
pub fn validate(folder: &Path, data_dir: Option<&Path>, out: Option<(&str, &Path)>) -> Result<(), String> {
    if !folder.is_dir() {
        return Err(format!("{} is not a folder", folder.display()));
    }
    if let Some(data) = data_dir {
        if inside(data, folder) {
            return Err(format!("--data-dir {} lies inside the folder that is measured; the run only reads that folder", data.display()));
        }
        for sub in ["recovery", "recipes"] {
            if has_entries(&data.join(sub)) {
                return Err(format!("--data-dir {} already holds {sub} data; use a fresh folder for the benchmark", data.display()));
            }
        }
    }
    if let Some((flag, out)) = out {
        let parent = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        if inside(parent, folder) {
            return Err(format!("{flag} {} lies inside the folder that is measured; the run only reads that folder", out.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_sees_changes_but_is_read_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("a.raw"), b"abc").unwrap();
        std::fs::write(dir.path().join("sub").join("b.raw"), b"de").unwrap();
        let before = folder_snapshot(dir.path());
        assert_eq!(before.files.len(), 2);
        assert_eq!(before.dirs.len(), 2);
        assert!(before.unreadable.is_empty());
        assert_eq!(folder_snapshot(dir.path()), before);
        std::fs::write(dir.path().join("a.raw"), b"abcd").unwrap();
        assert_ne!(folder_snapshot(dir.path()), before);
        assert_eq!(folder_snapshot(&dir.path().join("missing")).unreadable.len(), 1);
    }

    #[test]
    fn validation_refuses_unsafe_locations() {
        let root = tempfile::tempdir().unwrap();
        let photos = root.path().join("photos");
        std::fs::create_dir_all(photos.join("sub")).unwrap();
        let data = root.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let out = root.path().join("out.csv");
        let flag = "--bench-out";
        assert!(validate(&photos, Some(&data), Some((flag, &out))).is_ok());
        assert!(validate(&photos, None, None).is_ok());
        assert!(validate(&root.path().join("nope"), None, None).is_err());
        assert!(validate(&photos, Some(&photos.join("sub").join("data")), None).unwrap_err().contains("inside"));
        assert!(validate(&photos, Some(&data), Some((flag, &photos.join("out.csv")))).unwrap_err().contains("--bench-out"));
        assert!(validate(&photos, Some(&data), Some(("--dump-frame", &photos.join("f.png")))).unwrap_err().contains("--dump-frame"));
        assert!(validate(&photos, Some(&data), Some((flag, Path::new("out.csv")))).is_ok());
        std::fs::create_dir_all(data.join("recovery")).unwrap();
        assert!(validate(&photos, Some(&data), None).is_ok(), "an empty recovery folder is fine");
        std::fs::write(data.join("recovery").join("x.rgproject"), b"1").unwrap();
        assert!(validate(&photos, Some(&data), None).unwrap_err().contains("recovery"));
        std::fs::remove_file(data.join("recovery").join("x.rgproject")).unwrap();
        std::fs::create_dir_all(data.join("recipes")).unwrap();
        std::fs::write(data.join("recipes").join("r.json"), b"1").unwrap();
        assert!(validate(&photos, Some(&data), None).unwrap_err().contains("recipes"));
    }
}
