//! Frequency analysis of a display image: how much detail and how much noise it holds.
//!
//! * **Radial spectrum:** the image is cut into square tiles; each tile has its mean removed, is
//!   windowed (2D Hann) and transformed (FFT). The power spectra of all tiles are averaged and
//!   collected in rings of equal spatial frequency, from coarse (left) to the finest detail the
//!   pixel grid can hold (Nyquist, 0.5 cycles per pixel, right). Each ring is divided by the
//!   window energy, so the curve is in units of an equivalent noise standard deviation: white
//!   noise of sigma `s` reads `s` at every frequency, and the flat floor at the right end of a
//!   noisy image reads its noise level directly (10-bit display codes).
//! * **Noise:** the whole image at once, no blocks. Immerkaer's Laplacian-difference mask
//!   removes smooth content; the residuals of all usable pixels are then read with a
//!   self-trimming MAD: the share of residuals within 3 sigma of the current estimate is taken
//!   as the noise-like share, and the median of that share (MAD / 0.6745, Donoho-style) is the
//!   new sigma; a few iterations. Edges and texture have large residuals and drop out of the
//!   share instead of inflating the figure, with no need for blocks.
//!   Pixels are usable when R, G, B display codes all lie in `0.03..0.80` and so does their
//!   3 x 3 neighbourhood: outside that the view transform clips or compresses (ACES-like curves
//!   reach 1.0 only asymptotically) and the noise there is squeezed and looks too clean. Per
//!   channel Y, Cb, Cr (BT.709) of the display codes. Because of the squeeze the figure is the
//!   noise of the *uncompressed* part of the picture; the spectrum, which sees every pixel, can
//!   read lower in the highlights.
//! * **Resolution:** the highest frequency at which the luma spectrum stays clearly above the
//!   noise floor (signal at least `sqrt(3)` times the noise), as a share of Nyquist.
//!
//! Everything is measured on the pixels given (display codes clamped to 0..1). A downscaled
//! proxy has its own, coarser Nyquist: the caller reports which resolution was analysed.

use crate::display::DisplayImage;
use rayon::prelude::*;

/// Luma / chroma weights (BT.709), as in the vectorscope.
const KR: f32 = 0.2126;
const KB: f32 = 0.0722;

/// Channels of the analysis.
pub const FREQ_CHANNELS: [&str; 3] = ["Y", "Cb", "Cr"];

/// What [`frequency`] computes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrequencyRequest {
    /// Tile side (power of two; reduced to fit small images, at least 32).
    pub tile: usize,
    /// Upper bound of tiles analysed (spread evenly over the image).
    pub max_tiles: usize,
    /// Rings of the radial spectrum between 0 and Nyquist.
    pub bins: usize,
    /// Also return the averaged 2D luma spectrum.
    pub spectrum_2d: bool,
}

impl Default for FrequencyRequest {
    fn default() -> Self {
        Self { tile: 256, max_tiles: 48, bins: 64, spectrum_2d: true }
    }
}

/// Averaged 2D luma amplitude spectrum, DC in the centre, `size` x `size`, row-major,
/// `log10` of the amplitude in 10-bit codes (same units as the radial curve).
#[derive(Clone, Debug, PartialEq)]
pub struct Spectrum2d {
    pub size: usize,
    pub log_amplitude: Vec<f32>,
}

/// Result of [`frequency`].
#[derive(Clone, Debug, PartialEq)]
pub struct FrequencyAnalysis {
    /// Size of the analysed image in pixels.
    pub width: u32,
    pub height: u32,
    /// Tile side used and number of tiles averaged.
    pub tile: usize,
    pub tiles: usize,
    /// Radial amplitude spectrum per channel (Y, Cb, Cr) in 10-bit codes; ring `i` covers
    /// `[i, i + 1) / bins * 0.5` cycles per pixel (see [`FrequencyAnalysis::frequency`]).
    pub radial: [Vec<f32>; 3],
    /// Noise standard deviation per channel in 10-bit codes; `None` when no block was usable.
    pub noise: [Option<f32>; 3],
    /// Highest frequency with detail above the noise, as a share of Nyquist (0..1).
    pub resolution: Option<f32>,
    pub spectrum: Option<Spectrum2d>,
}

