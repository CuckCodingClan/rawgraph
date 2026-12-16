//! Metadata Filter ranges in the Timeline (pure, no Slint): which Timeline view a filter key gets, the
//! range bounds in axis units, snapping, the drag maths (create, move an edge, move the whole range) through
//! the plot's mapping (log axes and gap compression included), band geometry and hit-testing, live counts,
//! the stable range colours and the filter-mode session that never touches the user's own X axis choice.
//! `timeline_filter_glue.rs` connects it to the Timeline panel and the graph.

use rawgraph_core::graph::{range_matches, MAX_RANGES};
use rawgraph_core::{CaptureInfo, KeyKind, KeyValue, Measure, NamedRange, NodeId};

use crate::timeline::{GapMap, Timeline, XAxis};

/// How the Timeline shows a filter key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterView {
    /// A Timeline axis exists: the histogram over it with the ranges as bands.
    Axis(XAxis),
    /// A key with a fixed option list: one bar per option; a click toggles the option in the selected range.
    Choices(&'static [&'static str]),
    /// Text keys, keywords, time of day and numbers without an axis: edited in the Controls only.
    Controls,
}

/// The Timeline axis of a filter key, where both exist.
pub fn axis_of(m: Measure) -> Option<XAxis> {
    Some(match m {
        Measure::Iso => XAxis::Iso,
        Measure::ShutterSeconds => XAxis::Shutter,
        Measure::Aperture => XAxis::Aperture,
        Measure::Ev100 => XAxis::Ev,
        Measure::FocalLength => XAxis::Focal,
        Measure::FocalLength35 => XAxis::Focal35,
        Measure::AsShotKelvin => XAxis::Kelvin,
        Measure::CaptureTime => XAxis::Time,
        Measure::Brightness => XAxis::Brightness,
        Measure::Saturation => XAxis::Saturation,
        Measure::Hue => XAxis::Hue,
        Measure::Contrast => XAxis::Contrast,
        Measure::Warmth => XAxis::Warmth,
        Measure::Sharpness => XAxis::Sharpness,
        Measure::Noise => XAxis::Noise,
        Measure::Colourfulness => XAxis::Colourfulness,
        Measure::SkyShare => XAxis::SkyShare,
        Measure::Persons => XAxis::Persons,
        _ => return None,
    })
}

/// The Timeline view of a filter key.
pub fn view_of(m: Measure) -> FilterView {
    if let Some(x) = axis_of(m) {
        return FilterView::Axis(x);
    }
    match m.kind() {
        KeyKind::Choice(options) => FilterView::Choices(options),
        _ => FilterView::Controls,
    }
}

/// Writes `v` into the capture field axis `x` reads (content values measured on the edited picture are
/// plotted where the filter sees them; `None` = not measured yet, so the image has no value). Axes without such
/// a field are left alone.
pub fn set_axis_value(x: XAxis, cap: &mut CaptureInfo, v: Option<f32>) {
    match x {
        XAxis::Brightness => cap.brightness = v,
        XAxis::Saturation => cap.saturation = v,
        XAxis::Hue => {
            cap.hue = v;
            cap.hue_strength = v.map(|_| 100.0);
        }
        XAxis::Contrast => cap.contrast = v,
        XAxis::Warmth => cap.warmth = v,
        XAxis::Sharpness => cap.sharpness = v,
        XAxis::Noise => cap.noise = v,
        XAxis::Colourfulness => cap.colourfulness = v,
        _ => {}
    }
}

// ------------------------------------------------------------------------------ colours

