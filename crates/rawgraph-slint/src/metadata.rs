//! Metadata panel and capture-info logic (no Slint types): formatting helpers, the summary rows
//! (only what the file really has, derived values labelled), the full field list with search and a
//! small cache of inspected files.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use rawgraph_core::CaptureInfo;
use rawgraph_io::InspectedMetadata;
use rawgraph_project::ImageEntry;

/// One line of the panel. `header` rows are group titles of the full list.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Row {
    pub icon: String,
    pub label: String,
    pub value: String,
    /// Computed by us, not stored in the file.
    pub derived: bool,
    pub header: bool,
    /// Palette swatches drawn next to the value (the value holds their hex text).
    pub swatches: Option<[[u8; 3]; 3]>,
}

fn row(icon: &str, label: &str, value: impl Into<String>, derived: bool) -> Row {
    Row { icon: icon.into(), label: label.into(), value: value.into(), derived, header: false, swatches: None }
}

/// `v` with at most `decimals` decimals, trailing zeros removed ("2.8", "4").
pub fn trim_num(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_owned() } else { s }
}

/// "1/250 s", "2 s", "0.4 s"; `None` for a missing or invalid time.
pub fn format_shutter(seconds: f32) -> Option<String> {
    if !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    if seconds >= 1.0 {
        return Some(format!("{} s", trim_num(f64::from(seconds), 1)));
    }
    let d = 1.0 / f64::from(seconds);
    if d.round() >= 2.0 && (d - d.round()).abs() / d < 0.03 {
        Some(format!("1/{} s", d.round() as u64))
    } else {
        Some(format!("{} s", trim_num(f64::from(seconds), 1)))
    }
}

/// "f/2.8"; `None` for a missing or non-positive f-number.
pub fn format_aperture(f: f32) -> Option<String> {
    (f.is_finite() && f > 0.0).then(|| format!("f/{}", trim_num(f64::from(f), 1)))
}

pub fn format_iso(iso: f32) -> Option<String> {
    (iso.is_finite() && iso > 0.0).then(|| format!("ISO {}", iso.round() as u64))
}

/// "50 mm" or "50 mm (75 mm equiv.)" when the file records the 35 mm equivalent.
pub fn format_focal(mm: Option<f32>, eq35: Option<f32>) -> Option<String> {
    let ok = |v: &f32| v.is_finite() && *v > 0.0;
    match (mm.filter(ok), eq35.filter(ok)) {
        (Some(a), Some(b)) => Some(format!("{} mm ({} mm equiv.)", trim_num(f64::from(a), 1), trim_num(f64::from(b), 0))),
        (Some(a), None) => Some(format!("{} mm", trim_num(f64::from(a), 1))),
        (None, Some(b)) => Some(format!("{} mm equiv.", trim_num(f64::from(b), 0))),
        (None, None) => None,
    }
}

/// The Date row of a summary when a Metadata node behind the viewed node corrected the capture time (#130):
/// "2024-05-01 14:03:22 (camera 13:58:10, offset +5 min 12 s)". The camera's own time shows with its date when
/// that differs. Rows stay as they are when nothing changed.
pub fn apply_corrected_date(rows: &mut Vec<Row>, camera_ms: Option<i64>, corrected_ms: Option<i64>) {
    use rawgraph_core::metadata_edit::time_fix::text::{format_datetime, format_time, offset_words};
    let Some(fixed) = corrected_ms else { return };
    if camera_ms == Some(fixed) {
        return;
    }
    let value = match camera_ms {
        Some(cam) => {
            let same_day = cam.div_euclid(86_400_000) == fixed.div_euclid(86_400_000);
            let shown = if same_day { format_time(cam) } else { format_datetime(cam) };
            format!("{} (camera {shown}, offset {})", format_datetime(fixed), offset_words(fixed - cam))
        }
        None => format!("{} (set by a Metadata node)", format_datetime(fixed)),
    };
    let new = row("date", "Capture time", value, false);
    match rows.iter().position(|r| r.icon == "date") {
        Some(i) => rows[i] = new,
        None => rows.push(new),
    }
}

