//! Colour Range: selects pixels by hue, saturation and luminance range and returns a 0..1 map
//! (1 = selected). The test runs on the stored RGB values exactly as they are: no display
//! transform, so data maps (Normal Map, Depth Map, Generator Data) are selected by their encoded
//! channels. Hue and saturation use the HSV definition (`chroma / max`, hue from the RGB hexagon);
//! luminance uses the AP1 luma weights. Luminance and saturation are clamped to 0..1 first, so
//! HDR values above 1 count as 1.
use rawgraph_core::{color::AP1_LUMA, ImageBuf, MaskBuf};
use rayon::prelude::*;

/// Parameters of one Colour Range evaluation. Hue is in degrees, the rest in 0..1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColourRange {
    /// Centre of the hue band, degrees (wraps around 360).
    pub hue_center: f32,
    /// Full width of the hue band, 0..=360 (360 selects every hue, including grey).
    pub hue_width: f32,
    /// Feather outside the band edge, degrees 0..=180.
    pub hue_soft: f32,
    pub sat_min: f32,
    pub sat_max: f32,
    pub sat_soft: f32,
    pub luma_min: f32,
    pub luma_max: f32,
    pub luma_soft: f32,
    pub invert: bool,
}

impl Default for ColourRange {
    fn default() -> Self {
        Self { hue_center: 0.0, hue_width: 360.0, hue_soft: 0.0, sat_min: 0.0, sat_max: 1.0, sat_soft: 0.0, luma_min: 0.0, luma_max: 1.0, luma_soft: 0.0, invert: false }
    }
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 1 inside `lo..=hi`; outside it falls smoothly to 0 over `soft` (hard edge when `soft` is 0).
fn range_weight(v: f32, lo: f32, hi: f32, soft: f32) -> f32 {
    let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
    let outside = if v < lo { lo - v } else if v > hi { v - hi } else { return 1.0 };
    if soft <= 0.0 { 0.0 } else { smooth(1.0 - outside / soft) }
}

/// Hue in degrees 0..360, `None` for pixels without chroma.
fn hue_of(r: f32, g: f32, b: f32) -> Option<f32> {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let c = max - min;
    if c <= 0.0 { return None; }
    let h = if max == r { ((g - b) / c).rem_euclid(6.0) } else if max == g { (b - r) / c + 2.0 } else { (r - g) / c + 4.0 };
    Some((h * 60.0).rem_euclid(360.0))
}

impl ColourRange {
    /// Selection weight 0..1 of one pixel (alpha is ignored). Non-finite pixels give 0.
    pub fn weight(&self, px: &[f32; 4]) -> f32 {
        let [r, g, b] = [px[0], px[1], px[2]];
        if !(r.is_finite() && g.is_finite() && b.is_finite()) { return 0.0; }
        let width = self.hue_width.clamp(0.0, 360.0);
        let hue_w = if width >= 360.0 {
            1.0
        } else {
            match hue_of(r, g, b) {
                // Grey has no hue: it is outside any partial hue band.
                None => 0.0,
                Some(h) => {
                    let d = (h - self.hue_center).rem_euclid(360.0);
                    let d = d.min(360.0 - d); // shortest way round the circle
                    range_weight(d, 0.0, width * 0.5, self.hue_soft.clamp(0.0, 180.0))
                }
            }
        };
        let max = r.max(g).max(b);
        let sat = if max > 0.0 { ((max - r.min(g).min(b)) / max).clamp(0.0, 1.0) } else { 0.0 };
        let luma = (AP1_LUMA[0] * r + AP1_LUMA[1] * g + AP1_LUMA[2] * b).clamp(0.0, 1.0);
        let w = hue_w * range_weight(sat, self.sat_min, self.sat_max, self.sat_soft) * range_weight(luma, self.luma_min, self.luma_max, self.luma_soft);
        if self.invert { 1.0 - w } else { w }
    }
}

/// The selection map of `img`, same size, values 0..1.
pub fn colour_range_mask(img: &ImageBuf, range: &ColourRange) -> MaskBuf {
    let data = img.data().par_chunks_exact(4).map(|c| range.weight(&[c[0], c[1], c[2], c[3]]).clamp(0.0, 1.0)).collect();
    MaskBuf { width: img.width(), height: img.height(), data }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(r: f32, g: f32, b: f32) -> [f32; 4] { [r, g, b, 1.0] }

    #[test]
    fn hue_band_wraps_around_360() {
        let band = ColourRange { hue_center: 0.0, hue_width: 20.0, ..Default::default() }; // 350..10
        let at = |deg: f32| {
            let h = deg / 60.0;
            let x = 1.0 - ((h % 2.0) - 1.0).abs();
            let (r, g, b) = match (h as u32) % 6 { 0 => (1.0, x, 0.0), 1 => (x, 1.0, 0.0), 2 => (0.0, 1.0, x), 3 => (0.0, x, 1.0), 4 => (x, 0.0, 1.0), _ => (1.0, 0.0, x) };
            band.weight(&px(r, g, b))
        };
        for inside in [350.5, 355.0, 359.0, 0.0, 5.0, 9.5] { assert_eq!(at(inside), 1.0, "{inside}"); }
        for outside in [20.0, 180.0, 340.0, 349.0] { assert_eq!(at(outside), 0.0, "{outside}"); }
        // Grey has no hue and is not selected by a partial band.
        assert_eq!(band.weight(&px(0.4, 0.4, 0.4)), 0.0);
        // A band centred at 355 with 20 width also wraps.
        let b2 = ColourRange { hue_center: 355.0, hue_width: 20.0, ..Default::default() };
        assert_eq!(b2.weight(&px(1.0, 0.05, 0.0)), 1.0); // hue 3
        assert_eq!(b2.weight(&px(1.0, 0.0, 0.1)), 1.0); // hue 354
    }

    #[test]
    fn softness_is_monotonic() {
        let green = px(0.2, 1.0, 0.0); // hue 108
        let mut last = 0.0;
        for soft in [0.0, 10.0, 20.0, 40.0, 80.0, 180.0] {
            let w = ColourRange { hue_center: 90.0, hue_width: 20.0, hue_soft: soft, ..Default::default() }.weight(&green);
            assert!(w >= last, "hue soft {soft}: {w} < {last}");
            last = w;
        }
        assert!(last > 0.0);
        // Along the distance from the edge the weight only falls.
        let r = ColourRange { luma_min: 0.5, luma_max: 0.6, luma_soft: 0.4, ..Default::default() };
        let mut prev = 1.0;
        for i in 0..=20 {
            let v = 0.5 - 0.5 * i as f32 / 20.0;
            let w = r.weight(&px(v, v, v));
            assert!(w <= prev + 1e-6 && (0.0..=1.0).contains(&w));
            prev = w;
        }
        let mut last = 0.0;
        for soft in [0.0, 0.1, 0.3, 0.6, 1.0] {
            let w = ColourRange { sat_min: 0.9, sat_soft: soft, ..Default::default() }.weight(&px(1.0, 0.5, 0.0)); // sat 0.5
            assert!(w >= last);
            last = w;
        }
    }

    #[test]
    fn invert_complements_and_defaults_select_everything() {
        let r = ColourRange { luma_min: 0.2, luma_max: 0.4, luma_soft: 0.1, ..Default::default() };
        let inv = ColourRange { invert: true, ..r };
        for v in [0.0, 0.15, 0.3, 0.45, 1.0] {
            let p = px(v, v, v);
            assert!((r.weight(&p) + inv.weight(&p) - 1.0).abs() < 1e-6);
        }
        assert_eq!(ColourRange::default().weight(&px(0.3, 0.2, 0.9)), 1.0);
        assert_eq!(ColourRange::default().weight(&px(0.0, 0.0, 0.0)), 1.0);
        assert_eq!(ColourRange { invert: true, ..Default::default() }.weight(&px(0.3, 0.2, 0.9)), 0.0);
        assert_eq!(ColourRange::default().weight(&px(f32::NAN, 0.0, 0.0)), 0.0);
    }
}