/// Colours of the ranges, by range index (stable: range 3 is always the same colour, in the bands, the bars,
/// the legend and the Controls).
pub const RANGE_COLOURS: [[u8; 3]; 12] = [
    [0x5b, 0x8d, 0xef],
    [0xe0, 0xa4, 0x58],
    [0x6b, 0xbf, 0x8a],
    [0xc9, 0x7b, 0xd1],
    [0xe0, 0x6c, 0x75],
    [0x4c, 0xc9, 0xc0],
    [0xd4, 0xd4, 0x6a],
    [0xf0, 0x8a, 0xc0],
    [0x8f, 0xb3, 0xff],
    [0xb0, 0x8d, 0x57],
    [0x9a, 0xd0, 0x6b],
    [0xff, 0x9f, 0x6b],
];

/// Neutral grey of the Unmatched images.
pub const UNMATCHED_COLOUR: [u8; 3] = [0x6b, 0x70, 0x80];

/// Colour of range `i` (the palette repeats past its end, which the 12-range limit never reaches).
pub fn range_colour(i: usize) -> [u8; 3] {
    RANGE_COLOURS[i % RANGE_COLOURS.len()]
}

/// Label of range `i`: its name, else "Range n" (as the Controls and the output port call it).
pub fn range_label(i: usize, r: &NamedRange) -> String {
    if r.name.is_empty() {
        format!("Range {}", i + 1)
    } else {
        r.name.clone()
    }
}

// ------------------------------------------------------------------------------ bounds and mapping

fn tf(x: XAxis, v: f64) -> f64 {
    if x.is_log() {
        v.ln()
    } else {
        v
    }
}

fn inv(x: XAxis, t: f64) -> f64 {
    if x.is_log() {
        t.exp()
    } else {
        t
    }
}

/// The two bounds of a range in axis units (seconds for the time); `None` = open end (time ranges only).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub lo: Option<f64>,
    pub hi: Option<f64>,
}

/// The bounds of `r` on axis `x`. A time range's end is inclusive to the millisecond (`to` = 10:30:59.999 for
/// an end typed as 10:30); on the axis it is the exclusive end (10:31:00), so bands meet bins exactly.
pub fn bounds_of(x: XAxis, r: &NamedRange) -> Bounds {
    if x == XAxis::Time {
        Bounds { lo: r.from.map(|ms| ms as f64 / 1000.0), hi: r.to.map(|ms| (ms + 1) as f64 / 1000.0) }
    } else {
        Bounds { lo: Some(f64::from(r.min)), hi: Some(f64::from(r.max)) }
    }
}

/// Stores bounds `b` in `r` (milliseconds for the time, the end one millisecond before the exclusive axis end;
/// a number range keeps a bound that is `None`).
pub fn apply_bounds(x: XAxis, r: &mut NamedRange, b: Bounds) {
    if x == XAxis::Time {
        r.from = b.lo.map(|s| (s * 1000.0).round() as i64);
        r.to = b.hi.map(|s| (s * 1000.0).round() as i64 - 1);
    } else {
        if let Some(lo) = b.lo {
            r.min = lo as f32;
        }
        if let Some(hi) = b.hi {
            r.max = hi as f32;
        }
    }
}

/// Plot fraction (0..=1 across the plot) <-> axis value, the mapping the bars are drawn with.
pub trait AxisMap {
    /// Axis value (seconds for the time; the plain value on log axes) at plot fraction `f`.
    fn value(&self, f: f64) -> f64;
    /// Plot fraction of an axis value (clamped to the plot).
    fn frac(&self, v: f64) -> f64;
    /// The visible axis values (first, last).
    fn extent(&self) -> (f64, f64);
}

/// The Timeline's own mapping: bins of their real width, collapsed gaps of a fixed width.
pub struct PlotMap<'a> {
    pub tl: &'a Timeline,
    pub gaps: &'a GapMap,
}

impl AxisMap for PlotMap<'_> {
    fn value(&self, f: f64) -> f64 {
        inv(self.tl.x, self.tl.value_at(self.gaps.position(f)))
    }

    fn frac(&self, v: f64) -> f64 {
        let t = tf(self.tl.x, v);
        if t.is_nan() {
            return 0.0;
        }
        if t.is_infinite() {
            return if t > 0.0 { 1.0 } else { 0.0 };
        }
        self.gaps.x(self.tl.position_of(t)).clamp(0.0, 1.0)
    }

    fn extent(&self) -> (f64, f64) {
        (inv(self.tl.x, self.tl.t0), inv(self.tl.x, self.tl.t1))
    }
}

