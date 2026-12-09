//! Help > Open demo images: three synthetic test pictures in linear ACEScg with values above 1.0
//! (port of the egui app's `testimages.rs`). The Slint app reads pictures from files only, so they
//! are written once as 32-bit float TIFF (linear Rec.709, which the rendered-file loader reads as
//! such) into a folder of the data directory, and the demo project's Source points at that folder.

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use image::ImageEncoder;
use rawgraph_core::color::{acescg_to_rec709, to_f32};
use rawgraph_core::ImageBuf;

pub const WIDTH: u32 = 1920;
pub const HEIGHT: u32 = 1280;

/// Display names of the demo images, in order (also their file names, plus `.tif`).
pub const NAMES: [&str; 3] = ["Colour bars and ramp", "Gradient and highlight", "Scene"];

/// File name of demo image `index`.
pub fn file_name(index: usize) -> String {
    format!("{} {}.tif", index + 1, NAMES[index.min(NAMES.len() - 1)])
}

/// Generates test image `index` (0, 1 or 2) at 1920x1280, linear ACEScg.
pub fn generate(index: usize) -> ImageBuf {
    generate_sized(index, WIDTH, HEIGHT)
}

pub fn generate_sized(index: usize, w: u32, h: u32) -> ImageBuf {
    let mut data = vec![0.0f32; w as usize * h as usize * 4];
    for (y, row) in data.chunks_exact_mut(w as usize * 4).enumerate() {
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let rgb = match index {
                0 => bars(x as u32, y as u32, w, h),
                1 => gradient(x as u32, y as u32, w, h),
                _ => scene(x as u32, y as u32, w, h),
            };
            px[..3].copy_from_slice(&rgb);
            px[3] = 1.0;
        }
    }
    ImageBuf::from_rgba(w, h, data).expect("buffer length matches the dimensions")
}

/// RGB samples of `img` converted from ACEScg to linear Rec.709 (what a float TIFF holds).
pub fn to_rec709_rgb(img: &ImageBuf) -> Vec<f32> {
    let m = to_f32(&acescg_to_rec709());
    let mut out = Vec::with_capacity(img.width() as usize * img.height() as usize * 3);
    for px in img.data().as_chunks::<4>().0 {
        for row in &m {
            out.push(row[0] * px[0] + row[1] * px[1] + row[2] * px[2]);
        }
    }
    out
}

