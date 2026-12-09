//! `read_all_metadata`: the fields of a file as Metadata node keys, on a synthetic JPEG.

use rawgraph_core::MetaKey;
use rawgraph_io::*;

#[test]
fn lists_exif_fields_with_the_names_of_the_metadata_panel() {
    let dir = std::env::temp_dir().join(format!("rawgraph-io-allmeta-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let p = dir.join("a.jpg");
    let md = ExportMetadata {
        make: Some("SONY".into()),
        model: Some("ILCE-7M4".into()),
        artist: Some("A. Photographer".into()),
        copyright: Some("(c) Test".into()),
        iso: Some(640),
        gps: Some(GpsInfo { latitude: 47.07, longitude: 15.44, altitude_m: None }),
        ..Default::default()
    };
    let o = SaveOptions { jpeg_quality: 90, overwrite: true, embed_profile: false, metadata: Some(md), ..Default::default() };
    save_srgb8_with(&p, 8, 8, &vec![90u8; 8 * 8 * 3], &o).expect("write");

    let fields = read_all_metadata(&p);
    let get = |name: &str| fields.iter().find(|(k, _)| *k == MetaKey::exif(name)).map(|(_, v)| v.as_str());
    assert_eq!(get("Make"), Some("SONY"), "quotes of the EXIF display are removed: {fields:?}");
    assert_eq!(get("Model"), Some("ILCE-7M4"));
    assert_eq!(get("Artist"), Some("A. Photographer"));
    assert_eq!(get("Copyright"), Some("(c) Test"));
    assert!(get("PhotographicSensitivity").is_some_and(|v| v.contains("640")), "{fields:?}");
    assert!(get("GPSLatitude").is_some() && get("GPSLongitude").is_some(), "{fields:?}");
    // Only the node's groups; the panel's summary groups and the File lines are not repeated.
    assert!(fields.iter().all(|(k, _)| ["EXIF", "IPTC", "XMP"].contains(&k.group.as_str())), "{fields:?}");
    assert!(!fields.iter().any(|(k, _)| k.name == "Path" || k.name == "Size"));
    // No duplicated key + value.
    for (i, a) in fields.iter().enumerate() {
        assert!(!fields[..i].contains(a), "duplicate {a:?}");
    }
    assert!(read_all_metadata(&dir.join("missing.jpg")).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