/// The current bin step of `tl` in transformed axis units (the width of an inner bin; the first and last bins
/// are clipped). `None` without bins.
pub fn bin_step(tl: &Timeline) -> Option<f64> {
    let n = tl.edges.len().checked_sub(1)?;
    if n == 0 {
        return None;
    }
    let i = usize::from(n >= 3);
    let w = tl.edges[i + 1] - tl.edges[i];
    (w.is_finite() && w > 0.0).then_some(w)
}

// ------------------------------------------------------------------------------ snapping

/// ISO values cameras use (third stops), for snapping range bounds on the ISO axis.
pub const ISO_LADDER: [f64; 43] = [
    25.0, 32.0, 40.0, 50.0, 64.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 320.0, 400.0, 500.0, 640.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3200.0,
    4000.0, 5000.0, 6400.0, 8000.0, 10000.0, 12800.0, 16000.0, 20000.0, 25600.0, 32000.0, 40000.0, 51200.0, 64000.0, 80000.0, 102400.0, 128000.0, 160000.0,
    204800.0, 256000.0, 320000.0, 409600.0,
];

/// Shutter times in seconds (third stops, 1/8000 s to 30 s, then whole minutes).
pub const SHUTTER_LADDER: [f64; 59] = [
    1.0 / 8000.0, 1.0 / 6400.0, 1.0 / 5000.0, 1.0 / 4000.0, 1.0 / 3200.0, 1.0 / 2500.0, 1.0 / 2000.0, 1.0 / 1600.0, 1.0 / 1250.0, 1.0 / 1000.0, 1.0 / 800.0,
    1.0 / 640.0, 1.0 / 500.0, 1.0 / 400.0, 1.0 / 320.0, 1.0 / 250.0, 1.0 / 200.0, 1.0 / 160.0, 1.0 / 125.0, 1.0 / 100.0, 1.0 / 80.0, 1.0 / 60.0, 1.0 / 50.0,
    1.0 / 40.0, 1.0 / 30.0, 1.0 / 25.0, 1.0 / 20.0, 1.0 / 15.0, 1.0 / 13.0, 1.0 / 10.0, 1.0 / 8.0, 1.0 / 6.0, 1.0 / 5.0, 1.0 / 4.0, 0.3, 0.4, 0.5, 0.6, 0.8,
    1.0, 1.3, 1.6, 2.0, 2.5, 3.2, 4.0, 5.0, 6.0, 8.0, 10.0, 13.0, 15.0, 20.0, 25.0, 30.0, 60.0, 120.0, 240.0, 480.0,
];

/// f-numbers (third stops, f/0.95 to f/64).
pub const APERTURE_LADDER: [f64; 37] = [
    0.95, 1.0, 1.1, 1.2, 1.4, 1.6, 1.8, 2.0, 2.2, 2.5, 2.8, 3.2, 3.5, 4.0, 4.5, 5.0, 5.6, 6.3, 7.1, 8.0, 9.0, 10.0, 11.0, 13.0, 14.0, 16.0, 18.0, 20.0, 22.0,
    25.0, 29.0, 32.0, 36.0, 40.0, 45.0, 51.0, 64.0,
];

/// A data value this close to a ladder value (in stops) takes its place, so a bound equals the recorded value
/// exactly and the inclusive range test never misses an image by a rounding error (1/13 s is 0.0769 or 0.08).
const DATA_SNAP_STOPS: f64 = 1.0 / 6.0;

fn nearest(values: impl Iterator<Item = f64>, t: f64, key: impl Fn(f64) -> f64) -> Option<f64> {
    values.filter(|v| v.is_finite()).min_by(|a, b| (key(*a) - t).abs().total_cmp(&(key(*b) - t).abs()))
}

