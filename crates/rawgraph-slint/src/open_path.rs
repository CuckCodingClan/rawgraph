//! Opens a folder in the system file manager (Explorer, Finder, xdg-open); shared by the export and source
//! cards and the node boxes.

use std::path::{Path, PathBuf};

/// Program and arguments that open the folder `path` in the file manager of `os` (`std::env::consts::OS`).
pub fn open_args(os: &str, path: &Path) -> (String, Vec<String>) {
    match os {
        // One argument with backslashes: explorer mis-parses forward slashes.
        "windows" => ("explorer".to_owned(), vec![path.display().to_string().replace('/', "\\")]),
        "macos" => ("open".to_owned(), vec![path.display().to_string()]),
        _ => ("xdg-open".to_owned(), vec![path.display().to_string()]),
    }
}

/// The name of the system file manager for hints ("Click to open in Explorer").
pub fn file_manager_name(os: &str) -> &'static str {
    match os {
        "windows" => "Explorer",
        "macos" => "Finder",
        _ => "file manager",
    }
}

/// The folder to open for `path`: itself, else its nearest existing ancestor.
pub fn nearest_existing(path: &Path) -> Option<PathBuf> {
    path.ancestors().filter(|a| !a.as_os_str().is_empty()).find(|a| a.is_dir()).map(Path::to_path_buf)
}

/// Opens `path` (or its nearest existing ancestor) in the file manager without waiting for it.
/// Returns the folder that was opened so the caller can tell the user when it is not `path`.
pub fn open_folder(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("No folder set".to_owned());
    }
    let target = nearest_existing(path).ok_or_else(|| format!("Folder does not exist: {}", path.display()))?;
    let (program, args) = open_args(std::env::consts::OS, &target);
    // Only a spawn failure is an error: explorer exits with code 1 even when it worked.
    std::process::Command::new(&program)
        .args(&args)
        .spawn()
        .map(|_| target)
        .map_err(|e| format!("Cannot open the file manager ({program}): {e}"))
}

/// Status text for the result of `open_folder(requested)`.
pub fn open_message(requested: &Path, result: &Result<PathBuf, String>) -> Option<String> {
    match result {
        Ok(opened) if opened.as_path() != requested => {
            Some(format!("Folder does not exist yet \u{2014} opened {}", opened.display()))
        }
        Ok(_) => None,
        Err(e) => Some(e.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_command_per_os() {
        let p = Path::new("C:/out/dir");
        assert_eq!(open_args("windows", p), ("explorer".to_owned(), vec!["C:\\out\\dir".to_owned()]));
        let p = Path::new("/out/dir");
        assert_eq!(open_args("macos", p), ("open".to_owned(), vec!["/out/dir".to_owned()]));
        assert_eq!(open_args("linux", p), ("xdg-open".to_owned(), vec!["/out/dir".to_owned()]));
        assert_eq!(open_args("freebsd", p).0, "xdg-open");
    }

    #[test]
    fn file_manager_names() {
        assert_eq!(file_manager_name("windows"), "Explorer");
        assert_eq!(file_manager_name("macos"), "Finder");
        assert_eq!(file_manager_name("linux"), "file manager");
    }

    #[test]
    fn missing_child_falls_back_to_nearest_ancestor() {
        let base = std::env::temp_dir();
        let missing = base.join("rawgraph-no-such-dir-101").join("deeper");
        assert_eq!(nearest_existing(&missing), Some(base.clone()));
        assert_eq!(nearest_existing(&base), Some(base.clone()));
        let msg = open_message(&missing, &Ok(base.clone())).unwrap();
        assert!(msg.starts_with("Folder does not exist yet"), "{msg}");
        assert_eq!(open_message(&base, &Ok(base.clone())), None);
    }

    #[test]
    fn empty_path_is_an_error() {
        assert_eq!(open_folder(Path::new("")), Err("No folder set".to_owned()));
        assert_eq!(nearest_existing(Path::new("")), None);
    }
}
