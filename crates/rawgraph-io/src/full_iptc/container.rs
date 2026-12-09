use std::{fs::File, io::{BufReader, Read, Seek, SeekFrom}, path::Path};

use super::Iptc;

const MAX_IIM: usize = 16 << 20;

fn take<const N: usize>(r: &mut impl Read) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    r.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn read_bytes(r: &mut impl Read, len: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0; len];
    r.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

pub(super) fn read(path: &Path) -> Option<Iptc> {
    let mut reader = BufReader::new(File::open(path).ok()?);
    match take::<2>(&mut reader)? {
        [0xff, 0xd8] => Some(jpeg(&mut reader)),
        bom @ ( [b'I', b'I'] | [b'M', b'M'] ) => tiff(&mut reader, bom[0] == b'I'),
        _ => None,
    }
}

fn jpeg(r: &mut (impl Read + Seek)) -> Iptc {
    let mut result = Iptc::default();
    let mut total = 0;
    for _ in 0..1024 {
        if take(r) != Some([0xff]) { break; }
        let Some([mut code]) = take(r) else { break };
        while code == 0xff {
            let Some([b]) = take(r) else { return result };
            code = b;
        }
        match code {
            0xda | 0xd9 | 0 => break,
            0x01 | 0xd0..=0xd8 => continue,
            _ => {}
        }
        let Some(len) = take(r).map(u16::from_be_bytes).and_then(|n| n.checked_sub(2)) else { break };
        if code == 0xed {
            total += usize::from(len);
            if total > MAX_IIM { break; }
            let Some(data) = read_bytes(r, usize::from(len)) else { break };
            result.0.extend(Iptc::parse_app13(&data).0);
        } else if r.seek(SeekFrom::Current(i64::from(len))).is_err() {
            break;
        }
    }
    result
}

fn tiff(r: &mut (impl Read + Seek), le: bool) -> Option<Iptc> {
    let word = if le { u16::from_le_bytes } else { u16::from_be_bytes };
    let long = if le { u32::from_le_bytes } else { u32::from_be_bytes };
    if word(take(r)?) != 42 { return None; }
    let ifd = long(take(r)?);
    r.seek(SeekFrom::Start(u64::from(ifd))).ok()?;
    let n = word(take(r)?);
    for _ in 0..n {
        let [a, b, c, d, e, f, g, h, i, j, k, l] = take(r)?;
        if word([a, b]) != 33723 { continue; }
        let typ = word([c, d]);
        let width = match typ { 1 | 7 => 1, 4 => 4, _ => return None };
        let len = (long([e, f, g, h]) as usize).checked_mul(width)?;
        if len > MAX_IIM { return None; }
        let value = [i, j, k, l];
        let mut bytes = if len <= 4 {
            value[..len].to_vec()
        } else {
            r.seek(SeekFrom::Start(u64::from(long(value)))).ok()?;
            read_bytes(r, len)?
        };
        // LONG is also used for IIM; writers disagree whether each word is endian-converted.
        if typ == 4 && !bytes.starts_with(&[0x1c]) {
            for word in bytes.as_chunks_mut::<4>().0 { word.reverse(); }
        }
        return Some(Iptc::parse(&bytes));
    }
    None
}
