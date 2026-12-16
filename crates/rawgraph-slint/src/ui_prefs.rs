//! View preferences remembered across restarts (#147): the Stats panel's options, the gallery's sort and filters, the
//! Metadata panel's switches and the viewer's mask overlay toggle. They are global (the same in every project)
//! and live in `layout.json` under `view_prefs`, next to the panel layout. Slint-free: `ui_prefs_glue.rs` reads
//! them from and applies them to the window and the Rust state.
//!
//! Stable meaning of stored choices:
//! * The Stats panel (#161, formerly Timeline; the section keeps its key `timeline`) stores axes, breakdowns and the
//!   style by their variant NAME (`"Iso"`, `"Lanes"`; the Scatter Y also `"Images"`), so reordering the pickers or
//!   inserting axes keeps a saved choice; an unknown name falls back to the default.
//! * Files from before #161 have no view switches: they are migrated once by [`TimelinePrefs::view`] (see
//!   [`migrate`]): the old style `Scatter` becomes the Scatter view (X / Y / Z kept), an old value X axis with
//!   Stacked / Lanes becomes the Scatter view with Y = Images, an old time X stays the Timeline view.
//! * The Timeline view's bin choice is an index into `timeline_glue::TIME_BINS` (append only); out of range = Auto.
//! * The gallery sort is the index the gallery itself uses (`gallery::SORT_KEYS` then `CONTENT_KEYS`, append
//!   only); out of range = Name.
//!
//! Not remembered on purpose: selections and ranges (the Stats range filter, hidden legend keys, zoom), "Show
//! similar", the Metadata search text, the viewer's display exposure, compare mode and pins, dialog job options.

use std::time::{Duration, Instant};

use crate::gallery::{self, View};
use crate::timeline::{self, ScatterY, Style, XAxis, ZAxis, X_AXES, Z_AXES};

/// The file is written this long after the last change (a burst of clicks or typing writes once).
pub const SAVE_DELAY: Duration = Duration::from_secs(1);

fn name<T: std::fmt::Debug>(value: T) -> String {
    format!("{value:?}")
}

/// Every remembered view option.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct UiPrefs {
    pub timeline: TimelinePrefs,
    pub gallery: GalleryPrefs,
    pub metadata: MetadataPrefs,
    pub viewer: ViewerPrefs,
}

/// The defaults as they are used (the Stats section sanitized, as every loaded file is).
impl Default for UiPrefs {
    fn default() -> Self {
        UiPrefs { timeline: TimelinePrefs::default().sanitized(), gallery: GalleryPrefs::default(), metadata: MetadataPrefs::default(), viewer: ViewerPrefs::default() }
    }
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

/// The Stats panel's options (#161; stored under the old section key `timeline`). Field names of the #147 / #154
/// files keep their keys: `x` / `y` are now the Scatter view's axes, `z` / `style` / `bin` / `compress` /
/// `threshold_s` the Timeline view's. A file without `timeline_view` / `scatter_view` is from before #161 and is
/// migrated by [`migrate`].
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TimelinePrefs {
    /// "Gap compression" of the Timeline view (off by default).
    pub compress: bool,
    /// Gap threshold in seconds (1 s .. 7 d).
    pub threshold_s: f64,
    /// Scatter view X by variant name (`XAxis`); before #161 the Timeline's X axis.
    pub x: String,
    /// Timeline view breakdown by variant name (`ZAxis`).
    pub z: String,
    /// Timeline view `Stacked` or `Lanes` (before #161 also `Scatter`, see [`migrate`]).
    pub style: String,
    /// Timeline view bin choice (index into `timeline_glue::TIME_BINS`, 0 = Auto).
    pub bin: usize,
    /// Scatter view Y: an `XAxis` name or `Images`.
    pub y: String,
    /// Scatter view colour (breakdown) by variant name; missing before #161.
    pub sz: Option<String>,
    /// Which views are shown; both missing = a file from before #161.
    pub timeline_view: Option<bool>,
    pub scatter_view: Option<bool>,
}

/// The raw default: what a missing field of a stored file reads as. The view switches stay `None` here, so a file
/// from before #161 is recognised and migrated; a missing `x` is the old default, the capture time (Timeline view).
impl Default for TimelinePrefs {
    fn default() -> Self {
        TimelinePrefs {
            compress: false,
            threshold_s: timeline::THRESHOLD_DEFAULT,
            x: name(XAxis::Time),
            z: name(ZAxis::None),
            style: name(Style::Stacked),
            bin: 0,
            y: String::new(),
            sz: None,
            timeline_view: None,
            scatter_view: None,
        }
    }
}

/// Every Timeline style, in switch order.
pub const STYLES: [Style; 2] = [Style::Stacked, Style::Lanes];

/// Index of the Stacked / Lanes switch.
pub fn style_index(style: Style) -> i32 {
    match style {
        Style::Stacked => 0,
        Style::Lanes => 1,
    }
}

/// The Stats panel's options as the views use them (see `timeline_glue::view_options`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewOptions {
    /// The Timeline view is shown (X = capture time).
    pub timeline: bool,
    /// The Scatter view is shown.
    pub scatter: bool,
    /// Timeline view: breakdown, Stacked / Lanes, bin choice.
    pub tz: ZAxis,
    pub style: Style,
    pub bin: usize,
    /// Scatter view: X, Y (an axis or Images) and colour.
    pub x: XAxis,
    pub y: ScatterY,
    pub sz: ZAxis,
}