/// Snaps a range bound `v` (axis units) to a value worth storing: the time to whole multiples of the bin step
/// (at least 1 s), ISO, shutter and aperture to the camera's third-stop values (or a recorded value next to
/// one, see `data`), whole-number axes to integers, the other axes to multiples of the bin step. `step` is the
/// bin step in transformed units (see [`bin_step`]); `data` the recorded values in transformed units (sorted
/// or not).
pub fn snap(x: XAxis, v: f64, step: Option<f64>, data: &[f64]) -> f64 {
    if !v.is_finite() {
        return v;
    }
    if x.is_log() {
        if v <= 0.0 {
            return v;
        }
        let ladder: &[f64] = match x {
            XAxis::Iso => &ISO_LADDER,
            XAxis::Shutter => &SHUTTER_LADDER,
            _ => &APERTURE_LADDER,
        };
        let t = v.ln();
        let rung = nearest(ladder.iter().copied(), t, f64::ln).unwrap_or(v);
        let tol = DATA_SNAP_STOPS * std::f64::consts::LN_2;
        return match nearest(data.iter().copied(), rung.ln(), |d| d) {
            Some(d) if (d - rung.ln()).abs() <= tol => d.exp(),
            _ => rung,
        };
    }
    let step = step.filter(|s| s.is_finite() && *s > 0.0);
    let step = match x {
        XAxis::Time => step.unwrap_or(1.0).max(1.0).round(),
        _ if x.is_integer() => step.unwrap_or(1.0).max(1.0).round(),
        _ => step.unwrap_or(0.0),
    };
    let snapped = if step > 0.0 { (v / step).round() * step } else { v };
    // Multiples of 0.1 and the like: drop the float noise (0.30000000000000004).
    let clean = (snapped * 1e6).round() / 1e6;
    match x {
        XAxis::Hue => clean.clamp(0.0, 360.0),
        _ => clean,
    }
}

/// Smallest distance between the two bounds of a range on axis `x`: one second on the time axis, nothing
/// elsewhere (`min <= max`; `min == max` tests exactly one value, such as ISO 400).
fn min_width(x: XAxis) -> f64 {
    if x == XAxis::Time {
        1.0
    } else {
        0.0
    }
}

/// Hue ranges may wrap through 360 (a start above the end), so their bounds may cross.
fn wraps(x: XAxis) -> bool {
    x == XAxis::Hue
}

// ------------------------------------------------------------------------------ drags

/// What a press on the plot grabbed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grab {
    /// Empty plot space: the drag creates a new range.
    Create,
    /// The low (left) bound of range `i`.
    Lo(usize),
    /// The high (right) bound of range `i`.
    Hi(usize),
    /// The body of range `i`: the drag moves the whole range.
    Body(usize),
}

impl Grab {
    /// The range a grab acts on (`None` for Create).
    pub fn range(self) -> Option<usize> {
        match self {
            Grab::Create => None,
            Grab::Lo(i) | Grab::Hi(i) | Grab::Body(i) => Some(i),
        }
    }
}

/// What the snapping needs to know about the plot.
#[derive(Clone, Copy, Debug)]
pub struct SnapCtx<'a> {
    pub x: XAxis,
    /// Bin step in transformed units ([`bin_step`]).
    pub step: Option<f64>,
    /// Recorded values in transformed units.
    pub data: &'a [f64],
}

impl SnapCtx<'_> {
    fn snap(&self, v: f64) -> f64 {
        snap(self.x, v, self.step, self.data)
    }
}

