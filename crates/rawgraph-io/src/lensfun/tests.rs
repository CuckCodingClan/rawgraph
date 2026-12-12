//! Tests against the bundled database: the four lenses of the issue on both bodies.

use super::*;

/// EXIF strings as Canon writes them (`Make` = "Canon", `Model` = "Canon EOS R5").
const R5: &str = "Canon EOS R5";
const R6: &str = "Canon EOS R6";
const RF_28_70: &str = "RF28-70mm F2 L USM";
const RF_24_105: &str = "RF24-105mm F4-7.1 IS STM";
const EF_70_200: &str = "EF70-200mm f/2.8L IS II USM";
const SIGMA_14_24: &str = "Sigma 14-24mm F2.8 DG HSM";

fn lens_for(body: &str, lens: &str) -> Option<String> {
    let db = database();
    let camera = find_camera(db, Some("Canon"), body)?;
    find_lens(db, lens, Some(camera)).map(|l| l.models[0].clone())
}

#[test]
fn database_is_loaded() {
    let db = database();
    assert!(db.lenses.len() > 300, "{}", db.lenses.len());
    assert!(db.cameras.len() > 200, "{}", db.cameras.len());
    assert!(db.mounts.iter().any(|m| m.name == "Canon RF" && m.compat.iter().any(|c| c == "Canon EF")));
}

#[test]
fn both_bodies_are_found_with_their_mount_and_crop() {
    for (model, name) in [(R5, "Canon EOS R5"), (R6, "Canon EOS R6")] {
        let c = find_camera(database(), Some("Canon"), model).expect("camera");
        assert_eq!((c.models[0].as_str(), c.mount.as_str(), c.crop), (name, "Canon RF", 1.0));
    }
}

#[test]
fn the_three_canon_lenses_match_on_both_bodies() {
    for body in [R5, R6] {
        assert_eq!(lens_for(body, RF_28_70).as_deref(), Some("Canon RF 28-70mm F2 L USM"), "{body}");
        assert_eq!(lens_for(body, RF_24_105).as_deref(), Some("Canon RF 24-105mm F4-7.1 IS STM"), "{body}");
        assert_eq!(lens_for(body, EF_70_200).as_deref(), Some("Canon EF 70-200mm f/2.8L IS II USM"), "{body}");
    }
}

#[test]
fn the_sigma_14_24_has_no_profile() {
    for body in [R5, R6] {
        assert_eq!(lens_for(body, SIGMA_14_24), None, "{body}");
    }
    // Also with the maker's usual EXIF suffix, and without any camera.
    assert!(find_lens(database(), "Sigma 14-24mm F2.8 DG HSM | Art 019", None).is_none());
}

#[test]
fn similar_lenses_are_not_confused() {
    // Same family, other numbers: the F2.8 IS STM must not be taken for the F2 L.
    assert_eq!(lens_for(R5, "RF28-70mm F2.8 IS STM").as_deref(), Some("Canon RF 28-70mm F2.8 IS STM"));
    assert_eq!(lens_for(R5, "RF24-105mm F4 L IS USM").as_deref(), Some("Canon RF 24-105mm F4L IS USM"));
    assert_eq!(lens_for(R5, "EF70-200mm f/2.8L IS USM").as_deref(), Some("Canon EF 70-200mm f/2.8L IS USM"));
    assert_eq!(lens_for(R5, "RF99-999mm F1 L USM"), None);
    assert_eq!(lens_for(R5, ""), None);
}

#[test]
fn ef_lenses_do_not_fit_a_body_whose_mount_does_not_list_ef() {
    let db = database();
    let ef = find_lens(db, EF_70_200, None).expect("lens");
    assert!(ef.mounts.iter().any(|m| m == "Canon EF"));
    assert!(!db.mount_fits("Canon EF", "Canon RF"), "an RF lens cannot sit on an EF body");
    assert!(db.mount_fits("Canon RF", "Canon EF"));
}

#[test]
fn profiles_of_the_canon_lenses_interpolate() {
    let db = database();
    let r5 = find_camera(db, Some("Canon"), R5).expect("camera");
    let lens = find_lens(db, RF_28_70, Some(r5)).expect("lens");
    // 35 mm is a calibrated focal length: the file's numbers come back unchanged.
    let d = interpolate_distortion(lens, r5.crop, 35.0).expect("distortion");
    assert_eq!(d.model, model::DistModel::PtLens { a: 0.0142406, b: -0.0368082, c: 0.0227975 });
    let t = interpolate_tca(lens, r5.crop, 35.0).expect("tca");
    assert_eq!(t.model, model::TcaModel::Poly3 { vr: 1.0000797, vb: 1.0000553, cr: 0.0, cb: 0.0, br: 0.0, bb: 0.0 });
    // f/2.8 at 28 mm: calibrated, distance 1000.
    let v = interpolate_vignetting(lens, r5.crop, 28.0, 2.8, 1000.0).expect("vignetting");
    assert_eq!(v.k, [-0.4724, -0.1593, 0.0349]);
    // In between: some value between the neighbours, never an error.
    assert!(interpolate_vignetting(lens, r5.crop, 31.0, 3.2, 1000.0).is_some());
    let mid = interpolate_distortion(lens, r5.crop, 38.0).expect("distortion");
    assert!(matches!(mid.model, model::DistModel::PtLens { .. }));
}