/// Camera-local capture time as "2024-05-01 14:03:22" (no time zone is known or assumed).
pub fn format_date(unix_ms: i64) -> String {
    let secs = unix_ms.div_euclid(1000);
    let (days, tod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", tod / 3600, tod % 3600 / 60, tod % 60)
}

/// "12.3 MiB" (binary units, named as such).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", UNITS[unit]) }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Name of the shape: exact small ratio ("3:2"), else a common ratio within 1 %.
fn ratio_name(long: u32, short: u32) -> Option<String> {
    let g = gcd(long, short);
    let (a, b) = (long / g, short / g);
    if a <= 20 {
        return Some(format!("{a}:{b}"));
    }
    let r = f64::from(long) / f64::from(short);
    [(3, 2), (4, 3), (16, 9), (5, 4), (7, 5), (16, 10), (2, 1), (3, 1), (65, 24)]
        .into_iter()
        .find(|&(x, y)| (r - f64::from(x) / f64::from(y)).abs() / r < 0.01)
        .map(|(x, y)| format!("{x}:{y}"))
}

/// Aspect ratio as long/short: "1.5 (3:2)". Orientation is separate ([`orientation_text`]).
pub fn aspect_text(w: u32, h: u32) -> Option<String> {
    if w == 0 || h == 0 {
        return None;
    }
    let (long, short) = (w.max(h), w.min(h));
    let num = trim_num(f64::from(long) / f64::from(short), 2);
    Some(match ratio_name(long, short) {
        Some(name) => format!("{num} ({name})"),
        None => num,
    })
}

pub fn orientation_text(w: u32, h: u32) -> Option<&'static str> {
    if w == 0 || h == 0 {
        return None;
    }
    Some(if w > h { "Landscape" } else if w < h { "Portrait" } else { "Square" })
}

/// Reads "6000 × 4000 px (before edits)" back into (6000, 4000).
pub fn parse_dims(text: &str) -> Option<(u32, u32)> {
    let (w, rest) = text.split_once('×')?;
    let h = rest.split_whitespace().next()?;
    Some((w.trim().parse().ok()?, h.parse().ok()?))
}

fn field<'a>(data: &'a InspectedMetadata, group: &str, name: &str) -> Option<&'a str> {
    data.fields.iter().find(|f| f.group == group && f.name == name).map(|f| f.value.as_str())
}

/// "Canon EOS R5" (the make is dropped when the model already starts with it).
pub fn camera_text(make: Option<&str>, model: Option<&str>) -> Option<String> {
    fn clean(s: Option<&str>) -> Option<&str> {
        s.map(str::trim).filter(|s| !s.is_empty())
    }
    match (clean(make), clean(model)) {
        (Some(a), Some(b)) if b.to_lowercase().starts_with(&a.to_lowercase()) => Some(b.to_owned()),
        (Some(a), Some(b)) => Some(format!("{a} {b}")),
        (None, Some(b)) => Some(b.to_owned()),
        (Some(a), None) => Some(a.to_owned()),
        (None, None) => None,
    }
}

