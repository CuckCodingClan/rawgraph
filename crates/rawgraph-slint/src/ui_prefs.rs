//! View preferences remembered across restarts (#147): the Timeline's options, the gallery's sort and filters, the
//! Metadata panel's switches and the viewer's mask overlay toggle. They are global (the same in every project)
//! and live in `layout.json` under `view_prefs`, next to the panel layout. Slint-free: `ui_prefs_glue.rs` reads
//! them from and applies them to the window and the Rust state.
//!
//! Stable meaning of stored choices:
//! * Timeline axes and style are stored by their variant NAME (`"Time"`, `"Iso"`, `"Lanes"`, `"Scatter"`), so
//!   reordering the pickers or inserting axes keeps a saved choice; an unknown name falls back to the default. The
//!   Scatter style's Y axis (`y`, #154) is an X axis name too; files from before it load ISO.
//! * The Timeline bin choice is an index into `timeline_glue::TIME_BINS` / `VALUE_BINS` (append only), valid for
//!   the stored axis; out of range = Auto.
//! * The gallery sort is the index the gallery itself uses (`gallery::SORT_KEYS` then `CONTENT_KEYS`, append
//!   only); out of range = Name.
//!
//! Not remembered on purpose: selections and ranges (Timeline range filter, hidden legend keys, zoom), "Show
//! similar", the Metadata search text, the viewer's display exposure, compare mode and pins, dialog job options.

use std::time::{Duration, Instant};

use crate::gallery::{self, View};
use crate::timeline::{self, Style, XAxis, ZAxis, X_AXES, Z_AXES};

/// The file is written this long after the last change (a burst of clicks or typing writes once).
pub const SAVE_DELAY: Duration = Duration::from_secs(1);

fn name<T: std::fmt::Debug>(value: T) -> String {
    format!("{value:?}")
}

/// Every remembered view option.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct UiPrefs {
    pub timeline: TimelinePrefs,
    pub gallery: GalleryPrefs,
    pub metadata: MetadataPrefs,
    pub viewer: ViewerPrefs,
}

/// One section of `value`; missing or damaged = defaults (the other sections still load).
fn section<T: serde::de::DeserializeOwned + Default>(value: &serde_json::Value, key: &str) -> T {
    value.get(key).and_then(|s| serde_json::from_value(s.clone()).ok()).unwrap_or_default()
}

impl UiPrefs {
    /// Reads the `view_prefs` entry of `layout.json`; every value is validated.
    pub fn from_value(value: &serde_json::Value) -> UiPrefs {
        UiPrefs {
            timeline: section::<TimelinePrefs>(value, "timeline").sanitized(),
            gallery: section::<GalleryPrefs>(value, "gallery").sanitized(),
            metadata: section(value, "metadata"),
            viewer: section(value, "viewer"),
        }
    }
}

/// The viewer's view toggles (not the display exposure, which starts at 0 EV every time).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ViewerPrefs {
    /// View > Show mask overlay (key M).
    pub mask_overlay: bool,
}

/// The Timeline strip's options.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TimelinePrefs {
    /// "Gap compression" (off by default).
    pub compress: bool,
    /// Gap threshold in seconds (1 s .. 7 d).
    pub threshold_s: f64,
    /// X axis by variant name (`XAxis`).
    pub x: String,
    /// Breakdown by variant name (`ZAxis`).
    pub z: String,
    /// `Stacked`, `Lanes` or `Scatter`.
    pub style: String,
    /// Bin choice of the axis (0 = Auto).
    pub bin: usize,
    /// Y axis of the Scatter style by variant name (`XAxis`, #154); missing in older files = ISO.
    pub y: String,
}

impl Default for TimelinePrefs {
    fn default() -> Self {
        TimelinePrefs { compress: false, threshold_s: timeline::THRESHOLD_DEFAULT, x: name(XAxis::Time), z: name(ZAxis::None), style: name(Style::Stacked), bin: 0, y: name(DEFAULT_Y) }
    }
}

/// The Scatter style's Y axis until one is picked.
pub const DEFAULT_Y: XAxis = XAxis::Iso;

