//! Status line logic: the text, tooltip and colour of every part is decided here by
//! pure functions (tested below); `frame_done` / `frame_cleared` are called by the render worker's delivery on
//! the UI thread, `tick` runs from the 250 ms timer for everything else (image name, scan progress, model
//! download, migrated-graph notes, validation warning, Live Save tooltip, scope time). Slint only shows
//! `StatusState` (ui/statusbar.slint). Nothing here scans, decodes or clones the project.

use std::cell::RefCell;
use std::time::Duration;

use rawgraph_engine::onnx::{model_status, ModelStatus};
use slint::{ComponentHandle, SharedString};

use crate::render::Path;
use crate::{Ctx, MainWindow, Shared, StatusState};

// ---- pure formatting ----

/// "3840 × 2560"
pub fn size_text(width: u32, height: u32) -> String {
    format!("{width} × {height}")
}

/// What the path label of a frame shows. `kind`: 1 GPU, 2 CPU, 3 CPU after a GPU problem (warning colour).
#[derive(Debug, PartialEq, Eq)]
pub struct PathLabel {
    pub text: String,
    pub tip: String,
    pub kind: i32,
}

/// `note` is the render worker's "GPU failed: reason" for a frame that fell back to the CPU.
pub fn path_label(path: Path, note: Option<&str>, cpu_only: bool, gpu_present: bool) -> PathLabel {
    match (path, note) {
        (Path::Gpu, _) => PathLabel {
            text: "GPU".into(),
            tip: "This picture was made on the GPU: the base image stays cached and only the last pointwise nodes plus the display transform run on every change.".into(),
            kind: 1,
        },
        (Path::Cpu, Some(n)) => PathLabel {
            text: "CPU \u{2014} GPU failed".into(),
            tip: format!("The GPU could not make this picture, so the CPU did: {}.", n.strip_prefix("GPU failed: ").unwrap_or(n)),
            kind: 3,
        },
        (Path::Cpu, None) => {
            let why = if cpu_only {
                "The renderer is set to CPU only (View > Settings)."
            } else if !gpu_present {
                "There is no GPU renderer in this session (software backend)."
            } else {
                "This picture was made on the CPU."
            };
            PathLabel { text: "CPU".into(), tip: why.into(), kind: 2 }
        }
    }
}

/// "eval 12 ms"
pub fn eval_text(ms: u128) -> String {
    format!("eval {ms} ms")
}

/// Eval time plus the Export codec note of the viewed picture ("eval 12 ms · JPEG 92 %, 2048 px").
pub fn eval_with_codec(ms: u128, codec: Option<&str>) -> String {
    match codec {
        Some(c) => format!("{} \u{b7} {c}", eval_text(ms)),
        None => eval_text(ms),
    }
}

/// "scopes 8 ms"; empty before the first analysis. With the full-resolution scope frame on screen its
/// cost follows (#160): "scopes 40 ms · full res 2.4 s (decode 1.6 s)" (no decode part when the decode
/// of an earlier rest was reused), so the analysis time is not mistaken for the whole full-res cost.
pub fn scope_text(ms: u32, full: Option<crate::scope_frame::Cost>) -> String {
    if ms == 0 {
        return String::new();
    }
    let mut text = format!("scopes {ms} ms");
    if let Some(cost) = full {
        text.push_str(&format!(" \u{b7} full res {}", duration_text(cost.total)));
        if !cost.decode.is_zero() {
            text.push_str(&format!(" (decode {})", duration_text(cost.decode)));
        }
    }
    text
}

/// "850 ms" below a second, "2.4 s" from one second on.
fn duration_text(d: std::time::Duration) -> String {
    if d.as_millis() < 1000 { format!("{} ms", d.as_millis()) } else { format!("{:.1} s", d.as_secs_f64()) }
}

/// "cache 3 hits / 1 misses": the decoded-picture lookups between two delivered frames (`now` minus
/// `before`, both running totals of `Provider::cache_counts`); empty when the frame needed none.
pub fn cache_text(before: (u64, u64), now: (u64, u64)) -> String {
    let (hits, misses) = (now.0.saturating_sub(before.0), now.1.saturating_sub(before.1));
    if hits == 0 && misses == 0 { String::new() } else { format!("cache {hits} hits / {misses} misses") }
}

