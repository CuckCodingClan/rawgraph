use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    // SVG icons (assets/icons) are embedded in the binary; nothing is read from disk at run time.
    let config = slint_build::CompilerConfiguration::new().embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/main.slint", config).unwrap();
    build_id();
}

/// Runs git in the crate folder. `safe.directory=*`: the checkout often lives on a network share owned by
/// another user, where git otherwise refuses with "dubious ownership".
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(["-c", "safe.directory=*"]).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned()).filter(|s| !s.is_empty())
}

/// Build identity shown in the status bar, the window title and About (`RAWGRAPH_BUILD_*`): version
/// `YYMM.n` = month of the commit and its number in that month on this branch (the project's monthly
/// counter), short commit hash, branch and commit date. Without git: the Cargo version and "unknown".
fn build_id() {
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]).map(PathBuf::from) {
        watch_git(&dir);
    }
    let hash = git(&["rev-parse", "--short=7", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let hash_full = git(&["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let profile = std::env::var("PROFILE").unwrap_or_default();
    let date = git(&["show", "-s", "--format=%cs", "HEAD"]).unwrap_or_default();
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let version = month_version(&date).unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    println!("cargo:rustc-env=RAWGRAPH_BUILD_VERSION={version}");
    println!("cargo:rustc-env=RAWGRAPH_BUILD_HASH={hash}");
    println!("cargo:rustc-env=RAWGRAPH_BUILD_BRANCH={branch}");
    println!("cargo:rustc-env=RAWGRAPH_BUILD_DATE={date}");
    println!("cargo:rustc-env=RAWGRAPH_BUILD_HASH_FULL={hash_full}");
    println!("cargo:rustc-env=RAWGRAPH_BUILD_PROFILE={profile}");
}

/// `2612.14` for the 14th commit of December 2026 on this branch (first-parent: a merged branch counts once).
fn month_version(date: &str) -> Option<String> {
    let mut parts = date.split('-');
    let (y, m) = (parts.next()?, parts.next()?);
    let since = format!("--since={y}-{m}-01T00:00:00");
    let n = git(&["rev-list", "--count", "--first-parent", &since, "HEAD"])?;
    Some(format!("{}{m}.{n}", y.get(2..)?))
}

/// Recompute the identity when HEAD moves (checkout, commit, pull). Only files that exist are watched:
/// Cargo reruns the script on every build for a missing one.
fn watch_git(dir: &Path) {
    let watch = |p: PathBuf| {
        if p.exists() {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    };
    watch(dir.join("HEAD"));
    if let Some(common) = git(&["rev-parse", "--git-common-dir"]).map(PathBuf::from) {
        let common = if common.is_absolute() { common } else { dir.join(common) };
        watch(common.join("packed-refs"));
        if let Some(r) = git(&["symbolic-ref", "-q", "HEAD"]) {
            watch(common.join(r));
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
}
