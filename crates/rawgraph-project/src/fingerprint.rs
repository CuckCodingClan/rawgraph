//! Inexpensive folder snapshots for background change detection.
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// File identities in path order; a failed traversal must not be treated as an empty folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderFingerprint(Vec<(PathBuf, u64, Option<SystemTime>)>);

impl FolderFingerprint {
    /// For tests and callers that already listed the files: (relative path, size, mtime).
    pub fn from_entries(mut files: Vec<(PathBuf, u64, Option<SystemTime>)>) -> Self {
        files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Self(files)
    }
}

/// Walk a folder off the UI thread. Symlinks to directories are not followed.
pub fn fingerprint_folder(folder: &Path, recursive: bool, supported: &dyn Fn(&Path) -> bool) -> io::Result<FolderFingerprint> {
    let mut pending = vec![folder.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() && recursive {
                pending.push(path);
            } else if (kind.is_file() || kind.is_symlink()) && supported(&path) {
                let meta = entry.metadata()?;
                if meta.is_file() {
                    let relative = path.strip_prefix(folder).map_err(io::Error::other)?;
                    files.push((relative.to_path_buf(), meta.len(), meta.modified().ok()));
                }
            }
        }
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(FolderFingerprint(files))
}
