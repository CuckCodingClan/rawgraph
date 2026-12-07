//! Streaming registration of a sequence and the combination with tracked points and guide lines.

use rawgraph_core::{ImageBuf, LineKind, TrackSet};
use rayon::prelude::*;

use super::features::{detect_corners, fit_similarity, match_patch, ransac_similarity, track_line};
use super::gray::{SmallGray, ANALYSIS_SIZE};
use super::register::{register, Frame, RegOptions};
use super::{Pyramid, Sim};

/// A registration below this correlation counts as failed (the frame keeps its predecessor's pose).
pub const MIN_NCC: f32 = 0.3;
/// A point or line below this confidence is left out of the fit and reported.
pub const MIN_TRACK_CONF: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointResult {
    pub id: u32,
    /// Position in this image, normalised image coordinates.
    pub pos: [f32; 2],
    pub conf: f32,
    /// Took part in the transformation of this image.
    pub used: bool,
    /// Generated automatically (corner detection), not set by the user.
    pub auto: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineResult {
    pub id: u32,
    /// End points in this image, normalised image coordinates.
    pub a: [f32; 2],
    pub b: [f32; 2],
    /// Angle of the line in this image (degrees, -90..90, 0 = horizontal, y down).
    pub angle_deg: f32,
    /// Perpendicular displacement of the line from where the registration alone predicted it (units of the long side).
    pub offset: f32,
    pub conf: f32,
    pub used: bool,
}

#[derive(Clone, Debug)]
pub struct FrameResult {
    /// Frame to world (reference picture) similarity.
    pub sim: Sim,
    /// 0..1: how far the pose can be trusted.
    pub confidence: f32,
    /// False when the registration failed and the pose was carried over.
    pub registered: bool,
    pub points: Vec<PointResult>,
    pub lines: Vec<LineResult>,
}

#[derive(Clone, Debug)]
pub struct Analysis {
    /// Width over height of the pictures.
    pub aspect: f64,
    pub frames: Vec<FrameResult>,
    /// Human readable findings (frames that failed, points that were lost, lines that could not be found).
    pub notes: Vec<String>,
}

impl Analysis {
    pub fn poses(&self) -> Vec<Sim> {
        self.frames.iter().map(|f| f.sim).collect()
    }
}

pub struct Tracker {
    opt: RegOptions,
    small: Vec<SmallGray>,
    poses: Vec<Sim>,
    scores: Vec<f32>,
    ok: Vec<bool>,
    prev: Option<Frame>,
    anchor: Option<(usize, Frame)>,
    aspect: f64,
}

impl Tracker {
    pub fn new(opt: RegOptions) -> Tracker {
        Tracker { opt, small: Vec::new(), poses: Vec::new(), scores: Vec::new(), ok: Vec::new(), prev: None, anchor: None, aspect: 0.0 }
    }

    pub fn len(&self) -> usize {
        self.poses.len()
    }

    pub fn is_empty(&self) -> bool {
        self.poses.is_empty()
    }

    /// Adds the next frame of the sequence (in order). `img` may be any size; the analysis works on
    /// at most [`ANALYSIS_SIZE`] pixels.
    pub fn push(&mut self, img: &ImageBuf, roll_deg: Option<f32>) -> Result<(), String> {
        if img.width() == 0 || img.height() == 0 {
            return Err("an image is empty".into());
        }
        let aspect = img.width() as f64 / img.height() as f64;
        if self.aspect == 0.0 {
            self.aspect = aspect;
        } else if (aspect / self.aspect - 1.0).abs() > 0.02 {
            return Err("the images differ in shape".into());
        }
        let cur = Frame { pyr: Pyramid::from_image(img), roll_deg };
        let idx = self.poses.len();
        self.small.push(cur.pyr.level_at_most(512).to_u8());
        if idx == 0 {
            self.poses.push(Sim::IDENTITY);
            self.scores.push(1.0);
            self.ok.push(true);
            self.anchor = Some((0, cur.clone()));
            self.prev = Some(cur);
            return Ok(());
        }
        let prev = self.prev.as_ref().unwrap();
        let pair = register(prev, &cur, None, &self.opt);
        let (pose_prev, prev_ok) = (self.poses[idx - 1], pair.ncc >= MIN_NCC && pair.sim.is_finite());
        let chain = if prev_ok { pose_prev.compose(&pair.sim) } else { pose_prev };
        let (mut pose, mut score) = (chain, if prev_ok { pair.ncc } else { 0.0 });
        let (aidx, anchor) = self.anchor.as_ref().unwrap();
        if prev_ok && *aidx != idx - 1 {
            // Register straight against the anchor so errors do not pile up along the chain.
            let apose = self.poses[*aidx];
            let guess = apose.inverse().compose(&chain);
            let direct = register(anchor, &cur, Some(guess), &self.opt);
            if direct.ncc >= 0.5f32.max(MIN_NCC) && direct.sim.is_finite() {
                pose = apose.compose(&direct.sim);
                score = direct.ncc;
            } else {
                self.anchor = Some((idx - 1, prev.clone()));
            }
        } else if !prev_ok {
            self.anchor = Some((idx - 1, prev.clone()));
        }
        self.poses.push(pose);
        self.scores.push(score);
        self.ok.push(prev_ok);
        self.prev = Some(cur);
        Ok(())
    }

    /// Finishes the analysis. The picture at `reference` becomes the world (identity); with `tracks`
    /// (points and lines set in the picture at `track_reference`, default the reference) the points and
    /// lines refine the poses, and `auto_points` corner points are added.
    pub fn finish(&self, reference: usize, tracks: Option<&TrackSet>, track_reference: Option<usize>, auto_points: usize) -> Analysis {
        let n = self.poses.len();
        let mut notes = Vec::new();
        if n == 0 {
            return Analysis { aspect: self.aspect.max(1.0), frames: Vec::new(), notes };
        }
        let reference = reference.min(n - 1);
        let base = self.poses[reference].inverse();
        let mut world: Vec<Sim> = self.poses.iter().map(|p| base.compose(p)).collect();
        let mut frames: Vec<FrameResult> = (0..n)
            .map(|i| FrameResult { sim: world[i], confidence: self.scores[i].clamp(0.0, 1.0), registered: self.ok[i], points: Vec::new(), lines: Vec::new() })
            .collect();
        let failed = self.ok.iter().skip(1).filter(|o| !**o).count();
        if failed > 0 {
            notes.push(format!("{failed} of {n} images could not be matched to their neighbour; they keep the previous position"));
        }
        let has_tracks = tracks.is_some_and(|t| !t.is_empty()) || auto_points > 0;
        if !has_tracks {
            return Analysis { aspect: self.aspect, frames, notes };
        }
        let tref = track_reference.unwrap_or(reference).min(n - 1);
        // World of the track reference picture: points are set there.
        let tset = tracks.cloned().unwrap_or_default();
        let (w, h) = (self.small[0].w as f64, self.small[0].h as f64);
        let l = w.max(h);
        let to_units = |p: [f64; 2]| [(p[0] + 0.5 - w / 2.0) / l, (p[1] + 0.5 - h / 2.0) / l];
        let to_px = |u: [f64; 2]| [u[0] * l + w / 2.0 - 0.5, u[1] * l + h / 2.0 - 0.5];
        let norm_to_px = |p: [f32; 2]| [p[0] as f64 * w - 0.5, p[1] as f64 * h - 0.5];
        let px_to_norm = |p: [f64; 2]| [((p[0] + 0.5) / w) as f32, ((p[1] + 0.5) / h) as f32];
        let ref_small = &self.small[tref];
        let ref_world = world[tref];

        // Seeds: user points and automatic corners (px of the small frames).
        let mut seeds: Vec<(u32, [f64; 2], bool)> = tset.points.iter().map(|p| (p.id, norm_to_px(p.pos), false)).collect();
        if auto_points > 0 {
            let first_auto = seeds.iter().map(|s| s.0 + 1).max().unwrap_or(0).max(1_000_000);
            for (i, c) in detect_corners(&ref_small.to_gray(), self.opt.roi, auto_points).into_iter().enumerate() {
                seeds.push((first_auto + i as u32, [c[0] as f64, c[1] as f64], true));
            }
        }
        let s_small = |i: usize| &self.small[i];
        let tracked: Vec<Vec<([f64; 2], f32)>> = seeds
            .par_iter()
            .map(|(_, start, _)| {
                let mut out = vec![([0.0; 2], 0.0f32); n];
                out[tref] = (*start, 1.0);
                for dir in [1i64, -1] {
                    let (mut prev, mut pos_prev) = (tref, *start);
                    let mut k = tref as i64 + dir;
                    while k >= 0 && (k as usize) < n {
                        let ku = k as usize;
                        let pred = to_px(world[ku].inverse().apply(world[prev].apply(to_units(pos_prev))));
                        let m1 = match_patch(s_small(prev), pos_prev[0] as f32, pos_prev[1] as f32, s_small(ku), pred[0] as f32, pred[1] as f32, 5)
                            .or_else(|| match_patch(s_small(prev), pos_prev[0] as f32, pos_prev[1] as f32, s_small(ku), pred[0] as f32, pred[1] as f32, 14));
                        let result = match m1 {
                            Some((p1, c1)) => match match_patch(ref_small, start[0] as f32, start[1] as f32, s_small(ku), p1[0], p1[1], 3) {
                                Some((p2, c2)) if c2 >= 0.7 => (p2, c2),
                                _ => (p1, c1),
                            },
                            None => match_patch(ref_small, start[0] as f32, start[1] as f32, s_small(ku), pred[0] as f32, pred[1] as f32, 14).unwrap_or(([pred[0] as f32, pred[1] as f32], 0.0)),
                        };
                        out[ku] = ([result.0[0] as f64, result.0[1] as f64], result.1);
                        if result.1 >= MIN_TRACK_CONF {
                            prev = ku;
                            pos_prev = [result.0[0] as f64, result.0[1] as f64];
                        }
                        k += dir;
                    }
                }
                out
            })
            .collect();

        // Lines: measured in every picture from the registration's prediction.
        let ref_units_lines: Vec<(u32, LineKind, [f64; 2], [f64; 2])> = tset.lines.iter().map(|ln| (ln.id, ln.kind, norm_to_px(ln.a), norm_to_px(ln.b))).collect();
        let line_fits: Vec<Vec<Option<super::features::LineFit>>> = ref_units_lines
            .iter()
            .map(|(_, _, a, b)| {
                (0..n)
                    .into_par_iter()
                    .map(|k| {
                        let pa = to_px(world[k].inverse().apply(ref_world.apply(to_units(*a))));
                        let pb = to_px(world[k].inverse().apply(ref_world.apply(to_units(*b))));
                        track_line(ref_small, *a, *b, s_small(k), pa, pb, 16).or_else(|| track_line(ref_small, *a, *b, s_small(k), pa, pb, 40))
                    })
                    .collect()
            })
            .collect();

        let angle_of = |a: [f64; 2], b: [f64; 2]| {
            let mut d = (b[1] - a[1]).atan2(b[0] - a[0]).to_degrees();
            while d > 90.0 {
                d -= 180.0;
            }
            while d <= -90.0 {
                d += 180.0;
            }
            d
        };
        let wrap180 = |mut d: f64| {
            while d > 90.0 {
                d -= 180.0;
            }
            while d <= -90.0 {
                d += 180.0;
            }
            d
        };
        // Level correction every line asks of the reference picture.
        let mut ref_fix: Vec<Option<f64>> = Vec::new();
        for (li, (id, kind, a, b)) in ref_units_lines.iter().enumerate() {
            let measured = line_fits[li][tref].filter(|f| f.conf >= MIN_TRACK_CONF);
            let a_ref = measured.map_or_else(|| angle_of(*a, *b), |f| angle_of(f.a, f.b));
            if measured.is_none() {
                notes.push(format!("line {id} could not be found again in the reference image"));
            }
            ref_fix.push(measured.map(|_| match kind {
                LineKind::Horizontal => wrap180(-a_ref),
                LineKind::Vertical => wrap180(90.0 - a_ref),
                LineKind::Free => 0.0,
            }));
        }
        let mut lost_points: Vec<usize> = vec![0; seeds.len()];
        for k in 0..n {
            let base_sim = world[k];
            // Points -> similarity.
            let mut pts: Vec<PointResult> = seeds
                .iter()
                .enumerate()
                .map(|(si, (id, _, auto))| {
                    let (p, c) = tracked[si][k];
                    PointResult { id: *id, pos: px_to_norm(p), conf: c, used: false, auto: *auto }
                })
                .collect();
            let good: Vec<usize> = (0..pts.len()).filter(|&i| pts[i].conf >= MIN_TRACK_CONF).collect();
            for (i, p) in pts.iter().enumerate() {
                if p.conf < MIN_TRACK_CONF {
                    lost_points[i] += 1;
                }
            }
            let mut sim = base_sim;
            let mut conf = frames[k].confidence;
            let mut pin = [0.0, 0.0];
            if !good.is_empty() {
                let pairs: Vec<([f64; 2], [f64; 2])> = good.iter().map(|&i| (to_units(tracked[i][k].0), ref_world.apply(to_units(seeds[i].1)))).collect();
                if let Some((s, mask)) = ransac_similarity(&pairs, self.opt.rotation, self.opt.scale, 2.5 / l) {
                    let inl = mask.iter().filter(|m| **m).count();
                    let need = if self.opt.rotation || self.opt.scale { 2 } else { 1 };
                    if inl >= need && inl * 10 >= pairs.len() * 4 {
                        let kept: Vec<_> = pairs.iter().zip(&mask).filter(|(_, m)| **m).map(|(p, _)| *p).collect();
                        sim = fit_similarity(&kept, self.opt.rotation, self.opt.scale).unwrap_or(s);
                        conf = (inl as f32 / pairs.len() as f32).min(1.0);
                        for (gi, m) in good.iter().zip(&mask) {
                            pts[*gi].used = *m;
                        }
                        let c0 = kept.iter().fold([0.0, 0.0], |a, p| [a[0] + p.0[0], a[1] + p.0[1]]);
                        pin = [c0[0] / kept.len() as f64, c0[1] / kept.len() as f64];
                    }
                }
            }
            // Lines -> rotation.
            let mut results = Vec::new();
            let mut theta_sum = 0.0;
            let mut theta_w = 0.0;
            let mut fix_sum = 0.0;
            let mut fix_w = 0.0;
            for (li, (id, kind, a, b)) in ref_units_lines.iter().enumerate() {
                let pa = to_px(world[k].inverse().apply(ref_world.apply(to_units(*a))));
                let pb = to_px(world[k].inverse().apply(ref_world.apply(to_units(*b))));
                let fit = line_fits[li][k];
                let (ea, eb, c) = fit.map_or((pa, pb, 0.0), |f| (f.a, f.b, f.conf));
                let ang = angle_of(ea, eb);
                let used = fit.is_some() && c >= MIN_TRACK_CONF && ref_fix[li].is_some();
                let mid_p = [(pa[0] + pb[0]) / 2.0, (pa[1] + pb[1]) / 2.0];
                let mid_e = [(ea[0] + eb[0]) / 2.0, (ea[1] + eb[1]) / 2.0];
                let dir = [pb[0] - pa[0], pb[1] - pa[1]];
                let dl = dir[0].hypot(dir[1]).max(1e-9);
                let offset = (-(mid_e[0] - mid_p[0]) * dir[1] + (mid_e[1] - mid_p[1]) * dir[0]) / dl / l;
                if used {
                    let target = match kind {
                        LineKind::Horizontal => 0.0,
                        LineKind::Vertical => 90.0,
                        LineKind::Free => line_fits[li][tref].map_or(0.0, |f| angle_of(f.a, f.b)),
                    };
                    theta_sum += c as f64 * wrap180(target - ang);
                    theta_w += c as f64;
                } else if let Some(fx) = ref_fix[li] {
                    fix_sum += fx;
                    fix_w += 1.0;
                }
                results.push(LineResult { id: *id, a: px_to_norm(ea), b: px_to_norm(eb), angle_deg: ang as f32, offset: offset as f32, conf: c, used });
            }
            let new_rot = if theta_w > 0.0 {
                Some((theta_sum / theta_w).to_radians())
            } else if fix_w > 0.0 {
                Some(sim.rot + (fix_sum / fix_w).to_radians())
            } else {
                None
            };
            if let Some(rot) = new_rot {
                let anchor_pt = sim.apply(pin);
                let r = Sim { tx: 0.0, ty: 0.0, rot, scale: sim.scale }.apply(pin);
                sim = Sim { tx: anchor_pt[0] - r[0], ty: anchor_pt[1] - r[1], rot, scale: sim.scale };
            }
            world[k] = sim;
            frames[k].sim = sim;
            frames[k].confidence = conf;
            frames[k].points = pts;
            frames[k].lines = results;
        }
        for (i, (id, _, auto)) in seeds.iter().enumerate() {
            if lost_points[i] * 2 > n {
                notes.push(format!("{} {id} was lost in {} of {n} images and is left out there", if *auto { "automatic point" } else { "point" }, lost_points[i]));
            } else if lost_points[i] > 0 && !*auto {
                notes.push(format!("point {id} was lost in {} of {n} images", lost_points[i]));
            }
        }
        for (li, (id, _, _, _)) in ref_units_lines.iter().enumerate() {
            let missing = line_fits[li].iter().filter(|f| f.is_none_or(|f| f.conf < MIN_TRACK_CONF)).count();
            if missing > 0 && ref_fix[li].is_some() {
                notes.push(format!("line {id} was not found in {missing} of {n} images"));
            }
        }
        let _ = ANALYSIS_SIZE;
        Analysis { aspect: self.aspect, frames, notes }
    }
}

/// Convenience for tests and tools: analyses a whole sequence that is already in memory.
pub fn analyze(images: &[&ImageBuf], rolls: &[Option<f32>], opt: RegOptions, reference: usize, tracks: Option<&TrackSet>, track_reference: Option<usize>, auto_points: usize) -> Result<Analysis, String> {
    let mut t = Tracker::new(opt);
    for (i, img) in images.iter().enumerate() {
        t.push(img, rolls.get(i).copied().flatten())?;
    }
    Ok(t.finish(reference, tracks, track_reference, auto_points))
}
