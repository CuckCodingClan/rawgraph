//! Settings window state (View > Settings…): what is persisted (`settings.json` next to the library), what it
//! drives, and the glue to `SettingsState` (ui/settings.slint).
//! Never does disk work beyond the small settings file; the thumbnail cache trims run on their own threads.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use rawgraph_project::ThumbCache;
use serde_json::Value;
use slint::ComponentHandle;

use crate::{MainWindow, SettingsState, Shared};

/// Most GiB the thumbnail cache may be given.
pub const MAX_GIB: u32 = 128;
/// Same as `thumbs::CACHE_BUDGET` (1 GiB), the size the cache had before this setting existed.
pub const DEFAULT_GIB: u32 = 1;
/// Disk budget of the edited gallery thumbnails (the egui app's default for its editable cache).
pub const DEFAULT_EDITABLE_GIB: u32 = 8;

/// Index of `size` in the Preview size selector (`provider::PREVIEW_SIZES`); an unknown size shows the nearest.
pub fn preview_index(size: u32) -> i32 {
    let size = crate::provider::snap_preview_size(size);
    crate::provider::PREVIEW_SIZES.iter().position(|s| *s == size).unwrap_or(2) as i32
}

/// Long edge of the selector entry `index` (out of range: the default proxy size).
pub fn preview_of_index(index: i32) -> u32 {
    usize::try_from(index).ok().and_then(|i| crate::provider::PREVIEW_SIZES.get(i)).copied().unwrap_or(crate::provider::PROXY)
}

/// Bytes of the edited-thumbnail disk budget; 0 = memory only (nothing is written).
pub fn editable_bytes(gib: u32) -> u64 {
    u64::from(gib.min(MAX_GIB)) << 30
}

