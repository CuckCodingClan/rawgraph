use std::path::Path;

use exif::{In, Tag};
use rawgraph_core::{MetaEdits, MetaKey};
use rawgraph_io::{read_full_export_metadata, save_avif8, save_srgb8_with, save_webp8, FullExif, SaveOptions};

#[test]
fn full_exif_export_formats_keep_arbitrary_fields_and_write_output_dimensions() {
    let mut md = read_full_export_metadata(Path::new("no-such-source.jpg"));
    let mut edits = MetaEdits::default();
    edits.set(MetaKey::exif("BodySerialNumber"), "RG123");
    edits.set(MetaKey::exif("InteroperabilityIndex"), "R98");
    edits.set(MetaKey::exif("GPSSatellites"), "3, 5, 6");
    assert!(md.full.as_mut().unwrap().apply_edits(&[edits], Path::new("src.jpg")).is_empty());
    let options = SaveOptions { overwrite: true, embed_profile: false, metadata: Some(md), ..Default::default() };
    let dir = std::env::temp_dir().join(format!("rawgraph-full-exif-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    for ext in ["jpg", "png", "webp", "tiff", "avif"] {
        let path = dir.join(format!("test.{ext}"));
        let rgb = [90_u8; 16 * 12 * 3];
        match ext {
            "avif" => save_avif8(&path, 16, 12, &rgb, &options),
            "webp" => save_webp8(&path, 16, 12, &[255_u8; 16 * 12 * 4], true, &options),
            _ => save_srgb8_with(&path, 16, 12, &rgb, &options),
        }.unwrap_or_else(|e| panic!("{ext}: {e}"));
        let full = FullExif::read(&path).unwrap();
        let exif = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(std::fs::File::open(&path).unwrap())).unwrap();
        for (tag, text) in [(Tag::BodySerialNumber, "RG123"), (Tag::InteroperabilityIndex, "R98"), (Tag::GPSSatellites, "3, 5, 6")] {
            let field = exif.get_field(tag, In::PRIMARY).unwrap();
            assert!(matches!(&field.value, exif::Value::Ascii(parts) if parts.first().is_some_and(|p| p.as_slice() == text.as_bytes())), "{ext}: {tag}");
        }
        // Reading the export must also permit subsequent edits across all sub-IFDs.
        let mut full = full;
        let mut exclude = MetaEdits::default();
        exclude.exclude(MetaKey::exif("GPSSatellites"));
        assert!(full.apply_edits(&[exclude], &path).is_empty());
        for (tag, value) in [(Tag::PixelXDimension, 16), (Tag::PixelYDimension, 12), (Tag::Orientation, 1), (Tag::ColorSpace, 1)] {
            assert_eq!(exif.get_field(tag, In::PRIMARY).and_then(|f| f.value.get_uint(0)), Some(value), "{ext}: {tag}");
        }
        if ext == "tiff" {
            assert_eq!(image::open(&path).unwrap().to_rgb8().as_raw().as_slice(), rgb.as_slice());
        }
    }
    std::fs::remove_dir_all(dir).expect("remove test outputs");
}
