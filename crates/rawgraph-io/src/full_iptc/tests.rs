use std::path::Path;

use rawgraph_core::{MetaEdits, MetaKey};

use super::{embed_jpeg, Iptc};
use crate::{apply_meta_edits, read_all_metadata, read_full_export_metadata, save_srgb8_with, FullExif, SaveOptions};

const SOURCE: &[u8] = b"\x1c\x02\x19\0\x04caf\xe9\x1c\x02\x19\0\x03old\x1c\x02\x50\0\x05Alice\x1c\x02\x6e\0\x06agency\x1c\x02\xf0\0\x03\x00\xff\x1c";

#[test]
fn full_iptc_jpeg_and_tiff_round_trip() {
    let dir = std::env::temp_dir().join(format!("rawgraph-iim-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pixels = [90_u8; 8 * 8 * 3];
    for ext in ["jpg", "tiff"] {
        let source = dir.join(format!("source.{ext}"));
        let target = dir.join(format!("out.{ext}"));
        let mut options = SaveOptions { overwrite: true, embed_profile: false, ..Default::default() };
        if ext == "jpg" {
            // Construct a legacy Latin-1 APP13 independently of IIM byte generation.
            save_srgb8_with(&source, 8, 8, &pixels, &options).unwrap();
            let jpeg = std::fs::read(&source).unwrap();
            std::fs::write(&source, embed_jpeg(jpeg, SOURCE).unwrap()).unwrap();
        } else {
            let full = FullExif { iptc: Iptc::parse(SOURCE), ..Default::default() };
            options.metadata = Some(crate::ExportMetadata { full: Some(Box::new(full)), ..Default::default() });
            save_srgb8_with(&source, 8, 8, &pixels, &options).unwrap();
        }
        let fields = read_all_metadata(&source);
        assert!(fields.contains(&(MetaKey::iptc("Keywords"), "café".into())));
        let mut edits = MetaEdits::default();
        edits.set(MetaKey::iptc("Keywords"), "Crème, Thé; Café");
        edits.exclude(MetaKey::iptc("By-line"));
        edits.set(MetaKey::iptc("2:240"), "0x102030");
        let (md, notes) = apply_meta_edits(read_full_export_metadata(&source), &[edits], &source);
        assert!(notes.is_empty(), "{notes:?}");
        options.metadata = Some(md);
        save_srgb8_with(&target, 8, 8, &pixels, &options).unwrap();
        let output = Iptc::read(&target);
        assert_eq!(output.0[0].bytes, b"\x1b%G");
        let keys: Vec<_> = output.0.iter().filter(|f| f.name() == "Keywords").map(super::Dataset::text).collect();
        assert_eq!(keys, ["Crème", "Thé", "Café"]);
        let fields = read_all_metadata(&target);
        assert!(fields.contains(&(MetaKey::iptc("Credit"), "agency".into())));
        assert!(fields.contains(&(MetaKey::iptc("2:240"), "0x102030".into())));
        assert!(!fields.iter().any(|(k, _)| k == &MetaKey::iptc("By-line")));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn full_iptc_project_keywords_win_unless_excluded() {
    let make = || crate::ExportMetadata {
        full: Some(Box::new(FullExif { iptc: Iptc::parse(SOURCE), ..Default::default() })),
        keywords: vec!["Project|One".into(), "Two".into()], ..Default::default()
    };
    let mut edit = MetaEdits::default();
    edit.set(MetaKey::iptc("Keywords"), "edited");
    let (md, _) = apply_meta_edits(make(), &[edit], Path::new("a.jpg"));
    let keys: Vec<_> = md.full.unwrap().iptc.0.into_iter().filter(|f| f.name() == "Keywords").map(|f| f.text()).collect();
    assert_eq!(keys, ["Project|One", "Two"]);
    let mut edit = MetaEdits::default();
    edit.exclude(MetaKey::iptc("Keywords"));
    let (md, _) = apply_meta_edits(make(), &[edit], Path::new("a.jpg"));
    assert!(md.full.unwrap().iptc.0.iter().all(|f| f.name() != "Keywords"));
    assert_eq!(md.keywords, ["Project|One", "Two"]);
}
