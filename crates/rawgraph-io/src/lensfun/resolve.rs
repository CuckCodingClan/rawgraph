//! From the capture metadata of a file to the profile a Lens Correction node in Profile mode applies.

use super::convert::profile;
use super::{database, find_camera, find_lens};
use rawgraph_core::{CaptureInfo, LensfunProfile};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// The lensfun answer for one file.
#[derive(Clone, Debug, PartialEq)]
pub enum LensfunResult {
    /// The file names no lens (and no camera body that fixes one), so nothing can be looked up.
    NoLensName,
    /// lensfun has no entry for the lens; the string is the name the file gave.
    NoProfile(String),
    /// A lens entry was found but holds no usable data for this body / focal length.
    NoData { lens: String },
    Found { lens: String, focal_mm: f64, aperture: Option<f64>, profile: LensfunProfile },
}

impl LensfunResult {
    /// The profile to apply, if there is one.
    pub fn profile(&self) -> Option<&LensfunProfile> {
        match self {
            LensfunResult::Found { profile, .. } => Some(profile),
            _ => None,
        }
    }

    /// The info line of the node card, e.g. `Canon RF 28-70mm F2 L USM at 35 mm, f/2.8 (lensfun)`.
    pub fn info(&self) -> String {
        match self {
            LensfunResult::NoLensName => "No lens name in this file (lensfun cannot look it up)".to_owned(),
            LensfunResult::NoProfile(lens) => format!("No profile for {lens} (lensfun has none)"),
            LensfunResult::NoData { lens } => format!("{lens}: lensfun has no data for this camera / focal length"),
            LensfunResult::Found { lens, focal_mm, aperture, .. } => {
                let f = format!("{focal_mm:.1}").trim_end_matches('0').trim_end_matches('.').to_owned();
                match aperture {
                    Some(a) => {
                        let a = format!("{a:.1}").trim_end_matches('0').trim_end_matches('.').to_owned();
                        format!("{lens} at {f} mm, f/{a} (lensfun)")
                    }
                    None => format!("{lens} at {f} mm (lensfun)"),
                }
            }
        }
    }
}

/// Key of the lookup memo: everything `resolve` reads, floats as bits.
type Key = (Option<String>, Option<String>, Option<String>, Option<u32>, Option<u32>);

type Memo = Mutex<HashMap<Key, LensfunResult>>;

/// [`resolve`] with a memo: the Lens Correction node asks on every evaluation, and the fuzzy lookup
/// splits several hundred names. The memo is bounded (cleared when it grows past 256 entries).
pub fn resolve_cached(info: &CaptureInfo) -> LensfunResult {
    static MEMO: OnceLock<Memo> = OnceLock::new();
    let key: Key = (info.make.clone(), info.model.clone(), info.lens.clone(), info.focal_mm.map(f32::to_bits), info.aperture.map(f32::to_bits));
    let memo = MEMO.get_or_init(Mutex::default);
    if let Some(hit) = memo.lock().ok().and_then(|m| m.get(&key).cloned()) {
        return hit;
    }
    let result = resolve(info);
    if let Ok(mut m) = memo.lock() {
        if m.len() >= 256 {
            m.clear();
        }
        m.insert(key, result.clone());
    }
    result
}

/// Looks the file's lens up. The camera body (`make` / `model`) selects the mount and crop factor;
/// an unknown body counts as a full-frame body that takes any mount. Without a focal length the
/// lens name decides nothing about the zoom position, so the result is `NoData`.
pub fn resolve(info: &CaptureInfo) -> LensfunResult {
    let Some(name) = info.lens.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return LensfunResult::NoLensName;
    };
    let db = database();
    let camera = info.model.as_deref().and_then(|m| find_camera(db, info.make.as_deref(), m));
    let Some(lens) = find_lens(db, name, camera) else {
        return LensfunResult::NoProfile(name.to_owned());
    };
    let label = lens.models.first().cloned().unwrap_or_else(|| name.to_owned());
    let crop = camera.map_or(1.0, |c| c.crop);
    let Some(focal) = info.focal_mm.map(f64::from).filter(|f| f.is_finite() && *f > 0.0) else {
        return LensfunResult::NoData { lens: label };
    };
    let aperture = info.aperture.map(f64::from).filter(|a| a.is_finite() && *a > 0.0);
    let profile = profile(lens, crop, focal, aperture);
    if profile.is_empty() {
        return LensfunResult::NoData { lens: label };
    }
    LensfunResult::Found { lens: label, focal_mm: focal, aperture, profile }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(model: &str, lens: &str, focal: f32, aperture: f32) -> CaptureInfo {
        CaptureInfo {
            make: Some("Canon".into()),
            model: Some(model.into()),
            lens: Some(lens.into()),
            focal_mm: Some(focal),
            aperture: Some(aperture),
            ..Default::default()
        }
    }

    #[test]
    fn found_lenses_give_a_full_profile_and_the_info_line() {
        let r = resolve(&capture("Canon EOS R5", "RF28-70mm F2 L USM", 35.0, 2.8));
        assert_eq!(r.info(), "Canon RF 28-70mm F2 L USM at 35 mm, f/2.8 (lensfun)");
        let p = r.profile().expect("profile");
        assert!(p.distortion.is_some() && p.tca.is_some() && p.vignette.is_some());
        let r = resolve(&capture("Canon EOS R6", "EF70-200mm f/2.8L IS II USM", 135.0, 4.0));
        assert!(r.info().starts_with("Canon EF 70-200mm f/2.8L IS II USM at 135 mm, f/4"), "{}", r.info());
        assert!(r.profile().is_some());
        let r = resolve(&capture("Canon EOS R6", "RF24-105mm F4-7.1 IS STM", 24.0, 4.0));
        assert!(r.profile().and_then(|p| p.distortion).is_some());
    }

    #[test]
    fn the_sigma_has_no_profile_and_says_so() {
        let r = resolve(&capture("Canon EOS R5", "Sigma 14-24mm F2.8 DG HSM", 14.0, 2.8));
        assert_eq!(r, LensfunResult::NoProfile("Sigma 14-24mm F2.8 DG HSM".into()));
        assert_eq!(r.info(), "No profile for Sigma 14-24mm F2.8 DG HSM (lensfun has none)");
        assert!(r.profile().is_none());
    }

    #[test]
    fn missing_data_is_reported_not_guessed() {
        assert_eq!(resolve(&CaptureInfo::default()), LensfunResult::NoLensName);
        let mut c = capture("Canon EOS R5", "RF28-70mm F2 L USM", 35.0, 2.8);
        c.focal_mm = None;
        assert!(matches!(resolve(&c), LensfunResult::NoData { .. }));
        // Without an aperture the distortion still applies, the vignetting does not.
        let mut c = capture("Canon EOS R5", "RF28-70mm F2 L USM", 35.0, 2.8);
        c.aperture = None;
        let r = resolve(&c);
        let p = r.profile().expect("profile");
        assert!(p.distortion.is_some() && p.vignette.is_none());
        assert_eq!(r.info(), "Canon RF 28-70mm F2 L USM at 35 mm (lensfun)");
    }
}
