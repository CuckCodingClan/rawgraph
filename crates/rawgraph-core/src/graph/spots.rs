//! Spot Removal data: heal / clone spots in normalised coordinates of the node's input frame.

use serde::{Deserialize, Serialize};

/// Most spots one Spot Removal holds for one image.
pub const MAX_SPOTS: usize = 2_000;
/// Smallest and largest spot radius, as a fraction of the image's short side.
pub const SPOT_RADIUS_MIN: f32 = 0.002;
pub const SPOT_RADIUS_MAX: f32 = 0.25;

/// How a spot is filled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpotMode {
    /// Texture from the source, colour and brightness from around the destination.
    #[default]
    Heal,
    /// The source disc is copied as it is.
    Clone,
}

/// One spot: the disc around `dst` is replaced by the disc around `src`.
/// Positions are 0..1 over the width and height of the node's input image; `radius` is a fraction of
/// the short side, `feather` (soft edge, share of the radius) and `opacity` are 0..1.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Spot {
    pub mode: SpotMode,
    pub dst: [f32; 2],
    pub src: [f32; 2],
    pub radius: f32,
    pub feather: f32,
    pub opacity: f32,
}

/// Brings every value of every spot into its range (non-finite values stay and fail validation).
pub fn clamp_spots(spots: &mut [Spot]) {
    for s in spots {
        for v in s.dst.iter_mut().chain(s.src.iter_mut()) {
            *v = v.clamp(0.0, 1.0);
        }
        s.radius = s.radius.clamp(SPOT_RADIUS_MIN, SPOT_RADIUS_MAX);
        s.feather = s.feather.clamp(0.0, 1.0);
        s.opacity = s.opacity.clamp(0.0, 1.0);
    }
}

/// Checks the spots against the limits.
pub fn validate_spots(spots: &[Spot]) -> Result<(), String> {
    if spots.len() > MAX_SPOTS {
        return Err(format!("{} spots exceed the limit of {MAX_SPOTS}", spots.len()));
    }
    let ok = |v: f32, lo: f32, hi: f32| v.is_finite() && (lo..=hi).contains(&v);
    for (i, s) in spots.iter().enumerate() {
        if !s.dst.iter().chain(s.src.iter()).all(|v| ok(*v, 0.0, 1.0)) {
            return Err(format!("spot {i} has a position outside 0..1"));
        }
        if !ok(s.radius, SPOT_RADIUS_MIN, SPOT_RADIUS_MAX) {
            return Err(format!("spot {i} radius {} is outside {SPOT_RADIUS_MIN}..{SPOT_RADIUS_MAX}", s.radius));
        }
        if !ok(s.feather, 0.0, 1.0) || !ok(s.opacity, 0.0, 1.0) {
            return Err(format!("spot {i} feather or opacity is outside 0..1"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot() -> Spot {
        Spot { mode: SpotMode::Heal, dst: [0.5, 0.5], src: [0.2, 0.3], radius: 0.02, feather: 0.5, opacity: 1.0 }
    }

    #[test]
    fn valid_spot_passes_and_limits_hold() {
        assert!(validate_spots(&[spot()]).is_ok());
        let mut many = vec![spot(); MAX_SPOTS];
        assert!(validate_spots(&many).is_ok());
        many.push(spot());
        assert!(validate_spots(&many).unwrap_err().contains("exceed"));
    }

    #[test]
    fn bad_values_are_rejected() {
        let cases: [fn(&mut Spot); 7] = [
            |s| s.dst[0] = f32::NAN,
            |s| s.src[1] = 1.5,
            |s| s.dst[1] = -0.1,
            |s| s.radius = 0.0,
            |s| s.radius = 0.9,
            |s| s.feather = 2.0,
            |s| s.opacity = f32::INFINITY,
        ];
        for set in cases {
            let mut s = spot();
            set(&mut s);
            assert!(validate_spots(&[s]).is_err(), "{s:?}");
        }
    }

    #[test]
    fn clamp_brings_values_into_range_but_keeps_nan() {
        let mut v = vec![Spot { dst: [-1.0, 2.0], radius: 5.0, feather: -1.0, opacity: 3.0, ..spot() }, Spot { radius: f32::NAN, ..spot() }];
        clamp_spots(&mut v);
        assert!(validate_spots(&v[..1]).is_ok());
        assert!(validate_spots(&v[1..]).is_err());
    }

    #[test]
    fn node_stores_spots_per_image_and_round_trips_in_the_graph() {
        use crate::graph::{Graph, ImageId, Mode, NodeData, NodeKind};
        let (a, b) = (ImageId(1), ImageId(2));
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::SpotRemoval, [0.0; 2]);
        assert_eq!(g.node(id).unwrap().mode, Mode::Individual);
        let n = g.node_mut(id).unwrap();
        assert!(n.set_data(a, Some(NodeData::Spots(vec![spot()]))));
        assert!(n.data(a).is_some() && n.data(b).is_none(), "per image");
        // Out-of-range values are clamped on the way in; non-finite ones refused.
        assert!(n.set_data(b, Some(NodeData::Spots(vec![Spot { radius: 9.0, ..spot() }]))));
        assert!(matches!(n.data(b), Some(NodeData::Spots(v)) if v[0].radius <= SPOT_RADIUS_MAX));
        assert!(!n.set_data(b, Some(NodeData::Spots(vec![Spot { opacity: f32::NAN, ..spot() }]))));
        // Another kind refuses spots, and Spot Removal refuses other data.
        let other = g.add_node(NodeKind::Draw, [0.0; 2]);
        assert!(!g.node_mut(other).unwrap().set_data(a, Some(NodeData::Spots(vec![spot()]))));
        assert!(!g.node_mut(id).unwrap().set_data(a, Some(NodeData::Strokes(Vec::new()))));
        assert_eq!(Graph::from_json(&g.to_json()), Ok(g));
    }

    #[test]
    fn serde_round_trip() {
        let v = vec![spot(), Spot { mode: SpotMode::Clone, ..spot() }];
        let json = serde_json::to_string(&v).unwrap();
        assert!(json.contains("\"Clone\"") && json.contains("\"Heal\""));
        assert_eq!(serde_json::from_str::<Vec<Spot>>(&json).unwrap(), v);
    }
}