/// Hint line of the edited-thumbnail cache.
pub fn editable_hint(gib: u32) -> &'static str {
    if gib == 0 {
        "0 = memory only: edited gallery thumbnails are made again after every start."
    } else {
        "Edited gallery thumbnails kept between sessions (0 = memory only); the least recently used are removed above this size."
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Renderer "CPU only" (false: Automatic).
    pub cpu_only: bool,
    /// Thumbnail cache on disk, GiB.
    pub thumb_gib: u32,
    /// Long edge of the viewer proxy, one of `provider::PREVIEW_SIZES`.
    pub preview: u32,
    /// Disk budget of the edited gallery thumbnails, GiB; 0 = memory only.
    pub editable_gib: u32,
    pub always_rewrite: bool,
    /// Background analysis of persons, faces, sky and subject brightness (#143, `ai_content_pass`).
    pub ai_content: bool,
    /// View tone: 0 Clip, 1 Soft highlights, 2 ACES 2.0. Session only, never written.
    pub tone: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            cpu_only: false,
            thumb_gib: DEFAULT_GIB,
            preview: crate::provider::PROXY,
            editable_gib: DEFAULT_EDITABLE_GIB,
            always_rewrite: false,
            ai_content: true,
            tone: crate::render::TONE_ACES,
        }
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
        if let Some(n) = map.get("preview_size").and_then(Value::as_u64) {
            s.preview = crate::provider::snap_preview_size(n.min(u64::from(u32::MAX)) as u32);
        }
        if let Some(g) = map.get("editable_thumb_gib").and_then(Value::as_u64) {
            s.editable_gib = g.min(u64::from(MAX_GIB)) as u32;
        }
        if let Some(b) = map.get("always_rewrite").and_then(Value::as_bool) {
            s.always_rewrite = b;
        }
        if let Some(b) = map.get("ai_content").and_then(Value::as_bool) {
            s.ai_content = b;
        }
        s
    }

    pub fn to_json(&self) -> String {
        let renderer = if self.cpu_only { "cpu" } else { "auto" };
        let v = serde_json::json!({
            "renderer": renderer,
            "thumb_cache_gib": self.thumb_gib,
            "preview_size": self.preview,
            "editable_thumb_gib": self.editable_gib,
            "always_rewrite": self.always_rewrite,
            "ai_content": self.ai_content,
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
    /// Folder of the edited-thumbnail cache.
    edited_dir: PathBuf,
}

/// Shows `s` in the window.
fn push(ui: &MainWindow, s: &Settings) {
    let w = ui.global::<SettingsState>();
    w.set_tone(i32::from(s.tone));
    w.set_renderer(i32::from(s.cpu_only));
    w.set_gpu_available(crate::render::gpu_present());
    w.set_preview_index(preview_index(s.preview));
    w.set_thumb_gib(s.thumb_gib as i32);
    w.set_editable_gib(s.editable_gib as i32);
    w.set_editable_hint(editable_hint(s.editable_gib).into());
    w.set_always_rewrite(s.always_rewrite);
    w.set_ai_content(s.ai_content);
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
    if differs(|a, b| a.ai_content != b.ai_content) {
        crate::ai_content_pass::set_enabled(now.ai_content);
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
    if differs(|a, b| a.editable_gib != b.editable_gib) {
        // Opening the folder and trimming read the disk: off the UI thread.
        let (dir, bytes) = (env.edited_dir.clone(), editable_bytes(now.editable_gib));
        let _ = std::thread::Builder::new().name("rawgraph-edited-budget".into()).spawn(move || crate::edited_thumbs::set_disk_budget(&dir, bytes));
    }
    if let Ok(c) = env.ctx.try_borrow_mut() {
        // A new size drops the decoded proxies and moves the file revision: the viewer renders again
        // and the prefetcher decodes the neighbours at the new size on the next rest.
        if differs(|a, b| a.preview != b.preview) && c.provider.set_preview_size(now.preview) {
            rerender = true;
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
    let edited_dir = crate::app::thumbs_dir(path).join("edited");
    let env = Rc::new(Env { ctx: ctx.clone(), weak: ui.as_weak(), settings: RefCell::new(settings.clone()), file, cache, edited_dir });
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
    w.on_set_preview_index({
        let env = env.clone();
        move |i| update(&env, |s| s.preview = preview_of_index(i))
    });
    w.on_set_editable_gib({
        let env = env.clone();
        move |n| update(&env, |s| s.editable_gib = n.clamp(0, MAX_GIB as i32) as u32)
    });
    w.on_set_ai_content({
        let env = env.clone();
        move |on| update(&env, |s| s.ai_content = on)
    });
    w.on_set_always_rewrite(move |on| update(&env, |s| s.always_rewrite = on));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_egui_defaults() {
        let s = Settings::default();
        assert!(!s.cpu_only && !s.always_rewrite && s.ai_content, "the AI analysis is on by default");
        assert_eq!(s.thumb_gib, 1);
        assert_eq!(s.tone, 2, "ACES 2.0 like the egui session default");
        assert_eq!((s.preview, s.editable_gib), (2560, 8));
        assert_eq!(gib_bytes(s.thumb_gib), crate::thumbs::CACHE_BUDGET, "unchanged cache size until the user changes it");
    }

    #[test]
    fn round_trips_and_never_writes_the_session_tone() {
        let s = Settings { cpu_only: true, thumb_gib: 16, preview: 3840, editable_gib: 0, always_rewrite: true, ai_content: false, tone: 0 };
        let back = Settings::from_json(&s.to_json());
        assert_eq!(back, Settings { tone: Settings::default().tone, ..s });
        assert!(!s.to_json().contains("tone"));
    }

    #[test]
    fn garbage_and_partial_files_fall_back_per_field() {
        assert_eq!(Settings::from_json(""), Settings::default());
        assert_eq!(Settings::from_json("[1,2]"), Settings::default());
        assert_eq!(Settings::from_json("{not json"), Settings::default());
        let partial = Settings::from_json(r#"{"always_rewrite": true, "renderer": 7, "thumb_cache_gib": "big", "extra": 1}"#);
        assert_eq!(partial, Settings { always_rewrite: true, ..Settings::default() });
    }

    #[test]
    fn an_old_file_with_live_save_still_loads_and_is_not_written_back() {
        let old = r#"{"renderer": "cpu", "thumb_cache_gib": 4, "preview_size": 1920, "editable_thumb_gib": 2, "live_save": false, "always_rewrite": true}"#;
        let s = Settings::from_json(old);
        assert_eq!(s, Settings { cpu_only: true, thumb_gib: 4, preview: 1920, editable_gib: 2, always_rewrite: true, ..Settings::default() });
        assert!(!s.to_json().contains("live_save"));
    }

    #[test]
    fn cache_size_is_clamped() {
        assert_eq!(Settings::from_json(r#"{"thumb_cache_gib": 0}"#).thumb_gib, 1);
        assert_eq!(Settings::from_json(r#"{"thumb_cache_gib": 100000}"#).thumb_gib, MAX_GIB);
        assert_eq!(gib_bytes(0), 1 << 30);
        assert_eq!(gib_bytes(2), 2 << 30);
    }

    #[test]
    fn preview_size_maps_to_the_selector_and_snaps() {
        let sizes: Vec<u32> = (0..4).map(preview_of_index).collect();
        assert_eq!(sizes, vec![1280, 1920, 2560, 3840]);
        for (i, s) in sizes.iter().enumerate() {
            assert_eq!(preview_index(*s), i as i32);
        }
        assert_eq!((preview_of_index(-1), preview_of_index(9)), (2560, 2560));
        assert_eq!(preview_index(2000), 1, "an unknown size shows the nearest");
        assert_eq!(Settings::from_json(r#"{"preview_size": 1900}"#).preview, 1920);
        assert_eq!(Settings::from_json(r#"{"preview_size": "big"}"#).preview, 2560);
    }

    #[test]
    fn editable_cache_allows_zero_and_is_clamped() {
        assert_eq!(Settings::from_json(r#"{"editable_thumb_gib": 0}"#).editable_gib, 0, "0 = memory only");
        assert_eq!(Settings::from_json(r#"{"editable_thumb_gib": 9999}"#).editable_gib, MAX_GIB);
        assert_eq!((editable_bytes(0), editable_bytes(3)), (0, 3 << 30));
        assert!(editable_hint(0).starts_with("0 = memory only"));
        assert!(editable_hint(4).contains("between sessions"));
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
