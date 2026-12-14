//! Closed-eye detection from MediaPipe face landmarks (Face Mesh V2, 478 points, Apache-2.0).
//!
//! No small open / closed-eye classifier with a clearly permissive licence and a known file was
//! found, so the openness is computed from the landmarks: the eye aspect ratio
//! `EAR = (|p2 - p6| + |p3 - p5|) / (2 |p1 - p4|)` of the six eye-contour points of each eye
//! (Soukupova and Cech, 2016). Both eyes below [`CLOSED_EAR`] = 0.2 count the face as "eyes closed".
//!
//! Input `input_12` 1x256x256x3 (NHWC, RGB, 0..1): a square crop around the face, rolled so the eyes
//! are level (angle from the YuNet eye landmarks), side = [`CROP_SCALE`] x the larger box side.
//! Outputs `Identity` (1x1x1x1434 = 478 x (x, y, z) in crop pixels) and `Identity_1` (face presence
//! logit). Faces with an eye distance below [`MIN_EYE_DISTANCE`] px in the analysed picture are
//! skipped (their eyes are only a few pixels tall): they never count as closed.
#![cfg_attr(not(feature = "depth-model"), allow(dead_code))]

use super::face::Face;
use super::Picture;
use crate::onnx::{ModelError, ModelSpec};
#[cfg(feature = "depth-model")]
use crate::CancelToken;

/// MediaPipe Face Landmarker landmarks detector (Apache-2.0, (c) Google), ONNX conversion by
/// `naklitechie`, pinned revision `575c33816c840c5b156398adb485e4f8d138adc2`; size and SHA-256 from
/// the Hugging Face file listing (`lfs.oid`), the card names the same SHA-256.
pub const FACE_LANDMARKS: ModelSpec = ModelSpec {
    id: "mediapipe-face-landmarks",
    name: "MediaPipe face landmarks (eyes)",
    license: "Apache-2.0",
    url: "https://huggingface.co/naklitechie/face-landmarks-onnx/resolve/575c33816c840c5b156398adb485e4f8d138adc2/face_landmarks.onnx",
    file_name: "mediapipe-face-landmarks-575c338.onnx",
    size: 4_920_995,
    sha256: "f38c3321ceffbc9e95103480ad38cc3f52e7e1bde2bcee7cd9355d0b9138ac0c",
};

pub const MODEL: ModelSpec = FACE_LANDMARKS;

pub const SIDE: usize = 256;
pub const POINTS: usize = 478;
/// Crop side as a multiple of the larger side of the detected box.
pub const CROP_SCALE: f32 = 1.5;
/// Eye aspect ratio below which an eye is closed.
pub const CLOSED_EAR: f32 = 0.2;
/// Faces with a smaller distance between the eye centres (px of the analysed picture) are skipped.
pub const MIN_EYE_DISTANCE: f32 = 40.0;
/// Face presence below this probability: the crop is not a face, the face is not judged.
const MIN_PRESENCE: f32 = 0.5;

/// Mesh indices p1..p6 (outer corner, two upper lid, inner corner, two lower lid) of both eyes.
pub const EYE_A: [usize; 6] = [33, 160, 158, 133, 153, 144];
pub const EYE_B: [usize; 6] = [362, 385, 387, 263, 373, 380];

/// Position and roll of the crop of one face.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crop {
    pub cx: f32,
    pub cy: f32,
    pub side: f32,
    /// Radians; the crop's x axis points along the eye line.
    pub angle: f32,
}

impl Crop {
    pub fn of(face: &Face) -> Crop {
        let (a, b) = (face.landmarks[0], face.landmarks[1]);
        Crop {
            cx: (face.bbox[0] + face.bbox[2]) / 2.0,
            cy: (face.bbox[1] + face.bbox[3]) / 2.0,
            side: face.width().max(face.height()).max(1.0) * CROP_SCALE,
            angle: (b[1] - a[1]).atan2(b[0] - a[0]),
        }
    }

    /// Picture position of the crop position (`px`, `py`) in 0..SIDE (fractional pixel edges).
    pub fn to_picture(&self, px: f32, py: f32) -> [f32; 2] {
        let (u, v) = ((px / SIDE as f32 - 0.5) * self.side, (py / SIDE as f32 - 0.5) * self.side);
        let (s, c) = self.angle.sin_cos();
        [self.cx + u * c - v * s, self.cy + u * s + v * c]
    }
}

