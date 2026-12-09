//! Pure logic of the point-curve editor (Curves node).
//!
//! Curve points are `[input, output]` pairs in 0..1 on the perceptual axis; x values stay strictly
//! increasing and the curve keeps `MIN_POINTS..=MAX_POINTS` points (the limits of the core). The
//! Slint side only forwards pointer positions in pixels relative to the plot's top-left corner plus
//! the plot size; everything else (hit testing, ordering, path text) is decided here.

use rawgraph_core::graph::{MAX_CURVE_POINTS, MIN_CURVE_POINTS};
use rawgraph_core::{neutral_curve, CurveEntry, ImageId, Node, NodeData, CURVE_CHANNELS};

pub const MIN_POINTS: usize = MIN_CURVE_POINTS;
pub const MAX_POINTS: usize = MAX_CURVE_POINTS;
/// Smallest x distance between two neighbouring points.
pub const MIN_GAP: f32 = 0.002;
/// Pointer distance (px) within which a point is hit.
pub const HIT_RADIUS: f32 = 9.0;
/// Releasing a dragged point further than this (px) outside the plot deletes it.
pub const OUT_MARGIN: f32 = 28.0;
/// Side of the SVG viewbox the path text is written in (the Slint `Path` uses the same).
pub const VIEWBOX: f32 = 1000.0;
const SAMPLES: usize = 96;

/// The plotting area in widget px (y grows downwards).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlotRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl PlotRect {
    /// A plot whose top-left corner is the origin (how the Slint area reports positions).
    pub fn sized(w: f32, h: f32) -> Self {
        Self { x: 0.0, y: 0.0, w, h }
    }

    /// Curve coordinates (x right, y up, 0..1) to widget px.
    pub fn to_widget(self, p: [f32; 2]) -> [f32; 2] {
        [self.x + p[0] * self.w, self.y + (1.0 - p[1]) * self.h]
    }

    /// Widget px to curve coordinates, clamped to 0..1.
    pub fn to_curve(self, p: [f32; 2]) -> [f32; 2] {
        if self.w <= 0.0 || self.h <= 0.0 {
            return [0.0, 0.0];
        }
        [((p[0] - self.x) / self.w).clamp(0.0, 1.0), (1.0 - (p[1] - self.y) / self.h).clamp(0.0, 1.0)]
    }

    /// Whether `p` lies more than [`OUT_MARGIN`] outside the plot.
    pub fn far_outside(self, p: [f32; 2]) -> bool {
        p[0] < self.x - OUT_MARGIN || p[0] > self.x + self.w + OUT_MARGIN || p[1] < self.y - OUT_MARGIN || p[1] > self.y + self.h + OUT_MARGIN
    }
}

/// Index of the point within `radius` px of `pos` (the nearest one).
pub fn hit_point(points: &[[f32; 2]], rect: PlotRect, pos: [f32; 2], radius: f32) -> Option<usize> {
    points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let w = rect.to_widget(*p);
            (i, ((w[0] - pos[0]).powi(2) + (w[1] - pos[1]).powi(2)).sqrt())
        })
        .filter(|(_, d)| *d <= radius)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// Allowed x range of point `idx`: strictly between its neighbours.
fn x_limits(points: &[[f32; 2]], idx: usize) -> (f32, f32) {
    let lo = if idx == 0 { 0.0 } else { points[idx - 1][0] + MIN_GAP };
    let hi = if idx + 1 >= points.len() { 1.0 } else { points[idx + 1][0] - MIN_GAP };
    (lo, hi)
}

/// Inserts a point at `p` (curve coordinates) keeping the x order. `None` when the curve is full or
/// `p` is closer than [`MIN_GAP`] in x to an existing point.
pub fn insert_point(points: &mut Vec<[f32; 2]>, p: [f32; 2]) -> Option<usize> {
    if points.len() >= MAX_POINTS {
        return None;
    }
    let p = [p[0].clamp(0.0, 1.0), p[1].clamp(0.0, 1.0)];
    if !p[0].is_finite() || !p[1].is_finite() || points.iter().any(|q| (q[0] - p[0]).abs() < MIN_GAP) {
        return None;
    }
    let idx = points.iter().position(|q| q[0] > p[0]).unwrap_or(points.len());
    points.insert(idx, p);
    Some(idx)
}

