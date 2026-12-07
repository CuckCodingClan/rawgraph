//! Small radix-2 complex FFT (rows in parallel); sizes must be powers of two.

use rayon::prelude::*;

#[derive(Clone, Copy, Debug, Default)]
pub struct C {
    pub re: f32,
    pub im: f32,
}

impl C {
    pub fn new(re: f32, im: f32) -> C {
        C { re, im }
    }
    pub fn mul(self, o: C) -> C {
        C { re: self.re * o.re - self.im * o.im, im: self.re * o.im + self.im * o.re }
    }
    pub fn conj(self) -> C {
        C { re: self.re, im: -self.im }
    }
    pub fn abs(self) -> f32 {
        self.re.hypot(self.im)
    }
}

pub fn next_pow2(n: usize) -> usize {
    n.max(1).next_power_of_two()
}

struct Plan {
    n: usize,
    tw: Vec<C>,
    rev: Vec<u32>,
}

impl Plan {
    fn new(n: usize) -> Plan {
        assert!(n.is_power_of_two());
        let tw = (0..n / 2)
            .map(|k| {
                let a = -2.0 * std::f64::consts::PI * k as f64 / n as f64;
                C::new(a.cos() as f32, a.sin() as f32)
            })
            .collect();
        let bits = n.trailing_zeros();
        let rev = (0..n as u32).map(|i| if bits == 0 { 0 } else { i.reverse_bits() >> (32 - bits) }).collect();
        Plan { n, tw, rev }
    }

    fn run(&self, a: &mut [C], inverse: bool) {
        let n = self.n;
        for i in 0..n {
            let j = self.rev[i] as usize;
            if j > i {
                a.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            let step = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..len / 2 {
                    let mut w = self.tw[k * step];
                    if inverse {
                        w = w.conj();
                    }
                    let u = a[start + k];
                    let v = a[start + k + len / 2].mul(w);
                    a[start + k] = C::new(u.re + v.re, u.im + v.im);
                    a[start + k + len / 2] = C::new(u.re - v.re, u.im - v.im);
                }
            }
            len <<= 1;
        }
        if inverse {
            let s = 1.0 / n as f32;
            for v in a.iter_mut() {
                v.re *= s;
                v.im *= s;
            }
        }
    }
}

fn transpose(src: &[C], w: usize, h: usize) -> Vec<C> {
    let mut out = vec![C::default(); w * h];
    for y in 0..h {
        for x in 0..w {
            out[x * h + y] = src[y * w + x];
        }
    }
    out
}

/// 2-D FFT of a `w` x `h` array (row-major, both powers of two). The inverse is normalised.
pub fn fft2(data: &mut Vec<C>, w: usize, h: usize, inverse: bool) {
    let pw = Plan::new(w);
    data.par_chunks_mut(w).for_each(|row| pw.run(row, inverse));
    let mut t = transpose(data, w, h);
    let ph = Plan::new(h);
    t.par_chunks_mut(h).for_each(|row| ph.run(row, inverse));
    *data = transpose(&t, h, w);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_delta() {
        let (w, h) = (16, 8);
        let mut d: Vec<C> = (0..w * h).map(|i| C::new((i as f32 * 0.37).sin(), 0.0)).collect();
        let orig = d.clone();
        fft2(&mut d, w, h, false);
        fft2(&mut d, w, h, true);
        assert!(d.iter().zip(&orig).all(|(a, b)| (a.re - b.re).abs() < 1e-5 && a.im.abs() < 1e-5));
        let mut delta = vec![C::default(); w * h];
        delta[0] = C::new(1.0, 0.0);
        fft2(&mut delta, w, h, false);
        assert!(delta.iter().all(|v| (v.re - 1.0).abs() < 1e-6 && v.im.abs() < 1e-6));
    }
}
