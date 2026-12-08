//! Resolution of a Develop node's parameters against one image's capture
//! metadata: the white-balance matrix and the baseline exposure to apply.

use crate::capture::CaptureInfo;
use crate::color::{absolute_white_balance_matrix, to_f32, white_balance_matrix};
use crate::graph::{ImageId, Node, WB_PRESETS};

/// What a Develop node does to one image.
#[derive(Clone, Debug, PartialEq)]
pub struct DevelopSettings {
    /// ACEScg white-balance matrix; `None` = no white-balance change.
    pub matrix: Option<[[f32; 3]; 3]>,
    /// (kelvin, tint) used as reference; (6500, 0) when the file has none.
    pub as_shot: (f32, f32),
    /// (kelvin, tint) in effect.
    pub effective: (f32, f32),
}

const DEFAULT_AS_SHOT: (f32, f32) = (6500.0, 0.0);

fn as_shot_of(capture: Option<&CaptureInfo>) -> (f32, f32) {
    (
        capture.and_then(|c| c.as_shot_kelvin).filter(|k| k.is_finite() && *k > 0.0).unwrap_or(DEFAULT_AS_SHOT.0),
        capture.and_then(|c| c.as_shot_tint).filter(|t| t.is_finite()).unwrap_or(DEFAULT_AS_SHOT.1),
    )
}

/// The (kelvin, tint) the Temperature and Tint sliders must show for `image`: the as-shot values of
/// the image (mode 0), the values of the chosen preset, or the node's own parameters (Custom).
pub fn wb_target(node: &Node, image: ImageId, capture: Option<&CaptureInfo>) -> (f32, f32) {
    let mode = node.choice("wb", image);
    match mode {
        0 => as_shot_of(capture),
        1 => (node.param("temperature", image), node.param("tint", image)),
        m => match WB_PRESETS.get(m) {
            Some(&(_, k, t)) if k > 0.0 => (k, t),
            _ => (node.param("temperature", image), node.param("tint", image)),
        },
    }
}

