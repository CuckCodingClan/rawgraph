//! Pure rules of the exposure graph (View > Exposure graph) and of the Timelapse editor: the series
//! of measured frames, the curves in EV relative to the first frame, the axes (EV, capture time or
//! frame number), the path text Slint draws, the hover / click hit test, keyframe stepping and the
//! automatic keyframe curve. No Slint types and no graph access, so everything is tested below.
//!
//! All y values are EV relative to the first frame that has a value ("how much brighter than the
//! first picture"): camera EV from EXIF on its own baseline, the measured luminances (before, after
//! the edits, deflicker target) on a shared one. The Holy Grail compensation is already relative.

use rawgraph_core::{ImageId, NodeId};
use rawgraph_engine::timelapse::TimelapseAnalysis;
use rawgraph_timelapse as tl;

/// One curve of the graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
    CameraEv,
    Before,
    After,
    Target,
    HolyGrail,
}

impl Curve {
    pub const ALL: [Curve; 5] = [Curve::CameraEv, Curve::Before, Curve::After, Curve::Target, Curve::HolyGrail];

    pub fn index(self) -> usize {
        Curve::ALL.iter().position(|c| *c == self).unwrap_or(0)
    }

    /// Legend text. `lean`: only one luminance was measured (no Timelapse node), so "after" is just "brightness".
    pub fn label(self, lean: bool) -> &'static str {
        match self {
            Curve::CameraEv => "Camera EV (EXIF)",
            Curve::Before => "Brightness before edits",
            Curve::After if lean => "Measured brightness",
            Curve::After => "Brightness after edits",
            Curve::Target => "Deflicker target",
            Curve::HolyGrail => "Holy Grail compensation",
        }
    }

    pub fn rgb(self) -> [u8; 3] {
        match self {
            Curve::CameraEv => [0xe0, 0xb0, 0x40],
            Curve::Before => [0x5a, 0xa0, 0xff],
            Curve::After => [0x5f, 0xd3, 0x8a],
            Curve::Target => [0xf0, 0xf0, 0xf0],
            Curve::HolyGrail => [0xe0, 0x70, 0xd0],
        }
    }
}

/// One measured frame of the graph.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub image: ImageId,
    pub time_ms: Option<i64>,
    pub camera_ev: Option<f32>,
    pub before: Option<f32>,
    pub after: Option<f32>,
    pub target: Option<f32>,
    pub holy_grail: Option<f32>,
    pub keyframe: bool,
    pub suggested: bool,
    /// Camera EV jump to this frame.
    pub jump: Option<f32>,
}

/// A hole between frame `after` and the next one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GapMark {
    pub after: usize,
    pub missing: usize,
}

/// What a lean measurement (a gallery selection without a Timelapse node) delivers per image.
#[derive(Clone, Debug, PartialEq)]
pub struct Measured {
    pub image: ImageId,
    pub time_ms: Option<i64>,
    pub camera_ev: Option<f32>,
    pub luma: Option<f32>,
}

/// The data behind the graph, frames in sequence order.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Series {
    pub frames: Vec<Frame>,
    /// File names, parallel to `frames`.
    pub names: Vec<String>,
    pub gaps: Vec<GapMark>,
    pub interval_ms: Option<f64>,
    /// Largest deviation from the deflicker target in EV (Timelapse analysis only).
    pub residual: Option<f32>,
    /// The Timelapse node of a full analysis; `None` for a lean measurement.
    pub node: Option<NodeId>,
}

impl Series {
    pub fn from_analysis(a: &TimelapseAnalysis) -> Series {
        let frames: Vec<Frame> = a
            .frames
            .iter()
            .map(|f| Frame {
                image: f.image,
                time_ms: f.time_ms,
                camera_ev: f.camera_ev,
                before: f.luma_before,
                after: f.luma_after,
                target: f.deflicker_target,
                holy_grail: f.camera_ev.map(|_| f.holy_grail_ev),
                keyframe: f.is_keyframe,
                suggested: f.suggested_keyframe,
                jump: f.ev_jump,
            })
            .collect();
        Series {
            gaps: a.gaps.iter().map(|g| GapMark { after: g.after, missing: g.missing }).collect(),
            interval_ms: a.interval_ms,
            residual: a.deflicker_residual,
            node: Some(a.node),
            names: vec![String::new(); frames.len()],
            frames,
        }
    }

    /// A lean measurement: capture time order (untimed last), EV jumps and gaps from the capture data.
    pub fn from_measurements(mut items: Vec<Measured>) -> Series {
        items.sort_by_key(|m| (m.time_ms.is_none(), m.time_ms.unwrap_or(0), m.image.0));
        let evs: Vec<Option<f32>> = items.iter().map(|m| m.camera_ev).collect();
        let jumps = tl::ev_jumps(&evs, tl::JUMP_MIN_EV);
        let seq = tl::Sequence::new(items.iter().map(|m| tl::Frame { id: m.image.0, time_ms: m.time_ms }).collect());
        let frames: Vec<Frame> = items
            .iter()
            .enumerate()
            .map(|(i, m)| Frame {
                image: m.image,
                time_ms: m.time_ms,
                camera_ev: m.camera_ev,
                before: None,
                after: m.luma,
                target: None,
                holy_grail: None,
                keyframe: false,
                suggested: false,
                jump: jumps.iter().find(|j| j.index == i).map(|j| j.delta),
            })
            .collect();
        Series {
            gaps: seq.gaps(1.5).iter().map(|g| GapMark { after: g.after, missing: g.missing }).collect(),
            interval_ms: seq.interval_ms(),
            residual: None,
            node: None,
            names: vec![String::new(); frames.len()],
            frames,
        }
    }