impl FrequencyAnalysis {
    /// Centre frequency of ring `i` in cycles per pixel (Nyquist = 0.5).
    pub fn frequency(&self, i: usize) -> f32 {
        ring_frequency(i, self.radial[0].len())
    }
}

/// Centre of ring `i` of `bins` in cycles per pixel.
pub fn ring_frequency(i: usize, bins: usize) -> f32 {
    (i as f32 + 0.5) / bins.max(1) as f32 * 0.5
}

/// Y, Cb, Cr planes of the display codes (clamped to 0..1, NaN as 0).
fn planes(img: &DisplayImage) -> [Vec<f32>; 3] {
    let n = img.width as usize * img.height as usize;
    let mut y = vec![0.0f32; n];
    let mut cb = vec![0.0f32; n];
    let mut cr = vec![0.0f32; n];
    y.par_iter_mut().zip(cb.par_iter_mut()).zip(cr.par_iter_mut()).enumerate().for_each(|(i, ((y, cb), cr))| {
        let c = |v: f32| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
        let (r, g, b) = (c(img.rgb[i * 3]), c(img.rgb[i * 3 + 1]), c(img.rgb[i * 3 + 2]));
        let l = KR * r + (1.0 - KR - KB) * g + KB * b;
        *y = l;
        *cb = (b - l) / (2.0 * (1.0 - KB));
        *cr = (r - l) / (2.0 * (1.0 - KR));
    });
    [y, cb, cr]
}

/// In-place radix-2 FFT of `re`/`im` (length a power of two).
fn fft(re: &mut [f32], im: &mut [f32], twiddles: &[(f32, f32)]) {
    let n = re.len();
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = n / len;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (wr, wi) = twiddles[k * step];
                let (a, b) = (start + k, start + k + len / 2);
                let (xr, xi) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                re[b] = re[a] - xr;
                im[b] = im[a] - xi;
                re[a] += xr;
                im[a] += xi;
            }
        }
        len *= 2;
    }
}

fn twiddles(n: usize) -> Vec<(f32, f32)> {
    (0..n / 2).map(|k| {
        let a = -2.0 * std::f64::consts::PI * k as f64 / n as f64;
        (a.cos() as f32, a.sin() as f32)
    }).collect()
}

/// Power spectrum `|X|^2` of one windowed, mean-free tile (row-major, `n` x `n`).
fn tile_power(plane: &[f32], stride: usize, x0: usize, y0: usize, n: usize, window: &[f32], tw: &[(f32, f32)]) -> Vec<f32> {
    let mut mean = 0.0f64;
    for y in 0..n {
        for x in 0..n {
            mean += plane[(y0 + y) * stride + x0 + x] as f64;
        }
    }
    let mean = (mean / (n * n) as f64) as f32;
    let mut re = vec![0.0f32; n * n];
    let mut im = vec![0.0f32; n * n];
    for y in 0..n {
        for x in 0..n {
            re[y * n + x] = (plane[(y0 + y) * stride + x0 + x] - mean) * window[x] * window[y];
        }
    }
    for y in 0..n {
        fft(&mut re[y * n..(y + 1) * n], &mut im[y * n..(y + 1) * n], tw);
    }
    let (mut cr, mut ci) = (vec![0.0f32; n], vec![0.0f32; n]);
    for x in 0..n {
        for y in 0..n {
            cr[y] = re[y * n + x];
            ci[y] = im[y * n + x];
        }
        fft(&mut cr, &mut ci, tw);
        for y in 0..n {
            re[y * n + x] = cr[y];
            im[y * n + x] = ci[y];
        }
    }
    re.iter().zip(&im).map(|(r, i)| r * r + i * i).collect()
}

/// Tile origins: a regular lattice of at most `max` tiles spread evenly over the image in both
/// directions (a flat "every k-th cell" walk would alias with the column count and sample only
/// some columns).
fn tile_origins(w: usize, h: usize, n: usize, max: usize) -> Vec<(usize, usize)> {
    let (cols, rows) = (w / n, h / n);
    if cols == 0 || rows == 0 {
        return Vec::new();
    }
    let take = (cols * rows).min(max.max(1));
    // Lattice of tc x tr tiles with tc / tr close to cols / rows and tc * tr <= take.
    let tc = (((take * cols) as f32 / rows as f32).sqrt().round() as usize).clamp(1, cols.min(take));
    let tr = (take / tc).clamp(1, rows);
    let (ox, oy) = ((w - cols * n) / 2, (h - rows * n) / 2);
    let mut v = Vec::with_capacity(tc * tr);
    for j in 0..tr {
        for i in 0..tc {
            // Centre of the i-th of tc equal bands, in grid cells.
            let (cx, cy) = ((2 * i + 1) * cols / (2 * tc), (2 * j + 1) * rows / (2 * tr));
            v.push((ox + cx.min(cols - 1) * n, oy + cy.min(rows - 1) * n));
        }
    }
    v
}

