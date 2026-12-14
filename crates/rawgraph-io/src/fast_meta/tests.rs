//! Synthetic headers: TIFF / EXIF blocks in both byte orders, a minimal CR3 box tree, JPEG APP1,
//! and garbage (an error, never a panic).

use std::io::Cursor;

use super::*;

/// One IFD entry to write: tag, type, values (already in the file's byte order).
struct E(u16, u16, u32, Vec<u8>);

/// Builds a TIFF block (header at 0) with IFD0, an EXIF IFD and optionally a GPS IFD.
struct Tiff {
    le: bool,
}

impl Tiff {
    fn u16(&self, v: u16) -> Vec<u8> {
        if self.le { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() }
    }
    fn u32(&self, v: u32) -> Vec<u8> {
        if self.le { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() }
    }
    fn short(&self, tag: u16, v: u16) -> E {
        E(tag, 3, 1, self.u16(v))
    }
    fn text(&self, tag: u16, s: &str) -> E {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        E(tag, 2, b.len() as u32, b)
    }
    fn rationals(&self, tag: u16, v: &[(u32, u32)]) -> E {
        E(tag, 5, v.len() as u32, v.iter().flat_map(|&(n, d)| [self.u32(n), self.u32(d)].concat()).collect())
    }
    fn srational(&self, tag: u16, n: i32, d: i32) -> E {
        E(tag, 10, 1, [self.u32(n as u32), self.u32(d as u32)].concat())
    }

    /// Writes the IFDs one after the other (pointer entries lead to the next one).
    fn build(&self, magic: u16, ifds: Vec<Vec<E>>) -> Vec<u8> {
        let mut out = if self.le { b"II".to_vec() } else { b"MM".to_vec() };
        out.extend(self.u16(magic));
        out.extend(self.u32(8));
        // Offsets of every IFD: each takes 2 + 12 n + 4 bytes, its data follows it.
        let mut pos = 8u32;
        let mut starts = Vec::new();
        for ifd in &ifds {
            starts.push(pos);
            let data: u32 = ifd.iter().map(|e| if e.3.len() > 4 { e.3.len() as u32 } else { 0 }).sum();
            pos += 2 + 12 * ifd.len() as u32 + 4 + data;
        }
        for (i, ifd) in ifds.iter().enumerate() {
            let mut data_at = starts[i] + 2 + 12 * ifd.len() as u32 + 4;
            let mut data = Vec::new();
            out.extend(self.u16(ifd.len() as u16));
            for E(tag, typ, count, v) in ifd {
                out.extend(self.u16(*tag));
                out.extend(self.u16(*typ));
                out.extend(self.u32(*count));
                // Pointer entries (EXIF, GPS) hold the index of the IFD they lead to.
                if *tag == 0x8769 || *tag == 0x8825 {
                    let target = v.first().map_or(0, |n| usize::from(*n));
                    out.extend(self.u32(starts.get(target).copied().unwrap_or(0)));
                } else if v.len() <= 4 {
                    let mut inline = v.clone();
                    inline.resize(4, 0);
                    out.extend(inline);
                } else {
                    out.extend(self.u32(data_at));
                    data_at += v.len() as u32;
                    data.extend_from_slice(v);
                }
            }
            out.extend(self.u32(0));
            out.extend(data);
        }
        out
    }

    /// A pointer entry to the IFD with index `ifd` of [`Tiff::build`].
    fn link(&self, tag: u16, ifd: u8) -> E {
        E(tag, 4, 1, vec![ifd])
    }

    /// IFD0 (make, model, orientation, software, EXIF and GPS pointers), EXIF IFD, GPS IFD.
    fn camera_file(&self, magic: u16, make: &str, model: &str) -> Vec<u8> {
        let ifd0 = vec![
            self.text(0x010F, make),
            self.text(0x0110, model),
            self.short(0x0112, 6),
            self.text(0x0131, "Firmware 1.2"),
            self.link(0x8769, 1),
            self.link(0x8825, 2),
        ];
        let gps = vec![
            self.text(0x0001, "N"),
            self.rationals(0x0002, &[(47, 1), (4, 1), (12, 1)]),
            self.text(0x0003, "E"),
            self.rationals(0x0004, &[(15, 1), (26, 1), (24, 1)]),
        ];
        self.build(magic, vec![ifd0, exif_ifd(self), gps])
    }
}

fn exif_ifd(t: &Tiff) -> Vec<E> {
    vec![
        t.rationals(0x829A, &[(1, 250)]),
        t.rationals(0x829D, &[(28, 10)]),
        t.short(0x8822, 3),
        t.short(0x8827, 800),
        t.text(0x9003, "2026:05:01 22:30:15"),
        t.srational(0x9204, -2, 3),
        t.short(0x9207, 5),
        t.short(0x9208, 0),
        t.short(0x9209, 0x10),
        t.rationals(0x920A, &[(50, 1)]),
        t.short(0xA402, 1),
        t.short(0xA403, 0),
        t.short(0xA405, 75),
        t.text(0xA431, "012345678901"),
        t.text(0xA434, "Some Lens 50mm F2.8\0\0"),
        t.text(0xA435, "  0000c0ffee  "),
    ]
}