/// Every style, in switch order.
pub const STYLES: [Style; 3] = [Style::Stacked, Style::Lanes, Style::Scatter];

/// Number of bin choices of axis `x` (`timeline_glue::TIME_BINS` for the time, `VALUE_BINS` else).
pub fn bin_count(x: XAxis) -> usize {
    if x == XAxis::Time {
        crate::timeline_glue::TIME_BINS.len()
    } else {
        crate::timeline_glue::VALUE_BINS.len()
    }
}

/// Index of the Stacked / Lanes / Scatter switch.
pub fn style_index(style: Style) -> i32 {
    match style {
        Style::Stacked => 0,
        Style::Lanes => 1,
        Style::Scatter => 2,
    }
}

/// The Timeline's options as the chart uses them (see `timeline_glue::view_options`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewOptions {
    pub x: XAxis,
    pub y: XAxis,
    pub z: ZAxis,
    pub style: Style,
    pub bin: usize,
}

impl TimelinePrefs {
    pub fn of(v: ViewOptions, compress: bool, threshold_s: f64) -> TimelinePrefs {
        TimelinePrefs { compress, threshold_s, x: name(v.x), z: name(v.z), style: name(v.style), bin: v.bin, y: name(v.y) }.sanitized()
    }

    /// The chart options (sanitized).
    pub fn view(&self) -> ViewOptions {
        ViewOptions { x: self.x_axis(), y: self.y_axis(), z: self.z_axis(), style: self.style(), bin: self.bin_index() }
    }

    pub fn x_axis(&self) -> XAxis {
        X_AXES.iter().copied().find(|a| name(*a) == self.x).unwrap_or(XAxis::Time)
    }

    pub fn y_axis(&self) -> XAxis {
        X_AXES.iter().copied().find(|a| name(*a) == self.y).unwrap_or(DEFAULT_Y)
    }

    pub fn z_axis(&self) -> ZAxis {
        Z_AXES.iter().copied().find(|a| name(*a) == self.z).unwrap_or(ZAxis::None)
    }

    pub fn style(&self) -> Style {
        STYLES.into_iter().find(|s| name(*s) == self.style).unwrap_or(Style::Stacked)
    }

    /// The bin choice when it exists for the axis, else Auto.
    pub fn bin_index(&self) -> usize {
        if self.bin < bin_count(self.x_axis()) {
            self.bin
        } else {
            0
        }
    }

    pub fn threshold(&self) -> f64 {
        if self.threshold_s.is_finite() {
            self.threshold_s.clamp(timeline::THRESHOLD_MIN, timeline::THRESHOLD_MAX)
        } else {
            timeline::THRESHOLD_DEFAULT
        }
    }

    pub fn sanitized(&self) -> TimelinePrefs {
        TimelinePrefs { compress: self.compress, threshold_s: self.threshold(), x: name(self.x_axis()), z: name(self.z_axis()), style: name(self.style()), bin: self.bin_index(), y: name(self.y_axis()) }
    }
}

/// The gallery's sort and filters (the integers of `gallery::View`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GalleryPrefs {
    pub sort: i32,
    pub descending: bool,
    pub min_rating: i32,
    pub flag: i32,
    pub label: i32,
    pub flash: i32,
    /// "Filter by name".
    pub name: String,
    pub iso_min: String,
    pub iso_max: String,
    /// Keyword filter; kept even when the open project has none of them (the filter then matches nothing and
    /// the gallery shows it as active, with Clear filters).
    pub keywords: Vec<String>,
    pub keyword_all: bool,
    pub no_keywords: bool,
    /// "Best of each group".
    pub best_of: bool,
    /// View > Show missing files only.
    pub missing_only: bool,
}

/// `v` when it is in 0..=max, else 0 (the "any" choice).
fn within(v: i32, max: i32) -> i32 {
    if (0..=max).contains(&v) {
        v
    } else {
        0
    }
}