/// The bounds of a new range dragged from plot fraction `a` to `b`: both ends snapped, low first, at least one
/// snap step apart on linear axes (a drag inside one step still gives a range one step wide).
pub fn create_bounds(map: &dyn AxisMap, s: SnapCtx<'_>, a: f64, b: f64) -> Bounds {
    let (fa, fb) = (a.min(b).clamp(0.0, 1.0), a.max(b).clamp(0.0, 1.0));
    let mut lo = s.snap(map.value(fa));
    let mut hi = s.snap(map.value(fb));
    if hi < lo {
        std::mem::swap(&mut lo, &mut hi);
    }
    if !s.x.is_log() && hi - lo <= min_width(s.x) {
        let step = s.step.filter(|v| *v > 0.0).unwrap_or(1.0).max(min_width(s.x));
        hi = s.snap(lo + step).max(lo + min_width(s.x));
    }
    Bounds { lo: Some(lo), hi: Some(hi) }
}

/// Moves bound `lo_side` (true: the low bound) of `b` to the value at plot fraction `f`, snapped. The bound
/// never passes the other one (except on wrapping axes, where crossing makes a wrapping range).
pub fn move_edge(map: &dyn AxisMap, s: SnapCtx<'_>, b: Bounds, lo_side: bool, f: f64) -> Bounds {
    let v = s.snap(map.value(f.clamp(0.0, 1.0)));
    let w = min_width(s.x);
    let mut out = b;
    if lo_side {
        out.lo = Some(match b.hi {
            Some(hi) if !wraps(s.x) => v.min(hi - w),
            _ => v,
        });
    } else {
        out.hi = Some(match b.lo {
            Some(lo) if !wraps(s.x) => v.max(lo + w),
            _ => v,
        });
    }
    out
}

/// Moves the whole range `start` (its bounds when the drag began) by the distance between plot fractions
/// `from` and `to`, measured on the axis (transformed units: stops on log axes, real time through collapsed
/// gaps), so the range keeps its width. The low bound snaps; the high one follows at the same width (on log
/// axes it snaps to the ladder too). An open end stays open. Hue wraps through 360.
pub fn move_body(map: &dyn AxisMap, s: SnapCtx<'_>, start: Bounds, from: f64, to: f64) -> Bounds {
    let x = s.x;
    let delta = tf(x, map.value(to.clamp(0.0, 1.0))) - tf(x, map.value(from.clamp(0.0, 1.0)));
    if !delta.is_finite() {
        return start;
    }
    let shift = |v: f64| {
        let moved = inv(x, tf(x, v) + delta);
        if wraps(x) {
            moved.rem_euclid(360.0)
        } else {
            moved
        }
    };
    match (start.lo, start.hi) {
        (Some(lo), Some(hi)) => {
            let new_lo = s.snap(shift(lo));
            let new_hi = if x.is_log() {
                s.snap(inv(x, tf(x, new_lo) + (tf(x, hi) - tf(x, lo))))
            } else if wraps(x) {
                (new_lo + (hi - lo).rem_euclid(360.0)).rem_euclid(360.0)
            } else {
                new_lo + (hi - lo)
            };
            Bounds { lo: Some(new_lo), hi: Some(new_hi) }
        }
        (lo, hi) => Bounds { lo: lo.map(|v| s.snap(shift(v))), hi: hi.map(|v| s.snap(shift(v))) },
    }
}

/// The range table after a drag (`grab` on `start`, the table when the drag began) to the new `bounds`:
/// Create appends a new unnamed range (`None` when the table is full), an edge or body drag changes that
/// range's bounds only.
pub fn edited_table(x: XAxis, start: &[NamedRange], grab: Grab, bounds: Bounds) -> Option<Vec<NamedRange>> {
    let mut rows = start.to_vec();
    match grab {
        Grab::Create => {
            if rows.len() >= MAX_RANGES {
                return None;
            }
            let mut r = NamedRange::default();
            apply_bounds(x, &mut r, bounds);
            rows.push(r);
        }
        Grab::Lo(i) | Grab::Hi(i) | Grab::Body(i) => apply_bounds(x, rows.get_mut(i)?, bounds),
    }
    Some(rows)
}

