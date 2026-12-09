//! About dialog (ui/about.slint): the build identity from `build_info`, a copy button per row and "Copy all".
//! Opened from the status bar's build text and from the app menu (Action::About).

use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{AboutField, AboutState, MainWindow};

/// `AboutState.copied`: nothing / every row.
const NONE: i32 = -1;
const ALL: i32 = -2;
/// How long "Copied" stays visible.
const FEEDBACK: Duration = Duration::from_millis(1500);

thread_local! {
    static CLEAR: slint::Timer = slint::Timer::default();
}

/// The text one copy button puts on the clipboard: the value of the row.
fn row_text(fields: &[crate::build_info::Field], index: i32) -> Option<String> {
    usize::try_from(index).ok().and_then(|i| fields.get(i)).map(|f| f.value.clone())
}

/// Fills the rows and the callbacks; called once.
pub fn install(ui: &MainWindow) {
    let s = ui.global::<AboutState>();
    let fields = crate::build_info::fields();
    s.set_version(crate::build_info::VERSION.into());
    let rows: Vec<AboutField> = fields.iter().map(|f| AboutField { label: f.label.into(), value: f.value.as_str().into() }).collect();
    s.set_fields(ModelRc::new(VecModel::from(rows)));
    s.on_copy({
        let weak = ui.as_weak();
        move |index| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(text) = row_text(&fields, index) {
                finish(&ui, crate::metadata::copy_to_clipboard(&text), index);
            }
        }
    });
    s.on_copy_all({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            finish(&ui, crate::metadata::copy_to_clipboard(&crate::build_info::copy_all_text()), ALL);
        }
    });
}

/// Shows "Copied" for `FEEDBACK` (or the error until the next copy).
fn finish(ui: &MainWindow, result: Result<(), String>, what: i32) {
    let s = ui.global::<AboutState>();
    match result {
        Ok(()) => {
            s.set_error(SharedString::default());
            s.set_copied(what);
            let weak = ui.as_weak();
            CLEAR.with(|t| {
                t.start(slint::TimerMode::SingleShot, FEEDBACK, move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.global::<AboutState>().set_copied(NONE);
                    }
                });
            });
        }
        Err(e) => {
            s.set_copied(NONE);
            s.set_error(e.into());
        }
    }
}

/// Status bar build text, app menu > About RawGraph.
pub fn open(ui: &MainWindow) {
    let s = ui.global::<AboutState>();
    s.set_copied(NONE);
    s.set_error(SharedString::default());
    s.set_open(true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_info::Field;

    /// Symbol characters the UI font may lack render as empty boxes (#113, #118): icons come from assets/icons
    /// or are drawn (widgets.slint CheckMark / StarMark / DiamondMark), choices use words. Common typography
    /// (· – — × … ° ← ↑ → ↓ − ›) stays allowed.
    const FORBIDDEN_GLYPHS: [(char, &str); 20] = [
        ('\u{29c9}', "two joined squares (copy)"),
        ('\u{2713}', "check mark"),
        ('\u{2714}', "heavy check mark"),
        ('\u{2715}', "multiplication x"),
        ('\u{2717}', "ballot x"),
        ('\u{25b6}', "black right-pointing triangle"),
        ('\u{25c0}', "black left-pointing triangle"),
        ('\u{25bc}', "black down-pointing triangle"),
        ('\u{25be}', "black down-pointing small triangle"),
        ('\u{23f5}', "play symbol"),
        ('\u{2630}', "hamburger trigram"),
        ('\u{22ee}', "vertical ellipsis"),
        ('\u{2699}', "gear"),
        ('\u{2605}', "black star"),
        ('\u{2606}', "white star"),
        ('\u{25cf}', "black circle"),
        ('\u{25c6}', "black diamond"),
        ('\u{25c7}', "white diamond"),
        ('\u{2588}', "full block"),
        ('\u{270e}', "pencil"),
    ];

    /// Every character of `text`, with Slint `\u{..}` escapes decoded (a glyph written as an escape counts too).
    fn slint_chars(text: &str) -> Vec<char> {
        let mut out: Vec<char> = text.chars().collect();
        let mut rest = text;
        while let Some(i) = rest.find("\\u{") {
            rest = &rest[i + 3..];
            if let Some(end) = rest.find('}') {
                if let Some(c) = u32::from_str_radix(&rest[..end], 16).ok().and_then(char::from_u32) {
                    out.push(c);
                }
            }
        }
        out
    }

    /// Why `c` must not be drawn as text, or `None` when it is fine.
    fn forbidden_glyph(c: char) -> Option<&'static str> {
        if let Some(&(_, name)) = FORBIDDEN_GLYPHS.iter().find(|(g, _)| *g == c) {
            return Some(name);
        }
        match u32::from(c) {
            0x2500..=0x257f => Some("box drawing"),
            0x1f000..=u32::MAX => Some("emoji"),
            _ => None,
        }
    }

    #[test]
    fn no_slint_file_draws_a_copy_symbol_as_text() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "slint") {
                let text = std::fs::read_to_string(&path).unwrap();
                assert!(!text.contains('\u{29c9}'), "{} draws U+29C9 as text", path.display());
            }
        }
    }

    #[test]
    fn no_slint_file_draws_a_symbol_the_ui_font_may_lack() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "slint") {
                let text = std::fs::read_to_string(&path).unwrap();
                for (n, line) in text.lines().enumerate() {
                    for c in slint_chars(line) {
                        if let Some(why) = forbidden_glyph(c) {
                            found.push(format!("{}:{}: U+{:04X} ({why})", path.display(), n + 1, u32::from(c)));
                        }
                    }
                }
            }
        }
        assert!(found.is_empty(), "symbol glyphs drawn as text (use an icon, a drawn mark or a word):\n{}", found.join("\n"));
    }

    #[test]
    fn the_glyph_scan_sees_escapes_and_keeps_common_typography() {
        assert!(slint_chars("text: \"\\u{2713} \";").contains(&'\u{2713}'));
        assert_eq!(forbidden_glyph('\u{2713}'), Some("check mark"));
        assert_eq!(forbidden_glyph('\u{1f4cb}'), Some("emoji"));
        assert_eq!(forbidden_glyph('\u{2502}'), Some("box drawing"));
        for ok in ['\u{b7}', '\u{2013}', '\u{2014}', '\u{d7}', '\u{2026}', '\u{b0}', '\u{2190}', '\u{2193}', '\u{2212}', '\u{203a}'] {
            assert_eq!(forbidden_glyph(ok), None, "U+{:04X} is common typography", u32::from(ok));
        }
    }

    #[test]
    fn a_copy_button_copies_its_own_row() {
        let fields = vec![Field { label: "Version", value: "1".into() }, Field { label: "Branch", value: "main".into() }];
        assert_eq!(row_text(&fields, 1).as_deref(), Some("main"));
        assert_eq!(row_text(&fields, 0).as_deref(), Some("1"));
        assert_eq!(row_text(&fields, 2), None);
        assert_eq!(row_text(&fields, NONE), None);
        assert_eq!(row_text(&fields, ALL), None);
    }
}