impl GalleryPrefs {
    pub fn of(v: &View) -> GalleryPrefs {
        GalleryPrefs {
            sort: v.sort,
            descending: v.descending,
            min_rating: v.min_rating,
            flag: v.flag,
            label: v.label,
            flash: v.flash,
            name: v.text.clone(),
            iso_min: v.iso_min.clone(),
            iso_max: v.iso_max.clone(),
            keywords: v.keywords.clone(),
            keyword_all: v.keyword_all,
            no_keywords: v.no_keywords,
            best_of: v.best_of,
            missing_only: v.missing_only,
        }
        .sanitized()
    }

    pub fn sanitized(&self) -> GalleryPrefs {
        let sorts = (gallery::SORT_KEYS.len() + gallery::CONTENT_KEYS.len()) as i32;
        // "No keywords" and a keyword list exclude each other (the gallery clears one when the other is set).
        let keywords: Vec<String> = if self.no_keywords { Vec::new() } else { self.keywords.iter().filter(|k| !k.trim().is_empty()).cloned().collect() };
        GalleryPrefs {
            sort: if (0..sorts).contains(&self.sort) { self.sort } else { 0 },
            descending: self.descending,
            min_rating: within(self.min_rating, 5),
            flag: within(self.flag, 3),
            label: within(self.label, gallery::LABELS.len() as i32),
            flash: within(self.flash, 2),
            name: self.name.clone(),
            iso_min: self.iso_min.clone(),
            iso_max: self.iso_max.clone(),
            keywords,
            keyword_all: self.keyword_all,
            no_keywords: self.no_keywords,
            best_of: self.best_of,
            missing_only: self.missing_only,
        }
    }

    /// Puts the remembered values into `v`; the Timeline range and "Show similar" stay as they are.
    pub fn apply_to(&self, v: &mut View) {
        let p = self.sanitized();
        v.sort = p.sort;
        v.descending = p.descending;
        v.min_rating = p.min_rating;
        v.flag = p.flag;
        v.label = p.label;
        v.flash = p.flash;
        v.text = p.name;
        v.iso_min = p.iso_min;
        v.iso_max = p.iso_max;
        v.keywords = p.keywords;
        v.keyword_all = p.keyword_all;
        v.no_keywords = p.no_keywords;
        v.best_of = p.best_of;
        v.missing_only = p.missing_only;
    }
}

/// The Metadata panel's switches.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct MetadataPrefs {
    /// "All fields" instead of the summary.
    pub show_all: bool,
    /// "Raw tags" in the all-fields view.
    pub include_raw: bool,
}

/// Write-behind timer: `due` turns true once, `delay` after the LAST `changed`.
#[derive(Clone, Copy, Debug)]
pub struct Debounce {
    delay: Duration,
    since: Option<Instant>,
}

impl Debounce {
    pub fn new(delay: Duration) -> Debounce {
        Debounce { delay, since: None }
    }

    pub fn changed(&mut self, now: Instant) {
        self.since = Some(now);
    }