    /// True for a lean measurement (one luminance, no Timelapse node).
    pub fn lean(&self) -> bool {
        self.node.is_none()
    }

    fn first<F: Fn(&Frame) -> Option<f32>>(&self, f: F) -> Option<f32> {
        self.frames.iter().filter_map(f).find(|v| v.is_finite())
    }

    /// Baselines (luminance, camera EV) the curves are shown relative to. One scan of the frames:
    /// callers that read many values take it once and use [`Series::value_with`].
    pub fn bases(&self) -> (f32, f32) {
        let luma = self.first(|f| f.before).or_else(|| self.first(|f| f.after)).unwrap_or(0.0);
        (luma, self.first(|f| f.camera_ev).unwrap_or(0.0))
    }

    /// The value of `curve` at frame `i` in EV relative to the first frame; `None` when not measured.
    #[cfg(test)]
    pub fn value(&self, curve: Curve, i: usize) -> Option<f32> {
        self.value_with(self.bases(), curve, i)
    }

    /// [`Series::value`] with the baselines of [`Series::bases`] already at hand (O(1) per call).
    pub fn value_with(&self, bases: (f32, f32), curve: Curve, i: usize) -> Option<f32> {
        let f = self.frames.get(i)?;
        let (luma, ev) = bases;
        let v = match curve {
            Curve::CameraEv => f.camera_ev? - ev,
            Curve::Before => f.before? - luma,
            Curve::After => f.after? - luma,
            Curve::Target => f.target? - luma,
            Curve::HolyGrail => f.holy_grail?,
        };
        v.is_finite().then_some(v)
    }

    /// Whether the curve has any value at all (a hidden legend entry otherwise).
    pub fn available(&self, curve: Curve) -> bool {
        let bases = self.bases();
        (0..self.frames.len()).any(|i| self.value_with(bases, curve, i).is_some())
    }

    /// Where a keyframe marker sits vertically: the brightness of the frame, else its camera EV.
    fn marker_value(&self, bases: (f32, f32), i: usize) -> Option<f32> {
        self.value_with(bases, Curve::Before, i).or_else(|| self.value_with(bases, Curve::After, i)).or_else(|| self.value_with(bases, Curve::CameraEv, i))
    }

    /// Updates the keyframe flags after an edit of the node (no new measurement needed).
    pub fn set_keyframes(&mut self, keys: &[ImageId]) {
        for f in &mut self.frames {
            f.keyframe = keys.contains(&f.image);
        }
    }

    /// The curve the automatic keyframes follow: the brightness before the edits plus the Holy Grail
    /// compensation, unknown frames holding the last value. The engine builds the same curve inside
    /// `analyze_timelapse` for its own suggestion but does not expose it, so the rule is repeated here
    /// (the graph recomputes suggestions for another tolerance or count without a new measurement);
    /// keep both in step.
    pub fn keyframe_curve(&self) -> Vec<f32> {
        let mut last = 0.0;
        self.frames
            .iter()
            .map(|f| {
                if let Some(v) = f.before.filter(|v| v.is_finite()) {
                    last = v + f.holy_grail.unwrap_or(0.0);
                }
                last
            })
            .collect()
    }

    /// Suggested keyframes for a tolerance in EV.
    pub fn suggest_by_tolerance(&self, tolerance_ev: f32) -> Vec<ImageId> {
        tl::auto_keyframes_tolerance(&self.keyframe_curve(), tolerance_ev).into_iter().filter_map(|i| self.frames.get(i)).map(|f| f.image).collect()
    }

    /// About `count` suggested keyframes.
    pub fn suggest_by_count(&self, count: usize) -> Vec<ImageId> {
        tl::auto_keyframes_count(&self.keyframe_curve(), count).into_iter().filter_map(|i| self.frames.get(i)).map(|f| f.image).collect()
    }
}

/// The curves the user switched on and the x axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub visible: [bool; 5],
    pub by_time: bool,
}

impl Default for View {
    fn default() -> Self {
        View { visible: [true; 5], by_time: true }
    }
}

impl View {
    pub fn on(&self, c: Curve) -> bool {
        self.visible[c.index()]
    }

    pub fn toggle(&mut self, c: Curve) {
        self.visible[c.index()] = !self.visible[c.index()];
    }
}

// ------------------------------------------------------------------ axes

