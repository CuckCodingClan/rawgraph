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

pub const HASH_FULL: &str = env!("RAWGRAPH_BUILD_HASH_FULL");
pub const PROFILE: &str = env!("RAWGRAPH_BUILD_PROFILE");

const UNKNOWN: &str = "unknown";
const REPO_URL: &str = "https://github.com/CuckCodingClan/rawgraph";

/// One row of the About dialog: a label and its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub label: &'static str,
    pub value: String,
}

/// The raw build values the About rows are made of (parameters so the formatting is testable).
pub struct Identity<'a> {
    pub version: &'a str,
    pub hash_full: &'a str,
    pub branch: &'a str,
    pub date: &'a str,
    /// `debug` / `release`, or empty when unknown.
    pub profile: &'a str,
    pub os: &'a str,
    pub arch: &'a str,
}

fn or_unknown(v: &str) -> String {
    let v = v.trim();
    if v.is_empty() { UNKNOWN.to_owned() } else { v.to_owned() }
}

/// The rows of the About dialog, in display order. `Source` is only there when the commit is known.
pub fn fields_of(id: &Identity) -> Vec<Field> {
    let mut out = vec![
        Field { label: "Version", value: or_unknown(id.version) },
        Field { label: "Commit", value: or_unknown(id.hash_full) },
        Field { label: "Branch", value: or_unknown(id.branch) },
        Field { label: "Commit date", value: or_unknown(id.date) },
        Field { label: "Build", value: or_unknown(id.profile) },
        Field { label: "Platform", value: format!("{} {}", or_unknown(id.os), or_unknown(id.arch)) },
    ];
    let hash = id.hash_full.trim();
    if !hash.is_empty() && hash != UNKNOWN {
        out.push(Field { label: "Source", value: format!("{REPO_URL}/commit/{hash}") });
    }
    out
}

/// One `Label: value` line per field.
pub fn copy_text_of(fields: &[Field]) -> String {
    fields.iter().map(|f| format!("{}: {}", f.label, f.value)).collect::<Vec<_>>().join("\n")
}

/// Rows of the About dialog for this build.
pub fn fields() -> Vec<Field> {
    let profile = if !PROFILE.is_empty() {
        PROFILE
    } else if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    fields_of(&Identity {
        version: VERSION,
        hash_full: HASH_FULL,
        branch: BRANCH,
        date: DATE,
        profile,
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
    })
}

/// Everything the About dialog shows as text, for "Copy all".
pub fn copy_all_text() -> String {
    copy_text_of(&fields())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Identity<'static> {
        Identity { version: "2612.14", hash_full: "b1d36cf0123456789abcdef0123456789abcdef0", branch: "main", date: "2026-12-07", profile: "release", os: "linux", arch: "x86_64" }
    }

    #[test]
    fn identity_is_filled_in() {
        assert!(!VERSION.is_empty());
        assert!(!HASH.is_empty());
        assert!(long().starts_with("RawGraph "));
        assert!(short().contains(HASH));
    }

    #[test]
    fn every_label_is_present_once() {
        let f = fields_of(&sample());
        let labels: Vec<&str> = f.iter().map(|f| f.label).collect();
        assert_eq!(labels, ["Version", "Commit", "Branch", "Commit date", "Build", "Platform", "Source"]);
        assert_eq!(f[1].value, "b1d36cf0123456789abcdef0123456789abcdef0");
        assert_eq!(f[5].value, "linux x86_64");
        assert_eq!(f[6].value, "https://github.com/CuckCodingClan/rawgraph/commit/b1d36cf0123456789abcdef0123456789abcdef0");
    }

    #[test]
    fn empty_values_show_as_unknown_and_source_is_left_out() {
        let id = Identity { version: "", hash_full: "unknown", branch: " ", date: "", profile: "", os: "", arch: "" };
        let f = fields_of(&id);
        assert!(f.iter().all(|f| f.label != "Source"));
        assert!(f.iter().all(|f| !f.value.is_empty()));
        assert_eq!(f[0].value, "unknown");
        assert_eq!(f[2].value, "unknown");
        assert_eq!(f[5].value, "unknown unknown");
        let empty_hash = Identity { hash_full: "", ..id };
        assert!(fields_of(&empty_hash).iter().all(|f| f.label != "Source"));
    }

    #[test]
    fn copy_all_has_one_line_per_field() {
        let f = fields_of(&sample());
        let text = copy_text_of(&f);
        assert_eq!(text.lines().count(), f.len());
        for (line, field) in text.lines().zip(&f) {
            assert_eq!(line, format!("{}: {}", field.label, field.value));
        }
        assert!(text.contains("Version: 2612.14"));
    }

    #[test]
    fn this_build_has_the_core_rows() {
        let text = copy_all_text();
        for label in ["Version: ", "Commit: ", "Branch: ", "Commit date: ", "Build: ", "Platform: "] {
            assert!(text.contains(label), "{label}");
        }
        let build = fields().into_iter().find(|f| f.label == "Build").unwrap();
        assert!(!build.value.is_empty());
    }
}
