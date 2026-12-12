//! Pure rules of the Spot Removal tool: the settings new spots start with, hit testing of the circles on the
//! picture, and the edit helpers on the spot list. Spots live in the normalised frame of the node (0..1); the
//! radius is a fraction of the frame's short side.

use rawgraph_core::graph::MAX_SPOTS;
use rawgraph_core::{Spot, SpotMode};

use crate::overlay::ImageRect;

/// Grab distance around a circle, in viewer points.
const HIT_PAD: f32 = 5.0;
/// Smallest circle radius that can be grabbed, in viewer points.
const MIN_HIT: f32 = 6.0;
/// A press and release closer than this (viewer points) is a click.
pub const CLICK_SLOP: f32 = 4.0;
/// Size factor of one `[` / `]` key press.
pub const SIZE_STEP: f32 = 1.2;
/// Range of the size slider: radius in percent of the short side.
pub const SIZE_MIN_PCT: f32 = 0.2;
pub const SIZE_MAX_PCT: f32 = 25.0;

/// The two circles of a spot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Dst,
    Src,
}

/// What new spots start with (the tool bar and the Controls card edit it; the selected spot follows).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub mode: SpotMode,
    /// Radius in percent of the short side.
    pub size_pct: f32,
    pub feather_pct: f32,
    pub opacity_pct: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self { mode: SpotMode::Heal, size_pct: 2.0, feather_pct: 50.0, opacity_pct: 100.0 }
    }
}

fn pct(v: f32, lo: f32, hi: f32) -> f32 {
    if v.is_finite() { v.clamp(lo, hi) } else { lo }
}

impl Settings {
    /// Radius of a new spot (fraction of the short side).
    pub fn radius(&self) -> f32 {
        self.size_pct / 100.0
    }

    /// A new spot with these settings.
    pub fn new_spot(&self, dst: [f32; 2], src: [f32; 2]) -> Spot {
        Spot { mode: self.mode, dst: clamp01(dst), src: clamp01(src), radius: self.radius(), feather: self.feather_pct / 100.0, opacity: self.opacity_pct / 100.0 }
    }

    /// Sets one field: 0 mode (>= 0.5 Clone), 1 size %, 2 feather %, 3 opacity %. Values are clamped.
    pub fn set(&mut self, field: i32, v: f32) {
        match field {
            0 => self.mode = if v >= 0.5 { SpotMode::Clone } else { SpotMode::Heal },
            1 => self.size_pct = pct(v, SIZE_MIN_PCT, SIZE_MAX_PCT),
            2 => self.feather_pct = pct(v, 0.0, 100.0),
            3 => self.opacity_pct = pct(v, 0.0, 100.0),
            _ => {}
        }
    }

    /// The settings a selected spot shows.
    pub fn of_spot(s: &Spot) -> Self {
        Self { mode: s.mode, size_pct: s.radius * 100.0, feather_pct: s.feather * 100.0, opacity_pct: s.opacity * 100.0 }
    }
}

/// Sets one field of a spot (same numbering as [`Settings::set`]).
pub fn set_field(spot: &mut Spot, field: i32, v: f32) {
    let mut s = Settings::of_spot(spot);
    s.set(field, v);
    spot.mode = s.mode;
    spot.radius = s.radius();
    spot.feather = s.feather_pct / 100.0;
    spot.opacity = s.opacity_pct / 100.0;
}

fn clamp01(p: [f32; 2]) -> [f32; 2] {
    p.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.5 })
}

/// A spot's circles in viewer points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub dst: [f32; 2],
    pub src: [f32; 2],
    pub r: f32,
}

/// The spots on screen. `to_viewed` maps a normalised point of the node's frame to the viewed picture (the
/// downstream Crop / Rotate chain, `NodeFrame::to_viewed`); `frame` is the node frame's size in pixels, `shown`
/// the viewed picture's size in pixels. The radius is measured on the viewed picture, so it follows a crop.
pub fn screen_spots(spots: &[Spot], to_viewed: impl Fn([f32; 2]) -> [f32; 2], frame: [f32; 2], shown: [f32; 2], img: ImageRect) -> Vec<Screen> {
    if frame.iter().chain(&shown).any(|v| !v.is_finite() || *v <= 0.0) {
        return Vec::new();
    }
    spots
        .iter()
        .map(|s| {
            let (a, b) = (to_viewed(s.dst), to_viewed([s.dst[0] + s.radius * frame[0].min(frame[1]) / frame[0], s.dst[1]]));
            let r_shown = ((b[0] - a[0]) * shown[0]).hypot((b[1] - a[1]) * shown[1]);
            Screen { dst: img.to_screen(a), src: img.to_screen(to_viewed(s.src)), r: r_shown * img.w / shown[0] }
        })
        .collect()
}

/// The circle under the pointer: the nearest centre within its radius (plus a margin).
pub fn hit(spots: &[Screen], p: [f32; 2]) -> Option<(usize, Part)> {
    let mut best: Option<(f32, usize, Part)> = None;
    for (i, s) in spots.iter().enumerate() {
        for (part, c) in [(Part::Dst, s.dst), (Part::Src, s.src)] {
            let d = (c[0] - p[0]).hypot(c[1] - p[1]);
            if d <= s.r.max(MIN_HIT) + HIT_PAD && best.is_none_or(|(b, ..)| d <= b) {
                best = Some((d, i, part));
            }
        }
    }
    best.map(|(_, i, part)| (i, part))
}

