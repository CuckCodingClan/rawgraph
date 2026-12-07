//! Registration of one frame against another: coarse phase correlation, then Gauss-Newton refinement
//! through the pyramid.

use super::gray::{Pyramid, Roi};
use super::lk::{ncc, refine, LkOptions};
use super::{coarse, Sim};

#[derive(Clone, Copy, Debug)]
pub struct RegOptions {
    pub rotation: bool,
    pub scale: bool,
    pub roi: Roi,
    /// Use the camera roll of both frames as extra rotation start values.
    pub use_angles: bool,
}

impl Default for RegOptions {
    fn default() -> Self {
        RegOptions { rotation: true, scale: false, roi: Roi::FULL, use_angles: true }
    }
}

/// Analysis data of one frame.
#[derive(Clone, Debug)]
pub struct Frame {
    pub pyr: Pyramid,
    pub roll_deg: Option<f32>,
}

#[derive(Clone, Copy, Debug)]
pub struct Reg {
    /// Maps the moving frame (`b`) to the frame of `a`.
    pub sim: Sim,
    /// Correlation of the overlap after registration (about 1 = same picture).
    pub ncc: f32,
}

const ITERS: [usize; 3] = [16, 10, 8];

fn lk_through(a: &Frame, b: &Frame, start: Sim, opt: &RegOptions) -> Reg {
    let n = a.pyr.levels.len();
    let mut sim = start;
    let mut score = 0.0;
    for (k, level) in (0..n).rev().enumerate() {
        let (la, lb) = (&a.pyr.levels[level], &b.pyr.levels[level]);
        let iters = ITERS[k.min(ITERS.len() - 1)];
        let (s, c) = refine(la, lb, opt.roi, sim, LkOptions { rot: opt.rotation, scale: opt.scale, iters });
        sim = s;
        score = c;
    }
    Reg { sim, ncc: score }
}

/// Registers `b` to `a`. With `init` (a guess of the result) the coarse search is skipped; if that does
/// not give a usable picture the full search runs as well and the better result wins.
pub fn register(a: &Frame, b: &Frame, init: Option<Sim>, opt: &RegOptions) -> Reg {
    let same = a.pyr.levels.len() == b.pyr.levels.len()
        && a.pyr.levels.iter().zip(&b.pyr.levels).all(|(x, y)| x.w == y.w && x.h == y.h);
    if !same {
        return Reg { sim: Sim::IDENTITY, ncc: 0.0 };
    }
    let mut best: Option<Reg> = None;
    if let Some(i) = init {
        let r = lk_through(a, b, i, opt);
        if r.ncc >= 0.5 {
            return r;
        }
        best = Some(r);
    }
    let (ca, cb) = (a.pyr.coarse(), b.pyr.coarse());
    let mut cands = vec![coarse::register(ca, cb, opt.roi, opt.rotation, opt.scale, None).sim, Sim::IDENTITY];
    if opt.use_angles && opt.rotation {
        if let (Some(ra), Some(rb)) = (a.roll_deg, b.roll_deg) {
            let d = ((rb - ra) as f64).to_radians();
            if d.abs() > 1e-4 && d.abs() < 1.4 {
                for sign in [1.0, -1.0] {
                    cands.push(coarse::register(ca, cb, opt.roi, false, false, Some(sign * d)).sim);
                }
            }
        }
    }
    let start = cands
        .into_iter()
        .filter(|s| s.is_finite())
        .map(|s| (ncc(ca, cb, opt.roi, &s), s))
        .max_by(|x, y| x.0.total_cmp(&y.0))
        .map_or(Sim::IDENTITY, |x| x.1);
    let r = lk_through(a, b, start, opt);
    match best {
        Some(prev) if prev.ncc > r.ncc => prev,
        _ => r,
    }
}
