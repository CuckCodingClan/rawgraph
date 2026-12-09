use std::path::Path;

use exif::{Context, In, Reader, Tag};
use rawgraph_core::{MetaEdits, MetaKey};

use super::{children, exif_blob, long_entry, serialize_ifd, short_entry, text_entry, Entry};
use crate::{ExportMetadata, FullExif};

fn source() -> exif::Exif {
    // Construct offsets for a source with all four IFDs and a separate IFD1 thumbnail.
    let (mut child, pointers) = children(
        vec![short_entry(Tag::PixelXDimension.number(), 4000), short_entry(Tag::ColorSpace.number(), 3),
            text_entry(Tag::LensMake.number(), "Lens brand"), text_entry(Tag::MakerNote.number(), "Do not relocate"),
            Entry::New { tag: Tag::ExposureBiasValue.number(), typ: 10, count: 1,
                data: [(-1_i32).to_le_bytes(), 3_i32.to_le_bytes()].concat() }],
        vec![text_entry(Tag::GPSSatellites.number(), "2, 4, 9")],
        vec![text_entry(Tag::InteroperabilityIndex.number(), "R98")],
        8,
    );
    let start = 8 + child.len() as u32;
    let mut ifd0 = vec![short_entry(Tag::Orientation.number(), 6), long_entry(Tag::StripOffsets.number(), 12),
        long_entry(Tag::ImageWidth.number(), 4000), text_entry(Tag::Artist.number(), "Source Photographer"),
        Entry::New { tag: 65000, typ: 12, count: 1, data: 2.5_f64.to_le_bytes().to_vec() }];
    ifd0.extend(pointers);
    let table_end = 2 + 12 * ifd0.len();
    let mut bytes = serialize_ifd(ifd0, start);
    let thumb_base = start + bytes.len() as u32;
    bytes[table_end..table_end + 4].copy_from_slice(&thumb_base.to_le_bytes());
    child.extend(bytes);
    child.extend(serialize_ifd(vec![text_entry(Tag::Model.number(), "Thumbnail-only")], thumb_base));
    let blob = [b"II*\0".as_slice(), &start.to_le_bytes(), &child].concat();
    Reader::new().read_raw(blob).expect("synthetic source must parse")
}

fn rewrite(full: FullExif, srgb: bool) -> exif::Exif {
    let md = ExportMetadata { full: Some(Box::new(full)), ..Default::default() };
    Reader::new().read_raw(exif_blob(&md, srgb, (640, 480))).expect("exported EXIF must parse")
}

#[test]
fn full_exif_round_trips_all_four_ifds_without_copying_source_layout() {
    let exif = source();
    assert!(exif.get_field(Tag::Model, In::THUMBNAIL).is_some());
    let full = FullExif::from_exif(&exif);
    let output = rewrite(full.clone(), false);
    let survivors = FullExif::from_exif(&output);
    assert_eq!(survivors, full);
    assert_eq!(full.fields.len(), 6);
    for tag in [Tag::StripOffsets, Tag::ImageWidth, Tag::MakerNote, Tag::Model] {
        assert!(output.fields().all(|f| f.tag != tag), "{tag}");
    }
    let uint = |tag| output.get_field(tag, In::PRIMARY).and_then(|f| f.value.get_uint(0));
    assert_eq!(uint(Tag::Orientation), Some(1));
    assert_eq!(uint(Tag::ColorSpace), Some(0xffff));
    assert_eq!(uint(Tag::PixelXDimension), Some(640));
    assert_eq!(uint(Tag::PixelYDimension), Some(480));
}

#[test]
fn full_exif_edits_arbitrary_tags_and_warn_without_losing_bad_sets() {
    let mut full = FullExif::from_exif(&source());
    let old = full.fields.iter().find(|f| f.tag == Tag::ExposureBiasValue).unwrap().clone();
    let mut edits = MetaEdits::default();
    edits.exclude(MetaKey::exif("LensMake"));
    edits.set(MetaKey::exif("ExposureBiasValue"), "1/0");
    edits.set(MetaKey::exif("FNumber"), "f/2.8");
    edits.set(MetaKey::exif("ExposureTime"), "1/250 s");
    edits.set(MetaKey::exif("FocalLengthIn35mmFilm"), "35 mm");
    let unknown = Tag(Context::Tiff, 65000);
    edits.set(MetaKey::exif(&unknown.to_string()), "-2.25");
    let warnings = full.apply_edits(&[edits], Path::new("image.jpg"));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("ExposureBiasValue"));
    assert!(full.fields.contains(&old));
    assert!(full.fields.iter().all(|f| f.tag != Tag::LensMake));
    let data = |tag| full.fields.iter().find(|f| f.tag == tag).unwrap().data.as_slice();
    assert_eq!(data(unknown), (-2.25_f64).to_le_bytes());
    assert_eq!(data(Tag::FNumber), [14_u32.to_le_bytes(), 5_u32.to_le_bytes()].concat().as_slice());
    assert_eq!(data(Tag::ExposureTime), [1_u32.to_le_bytes(), 250_u32.to_le_bytes()].concat().as_slice());
    assert_eq!(data(Tag::FocalLengthIn35mmFilm), 35_u16.to_le_bytes());
}

