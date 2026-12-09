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

    /// Symbol characters the UI font lacks render as empty boxes; icons come from assets/icons (#113).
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
    fn a_copy_button_copies_its_own_row() {
        let fields = vec![Field { label: "Version", value: "1".into() }, Field { label: "Branch", value: "main".into() }];
        assert_eq!(row_text(&fields, 1).as_deref(), Some("main"));
        assert_eq!(row_text(&fields, 0).as_deref(), Some("1"));
        assert_eq!(row_text(&fields, 2), None);
        assert_eq!(row_text(&fields, NONE), None);
        assert_eq!(row_text(&fields, ALL), None);
    }
}
