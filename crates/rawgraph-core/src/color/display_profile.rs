use std::sync::{Arc, OnceLock};

use super::{invert, mul, rec709_to_output, srgb_eotf, srgb_oetf, to_f32, OutputSpace, Transfer};

/// Number of uniformly spaced linear-light samples per display channel.
pub const DISPLAY_LUT_SIZE: usize = 4096;

/// Matrix/TRC transform from linear Rec.709 to a display's encoded RGB.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayProfile {
    pub name: String,
    pub matrix: [[f32; 3]; 3],
    pub encode: Arc<Vec<f32>>,
}

impl DisplayProfile {
    pub fn srgb() -> Self {
        static LUT: OnceLock<Arc<Vec<f32>>> = OnceLock::new();
        let encode = LUT.get_or_init(|| {
            Arc::new((0..3 * DISPLAY_LUT_SIZE).map(|i| srgb_oetf((i % DISPLAY_LUT_SIZE) as f32 / (DISPLAY_LUT_SIZE - 1) as f32)).collect())
        }).clone();
        Self { name: "sRGB".into(), matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], encode }
    }

    pub fn is_srgb(&self) -> bool {
        let reference = Self::srgb();
        self.matrix.iter().flatten().zip(reference.matrix.iter().flatten()).all(|(a, b)| (a - b).abs() <= 1e-3)
            && self.encode.len() == reference.encode.len()
            && self.encode.iter().zip(reference.encode.iter()).all(|(a, b)| (a - b).abs() <= 0.5 / 255.0)
    }

    pub fn encode_channel(&self, c: usize, linear: f32) -> f32 {
        let x = if linear.is_nan() { 0.0 } else { linear.clamp(0.0, 1.0) };
        let pos = x * (DISPLAY_LUT_SIZE - 1) as f32;
        let i = pos as usize;
        let offset = c * DISPLAY_LUT_SIZE;
        let a = self.encode[offset + i];
        let b = self.encode[offset + (i + 1).min(DISPLAY_LUT_SIZE - 1)];
        (a + (b - a) * (pos - i as f32)).clamp(0.0, 1.0)
    }

    pub fn from_rec709_linear(&self, rgb: [f32; 3]) -> [f32; 3] {
        std::array::from_fn(|c| self.encode_channel(c, self.matrix[c][0] * rgb[0] + self.matrix[c][1] * rgb[1] + self.matrix[c][2] * rgb[2]))
    }

    pub fn convert_srgb8(&self, rgba: &mut [u8]) {
        self.convert_space8(rgba, OutputSpace::Srgb);
    }

    /// Convert encoded RGB in an output space to this display; preserve alpha.
    pub fn convert_space8(&self, rgba: &mut [u8], from: OutputSpace) {
        if from == OutputSpace::Srgb && self.is_srgb() { return; }
        static SRGB_DECODE: OnceLock<[f32; 256]> = OnceLock::new();
        let decode = match from.transfer() {
            Transfer::Srgb => *SRGB_DECODE.get_or_init(|| std::array::from_fn(|i| srgb_eotf(i as f32 / 255.0))),
            Transfer::Gamma(g) => std::array::from_fn(|i| (i as f32 / 255.0).powf(g as f32)),
        };
        let source_to_rec709 = invert(&rec709_to_output(from));
        let display = self.matrix.map(|row| row.map(f64::from));
        let m = to_f32(&mul(&display, &source_to_rec709));
        for p in rgba.as_chunks_mut::<4>().0 {
            let rgb = [decode[p[0] as usize], decode[p[1] as usize], decode[p[2] as usize]];
            for c in 0..3 {
                let v = m[c][0] * rgb[0] + m[c][1] * rgb[1] + m[c][2] * rgb[2];
                p[c] = (self.encode_channel(c, v) * 255.0 + 0.5) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn srgb_display_roundtrip() {
        let p = DisplayProfile::srgb();
        assert!(p.is_srgb());
        for x in [0.0, 0.01, 0.18, 0.5, 1.0] {
            assert!((srgb_eotf(p.from_rec709_linear([x; 3])[0]) - x).abs() < 1e-4);
        }
        let mut pixels = [255, 0, 33, 17, 128, 128, 128, 42];
        let original = pixels;
        p.convert_srgb8(&mut pixels);
        assert_eq!(pixels, original);
    }
}
