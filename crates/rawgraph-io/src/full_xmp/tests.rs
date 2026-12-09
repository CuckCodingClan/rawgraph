use rawgraph_core::{MetaEdits, MetaKey};

use super::Xmp;
use crate::xmp::JPEG_FULL_MAX_PACKET;

const PACKET: &str = r#"<?xpacket begin=''?>
<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>
<rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/'
 xmlns:xmp='http://ns.adobe.com/xap/1.0/' xmlns:c='http://ns.adobe.com/camera-raw-settings/1.0/'
 xmlns:t='http://ns.adobe.com/tiff/1.0/' xmlns:e='http://ns.adobe.com/exif/1.0/'
 xmp:Rating='4' xmp:Label='Pick' xmp:Nickname='Sam "A"' t:Orientation='6' c:Contrast='30'>
 <e:PixelXDimension>4096</e:PixelXDimension><c:Exposure>0.5</c:Exposure>
 <dc:creator><rdf:Seq><rdf:li>Old Name</rdf:li></rdf:Seq></dc:creator>
 <dc:title><rdf:Alt><rdf:li xml:lang='fr'>Avant</rdf:li></rdf:Alt></dc:title>
 <dc:subject><rdf:Bag><rdf:li>Old Keyword</rdf:li></rdf:Bag></dc:subject>
 <xmp:CreatorTool><![CDATA[Old & tool]]></xmp:CreatorTool><xmp:Identifier>old-id</xmp:Identifier>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
const P: &str = "x:xmpmeta/rdf:RDF/rdf:Description";

#[test]
fn full_xmp_edits_attribute_element_and_rdf_lists() {
    let mut document = Xmp::parse(PACKET);
    let mut edit = MetaEdits::default();
    edit.set(MetaKey::xmp(&format!("{P}/@xmp:Rating")), "2 & 3");
    edit.exclude(MetaKey::xmp("rdf:Description/@xmp:Label")); // persisted short attribute path
    edit.exclude(MetaKey::xmp(&format!("{P}/xmp:Identifier")));
    edit.set(MetaKey::xmp(&format!("{P}/xmp:CreatorTool")), "New <tool>");
    edit.set(MetaKey::xmp(&format!("{P}/dc:creator/rdf:Seq/rdf:li")), "Ana, Zoe");
    edit.set(MetaKey::xmp(&format!("{P}/dc:title")), "New, title");
    let mut notes = Vec::new();
    document.apply(&edit, &mut str::to_owned, &mut notes);
    assert!(notes.is_empty(), "{notes:?}");
    let bytes = document.packet(&["Place|Town".into(), "People".into()], None, JPEG_FULL_MAX_PACKET).bytes.unwrap();
    let xml = String::from_utf8(bytes).unwrap();
    assert!(!Xmp::parse(&xml).unreadable());
    for value in ["xmp:Rating=\"2 &amp; 3\"", "Sam &quot;A&quot;", "New &lt;tool&gt;", "<rdf:li>Ana</rdf:li>",
        "<rdf:li>Zoe</rdf:li>", "xml:lang=\"x-default\">New, title", "<rdf:li>Town</rdf:li>", "<rdf:li>Place|Town</rdf:li>"] {
        assert!(xml.contains(value), "{value}: {xml}");
    }
    for removed in ["xmp:Label", "xmp:Identifier", "c:Exposure", "c:Contrast", "t:Orientation", "e:PixelXDimension", "Old Keyword", "Avant"] {
        assert!(!xml.contains(removed), "{removed}: {xml}");
    }
}

#[test]
fn full_xmp_jpeg_drops_largest_nonessential_properties_first() {
    let text = PACKET.replace("old-id", &"x".repeat(65_502));
    let mut document = Xmp::parse(&text);
    document.apply(&MetaEdits::default(), &mut str::to_owned, &mut Vec::new());
    let p = document.packet(&["Project".into()], None, JPEG_FULL_MAX_PACKET);
    assert_eq!(p.dropped, 1);
    let bytes = p.bytes.unwrap();
    assert!(bytes.len() <= JPEG_FULL_MAX_PACKET);
    let xml = String::from_utf8(bytes).unwrap();
    assert!(xml.contains("Old Name") && xml.contains("Project"));
    assert!(!xml.contains("xmp:Identifier"));
}