/// Resolves a Develop node for `image`. `capture` is the image's metadata, if known.
pub fn develop_settings(node: &Node, image: ImageId, capture: Option<&CaptureInfo>) -> DevelopSettings {
    let as_shot = as_shot_of(capture);
    if node.toggle("wb_relative", image) {
        let temp = node.param("shift_temp", image);
        let tint = node.param("shift_tint", image);
        let matrix = (temp != 0.0 || tint != 0.0)
            .then(|| to_f32(&white_balance_matrix(f64::from(temp), f64::from(tint))));
        return DevelopSettings { matrix, as_shot, effective: as_shot };
    }

    let (effective, matrix) = if node.choice("wb", image) != 0 {
        let target = wb_target(node, image, capture);
        let same = (target.0 - as_shot.0).abs() < 1e-3 && (target.1 - as_shot.1).abs() < 1e-3;
        let matrix = (!same).then(|| {
            to_f32(&absolute_white_balance_matrix(
                (f64::from(as_shot.0), f64::from(as_shot.1)),
                (f64::from(target.0), f64::from(target.1)),
            ))
        });
        (target, matrix)
    } else {
        (as_shot, None)
    };

    // RAW gain is applied by the decoder exactly once, even without a Develop node.
    DevelopSettings { matrix, as_shot, effective }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{Graph, NodeKind};

    const A: ImageId = ImageId(1);

    fn develop_node(edit: impl FnOnce(&mut Node)) -> Node {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Develop, [0.0, 0.0]);
        let mut n = g.node(id).unwrap().clone();
        edit(&mut n);
        n
    }

    fn raw(kelvin: Option<f32>, tint: Option<f32>, baseline: Option<f32>) -> CaptureInfo {
        CaptureInfo {
            raw: Some(true),
            as_shot_kelvin: kelvin,
            as_shot_tint: tint,
            baseline_exposure: baseline,
            ..Default::default()
        }
    }

    fn apply(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
        let mut o = [0.0; 3];
        for r in 0..3 {
            o[r] = m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2];
        }
        o
    }

    #[test]
    fn relative_matches_legacy_matrix_and_ignores_absolute_settings() {
        let n = develop_node(|n| {
            n.set_param("wb_relative", A, 1.0);
            n.set_param("shift_temp", A, 75.0);
            n.set_param("shift_tint", A, -40.0);
            n.set_param("wb", A, 1.0);
            n.set_param("temperature", A, 2000.0);
        });
        let settings = develop_settings(&n, A, None);
        assert_eq!(settings.matrix, Some(to_f32(&white_balance_matrix(75.0, -40.0))));
    }

    #[test]
    fn as_shot_has_no_matrix() {
        let n = develop_node(|_| {});
        let s = develop_settings(&n, A, Some(&raw(Some(5200.0), Some(8.0), None)));
        assert_eq!(s.matrix, None);
        assert_eq!(s.as_shot, (5200.0, 8.0));
        assert_eq!(s.effective, (5200.0, 8.0));
    }

    #[test]
    fn custom_equal_to_as_shot_has_no_matrix() {
        let n = develop_node(|n| {
            n.set_param("wb", A, 1.0);
            n.set_param("temperature", A, 5200.0);
            n.set_param("tint", A, 8.0);
        });
        let s = develop_settings(&n, A, Some(&raw(Some(5200.0), Some(8.0), None)));
        assert_eq!(s.matrix, None);
        assert_eq!(s.effective, (5200.0, 8.0));
    }

    #[test]
    fn custom_different_warms_or_cools() {
        let cap = raw(Some(5200.0), Some(0.0), None);
        let warm = develop_node(|n| {
            n.set_param("wb", A, 1.0);
            n.set_param("temperature", A, 8000.0);
        });
        let m = develop_settings(&warm, A, Some(&cap)).matrix.expect("matrix");
        let w = apply(&m, [1.0, 1.0, 1.0]);
        assert!(w[0] > w[2], "{w:?}");
        let cool = develop_node(|n| {
            n.set_param("wb", A, 1.0);
            n.set_param("temperature", A, 3200.0);
        });
        let m = develop_settings(&cool, A, Some(&cap)).matrix.expect("matrix");
        let w = apply(&m, [1.0, 1.0, 1.0]);
        assert!(w[2] > w[0], "{w:?}");
        let magenta = develop_node(|n| {
            n.set_param("wb", A, 1.0);
            n.set_param("temperature", A, 5200.0);
            n.set_param("tint", A, 40.0);
        });
        let m = develop_settings(&magenta, A, Some(&cap)).matrix.expect("matrix");
        let w = apply(&m, [1.0, 1.0, 1.0]);
        assert!(w[1] < w[0] && w[1] < w[2], "{w:?}");
    }

    #[test]
    fn missing_as_shot_values_fall_back_to_6500_0() {
        let n = develop_node(|n| {
            n.set_param("wb", A, 1.0);
            n.set_param("temperature", A, 6500.0);
        });
        for cap in [None, Some(raw(None, None, None))] {
            let s = develop_settings(&n, A, cap.as_ref());
            assert_eq!(s.as_shot, (6500.0, 0.0));
            assert_eq!(s.matrix, None);
        }
        let s = develop_settings(&n, A, Some(&raw(Some(4000.0), None, None)));
        assert_eq!(s.as_shot, (4000.0, 0.0));
        assert!(s.matrix.is_some());
    }

    #[test]
    fn a_preset_resolves_like_custom_with_its_values() {
        let cap = raw(Some(5200.0), Some(8.0), None);
        let day = develop_node(|n| {
            n.set_param("wb", A, 2.0);
        });
        let s = develop_settings(&day, A, Some(&cap));
        assert_eq!(s.effective, (5500.0, 10.0));
        let custom = develop_node(|n| {
            n.set_param("wb", A, 1.0);
            n.set_param("temperature", A, 5500.0);
            n.set_param("tint", A, 10.0);
        });
        let c = develop_settings(&custom, A, Some(&cap));
        assert!(s.matrix.is_some());
        assert_eq!(s.matrix, c.matrix);
        let expected = to_f32(&absolute_white_balance_matrix((5200.0, 8.0), (5500.0, 10.0)));
        assert_eq!(s.matrix, Some(expected));
    }

    #[test]
    fn wb_target_follows_the_mode() {
        let cap = raw(Some(5200.0), Some(8.0), None);
        let with = |wb: f32| {
            develop_node(|n| {
                n.set_param("wb", A, wb);
                n.set_param("temperature", A, 4321.0);
                n.set_param("tint", A, -7.0);
            })
        };
        assert_eq!(wb_target(&with(0.0), A, Some(&cap)), (5200.0, 8.0));
        assert_eq!(wb_target(&with(0.0), A, None), (6500.0, 0.0));
        assert_eq!(wb_target(&with(1.0), A, Some(&cap)), (4321.0, -7.0));
        for (i, &(_, k, t)) in WB_PRESETS.iter().enumerate().skip(2) {
            assert_eq!(wb_target(&with(i as f32), A, Some(&cap)), (k, t), "preset {i}");
        }
        assert_eq!(wb_target(&with(5.0), A, Some(&cap)), (2850.0, 0.0));
        assert_eq!(wb_target(&with(6.0), A, Some(&cap)), (3800.0, 21.0));
    }

    #[test]
    fn old_files_with_wb_0_or_1_load_unchanged() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Develop, [0.0, 0.0]);
        for (wb, t, tint) in [(0.0, 6500.0, 0.0), (1.0, 4000.0, 5.0)] {
            let node = g.node_mut(id).unwrap();
            node.set_param("wb", A, wb);
            node.set_param("temperature", A, t);
            node.set_param("tint", A, tint);
            let back = Graph::from_json(&g.to_json()).expect("loads");
            let n = back.node(id).unwrap();
            assert_eq!((n.choice("wb", A), n.param("temperature", A), n.param("tint", A)), (wb as usize, t, tint));
        }
    }
}