// ------------------------------------------------------------------------------ bands and hit-testing

/// One coloured band of a range on the plot, in plot fractions. A wrapping hue range has two bands.
#[derive(Clone, Debug, PartialEq)]
pub struct Band {
    /// Index of the range in the table.
    pub range: usize,
    pub x0: f64,
    pub x1: f64,
    /// The low / high bound lies inside the plot (an open end or a bound outside the view has no handle).
    pub lo_edge: bool,
    pub hi_edge: bool,
}

/// The bands of `ranges` on the plot (a range entirely outside the view has none).
pub fn bands(map: &dyn AxisMap, x: XAxis, ranges: &[NamedRange]) -> Vec<Band> {
    let (e0, e1) = map.extent();
    let inside = |v: f64| (e0..=e1).contains(&v);
    let mut out = Vec::new();
    for (i, r) in ranges.iter().enumerate() {
        let b = bounds_of(x, r);
        let f = |v: Option<f64>, open: f64| v.map_or(open, |v| map.frac(v));
        match (b.lo, b.hi) {
            (Some(lo), Some(hi)) if wraps(x) && lo > hi => {
                // 330 to 30: from 330 to the top of the axis, and from the bottom to 30.
                out.push(Band { range: i, x0: map.frac(lo), x1: 1.0, lo_edge: inside(lo), hi_edge: false });
                out.push(Band { range: i, x0: 0.0, x1: map.frac(hi), lo_edge: false, hi_edge: inside(hi) });
            }
            (lo, hi) => {
                if lo.is_some_and(|v| v > e1) || hi.is_some_and(|v| v < e0) {
                    continue;
                }
                let (x0, x1) = (f(lo, 0.0), f(hi, 1.0));
                out.push(Band { range: i, x0, x1: x1.max(x0), lo_edge: lo.is_some_and(inside), hi_edge: hi.is_some_and(inside) });
            }
        }
    }
    out.retain(|b| b.x1 >= b.x0);
    out
}

/// Distance in pixels within which a press grabs a band edge.
pub const EDGE_GRAB_PX: f64 = 5.0;

/// What a press at plot fraction `f` grabs on a plot `width_px` wide: the nearest band edge within
/// [`EDGE_GRAB_PX`], else the body of the narrowest band under the pointer, else empty space (Create).
pub fn hit(bands: &[Band], f: f64, width_px: f64) -> Grab {
    let w = width_px.max(1.0);
    let mut best: Option<(f64, Grab)> = None;
    for b in bands {
        for (on, at, grab) in [(b.lo_edge, b.x0, Grab::Lo(b.range)), (b.hi_edge, b.x1, Grab::Hi(b.range))] {
            let d = (at - f).abs() * w;
            if on && d <= EDGE_GRAB_PX && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, grab));
            }
        }
    }
    if let Some((_, g)) = best {
        return g;
    }
    bands
        .iter()
        .filter(|b| (b.x0..=b.x1).contains(&f))
        .min_by(|a, b| (a.x1 - a.x0).total_cmp(&(b.x1 - b.x0)))
        .map_or(Grab::Create, |b| Grab::Body(b.range))
}

// ------------------------------------------------------------------------------ membership and counts

/// Where the filter sends an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Range(usize),
    Unmatched,
    /// No value for the key and "Missing metadata" is Exclude.
    Excluded,
}

/// The slot of an image with key value `value` (the first range that matches wins, as in the core).
pub fn slot_of(ranges: &[NamedRange], value: Option<&KeyValue<'_>>, negate: bool, exclude_missing: bool) -> Slot {
    match value {
        None if exclude_missing => Slot::Excluded,
        None => Slot::Unmatched,
        Some(v) => ranges.iter().position(|r| range_matches(r, v, negate)).map_or(Slot::Unmatched, Slot::Range),
    }
}