pub const CACHE_TIP: &str = "Decoded pictures this frame needed: hits came from memory, misses were decoded from the file (at the Preview size of View > Settings).";

/// The persistent note while windows sit on the primary display because their display is gone:
/// (label, tooltip); `None` when every window is where it belongs.
pub fn display_note(windows: &[&str]) -> Option<(String, String)> {
    if windows.is_empty() {
        return None;
    }
    let tip = format!("{} on the primary display (display missing). The windows return to their displays when these are connected again.", windows.join(", "));
    Some(("display missing".to_owned(), tip))
}

/// 12345 -> "12,345"
pub fn with_thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Text and bar fraction of a running folder scan; a negative fraction means the folder is still being listed.
#[derive(Debug, PartialEq)]
pub struct ScanLabel {
    pub text: String,
    pub frac: f32,
}

/// "Indexing 250 / 1,000", "Reading capture data 1,200 / 3,500": `verb` names the stage of the scan.
pub fn scan_label(verb: &str, done: usize, total: usize, cancelling: bool) -> ScanLabel {
    let frac = if total == 0 { -1.0 } else { (done as f32 / total as f32).clamp(0.0, 1.0) };
    let text = if cancelling {
        "Stopping scan…".to_owned()
    } else if total == 0 {
        format!("{verb}…")
    } else {
        format!("{verb} {} / {}", with_thousands(done), with_thousands(total))
    };
    ScanLabel { text, frac }
}

/// "Listing Photos: 1,200 files…" while the directory is read (nothing is hashed yet; the files found so
/// far are in the gallery already).
pub fn listing_label(folder: &str, files: usize, cancelling: bool) -> ScanLabel {
    let text = if cancelling { "Stopping scan…".to_owned() } else { format!("Listing {folder}: {} files…", with_thousands(files)) };
    ScanLabel { text, frac: -1.0 }
}

/// The message of the right-hand slot when there is no transient message: migration notes (click to dismiss)
/// before the first graph problem.
#[derive(Debug, PartialEq, Eq, Default)]
pub struct Hint {
    pub text: String,
    pub tip: String,
    pub click: bool,
}

pub fn hint(notes: &[String], notes_dismissed: bool, issue: Option<&str>) -> Hint {
    if let (Some(first), false) = (notes.first(), notes_dismissed) {
        let more = notes.len() - 1;
        let text = if more > 0 { format!("Migrated graph: {first} (+{more} more)") } else { format!("Migrated graph: {first}") };
        return Hint { text, tip: format!("{}\n\nClick to dismiss", notes.join("\n")), click: true };
    }
    match issue {
        Some(message) => Hint { text: format!("Warning: {message}"), tip: String::new(), click: false },
        None => Hint::default(),
    }
}

/// "just now", "40 s ago", "3 min ago", "2 h ago"
pub fn ago_text(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=4 => "just now".to_owned(),
        5..=59 => format!("{s} s ago"),
        60..=3599 => format!("{} min ago", s / 60),
        _ => format!("{} h ago", s / 3600),
    }
}

/// Tooltip of the save state (the autosave label): Live Save, the last write, unsaved edits.
pub fn save_tip(last: Option<(Duration, &str)>, dirty: bool) -> String {
    let mut lines = vec!["Live Save: the project is saved a moment after you stop editing. Switching projects and closing always save first.".to_owned()];
    match last {
        Some((ago, rev)) => lines.push(format!("Last save: {rev}, {}.", ago_text(ago))),
        None => lines.push("Nothing saved in this session yet.".to_owned()),
    }
    if dirty {
        lines.push("There are unsaved changes.".to_owned());
    }
    lines.join("\n")
}

/// Text of a model download / load (Depth Map) and whether it failed; `None` while idle or ready.
pub fn model_label(status: &ModelStatus) -> Option<(String, bool)> {
    match status {
        ModelStatus::Idle | ModelStatus::Ready { .. } => None,
        ModelStatus::Failed { .. } => Some((status.to_string(), true)),
        _ => Some((status.to_string(), false)),
    }
}

// ---- Slint glue (UI thread) ----