/// "1/250 s · f/2.8 · ISO 400" with whatever of the three exists.
pub fn exposure_text(c: &CaptureInfo) -> Option<String> {
    let parts: Vec<String> = [c.shutter_s.and_then(format_shutter), c.aperture.and_then(format_aperture), c.iso.and_then(format_iso)].into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

pub fn ev100_text(c: &CaptureInfo) -> Option<String> {
    c.ev100().map(|v| format!("{v:+.2}"))
}

/// The summary: what the catalog knows at once (`entry.capture`), plus dimensions, GPS and file
/// facts when the inspected file is there. Missing fields are left out, derived ones are flagged.
pub fn summary_rows(entry: &ImageEntry, data: Option<&InspectedMetadata>) -> Vec<Row> {
    let c = &entry.capture;
    let mut rows = Vec::new();
    if let Some(t) = camera_text(c.make.as_deref(), c.model.as_deref()) {
        rows.push(row("camera", "Camera", t, false));
    }
    if let Some(t) = c.lens.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        rows.push(row("lens", "Lens", t, false));
    }
    if let Some(t) = format_focal(c.focal_mm, c.focal_35mm) {
        rows.push(row("focal", "Focal", t, false));
    }
    if let Some(t) = exposure_text(c) {
        rows.push(row("exposure", "Exposure", t, false));
    }
    if let Some(t) = ev100_text(c) {
        rows.push(row("ev", "EV100", t, true));
    }
    match c.flash_fired {
        Some(true) => rows.push(row("flash", "Flash", "Fired", false)),
        Some(false) => rows.push(row("flash", "Flash", "Did not fire", false)),
        None => {}
    }
    if let Some(ms) = c.captured_unix_ms {
        rows.push(row("date", "Date", format_date(ms), false));
    }
    if let Some(k) = c.as_shot_kelvin.filter(|v| v.is_finite() && *v > 0.0) {
        let tint = c.as_shot_tint.filter(|v| v.is_finite()).map(|v| format!(" · tint {v:+.1}")).unwrap_or_default();
        rows.push(row("", "As-shot white balance", format!("{k:.0} K{tint}"), true));
    }
    if let Some(data) = data {
        for (group, name, label) in [
            ("Capture", "ExposureBiasValue", "Exposure compensation"), ("Capture", "ExposureProgram", "Exposure program"),
            ("Capture", "ExposureMode", "Exposure mode"), ("Capture", "MeteringMode", "Metering"),
            ("Capture", "WhiteBalance", "White balance"), ("Lens", "LensSpecification", "Lens spec"),
            ("Camera", "BodySerialNumber", "Camera serial"), ("Lens", "LensSerialNumber", "Lens serial"),
            ("Description", "Software", "Software"), ("Description", "Rating", "Rating"),
            ("Description", "Label", "Label"), ("Description", "Keywords", "Keywords"),
            ("Description", "Copyright", "Copyright"), ("Description", "Artist", "Artist"),
            ("Sensor", "Sensor size", "Sensor size"), ("Image", "ColorSpace", "Color space"),
            ("Sensor", "Bit depth", "Bit depth"), ("Image", "BitsPerSample", "Bit depth"),
        ] {
            if !rows.iter().any(|r| r.label == label) {
                if let Some(v) = field(data, group, name).filter(|v| !v.trim().is_empty()) { rows.push(row("", label, v, false)); }
            }
        }
        let dims = field(data, "Image", "Displayed source dimensions").or_else(|| field(data, "Image", "Stored dimensions")).or_else(|| field(data, "Sensor", "Active area")).and_then(parse_dims);
        if let Some((w, h)) = dims {
            rows.push(row("size", "Size", format!("{w} × {h} px"), false));
            if let Some(a) = aspect_text(w, h) {
                rows.push(row("aspect", "Aspect", a, true));
            }
            if let Some(o) = orientation_text(w, h) {
                rows.push(row("orientation", "Orientation", o, true));
            }
        }
        for name in ["Latitude", "Longitude", "Altitude"] {
            if let Some(v) = field(data, "GPS", name) {
                rows.push(row("gps", name, v, false));
            }
        }
    }
    let kind = match c.raw {
        Some(true) => "RAW · ",
        Some(false) => "Rendered · ",
        None => "",
    };
    rows.push(row("file", "File", format!("{kind}{}", format_size(entry.file_size)), false));
    rows
}