/// The step (1, 2 or 5 times a power of ten) that gives about `target` ticks over `span`.
pub fn nice_step(span: f32, target: usize) -> f32 {
    if !span.is_finite() || span <= 0.0 {
        return 1.0;
    }
    let raw = span / target.max(1) as f32;
    let mag = 10f32.powf(raw.log10().floor());
    let n = raw / mag;
    let m = if n <= 1.0 { 1.0 } else if n <= 2.0 { 2.0 } else if n <= 5.0 { 5.0 } else { 10.0 };
    m * mag
}

/// The EV range shown: the data of the visible curves with a margin, at least 1 EV tall, with a
/// zero line in view when the data is near it.
pub fn y_range(values: &[f32]) -> (f32, f32) {
    let finite: Vec<f32> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.is_empty() {
        return (-1.0, 1.0);
    }
    let lo = finite.iter().copied().fold(f32::INFINITY, f32::min);
    let hi = finite.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let span = (hi - lo).max(0.0);
    let pad = (span * 0.08).max(0.05);
    let (mut lo, mut hi) = (lo - pad, hi + pad);
    if hi - lo < 1.0 {
        let mid = (hi + lo) / 2.0;
        lo = mid - 0.5;
        hi = mid + 0.5;
    }
    (lo, hi)
}

/// Ticks of an EV axis between `lo` and `hi`: (value, label).
pub fn y_ticks(lo: f32, hi: f32) -> Vec<(f32, String)> {
    let step = nice_step(hi - lo, 5);
    let decimals = if step >= 1.0 { 0 } else if step >= 0.1 { 1 } else { 2 };
    let mut out = Vec::new();
    let mut k = (lo / step).ceil();
    while k * step <= hi + step * 1e-4 && out.len() < 40 {
        let v = k * step;
        let text = if v.abs() < step * 1e-3 { "0".to_owned() } else { format!("{v:+.decimals$}") };
        out.push((v, text));
        k += 1.0;
    }
    out
}

/// Clock text of a capture time (Unix ms of the camera clock): "14:05" / "14:05:30", with the date
/// ("07.12. 14:05") when `with_date`.
pub fn clock(ms: i64, with_seconds: bool, with_date: bool) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let time = if with_seconds { format!("{h:02}:{m:02}:{s:02}") } else { format!("{h:02}:{m:02}") };
    if !with_date {
        return time;
    }
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{day:02}.{month:02}. {time}")
}

/// Frame positions along the x axis as fractions 0..1: by capture time when every frame has one
/// (and the times differ), else by index.
pub fn x_fractions(frames: &[Frame], by_time: bool) -> Vec<f32> {
    let n = frames.len();
    let by_index = || -> Vec<f32> { (0..n).map(|i| if n <= 1 { 0.5 } else { i as f32 / (n - 1) as f32 }).collect() };
    if !by_time || n < 2 || frames.iter().any(|f| f.time_ms.is_none()) {
        return by_index();
    }
    let t0 = frames[0].time_ms.unwrap_or(0);
    let t1 = frames[n - 1].time_ms.unwrap_or(0);
    if t1 <= t0 {
        return by_index();
    }
    frames.iter().map(|f| ((f.time_ms.unwrap_or(t0) - t0) as f64 / (t1 - t0) as f64) as f32).collect()
}

/// Whether the series can be drawn on a time axis.
pub fn has_time_axis(frames: &[Frame]) -> bool {
    frames.len() >= 2 && frames.iter().all(|f| f.time_ms.is_some()) && frames.first().map(|f| f.time_ms) != frames.last().map(|f| f.time_ms)
}

const TIME_STEPS_S: [i64; 14] = [1, 5, 10, 30, 60, 300, 600, 1800, 3600, 7200, 21_600, 43_200, 86_400, 172_800];

/// Ticks of the x axis as (fraction 0..1, label).
pub fn x_ticks(series: &Series, view: &View) -> Vec<(f32, String)> {
    let frames = &series.frames;
    let n = frames.len();
    if n == 0 {
        return Vec::new();
    }
    let time = view.by_time && has_time_axis(frames);
    if !time {
        let step = nice_step(n.saturating_sub(1).max(1) as f32, 6).max(1.0) as usize;
        let xs = x_fractions(frames, false);
        return (0..n).filter(|i| i % step == 0).map(|i| (xs[i], format!("{}", i + 1))).collect();
    }
    let t0 = frames[0].time_ms.unwrap_or(0);
    let t1 = frames[n - 1].time_ms.unwrap_or(0);
    let span_s = ((t1 - t0) / 1000).max(1);
    let step_s = TIME_STEPS_S.iter().copied().find(|s| span_s / s <= 7).unwrap_or(172_800);
    let (with_seconds, with_date) = (step_s < 60, span_s >= 86_400);
    let first = (t0 / 1000).div_euclid(step_s) * step_s;
    let mut out = Vec::new();
    let mut t = first;
    while t * 1000 <= t1 && out.len() < 40 {
        if t * 1000 >= t0 {
            out.push((((t * 1000 - t0) as f64 / (t1 - t0) as f64) as f32, clock(t * 1000, with_seconds, with_date)));
        }
        t += step_s;
    }
    out
}

// ------------------------------------------------------------------ geometry

