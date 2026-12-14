//! Face detector: YuNet (`face_detection_yunet_2023mar.onnx` of the OpenCV Zoo, MIT).
//!
//! Input `input` 1x3x640x640, BGR, raw 0..255 (no mean / std), fixed size. Outputs (12 tensors, by
//! name `cls_8 cls_16 cls_32 obj_8 .. bbox_8 .. kps_8 ..`, also in this order): per stride 8 / 16 / 32
//! a grid of `(640 / stride)^2` cells with `cls` and `obj` scores (`score = sqrt(cls * obj)`),
//! `bbox` = (dx, dy, log w, log h) relative to the cell and `kps` = 5 landmarks (right eye, left
//! eye, nose, right and left mouth corner) as offsets from the cell, all in units of the stride.
//! The model finds faces of about 10..300 px, so a 2048 px picture is searched in two ways: whole,
//! shrunk to 640 px (large faces), and in overlapping 640 px tiles at full size (small faces in
//! group shots). Detections cut by an inner tile edge are dropped, the rest merged by NMS.
#![cfg_attr(not(feature = "depth-model"), allow(dead_code))]

#[cfg(feature = "depth-model")]
use super::Picture;
#[cfg(feature = "depth-model")]
use crate::onnx::ModelError;
use crate::onnx::ModelSpec;
#[cfg(feature = "depth-model")]
use crate::CancelToken;

/// YuNet 2023 mar (MIT, copyright Shiqi Yu), pinned revision `3cc26e7f1014a5ee5d74a42acee58bafc9d0a310`
/// of `opencv/face_detection_yunet`; size and SHA-256 from the Hugging Face file listing (`lfs.oid`).
pub const YUNET: ModelSpec = ModelSpec {
    id: "yunet-2023mar",
    name: "YuNet (faces)",
    license: "MIT",
    url: "https://huggingface.co/opencv/face_detection_yunet/resolve/3cc26e7f1014a5ee5d74a42acee58bafc9d0a310/face_detection_yunet_2023mar.onnx",
    file_name: "yunet-2023mar-3cc26e7.onnx",
    size: 232_589,
    sha256: "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4",
};

pub const MODEL: ModelSpec = YUNET;

/// Side of the model input.
pub const INPUT: usize = 640;
/// Distance between two tile origins (the overlap is `INPUT - STEP`).
const STEP: usize = 480;
pub const SCORE_THRESHOLD: f32 = 0.6;
const NMS_IOU: f32 = 0.3;
/// Two boxes whose overlap covers this share of the smaller one are the same face.
const NMS_CONTAINED: f32 = 0.6;
const STRIDES: [usize; 3] = [8, 16, 32];
/// A box this close to an inner tile edge is cut by it.
const EDGE: f32 = 2.0;

/// One detected face in picture pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    pub score: f32,
    /// x0, y0, x1, y1
    pub bbox: [f32; 4],
    /// Right eye, left eye (of the person), nose, right and left mouth corner.
    pub landmarks: [[f32; 2]; 5],
}

impl Face {
    pub fn width(&self) -> f32 {
        self.bbox[2] - self.bbox[0]
    }

    pub fn height(&self) -> f32 {
        self.bbox[3] - self.bbox[1]
    }

    fn area(&self) -> f32 {
        self.width().max(0.0) * self.height().max(0.0)
    }

    /// Distance between the two eye centres in picture pixels.
    pub fn eye_distance(&self) -> f32 {
        let (a, b) = (self.landmarks[0], self.landmarks[1]);
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
    }

    fn scaled(&self, sx: f32, sy: f32, dx: f32, dy: f32) -> Face {
        let mut f = *self;
        f.bbox = [self.bbox[0] * sx + dx, self.bbox[1] * sy + dy, self.bbox[2] * sx + dx, self.bbox[3] * sy + dy];
        for p in &mut f.landmarks {
            *p = [p[0] * sx + dx, p[1] * sy + dy];
        }
        f
    }
}