pub const GROUPS: [&str; 17] = [
    "Image", "Sensor", "Capture", "Camera", "Lens", "File", "GPS", "Description", "EXIF (RAW decoder)", "EXIF: Image", "EXIF: Photo", "EXIF: GPS", "EXIF: Interop",
    "EXIF: Thumbnail", "Embedded XMP", "Sidecar XMP", "IPTC",
];

fn is_raw_group(group: &str) -> bool {
    group.starts_with("EXIF:") || group == "EXIF (RAW decoder)" || group.contains("XMP") || group == "IPTC"
}

pub fn matches_query(name: &str, value: &str, query: &str) -> bool {
    query.is_empty() || name.to_lowercase().contains(query) || value.to_lowercase().contains(query)
}

/// The full list for the "All fields" view: group headers and fields. The raw groups (EXIF, XMP,
/// IPTC) only show when `include_raw` is on or something is searched for.
pub fn detail_rows(data: &InspectedMetadata, search: &str, include_raw: bool) -> Vec<Row> {
    let query = search.trim().to_lowercase();
    let mut out = Vec::new();
    for group in GROUPS {
        if is_raw_group(group) && !include_raw && query.is_empty() {
            continue;
        }
        let fields: Vec<_> = data.fields.iter().filter(|f| f.group == group && (matches_query(&f.name, &f.value, &query) || (!query.is_empty() && group.to_lowercase().contains(&query)))).collect();
        if fields.is_empty() {
            continue;
        }
        out.push(Row { label: group.into(), header: true, ..Row::default() });
        out.extend(fields.into_iter().map(|f| row("", &f.name, f.value.clone(), false)));
    }
    for n in data.notices.iter().filter(|n| matches_query("", n, &query)) {
        out.push(row("", "Note", n.clone(), false));
    }
    out
}

/// Plain text of the rows for the clipboard: "group<TAB>name<TAB>value" per field
/// (header rows set the group; summary rows have none and give "name<TAB>value").
pub fn copy_text(rows: &[Row]) -> String {
    let mut group = "";
    let mut lines = Vec::new();
    for r in rows {
        if r.header {
            group = &r.label;
        } else if group.is_empty() {
            lines.push(format!("{}\t{}", r.label, r.value));
        } else {
            lines.push(format!("{group}\t{}\t{}", r.label, r.value));
        }
    }
    lines.join("\n")
}

/// Puts `text` on the system clipboard.
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_owned())).map_err(|e| format!("Cannot copy: {e}"))
}

// ---------------------------------------------------------------- cache of inspected files

pub type Key = (PathBuf, Option<SystemTime>, u64);

pub fn key_of(path: &Path) -> Key {
    let m = std::fs::metadata(path).ok();
    (path.to_owned(), m.as_ref().and_then(|m| m.modified().ok()), m.as_ref().map_or(0, |m| m.len()))
}

type Entries = Vec<(Key, Arc<InspectedMetadata>)>;

/// Last 8 inspected files, shared with the reader thread.
#[derive(Clone, Default)]
pub struct Cache(Arc<Mutex<Entries>>);

impl Cache {
    pub fn get(&self, key: &Key) -> Option<Arc<InspectedMetadata>> {
        let mut v = self.0.lock().ok()?;
        let i = v.iter().position(|(k, _)| k == key)?;
        let e = v.remove(i);
        let out = Arc::clone(&e.1);
        v.push(e);
        Some(out)
    }

    pub fn put(&self, key: Key, data: Arc<InspectedMetadata>) {
        if let Ok(mut v) = self.0.lock() {
            v.retain(|(k, _)| *k != key);
            v.push((key, data));
            if v.len() > 8 {
                v.remove(0);
            }
        }
    }

    /// The newest entry of `path`, whatever its stat key (no disk access).
    pub fn get_path(&self, path: &Path) -> Option<Arc<InspectedMetadata>> {
        let mut v = self.0.lock().ok()?;
        let i = v.iter().rposition(|(k, _)| k.0 == path)?;
        let e = v.remove(i);
        let out = Arc::clone(&e.1);
        v.push(e);
        Some(out)
    }