/// Display codes below / above which a pixel is not used for the noise estimate. The view
/// transform compresses shadows and (much more) highlights smoothly, so noise there is squeezed
/// by the local slope of the curve and looks cleaner than it is; ACES-like curves also approach
/// 1.0 without reaching it, so a `>= 1.0` clip test misses them. Above 0.80 the default ACES 2.0
/// SDR curve is in its shoulder (slope clearly below 1, falling towards 0 at 1.0); below 0.03 the
/// toe and the black clip take over. The limits are a trade-off: tighter ones also exclude the
/// mildly compressed part, looser ones let strongly squeezed (too clean) pixels in. A pixel
/// counts only if all of R, G, B (display codes) lie inside this range.
const USABLE_LO: f32 = 0.03;
const USABLE_HI: f32 = 0.80;

/// Fewer usable pixels than this: no noise estimate.
const MIN_USABLE: usize = 4096;

/// Start value of the noise estimate: quantile of the absolute Laplacian residual, mapped to
/// sigma through the standard-normal `z` with `P(|N| <= z) = q`, i.e. `z = Phi^-1((1 + q) / 2)`.
const START_QUANTILE: f32 = 0.1;
/// `z` for `q = 0.1`: `Phi^-1(0.55)`.
const START_Z: f32 = 0.125_661_3;
/// `z` for `q = 0.5` (the MAD constant 0.6745): `Phi^-1(0.75)`.
const MAD_Z: f32 = 0.674_489_8;
/// At most this many residuals are collected per channel (rows are skipped evenly beyond it).
const NOISE_SAMPLES: usize = 600_000;

/// Noise sigma (plane units) of one plane: quantile of `|Immerkaer residual|` over the whole
/// image, from pixels whose 3 x 3 neighbourhood is entirely usable (`inner`).
///
/// The Immerkaer mask `[1 -2 1; -2 4 -2; 1 -2 1]` removes smooth content and has an energy of
/// 36, so white noise of sigma `s` gives residuals of standard deviation `6 s`.
fn plane_noise(plane: &[f32], w: usize, h: usize, inner: &[bool]) -> Option<f32> {
    let step = ((w * h).div_ceil(NOISE_SAMPLES)).max(1);
    let mut res: Vec<f32> = (1..h.saturating_sub(1)).step_by(step).collect::<Vec<_>>().par_iter().flat_map_iter(|&y| {
        (1..w - 1).filter_map(move |x| {
            let i = y * w + x;
            if !inner[i] {
                return None;
            }
            let v = plane[i - w - 1] - 2.0 * plane[i - w] + plane[i - w + 1] - 2.0 * plane[i - 1] + 4.0 * plane[i]
                - 2.0 * plane[i + 1] + plane[i + w - 1] - 2.0 * plane[i + w] + plane[i + w + 1];
            Some(v.abs())
        })
    }).collect();
    if res.len() < MIN_USABLE.div_ceil(step) {
        return None;
    }
    res.sort_unstable_by(f32::total_cmp);
    // Gaussian start value from a low quantile (right for pure noise, too high with much detail).
    let at = |q: f32| res[(((res.len() - 1) as f32 * q.clamp(0.0, 1.0)).round()) as usize];
    let mut s = at(START_QUANTILE) / (6.0 * START_Z);
    for _ in 0..4 {
        // Residuals within 3 sigma of the current estimate (18 = 3 x the residual std of 6 s)
        // are the noise-like ones; edges and texture have larger residuals and are left out.
        // Their median (MAD / 0.6745) is the new sigma. 3 sigma of Gaussian noise holds 99.73 %,
        // so the median of that set sits at the 49.87 % quantile, 0.3 % low: negligible.
        let cut = (18.0 * s).max(1e-9);
        let below = res.partition_point(|v| *v <= cut);
        s = at(0.5 * below as f32 / res.len() as f32) / (6.0 * MAD_Z);
    }
    Some(s)
}