/// Everything Slint draws, for a plot of `w` x `h` px.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Geometry {
    /// X of every frame in px.
    pub xs: Vec<f32>,
    /// Path text per curve ([`Curve::ALL`] order); empty for a hidden or unavailable curve.
    pub curves: [String; 5],
    pub keys: String,
    pub suggested: String,
    pub jumps: String,
    /// Gap bands: (x, width) in px.
    pub gaps: Vec<(f32, f32)>,
    pub y_ticks: Vec<(f32, String)>,
    pub x_ticks: Vec<(f32, String)>,
    pub lo: f32,
    pub hi: f32,
}

fn diamond(x: f32, y: f32, r: f32) -> String {
    format!("M {:.1} {:.1} L {:.1} {:.1} L {:.1} {:.1} L {:.1} {:.1} Z ", x, y - r, x + r, y, x, y + r, x - r, y)
}

/// Lays the series out in a plot of `w` x `h` px.
pub fn layout(series: &Series, view: &View, w: f32, h: f32) -> Geometry {
    let frames = &series.frames;
    let n = frames.len();
    let (w, h) = (w.max(1.0), h.max(1.0));
    let fr = x_fractions(frames, view.by_time);
    let xs: Vec<f32> = fr.iter().map(|f| f * w).collect();
    // The baselines are scanned once for the whole layout (value() per point would be O(n^2)).
    let bases = series.bases();
    let shown: Vec<Curve> = Curve::ALL.into_iter().filter(|c| view.on(*c) && (0..n).any(|i| series.value_with(bases, *c, i).is_some())).collect();
    let values: Vec<f32> = shown.iter().flat_map(|c| (0..n).filter_map(move |i| series.value_with(bases, *c, i))).collect();
    let (lo, hi) = y_range(&values);
    let y_of = |v: f32| ((hi - v) / (hi - lo) * h).clamp(0.0, h);
    let mut g = Geometry { lo, hi, ..Geometry::default() };
    for c in &shown {
        let mut s = String::new();
        let mut pen_down = false;
        for (i, x) in xs.iter().enumerate() {
            match series.value_with(bases, *c, i) {
                Some(v) => {
                    s.push_str(&format!("{} {:.1} {:.1} ", if pen_down { "L" } else { "M" }, x, y_of(v)));
                    pen_down = true;
                }
                None => pen_down = false,
            }
        }
        g.curves[c.index()] = s.trim_end().to_owned();
    }
    for i in 0..n {
        let Some(v) = series.marker_value(bases, i) else { continue };
        let y = y_of(v);
        if frames[i].keyframe {
            g.keys.push_str(&diamond(xs[i], y, 6.0));
        }
        if frames[i].suggested {
            g.suggested.push_str(&diamond(xs[i], y, 9.0));
        }
    }
    for (i, f) in frames.iter().enumerate() {
        if f.jump.is_some() {
            g.jumps.push_str(&format!("M {:.1} 0 L {:.1} {:.1} ", xs[i], xs[i], h));
        }
    }
    g.jumps = g.jumps.trim_end().to_owned();
    g.keys = g.keys.trim_end().to_owned();
    g.suggested = g.suggested.trim_end().to_owned();
    for m in &series.gaps {
        if let (Some(a), Some(b)) = (xs.get(m.after), xs.get(m.after + 1)) {
            g.gaps.push((*a, (b - a).max(2.0)));
        }
    }
    g.y_ticks = y_ticks(lo, hi).into_iter().map(|(v, t)| (y_of(v), t)).collect();
    g.x_ticks = x_ticks(series, view).into_iter().map(|(f, t)| (f * w, t)).collect();
    g.xs = xs;
    g
}

/// The frame nearest to pointer x `x` (px in the plot); `None` without frames.
pub fn nearest(xs: &[f32], x: f32) -> Option<usize> {
    if xs.is_empty() {
        return None;
    }
    let after = xs.partition_point(|v| *v < x);
    let candidates = [after.checked_sub(1), (after < xs.len()).then_some(after)];
    candidates.into_iter().flatten().min_by(|a, b| (xs[*a] - x).abs().total_cmp(&(xs[*b] - x).abs()))
}

fn ev_text(v: f32) -> String {
    format!("{v:+.2} EV")
}

/// The hover tooltip of frame `i`: number, file, time, and one line per visible curve.
pub fn hover_text(series: &Series, view: &View, i: usize) -> String {
    let Some(f) = series.frames.get(i) else { return String::new() };
    let name = series.names.get(i).map(String::as_str).unwrap_or("");
    let mut lines = vec![format!("#{}  {}", i + 1, name)];
    if let Some(t) = f.time_ms {
        let all_dates = series.frames.first().and_then(|a| a.time_ms).zip(series.frames.last().and_then(|b| b.time_ms)).is_some_and(|(a, b)| b - a >= 86_400_000);
        lines.push(clock(t, true, all_dates));
    }
    let bases = series.bases();
    for c in Curve::ALL {
        if view.on(c) {
            if let Some(v) = series.value_with(bases, c, i) {
                lines.push(format!("{}: {}", c.label(series.lean()), ev_text(v)));
            }
        }
    }
    if f.keyframe {
        lines.push("Keyframe".to_owned());
    }
    if f.suggested {
        lines.push("Suggested keyframe".to_owned());
    }
    if let Some(j) = f.jump {
        lines.push(format!("Exposure jump {} from the previous frame", ev_text(j)));
    }
    lines.join("\n")
}