fn read(bytes: Vec<u8>, kind: SourceKind) -> Result<CaptureInfo, IoError> {
    read_from(Cursor::new(bytes), kind)
}

/// The EXIF-IFD values of [`exif_ifd`] as the capture record holds them.
fn assert_exif(c: &CaptureInfo) {
    assert_eq!(c.shutter_s, Some(1.0 / 250.0));
    assert_eq!(c.aperture, Some(2.8));
    assert_eq!(c.iso, Some(800.0));
    let expect = chrono::NaiveDate::from_ymd_opt(2026, 5, 1).and_then(|d| d.and_hms_opt(22, 30, 15)).map(|t| t.and_utc().timestamp_millis());
    assert_eq!(c.captured_unix_ms, expect, "camera-local time on the Unix timeline");
    assert_eq!(c.exposure_bias, Some(-2.0 / 3.0));
    assert_eq!((c.exposure_program, c.metering_mode, c.exposure_mode, c.wb_mode, c.light_source), (Some(3), Some(5), Some(1), Some(0), Some(0)));
    assert_eq!(c.flash_fired, Some(false), "bit 0 of Flash");
    assert_eq!(c.focal_mm, Some(50.0));
    assert_eq!(c.body_serial.as_deref(), Some("012345678901"));
    assert_eq!(c.lens_serial.as_deref(), Some("0000c0ffee"), "trimmed");
    assert!(c.header_only && c.focal_read && c.extra_read && c.layout_read && !c.scan_pending);
    assert_eq!((c.as_shot_kelvin, c.baseline_exposure, c.width, c.roll_deg), (None, None, None, None), "left to the full read");
}

#[test]
fn tiff_raw_in_both_byte_orders() {
    for le in [true, false] {
        let t = Tiff { le };
        let c = read(t.camera_file(42, "NoSuchMaker", "Model X  "), SourceKind::Raw).unwrap_or_else(|e| panic!("le {le}: {e}"));
        assert_exif(&c);
        assert_eq!((c.make.as_deref(), c.model.as_deref()), (Some("NoSuchMaker"), Some("Model X")), "unknown camera: names as written");
        assert_eq!(c.lens.as_deref(), Some("Some Lens 50mm F2.8"));
        assert_eq!(c.orientation, Some(6));
        assert_eq!(c.has_gps, Some(true));
        assert_eq!(c.raw, Some(true));
        assert_eq!(c.focal_35mm, Some(75.0), "classic TIFF: read like the full read does");
        assert_eq!(c.software.as_deref(), Some("Firmware 1.2"));
    }
}

#[test]
fn known_cameras_get_the_decoders_clean_names() {
    let t = Tiff { le: true };
    let c = read(t.camera_file(42, "SONY", "ILCE-7M4"), SourceKind::Raw).unwrap();
    assert_eq!((c.make.as_deref(), c.model.as_deref()), (Some("Sony"), Some("ILCE-7M4")));
    // A rendered TIFF keeps the names as written (the full read uses the EXIF reader there).
    let c = read(t.camera_file(42, "SONY", "ILCE-7M4"), SourceKind::Rendered).unwrap();
    assert_eq!((c.make.as_deref(), c.raw), (Some("SONY"), Some(false)));
}

#[test]
fn rw2_magic_and_its_iso_fallback() {
    let t = Tiff { le: true };
    let ifd0 = vec![t.text(0x010F, "Panasonic"), t.text(0x0110, "DC-S5"), t.short(0x0017, 640)];
    let c = read(t.build(0x55, vec![ifd0]), SourceKind::Raw).unwrap();
    assert_eq!(c.iso, Some(640.0), "no EXIF ISO: the Panasonic IFD0 value");
    assert_eq!((c.focal_35mm, c.software), (None, None), "the full read takes these from classic TIFF only");
    assert_eq!(c.has_gps, Some(false));
}

#[test]
fn a_gps_ifd_at_zero_zero_is_no_position() {
    let t = Tiff { le: false };
    let gps = vec![t.text(1, "N"), t.rationals(2, &[(0, 1), (0, 1), (0, 1)]), t.text(3, "E"), t.rationals(4, &[(0, 1), (0, 1), (0, 1)])];
    let c = read(t.build(42, vec![vec![t.text(0x010F, "X"), t.link(0x8825, 1)], gps]), SourceKind::Raw).unwrap();
    assert_eq!(c.has_gps, Some(false));
}