    pub fn due(&mut self, now: Instant) -> bool {
        match self.since {
            Some(t) if now.saturating_duration_since(t) >= self.delay => {
                self.since = None;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline_glue::{TIME_BINS, VALUE_BINS};

    fn all_set() -> UiPrefs {
        UiPrefs {
            timeline: TimelinePrefs { compress: true, threshold_s: 7200.0, x: "Iso".into(), z: "Lens".into(), style: "Lanes".into(), bin: 2, y: "Aperture".into() },
            gallery: GalleryPrefs {
                sort: 7,
                descending: true,
                min_rating: 3,
                flag: 1,
                label: 4,
                flash: 2,
                name: "IMG_1".into(),
                iso_min: "100".into(),
                iso_max: "3200".into(),
                keywords: vec!["Travel|Italy".into(), "Family".into()],
                keyword_all: true,
                no_keywords: false,
                best_of: true,
                missing_only: true,
            },
            metadata: MetadataPrefs { show_all: true, include_raw: true },
            viewer: ViewerPrefs { mask_overlay: true },
        }
    }

    fn round_trip(p: &UiPrefs) -> UiPrefs {
        UiPrefs::from_value(&serde_json::to_value(p).unwrap())
    }

    #[test]
    fn compress_gaps_is_off_by_default() {
        let t = TimelinePrefs::default();
        assert!(!t.compress);
        assert_eq!((t.x_axis(), t.z_axis(), t.style(), t.bin_index()), (XAxis::Time, ZAxis::None, Style::Stacked, 0));
        assert_eq!(t.threshold(), timeline::THRESHOLD_DEFAULT);
    }

    #[test]
    fn every_section_round_trips() {
        let p = all_set();
        assert_eq!(round_trip(&p), p);
        assert_eq!(round_trip(&UiPrefs::default()), UiPrefs::default());
        // Each section alone (the others default).
        let only_timeline = UiPrefs { timeline: p.timeline.clone(), ..UiPrefs::default() };
        assert_eq!(round_trip(&only_timeline), only_timeline);
        let only_gallery = UiPrefs { gallery: p.gallery.clone(), ..UiPrefs::default() };
        assert_eq!(round_trip(&only_gallery), only_gallery);
        let only_meta = UiPrefs { metadata: p.metadata.clone(), ..UiPrefs::default() };
        assert_eq!(round_trip(&only_meta), only_meta);
        let only_viewer = UiPrefs { viewer: p.viewer.clone(), ..UiPrefs::default() };
        assert_eq!(round_trip(&only_viewer), only_viewer);
    }

    #[test]
    fn every_axis_and_style_round_trips_by_name() {
        for x in X_AXES {
            for style in STYLES {
                let v = ViewOptions { x, y: XAxis::Ev, z: ZAxis::Camera, style, bin: 1 };
                let t = TimelinePrefs::of(v, true, 60.0);
                let back = round_trip(&UiPrefs { timeline: t, ..UiPrefs::default() }).timeline;
                assert_eq!(back.view(), v, "{x:?}");
            }
            // Every axis is also a Y axis of the Scatter style.
            let v = ViewOptions { x: XAxis::Time, y: x, z: ZAxis::None, style: Style::Scatter, bin: 0 };
            assert_eq!(round_trip(&UiPrefs { timeline: TimelinePrefs::of(v, false, 3600.0), ..UiPrefs::default() }).timeline.view(), v);
        }
        for z in Z_AXES {
            let v = ViewOptions { x: XAxis::Time, y: DEFAULT_Y, z, style: Style::Stacked, bin: 0 };
            assert_eq!(round_trip(&UiPrefs { timeline: TimelinePrefs::of(v, false, 3600.0), ..UiPrefs::default() }).timeline.z_axis(), z);
        }
        // Stored by name: the JSON says what it is.
        let v = ViewOptions { x: XAxis::Ev, y: XAxis::Shutter, z: ZAxis::Lens, style: Style::Scatter, bin: 0 };
        let json = serde_json::to_value(TimelinePrefs::of(v, false, 3600.0)).unwrap();
        assert_eq!((json["x"].as_str(), json["y"].as_str(), json["style"].as_str()), (Some("Ev"), Some("Shutter"), Some("Scatter")));
        assert_eq!(STYLES.map(style_index), [0, 1, 2]);
        assert_eq!(STYLES.map(|s| Style::from_index(style_index(s) as usize)), STYLES);
    }

    #[test]
    fn prefs_from_before_the_scatter_style_still_load() {
        // A #147 file: no `y`, style Lanes, x Aperture.
        let v = serde_json::json!({"timeline": {"compress": true, "threshold_s": 600.0, "x": "Aperture", "z": "Camera", "style": "Lanes", "bin": 3}});
        let t = UiPrefs::from_value(&v).timeline;
        assert_eq!(t.view(), ViewOptions { x: XAxis::Aperture, y: DEFAULT_Y, z: ZAxis::Camera, style: Style::Lanes, bin: 3 });
        assert!(t.compress);
        // An unknown Y name falls back to the default, the rest stays.
        let t = TimelinePrefs { y: "Diagonal".into(), style: "Scatter".into(), ..TimelinePrefs::default() }.sanitized();
        assert_eq!((t.y_axis(), t.style()), (DEFAULT_Y, Style::Scatter));
    }

    #[test]
    fn missing_or_damaged_sections_fall_back() {
        let v = serde_json::json!({"timeline": 5, "gallery": {"sort": 3, "flag": "pick"}, "metadata": {"show_all": true}});
        let p = UiPrefs::from_value(&v);
        assert_eq!(p.timeline, TimelinePrefs::default());
        // A field of the wrong type makes its section default (the others still load).
        assert_eq!(p.gallery, GalleryPrefs::default());
        assert!(p.metadata.show_all && !p.metadata.include_raw);
        let p = UiPrefs::from_value(&serde_json::json!({"gallery": {"sort": 3}}));
        assert_eq!(p.gallery, GalleryPrefs { sort: 3, ..GalleryPrefs::default() });
        assert_eq!(UiPrefs::from_value(&serde_json::Value::Null), UiPrefs::default());
    }

    #[test]
    fn invalid_values_fall_back_to_defaults() {
        let t = TimelinePrefs { compress: true, threshold_s: f64::NAN, x: "Sideways".into(), z: "".into(), style: "Heatmap".into(), bin: 99, y: "".into() }.sanitized();
        assert_eq!(t, TimelinePrefs { compress: true, ..TimelinePrefs::default() });
        assert_eq!(TimelinePrefs { threshold_s: 1e12, ..TimelinePrefs::default() }.threshold(), timeline::THRESHOLD_MAX);
        assert_eq!(TimelinePrefs { threshold_s: 0.0, ..TimelinePrefs::default() }.threshold(), timeline::THRESHOLD_MIN);
        // A bin choice is valid for its axis only: the time axis has more choices than the value axes.
        let time = TimelinePrefs { bin: TIME_BINS.len() - 1, ..TimelinePrefs::default() };
        assert_eq!(time.bin_index(), TIME_BINS.len() - 1);
        let iso = TimelinePrefs { x: "Iso".into(), bin: TIME_BINS.len() - 1, ..TimelinePrefs::default() };
        assert_eq!(iso.bin_index(), 0);
        let iso = TimelinePrefs { x: "Iso".into(), bin: VALUE_BINS.len() - 1, ..TimelinePrefs::default() };
        assert_eq!(iso.bin_index(), VALUE_BINS.len() - 1);
        let g = GalleryPrefs { sort: 999, min_rating: 9, flag: -1, label: 6, flash: 3, ..GalleryPrefs::default() }.sanitized();
        assert_eq!(g, GalleryPrefs::default());
        let last = (gallery::SORT_KEYS.len() + gallery::CONTENT_KEYS.len()) as i32 - 1;
        assert_eq!(GalleryPrefs { sort: last, ..GalleryPrefs::default() }.sanitized().sort, last);
        let both = GalleryPrefs { no_keywords: true, keywords: vec!["A".into()], ..GalleryPrefs::default() }.sanitized();
        assert!(both.no_keywords && both.keywords.is_empty());
    }

    #[test]
    fn gallery_prefs_follow_the_view_and_leave_transient_state_alone() {
        let p = all_set().gallery;
        let mut v = View { ids: Some([rawgraph_core::ImageId(4)].into_iter().collect()), ..View::default() };
        p.apply_to(&mut v);
        assert_eq!(GalleryPrefs::of(&v), p);
        assert!(v.ids.is_some(), "the Timeline range is not a remembered setting");
        assert!(v.is_active());
        // Keywords unknown to the project are kept (the filter then simply matches nothing).
        assert_eq!(v.keywords, ["Travel|Italy", "Family"]);
    }

    #[test]
    fn debounce_writes_once_after_the_last_change() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut d = Debounce::new(SAVE_DELAY);
        assert!(!d.due(t0 + ms(5000)), "nothing changed");
        d.changed(t0);
        assert!(!d.due(t0 + ms(500)));
        d.changed(t0 + ms(900));
        assert!(!d.due(t0 + ms(1500)), "a later change restarts the delay");
        assert!(d.due(t0 + ms(1900)));
        assert!(!d.due(t0 + ms(3000)), "written once");
    }
}