/// The one-line summary under the graph: frames, interval, gaps, jumps, residual.
pub fn summary(series: &Series) -> String {
    let n = series.frames.len();
    let mut parts = vec![format!("{n} frame{}", if n == 1 { "" } else { "s" })];
    if let Some(i) = series.interval_ms {
        parts.push(format!("interval {}", interval_text(i)));
    }
    let keys = series.frames.iter().filter(|f| f.keyframe).count();
    if !series.lean() {
        parts.push(format!("{keys} keyframe{}", if keys == 1 { "" } else { "s" }));
    }
    if !series.gaps.is_empty() {
        let missing: usize = series.gaps.iter().map(|g| g.missing).sum();
        parts.push(format!("{} gap{} (about {missing} missing)", series.gaps.len(), if series.gaps.len() == 1 { "" } else { "s" }));
    }
    let jumps = series.frames.iter().filter(|f| f.jump.is_some()).count();
    if jumps > 0 {
        parts.push(format!("{jumps} exposure jump{}", if jumps == 1 { "" } else { "s" }));
    }
    if let Some(r) = series.residual {
        parts.push(format!("deflicker residual {r:.3} EV"));
    }
    parts.join(" \u{b7} ")
}

/// "2 s", "1.5 s", "2 min".
pub fn interval_text(ms: f64) -> String {
    let s = ms / 1000.0;
    if s < 100.0 {
        let t = format!("{s:.1}");
        format!("{} s", t.trim_end_matches('0').trim_end_matches('.'))
    } else {
        format!("{:.0} min", s / 60.0)
    }
}

// ------------------------------------------------------------------ keyframes

/// The keyframe after (`dir > 0`) or before (`dir < 0`) `current` in the sequence `order`; `None` at
/// the end. `current` may itself be anywhere in the sequence.
pub fn step_keyframe(order: &[ImageId], keys: &[ImageId], current: ImageId, dir: i32) -> Option<ImageId> {
    let at = order.iter().position(|i| *i == current)?;
    let positions: Vec<usize> = order.iter().enumerate().filter(|(_, i)| keys.contains(i)).map(|(p, _)| p).collect();
    let target = if dir > 0 { positions.iter().copied().find(|p| *p > at) } else { positions.iter().rev().copied().find(|p| *p < at) };
    target.map(|p| order[p])
}

/// `keys` with `image` added (`on`) or removed; unchanged (`None`) when nothing would change.
pub fn with_keyframe(keys: &[ImageId], image: ImageId, on: bool) -> Option<Vec<ImageId>> {
    let has = keys.contains(&image);
    match (on, has) {
        (true, false) => {
            let mut v = keys.to_vec();
            v.push(image);
            Some(v)
        }
        (false, true) => Some(keys.iter().copied().filter(|k| *k != image).collect()),
        _ => None,
    }
}

