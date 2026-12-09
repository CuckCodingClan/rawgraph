use exif::Tag;

use super::ExifField;

pub(super) fn parse(tag: Tag, typ: u16, text: &str) -> Option<ExifField> {
    let mut data = Vec::new();
    let mut count = 0;
    if typ == 2 {
        if text.contains('\0') {
            return None;
        }
        data.extend_from_slice(text.as_bytes());
        data.push(0);
        count = u32::try_from(data.len()).ok()?;
    } else if typ == 7 {
        data = undefined(tag, text)?;
        count = u32::try_from(data.len()).ok()?;
    } else {
        let t = without_unit(tag, text);
        let dms = matches!(tag, Tag::GPSLatitude | Tag::GPSLongitude | Tag::GPSDestLatitude | Tag::GPSDestLongitude);
        let parts: Vec<&str> = match tag {
            Tag::GPSVersionID => t.split(['.', ',']).map(str::trim).collect(),
            Tag::GPSTimeStamp if t.contains(':') => t.split(':').map(str::trim).collect(),
            _ if dms && t.contains(" deg ") => {
                let (deg, rest) = t.split_once(" deg ")?;
                let (min, rest) = rest.split_once(" min ")?;
                let (sec, reference) = rest.split_once(" sec")?;
                if !matches!(reference, "" | " N" | " S" | " E" | " W") {
                    return None;
                }
                // The hemisphere is stored and edited separately in GPSLatitudeRef/LongitudeRef.
                vec![deg, min, sec]
            }
            _ => t.split(',').map(str::trim).collect(),
        };
        for part in parts {
            macro_rules! number {
                ($t:ty) => {
                    data.extend_from_slice(&part.parse::<$t>().ok()?.to_le_bytes())
                };
            }
            match typ {
                1 => number!(u8),
                3 => number!(u16),
                4 => number!(u32),
                5 => {
                    let (n, d) = rational(part)?;
                    data.extend_from_slice(&u32::try_from(n).ok()?.to_le_bytes());
                    data.extend_from_slice(&u32::try_from(d).ok()?.to_le_bytes());
                }
                6 => number!(i8),
                8 => number!(i16),
                9 => number!(i32),
                10 => {
                    let (n, d) = rational(part)?;
                    data.extend_from_slice(&i32::try_from(n).ok()?.to_le_bytes());
                    data.extend_from_slice(&i32::try_from(d).ok()?.to_le_bytes());
                }
                11 => number!(f32),
                12 => number!(f64),
                _ => return None,
            }
            count += 1;
        }
        let required = match tag {
            Tag::GPSVersionID => 4,
            Tag::GPSLatitude | Tag::GPSLongitude | Tag::GPSDestLatitude |
            Tag::GPSDestLongitude | Tag::GPSTimeStamp => 3,
            Tag::LensSpecification => 4,
            _ => count,
        };
        if count != required {
            return None;
        }
    }
    Some(ExifField { tag, typ, count, data })
}

fn without_unit(tag: Tag, text: &str) -> &str {
    let t = text.trim();
    match tag {
        Tag::FNumber => t.strip_prefix("f/").or_else(|| t.strip_prefix("F/")).unwrap_or(t),
        Tag::ExposureTime => t.strip_suffix(" s").unwrap_or(t),
        Tag::FocalLength | Tag::FocalLengthIn35mmFilm => t.strip_suffix(" mm").unwrap_or(t),
        Tag::GPSAltitude | Tag::SubjectDistance => t.strip_suffix(" m").unwrap_or(t),
        Tag::ExposureBiasValue => t.strip_suffix(" EV").unwrap_or(t),
        _ => t,
    }.trim()
}

fn rational(s: &str) -> Option<(i64, i64)> {
    if let Some((n, d)) = s.split_once('/') {
        let d = d.trim().parse().ok()?;
        return (d != 0).then_some((n.trim().parse().ok()?, d));
    }
    let Some((whole, fraction)) = s.split_once('.') else { return Some((s.parse().ok()?, 1)); };
    let fraction = fraction.trim_end_matches('0');
    if !fraction.bytes().all(|b| b.is_ascii_digit()) ||
        !whole.trim_start_matches(['-', '+']).bytes().all(|b| b.is_ascii_digit()) ||
        !s.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i64 = format!("{whole}{fraction}").parse().or_else(|e| {
        if matches!(whole, "" | "+" | "-") && fraction.is_empty() { Ok(0) } else { Err(e) }
    }).ok()?;
    let d = 10_i64.checked_pow(u32::try_from(fraction.len()).ok()?)?;
    let (mut a, mut b) = (n.rem_euclid(d), d);
    while a != 0 {
        (a, b) = (b % a, a);
    }
    Some((n / b, d / b))
}

fn undefined(tag: Tag, text: &str) -> Option<Vec<u8>> {
    let t = text.trim();
    if let Some(hex) = t.strip_prefix("0x") {
        let digits: Vec<_> = hex.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        return digits.as_chunks::<2>().1.is_empty().then_some(())
            .and_then(|()| digits.as_chunks::<2>().0.iter().map(|[a, b]| {
                Some(((char::from(*a).to_digit(16)? << 4) | char::from(*b).to_digit(16)?) as u8)
            }).collect());
    }
    match tag {
        Tag::ExifVersion | Tag::FlashpixVersion | Tag::InteroperabilityVersion => {
            let digits: Vec<_> = t.bytes().filter(|b| *b != b'.').collect();
            (digits.len() == 4 && digits.iter().all(u8::is_ascii_digit)).then_some(digits)
        }
        Tag::UserComment | Tag::GPSProcessingMethod | Tag::GPSAreaInformation if !text.contains('\0') => {
            let mut out = if text.is_ascii() { b"ASCII\0\0\0".to_vec() } else { b"UNICODE\0\xff\xfe".to_vec() };
            if text.is_ascii() {
                out.extend_from_slice(text.as_bytes());
            } else {
                out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            }
            Some(out)
        }
        _ => None,
    }
}