// ------------------------------------------------------------------ CR3

fn bmff_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    [((payload.len() + 8) as u32).to_be_bytes().as_slice(), kind.as_slice(), payload].concat()
}

/// ftyp crx / moov / Canon uuid / CMT1 (IFD0), CMT2 (EXIF IFD), CMT3 (skipped), CMT4 (GPS IFD), then
/// `tail` bytes of "sensor data".
fn cr3(le: bool, gps: bool, tail: usize) -> Vec<u8> {
    let t = Tiff { le };
    let cmt1 = t.build(42, vec![vec![t.text(0x010F, "Canon"), t.text(0x0110, "Canon EOS R5"), t.short(0x0112, 8)]]);
    let cmt2 = t.build(42, vec![exif_ifd(&t)]);
    let cmt3 = t.build(42, vec![vec![t.short(1, 1)]]);
    // Without a fix the camera writes 0/0.
    let (lat, lon) = if gps { ((47, 1), (15, 1)) } else { ((0, 1), (0, 1)) };
    let cmt4 = t.build(42, vec![vec![t.text(1, "N"), t.rationals(2, &[lat, (0, 1)]), t.text(3, "E"), t.rationals(4, &[lon, (0, 1)])]]);
    let mut uuid = super::cr3::CANON_UUID.to_vec();
    uuid.extend(bmff_box(b"CNCV", b"CanonCR3_001/01.09.00/00.00.00"));
    for (kind, body) in [(b"CMT1", cmt1), (b"CMT2", cmt2), (b"CMT3", cmt3), (b"CMT4", cmt4)] {
        uuid.extend(bmff_box(kind, &body));
    }
    let moov = [bmff_box(b"mvhd", &[0; 100]), bmff_box(b"uuid", &uuid)].concat();
    let ftyp = bmff_box(b"ftyp", b"crx \0\0\0\x01crx isom");
    [ftyp, bmff_box(b"moov", &moov), bmff_box(b"mdat", &vec![0xAB; tail])].concat()
}

#[test]
fn cr3_reads_cmt1_cmt2_and_the_gps_presence() {
    for le in [true, false] {
        let c = read(cr3(le, true, 1 << 20), SourceKind::Raw).unwrap_or_else(|e| panic!("le {le}: {e}"));
        assert_exif(&c);
        assert_eq!((c.make.as_deref(), c.model.as_deref()), (Some("Canon"), Some("EOS R5")), "the decoder's clean names");
        assert_eq!(c.orientation, Some(8));
        assert_eq!(c.has_gps, Some(true), "two-value CR3 coordinates count as a position");
        assert_eq!((c.focal_35mm, c.software), (None, None), "the full CR3 read has neither");
    }
    assert_eq!(read(cr3(true, false, 0), SourceKind::Raw).unwrap().has_gps, Some(false));
}

#[test]
fn cr3_lens_names_follow_the_decoders_lens_database() {
    let mut f = Fields { make: Some("Canon".into()), model: Some("Canon EOS R5".into()), lens: Some("RF28-70mm F2 L USM".into()), ..Default::default() };
    let c = capture(f.clone(), SourceKind::Raw, Container::Cr3);
    assert_eq!(c.lens.as_deref(), Some("RF 28-70mm F2L USM"));
    f.lens = Some("Unknown Lens 1".into());
    assert_eq!(capture(f, SourceKind::Raw, Container::Cr3).lens.as_deref(), Some("Unknown Lens 1"), "unknown keys stay as written");
}

#[test]
fn cr3_without_the_canon_box_is_an_error() {
    let ftyp = bmff_box(b"ftyp", b"crx \0\0\0\x01crx isom");
    let bytes = [ftyp, bmff_box(b"moov", &bmff_box(b"mvhd", &[0; 100]))].concat();
    assert!(read(bytes, SourceKind::Raw).is_err());
}

// ------------------------------------------------------------------ JPEG

