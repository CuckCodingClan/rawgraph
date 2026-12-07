//! Analysis images: perceptual grey planes in a small pyramid.

use rawgraph_core::ImageBuf;

/// Single-channel float plane. Integer coordinates are pixel centres.
#[derive(Clone, Debug)]
pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub d: Vec<f32>,
}

impl Gray {
    pub fn new(w: usize, h: usize) -> Gray {
        Gray { w, h, d: vec![0.0; w * h] }
    }

    pub fn long(&self) -> usize {
        self.w.max(self.h)
    }

    #[inline]
    pub fn at(&self, x: i32, y: i32) -> f32 {
        let x = x.clamp(0, self.w as i32 - 1) as usize;
        let y = y.clamp(0, self.h as i32 - 1) as usize;
        self.d[y * self.w + x]
    }

    /// Bilinear sample, clamped to the edge.
    #[inline]
    pub fn sample(&self, x: f32, y: f32) -> f32 {
        let x = x.clamp(0.0, (self.w - 1) as f32);
        let y = y.clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let p = |xx: usize, yy: usize| self.d[yy * self.w + xx];
        let top = p(x0, y0) + (p(x1, y0) - p(x0, y0)) * fx;
        let bot = p(x0, y1) + (p(x1, y1) - p(x0, y1)) * fx;
        top + (bot - top) * fy
    }

    /// Half size by 2 x 2 averaging (odd last row / column is dropped).
    pub fn half(&self) -> Gray {
        let (w, h) = ((self.w / 2).max(1), (self.h / 2).max(1));
        let mut out = Gray::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = ((2 * x) as i32, (2 * y) as i32);
                out.d[y * w + x] = 0.25 * (self.at(sx, sy) + self.at(sx + 1, sy) + self.at(sx, sy + 1) + self.at(sx + 1, sy + 1));
            }
        }
        out
    }

    /// Separable [1 2 1] / 4 blur.
    pub fn blur(&self) -> Gray {
        let mut tmp = Gray::new(self.w, self.h);
        for y in 0..self.h {
            for x in 0..self.w {
                tmp.d[y * self.w + x] = 0.25 * self.at(x as i32 - 1, y as i32) + 0.5 * self.at(x as i32, y as i32) + 0.25 * self.at(x as i32 + 1, y as i32);
            }
        }
        let mut out = Gray::new(self.w, self.h);
        for y in 0..self.h {
            for x in 0..self.w {
                out.d[y * self.w + x] = 0.25 * tmp.at(x as i32, y as i32 - 1) + 0.5 * tmp.at(x as i32, y as i32) + 0.25 * tmp.at(x as i32, y as i32 + 1);
            }
        }
        out
    }

    /// Perceptual grey of an image: luminance `Y` mapped by `Y / (Y + 0.18)`, reduced to a long edge of
    /// at most `max_dim`.
    pub fn from_image(img: &ImageBuf, max_dim: u32) -> Gray {
        let small;
        let src = if img.width().max(img.height()) > max_dim {
            small = img.downscale_box(max_dim);
            &small
        } else {
            img
        };
        let (w, h) = (src.width() as usize, src.height() as usize);
        let d = src
            .data()
            .chunks_exact(4)
            .map(|p| {
                let y = (0.2722 * p[0] + 0.6741 * p[1] + 0.0537 * p[2]).max(0.0);
                y / (y + 0.18)
            })
            .collect();
        Gray { w, h, d }
    }

    pub fn to_u8(&self) -> SmallGray {
        SmallGray { w: self.w, h: self.h, d: self.d.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect() }
    }
}

/// 8-bit copy of a plane (kept for every frame of a sequence for point and line tracking).
#[derive(Clone, Debug)]
pub struct SmallGray {
    pub w: usize,
    pub h: usize,
    pub d: Vec<u8>,
}

impl SmallGray {
    pub fn to_gray(&self) -> Gray {
        Gray { w: self.w, h: self.h, d: self.d.iter().map(|v| *v as f32 / 255.0).collect() }
    }
}

/// Region of the picture the registration looks at, as fractions of width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Roi {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Roi {
    pub const FULL: Roi = Roi { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };

    /// Pixel rectangle `(x0, y0, x1, y1)` (end exclusive) inside a `w` x `h` plane, at least 8 x 8.
    pub fn px(&self, w: usize, h: usize) -> (usize, usize, usize, usize) {
        let c = |v: f32, n: usize| (v.clamp(0.0, 1.0) * n as f32).round() as usize;
        let (mut x0, mut y0, mut x1, mut y1) = (c(self.x0.min(self.x1), w), c(self.y0.min(self.y1), h), c(self.x0.max(self.x1), w), c(self.y0.max(self.y1), h));
        if x1 < x0 + 8 {
            x0 = x0.min(w.saturating_sub(8));
            x1 = (x0 + 8).min(w);
        }
        if y1 < y0 + 8 {
            y0 = y0.min(h.saturating_sub(8));
            y1 = (y0 + 8).min(h);
        }
        (x0, y0, x1, y1)
    }
}

/// Grey planes of one frame from fine to coarse (halved while the long edge exceeds 256).
#[derive(Clone, Debug)]
pub struct Pyramid {
    pub levels: Vec<Gray>,
}

pub const ANALYSIS_SIZE: u32 = 1024;
pub const COARSE_SIZE: usize = 256;

impl Pyramid {
    pub fn from_image(img: &ImageBuf) -> Pyramid {
        Self::from_gray(Gray::from_image(img, ANALYSIS_SIZE))
    }

    pub fn from_gray(base: Gray) -> Pyramid {
        let mut levels = vec![base.blur()];
        while levels.last().is_some_and(|l| l.long() > COARSE_SIZE && l.long() >= 128) {
            let next = levels.last().unwrap().half();
            levels.push(next);
        }
        Pyramid { levels }
    }

    pub fn fine(&self) -> &Gray {
        &self.levels[0]
    }

    pub fn coarse(&self) -> &Gray {
        self.levels.last().unwrap()
    }

    /// The finest level whose long edge is at most `max`, else the coarsest.
    pub fn level_at_most(&self, max: usize) -> &Gray {
        self.levels.iter().find(|l| l.long() <= max).unwrap_or_else(|| self.coarse())
    }
}
