use avif_serialize::Aviffy;

use super::{boxes, embed, u16_at, u32_at, ITEM, MIME};

#[test]
fn avif_xmp_mime_item_points_to_packet_without_disturbing_image_or_exif() {
    let image = b"encoded image bytes";
    let exif = b"II*\0\x08\0\0\0\0\0\0\0\0\0";
    let packet = b"<rdf:RDF/>";
    let mut mux = Aviffy::new();
    mux.set_exif(exif.to_vec());
    let source = mux.to_vec(image, None, 16, 16, 8);
    let out = embed(&source, packet).unwrap();
    let (meta_start, meta_end) = crate::avif::find_box(&out, b"meta").unwrap();
    let children: Vec<_> = boxes(&out[meta_start + 4..meta_end]).map(Option::unwrap).collect();
    let child = |name| children.iter().find(|(kind, _)| *kind == name).unwrap().1;
    let info = child(b"iinf".as_slice());
    let (_, mime) = boxes(&info[6..]).map(Option::unwrap).last().unwrap();
    assert_eq!(u16_at(&mime[4..]), Some(ITEM));
    assert_eq!(&mime[8..12], b"mime");
    assert!(mime.ends_with(&[MIME, &[0]].concat()));
    let iref = child(b"iref".as_slice());
    assert!(boxes(&iref[4..]).any(|b| b.is_some_and(|(kind, data)| kind == b"cdsc" && data == [0, 4, 0, 1, 0, 1])));
    let loc = child(b"iloc".as_slice());
    let count = u16_at(&loc[6..]).unwrap();
    let mut pos = 8;
    assert_eq!(count, 3);
    for _ in 0..count {
        let id = u16_at(&loc[pos..]).unwrap();
        let extents = u16_at(&loc[pos + 4..]).unwrap();
        pos += 6;
        let mut payload = Vec::new();
        for _ in 0..extents {
            let start = u32_at(&loc[pos..]).unwrap() as usize;
            let len = u32_at(&loc[pos + 4..]).unwrap() as usize;
            payload.extend_from_slice(&out[start..start + len]);
            pos += 8;
        }
        match id {
            1 => assert_eq!(payload, image),
            3 => assert_eq!(&payload[4..], exif),
            ITEM => assert_eq!(payload, packet),
            _ => panic!("unexpected item {id}"),
        }
    }
}