/// Images per range, Unmatched and Excluded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub ranges: Vec<u32>,
    pub unmatched: u32,
    pub excluded: u32,
}

/// Counts the slots of every image for a table of `n` ranges.
pub fn counts(slots: &[Slot], n: usize) -> Counts {
    let mut c = Counts { ranges: vec![0; n], ..Counts::default() };
    for s in slots {
        match s {
            Slot::Range(i) => {
                if let Some(v) = c.ranges.get_mut(*i) {
                    *v += 1;
                }
            }
            Slot::Unmatched => c.unmatched += 1,
            Slot::Excluded => c.excluded += 1,
        }
    }
    c
}

/// The key value of axis value `v` (axis units) for the range test: seconds become milliseconds on the time
/// axis, everything else is a number.
#[cfg(test)]
pub fn key_value_of(x: XAxis, v: f64) -> KeyValue<'static> {
    if x == XAxis::Time {
        KeyValue::Time((v * 1000.0).round() as i64)
    } else {
        KeyValue::Num(v as f32)
    }
}

/// Re-splits the bins of `tl` by range: key `i` < `labels.len()` is range `i`, the last key Unmatched (grey).
/// `points` are (transformed axis value, slot) of the images on the axis; Excluded ones are left out of the bars.
pub fn tint_bins(tl: &Timeline, points: &[(f64, Slot)], labels: &[String]) -> Timeline {
    let n = labels.len();
    let mut out = tl.clone();
    out.z_keys = labels.iter().cloned().chain(std::iter::once("Unmatched".to_owned())).collect();
    out.z_totals = vec![0; n + 1];
    for b in &mut out.bins {
        b.counts = vec![0; n + 1];
        b.total = 0;
    }
    let nb = out.bins.len();
    for (t, s) in points {
        if nb == 0 || !(out.t0..out.t1).contains(t) {
            continue;
        }
        let k = match s {
            Slot::Range(i) if *i < n => *i,
            Slot::Range(_) | Slot::Unmatched => n,
            Slot::Excluded => continue,
        };
        let b = out.edges.partition_point(|e| *e <= *t).saturating_sub(1).min(nb - 1);
        out.bins[b].counts[k] += 1;
        out.bins[b].total += 1;
        out.z_totals[k] += 1;
    }
    out.max_total = out.bins.iter().map(|b| b.total).max().unwrap_or(0);
    out
}

/// One bar of a Choice key's distribution: option `option`, its images, and the range it belongs to (the first
/// range whose option set holds it; `None`: Unmatched).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceBar {
    pub option: usize,
    pub count: u32,
    pub range: Option<usize>,
}

/// The bars of a Choice key: one per option (also the empty ones, so a click can add an option nobody has yet).
/// `values` are the option index of every input image (`None`: no value).
pub fn choice_bars(options: usize, values: &[Option<usize>], ranges: &[NamedRange]) -> Vec<ChoiceBar> {
    (0..options)
        .map(|o| ChoiceBar {
            option: o,
            count: values.iter().filter(|v| **v == Some(o)).count() as u32,
            range: u8::try_from(o).ok().and_then(|b| ranges.iter().position(|r| r.choices.contains(&b))),
        })
        .collect()
}

/// The table after a click on option bar `option` with range `selected` chosen: the option is toggled in that
/// range's set (removed from any other range first, so a click moves it). Without ranges (or without a selected
/// range) a new range holding only that option is added. `None`: nothing changes (table full).
pub fn toggle_choice(ranges: &[NamedRange], selected: Option<usize>, option: usize) -> Option<Vec<NamedRange>> {
    let o = u8::try_from(option).ok()?;
    let mut rows = ranges.to_vec();
    match selected.filter(|i| *i < rows.len()) {
        Some(i) => {
            if let Some(p) = rows[i].choices.iter().position(|c| *c == o) {
                rows[i].choices.remove(p);
            } else {
                for r in &mut rows {
                    r.choices.retain(|c| *c != o);
                }
                rows[i].choices.push(o);
                rows[i].choices.sort_unstable();
            }
        }
        None => {
            if rows.len() >= MAX_RANGES {
                return None;
            }
            for r in &mut rows {
                r.choices.retain(|c| *c != o);
            }
            rows.push(NamedRange { choices: vec![o], ..NamedRange::default() });
        }
    }
    Some(rows)
}