/// Decodes the grids of one stride (`side` = model input side) into faces with `score >= threshold`,
/// in model input pixels. Slices of the wrong length decode to nothing.
pub fn decode_scale(stride: usize, side: usize, cls: &[f32], obj: &[f32], bbox: &[f32], kps: &[f32], threshold: f32) -> Vec<Face> {
    let cells = side / stride;
    let n = cells * cells;
    if cells == 0 || cls.len() != n || obj.len() != n || bbox.len() != n * 4 || kps.len() != n * 10 {
        return Vec::new();
    }
    let s = stride as f32;
    let mut out = Vec::new();
    for i in 0..n {
        let score = (cls[i].clamp(0.0, 1.0) * obj[i].clamp(0.0, 1.0)).sqrt();
        if !score.is_finite() || score < threshold {
            continue;
        }
        let (row, col) = ((i / cells) as f32, (i % cells) as f32);
        let b = &bbox[i * 4..i * 4 + 4];
        let (cx, cy) = ((col + b[0]) * s, (row + b[1]) * s);
        let (w, h) = (b[2].exp() * s, b[3].exp() * s);
        if !(cx.is_finite() && cy.is_finite() && w.is_finite() && h.is_finite()) {
            continue;
        }
        let mut landmarks = [[0.0_f32; 2]; 5];
        for (k, p) in landmarks.iter_mut().enumerate() {
            *p = [(kps[i * 10 + 2 * k] + col) * s, (kps[i * 10 + 2 * k + 1] + row) * s];
        }
        out.push(Face { score, bbox: [cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0], landmarks });
    }
    out
}

fn overlap(a: &Face, b: &Face) -> (f32, f32) {
    let w = (a.bbox[2].min(b.bbox[2]) - a.bbox[0].max(b.bbox[0])).max(0.0);
    let h = (a.bbox[3].min(b.bbox[3]) - a.bbox[1].max(b.bbox[1])).max(0.0);
    let inter = w * h;
    let union = a.area() + b.area() - inter;
    let smaller = a.area().min(b.area());
    (if union > 0.0 { inter / union } else { 0.0 }, if smaller > 0.0 { inter / smaller } else { 0.0 })
}

/// Non-maximum suppression: the best box of every group of overlapping ones (IoU or containment).
pub fn nms(mut faces: Vec<Face>) -> Vec<Face> {
    faces.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Face> = Vec::new();
    for f in faces {
        if f.area() <= 0.0 {
            continue;
        }
        let same = kept.iter().any(|k| {
            let (iou, contained) = overlap(&f, k);
            iou > NMS_IOU || contained > NMS_CONTAINED
        });
        if !same {
            kept.push(f);
        }
    }
    kept
}

/// Tile origins along one axis: the whole length when it fits, else every `STEP` px and a last tile
/// flush with the end.
fn starts(len: usize) -> Vec<usize> {
    if len <= INPUT {
        return vec![0];
    }
    let mut v = Vec::new();
    let mut s = 0;
    loop {
        if s + INPUT >= len {
            v.push(len - INPUT);
            return v;
        }
        v.push(s);
        s += STEP;
    }
}

/// (x, y, width, height) of the tiles that cover a `w` x `h` picture.
pub fn plan_tiles(w: usize, h: usize) -> Vec<(usize, usize, usize, usize)> {
    let (tw, th) = (w.min(INPUT), h.min(INPUT));
    let mut out = Vec::new();
    for y in starts(h) {
        for x in starts(w) {
            out.push((x, y, tw, th));
        }
    }
    out
}

/// Whether a face (in tile pixels) is cut by an edge of the tile that is not an edge of the picture.
pub fn cut_by_tile_edge(f: &Face, tile: (usize, usize, usize, usize), picture: (usize, usize)) -> bool {
    let (tx, ty, tw, th) = tile;
    (tx > 0 && f.bbox[0] <= EDGE) || (tx + tw < picture.0 && f.bbox[2] >= tw as f32 - EDGE) || (ty > 0 && f.bbox[1] <= EDGE) || (ty + th < picture.1 && f.bbox[3] >= th as f32 - EDGE)
}

fn pick<'a>(outputs: &'a [(String, Vec<f32>)], prefix: &str, group: usize, stride: usize) -> Option<&'a [f32]> {
    let name = format!("{prefix}_{stride}");
    let by_position = STRIDES.iter().position(|s| *s == stride).and_then(|p| outputs.get(group * 3 + p));
    outputs.iter().find(|(n, _)| *n == name).or(by_position).map(|(_, d)| d.as_slice())
}