/// Writes the demo images into `dir` (only the missing ones; an existing file is kept) and
/// returns the folder. Runs off the UI thread (about 90 MB of float TIFF the first time).
pub fn write_all(dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    for i in 0..NAMES.len() {
        let path = dir.join(file_name(i));
        if path.is_file() {
            continue;
        }
        let img = generate(i);
        let rgb = to_rec709_rgb(&img);
        let tmp = path.with_extension("tif.part");
        write_tiff(&tmp, img.width(), img.height(), &rgb).map_err(|e| format!("Cannot write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("Cannot write {}: {e}", path.display()))?;
    }
    Ok(dir.to_path_buf())
}

fn write_tiff(path: &Path, w: u32, h: u32, rgb: &[f32]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut writer = BufWriter::new(file);
    let bytes: Vec<u8> = rgb.iter().flat_map(|v| v.to_ne_bytes()).collect();
    image::codecs::tiff::TiffEncoder::new(&mut writer).write_image(&bytes, w, h, image::ExtendedColorType::Rgb32F).map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())
}

fn bars(x: u32, y: u32, w: u32, h: u32) -> [f32; 3] {
    const BARS: [[f32; 3]; 8] = [
        [0.8, 0.8, 0.8],
        [0.8, 0.8, 0.0],
        [0.0, 0.8, 0.8],
        [0.0, 0.8, 0.0],
        [0.8, 0.0, 0.8],
        [0.8, 0.0, 0.0],
        [0.0, 0.0, 0.8],
        [0.0, 0.0, 0.0],
    ];
    let u = x as f32 / w as f32;
    let v = y as f32 / h as f32;
    if v < 0.6 {
        BARS[((u * 8.0) as usize).min(7)]
    } else if v < 0.8 {
        // Ten-step grey wedge: 18 % grey scaled by powers of two, up to +4 stops.
        let step = ((u * 10.0) as i32).min(9);
        let g = 0.18 * 2f32.powi(step - 5);
        [g, g, g]
    } else {
        // Smooth linear ramp 0..2 with a fine tick every 1/16.
        let g = 2.0 * u;
        let tick = if (u * 16.0).fract() < 0.004 && v < 0.85 { 0.0 } else { 1.0 };
        [g * tick, g * tick, g * tick]
    }
}

fn gradient(x: u32, y: u32, w: u32, h: u32) -> [f32; 3] {
    let u = x as f32 / w as f32;
    let v = y as f32 / h as f32;
    let r = 0.04 + 0.9 * u * (1.0 - 0.5 * v);
    let g = 0.04 + 0.75 * v * (0.4 + 0.6 * u);
    let b = 0.04 + 0.9 * (1.0 - u) * (0.4 + 0.6 * v);
    // Bright specular-like highlight reaching about 4.0.
    let (dx, dy) = ((u - 0.7) * 1.5, v - 0.35);
    let s = 3.2 * (-(dx * dx + dy * dy) / (2.0 * 0.06 * 0.06)).exp();
    [r + s * 1.0, g + s * 0.92, b + s * 0.78]
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn scene(x: u32, y: u32, w: u32, h: u32) -> [f32; 3] {
    let u = x as f32 / w as f32;
    let v = y as f32 / h as f32;
    const HORIZON: f32 = 0.52;

    // Sky with a sun glow and a clipped sun disc.
    if v < HORIZON {
        let t = (v / HORIZON).powf(1.6);
        let mut c = lerp3([0.04, 0.10, 0.42], [0.55, 0.66, 0.85], t);
        let (dx, dy) = ((u - 0.78) * 1.5, v - 0.22);
        let d2 = dx * dx + dy * dy;
        let glow = 1.8 * (-d2 / 0.012).exp();
        let disc = if d2 < 0.0009 { 6.0 } else { 0.0 };
        c[0] += glow * 1.0 + disc;
        c[1] += glow * 0.8 + disc * 0.9;
        c[2] += glow * 0.45 + disc * 0.6;

        // A skyline of buildings with fine window grids.
        let bx = (u * 40.0) as u32;
        let height = 0.10 + 0.22 * hash01(bx);
        if v > HORIZON - height {
            let window = (x / 5 + y / 5).is_multiple_of(2) && x % 12 < 8 && y % 14 < 9;
            let lit = hash01(bx * 31 + x / 12 + (y / 14) * 97) > 0.55;
            return if window && lit { [0.9, 0.7, 0.35] } else if window { [0.04, 0.05, 0.07] } else { [0.07, 0.07, 0.09] };
        }
        return c;
    }

    // Ground: grass fading into a fine checkered pavement at the bottom.
    let gv = (v - HORIZON) / (1.0 - HORIZON);
    if gv > 0.62 {
        let cell = ((x / 6) + (y / 6)).is_multiple_of(2);
        let base = if cell { [0.55, 0.52, 0.48] } else { [0.10, 0.09, 0.09] };
        // Strong detail in the lower third; single-pixel lines add the finest detail.
        let line = x.is_multiple_of(48) || y.is_multiple_of(48);
        return if line { [1.4, 1.4, 1.4] } else { base };
    }
    let mut c = lerp3([0.05, 0.16, 0.04], [0.12, 0.26, 0.07], gv);

    // Coloured patches on the lawn.
    let patches: [([f32; 4], [f32; 3]); 5] = [
        ([0.06, 0.10, 0.62, 0.78], [0.65, 0.03, 0.03]),
        ([0.22, 0.36, 0.62, 0.78], [0.80, 0.62, 0.04]),
        ([0.38, 0.52, 0.62, 0.78], [0.03, 0.12, 0.70]),
        ([0.54, 0.68, 0.62, 0.78], [0.46, 0.25, 0.18]),
        ([0.70, 0.84, 0.62, 0.78], [1.8, 1.8, 1.7]),
    ];
    for ([x0, x1, y0, y1], col) in patches {
        if u >= x0 && u < x1 && v >= y0 && v < y1 {
            c = col;
        }
    }
    // Fine vertical blades.
    if x.is_multiple_of(7) {
        c[1] *= 1.25;
    }
    c
}

/// Deterministic pseudo-random value in 0..1.
fn hash01(n: u32) -> f32 {
    let mut h = n.wrapping_mul(0x9E37_79B1) ^ 0x85EB_CA6B;
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h & 0xFFFF) as f32 / 65535.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_images_with_expected_sizes() {
        for i in 0..3 {
            let img = generate_sized(i, 192, 128);
            assert_eq!((img.width(), img.height()), (192, 128));
        }
        assert_eq!((WIDTH, HEIGHT), (1920, 1280));
    }

    #[test]
    fn values_above_one_and_no_nan() {
        for i in 0..3 {
            let img = generate(i);
            let mut max = 0.0f32;
            for v in img.data() {
                assert!(v.is_finite(), "image {i} contains a non-finite value");
                max = max.max(*v);
            }
            assert!(max > 1.0, "image {i} must contain scene-referred values above 1.0, max {max}");
        }
        let hi = generate(1).data().iter().cloned().fold(0.0f32, f32::max);
        assert!(hi > 3.5 && hi < 6.0, "highlight should reach about 4, got {hi}");
    }

    #[test]
    fn file_names_are_numbered_and_distinct() {
        let names: Vec<String> = (0..3).map(file_name).collect();
        assert_eq!(names[0], "1 Colour bars and ramp.tif");
        assert!(names.iter().all(|n| rawgraph_io::is_supported(Path::new(n))), "the Source must pick them up");
        assert_eq!(names.iter().collect::<std::collections::HashSet<_>>().len(), 3);
    }

    #[test]
    fn rec709_conversion_keeps_grey_grey_and_highlights_above_one() {
        let grey = ImageBuf::from_rgba(1, 1, vec![2.0, 2.0, 2.0, 1.0]).unwrap();
        let rgb = to_rec709_rgb(&grey);
        assert_eq!(rgb.len(), 3);
        for v in &rgb {
            assert!((v - 2.0).abs() < 0.02, "{rgb:?}");
        }
    }

    #[test]
    fn written_files_load_back_as_float_pictures() {
        let dir = tempfile::tempdir().unwrap();
        let img = generate_sized(1, 64, 40);
        let path = dir.path().join("x.tif");
        write_tiff(&path, 64, 40, &to_rec709_rgb(&img)).unwrap();
        let loaded = rawgraph_io::load(&path, None).unwrap();
        assert_eq!((loaded.image.width(), loaded.image.height()), (64, 40));
        assert!(loaded.image.data().iter().any(|v| *v > 1.0), "values above 1.0 survive the file");
    }
}