    pub fn forget_path(&self, path: &Path) {
        if let Ok(mut v) = self.0.lock() {
            v.retain(|(k, _)| k.0 != path);
        }
    }
}

/// UI-side state of the panel.
#[derive(Default)]
pub struct MetaState {
    pub cache: Cache,
    /// The single reader thread (started on first use).
    pub reader: Option<Reader>,
    /// File the reader was last asked to check.
    pub requested: Option<PathBuf>,
    /// When it was asked (the selected file is checked again every `RECHECK`).
    pub requested_at: Option<Instant>,
    /// File whose first read for this selection has not been reported finished yet.
    pub inflight: Option<PathBuf>,
    pub search: String,
    pub include_raw: bool,
    pub show_all: bool,
}

/// How often the selected file is stat-checked again (the stat runs on the reader thread), so a
/// file changed on disk while selected is noticed.
pub const RECHECK: Duration = Duration::from_secs(2);

impl MetaState {
    /// Asks the reader to check `path`: at once for a new selection, then again every `RECHECK` for
    /// the same one. Never touches the disk itself: the stat and the read happen on the reader thread.
    pub fn request(&mut self, path: &Path) {
        self.request_at(path, Instant::now());
    }

    pub fn request_at(&mut self, path: &Path, now: Instant) {
        let same = self.requested.as_deref() == Some(path);
        if same && self.requested_at.is_some_and(|t| now.saturating_duration_since(t) < RECHECK) {
            return;
        }
        if self.reader.is_none() {
            self.reader = Reader::new(self.cache.clone()).ok();
        }
        if let Some(reader) = &self.reader {
            self.requested = Some(path.to_owned());
            self.requested_at = Some(now);
            if !same {
                self.inflight = Some(path.to_owned());
            }
            reader.request(path.to_owned());
        }
    }

    /// The file whose read finished since the last call and whose panel must be redrawn: the one
    /// waited for, or the selected one when the periodic check found it changed and read it again.
    pub fn finished(&mut self) -> Option<PathBuf> {
        let (done, read) = self.reader.as_ref()?.take_done()?;
        if self.inflight.as_deref() == Some(done.as_path()) {
            self.inflight = None;
            return Some(done);
        }
        (read && self.requested.as_deref() == Some(done.as_path())).then_some(done)
    }
}

/// One background thread that inspects files one at a time. Requests queued while it is busy
/// are collapsed to the newest, so scrolling through many images never piles up threads or work.
pub struct Reader {
    tx: std::sync::mpsc::Sender<PathBuf>,
    /// Newest finished file and whether the file was actually read (a cache miss: new or changed).
    done: Arc<Mutex<Option<(PathBuf, bool)>>>,
}