impl Default for ViewOptions {
    fn default() -> Self {
        ViewOptions {
            timeline: true,
            scatter: false,
            tz: ZAxis::None,
            style: Style::Stacked,
            bin: 0,
            x: XAxis::Iso,
            y: ScatterY::Axis(timeline::default_y(XAxis::Iso)),
            sz: ZAxis::None,
        }
    }
}

impl ViewOptions {
    /// At least one view on (the Timeline view when neither is) and a Scatter Y that is not X itself.
    pub fn sanitized(self) -> ViewOptions {
        let mut v = self;
        if !v.timeline && !v.scatter {
            v.timeline = true;
        }
        if v.y == ScatterY::Axis(v.x) {
            v.y = ScatterY::Axis(timeline::default_y(v.x));
        }
        if v.bin >= crate::timeline_glue::TIME_BINS.len() {
            v.bin = 0;
        }
        v
    }

    /// The views after a click on header toggle `view` (0 Timeline, 1 Scatter): that view flips, but the last
    /// shown view stays on.
    pub fn toggled(self, view: usize) -> ViewOptions {
        let mut v = self;
        match view {
            0 if v.scatter || !v.timeline => v.timeline = !v.timeline,
            1 if v.timeline || !v.scatter => v.scatter = !v.scatter,
            _ => {}
        }
        v
    }
}

fn x_named(s: &str) -> Option<XAxis> {
    X_AXES.iter().copied().find(|a| name(*a) == s)
}

fn z_named(s: &str) -> Option<ZAxis> {
    Z_AXES.iter().copied().find(|a| name(*a) == s)
}

/// The stored name of a Scatter Y.
pub fn y_name(y: ScatterY) -> String {
    match y {
        ScatterY::Images => "Images".to_owned(),
        ScatterY::Axis(a) => name(a),
    }
}

fn y_named(s: &str) -> Option<ScatterY> {
    if s == "Images" {
        Some(ScatterY::Images)
    } else {
        x_named(s).map(ScatterY::Axis)
    }
}