/// Keyframes in sequence order (those not in the sequence last), for the list in the editor.
pub fn keys_in_order(order: &[ImageId], keys: &[ImageId]) -> Vec<ImageId> {
    let mut v: Vec<ImageId> = keys.to_vec();
    v.sort_by_key(|k| order.iter().position(|o| o == k).unwrap_or(usize::MAX));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(i: u64, t: Option<i64>) -> Frame {
        Frame { image: ImageId(i), time_ms: t, camera_ev: None, before: None, after: None, target: None, holy_grail: None, keyframe: false, suggested: false, jump: None }
    }

    fn series(n: usize) -> Series {
        let frames: Vec<Frame> = (0..n)
            .map(|i| Frame {
                camera_ev: Some(10.0 + i as f32 * 0.5),
                before: Some(-3.0 + i as f32 * 0.5),
                after: Some(-3.0 + i as f32 * 0.25),
                target: Some(-3.0 + i as f32 * 0.25),
                holy_grail: Some(-(i as f32) * 0.5),
                ..frame(i as u64 + 1, Some(1_000_000 + i as i64 * 2000))
            })
            .collect();
        Series { names: (0..n).map(|i| format!("IMG_{i:04}.CR3")).collect(), frames, ..Series::default() }
    }

    #[test]
    fn values_are_relative_to_the_first_frame() {
        let s = series(4);
        assert_eq!(s.value(Curve::CameraEv, 0), Some(0.0));
        assert_eq!(s.value(Curve::CameraEv, 2), Some(1.0));
        assert_eq!(s.value(Curve::Before, 3), Some(1.5));
        // "after" shares the baseline of "before": the first frame is only 0 when nothing was edited.
        assert_eq!(s.value(Curve::After, 3), Some(0.75));
        assert_eq!(s.value(Curve::HolyGrail, 2), Some(-1.0), "the compensation is already relative");
        assert_eq!(s.value(Curve::Before, 9), None);
    }

    #[test]
    fn baselines_are_taken_once_and_give_the_same_values() {
        let mut s = series(6);
        s.frames[0].before = None; // the baseline moves to the first measured frame
        let bases = s.bases();
        assert_eq!(bases, (-2.5, 10.0));
        for c in Curve::ALL {
            for i in 0..6 {
                assert_eq!(s.value_with(bases, c, i), s.value(c, i), "{c:?} {i}");
            }
        }
        // A big sequence lays out with one baseline scan per curve set, not one per point.
        let big = series(5000);
        let g = layout(&big, &View::default(), 800.0, 200.0);
        assert_eq!(g.xs.len(), 5000);
        assert!(g.curves[Curve::Before.index()].matches('L').count() == 4999);
        // The hover text reads the same numbers as the curves.
        assert!(hover_text(&big, &View::default(), 4000).contains("Camera EV (EXIF): +2000.00 EV"));
    }

    #[test]
    fn unmeasured_curves_are_unavailable_and_nan_is_ignored() {
        let mut s = series(3);
        s.frames[1].before = Some(f32::NAN);
        assert_eq!(s.value(Curve::Before, 1), None);
        assert!(s.available(Curve::Before));
        for f in &mut s.frames {
            f.target = None;
        }
        assert!(!s.available(Curve::Target));
        let lean = Series::from_measurements(vec![Measured { image: ImageId(1), time_ms: Some(0), camera_ev: Some(8.0), luma: Some(-2.0) }]);
        assert!(lean.lean() && lean.available(Curve::After) && !lean.available(Curve::Before) && !lean.available(Curve::HolyGrail));
    }

    #[test]
    fn a_lean_measurement_sorts_by_time_and_finds_jumps_and_gaps() {
        let m = |id: u64, t: Option<i64>, ev: f32| Measured { image: ImageId(id), time_ms: t, camera_ev: Some(ev), luma: Some(0.0) };
        let s = Series::from_measurements(vec![m(3, Some(6000), 10.0), m(1, Some(0), 10.0), m(9, None, 10.0), m(2, Some(2000), 10.0), m(4, Some(20_000), 11.0)]);
        let order: Vec<u64> = s.frames.iter().map(|f| f.image.0).collect();
        assert_eq!(order, vec![1, 2, 3, 4, 9], "untimed last");
        assert_eq!(s.frames[3].jump, Some(1.0), "the EV rises by 1 at frame 4");
        assert_eq!(s.gaps.len(), 1);
        assert_eq!(s.gaps[0].after, 2, "the hole lies between frames 3 and 4");
        assert!(s.interval_ms.is_some());
    }

    #[test]
    fn the_x_axis_follows_time_and_falls_back_to_the_index() {
        let f = vec![frame(1, Some(0)), frame(2, Some(1000)), frame(3, Some(4000))];
        assert_eq!(x_fractions(&f, true), vec![0.0, 0.25, 1.0]);
        assert_eq!(x_fractions(&f, false), vec![0.0, 0.5, 1.0]);
        let mut missing = f.clone();
        missing[1].time_ms = None;
        assert_eq!(x_fractions(&missing, true), vec![0.0, 0.5, 1.0], "one unknown time: by index");
        assert!(!has_time_axis(&missing));
        let same = vec![frame(1, Some(5)), frame(2, Some(5))];
        assert_eq!(x_fractions(&same, true), vec![0.0, 1.0], "identical times: by index");
        assert_eq!(x_fractions(&[frame(1, None)], true), vec![0.5], "a single frame sits in the middle");
        assert!(x_fractions(&[], true).is_empty());
    }

    #[test]
    fn nice_steps_are_one_two_five() {
        assert_eq!(nice_step(10.0, 5), 2.0);
        assert_eq!(nice_step(1.0, 5), 0.2);
        assert_eq!(nice_step(5.0, 5), 1.0);
        assert_eq!(nice_step(6.0, 5), 2.0, "1.2 rounds up to the next step");
        assert_eq!(nice_step(25.0, 5), 5.0);
        assert_eq!(nice_step(0.0, 5), 1.0);
        assert_eq!(nice_step(f32::NAN, 5), 1.0);
    }

    #[test]
    fn the_y_range_has_margin_and_a_minimum_height() {
        let (lo, hi) = y_range(&[0.0, 2.0]);
        assert!(lo < 0.0 && hi > 2.0 && (hi - lo) > 2.0);
        let (lo, hi) = y_range(&[0.5, 0.5]);
        assert!((hi - lo - 1.0).abs() < 1e-5 && lo < 0.5 && hi > 0.5, "a flat curve still gets 1 EV of room");
        assert_eq!(y_range(&[]), (-1.0, 1.0));
        assert_eq!(y_range(&[f32::NAN]), (-1.0, 1.0));
    }

    #[test]
    fn y_ticks_are_round_numbers_with_a_plain_zero() {
        let t = y_ticks(-1.1, 2.1);
        let labels: Vec<&str> = t.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(labels, vec!["-1", "0", "+1", "+2"]);
        assert!(t.iter().all(|(v, _)| *v >= -1.1 && *v <= 2.1));
        let fine = y_ticks(0.0, 0.5);
        assert!(fine.iter().any(|(_, l)| l == "+0.1" || l == "+0.2"), "{fine:?}");
    }

    #[test]
    fn clock_text_and_dates() {
        // 2024-03-05 14:30:15 UTC
        let ms = 1_709_649_015_000;
        assert_eq!(clock(ms, false, false), "14:30");
        assert_eq!(clock(ms, true, false), "14:30:15");
        assert_eq!(clock(ms, false, true), "05.03. 14:30");
        assert_eq!(clock(0, true, true), "01.01. 00:00:00");
        assert_eq!(clock(-1000, true, false), "23:59:59", "before the epoch still works");
    }

    #[test]
    fn time_ticks_pick_a_readable_step() {
        let mut s = series(31);
        for (i, f) in s.frames.iter_mut().enumerate() {
            f.time_ms = Some(36_000_000 + i as i64 * 60_000); // 10:00 .. 10:30
        }
        let t = x_ticks(&s, &View::default());
        assert!(t.len() >= 3 && t.len() <= 8, "{t:?}");
        assert!(t.iter().all(|(f, _)| (0.0..=1.0).contains(f)));
        assert_eq!(t[0].1, "10:00");
        // By index: frame numbers.
        let idx = x_ticks(&s, &View { by_time: false, ..View::default() });
        assert_eq!(idx[0].1, "1");
        assert!(idx.len() <= 8);
        assert!(x_ticks(&Series::default(), &View::default()).is_empty());
    }

    #[test]
    fn layout_draws_each_visible_curve_and_breaks_the_line_at_unmeasured_frames() {
        let mut s = series(5);
        s.frames[2].before = None;
        let g = layout(&s, &View::default(), 400.0, 200.0);
        assert_eq!(g.xs.len(), 5);
        assert_eq!(g.xs[0], 0.0);
        assert_eq!(g.xs[4], 400.0);
        let before = &g.curves[Curve::Before.index()];
        assert_eq!(before.matches('M').count(), 2, "the pen lifts at the missing frame: {before}");
        assert!(g.curves[Curve::CameraEv.index()].starts_with("M 0.0"));
        // A hidden curve produces no path.
        let mut v = View::default();
        v.toggle(Curve::Target);
        let g = layout(&s, &v, 400.0, 200.0);
        assert!(g.curves[Curve::Target.index()].is_empty());
        assert!(!g.y_ticks.is_empty() && !g.x_ticks.is_empty());
        assert!(g.y_ticks.iter().all(|(y, _)| (0.0..=200.0).contains(y)));
    }

    #[test]
    fn higher_values_are_drawn_higher() {
        let s = series(3);
        let g = layout(&s, &View::default(), 100.0, 100.0);
        let ys: Vec<f32> = g.curves[Curve::Before.index()].split_whitespace().filter_map(|t| t.parse::<f32>().ok()).collect::<Vec<_>>().chunks(2).map(|c| c[1]).collect();
        assert!(ys[0] > ys[1] && ys[1] > ys[2], "brighter = smaller y: {ys:?}");
    }

    #[test]
    fn markers_gaps_and_jumps_are_laid_out() {
        let mut s = series(6);
        s.frames[1].keyframe = true;
        s.frames[4].suggested = true;
        s.frames[3].jump = Some(0.7);
        s.gaps.push(GapMark { after: 2, missing: 2 });
        let g = layout(&s, &View::default(), 500.0, 100.0);
        assert_eq!(g.keys.matches('Z').count(), 1);
        assert_eq!(g.suggested.matches('Z').count(), 1);
        assert_eq!(g.jumps.matches('M').count(), 1);
        assert_eq!(g.gaps.len(), 1);
        assert!((g.gaps[0].0 - g.xs[2]).abs() < 1e-3 && (g.gaps[0].1 - (g.xs[3] - g.xs[2])).abs() < 1e-3);
        // A gap that points past the end is ignored.
        s.gaps.push(GapMark { after: 99, missing: 1 });
        assert_eq!(layout(&s, &View::default(), 500.0, 100.0).gaps.len(), 1);
    }

    #[test]
    fn an_empty_series_lays_out_without_panicking() {
        let g = layout(&Series::default(), &View::default(), 300.0, 100.0);
        assert!(g.xs.is_empty() && g.curves.iter().all(String::is_empty));
        assert_eq!((g.lo, g.hi), (-1.0, 1.0));
        let g = layout(&series(3), &View::default(), 0.0, 0.0);
        assert_eq!(g.xs.len(), 3, "a zero-sized plot is clamped, not divided by");
    }

    #[test]
    fn hover_finds_the_nearest_frame() {
        let xs = [0.0, 10.0, 40.0, 100.0];
        assert_eq!(nearest(&xs, -50.0), Some(0));
        assert_eq!(nearest(&xs, 4.0), Some(0));
        assert_eq!(nearest(&xs, 6.0), Some(1));
        assert_eq!(nearest(&xs, 24.0), Some(1));
        assert_eq!(nearest(&xs, 26.0), Some(2));
        assert_eq!(nearest(&xs, 70.0), Some(2));
        assert_eq!(nearest(&xs, 71.0), Some(3));
        assert_eq!(nearest(&xs, 1e9), Some(3));
        assert_eq!(nearest(&[], 5.0), None);
        assert_eq!(nearest(&[7.0], 100.0), Some(0));
    }

    #[test]
    fn hover_text_names_the_file_and_the_visible_curves() {
        let mut s = series(4);
        s.frames[2].keyframe = true;
        s.frames[2].jump = Some(0.5);
        let mut v = View::default();
        let t = hover_text(&s, &v, 2);
        assert!(t.starts_with("#3  IMG_0002.CR3"), "{t}");
        assert!(t.contains("Camera EV (EXIF): +1.00 EV") && t.contains("Keyframe") && t.contains("Exposure jump +0.50 EV"), "{t}");
        v.toggle(Curve::CameraEv);
        assert!(!hover_text(&s, &v, 2).contains("Camera EV"));
        assert_eq!(hover_text(&s, &v, 99), "");
    }

    #[test]
    fn the_summary_lists_what_matters() {
        let mut s = series(10);
        s.node = Some(NodeId(3));
        s.interval_ms = Some(2000.0);
        s.frames[0].keyframe = true;
        s.frames[9].keyframe = true;
        s.frames[4].jump = Some(1.0);
        s.gaps.push(GapMark { after: 1, missing: 3 });
        s.residual = Some(0.0312);
        let t = summary(&s);
        assert_eq!(t, "10 frames \u{b7} interval 2 s \u{b7} 2 keyframes \u{b7} 1 gap (about 3 missing) \u{b7} 1 exposure jump \u{b7} deflicker residual 0.031 EV");
        assert_eq!(interval_text(1500.0), "1.5 s");
        assert_eq!(interval_text(300_000.0), "5 min");
    }

    #[test]
    fn keyframe_stepping_follows_the_sequence_not_the_list() {
        let order: Vec<ImageId> = (1..=6).map(ImageId).collect();
        let keys = vec![ImageId(5), ImageId(2)];
        assert_eq!(step_keyframe(&order, &keys, ImageId(1), 1), Some(ImageId(2)));
        assert_eq!(step_keyframe(&order, &keys, ImageId(2), 1), Some(ImageId(5)));
        assert_eq!(step_keyframe(&order, &keys, ImageId(3), -1), Some(ImageId(2)));
        assert_eq!(step_keyframe(&order, &keys, ImageId(5), 1), None, "no keyframe after the last one");
        assert_eq!(step_keyframe(&order, &keys, ImageId(2), -1), None);
        assert_eq!(step_keyframe(&order, &keys, ImageId(77), 1), None, "an image outside the sequence");
        assert_eq!(step_keyframe(&order, &[], ImageId(3), 1), None);
    }

    #[test]
    fn setting_and_removing_a_keyframe_changes_only_when_needed() {
        let keys = vec![ImageId(2)];
        assert_eq!(with_keyframe(&keys, ImageId(2), true), None);
        assert_eq!(with_keyframe(&keys, ImageId(3), false), None);
        assert_eq!(with_keyframe(&keys, ImageId(3), true), Some(vec![ImageId(2), ImageId(3)]));
        assert_eq!(with_keyframe(&keys, ImageId(2), false), Some(vec![]));
        let order: Vec<ImageId> = (1..=5).map(ImageId).collect();
        assert_eq!(keys_in_order(&order, &[ImageId(4), ImageId(1), ImageId(99)]), vec![ImageId(1), ImageId(4), ImageId(99)]);
    }

    #[test]
    fn automatic_keyframes_follow_the_curve_and_can_be_counted() {
        // A ramp with one kink: three keyframes carry it exactly.
        let frames: Vec<Frame> = (0..11).map(|i| Frame { before: Some(if i <= 5 { i as f32 } else { 5.0 }), ..frame(i + 1, Some(i as i64 * 1000)) }).collect();
        let s = Series { frames, ..Series::default() };
        let by_tol = s.suggest_by_tolerance(0.05);
        assert_eq!(by_tol, vec![ImageId(1), ImageId(6), ImageId(11)]);
        assert_eq!(s.suggest_by_count(2), vec![ImageId(1), ImageId(11)]);
        assert_eq!(s.suggest_by_count(3), by_tol);
        assert!(s.suggest_by_count(50).len() <= 3, "never more than the curve needs");
        assert!(Series::default().suggest_by_tolerance(0.1).is_empty());
    }

    #[test]
    fn the_keyframe_curve_adds_the_compensation_and_holds_over_unknown_frames() {
        let mut s = series(3);
        s.frames[1].before = None;
        let c = s.keyframe_curve();
        assert_eq!(c[0], -3.0 + 0.0);
        assert_eq!(c[1], c[0], "unmeasured frame holds the last value");
        assert_eq!(c[2], -3.0 + 1.0 - 1.0);
    }

    #[test]
    fn keyframe_flags_follow_the_node_without_a_new_measurement() {
        let mut s = series(4);
        s.set_keyframes(&[ImageId(2), ImageId(4)]);
        let flags: Vec<bool> = s.frames.iter().map(|f| f.keyframe).collect();
        assert_eq!(flags, vec![false, true, false, true]);
        s.set_keyframes(&[]);
        assert!(s.frames.iter().all(|f| !f.keyframe));
    }
}
