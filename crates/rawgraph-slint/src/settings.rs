//! Settings window state (View > Settings…): what is persisted (`settings.json` next to the library), what it
//! drives, and the glue to `SettingsState` (ui/settings.slint). The egui app keeps the same options in its
//! eframe storage, which the Slint app cannot read, so Slint has its own file. Options without an effect in the
//! Slint app are shown disabled by the window; they are not stored here.
//! Never does disk work beyond the small settings file; the thumbnail cache trim runs on its own thread.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use rawgraph_project::ThumbCache;
use serde_json::Value;
use slint::ComponentHandle;

use crate::{MainWindow, SettingsState, Shared};

/// Most GiB the thumbnail cache may be given (same range as egui's cache setting).
pub const MAX_GIB: u32 = 128;
/// Same as `thumbs::CACHE_BUDGET` (1 GiB), the size the cache had before this setting existed.
pub const DEFAULT_GIB: u32 = 1;
/// Shown (disabled) for egui's "Editable thumbnail cache", which has no Slint counterpart yet.
const EGUI_EDITABLE_GIB: i32 = 8;
/// Index of 2560 px in the (disabled) preview size selector: the long edge the Slint proxy decodes to.
const PREVIEW_INDEX: i32 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Renderer "CPU only" (false: Automatic).
    pub cpu_only: bool,
    /// Thumbnail cache on disk, GiB.
    pub thumb_gib: u32,
    pub live_save: bool,
    pub always_rewrite: bool,
    /// View tone: 0 Clip, 1 Soft highlights, 2 ACES 2.0. Session only, never written.
    pub tone: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Self { cpu_only: false, thumb_gib: DEFAULT_GIB, live_save: true, always_rewrite: false, tone: crate::render::TONE_ACES }
    }
}

pub fn gib_bytes(gib: u32) -> u64 {
    u64::from(gib.clamp(1, MAX_GIB)) << 30
}

impl Settings {
    /// Unknown keys are ignored, missing or wrongly typed ones keep their default, values are clamped.
    pub fn from_json(text: &str) -> Settings {
        let mut s = Settings::default();
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) else { return s };
        if let Some(r) = map.get("renderer").and_then(Value::as_str) {
            s.cpu_only = r.eq_ignore_ascii_case("cpu");
        }
        if let Some(g) = map.get("thumb_cache_gib").and_then(Value::as_u64) {
            s.thumb_gib = g.clamp(1, u64::from(MAX_GIB)) as u32;
        }
        if let Some(b) = map.get("live_save").and_then(Value::as_bool) {
            s.live_save = b;
        }
        if let Some(b) = map.get("always_rewrite").and_then(Value::as_bool) {
            s.always_rewrite = b;
        }
        s
    }

    pub fn to_json(&self) -> String {
        let renderer = if self.cpu_only { "cpu" } else { "auto" };
        let v = serde_json::json!({
            "renderer": renderer,
            "thumb_cache_gib": self.thumb_gib,
            "live_save": self.live_save,
            "always_rewrite": self.always_rewrite,
        });
        serde_json::to_string_pretty(&v).unwrap_or_default()
    }

    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path).map(|t| Settings::from_json(&t)).unwrap_or_default()
    }

    fn save(&self, path: &Path) {
        if let Err(e) = std::fs::write(path, self.to_json()) {
            eprintln!("settings not saved ({}): {e}", path.display());
        }
    }
}

struct Env {
    ctx: Shared,
    weak: slint::Weak<MainWindow>,
    settings: RefCell<Settings>,
    file: PathBuf,
    cache: Option<Arc<ThumbCache>>,
}

/// Shows `s` in the window.
fn push(ui: &MainWindow, s: &Settings) {
    let w = ui.global::<SettingsState>();
    w.set_tone(i32::from(s.tone));
    w.set_renderer(i32::from(s.cpu_only));
    w.set_gpu_available(crate::render::gpu_present());
    w.set_preview_index(PREVIEW_INDEX);
    w.set_thumb_gib(s.thumb_gib as i32);
    w.set_editable_gib(EGUI_EDITABLE_GIB);
    w.set_live_save(s.live_save);
    w.set_always_rewrite(s.always_rewrite);
}