/// Splits the 12 outputs (by name, else by position) and decodes all strides.
pub fn decode_outputs(outputs: &[(String, Vec<f32>)], threshold: f32) -> Vec<Face> {
    let mut faces = Vec::new();
    for stride in STRIDES {
        let (Some(c), Some(o), Some(b), Some(k)) = (pick(outputs, "cls", 0, stride), pick(outputs, "obj", 1, stride), pick(outputs, "bbox", 2, stride), pick(outputs, "kps", 3, stride)) else { continue };
        faces.extend(decode_scale(stride, INPUT, c, o, b, k, threshold));
    }
    faces
}

/// BGR 0..255 NCHW input from an interleaved sRGB (0..1) region, padded with black at the bottom / right.
pub fn tile_input(region: &[f32], w: usize, h: usize) -> Vec<f32> {
    let plane = INPUT * INPUT;
    let mut nchw = vec![0.0_f32; 3 * plane];
    for (i, px) in region.as_chunks::<3>().0.iter().enumerate().take(w * h) {
        let (x, y) = (i % w, i / w);
        if x >= INPUT || y >= INPUT {
            continue;
        }
        for c in 0..3 {
            nchw[c * plane + y * INPUT + x] = px[2 - c].clamp(0.0, 1.0) * 255.0;
        }
    }
    nchw
}

/// Faces whose centre lies inside the `w` x `h` content of a padded tile.
fn inside(faces: Vec<Face>, w: usize, h: usize) -> Vec<Face> {
    faces.into_iter().filter(|f| (f.bbox[0] + f.bbox[2]) / 2.0 < w as f32 && (f.bbox[1] + f.bbox[3]) / 2.0 < h as f32).collect()
}