/// The table without range `i`.
pub fn delete_range(ranges: &[NamedRange], i: usize) -> Option<Vec<NamedRange>> {
    (i < ranges.len()).then(|| {
        let mut rows = ranges.to_vec();
        rows.remove(i);
        rows
    })
}

/// The table with range `i` renamed to `name` (trimmed).
pub fn rename_range(ranges: &[NamedRange], i: usize, name: &str) -> Option<Vec<NamedRange>> {
    let mut rows = ranges.to_vec();
    rows.get_mut(i)?.name = name.trim().to_owned();
    Some(rows)
}

// ------------------------------------------------------------------------------ filter mode session

/// Whether the Timeline is in filter mode, and for which node. The user's own chart options are never stored
/// here and never changed: filter mode only replaces them while it is active ([`effective`]), so leaving it (the
/// X on the chip, or selecting any other node) shows the user's axis, style and zoom exactly as they were.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    active: Option<NodeId>,
    /// The filter the user left with the X: it stays in the normal Timeline until another node is selected.
    dismissed: Option<NodeId>,
}

impl Session {
    /// The selection changed (or anything was refreshed): `filter` is the selected node when it is a Metadata
    /// Filter. Returns the node filter mode shows, if any.
    pub fn update(&mut self, filter: Option<NodeId>) -> Option<NodeId> {
        match filter {
            Some(n) if self.dismissed == Some(n) => self.active = None,
            Some(n) => {
                self.dismissed = None;
                self.active = Some(n);
            }
            None => {
                self.dismissed = None;
                self.active = None;
            }
        }
        self.active
    }

    /// The X on the chip: back to the normal Timeline for this node.
    pub fn leave(&mut self) {
        if let Some(n) = self.active.take() {
            self.dismissed = Some(n);
        }
    }

    pub fn active(&self) -> Option<NodeId> {
        self.active
    }
}

/// The view of the Stats panel that shows a filter key (#161): the capture time = the Timeline view (0), value
/// and option keys = the Scatter view (1, as a histogram: X = the key, Y = Images); keys edited in the Controls
/// only: none.
pub fn view_index(v: FilterView) -> Option<usize> {
    match v {
        FilterView::Axis(XAxis::Time) => Some(0),
        FilterView::Axis(_) | FilterView::Choices(_) => Some(1),
        FilterView::Controls => None,
    }
}

/// The options in effect while filter mode draws key view `view`: that view is shown (temporarily, if the user
/// has it off) with the filter's own axis, stacked bars, no breakdown and automatic bins; the other view keeps the
/// user's options. The user's options themselves are not touched.
pub fn effective(user: crate::ui_prefs::ViewOptions, view: FilterView) -> crate::ui_prefs::ViewOptions {
    use crate::timeline::{ScatterY, Style, ZAxis};
    use crate::ui_prefs::ViewOptions;
    match view {
        FilterView::Axis(XAxis::Time) => ViewOptions { timeline: true, tz: ZAxis::None, style: Style::Stacked, bin: 0, ..user },
        FilterView::Axis(x) => ViewOptions { scatter: true, x, y: ScatterY::Images, sz: ZAxis::None, ..user },
        FilterView::Choices(_) => ViewOptions { scatter: true, ..user },
        FilterView::Controls => user,
    }
}

/// The chip text: "Metadata Filter: ISO".
pub fn chip_text(m: Measure) -> String {
    format!("Metadata Filter: {}", m.label())
}

#[cfg(test)]
#[path = "timeline_filter_tests.rs"]
mod tests;