/// The views of a file from before #161 (no view switches): one Timeline panel with an X axis and a style.
/// * style `Scatter`: the Scatter view alone, with that X, Y and breakdown;
/// * a value X (not the capture time) with Stacked / Lanes: the Scatter view alone with Y = Images (the old bar
///   chart over a value axis is now its histogram), the breakdown as its colour;
/// * the capture time: the Timeline view alone with its breakdown, style and bin.
///
/// The Timeline view keeps the old breakdown and (Stacked / Lanes) style in every case; the bin only where it was
/// a time bin.
pub fn migrate(old: &TimelinePrefs) -> ViewOptions {
    let x = old.x.as_str();
    let x_axis = x_named(x).unwrap_or(XAxis::Time);
    let z = z_named(&old.z).unwrap_or(ZAxis::None);
    let style = STYLES.into_iter().find(|s| name(*s) == old.style).unwrap_or(Style::Stacked);
    let base = ViewOptions { tz: z, style, sz: z, ..ViewOptions::default() };
    let v = if old.style == "Scatter" {
        let y = y_named(&old.y).unwrap_or(ScatterY::Axis(timeline::default_y(x_axis)));
        ViewOptions { timeline: false, scatter: true, x: x_axis, y, ..base }
    } else if x_axis != XAxis::Time {
        ViewOptions { timeline: false, scatter: true, x: x_axis, y: ScatterY::Images, ..base }
    } else {
        ViewOptions { timeline: true, scatter: false, bin: old.bin, ..base }
    };
    v.sanitized()
}

impl TimelinePrefs {
    pub fn of(v: ViewOptions, compress: bool, threshold_s: f64) -> TimelinePrefs {
        let v = v.sanitized();
        TimelinePrefs {
            compress,
            threshold_s,
            x: name(v.x),
            z: name(v.tz),
            style: name(v.style),
            bin: v.bin,
            y: y_name(v.y),
            sz: Some(name(v.sz)),
            timeline_view: Some(v.timeline),
            scatter_view: Some(v.scatter),
        }
    }

    /// The views' options (sanitized; a file from before #161 is migrated).
    pub fn view(&self) -> ViewOptions {
        if self.timeline_view.is_none() && self.scatter_view.is_none() {
            return migrate(self);
        }
        let d = ViewOptions::default();
        ViewOptions {
            timeline: self.timeline_view.unwrap_or(false),
            scatter: self.scatter_view.unwrap_or(false),
            tz: z_named(&self.z).unwrap_or(d.tz),
            style: STYLES.into_iter().find(|s| name(*s) == self.style).unwrap_or(d.style),
            bin: self.bin,
            x: x_named(&self.x).unwrap_or(d.x),
            y: y_named(&self.y).unwrap_or(d.y),
            sz: self.sz.as_deref().and_then(z_named).unwrap_or(d.sz),
        }
        .sanitized()
    }

    pub fn threshold(&self) -> f64 {
        if self.threshold_s.is_finite() {
            self.threshold_s.clamp(timeline::THRESHOLD_MIN, timeline::THRESHOLD_MAX)
        } else {
            timeline::THRESHOLD_DEFAULT
        }
    }