/// Whether a press at `a` and a release at `b` (viewer points) is a click.
pub fn is_click(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).hypot(a[1] - b[1]) <= CLICK_SLOP
}

/// The list with one circle of spot `index` moved to `to` (normalised, clamped to the picture).
pub fn move_part(base: &[Spot], index: usize, part: Part, to: [f32; 2]) -> Vec<Spot> {
    let mut v = base.to_vec();
    if let Some(s) = v.get_mut(index) {
        match part {
            Part::Dst => s.dst = clamp01(to),
            Part::Src => s.src = clamp01(to),
        }
    }
    v
}

/// The list with `spot` appended; `None` when it is full.
pub fn with_added(base: &[Spot], spot: Spot) -> Option<Vec<Spot>> {
    if base.len() >= MAX_SPOTS {
        return None;
    }
    let mut v = base.to_vec();
    v.push(spot);
    Some(v)
}

/// The list without spot `index`.
pub fn without(base: &[Spot], index: usize) -> Vec<Spot> {
    let mut v = base.to_vec();
    if index < v.len() {
        v.remove(index);
    }
    v
}

/// The selection after spot `removed` went away.
pub fn selection_after_remove(selected: Option<usize>, removed: usize) -> Option<usize> {
    match selected {
        Some(s) if s == removed => None,
        Some(s) if s > removed => Some(s - 1),
        other => other,
    }
}

/// Size (percent of the short side) after one `[` (smaller) or `]` (larger) key press.
pub fn step_size(size_pct: f32, larger: bool) -> f32 {
    let v = if larger { size_pct * SIZE_STEP } else { size_pct / SIZE_STEP };
    pct(v, SIZE_MIN_PCT, SIZE_MAX_PCT)
}

/// The Controls line under the sliders.
pub fn count_text(n: usize) -> String {
    match n {
        0 => "No spots".to_owned(),
        1 => "1 spot".to_owned(),
        n => format!("{n} spots"),
    }
}

/// Source used when the automatic search cannot run (no picture yet): beside the spot, on the side with room.
pub fn fallback_source(dst: [f32; 2], radius: f32, frame: [f32; 2]) -> [f32; 2] {
    let step = 3.0 * radius * frame[0].min(frame[1]) / frame[0];
    let x = if dst[0] + step <= 1.0 { dst[0] + step } else { dst[0] - step };
    clamp01([x, dst[1]])
}

/// Spots drawn with their dashed source ring and line (the rest only as the solid ring; the selected one
/// always in full).
const DETAIL_MAX: usize = 300;
/// Dashes of a source ring and the spacing of the dots of the line, in fractions of the picture.
const DASHES: usize = 14;
const LINE_STEP: f32 = 0.012;

/// A spot as the overlay draws it, in fractions of the viewed picture (`r` of its width).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapeData {
    pub dst: [f32; 2],
    pub src: [f32; 2],
    pub r: f32,
    pub selected: bool,
}

/// Everything the overlay draws.
#[derive(Debug, Default, PartialEq)]
pub struct Geometry {
    pub shapes: Vec<ShapeData>,
    /// Dashes of the source rings.
    pub dashes: Vec<[f32; 2]>,
    /// Dots of the lines between the rings.
    pub line: Vec<[f32; 2]>,
}

/// The overlay geometry of spots given in pixels of the viewed picture (`shown` pixels).
pub fn geometry(screen: &[Screen], shown: [f32; 2], selected: Option<usize>) -> Geometry {
    let mut g = Geometry::default();
    if shown.iter().any(|v| !v.is_finite() || *v <= 0.0) {
        return g;
    }
    let f = |p: [f32; 2]| [p[0] / shown[0], p[1] / shown[1]];
    for (i, s) in screen.iter().enumerate() {
        let sel = selected == Some(i);
        g.shapes.push(ShapeData { dst: f(s.dst), src: f(s.src), r: s.r / shown[0], selected: sel });
        if !sel && i >= DETAIL_MAX {
            continue;
        }
        for k in 0..DASHES {
            let a = std::f32::consts::TAU * (k as f32 + 0.5) / DASHES as f32;
            g.dashes.push(f([s.src[0] + s.r * a.cos(), s.src[1] + s.r * a.sin()]));
        }
        let (dx, dy) = (s.src[0] - s.dst[0], s.src[1] - s.dst[1]);
        let len = dx.hypot(dy);
        if len > 2.0 * s.r + 6.0 {
            let u = [dx / len, dy / len];
            let (a, b) = (f([s.dst[0] + u[0] * s.r, s.dst[1] + u[1] * s.r]), f([s.src[0] - u[0] * s.r, s.src[1] - u[1] * s.r]));
            g.line.extend(crate::handles_logic::dots(a, b, LINE_STEP));
        }
    }
    g
}

#[cfg(test)]
#[path = "spot_logic_tests.rs"]
mod tests;