/// Puts `now` into effect. `before`: what was in effect (`None` at start-up: everything is applied).
fn apply(env: &Env, before: Option<&Settings>, now: &Settings) {
    let differs = |f: fn(&Settings, &Settings) -> bool| before.is_none_or(|b| f(b, now));
    let mut rerender = false;
    if differs(|a, b| a.cpu_only != b.cpu_only) {
        crate::render::set_cpu_only(now.cpu_only);
        rerender = true;
    }
    if differs(|a, b| a.tone != b.tone) {
        crate::render::set_tone(now.tone);
        rerender = true;
    }
    if differs(|a, b| a.always_rewrite != b.always_rewrite) {
        rawgraph_project::set_always_rewrite(now.always_rewrite);
    }
    if differs(|a, b| a.thumb_gib != b.thumb_gib) {
        if let Some(cache) = env.cache.clone() {
            // Trimming reads the cache folder: off the UI thread.
            let bytes = gib_bytes(now.thumb_gib);
            let _ = std::thread::Builder::new().name("rawgraph-thumb-budget".into()).spawn(move || cache.set_budget(bytes));
        }
    }
    if let Ok(mut c) = env.ctx.try_borrow_mut() {
        if differs(|a, b| a.live_save != b.live_save) {
            c.app.live_enabled = now.live_save;
        }
        // At start-up the first project is not open yet: nothing to render.
        if rerender && before.is_some() {
            crate::request_render(&c);
        }
    }
}

fn update(env: &Env, f: impl FnOnce(&mut Settings)) {
    let before = env.settings.borrow().clone();
    let mut now = before.clone();
    f(&mut now);
    if now == before {
        return;
    }
    *env.settings.borrow_mut() = now.clone();
    apply(env, Some(&before), &now);
    if now.to_json() != before.to_json() {
        now.save(&env.file);
    }
    if let Some(ui) = env.weak.upgrade() {
        push(&ui, &now);
    }
}

/// Loads `settings.json` (next to the library at `path`), applies it and wires the window.
pub fn install(ui: &MainWindow, ctx: &Shared, path: &Path, cache: Option<Arc<ThumbCache>>) {
    let file = path.with_file_name("settings.json");
    let settings = Settings::load(&file);
    let env = Rc::new(Env { ctx: ctx.clone(), weak: ui.as_weak(), settings: RefCell::new(settings.clone()), file, cache });
    apply(&env, None, &settings);
    push(ui, &settings);
    let w = ui.global::<SettingsState>();
    w.on_set_tone({
        let env = env.clone();
        move |i| update(&env, |s| s.tone = i.clamp(0, i32::from(crate::render::TONE_ACES)) as u8)
    });
    w.on_set_renderer({
        let env = env.clone();
        move |i| update(&env, |s| s.cpu_only = i == 1)
    });
    w.on_set_thumb_gib({
        let env = env.clone();
        move |n| update(&env, |s| s.thumb_gib = n.clamp(1, MAX_GIB as i32) as u32)
    });
    w.on_set_live_save({
        let env = env.clone();
        move |on| update(&env, |s| s.live_save = on)
    });
    w.on_set_always_rewrite(move |on| update(&env, |s| s.always_rewrite = on));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_egui_defaults() {
        let s = Settings::default();
        assert!(!s.cpu_only && s.live_save && !s.always_rewrite);
        assert_eq!(s.thumb_gib, 1);
        assert_eq!(s.tone, 2, "ACES 2.0 like the egui session default");
        assert_eq!(gib_bytes(s.thumb_gib), crate::thumbs::CACHE_BUDGET, "unchanged cache size until the user changes it");
    }

    #[test]
    fn round_trips_and_never_writes_the_session_tone() {
        let s = Settings { cpu_only: true, thumb_gib: 16, live_save: false, always_rewrite: true, tone: 0 };
        let back = Settings::from_json(&s.to_json());
        assert_eq!(back, Settings { tone: Settings::default().tone, ..s });
        assert!(!s.to_json().contains("tone"));
    }

    #[test]
    fn garbage_and_partial_files_fall_back_per_field() {
        assert_eq!(Settings::from_json(""), Settings::default());
        assert_eq!(Settings::from_json("[1,2]"), Settings::default());
        assert_eq!(Settings::from_json("{not json"), Settings::default());
        let partial = Settings::from_json(r#"{"live_save": false, "renderer": 7, "thumb_cache_gib": "big", "extra": 1}"#);
        assert_eq!(partial, Settings { live_save: false, ..Settings::default() });
    }

    #[test]
    fn cache_size_is_clamped() {
        assert_eq!(Settings::from_json(r#"{"thumb_cache_gib": 0}"#).thumb_gib, 1);
        assert_eq!(Settings::from_json(r#"{"thumb_cache_gib": 100000}"#).thumb_gib, MAX_GIB);
        assert_eq!(gib_bytes(0), 1 << 30);
        assert_eq!(gib_bytes(2), 2 << 30);
    }

    #[test]
    fn renderer_names_are_case_insensitive() {
        assert!(Settings::from_json(r#"{"renderer": "CPU"}"#).cpu_only);
        assert!(!Settings::from_json(r#"{"renderer": "auto"}"#).cpu_only);
    }

    #[test]
    fn saves_and_loads_a_file() {
        let dir = std::env::temp_dir().join(format!("rawgraph-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        assert_eq!(Settings::load(&file), Settings::default(), "no file yet");
        let s = Settings { thumb_gib: 4, always_rewrite: true, ..Settings::default() };
        s.save(&file);
        assert_eq!(Settings::load(&file), s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