/// Moves point `idx` to `target`; x cannot pass the neighbours, y stays within 0..1.
pub fn move_point(points: &mut [[f32; 2]], idx: usize, target: [f32; 2]) -> Option<[f32; 2]> {
    if idx >= points.len() {
        return None;
    }
    let (lo, hi) = x_limits(points, idx);
    let x = if lo <= hi { target[0].clamp(lo, hi) } else { points[idx][0] };
    let y = target[1].clamp(0.0, 1.0);
    let x = if x.is_finite() { x } else { points[idx][0] };
    let y = if y.is_finite() { y } else { points[idx][1] };
    points[idx] = [x, y];
    Some([x, y])
}

/// Removes point `idx`; never leaves fewer than [`MIN_POINTS`].
pub fn remove_point(points: &mut Vec<[f32; 2]>, idx: usize) -> bool {
    if points.len() <= MIN_POINTS || idx >= points.len() {
        return false;
    }
    points.remove(idx);
    true
}

/// Hue vs Hue wraps around: after point `moved` was set, the other end follows it.
pub fn wrap_ends(points: &mut [[f32; 2]], moved: usize) {
    let n = points.len();
    if n < 2 {
        return;
    }
    if moved == 0 {
        points[n - 1][1] = points[0][1];
    } else if moved == n - 1 {
        points[0][1] = points[n - 1][1];
    }
}

/// Makes the last point as high as the first (the hue channel after an end point was removed).
pub fn wrap_from_first(points: &mut [[f32; 2]]) {
    if let (Some(first), Some(last)) = (points.first().map(|p| p[1]), points.last_mut()) {
        last[1] = first;
    }
}

/// Window in which a double-click counts as the second half of the click that added a point.
const DOUBLE_MS: u64 = 600;

/// Pointer events as the Slint component forwards them (codes of `EditorState.curve-event`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Down,
    Move,
    Up,
    DoubleClick,
    RightClick,
}

impl Event {
    pub fn from_code(code: i32) -> Option<Event> {
        [Event::Down, Event::Move, Event::Up, Event::DoubleClick, Event::RightClick].get(usize::try_from(code).ok()?).copied()
    }
}

/// What an event did to the curve.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub changed: bool,
    pub message: Option<String>,
}

/// Pointer state of the plot between events: the selected and the dragged point.
#[derive(Debug, Default)]
pub struct Interaction {
    pub selected: Option<usize>,
    pub dragging: Option<usize>,
    /// Point added by the last press and when (a double-click right after it is a double-click on
    /// empty space, not on a point).
    inserted: Option<(usize, u64)>,
}

impl Interaction {
    pub fn handle(&mut self, points: &mut Vec<[f32; 2]>, ev: Event, pos: [f32; 2], plot: PlotRect, channel: u8, now_ms: u64) -> Outcome {
        let mut out = Outcome::default();
        let hit = hit_point(points, plot, pos, HIT_RADIUS);
        match ev {
            Event::Down => match hit {
                Some(i) => {
                    self.selected = Some(i);
                    self.dragging = Some(i);
                    if self.inserted.is_some_and(|(j, _)| j != i) {
                        self.inserted = None;
                    }
                }
                None => match insert_point(points, plot.to_curve(pos)) {
                    Some(i) => {
                        self.selected = Some(i);
                        self.dragging = Some(i);
                        self.inserted = Some((i, now_ms));
                        out.changed = true;
                    }
                    None => out.message = Some(format!("The curve holds at most {MAX_POINTS} points")),
                },
            },
            Event::Move => {
                if let Some(i) = self.dragging {
                    out.changed = drag_to(points, i, plot, pos, channel);
                }
            }
            Event::Up => {
                if let Some(i) = self.dragging.take() {
                    if plot.far_outside(pos) {
                        self.delete(points, i, channel, &mut out);
                    }
                }
            }
            Event::RightClick => {
                if let Some(i) = hit {
                    self.delete(points, i, channel, &mut out);
                }
            }
            Event::DoubleClick => {
                let fresh = self.inserted.is_some_and(|(i, t)| hit == Some(i) && now_ms.saturating_sub(t) <= DOUBLE_MS);
                match hit.filter(|_| !fresh) {
                    Some(i) => self.delete(points, i, channel, &mut out),
                    None => {
                        let neutral = neutral_curve(channel);
                        out.changed = *points != neutral;
                        *points = neutral;
                        *self = Interaction::default();
                    }
                }
            }
        }
        out
    }