#[test]
fn full_exif_accepts_displayed_gps_values() {
    let mut full = FullExif::default();
    let mut edits = MetaEdits::default();
    edits.set(MetaKey::exif("GPSLatitude"), "47 deg 4 min 12.5 sec N");
    edits.set(MetaKey::exif("GPSLatitudeRef"), "N");
    edits.set(MetaKey::exif("GPSTimeStamp"), "01:02:03.5");
    assert!(full.apply_edits(&[edits], Path::new("a.jpg")).is_empty());
    let exif = rewrite(full, true);
    let data = |tag| &exif.get_field(tag, In::PRIMARY).unwrap().value;
    assert!(matches!(data(Tag::GPSLatitude), exif::Value::Rational(r) if r[2].num == 25 && r[2].denom == 2));
    assert!(matches!(data(Tag::GPSTimeStamp), exif::Value::Rational(r) if r[2].num == 7 && r[2].denom == 2));
}

#[test]
fn full_exif_gps_pointer_only_when_fields_remain() {
    let mut full = FullExif::from_exif(&source());
    let has_pointer = |exif: exif::Exif| {
        // Scan only the IFD0 directory (the EXIF parser does not expose pointer fields).
        let count = u16::from_le_bytes(exif.buf()[8..10].try_into().unwrap()) as usize;
        exif.buf()[10..10 + count * 12].as_chunks::<12>().0.iter().any(|e| {
            e[..2] == Tag::GPSInfoIFDPointer.number().to_le_bytes()
        })
    };
    assert!(has_pointer(rewrite(full.clone(), true)));
    let mut edits = MetaEdits::default();
    edits.exclude(MetaKey::exif("GPSSatellites"));
    assert!(full.apply_edits(&[edits], Path::new("a.jpg")).is_empty());
    assert!(!has_pointer(rewrite(full, true)));
}

#[test]
fn full_exif_migrated_gps_off_removes_even_other_gps_tags() {
    let mut full = FullExif::from_exif(&source());
    let mut edits = MetaEdits::default();
    for tag in [Tag::GPSLatitude, Tag::GPSLatitudeRef, Tag::GPSLongitude, Tag::GPSLongitudeRef,
        Tag::GPSAltitude, Tag::GPSAltitudeRef] {
        edits.exclude(MetaKey::exif(&tag.to_string()));
    }
    assert!(full.apply_edits(&[edits], Path::new("a.jpg")).is_empty());
    assert!(rewrite(full, true).fields().all(|f| f.tag.context() != Context::Gps));
}

#[test]
fn full_exif_reads_big_endian_numeric_values_into_little_endian_bytes() {
    let input = b"MM\0*\0\0\0\x08\0\x02\
                  \x01\x28\0\x03\0\0\0\x01\0\x02\0\0\
                  \x01\x1a\0\x05\0\0\0\x01\0\0\0\x26\
                  \0\0\0\0\0\0\x01\x2c\0\0\0\x01";
    let full = FullExif::from_exif(&Reader::new().read_raw(input.to_vec()).unwrap());
    let data = |tag| full.fields.iter().find(|f| f.tag == tag).unwrap().data.as_slice();
    assert_eq!(data(Tag::XResolution), [300_u32.to_le_bytes(), 1_u32.to_le_bytes()].concat().as_slice());
    assert_eq!(data(Tag::ResolutionUnit), 2_u16.to_le_bytes());
}

#[test]
fn full_exif_round_trips_sony_arw_when_available() {
    let path = Path::new("/mnt/nas/tmp/rawgraph-work/zoom-raw-fixture/Sony-a7III.ARW");
    if !path.is_file() { return; }
    let full = FullExif::read(path).expect("source EXIF");
    assert!(full.fields.iter().any(|f| f.tag == Tag::Make));
    assert!(full.fields.iter().any(|f| f.tag.context() == Context::Exif));
    let output = FullExif::from_exif(&rewrite(full.clone(), true));
    // Cameras do not necessarily sort their IFDs; the output writer does.
    let sorted = |exif: FullExif| {
        let mut fields = exif.fields;
        fields.sort_by_key(|f| f.tag);
        fields
    };
    assert_eq!(sorted(output), sorted(full));
}