    pub fn sanitized(&self) -> TimelinePrefs {
        TimelinePrefs::of(self.view(), self.compress, self.threshold())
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
    use crate::timeline_glue::TIME_BINS;

    fn all_set() -> UiPrefs {
        let v = ViewOptions { timeline: true, scatter: true, tz: ZAxis::Lens, style: Style::Lanes, bin: 2, x: XAxis::Iso, y: ScatterY::Axis(XAxis::Aperture), sz: ZAxis::Camera };
        UiPrefs {
            timeline: TimelinePrefs::of(v, true, 7200.0),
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
        let t = UiPrefs::default().timeline;
        assert!(!t.compress);
        let v = t.view();
        assert_eq!((v.timeline, v.scatter, v.tz, v.style, v.bin), (true, false, ZAxis::None, Style::Stacked, 0));
        assert_eq!(t.threshold(), timeline::THRESHOLD_DEFAULT);
        // The default Scatter Y differs from its X.
        assert_ne!(v.y, ScatterY::Axis(v.x));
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
    fn every_axis_view_and_style_round_trips_by_name() {
        for x in X_AXES {
            for style in STYLES {
                for (tl, sc) in [(true, false), (false, true), (true, true)] {
                    let y = ScatterY::Axis(timeline::default_y(x));
                    let v = ViewOptions { timeline: tl, scatter: sc, tz: ZAxis::Camera, style, bin: 1, x, y, sz: ZAxis::Lens };
                    let back = round_trip(&UiPrefs { timeline: TimelinePrefs::of(v, true, 60.0), ..UiPrefs::default() }).timeline;
                    assert_eq!(back.view(), v, "{x:?}");
                }
            }
            // Every axis is also a Y of the Scatter view (except X itself), and so is Images.
            for y in [ScatterY::Axis(x), ScatterY::Images] {
                let v = ViewOptions { x: XAxis::Time, y, ..ViewOptions::default() }.sanitized();
                assert_eq!(round_trip(&UiPrefs { timeline: TimelinePrefs::of(v, false, 3600.0), ..UiPrefs::default() }).timeline.view(), v);
            }
        }
        for z in Z_AXES {
            let v = ViewOptions { tz: z, sz: z, ..ViewOptions::default() };
            let back = round_trip(&UiPrefs { timeline: TimelinePrefs::of(v, false, 3600.0), ..UiPrefs::default() }).timeline.view();
            assert_eq!((back.tz, back.sz), (z, z));
        }
        // Stored by name: the JSON says what it is.
        let v = ViewOptions { timeline: false, scatter: true, x: XAxis::Ev, y: ScatterY::Images, sz: ZAxis::Lens, ..ViewOptions::default() };
        let json = serde_json::to_value(TimelinePrefs::of(v, false, 3600.0)).unwrap();
        assert_eq!((json["x"].as_str(), json["y"].as_str(), json["sz"].as_str()), (Some("Ev"), Some("Images"), Some("Lens")));
        assert_eq!((json["timeline_view"].as_bool(), json["scatter_view"].as_bool()), (Some(false), Some(true)));
        assert_eq!(STYLES.map(style_index), [0, 1]);
        assert_eq!(STYLES.map(|s| Style::from_index(style_index(s) as usize)), STYLES);
    }

    /// The migration of files from before #161 (one Timeline panel with an X axis and a style).
    #[test]
    fn prefs_from_before_the_stats_panel_are_migrated() {
        let old = |x: &str, style: &str, y: Option<&str>, bin: usize| {
            let mut t = serde_json::json!({"compress": true, "threshold_s": 600.0, "x": x, "z": "Camera", "style": style, "bin": bin});
            if let Some(y) = y {
                t["y"] = y.into();
            }
            UiPrefs::from_value(&serde_json::json!({ "timeline": t })).timeline
        };
        let iso = ScatterY::Axis(XAxis::Iso);
        // (old x, old style, old y, old bin) -> (Timeline on, Scatter on, Scatter X, Scatter Y, Timeline bin)
        type Old = (&'static str, &'static str, Option<&'static str>, usize);
        type New = (bool, bool, XAxis, ScatterY, usize);
        let table: [(Old, New); 7] = [
            // Old Timeline over the capture time: the Timeline view, bin and style kept.
            (("Time", "Stacked", None, 3), (true, false, XAxis::Iso, ScatterY::Axis(XAxis::Shutter), 3)),
            (("Time", "Lanes", Some("Ev"), 5), (true, false, XAxis::Iso, ScatterY::Axis(XAxis::Shutter), 5)),
            // Old Scatter style: the Scatter view with its X and Y.
            (("Iso", "Scatter", Some("Ev"), 0), (false, true, XAxis::Iso, ScatterY::Axis(XAxis::Ev), 0)),
            (("Time", "Scatter", Some("Iso"), 2), (false, true, XAxis::Time, iso, 0)),
            // Old Scatter with Y = X (the reported ISO x ISO): Y moves off X.
            (("Iso", "Scatter", Some("Iso"), 0), (false, true, XAxis::Iso, ScatterY::Axis(XAxis::Shutter), 0)),
            // A value X with Stacked / Lanes: the Scatter view's histogram (Y = Images).
            (("Aperture", "Lanes", None, 3), (false, true, XAxis::Aperture, ScatterY::Images, 0)),
            (("Brightness", "Stacked", Some("Iso"), 1), (false, true, XAxis::Brightness, ScatterY::Images, 0)),
        ];
        for ((x, style, y, bin), (tl, sc, sx, sy, tbin)) in table {
            let t = old(x, style, y, bin);
            let v = t.view();
            assert_eq!((v.timeline, v.scatter, v.x, v.y, v.bin), (tl, sc, sx, sy, tbin), "{x} {style} {y:?}");
            // The breakdown carries over to both views; compression stays as it was.
            assert_eq!((v.tz, v.sz), (ZAxis::Camera, ZAxis::Camera));
            assert!(t.compress);
            // Migrated once: the stored file now has the view switches and reads the same.
            assert!(t.timeline_view.is_some() && t.scatter_view.is_some());
            assert_eq!(round_trip(&UiPrefs { timeline: t.clone(), ..UiPrefs::default() }).timeline.view(), v);
        }
        // An unknown Y name falls back to the default, the rest stays.
        let t = old("Ev", "Scatter", Some("Diagonal"), 0);
        assert_eq!((t.view().scatter, t.view().y), (true, ScatterY::Axis(XAxis::Iso)));
    }

    #[test]
    fn views_toggle_but_one_always_stays_on() {
        let tl = ViewOptions::default();
        assert_eq!((tl.timeline, tl.scatter), (true, false));
        // The only shown view does not switch off.
        assert_eq!(tl.toggled(0), tl);
        let both = tl.toggled(1);
        assert_eq!((both.timeline, both.scatter), (true, true));
        let sc = both.toggled(0);
        assert_eq!((sc.timeline, sc.scatter), (false, true));
        assert_eq!(sc.toggled(1), sc);
        assert_eq!(sc.toggled(7), sc);
        // A stored file with both off shows the Timeline view.
        let none = ViewOptions { timeline: false, scatter: false, ..ViewOptions::default() }.sanitized();
        assert!(none.timeline && !none.scatter);
    }

    #[test]
    fn missing_or_damaged_sections_fall_back() {
        let v = serde_json::json!({"timeline": 5, "gallery": {"sort": 3, "flag": "pick"}, "metadata": {"show_all": true}});
        let p = UiPrefs::from_value(&v);
        assert_eq!(p.timeline, UiPrefs::default().timeline);
        // A field of the wrong type makes its section default (the others still load).
        assert_eq!(p.gallery, GalleryPrefs::default());
        assert!(p.metadata.show_all && !p.metadata.include_raw);
        let p = UiPrefs::from_value(&serde_json::json!({"gallery": {"sort": 3}}));
        assert_eq!(p.gallery, GalleryPrefs { sort: 3, ..GalleryPrefs::default() });
        assert_eq!(UiPrefs::from_value(&serde_json::Value::Null), UiPrefs::default());
    }

    #[test]
    fn invalid_values_fall_back_to_defaults() {
        let raw = TimelinePrefs {
            compress: true,
            threshold_s: f64::NAN,
            x: "Sideways".into(),
            z: "".into(),
            style: "Heatmap".into(),
            bin: 99,
            y: "".into(),
            sz: Some("Nope".into()),
            timeline_view: Some(true),
            scatter_view: Some(false),
        };
        assert_eq!(raw.sanitized(), TimelinePrefs { compress: true, ..UiPrefs::default().timeline });
        assert_eq!(TimelinePrefs { threshold_s: 1e12, ..TimelinePrefs::default() }.threshold(), timeline::THRESHOLD_MAX);
        assert_eq!(TimelinePrefs { threshold_s: 0.0, ..TimelinePrefs::default() }.threshold(), timeline::THRESHOLD_MIN);
        // The Timeline view's bin is a time bin: the last one is kept, past the end is Auto.
        let time = TimelinePrefs { bin: TIME_BINS.len() - 1, timeline_view: Some(true), ..TimelinePrefs::default() };
        assert_eq!(time.view().bin, TIME_BINS.len() - 1);
        let past = TimelinePrefs { bin: TIME_BINS.len(), timeline_view: Some(true), ..TimelinePrefs::default() };
        assert_eq!(past.view().bin, 0);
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