    fn delete(&mut self, points: &mut Vec<[f32; 2]>, i: usize, channel: u8, out: &mut Outcome) {
        if remove_point(points, i) {
            if channel == HUE_VS_HUE {
                wrap_from_first(points);
            }
            out.changed = true;
            self.selected = None;
            self.dragging = None;
        } else {
            out.message = Some("A curve needs at least two points".to_owned());
        }
    }
}

/// Drags point `idx` to the pointer at `pos` (px). Returns whether the points changed.
pub fn drag_to(points: &mut [[f32; 2]], idx: usize, plot: PlotRect, pos: [f32; 2], channel: u8) -> bool {
    let before = points.to_vec();
    if move_point(points, idx, plot.to_curve(pos)).is_none() {
        return false;
    }
    if channel == HUE_VS_HUE {
        wrap_ends(points, idx);
    }
    before != points
}

pub const HUE_VS_HUE: u8 = 5;

// ---- SVG text for the Slint `Path` (viewbox 0..VIEWBOX, y down) ----

fn svg(p: [f32; 2]) -> (f32, f32) {
    (p[0] * VIEWBOX, (1.0 - p[1]) * VIEWBOX)
}

/// The curve as `M x y L x y …`, sampled with the same interpolant the engine uses.
pub fn curve_path(points: &[[f32; 2]]) -> String {
    let mut s = String::new();
    for i in 0..=SAMPLES {
        let t = i as f32 / SAMPLES as f32;
        let y = rawgraph_fx::curve_eval(points, t).clamp(0.0, 1.0);
        let (px, py) = svg([t, if y.is_finite() { y } else { 0.0 }]);
        s.push_str(&format!("{}{px:.1} {py:.1} ", if i == 0 { "M " } else { "L " }));
    }
    s.trim_end().to_owned()
}

/// Grid (quarters) plus the neutral line: the diagonal on the tone channels, the flat middle line
/// on the three hue/saturation channels. Separate sub-paths of one string.
pub fn grid_path() -> String {
    let mut s = String::new();
    for i in 1..4 {
        let v = VIEWBOX * i as f32 / 4.0;
        s.push_str(&format!("M {v:.1} 0 L {v:.1} {VIEWBOX:.1} M 0 {v:.1} L {VIEWBOX:.1} {v:.1} "));
    }
    s.trim_end().to_owned()
}

/// The neutral curve of `channel` as a path.
pub fn reference_path(channel: u8) -> String {
    let n = neutral_curve(channel);
    let (a, b) = (svg(n[0]), svg(n[n.len() - 1]));
    format!("M {:.1} {:.1} L {:.1} {:.1}", a.0, a.1, b.0, b.1)
}

/// What a point's y value means on the colour channels ("+12°", "x1.40"); `None` on the others.
pub fn y_readout(channel: u8, y: f32) -> Option<String> {
    match channel {
        5 => Some(format!("{:+.0}\u{b0}", (y - 0.5) * 120.0)),
        4 | 6 => Some(format!("x{:.2}", 2.0 * y)),
        _ => None,
    }
}

// ---- what the node stores ----

/// The tab (channel) the editor shows for `image`.
pub fn visible_channel(node: &Node, image: ImageId) -> u8 {
    node.choice("channel", image).min(CURVE_CHANNELS.len() - 1) as u8
}

/// Every curve the node holds for `image` (an older single curve is a set of one).
pub fn entries_of(node: &Node, image: ImageId) -> Vec<CurveEntry> {
    match node.data(image) {
        Some(NodeData::Curve(p)) => vec![CurveEntry { channel: visible_channel(node, image), points: p.clone() }],
        Some(NodeData::CurveSet(e)) => e.clone(),
        _ => Vec::new(),
    }
}