impl Reader {
    pub fn new(cache: Cache) -> std::io::Result<Self> {
        let (tx, rx) = std::sync::mpsc::channel::<PathBuf>();
        let done = Arc::new(Mutex::new(None));
        let finished = done.clone();
        std::thread::Builder::new().name("rawgraph-metadata".into()).spawn(move || {
            while let Ok(mut path) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    path = newer;
                }
                // The stat lives here, off the UI thread: an unchanged file is not read again.
                let key = key_of(&path);
                let read = cache.get(&key).is_none();
                if read {
                    cache.put(key, Arc::new(rawgraph_io::inspect_metadata(&path)));
                }
                if let Ok(mut d) = finished.lock() {
                    // A read result is not overwritten by a later "unchanged" report of the same file.
                    let keep = matches!(&*d, Some((p, true)) if *p == path) && !read;
                    if !keep {
                        *d = Some((path, read));
                    }
                }
            }
        })?;
        Ok(Self { tx, done })
    }

    pub fn request(&self, path: PathBuf) {
        let _ = self.tx.send(path);
    }

    pub fn take_done(&self) -> Option<(PathBuf, bool)> {
        self.done.lock().ok()?.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::ImageId;
    use rawgraph_io::MetadataField;

    #[test]
    fn corrected_date_row_names_camera_time_and_offset() {
        let at = |h: u32, m: u32, s: u32| rawgraph_core::metadata_edit::time_fix::text::from_civil(2024, 5, 1, h, m, s).unwrap();
        let mut rows = summary_rows(&entry(CaptureInfo { captured_unix_ms: Some(at(13, 58, 10)), ..CaptureInfo::default() }), None);
        apply_corrected_date(&mut rows, Some(at(13, 58, 10)), Some(at(14, 3, 22)));
        let date = rows.iter().find(|r| r.icon == "date").unwrap();
        assert_eq!(date.label, "Capture time");
        assert_eq!(date.value, "2024-05-01 14:03:22 (camera 13:58:10, offset +5 min 12 s)");
        // Nothing corrected: the row stays the plain Date.
        let mut plain = summary_rows(&entry(CaptureInfo { captured_unix_ms: Some(at(13, 58, 10)), ..CaptureInfo::default() }), None);
        let before = plain.clone();
        apply_corrected_date(&mut plain, Some(at(13, 58, 10)), Some(at(13, 58, 10)));
        assert_eq!(plain, before);
    }

    fn entry(capture: CaptureInfo) -> ImageEntry {
        ImageEntry {
            id: ImageId(1),
            uuid: String::new(),
            path: PathBuf::from("a/IMG_0001.CR3"),
            content_hash: String::new(),
            file_size: 25_300_000,
            modified_unix_ms: None,
            capture,
            rating: 0,
            flag: rawgraph_project::Flag::None,
            color_label: None,
            keywords: vec![],
            missing: false,
        }
    }

    #[test]
    fn shutter_aperture_iso_focal() {
        assert_eq!(format_shutter(1.0 / 250.0).as_deref(), Some("1/250 s"));
        assert_eq!(format_shutter(1.0 / 8000.0).as_deref(), Some("1/8000 s"));
        assert_eq!(format_shutter(0.5).as_deref(), Some("1/2 s"));
        assert_eq!(format_shutter(0.4).as_deref(), Some("0.4 s"));
        assert_eq!(format_shutter(2.0).as_deref(), Some("2 s"));
        assert_eq!(format_shutter(1.5).as_deref(), Some("1.5 s"));
        assert_eq!(format_shutter(0.0), None);
        assert_eq!(format_shutter(f32::NAN), None);
        assert_eq!(format_aperture(2.8).as_deref(), Some("f/2.8"));
        assert_eq!(format_aperture(4.0).as_deref(), Some("f/4"));
        assert_eq!(format_aperture(0.0), None);
        assert_eq!(format_iso(400.0).as_deref(), Some("ISO 400"));
        assert_eq!(format_iso(0.0), None);
        assert_eq!(format_focal(Some(50.0), Some(75.0)).as_deref(), Some("50 mm (75 mm equiv.)"));
        assert_eq!(format_focal(Some(23.5), None).as_deref(), Some("23.5 mm"));
        assert_eq!(format_focal(None, None), None);
    }

    #[test]
    fn aspect_and_orientation() {
        assert_eq!(aspect_text(6000, 4000).as_deref(), Some("1.5 (3:2)"));
        assert_eq!(aspect_text(4000, 6000).as_deref(), Some("1.5 (3:2)"), "long/short, orientation is separate");
        assert_eq!(aspect_text(4032, 3024).as_deref(), Some("1.33 (4:3)"));
        assert_eq!(aspect_text(1920, 1080).as_deref(), Some("1.78 (16:9)"));
        assert_eq!(aspect_text(1000, 1000).as_deref(), Some("1 (1:1)"));
        assert_eq!(aspect_text(6016, 4016).as_deref(), Some("1.5 (3:2)"));
        assert_eq!(aspect_text(1013, 307).as_deref(), Some("3.3"), "no name when no common ratio fits");
        assert_eq!(aspect_text(0, 10), None);
        assert_eq!(orientation_text(4000, 6000), Some("Portrait"));
        assert_eq!(orientation_text(6000, 4000), Some("Landscape"));
        assert_eq!(orientation_text(5, 5), Some("Square"));
        assert_eq!(parse_dims("6000 × 4000 px (before edits)"), Some((6000, 4000)));
        assert_eq!(parse_dims("nonsense"), None);
    }

    #[test]
    fn date_and_size() {
        assert_eq!(format_date(0), "1970-01-01 00:00:00");
        assert_eq!(format_date(1_714_572_202_000), "2024-05-01 14:03:22");
        assert_eq!(format_date(-1000), "1969-12-31 23:59:59");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(25_300_000), "24.1 MiB");
    }

    #[test]
    fn camera_text_drops_duplicate_make() {
        assert_eq!(camera_text(Some("Canon"), Some("Canon EOS R5")).as_deref(), Some("Canon EOS R5"));
        assert_eq!(camera_text(Some("SONY"), Some("ILCE-7M4")).as_deref(), Some("SONY ILCE-7M4"));
        assert_eq!(camera_text(Some(" "), None), None);
    }

    #[test]
    fn summary_omits_missing_fields_and_labels_derived() {
        let rows = summary_rows(&entry(CaptureInfo::default()), None);
        assert_eq!(rows.len(), 1, "only the file row: {rows:?}");
        assert_eq!(rows[0].value, "24.1 MiB");
        let c = CaptureInfo { make: Some("Canon".into()), model: Some("EOS R5".into()), iso: Some(400.0), shutter_s: Some(1.0 / 250.0), aperture: Some(2.8), raw: Some(true), ..CaptureInfo::default() };
        let data = InspectedMetadata {
            fields: vec![
                MetadataField { group: "Image".into(), name: "Displayed source dimensions".into(), value: "6000 × 4000 px (before edits)".into() },
                MetadataField { group: "GPS".into(), name: "Latitude".into(), value: "47.1° (47° 6′ 0″ N)".into() },
            ],
            notices: vec![],
        };
        let rows = summary_rows(&entry(c), Some(&data));
        let get = |l: &str| rows.iter().find(|r| r.label == l);
        assert_eq!(get("Camera").unwrap().value, "Canon EOS R5");
        assert_eq!(get("Exposure").unwrap().value, "1/250 s · f/2.8 · ISO 400");
        assert!(get("EV100").unwrap().derived);
        assert_eq!(get("Size").unwrap().value, "6000 × 4000 px");
        assert_eq!(get("Aspect").unwrap().value, "1.5 (3:2)");
        assert!(get("Aspect").unwrap().derived);
        assert_eq!(get("Orientation").unwrap().value, "Landscape");
        assert!(get("Latitude").is_some() && get("Longitude").is_none() && get("Lens").is_none() && get("Flash").is_none() && get("Date").is_none());
        assert_eq!(get("File").unwrap().value, "RAW · 24.1 MiB");
    }

    #[test]
    fn detail_rows_group_search_and_raw() {
        let f = |g: &str, n: &str, v: &str| MetadataField { group: g.into(), name: n.into(), value: v.into() };
        let data = InspectedMetadata { fields: vec![f("Camera", "Model", "EOS R5"), f("EXIF: Image", "Model", "EOS R5"), f("Lens", "Lens", "RF 50")], notices: vec!["MakerNotes are not decoded".into()] };
        let names = |rows: &[Row]| rows.iter().map(|r| r.label.clone()).collect::<Vec<_>>();
        assert_eq!(names(&detail_rows(&data, "", false)), ["Camera", "Model", "Lens", "Lens", "Note"]);
        assert!(names(&detail_rows(&data, "", true)).contains(&"EXIF: Image".to_owned()));
        let hit = detail_rows(&data, " EOS ", false);
        assert!(names(&hit).contains(&"EXIF: Image".to_owned()), "a search opens the raw groups");
        assert!(!names(&hit).contains(&"Lens".to_owned()));
        assert_eq!(copy_text(&detail_rows(&data, "rf 50", false)), "Lens\tLens\tRF 50");
        assert_eq!(copy_text(&[row("", "Aperture", "f/2.8", false)]), "Aperture\tf/2.8");
    }

    #[test]
    fn cache_keeps_eight_most_recent() {
        let cache = Cache::default();
        for i in 0..10u64 {
            cache.put((PathBuf::from(format!("f{i}")), None, i), Arc::new(InspectedMetadata::default()));
        }
        assert!(cache.get(&(PathBuf::from("f0"), None, 0)).is_none());
        assert!(cache.get(&(PathBuf::from("f9"), None, 9)).is_some());
        cache.forget_path(&PathBuf::from("f9"));
        assert!(cache.get(&(PathBuf::from("f9"), None, 9)).is_none());
    }


    #[test]
    fn cache_finds_the_newest_entry_by_path() {
        let cache = Cache::default();
        let p = PathBuf::from("a.cr3");
        assert!(cache.get_path(&p).is_none());
        cache.put((p.clone(), None, 1), Arc::new(InspectedMetadata::default()));
        cache.put((p.clone(), None, 2), Arc::new(InspectedMetadata::default()));
        assert!(cache.get_path(&p).is_some());
        cache.forget_path(&p);
        assert!(cache.get_path(&p).is_none());
    }

    #[test]
    fn one_reader_thread_reads_off_the_ui_thread_and_reports_the_newest() {
        let dir = std::env::temp_dir().join(format!("rawgraph-meta-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<PathBuf> = (0..3).map(|i| dir.join(format!("f{i}.txt"))).collect();
        for f in &files {
            std::fs::write(f, b"not an image").unwrap();
        }
        let mut st = MetaState::default();
        st.request(&files[0]);
        st.request(&files[0]); // same selection: no second request
        st.request(&files[1]);
        st.request(&files[2]);
        assert_eq!(st.inflight.as_deref(), Some(files[2].as_path()));
        let mut got = None;
        for _ in 0..200 {
            if let Some(p) = st.finished() {
                got = Some(p);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(got.as_deref(), Some(files[2].as_path()));
        assert!(st.cache.get_path(&files[2]).is_some());
        assert!(st.inflight.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn the_selected_file_is_checked_again_and_a_change_is_reported() {
        let dir = std::env::temp_dir().join(format!("rawgraph-meta-recheck-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.txt");
        std::fs::write(&file, b"one").unwrap();
        let wait = |st: &mut MetaState| {
            for _ in 0..200 {
                if let Some(p) = st.finished() {
                    return Some(p);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            None
        };
        let mut st = MetaState::default();
        let t0 = Instant::now();
        st.request_at(&file, t0);
        assert_eq!(wait(&mut st).as_deref(), Some(file.as_path()));
        // Too early: no new request; an unchanged file after the interval is not reported.
        st.request_at(&file, t0 + Duration::from_millis(500));
        assert!(st.inflight.is_none());
        st.request_at(&file, t0 + RECHECK);
        assert_eq!(st.requested_at, Some(t0 + RECHECK));
        std::thread::sleep(Duration::from_millis(300));
        assert!(st.finished().is_none(), "unchanged: nothing to redraw");
        // The file changes (size is part of the cache key): the next check reads it and reports it.
        std::fs::write(&file, b"a longer content than before").unwrap();
        st.request_at(&file, t0 + RECHECK * 2);
        assert_eq!(wait(&mut st).as_deref(), Some(file.as_path()), "a changed file is noticed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