/// Noise sigma per channel (Y, Cb, Cr) in 10-bit codes.
fn noise(img: &DisplayImage, planes: &[Vec<f32>; 3]) -> [Option<f32>; 3] {
    let (w, h) = (img.width as usize, img.height as usize);
    // Pixels outside the range where the view transform passes noise through unchanged.
    let usable: Vec<bool> = img.rgb.as_chunks::<3>().0.iter().map(|p| p.iter().all(|v| *v > USABLE_LO && *v < USABLE_HI)).collect();
    // A residual needs its whole 3 x 3 neighbourhood usable.
    let mut inner = vec![false; w * h];
    if w >= 3 && h >= 3 {
        inner.par_chunks_mut(w).enumerate().skip(1).take(h - 2).for_each(|(y, row)| {
            for (x, out) in row.iter_mut().enumerate().take(w - 1).skip(1) {
                let i = y * w + x;
                *out = [i - w - 1, i - w, i - w + 1, i - 1, i, i + 1, i + w - 1, i + w, i + w + 1].iter().all(|&j| usable[j]);
            }
        });
    }
    std::array::from_fn(|c| plane_noise(&planes[c], w, h, &inner).map(|s| s * 1023.0))
}

/// Analyses `img` (display codes): radial spectra, noise and resolution. `None` when the image
/// is smaller than 32 x 32.
pub fn frequency(img: &DisplayImage, request: &FrequencyRequest) -> Option<FrequencyAnalysis> {
    let (w, h) = (img.width as usize, img.height as usize);
    if img.rgb.len() < w * h * 3 {
        return None;
    }
    let mut n = request.tile.max(32).next_power_of_two();
    while n > w.min(h) && n > 32 {
        n /= 2;
    }
    if n > w.min(h) {
        return None;
    }
    let planes = planes(img);
    let origins = tile_origins(w, h, n, request.max_tiles);
    let window: Vec<f32> = (0..n).map(|i| {
        let s = (std::f32::consts::PI * i as f32 / n as f32).sin();
        s * s
    }).collect();
    let window_energy: f32 = {
        let e1: f32 = window.iter().map(|v| v * v).sum();
        e1 * e1
    };
    let tw = twiddles(n);
    let bins = request.bins.max(4);
    // Which ring every spectrum cell falls in (None: DC or beyond Nyquist).
    let ring: Vec<Option<usize>> = (0..n * n).map(|i| {
        let fx = { let k = i % n; if k > n / 2 { k as f32 - n as f32 } else { k as f32 } } / n as f32;
        let fy = { let k = i / n; if k > n / 2 { k as f32 - n as f32 } else { k as f32 } } / n as f32;
        let f = (fx * fx + fy * fy).sqrt();
        (i != 0 && f <= 0.5).then(|| ((f / 0.5 * bins as f32) as usize).min(bins - 1))
    }).collect();
    let mut ring_cells = vec![0u32; bins];
    for r in ring.iter().flatten() {
        ring_cells[*r] += 1;
    }
    let mut luma_mean = None;
    let radial: [Vec<f32>; 3] = std::array::from_fn(|c| {
        let sum = origins.par_iter().map(|&(x, y)| tile_power(&planes[c], w, x, y, n, &window, &tw)).reduce(
            || vec![0.0f32; n * n],
            |mut a, b| {
                a.iter_mut().zip(&b).for_each(|(a, b)| *a += b);
                a
            },
        );
        let tiles = origins.len().max(1) as f32;
        let mean: Vec<f32> = sum.iter().map(|v| v / tiles / window_energy).collect();
        let mut rings = vec![0.0f64; bins];
        for (i, r) in ring.iter().enumerate() {
            if let Some(r) = r {
                rings[*r] += mean[i] as f64;
            }
        }
        let out = rings.iter().zip(&ring_cells).map(|(s, k)| if *k == 0 { 0.0 } else { ((s / *k as f64).sqrt() * 1023.0) as f32 }).collect();
        if c == 0 {
            luma_mean = Some(mean);
        }
        out
    });
    let noise = noise(img, &planes);
    let resolution = resolution(&radial[0], noise[0]);
    let spectrum = request.spectrum_2d.then(|| {
        let mean = luma_mean.unwrap_or_default();
        let mut log_amplitude = vec![0.0f32; n * n];
        for y in 0..n {
            for x in 0..n {
                let (sx, sy) = ((x + n / 2) % n, (y + n / 2) % n);
                log_amplitude[sy * n + sx] = (mean[y * n + x].sqrt() * 1023.0).max(1e-3).log10();
            }
        }
        Spectrum2d { size: n, log_amplitude }
    });
    Some(FrequencyAnalysis { width: img.width, height: img.height, tile: n, tiles: origins.len(), radial, noise, resolution, spectrum })
}