/// The curve of one channel (its neutral curve when the node holds none).
pub fn curve_for(node: &Node, image: ImageId, channel: u8) -> Vec<[f32; 2]> {
    entries_of(node, image).into_iter().find(|e| e.channel == channel).map_or_else(|| neutral_curve(channel), |e| e.points)
}

/// Which channels hold a curve that changes the picture (dot on the tabs).
pub fn modified_channels(node: &Node, image: ImageId) -> [bool; 7] {
    let mut out = [false; 7];
    for e in entries_of(node, image) {
        if let Some(slot) = out.get_mut(e.channel as usize) {
            *slot = e.points != neutral_curve(e.channel);
        }
    }
    out
}

/// Stores one channel's curve; a neutral curve removes the channel's entry, other channels stay.
pub fn store_channel(node: &mut Node, image: ImageId, channel: u8, points: Vec<[f32; 2]>) -> Result<(), String> {
    let mut entries = entries_of(node, image);
    entries.retain(|e| e.channel != channel);
    if points != neutral_curve(channel) {
        entries.push(CurveEntry { channel, points });
    }
    entries.sort_by_key(|e| e.channel);
    if node.set_data(image, Some(NodeData::CurveSet(entries))) {
        Ok(())
    } else {
        Err("The curve was refused: x values must increase and every value must lie in 0..1".to_owned())
    }
}

/// Shows another channel: an older single curve first becomes a set (so it stays on its channel),
/// then the `channel` parameter moves.
pub fn select_channel(node: &mut Node, image: ImageId, channel: u8) {
    if matches!(node.data(image), Some(NodeData::Curve(_))) {
        let current = visible_channel(node, image);
        let points = curve_for(node, image, current);
        let _ = store_channel(node, image, current, points);
    }
    node.set_param("channel", image, f32::from(channel));
}

// ---- numeric fields of the selected point ----

/// In / out of point `idx` as the fields show them (3 decimals, trailing zeros dropped).
pub fn point_fields(points: &[[f32; 2]], idx: Option<usize>) -> Option<(String, String)> {
    let p = points.get(idx?)?;
    Some((crate::controls::format_value(p[0]), crate::controls::format_value(p[1])))
}

/// A typed in (`field` 0) or out (1) value for point `idx`: x stays between the neighbours, y in
/// 0..1, the Hue vs Hue ends follow each other. Whether the points changed.
pub fn set_point_field(points: &mut [[f32; 2]], idx: usize, field: i32, text: &str, channel: u8) -> bool {
    let (Some(v), Some(p)) = (crate::controls::parse_value(text), points.get(idx).copied()) else { return false };
    let target = if field == 0 { [v, p[1]] } else { [p[0], v] };
    let before = points.to_vec();
    if move_point(points, idx, target).is_none() {
        return false;
    }
    if channel == HUE_VS_HUE {
        wrap_ends(points, idx);
    }
    before != points
}

// ---- luminance histogram behind the curve ----

/// Number of histogram bins on the perceptual axis.
pub const HIST_BINS: usize = 256;
/// Mid grey of the perceptual axis `t = Y / (Y + 0.18)` (the curve's own axis).
const HIST_GREY: f32 = 0.18;
/// At most this many pixels are looked at (a stride over the picture keeps the cost small).
const HIST_SAMPLES: usize = 1_500_000;

/// Bin of a scene-linear luminance on the perceptual axis; NaN, negative and infinite values clamp.
pub fn hist_bin(y: f32) -> usize {
    let y = if y.is_nan() { 0.0 } else { y.max(0.0) };
    let t = if y.is_infinite() { 1.0 } else { y / (y + HIST_GREY) };
    ((t * HIST_BINS as f32) as usize).min(HIST_BINS - 1)
}

/// Counts of the luminance (ACEScg / AP1 weights) of an RGBA picture per bin of the perceptual axis.
pub fn luminance_counts(rgba: &[f32], pixels: usize) -> Vec<u32> {
    let mut counts = vec![0u32; HIST_BINS];
    if pixels == 0 {
        return counts;
    }
    let stride = pixels.div_ceil(HIST_SAMPLES).max(1);
    let w = rawgraph_core::color::AP1_LUMA;
    for px in rgba.as_chunks::<4>().0.iter().step_by(stride) {
        counts[hist_bin(w[0] * px[0] + w[1] * px[1] + w[2] * px[2])] += 1;
    }
    counts
}

