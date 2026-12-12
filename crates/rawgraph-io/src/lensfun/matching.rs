//! Camera and lens lookup with lensfun's fuzzy name rule.
//!
//! Port of `lfFuzzyStrCmp` (lensfun `auxfun.cpp`) in its default "all words" mode: both strings are
//! split into words by character class (a run of digits and dots, a run of punctuation, or a run of
//! anything else), a trailing `.0` of a number is dropped, solitary punctuation and a solitary `f`
//! are ignored (`F2.8`, `f/2.8` and `2.8` agree), the words are case-folded and sorted. Every
//! word of the pattern must occur in the candidate (so numbers have to match exactly: `28-70` never
//! matches `24-70`); the score is `200 * matched / (pattern words + candidate words)`, so the
//! shortest candidate that contains the whole pattern wins.
//!
//! Deviation from lensfun: lensfun returns every candidate with a non-zero score; here a score
//! below [`MIN_SCORE`] is no match, so a two-word EXIF string cannot pick a long unrelated lens.

use super::model::{Camera, Database, Lens};

/// Smallest score that counts as a match.
pub const MIN_SCORE: i32 = 50;

fn is_punct(c: char) -> bool {
    c.is_ascii_punctuation()
}

/// lensfun's `Split`: case-folded, sorted words.
fn split(s: &str) -> Vec<String> {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        while i < c.len() && c[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= c.len() {
            break;
        }
        let start = i;
        let first = c[i];
        i += 1;
        let mut strip = 0;
        if first.is_ascii_digit() {
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            if i - start >= 2 && c[i - 2] == '.' && c[i - 1] == '0' {
                strip = 2;
            }
        } else if is_punct(first) {
            while i < c.len() && is_punct(c[i]) {
                i += 1;
            }
        } else {
            while i < c.len() && !c[i].is_ascii_whitespace() && !c[i].is_ascii_digit() && !is_punct(c[i]) {
                i += 1;
            }
        }
        let solitary = i - start == 1 && (is_punct(first) || first.eq_ignore_ascii_case(&'f'));
        if solitary && first != '*' && first != '+' {
            continue;
        }
        out.push(c[start..i - strip].iter().collect::<String>().to_lowercase());
    }
    out.sort();
    out
}

/// lensfun's `Compare` with `match_all_words = true`: 0 when a pattern word is missing.
fn compare(pattern: &[String], text: &[String]) -> i32 {
    if pattern.is_empty() || text.is_empty() {
        return 0;
    }
    let mut mi = 0;
    for p in pattern {
        loop {
            let Some(t) = text.get(mi) else { return 0 };
            match p.as_str().cmp(t.as_str()) {
                std::cmp::Ordering::Equal => break,
                std::cmp::Ordering::Less => return 0,
                std::cmp::Ordering::Greater => mi += 1,
            }
        }
        mi += 1;
    }
    (pattern.len() as i32 * 200) / (pattern.len() + text.len()) as i32
}

/// Score 0..=100 of `text` for the search string `pattern` (0: not all words of the pattern occur).
pub fn fuzzy_score(pattern: &str, text: &str) -> i32 {
    compare(&split(pattern), &split(text))
}

fn best_score(pattern: &[String], names: &[String]) -> i32 {
    names.iter().map(|n| compare(pattern, &split(n))).max().unwrap_or(0)
}

/// The camera entry for the EXIF `Make` / `Model` (`make` only has to share its first word with the
/// entry's maker, as in "Canon" / "Canon Inc.").
pub fn find_camera<'a>(db: &'a Database, make: Option<&str>, model: &str) -> Option<&'a Camera> {
    let pattern = split(model);
    let make = make.map(str::to_lowercase);
    db.cameras
        .iter()
        .filter(|c| match (&make, c.maker.split_whitespace().next()) {
            (Some(m), Some(w)) if !m.trim().is_empty() => m.contains(&w.to_lowercase()),
            _ => true,
        })
        .map(|c| (best_score(&pattern, &c.models), c))
        .filter(|(s, _)| *s >= MIN_SCORE)
        .max_by_key(|(s, _)| *s)
        .map(|(_, c)| c)
}

/// The lens entry for the EXIF `LensModel` on `camera`. A lens must fit the camera's mount (the
/// same mount, or one the mount's `<compat>` list names, so EF lenses work on RF bodies); among
/// equal scores the lens of the camera's own mount wins. Without a camera every mount is allowed.
pub fn find_lens<'a>(db: &'a Database, lens_name: &str, camera: Option<&Camera>) -> Option<&'a Lens> {
    let pattern = split(lens_name);
    db.lenses
        .iter()
        .filter(|l| camera.is_none_or(|c| l.mounts.iter().any(|m| db.mount_fits(&c.mount, m))))
        .map(|l| (best_score(&pattern, &l.models), l))
        .filter(|(s, _)| *s >= MIN_SCORE)
        .max_by_key(|(s, l)| (*s, camera.is_some_and(|c| l.mounts.iter().any(|m| m.eq_ignore_ascii_case(&c.mount)))))
        .map(|(_, l)| l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_follow_lensfun_rules() {
        assert_eq!(split("Canon RF28-70mm F2 L USM"), ["2", "28", "70", "canon", "l", "mm", "rf", "usm"]);
        assert_eq!(split("f/2.8L IS 24.0"), ["2.8", "24", "is", "l"]);
        assert_eq!(split("F4-7.1"), ["4", "7.1"]);
        // '+' and '*' are the solitary symbols that stay.
        assert_eq!(split("2x +1 * - /"), ["*", "+", "1", "2", "x"]);
    }

    #[test]
    fn numbers_must_match_exactly() {
        assert!(fuzzy_score("RF28-70mm F2 L USM", "Canon RF 28-70mm F2 L USM") > 90);
        assert_eq!(fuzzy_score("RF24-70mm F2 L USM", "Canon RF 28-70mm F2 L USM"), 0);
        assert_eq!(fuzzy_score("RF28-70mm F2.8 L USM", "Canon RF 28-70mm F2 L USM"), 0);
        assert!(fuzzy_score("rf28-70MM f2 l usm", "Canon RF 28-70mm F2 L USM") > 90);
    }
}
