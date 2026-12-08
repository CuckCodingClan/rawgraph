//! Identity of this build (from build.rs): something to quote when reporting what a build does.

pub const VERSION: &str = env!("RAWGRAPH_BUILD_VERSION");
pub const HASH: &str = env!("RAWGRAPH_BUILD_HASH");
pub const BRANCH: &str = env!("RAWGRAPH_BUILD_BRANCH");
pub const DATE: &str = env!("RAWGRAPH_BUILD_DATE");

/// Short form for the status bar and the window title: `2612.14 · b1d36cf`.
pub fn short() -> String {
    format!("{VERSION} · {HASH}")
}

/// Long form for About: `RawGraph 2612.14 (b1d36cf, main, 2026-12-07)`.
pub fn long() -> String {
    let mut extra = vec![HASH.to_owned()];
    if !BRANCH.is_empty() && BRANCH != "HEAD" {
        extra.push(BRANCH.to_owned());
    }
    if !DATE.is_empty() {
        extra.push(DATE.to_owned());
    }
    format!("RawGraph {VERSION} ({})", extra.join(", "))
}

#[cfg(test)]
mod tests {
    #[test]
    fn identity_is_filled_in() {
        assert!(!super::VERSION.is_empty());
        assert!(!super::HASH.is_empty());
        assert!(super::long().starts_with("RawGraph "));
        assert!(super::short().contains(super::HASH));
    }
}