/// Detects the faces of `picture`: one pass on the whole picture shrunk to 640 px and one on every tile.
#[cfg(feature = "depth-model")]
pub fn detect(picture: &Picture, cancel: &CancelToken, pause: &dyn Fn()) -> Result<Vec<Face>, ModelError> {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let srgb = picture.srgb();
    let run = |region: &[f32], rw: usize, rh: usize| -> Result<Vec<Face>, ModelError> {
        pause();
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let out = super::run_named(&MODEL, cancel, [1, 3, INPUT, INPUT], tile_input(region, rw, rh))?;
        Ok(inside(decode_outputs(&out, SCORE_THRESHOLD), rw, rh))
    };
    let mut all: Vec<Face> = Vec::new();
    if w.max(h) > INPUT {
        let scale = INPUT as f64 / w.max(h) as f64;
        let (nw, nh) = (((w as f64 * scale).round() as usize).max(1), ((h as f64 * scale).round() as usize).max(1));
        let small = crate::depth::resize_bicubic(&srgb, w, h, 3, nw, nh);
        let (sx, sy) = (w as f32 / nw as f32, h as f32 / nh as f32);
        all.extend(run(&small, nw, nh)?.iter().map(|f| f.scaled(sx, sy, 0.0, 0.0)));
    }
    for tile @ (tx, ty, tw, th) in plan_tiles(w, h) {
        // Whole-picture tile of a small picture: same as the pass above when it fits one tile.
        let mut region = Vec::with_capacity(tw * th * 3);
        for y in ty..ty + th {
            region.extend_from_slice(&srgb[(y * w + tx) * 3..(y * w + tx + tw) * 3]);
        }
        let found = run(&region, tw, th)?;
        all.extend(found.iter().filter(|f| !cut_by_tile_edge(f, tile, (w, h))).map(|f| f.scaled(1.0, 1.0, tx as f32, ty as f32)));
    }
    Ok(nms(all))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(x0: f32, y0: f32, x1: f32, y1: f32, score: f32) -> Face {
        Face { score, bbox: [x0, y0, x1, y1], landmarks: [[x0, y0]; 5] }
    }

    #[test]
    fn model_pin_is_the_documented_revision() {
        assert!(MODEL.url.contains("3cc26e7f1014a5ee5d74a42acee58bafc9d0a310") && MODEL.url.ends_with("face_detection_yunet_2023mar.onnx"));
        assert_eq!((MODEL.size, MODEL.license), (232_589, "MIT"));
        assert_eq!(MODEL.sha256.len(), 64);
        assert!(MODEL.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    }

    /// One cell with a face at (row 3, col 5) of the stride-16 grid.
    fn grid() -> (Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>) {
        let n = (INPUT / 16) * (INPUT / 16);
        let (mut cls, mut obj, mut bbox, mut kps) = (vec![0.0; n], vec![0.0; n], vec![0.0; n * 4], vec![0.0; n * 10]);
        let i = 3 * (INPUT / 16) + 5;
        cls[i] = 0.9;
        obj[i] = 0.9;
        bbox[i * 4..i * 4 + 4].copy_from_slice(&[0.5, 0.5, 2.0_f32.ln(), 3.0_f32.ln()]);
        for k in 0..5 {
            kps[i * 10 + 2 * k] = k as f32 * 0.5;
            kps[i * 10 + 2 * k + 1] = 1.0;
        }
        (cls, obj, bbox, kps)
    }

    #[test]
    fn decode_places_the_box_and_landmarks_from_the_cell() {
        let (c, o, b, k) = grid();
        let faces = decode_scale(16, INPUT, &c, &o, &b, &k, 0.6);
        assert_eq!(faces.len(), 1);
        let f = faces[0];
        assert!((f.score - 0.9).abs() < 1e-5);
        // centre ((5 + 0.5) * 16, (3 + 0.5) * 16) = (88, 56); size 32 x 48.
        assert!((f.width() - 32.0).abs() < 1e-3 && (f.height() - 48.0).abs() < 1e-3);
        assert!((f.bbox[0] - 72.0).abs() < 1e-3 && (f.bbox[1] - 32.0).abs() < 1e-3);
        assert!((f.landmarks[0][0] - 80.0).abs() < 1e-3 && (f.landmarks[0][1] - 64.0).abs() < 1e-3);
        assert!((f.landmarks[1][0] - 88.0).abs() < 1e-3);
        assert!((f.eye_distance() - 8.0).abs() < 1e-3);
        assert!(decode_scale(16, INPUT, &c, &o, &b, &k, 0.95).is_empty(), "below the threshold");
        assert!(decode_scale(16, INPUT, &c[1..], &o, &b, &k, 0.6).is_empty(), "wrong length");
    }

    #[test]
    fn outputs_are_found_by_name_or_by_position() {
        let (c, o, b, k) = grid();
        let n8 = (INPUT / 8) * (INPUT / 8);
        let n32 = (INPUT / 32) * (INPUT / 32);
        let empty = |n: usize, per: usize| vec![0.0_f32; n * per];
        let mk = |named: bool| -> Vec<(String, Vec<f32>)> {
            let mut v = Vec::new();
            let names = |p: &str| [format!("{p}_8"), format!("{p}_16"), format!("{p}_32")];
            for (p, per, mid) in [("cls", 1, &c), ("obj", 1, &o), ("bbox", 4, &b), ("kps", 10, &k)] {
                let n = names(p);
                v.push((n[0].clone(), empty(n8, per)));
                v.push((n[1].clone(), mid.clone()));
                v.push((n[2].clone(), empty(n32, per)));
            }
            if !named {
                for (i, e) in v.iter_mut().enumerate() {
                    e.0 = format!("output{i}");
                }
            }
            v
        };
        assert_eq!(decode_outputs(&mk(true), 0.6).len(), 1);
        assert_eq!(decode_outputs(&mk(false), 0.6).len(), 1);
        assert!(decode_outputs(&[], 0.6).is_empty());
    }

    #[test]
    fn nms_keeps_the_best_of_overlapping_boxes() {
        let a = face(10.0, 10.0, 50.0, 50.0, 0.8);
        let b = face(12.0, 12.0, 52.0, 52.0, 0.9);
        let far = face(100.0, 100.0, 140.0, 140.0, 0.7);
        let inner = face(20.0, 20.0, 40.0, 40.0, 0.95);
        let kept = nms(vec![a, b, far, inner]);
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert!((kept[0].score - 0.95).abs() < 1e-6 && (kept[1].score - 0.7).abs() < 1e-6);
        assert!(nms(vec![face(5.0, 5.0, 5.0, 9.0, 0.9)]).is_empty(), "empty boxes are dropped");
    }

    #[test]
    fn tiles_cover_the_picture_with_overlap() {
        assert_eq!(plan_tiles(600, 400), vec![(0, 0, 600, 400)]);
        let t = plan_tiles(2048, 1365);
        assert_eq!(t.len(), 4 * 3);
        assert!(t.iter().all(|&(x, y, w, h)| w == INPUT && h == INPUT && x + w <= 2048 && y + h <= 1365));
        assert_eq!(t.last().copied(), Some((2048 - INPUT, 1365 - INPUT, INPUT, INPUT)));
        for len in [641, 1000, 2048, 4000] {
            let s = starts(len);
            assert_eq!(s[0], 0);
            assert_eq!(s.last().copied(), Some(len - INPUT));
            assert!(s.windows(2).all(|p| p[1] - p[0] <= STEP));
        }
    }

    #[test]
    fn faces_cut_by_an_inner_tile_edge_are_dropped() {
        let tile = (480, 0, INPUT, INPUT);
        let picture = (2048, 1365);
        assert!(cut_by_tile_edge(&face(0.0, 100.0, 60.0, 160.0, 0.9), tile, picture), "left edge is inside the picture");
        assert!(cut_by_tile_edge(&face(500.0, 100.0, 640.0, 160.0, 0.9), tile, picture));
        assert!(cut_by_tile_edge(&face(100.0, 600.0, 160.0, 640.0, 0.9), tile, picture));
        assert!(!cut_by_tile_edge(&face(100.0, 0.0, 160.0, 60.0, 0.9), tile, picture), "top edge is the picture's");
        assert!(!cut_by_tile_edge(&face(100.0, 100.0, 160.0, 160.0, 0.9), tile, picture));
        assert!(!cut_by_tile_edge(&face(0.0, 0.0, 60.0, 60.0, 0.9), (0, 0, INPUT, INPUT), picture), "picture corner");
    }

    #[test]
    fn the_input_is_bgr_255_padded_with_black() {
        let region = [1.0_f32, 0.5, 0.0].repeat(4);
        let x = tile_input(&region, 2, 2);
        let plane = INPUT * INPUT;
        assert_eq!(x.len(), 3 * plane);
        assert!((x[0] - 0.0).abs() < 1e-4 && (x[plane] - 127.5).abs() < 1e-3 && (x[2 * plane] - 255.0).abs() < 1e-3);
        assert_eq!(x[2], 0.0, "outside the region");
        assert_eq!(x[INPUT * 2], 0.0);
    }

    #[test]
    fn scaling_maps_boxes_and_landmarks_back() {
        let f = face(10.0, 20.0, 30.0, 60.0, 0.9).scaled(2.0, 2.0, 100.0, 0.0);
        assert_eq!(f.bbox, [120.0, 40.0, 160.0, 120.0]);
        assert_eq!(f.landmarks[0], [120.0, 40.0]);
    }

    #[test]
    fn padding_detections_are_ignored() {
        // A 640 x 427 picture padded to 640 x 640: content rows 0..427, padding below.
        let content = face(10.0, 10.0, 30.0, 30.0, 0.9);
        // Reaches into the padding but its centre (y 415) is in the picture: a real face at the edge.
        let straddling = face(10.0, 400.0, 30.0, 430.0, 0.9);
        let padding = face(10.0, 440.0, 30.0, 470.0, 0.9); // centre y 455
        let right_padding = face(500.0, 10.0, 540.0, 50.0, 0.9); // centre x 520 of a 500 px wide tile
        let kept = inside(vec![content, straddling, padding], 640, 427);
        assert_eq!(kept, vec![content, straddling]);
        assert_eq!(inside(vec![straddling], 640, 300).len(), 0);
        assert_eq!(inside(vec![content, right_padding], 500, 640), vec![content]);
    }
}