#[derive(Default)]
struct State {
    /// Project whose migration notes the user dismissed.
    dismissed: Option<String>,
    /// Project that is open (for the dismiss click).
    current: Option<String>,
    /// (project, edit counter) of the last graph validation, and its first problem.
    validated: Option<(Option<String>, u64)>,
    issue: Option<String>,
    /// Provider whose cache lookups the frame line counts, and its totals at the last frame.
    provider: Option<std::sync::Arc<crate::provider::Provider>>,
    counts: (u64, u64),
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// A picture was delivered to the viewer.
pub fn frame_done(ui: &MainWindow, width: u32, height: u32, path: Path, ms: u128, note: Option<&str>, codec: Option<&str>) {
    let s = ui.global::<StatusState>();
    let label = path_label(path, note, crate::render::cpu_only(), crate::render::gpu_present());
    s.set_size_text(size_text(width, height).into());
    s.set_path_text(label.text.into());
    s.set_path_tip(label.tip.into());
    s.set_path_kind(label.kind);
    s.set_eval_text(eval_with_codec(ms, codec).into());
    let cache = STATE.with(|st| {
        let mut st = st.borrow_mut();
        let now = st.provider.as_ref().map(|p| p.cache_counts())?;
        let text = cache_text(st.counts, now);
        st.counts = now;
        Some(text)
    });
    s.set_cache_text(cache.unwrap_or_default().into());
}

/// The viewer shows another picture or none: size, path and time of the old one no longer apply.
pub fn frame_cleared(ui: &MainWindow) {
    let s = ui.global::<StatusState>();
    s.set_size_text(SharedString::default());
    s.set_path_text(SharedString::default());
    s.set_path_tip(SharedString::default());
    s.set_path_kind(0);
    s.set_eval_text(SharedString::default());
    s.set_cache_text(SharedString::default());
}

pub fn install(ui: &MainWindow, ctx: &Shared) {
    let progress = ctx.borrow().folder_sync.progress.clone();
    let provider = ctx.borrow().provider.clone();
    STATE.with(|st| {
        let mut st = st.borrow_mut();
        st.counts = provider.cache_counts();
        st.provider = Some(provider);
    });
    let s = ui.global::<StatusState>();
    s.set_cache_tip(CACHE_TIP.into());
    s.set_content_tip(crate::content_pass::STATUS_TIP.into());
    s.on_cancel_scan(move || progress.cancel());
    // Build identity: title bar, status bar (click opens About).
    ui.set_window_title(format!("RawGraph {}", crate::build_info::short()).into());
    s.set_build_text(crate::build_info::short().into());
    s.set_build_long(crate::build_info::long().into());
    s.on_open_about({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                crate::about::open(&ui);
            }
        }
    });
    s.on_dismiss_hint({
        let weak = ui.as_weak();
        move || {
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                st.dismissed = st.current.clone();
            });
            if let Some(ui) = weak.upgrade() {
                let s = ui.global::<StatusState>();
                s.set_hint_text(SharedString::default());
                s.set_hint_tip(SharedString::default());
                s.set_hint_click(false);
            }
        }
    });
}

