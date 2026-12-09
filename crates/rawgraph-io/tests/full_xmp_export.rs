use rawgraph_core::{MetaEdits, MetaKey};
use rawgraph_io::{apply_meta_edits, read_all_metadata, read_export_metadata, read_full_export_metadata, read_xmp_packet, save_avif8, save_srgb8_with, save_webp8, SaveOptions};

const SOURCE: &str = "<rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
    <rdf:Description rdf:about='' xmlns:custom='urn:original' custom:Retain='yes'>\
    <custom:Arbitrary>source text</custom:Arbitrary></rdf:Description></rdf:RDF>";
const LEGACY: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:lr=\"http://ns.adobe.com/lightroom/1.0/\"><dc:subject><rdf:Bag><rdf:li>Lake</rdf:li></rdf:Bag></dc:subject><lr:hierarchicalSubject><rdf:Bag><rdf:li>Place|Lake</rdf:li></rdf:Bag></lr:hierarchicalSubject></rdf:Description></rdf:RDF></x:xmpmeta>\n<?xpacket end=\"w\"?>";

#[test]
fn full_iptc_xmp_to_png_webp_and_avif_but_legacy_keeps_keyword_only_packet() {
    let dir = std::env::temp_dir().join(format!("rawgraph-xmp-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pixels = [90_u8; 16 * 16 * 3];
    let source = dir.join("source.jpg");
    let sidecar = dir.join("source.jpg.xmp");
    let mut options = SaveOptions { overwrite: true, embed_profile: false, ..Default::default() };
    save_srgb8_with(&source, 16, 16, &pixels, &options).unwrap();
    std::fs::write(&sidecar, SOURCE).unwrap();

    let mut legacy = read_export_metadata(&source);
    legacy.keywords = vec!["Place|Lake".into()];
    options.metadata = Some(legacy);
    let old_output = dir.join("legacy.jpg");
    save_srgb8_with(&old_output, 16, 16, &pixels, &options).unwrap();
    assert_eq!(read_xmp_packet(&old_output).as_deref(), Some(LEGACY));
    assert!(!read_all_metadata(&old_output).iter().any(|(key, _)| key.group == "IPTC"));

    let mut md = read_full_export_metadata(&source);
    md.keywords = vec!["Place|Lake".into()];
    let mut e = MetaEdits::default();
    e.set(MetaKey::iptc("By-line"), "Ana");
    e.set(MetaKey::iptc("Caption"), "A & B");
    e.set(MetaKey::iptc("Special instructions"), "Crop square");
    e.set(MetaKey::iptc("Date created"), "20261009");
    e.set(MetaKey::iptc("2:240"), "0x00ff");
    let (md, notes) = apply_meta_edits(md, &[e], &source);
    assert!(notes.is_empty(), "{notes:?}");
    options.metadata = Some(md);
    for ext in ["png", "webp", "avif"] {
        let output = dir.join(format!("full.{ext}"));
        match ext {
            "avif" => save_avif8(&output, 16, 16, &pixels, &options),
            "webp" => save_webp8(&output, 16, 16, &[255; 16 * 16 * 4], true, &options),
            _ => save_srgb8_with(&output, 16, 16, &pixels, &options),
        }.unwrap();
        let xmp = if ext == "avif" {
            // Locate the actual XMP bytes in the known encoder's mdat; the muxer's unit test
            // below its implementation also verifies the iloc and cdsc references.
            let bytes = std::fs::read(&output).unwrap();
            let from = bytes.windows(b"<rdf:RDF".len()).position(|w| w == b"<rdf:RDF").unwrap();
            String::from_utf8(bytes[from..].to_vec()).unwrap()
        } else {
            assert!(!read_all_metadata(&output).iter().any(|(key, _)| key.group == "IPTC"));
            read_xmp_packet(&output).unwrap()
        };
        for value in ["custom:Retain=\"yes\"", "source text", "dc:creator", "<rdf:li>Ana</rdf:li>",
            "dc:description", "A &amp; B", "photoshop:Instructions", "Crop square", "2026-10-09",
            "<rdf:li>Lake</rdf:li>", "<rdf:li>Place|Lake</rdf:li>", "2:240=0x00ff"] {
            assert!(xmp.contains(value), "{ext} missing {value}: {xmp}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}