/// Bilinear sample of an interleaved RGB8 picture at (`x`, `y`) (pixel centres at +0.5), clamped to the edge.
fn sample(rgb: &[u8], w: usize, h: usize, x: f32, y: f32) -> [f32; 3] {
    let fx = (x - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (y - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (fx as usize, fy as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let at = |xx: usize, yy: usize, c: usize| f32::from(rgb[(yy * w + xx) * 3 + c]);
    let mut out = [0.0_f32; 3];
    for (c, o) in out.iter_mut().enumerate() {
        let top = at(x0, y0, c) * (1.0 - tx) + at(x1, y0, c) * tx;
        let bottom = at(x0, y1, c) * (1.0 - tx) + at(x1, y1, c) * tx;
        *o = (top * (1.0 - ty) + bottom * ty) / 255.0;
    }
    out
}

/// NHWC 256 x 256 x 3 model input (0..1) of the rolled crop around a face.
pub fn crop_input(picture: &Picture, crop: &Crop) -> Vec<f32> {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let mut out = Vec::with_capacity(SIDE * SIDE * 3);
    if w == 0 || h == 0 || picture.rgb.len() != w * h * 3 {
        out.resize(SIDE * SIDE * 3, 0.0);
        return out;
    }
    for y in 0..SIDE {
        for x in 0..SIDE {
            let [sx, sy] = crop.to_picture(x as f32 + 0.5, y as f32 + 0.5);
            out.extend_from_slice(&sample(&picture.rgb, w, h, sx, sy));
        }
    }
    out
}

fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// Eye aspect ratio of the eye whose contour points are `idx` in `points` (x, y per point); infinite for
/// missing points or a degenerate eye (never closed).
pub fn ear(points: &[[f32; 2]], idx: [usize; 6]) -> f32 {
    let Some(p) = idx.iter().map(|i| points.get(*i).copied()).collect::<Option<Vec<[f32; 2]>>>() else { return f32::INFINITY };
    let width = dist(p[0], p[3]);
    if !width.is_finite() || width < 1e-3 {
        return f32::INFINITY;
    }
    (dist(p[1], p[5]) + dist(p[2], p[4])) / (2.0 * width)
}

/// Both eyes of the face are closed.
pub fn both_closed(points: &[[f32; 2]]) -> bool {
    ear(points, EYE_A) < CLOSED_EAR && ear(points, EYE_B) < CLOSED_EAR
}

/// Splits the flat landmark output into (x, y) points (z dropped); `None` when the size is wrong or
/// a value is not finite.
pub fn parse_points(flat: &[f32]) -> Option<Vec<[f32; 2]>> {
    if flat.len() != POINTS * 3 || flat.iter().any(|v| !v.is_finite()) {
        return None;
    }
    Some(flat.as_chunks::<3>().0.iter().map(|p| [p[0], p[1]]).collect())
}

/// Whether a face is big enough for its eye state to be judged.
pub fn judged(face: &Face) -> bool {
    face.eye_distance() >= MIN_EYE_DISTANCE
}

/// Number of judged faces whose eyes are both closed.
#[cfg(feature = "depth-model")]
pub fn count_closed(picture: &Picture, faces: &[Face], cancel: &CancelToken, pause: &dyn Fn()) -> Result<u16, ModelError> {
    let mut closed = 0_u16;
    for face in faces.iter().filter(|f| judged(f)) {
        pause();
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let crop = Crop::of(face);
        let out = super::run_named(&MODEL, cancel, [1, SIDE, SIDE, 3], crop_input(picture, &crop))?;
        let by_name = |n: &str, i: usize| out.iter().find(|(name, _)| name == n).or_else(|| out.get(i)).map(|(_, d)| d.as_slice());
        let (Some(flat), Some(presence)) = (by_name("Identity", 0), by_name("Identity_1", 1)) else { continue };
        let logit = presence.first().copied().unwrap_or(f32::NEG_INFINITY);
        if 1.0 / (1.0 + (-logit).exp()) < MIN_PRESENCE {
            continue;
        }
        let Some(local) = parse_points(flat) else { continue };
        let points: Vec<[f32; 2]> = local.iter().map(|p| crop.to_picture(p[0], p[1])).collect();
        if both_closed(&points) {
            closed = closed.saturating_add(1);
        }
    }
    Ok(closed)
}

/// Without the `depth-model` feature there is nothing to run (the batch has already failed).
#[cfg(not(feature = "depth-model"))]
pub fn count_closed(_picture: &Picture, _faces: &[Face], _cancel: &crate::CancelToken, _pause: &dyn Fn()) -> Result<u16, ModelError> {
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mesh whose two eyes have a corner distance of 30 and a lid opening of `open`.
    fn mesh(open_a: f32, open_b: f32) -> Vec<[f32; 2]> {
        let mut pts = vec![[0.0_f32; 2]; POINTS];
        for (idx, open, x0) in [(EYE_A, open_a, 100.0), (EYE_B, open_b, 200.0)] {
            pts[idx[0]] = [x0, 50.0];
            pts[idx[3]] = [x0 + 30.0, 50.0];
            pts[idx[1]] = [x0 + 10.0, 50.0 - open / 2.0];
            pts[idx[2]] = [x0 + 20.0, 50.0 - open / 2.0];
            pts[idx[5]] = [x0 + 10.0, 50.0 + open / 2.0];
            pts[idx[4]] = [x0 + 20.0, 50.0 + open / 2.0];
        }
        pts
    }

    fn face(a: [f32; 2], b: [f32; 2]) -> Face {
        Face { score: 0.9, bbox: [100.0, 100.0, 200.0, 220.0], landmarks: [a, b, [0.0; 2], [0.0; 2], [0.0; 2]] }
    }

    #[test]
    fn model_pin_is_the_documented_revision() {
        assert!(MODEL.url.contains("575c33816c840c5b156398adb485e4f8d138adc2") && MODEL.url.ends_with("face_landmarks.onnx"));
        assert_eq!((MODEL.size, MODEL.license), (4_920_995, "Apache-2.0"));
        assert_eq!(MODEL.sha256.len(), 64);
    }

    #[test]
    fn ear_is_opening_over_width() {
        // Opening 12 over width 30: (12 + 12) / (2 * 30) = 0.4.
        let pts = mesh(12.0, 3.0);
        assert!((ear(&pts, EYE_A) - 0.4).abs() < 1e-5);
        assert!((ear(&pts, EYE_B) - 0.1).abs() < 1e-5);
        assert_eq!(ear(&pts[..10], EYE_A), f32::INFINITY, "missing points");
        assert_eq!(ear(&[[1.0, 1.0]; POINTS], EYE_A), f32::INFINITY, "degenerate eye");
    }

    #[test]
    fn a_face_is_closed_only_when_both_eyes_are() {
        assert!(both_closed(&mesh(2.0, 3.0)));
        assert!(!both_closed(&mesh(12.0, 3.0)), "one eye open (wink)");
        assert!(!both_closed(&mesh(12.0, 12.0)));
        assert!(!both_closed(&mesh(6.6, 2.0)), "EAR 0.22 is open");
        assert!(!both_closed(&[]), "no landmarks: never closed");
    }

    #[test]
    fn small_faces_are_not_judged() {
        assert!(judged(&face([100.0, 100.0], [140.0, 100.0])));
        assert!(!judged(&face([100.0, 100.0], [139.0, 100.0])));
        assert!(judged(&face([0.0, 0.0], [30.0, 30.0])), "diagonal 42 px");
    }

    #[test]
    fn the_crop_follows_the_box_and_the_eye_line() {
        let f = face([120.0, 140.0], [180.0, 140.0]);
        let c = Crop::of(&f);
        assert_eq!((c.cx, c.cy), (150.0, 160.0));
        assert!((c.side - 180.0).abs() < 1e-3 && c.angle.abs() < 1e-6);
        // Level eyes: the crop centre is the box centre, the corners are half a side away.
        let centre = c.to_picture(128.0, 128.0);
        assert!((centre[0] - 150.0).abs() < 1e-3 && (centre[1] - 160.0).abs() < 1e-3);
        let corner = c.to_picture(0.0, 0.0);
        assert!((corner[0] - 60.0).abs() < 1e-3 && (corner[1] - 70.0).abs() < 1e-3);
        // Eyes tilted by 90 degrees (second eye below the first): the crop's x axis points down.
        let tilted = Crop::of(&face([150.0, 100.0], [150.0, 160.0]));
        assert!((tilted.angle - std::f32::consts::FRAC_PI_2).abs() < 1e-5);
        let right = tilted.to_picture(256.0, 128.0);
        assert!((right[0] - 150.0).abs() < 1e-2 && right[1] > tilted.cy + 89.0, "{right:?}");
    }

    #[test]
    fn the_crop_input_samples_the_picture() {
        // 8 x 8 picture, left half white, right half black; crop = the whole picture, no roll.
        let mut rgb = vec![0_u8; 8 * 8 * 3];
        for y in 0..8 {
            for x in 0..4 {
                rgb[(y * 8 + x) * 3..(y * 8 + x) * 3 + 3].fill(255);
            }
        }
        let p = Picture { width: 8, height: 8, rgb, lightness: vec![50.0; 64], light_width: 8, light_height: 8 };
        let crop = Crop { cx: 4.0, cy: 4.0, side: 8.0, angle: 0.0 };
        let x = crop_input(&p, &crop);
        assert_eq!(x.len(), SIDE * SIDE * 3);
        assert!(x[(10 * SIDE + 10) * 3] > 0.99, "left is white");
        assert!(x[(10 * SIDE + 245) * 3] < 0.01, "right is black");
        let empty = Picture { width: 0, height: 0, rgb: Vec::new(), lightness: vec![1.0], light_width: 1, light_height: 1 };
        assert!(crop_input(&empty, &crop).iter().all(|v| *v == 0.0));
    }

    #[test]
    fn landmark_output_is_validated() {
        assert!(parse_points(&[0.0; 10]).is_none());
        let mut flat = vec![0.0_f32; POINTS * 3];
        flat[3] = 7.0;
        flat[4] = 8.0;
        flat[5] = 9.0;
        let pts = parse_points(&flat).unwrap();
        assert_eq!((pts.len(), pts[1]), (POINTS, [7.0, 8.0]));
        flat[0] = f32::NAN;
        assert!(parse_points(&flat).is_none());
    }
}