/// Heights 0..1: the counts over their 99th percentile, so one spike reaches the top instead of
/// flattening the rest. An empty histogram stays flat.
pub fn hist_heights(counts: &[u32]) -> Vec<f32> {
    if counts.iter().all(|c| *c == 0) {
        return vec![0.0; counts.len()];
    }
    let mut sorted = counts.to_vec();
    sorted.sort_unstable();
    let rank = ((0.99 * sorted.len() as f32).ceil() as usize).clamp(1, sorted.len()) - 1;
    let p99 = sorted[rank].max(1) as f32;
    counts.iter().map(|c| (*c as f32 / p99).min(1.0)).collect()
}

/// The histogram as one closed step shape for the Slint `Path` (viewbox 0..VIEWBOX, y down); the
/// tallest bar fills 90 % of the plot. Empty for no bins or an all-zero histogram.
pub fn hist_path(heights: &[f32]) -> String {
    if !heights.iter().any(|h| h.is_finite() && *h > 0.0) {
        return String::new();
    }
    let n = heights.len() as f32;
    let mut s = format!("M 0 {VIEWBOX:.0}");
    for (i, h) in heights.iter().enumerate() {
        let h = if h.is_finite() { h.clamp(0.0, 1.0) } else { 0.0 };
        let top = VIEWBOX * (1.0 - 0.9 * h);
        let (x0, x1) = (VIEWBOX * i as f32 / n, VIEWBOX * (i + 1) as f32 / n);
        s.push_str(&format!(" L {x0:.1} {top:.1} L {x1:.1} {top:.1}"));
    }
    s.push_str(&format!(" L {VIEWBOX:.0} {VIEWBOX:.0} Z"));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::{Graph, NodeKind};

    const R: PlotRect = PlotRect { x: 10.0, y: 20.0, w: 200.0, h: 100.0 };
    fn identity() -> Vec<[f32; 2]> {
        vec![[0.0, 0.0], [1.0, 1.0]]
    }

    #[test]
    fn widget_and_curve_coordinates_map_both_ways() {
        assert_eq!(R.to_widget([0.0, 0.0]), [10.0, 120.0]);
        assert_eq!(R.to_curve([110.0, 70.0]), [0.5, 0.5]);
        assert_eq!(R.to_curve([-50.0, 500.0]), [0.0, 0.0]);
        assert_eq!(PlotRect { w: 0.0, ..R }.to_curve([1.0, 1.0]), [0.0, 0.0]);
    }

    #[test]
    fn point_fields_show_and_move_the_selected_point_within_its_neighbours() {
        let mut pts = vec![[0.0, 0.0], [0.4, 0.5], [1.0, 1.0]];
        assert_eq!(point_fields(&pts, Some(1)), Some(("0.4".to_owned(), "0.5".to_owned())));
        assert_eq!(point_fields(&pts, None), None);
        assert_eq!(point_fields(&pts, Some(7)), None);
        assert!(set_point_field(&mut pts, 1, 1, "0,75", 0));
        assert_eq!(pts[1], [0.4, 0.75]);
        // x cannot pass the next point; y stays in 0..1; junk changes nothing.
        assert!(set_point_field(&mut pts, 1, 0, "5", 0));
        assert!((pts[1][0] - (1.0 - MIN_GAP)).abs() < 1e-6);
        assert!(set_point_field(&mut pts, 1, 1, "-3", 0));
        assert_eq!(pts[1][1], 0.0);
        assert!(!set_point_field(&mut pts, 1, 1, "x", 0));
        assert!(!set_point_field(&mut pts, 1, 1, "0", 0), "same value: no change");
        // Hue vs Hue: the other end follows an end point.
        let mut hue = vec![[0.0, 0.5], [1.0, 0.5]];
        assert!(set_point_field(&mut hue, 0, 1, "0.8", HUE_VS_HUE));
        assert_eq!(hue[1][1], 0.8);
    }

    #[test]
    fn histogram_bins_follow_the_perceptual_axis_and_scale_to_the_99th_percentile() {
        assert_eq!(hist_bin(0.0), 0);
        assert_eq!(hist_bin(0.18), HIST_BINS / 2, "mid grey sits in the middle");
        assert_eq!(hist_bin(f32::INFINITY), HIST_BINS - 1);
        assert_eq!(hist_bin(f32::NAN), 0);
        assert_eq!(hist_bin(-1.0), 0);
        // Two grey pixels at 0.5 and one black one.
        let rgba = [0.5, 0.5, 0.5, 1.0, 0.5, 0.5, 0.5, 1.0, 0.0, 0.0, 0.0, 1.0];
        let counts = luminance_counts(&rgba, 3);
        assert_eq!((counts[0], counts[hist_bin(0.5)], counts.iter().sum::<u32>()), (1, 2, 3));
        assert!(luminance_counts(&[], 0).iter().all(|c| *c == 0));
        // One spike does not flatten the others: heights over the 99th percentile, capped at 1.
        let mut spiky = vec![10u32; HIST_BINS];
        spiky[5] = 100_000;
        let h = hist_heights(&spiky);
        assert_eq!(h[5], 1.0);
        assert!(h[0] > 0.5, "{}", h[0]);
        assert!(hist_heights(&[0; HIST_BINS]).iter().all(|v| *v == 0.0));
    }

    #[test]
    fn histogram_path_is_one_closed_shape_or_nothing() {
        assert_eq!(hist_path(&[]), "");
        assert_eq!(hist_path(&[0.0, 0.0]), "");
        let p = hist_path(&[1.0, 0.5]);
        assert!(p.starts_with("M 0 1000") && p.ends_with("Z"), "{p}");
        // The tallest bar reaches 90 % of the plot: y = 100 in the 0..1000 viewbox.
        assert!(p.contains("L 0.0 100.0 L 500.0 100.0"), "{p}");
        assert!(p.contains("L 500.0 550.0 L 1000.0 550.0"), "{p}");
    }

    #[test]
    fn hit_testing_picks_the_nearest_point_within_the_radius() {
        let pts = vec![[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]];
        let mid = R.to_widget([0.5, 0.5]);
        assert_eq!(hit_point(&pts, R, [mid[0] + 3.0, mid[1] - 2.0], HIT_RADIUS), Some(1));
        assert_eq!(hit_point(&pts, R, [mid[0] + 30.0, mid[1]], HIT_RADIUS), None);
        let close = vec![[0.0, 0.0], [0.50, 0.5], [0.52, 0.5], [1.0, 1.0]];
        let second = R.to_widget([0.52, 0.5]);
        assert_eq!(hit_point(&close, R, [second[0] + 1.0, second[1]], 12.0), Some(2));
    }

    #[test]
    fn inserting_keeps_the_order_and_respects_the_limits() {
        let mut pts = identity();
        assert_eq!(insert_point(&mut pts, [0.7, 0.4]), Some(1));
        assert_eq!(insert_point(&mut pts, [0.3, 0.2]), Some(1));
        assert_eq!(pts, vec![[0.0, 0.0], [0.3, 0.2], [0.7, 0.4], [1.0, 1.0]]);
        assert_eq!(insert_point(&mut pts, [0.3005, 0.9]), None);
        assert_eq!(insert_point(&mut pts, [f32::NAN, 0.5]), None);
        let mut full: Vec<[f32; 2]> = (0..MAX_POINTS).map(|i| [i as f32 / (MAX_POINTS - 1) as f32, 0.5]).collect();
        assert_eq!(insert_point(&mut full, [0.0105, 0.5]), None);
    }

    #[test]
    fn a_point_cannot_pass_its_neighbours() {
        let mut pts = vec![[0.0, 0.0], [0.3, 0.3], [0.6, 0.6], [1.0, 1.0]];
        let set = move_point(&mut pts, 1, [0.9, 0.5]).unwrap();
        assert!(set[0] < 0.6 && set[0] > 0.59 && set[1] == 0.5);
        move_point(&mut pts, 2, [0.0, 0.2]);
        assert!(pts.windows(2).all(|w| w[0][0] < w[1][0]), "{pts:?}");
        assert_eq!(move_point(&mut pts, 99, [0.5, 0.5]), None);
        move_point(&mut pts, 1, [f32::NAN, f32::NAN]);
        assert!(pts.iter().all(|p| p[0].is_finite() && p[1].is_finite()));
    }

    #[test]
    fn there_are_never_fewer_than_two_points() {
        let mut pts = vec![[0.0, 0.0], [0.5, 0.7], [1.0, 1.0]];
        assert!(remove_point(&mut pts, 1));
        assert!(!remove_point(&mut pts, 0));
        assert!(!remove_point(&mut pts, 7));
        assert_eq!(pts.len(), 2);
    }

    #[test]
    fn dragging_follows_the_pointer_and_the_hue_curve_keeps_its_ends_level() {
        let plot = PlotRect::sized(100.0, 100.0);
        let mut pts = vec![[0.0, 0.5], [0.4, 0.8], [1.0, 0.5]];
        assert!(drag_to(&mut pts, 0, plot, [0.0, 30.0], HUE_VS_HUE));
        assert!((pts[0][1] - 0.7).abs() < 1e-6 && (pts[2][1] - 0.7).abs() < 1e-6);
        assert!(drag_to(&mut pts, 2, plot, [100.0, 80.0], HUE_VS_HUE));
        assert!((pts[0][1] - 0.2).abs() < 1e-6 && (pts[2][1] - 0.2).abs() < 1e-6);
        assert!(!drag_to(&mut pts, 2, plot, [100.0, 80.0], HUE_VS_HUE), "same place: no change");
        let mut lum = identity();
        drag_to(&mut lum, 0, plot, [0.0, 50.0], 0);
        assert!((lum[0][1] - 0.5).abs() < 1e-6 && lum[1][1] == 1.0, "only Hue vs Hue ties the ends");
    }

    #[test]
    fn far_outside_the_plot_means_delete() {
        let plot = PlotRect::sized(100.0, 100.0);
        assert!(!plot.far_outside([50.0, 50.0]));
        assert!(!plot.far_outside([120.0, 50.0]), "a little outside is still the plot");
        assert!(plot.far_outside([100.0 + OUT_MARGIN + 1.0, 50.0]));
        assert!(plot.far_outside([50.0, -OUT_MARGIN - 1.0]));
    }

    #[test]
    fn path_text_starts_bottom_left_and_ends_top_right_for_the_identity() {
        let p = curve_path(&identity());
        assert!(p.starts_with("M 0.0 1000.0 L "), "{p}");
        assert!(p.ends_with("1000.0 0.0"), "{p}");
        assert_eq!(p.matches('L').count(), SAMPLES);
        let mid = curve_path(&[[0.0, 0.0], [0.5, 0.8], [1.0, 1.0]]);
        assert!(mid.contains("500.0 200.0"), "passes through the middle point: {mid}");
        assert_eq!(reference_path(0), "M 0.0 1000.0 L 1000.0 0.0");
        assert_eq!(reference_path(5), "M 0.0 500.0 L 1000.0 500.0");
        assert_eq!(grid_path().matches('M').count(), 6);
    }

    #[test]
    fn a_gesture_adds_drags_and_deletes_points() {
        let plot = PlotRect::sized(200.0, 200.0);
        let mut pts = identity();
        let mut st = Interaction::default();
        // Press on empty space adds a point, moving drags it, release ends the gesture.
        let o = st.handle(&mut pts, Event::Down, [100.0, 60.0], plot, 0, 0);
        assert!(o.changed && pts.len() == 3 && st.dragging == Some(1));
        assert!(st.handle(&mut pts, Event::Move, [120.0, 50.0], plot, 0, 10).changed);
        assert!((pts[1][0] - 0.6).abs() < 1e-5 && (pts[1][1] - 0.75).abs() < 1e-5);
        assert!(!st.handle(&mut pts, Event::Up, [120.0, 50.0], plot, 0, 20).changed);
        assert_eq!(st.dragging, None);
        // Dragging far out of the plot and releasing deletes the point.
        st.handle(&mut pts, Event::Down, [120.0, 50.0], plot, 0, 1000);
        st.handle(&mut pts, Event::Move, [120.0, -100.0], plot, 0, 1010);
        assert!(st.handle(&mut pts, Event::Up, [120.0, -100.0], plot, 0, 1020).changed);
        assert_eq!(pts, identity());
        // The two end points cannot be deleted.
        let o = st.handle(&mut pts, Event::RightClick, [0.0, 200.0], plot, 0, 2000);
        assert!(!o.changed && o.message.is_some());
    }

    #[test]
    fn double_click_deletes_a_point_or_resets_the_curve() {
        let plot = PlotRect::sized(200.0, 200.0);
        let mut st = Interaction::default();
        let mut pts = vec![[0.0, 0.0], [0.5, 0.8], [1.0, 1.0]];
        let o = st.handle(&mut pts, Event::DoubleClick, [100.0, 40.0], plot, 0, 5000);
        assert!(o.changed && pts.len() == 2, "double-click on a point deletes it");
        pts = vec![[0.0, 0.0], [0.5, 0.8], [1.0, 1.0]];
        let o = st.handle(&mut pts, Event::DoubleClick, [30.0, 30.0], plot, 0, 5100);
        assert!(o.changed && pts == identity(), "double-click on empty space resets");
        let mut flat = vec![[0.0, 0.5], [0.3, 0.9], [1.0, 0.5]];
        st.handle(&mut flat, Event::DoubleClick, [150.0, 190.0], plot, 5, 6000);
        assert_eq!(flat, vec![[0.0, 0.5], [1.0, 0.5]], "colour channels reset to the flat line");
        // The second click of a double-click that added a point does not delete it again.
        let mut pts = identity();
        st.handle(&mut pts, Event::Down, [100.0, 100.0], plot, 0, 7000);
        st.handle(&mut pts, Event::Up, [100.0, 100.0], plot, 0, 7050);
        st.handle(&mut pts, Event::Down, [100.0, 100.0], plot, 0, 7100);
        st.handle(&mut pts, Event::Up, [100.0, 100.0], plot, 0, 7150);
        let o = st.handle(&mut pts, Event::DoubleClick, [100.0, 100.0], plot, 0, 7160);
        assert!(o.changed && pts == identity(), "ends as reset: the point it created is not a delete target");
    }

    #[test]
    fn deleting_a_hue_end_point_keeps_the_ends_level() {
        let plot = PlotRect::sized(100.0, 100.0);
        let mut st = Interaction::default();
        let mut pts = vec![[0.0, 0.7], [0.4, 0.9], [0.8, 0.2], [1.0, 0.7]];
        st.handle(&mut pts, Event::RightClick, [80.0, 80.0], plot, 5, 0);
        assert_eq!(pts.len(), 3);
        assert_eq!(pts[0][1], pts[2][1]);
    }

    #[test]
    fn event_codes_match_the_slint_side() {
        assert_eq!(Event::from_code(0), Some(Event::Down));
        assert_eq!(Event::from_code(4), Some(Event::RightClick));
        assert_eq!(Event::from_code(5), None);
        assert_eq!(Event::from_code(-1), None);
    }

    #[test]
    fn readouts_exist_for_the_colour_channels_only() {
        assert_eq!(y_readout(5, 0.6).as_deref(), Some("+12\u{b0}"));
        assert_eq!(y_readout(4, 0.7).as_deref(), Some("x1.40"));
        assert_eq!(y_readout(0, 0.5), None);
    }

    #[test]
    fn channels_are_stored_per_tab_and_neutral_curves_drop_out() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::PointCurve, [0.0, 0.0]);
        let img = ImageId(1);
        let n = g.node_mut(id).unwrap();
        assert_eq!(curve_for(n, img, 0), identity());
        let mut red = identity();
        insert_point(&mut red, [0.5, 0.7]);
        store_channel(n, img, 1, red.clone()).unwrap();
        store_channel(n, img, 5, vec![[0.0, 0.6], [1.0, 0.6]]).unwrap();
        assert_eq!(modified_channels(n, img), [false, true, false, false, false, true, false]);
        select_channel(n, img, 1);
        assert_eq!(visible_channel(n, img), 1);
        store_channel(n, img, 1, identity()).unwrap();
        assert_eq!(entries_of(n, img).len(), 1, "neutral Red entry removed, Hue vs Hue stays");
        assert!(store_channel(n, img, 0, vec![[0.5, 0.5], [0.4, 0.4]]).is_err(), "the core refuses decreasing x");
    }
}