fn jpeg(tiff: &[u8]) -> Vec<u8> {
    let mut j = vec![0xFF, 0xD8];
    j.extend([0xFF, 0xE0, 0x00, 0x10]);
    j.extend(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend(tiff);
    j.extend([0xFF, 0xE1]);
    j.extend(((app1.len() + 2) as u16).to_be_bytes());
    j.extend(app1);
    j.extend([0xFF, 0xDA, 0x00, 0x02, 0x00, 0xFF, 0xD9]);
    j
}

#[test]
fn jpeg_app1_exif_in_both_byte_orders() {
    for le in [true, false] {
        let t = Tiff { le };
        let c = read(jpeg(&t.camera_file(42, "SONY", "ILCE-7M4")), SourceKind::Rendered).unwrap_or_else(|e| panic!("le {le}: {e}"));
        assert_exif(&c);
        assert_eq!((c.make.as_deref(), c.raw, c.has_gps, c.orientation), (Some("SONY"), Some(false), Some(true), Some(6)));
        assert_eq!(c.software.as_deref(), Some("Firmware 1.2"));
    }
}

#[test]
fn jpeg_without_exif_is_an_error_so_the_full_read_follows() {
    let mut j = jpeg(&[]);
    j.drain(20..j.len() - 7);
    assert!(read(j, SourceKind::Rendered).is_err());
}

// ------------------------------------------------------------------ robustness

#[test]
fn garbage_and_broken_headers_are_errors_not_panics() {
    let t = Tiff { le: true };
    let good = t.camera_file(42, "X", "Y");
    let mut cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0; 10],
        b"not a picture at all, just some text".to_vec(),
        b"II\x2a\0\xff\xff\xff\xff\0\0\0\0\0\0\0\0".to_vec(),
        b"MM\0\x2a\0\0\0\x08\xff\xff\0\0\0\0\0\0".to_vec(),
        cr3(true, true, 0).get(..60).map(<[u8]>::to_vec).unwrap_or_default(),
    ];
    // Every truncation and a sweep of single-byte corruptions of a valid file.
    for n in (0..good.len()).step_by(7) {
        cases.push(good.get(..n).map(<[u8]>::to_vec).unwrap_or_default());
    }
    for i in 0..good.len() {
        let mut bad = good.clone();
        if let Some(b) = bad.get_mut(i) {
            *b ^= 0xFF;
        }
        cases.push(bad);
    }
    let c = cr3(false, true, 0);
    for i in (0..c.len()).step_by(3) {
        let mut bad = c.clone();
        if let Some(b) = bad.get_mut(i) {
            *b = b.wrapping_add(0x80);
        }
        cases.push(bad);
    }
    for bytes in cases {
        // Any result is fine as long as nothing panics (the guard would turn a panic into an error,
        // so call the parser directly).
        let _ = read_from(Cursor::new(bytes), SourceKind::Raw);
    }
    assert!(read(b"garbage garbage garbage".to_vec(), SourceKind::Raw).is_err());
}

#[test]
fn an_ifd_that_points_to_itself_is_read_once() {
    let t = Tiff { le: true };
    // IFD0 whose EXIF pointer leads back to IFD0 (index 0).
    let c = read(t.build(42, vec![vec![t.text(0x010F, "X"), t.link(0x8769, 0), t.link(0x8825, 0)]]), SourceKind::Raw).unwrap();
    assert_eq!((c.make.as_deref(), c.has_gps), (Some("X"), Some(false)));
}

#[test]
fn values_beyond_the_head_cost_one_extra_read() {
    // A TIFF whose IFD0 lies after 300 kB of padding (past the first chunk).
    let t = Tiff { le: true };
    let inner = t.camera_file(42, "Far", "Away");
    let pad = 300 * 1024;
    let mut file = b"II\x2a\0".to_vec();
    file.extend(((pad + 8) as u32).to_le_bytes());
    file.resize(pad + 8, 0);
    // Shift every offset of the inner block by the padding: rebuild it at the new base.
    let shifted = shift_tiff(&inner, pad as u32);
    file.extend(shifted.get(8..).unwrap_or_default());
    let c = read(file, SourceKind::Raw).unwrap();
    assert_eq!((c.make.as_deref(), c.iso), (Some("Far"), Some(800.0)));
}

/// The block of [`Tiff::camera_file`] (little endian) with every offset moved by `by` bytes.
fn shift_tiff(b: &[u8], by: u32) -> Vec<u8> {
    let mut out = b.to_vec();
    let rd = |o: &[u8], p: usize| u32::from_le_bytes([o[p], o[p + 1], o[p + 2], o[p + 3]]);
    let mut todo = vec![rd(&out, 4) as usize];
    let mut seen = Vec::new();
    while let Some(ifd) = todo.pop() {
        if seen.contains(&ifd) {
            continue;
        }
        seen.push(ifd);
        let n = u16::from_le_bytes([out[ifd], out[ifd + 1]]) as usize;
        for k in 0..n {
            let e = ifd + 2 + 12 * k;
            let tag = u16::from_le_bytes([out[e], out[e + 1]]);
            let typ = u16::from_le_bytes([out[e + 2], out[e + 3]]);
            let count = rd(&out, e + 4);
            let unit = match typ { 2 => 1, 3 => 2, 4 => 4, 5 | 10 => 8, _ => 1 };
            if tag == 0x8769 || tag == 0x8825 {
                todo.push(rd(&out, e + 8) as usize);
            } else if unit * count <= 4 {
                continue;
            }
            let v = rd(&out, e + 8) + by;
            out[e + 8..e + 12].copy_from_slice(&v.to_le_bytes());
        }
    }
    out
}