/// Quantisation floor (10-bit codes): a perfectly clean image still has the rounding noise of
/// its 8- to 10-bit source, so detail below this level is not counted as resolution.
const RESOLUTION_FLOOR: f32 = 0.3;

/// Highest ring whose (lightly smoothed) amplitude is at least twice the noise sigma, i.e.
/// signal power three times the noise power, as a share of Nyquist.
fn resolution(radial: &[f32], noise: Option<f32>) -> Option<f32> {
    let n = radial.len();
    if n == 0 {
        return None;
    }
    let floor = noise.unwrap_or(0.0).max(RESOLUTION_FLOOR);
    let smooth = |i: usize| {
        let lo = i.saturating_sub(1);
        let hi = (i + 1).min(n - 1);
        radial[lo..=hi].iter().sum::<f32>() / (hi - lo + 1) as f32
    };
    (0..n).rev().find(|&i| smooth(i) >= 2.0 * floor).map(|i| (i + 1) as f32 / n as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32, f: impl Fn(u32, u32) -> f32) -> DisplayImage {
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let v = f(x, y);
                rgb.extend([v, v, v]);
            }
        }
        DisplayImage { width: w, height: h, rgb }
    }

    /// Deterministic Gaussian noise (Box-Muller over a xorshift generator).
    fn gauss(seed: &mut u64) -> f32 {
        let mut u = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            ((*seed >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        };
        let (a, b) = (u(), u());
        ((-2.0 * a.ln()).sqrt() * (2.0 * std::f64::consts::PI * b).cos()) as f32
    }

    fn noisy(w: u32, h: u32, sigma_codes: f32, base: impl Fn(u32, u32) -> f32) -> DisplayImage {
        let mut seed = 0x9e3779b97f4a7c15u64;
        let noise: Vec<f32> = (0..w * h).map(|_| gauss(&mut seed) * sigma_codes / 1023.0).collect();
        image(w, h, |x, y| base(x, y) + noise[(y * w + x) as usize])
    }

    #[test]
    fn fft_matches_a_direct_dft() {
        let n = 16;
        let x: Vec<f32> = (0..n).map(|i| ((i * 7 % 5) as f32 - 2.0) * 0.3 + (i as f32 * 0.4).sin()).collect();
        let (mut re, mut im) = (x.clone(), vec![0.0; n]);
        fft(&mut re, &mut im, &twiddles(n));
        for k in 0..n {
            let (mut r, mut i) = (0.0f64, 0.0f64);
            for (t, v) in x.iter().enumerate() {
                let a = -2.0 * std::f64::consts::PI * (k * t) as f64 / n as f64;
                r += *v as f64 * a.cos();
                i += *v as f64 * a.sin();
            }
            assert!((re[k] as f64 - r).abs() < 1e-4 && (im[k] as f64 - i).abs() < 1e-4, "bin {k}");
        }
    }

    #[test]
    fn white_noise_reads_its_sigma_flat_across_the_spectrum_and_in_the_noise_estimate() {
        let img = noisy(1024, 768, 4.0, |_, _| 0.5);
        let a = frequency(&img, &FrequencyRequest::default()).unwrap();
        let y = &a.radial[0];
        // Skip the lowest rings (few cells, window leakage of the mean removal).
        for (i, v) in y.iter().enumerate().skip(4) {
            assert!((v - 4.0).abs() < 0.4, "ring {i}: {v}");
        }
        let n = a.noise[0].unwrap();
        assert!((n - 4.0).abs() < 0.4, "noise {n}");
        // Grey: no chroma noise.
        assert!(a.noise[1].unwrap() < 0.05 && a.noise[2].unwrap() < 0.05, "{:?}", a.noise);
        // Pure noise has no detail above itself.
        assert!(a.resolution.is_none_or(|r| r < 0.1), "{:?}", a.resolution);
    }

    #[test]
    fn edges_do_not_inflate_the_noise_estimate() {
        // Hard checker of 64 px cells plus noise of 2 codes: most blocks are flat.
        let img = noisy(1024, 1024, 2.0, |x, y| if (x / 64 + y / 64) % 2 == 0 { 0.25 } else { 0.75 });
        let n = frequency(&img, &FrequencyRequest::default()).unwrap().noise[0].unwrap();
        assert!((n - 2.0).abs() < 0.25, "noise {n}");
    }

    /// "Dead leaves": overlapping squares of random grey with hard edges. Like a photo it has flat
    /// areas (no noise reading) and edges with detail up to Nyquist (a 1/f spectrum).
    fn dead_leaves(size: u32) -> Vec<f32> {
        let mut seed = 11u64;
        let mut u = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f32 / (1u64 << 53) as f32
        };
        let mut px = vec![0.5f32; (size * size) as usize];
        for _ in 0..3000 {
            let r = 2.0 + 60.0 * u() * u();
            let (cx, cy, v) = (u() * size as f32, u() * size as f32, 0.2 + 0.6 * u());
            let (x0, x1) = (((cx - r).max(0.0)) as u32, ((cx + r).min(size as f32)) as u32);
            let (y0, y1) = (((cy - r).max(0.0)) as u32, ((cy + r).min(size as f32)) as u32);
            for y in y0..y1 {
                for x in x0..x1 {
                    px[(y * size + x) as usize] = v;
                }
            }
        }
        px
    }

    /// Separable Gaussian blur (edges clamped).
    fn gaussian(px: &[f32], size: u32, sigma: f32) -> Vec<f32> {
        let r = (sigma * 4.0).ceil() as i32;
        let k: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
        let ks: f32 = k.iter().sum();
        let n = size as i32;
        let pass = |src: &[f32], horizontal: bool| -> Vec<f32> {
            let mut out = vec![0.0; src.len()];
            for y in 0..n {
                for x in 0..n {
                    let mut s = 0.0;
                    for (j, w) in k.iter().enumerate() {
                        let d = j as i32 - r;
                        let (sx, sy) = if horizontal { ((x + d).clamp(0, n - 1), y) } else { (x, (y + d).clamp(0, n - 1)) };
                        s += w * src[(sy * n + sx) as usize];
                    }
                    out[(y * n + x) as usize] = s / ks;
                }
            }
            out
        };
        pass(&pass(px, true), false)
    }

    #[test]
    fn blur_moves_the_resolution_down_and_sharp_detail_reaches_nyquist() {
        let size = 512;
        let leaves = dead_leaves(size);
        let sharp = frequency(&image(size, size, |x, y| leaves[(y * size + x) as usize]), &FrequencyRequest::default()).unwrap();
        assert!(sharp.noise[0].unwrap() < 0.2, "flat areas read no noise: {:?}", sharp.noise);
        let rs = sharp.resolution.unwrap();
        assert!(rs > 0.9, "sharp {rs}");
        // Gaussian of 2 px: its response falls to 1 % at about 0.24 cycles per pixel (half Nyquist).
        let soft = gaussian(&leaves, size, 2.0);
        let blurred = frequency(&image(size, size, |x, y| soft[(y * size + x) as usize]), &FrequencyRequest::default()).unwrap();
        let rb = blurred.resolution.unwrap();
        assert!(rb > 0.2 && rb < 0.6, "blurred {rb}");
        let last = blurred.radial[0].len() - 2;
        assert!(blurred.radial[0][last] < sharp.radial[0][last] * 0.05, "{} vs {}", blurred.radial[0][last], sharp.radial[0][last]);
        // Noise on top of the blurred image: the floor rises to the noise and the resolution
        // still ends where the detail drowns, not at Nyquist.
        let mut seed = 5u64;
        let noisy_soft: Vec<f32> = soft.iter().map(|v| v + gauss(&mut seed) * 3.0 / 1023.0).collect();
        let n = frequency(&image(size, size, |x, y| noisy_soft[(y * size + x) as usize]), &FrequencyRequest::default()).unwrap();
        assert!((n.noise[0].unwrap() - 3.0).abs() < 0.4, "{:?}", n.noise);
        assert!((n.radial[0][last] - 3.0).abs() < 0.6, "floor {}", n.radial[0][last]);
        let rn = n.resolution.unwrap();
        assert!(rn < rb + 0.05, "noisy {rn} vs clean {rb}");
    }

    #[test]
    fn tiles_are_distinct_inside_the_image_and_cover_every_column() {
        for (w, h, n, max) in [(2560, 1707, 256, 48), (1024, 768, 256, 48), (4096, 2560, 256, 48), (512, 512, 256, 3), (300, 300, 256, 48)] {
            let o = tile_origins(w, h, n, max);
            assert!(!o.is_empty() && o.len() <= max);
            let mut d = o.clone();
            d.sort();
            d.dedup();
            assert_eq!(d.len(), o.len(), "{w}x{h}: duplicates");
            assert!(o.iter().all(|&(x, y)| x + n <= w && y + n <= h));
            let cols: std::collections::BTreeSet<_> = o.iter().map(|p| p.0).collect();
            assert!(cols.len() >= (w / n).min(4), "{w}x{h}: columns {cols:?}");
        }
        assert!(tile_origins(100, 100, 256, 48).is_empty());
    }

    #[test]
    fn clipped_pixels_are_ignored() {
        // Left half clipped to black (noise lost), right half grey with 3 codes of noise.
        let img = noisy(512, 512, 3.0, |x, _| if x < 256 { -1.0 } else { 0.5 });
        let n = frequency(&img, &FrequencyRequest::default()).unwrap().noise[0].unwrap();
        assert!((n - 3.0).abs() < 0.35, "noise {n}");
        // Left half squeezed into the highlight roll-off (never reaching 1.0, noise nearly gone):
        // a `>= 1.0` test would not catch it.
        let squeezed = |v: f32| 0.97 + 0.02 * (v - 0.97) / 0.03;
        let img = noisy(512, 512, 3.0, |x, _| if x < 256 { 0.97 } else { 0.5 });
        let img = DisplayImage { rgb: img.rgb.iter().map(|&v| if v > 0.9 { squeezed(v).min(0.9999) } else { v }).collect(), ..img };
        let n = frequency(&img, &FrequencyRequest::default()).unwrap().noise[0].unwrap();
        assert!((n - 3.0).abs() < 0.35, "noise {n}");
    }

    /// Std of Y, Cb, Cr (10-bit codes) for independent R, G, B noise of `s` codes each.
    fn ycc_sigmas(s: f32) -> [f32; 3] {
        let kg = 1.0 - KR - KB;
        [
            s * (KR * KR + kg * kg + KB * KB).sqrt(),
            s * (KR * KR + kg * kg + (1.0 - KB).powi(2)).sqrt() / (2.0 * (1.0 - KB)),
            s * ((1.0 - KR).powi(2) + kg * kg + KB * KB).sqrt() / (2.0 * (1.0 - KR)),
        ]
    }

    fn rgb_noise(w: u32, h: u32, s: f32, base: impl Fn(u32, u32) -> f32) -> DisplayImage {
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let b = base(x, y);
                rgb.extend([0, 1, 2].map(|_| b + gauss(&mut seed) * s / 1023.0));
            }
        }
        DisplayImage { width: w, height: h, rgb }
    }

    #[test]
    fn noise_estimate_matches_known_sigma_in_y_cb_cr() {
        for s in [2.0f32, 5.0, 12.0] {
            let a = frequency(&rgb_noise(1024, 768, s, |_, _| 0.45), &FrequencyRequest::default()).unwrap();
            for (c, want) in ycc_sigmas(s).into_iter().enumerate() {
                let got = a.noise[c].unwrap();
                assert!((got - want).abs() < 0.05 * want, "sigma {s} channel {c}: {got} vs {want}");
            }
        }
    }

    #[test]
    fn noise_estimate_agrees_with_the_flat_end_of_the_spectrum() {
        // The user-visible mismatch: floor of the curve vs the noise readout.
        for s in [3.0f32, 8.0, 16.0] {
            let a = frequency(&rgb_noise(1024, 768, s, |_, _| 0.45), &FrequencyRequest::default()).unwrap();
            for c in 0..3 {
                let r = &a.radial[c];
                let tail = r[r.len() - 10..].iter().sum::<f32>() / 10.0;
                let n = a.noise[c].unwrap();
                assert!((n - tail).abs() < 0.1 * tail, "sigma {s} channel {c}: noise {n} vs tail {tail}");
            }
        }
    }

    #[test]
    fn texture_does_not_inflate_the_noise_estimate() {
        let size = 512;
        let leaves = dead_leaves(size);
        for s in [3.0f32, 8.0] {
            let mut seed = 77u64;
            let px: Vec<f32> = leaves.iter().map(|v| v + gauss(&mut seed) * s / 1023.0).collect();
            let a = frequency(&image(size, size, |x, y| px[(y * size + x) as usize]), &FrequencyRequest::default()).unwrap();
            let n = a.noise[0].unwrap();
            assert!((n - s).abs() < 0.15 * s, "sigma {s}: noise {n}");
        }
    }

    #[test]
    fn compressed_highlights_do_not_lower_the_noise_estimate() {
        // Linear ramp from 0.1 to 3.0 (scene-like, far beyond 1) plus 6 codes of noise, then a
        // shoulder that starts at 0.75 and approaches 1 without reaching it. Three quarters of the
        // image sit in the squeezed range where the noise is attenuated by the curve's slope.
        let shoulder = |x: f32| if x <= 0.75 { x } else { let u = (x - 0.75) / 0.25; 0.75 + 0.25 * u / (1.0 + u) };
        let s = 6.0;
        let (w, h) = (1024u32, 512u32);
        let img = noisy(w, h, s, |x, _| 0.1 + 2.9 * x as f32 / w as f32);
        let compressed = DisplayImage { rgb: img.rgb.iter().map(|&v| shoulder(v)).collect(), ..img };
        let n = frequency(&compressed, &FrequencyRequest::default()).unwrap().noise[0].unwrap();
        assert!(n > 0.85 * s && n < 1.1 * s, "noise {n} vs {s}");
        // Reference: only the uncompressed left quarter.
        let left = noisy(256, h, s, |x, _| 0.1 + 2.9 * x as f32 / w as f32);
        let r = frequency(&left, &FrequencyRequest::default()).unwrap().noise[0].unwrap();
        assert!(n > 0.85 * r, "noise {n} vs uncompressed {r}");
    }

    #[test]
    fn chroma_noise_is_separate_from_luma_noise() {
        // Noise only in the colour difference: R and B move against each other, luma stays flat.
        let mut seed = 3u64;
        let (w, h) = (512u32, 512u32);
        let mut rgb = Vec::new();
        for _ in 0..w * h {
            let d = gauss(&mut seed) * 6.0 / 1023.0;
            let (r, b) = (0.5 + d, 0.5 - d * KR / KB);
            rgb.extend([r, 0.5, b]);
        }
        let a = frequency(&DisplayImage { width: w, height: h, rgb }, &FrequencyRequest::default()).unwrap();
        assert!(a.noise[0].unwrap() < 0.1, "luma {:?}", a.noise);
        assert!(a.noise[1].unwrap() > 3.0 && a.noise[2].unwrap() > 1.0, "chroma {:?}", a.noise);
    }

    #[test]
    fn a_line_pattern_shows_up_as_a_peak_in_the_2d_spectrum() {
        // Vertical stripes with a period of 8 px: energy at fx = +-1/8, fy = 0.
        let img = image(256, 256, |x, _| 0.5 + 0.25 * (2.0 * std::f32::consts::PI * x as f32 / 8.0).sin());
        let a = frequency(&img, &FrequencyRequest::default()).unwrap();
        let s = a.spectrum.unwrap();
        let c = s.size / 2;
        let at = |fx: isize, fy: isize| s.log_amplitude[(c as isize + fy) as usize * s.size + (c as isize + fx) as usize];
        let k = (s.size / 8) as isize;
        assert!(at(k, 0) > at(0, k) + 3.0 && at(-k, 0) > at(k, k) + 3.0, "{} {}", at(k, 0), at(0, k));
    }

    #[test]
    fn small_images_shrink_the_tile_and_tiny_ones_are_refused() {
        let a = frequency(&image(100, 80, |x, _| x as f32 / 100.0), &FrequencyRequest::default()).unwrap();
        assert_eq!(a.tile, 64);
        assert!(frequency(&image(20, 20, |_, _| 0.5), &FrequencyRequest::default()).is_none());
    }
}