/// From the 250 ms timer: everything of the status line that is not tied to a frame. Cheap: a few atomics,
/// one validation when the graph changed, no project clone.
pub fn tick(ui: &MainWindow, c: &Ctx) {
    let s = ui.global::<StatusState>();
    let project = c.app.project.as_ref();
    let name = c.app.image.and_then(|id| project?.image(id)).map(|e| e.file_name()).unwrap_or_default();
    s.set_image_name(name.into());
    s.set_rendering(c.renderer.pending());
    s.set_export_text(crate::export::status_text().into());
    // The content analysis of the whole project (#146): text and bar while any image is not measured.
    match crate::content_pass::status(c) {
        Some(line) => {
            s.set_content_text(line.text.into());
            s.set_content_frac(line.frac);
        }
        None => s.set_content_text(SharedString::default()),
    }

    match c.folder_sync.progress.snapshot() {
        Some((done, total)) => {
            let cancelling = c.folder_sync.progress.cancelling();
            let label = match c.folder_sync.progress.listing() {
                Some((folder, files)) => listing_label(&folder, files, cancelling),
                None => scan_label(c.folder_sync.progress.stage().verb(), done, total, cancelling),
            };
            s.set_scan_text(label.text.into());
            s.set_scan_frac(label.frac);
            s.set_scan_cancelling(cancelling);
        }
        None => {
            s.set_scan_text(SharedString::default());
            s.set_scan_cancelling(false);
        }
    }

    match model_label(&model_status()) {
        Some((text, failed)) => {
            s.set_model_text(text.into());
            s.set_model_warn(failed);
        }
        // The background AI analysis shares the model line (a model download or failure wins).
        None => {
            s.set_model_warn(false);
            s.set_model_text(crate::ai_content_pass::status_text().into());
        }
    }

    let uuid = project.map(|p| p.uuid().to_owned());
    let h = STATE.with(|st| {
        let mut st = st.borrow_mut();
        st.current.clone_from(&uuid);
        let key = (uuid.clone(), c.app.token);
        if st.validated.as_ref() != Some(&key) {
            st.issue = project.and_then(|p| p.graph.validate().first().map(|i| i.message.clone()));
            st.validated = Some(key);
        }
        if project.is_some_and(|p| p.needs_upgrade()) {
            Hint { text: "Project will be upgraded when saved".into(), tip: project.map_or_else(String::new, |p| p.upgrade_notes().join("\n")), click: false }
        } else {
            let dismissed = uuid.is_some() && st.dismissed == uuid;
            hint(project.map_or(&[][..], |p| p.migration_notes()), dismissed, st.issue.as_deref())
        }
    });
    s.set_hint_text(h.text.into());
    s.set_hint_tip(h.tip.into());
    s.set_hint_click(h.click);

    let last = c.app.last_save.as_ref().map(|(at, rev)| (at.elapsed(), rev.as_str()));
    s.set_save_tip(save_tip(last, c.app.dirty).into());
    let scopes = if ui.get_show_scopes() { scope_text(crate::scopes::last_ms(), crate::scope_frame::held_cost()) } else { String::new() };
    s.set_scope_text(scopes.into());
    // Full-resolution scope frames are only made while scopes are on screen (docked or their own window).
    crate::scope_frame::set_visible(ui.get_show_scopes() || ui.global::<crate::WorkspaceState>().get_scopes_window());

    let (note, tip) = display_note(&crate::workspaces::missing_display_windows()).unwrap_or_default();
    if s.get_display_text().as_str() != note {
        s.set_display_text(note.into());
        s.set_display_tip(tip.into());
    }

    // Scopes: dimmed while they belong to another image than the viewer's; sampling label.
    // The selected image is enough here (cheap): only a change of it can leave the scopes behind.
    let wanted = c.app.node.and(c.app.image).map(|id| id.0);
    crate::scopes::refresh_status(ui, wanted, c.renderer.pending());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_and_times() {
        assert_eq!(size_text(3840, 2560), "3840 × 2560");
        assert_eq!(eval_text(12), "eval 12 ms");
        assert_eq!(eval_with_codec(12, Some("JPEG 92 %")), "eval 12 ms \u{b7} JPEG 92 %");
        assert_eq!(eval_with_codec(12, None), "eval 12 ms");
        assert_eq!(scope_text(0, None), "");
        assert_eq!(scope_text(8, None), "scopes 8 ms");
        let ms = std::time::Duration::from_millis;
        let cost = |total, decode| Some(crate::scope_frame::Cost { total: ms(total), decode: ms(decode) });
        assert_eq!(scope_text(40, cost(2400, 1600)), "scopes 40 ms \u{b7} full res 2.4 s (decode 1.6 s)");
        assert_eq!(scope_text(40, cost(850, 0)), "scopes 40 ms \u{b7} full res 850 ms", "decode reused: no decode part");
        assert_eq!(scope_text(0, cost(850, 0)), "", "nothing analysed yet");
    }

    #[test]
    fn path_label_explains_the_cpu() {
        let gpu = path_label(Path::Gpu, None, false, true);
        assert_eq!((gpu.text.as_str(), gpu.kind), ("GPU", 1));
        let failed = path_label(Path::Cpu, Some("GPU failed: out of memory"), false, true);
        assert_eq!(failed.kind, 3);
        assert!(failed.tip.ends_with("out of memory."), "{}", failed.tip);
        assert!(path_label(Path::Cpu, None, true, true).tip.contains("CPU only"));
        assert!(path_label(Path::Cpu, None, false, false).tip.contains("software backend"));
        let plain = path_label(Path::Cpu, None, false, true);
        assert_eq!((plain.text.as_str(), plain.kind), ("CPU", 2));
    }

    #[test]
    fn cache_counts_are_per_frame() {
        assert_eq!(cache_text((10, 4), (13, 5)), "cache 3 hits / 1 misses");
        assert_eq!(cache_text((10, 4), (10, 4)), "", "a frame that needed no decoded picture");
        assert_eq!(cache_text((10, 4), (0, 0)), "", "never negative");
    }

    #[test]
    fn display_missing_note_names_the_windows() {
        assert_eq!(display_note(&[]), None);
        let (text, tip) = display_note(&["Viewer", "Scopes"]).unwrap();
        assert_eq!(text, "display missing");
        assert!(tip.starts_with("Viewer, Scopes on the primary display (display missing).") && tip.contains("connected again"), "{tip}");
    }

    #[test]
    fn thousands_are_grouped() {
        assert_eq!(with_thousands(0), "0");
        assert_eq!(with_thousands(999), "999");
        assert_eq!(with_thousands(1000), "1,000");
        assert_eq!(with_thousands(1234567), "1,234,567");
    }

    #[test]
    fn scan_label_counts_lists_and_stops() {
        assert_eq!(scan_label("Indexing", 0, 0, false), ScanLabel { text: "Indexing…".into(), frac: -1.0 });
        assert_eq!(scan_label("Indexing", 250, 1000, false), ScanLabel { text: "Indexing 250 / 1,000".into(), frac: 0.25 });
        assert_eq!(scan_label("Reading capture data", 1200, 3500, false).text, "Reading capture data 1,200 / 3,500");
        assert_eq!(scan_label("Indexing", 3, 7, false).text, "Indexing 3 / 7");
        assert_eq!(scan_label("Indexing", 5, 4, false).frac, 1.0, "never past the end");
        assert_eq!(scan_label("Indexing", 250, 1000, true).text, "Stopping scan…");
        assert_eq!(listing_label("Photos", 1200, false), ScanLabel { text: "Listing Photos: 1,200 files…".into(), frac: -1.0 });
        assert_eq!(listing_label("Photos", 1200, true).text, "Stopping scan…");
    }

    #[test]
    fn notes_come_before_the_first_issue_and_can_be_dismissed() {
        let notes = vec!["Hue Mask (node 4): kept".to_owned(), "Layer: two layers".to_owned()];
        let h = hint(&notes, false, Some("Export: no output folder set"));
        assert_eq!(h.text, "Migrated graph: Hue Mask (node 4): kept (+1 more)");
        assert!(h.click && h.tip.ends_with("Click to dismiss") && h.tip.contains("Layer: two layers"));
        assert_eq!(hint(&notes[..1], false, None).text, "Migrated graph: Hue Mask (node 4): kept");
        let dismissed = hint(&notes, true, Some("Export: no output folder set"));
        assert_eq!((dismissed.text.as_str(), dismissed.click), ("Warning: Export: no output folder set", false));
        assert_eq!(hint(&[], false, None), Hint::default());
    }

    #[test]
    fn ago_and_save_tip() {
        assert_eq!(ago_text(Duration::from_secs(2)), "just now");
        assert_eq!(ago_text(Duration::from_secs(40)), "40 s ago");
        assert_eq!(ago_text(Duration::from_secs(180)), "3 min ago");
        assert_eq!(ago_text(Duration::from_secs(7300)), "2 h ago");
        let tip = save_tip(Some((Duration::from_secs(90), "r12")), true);
        assert!(tip.contains("Live Save:") && !tip.contains("Live Save is off") && tip.contains("Last save: r12, 1 min ago.") && tip.contains("unsaved changes"), "{tip}");
        let fresh = save_tip(None, false);
        assert!(fresh.contains("Nothing saved") && !fresh.contains("unsaved changes"), "{fresh}");
    }

    #[test]
    fn only_a_running_or_failed_model_shows() {
        assert_eq!(model_label(&ModelStatus::Idle), None);
        assert_eq!(model_label(&ModelStatus::Ready { name: "depth" }), None);
        let (text, failed) = model_label(&ModelStatus::Downloading { name: "depth", done: 1 << 20, total: 4 << 20 }).unwrap();
        assert!(text.contains("Downloading model depth") && !failed, "{text}");
        assert!(model_label(&ModelStatus::Failed { name: "depth", message: "offline".into() }).unwrap().1);
    }
}
