//! Bounded reads from the head of a file: one buffered chunk from the start, and at most a few
//! extra windows for structures that lie further in (each one seek and one read).

use std::io::{Read, Seek, SeekFrom};

/// Longest single value read (an IFD of 1000 entries is 12 kB; strings are far shorter).
pub(super) const MAX_LEN: usize = 64 * 1024;
/// Size of an extra window read beyond the head.
const WINDOW: usize = 64 * 1024;
/// Extra windows at most per file (each is a network round trip).
const MAX_READS: usize = 4;

/// Random access to bytes by absolute offset; `None` for anything out of range.
pub(super) trait Bytes {
    fn bytes(&mut self, off: u64, len: usize) -> Option<Vec<u8>>;
}

pub(super) struct Reader<R> {
    src: R,
    len: u64,
    head: Vec<u8>,
    windows: Vec<(u64, Vec<u8>)>,
    reads: usize,
}

impl<R: Read + Seek> Reader<R> {
    /// Reads the first `head` bytes (or the whole file when shorter) in one go.
    pub(super) fn new(mut src: R, head: usize) -> std::io::Result<Self> {
        let len = src.seek(SeekFrom::End(0))?;
        src.seek(SeekFrom::Start(0))?;
        let want = usize::try_from(len.min(head as u64)).unwrap_or(0);
        let mut buf = vec![0u8; want];
        src.read_exact(&mut buf)?;
        Ok(Self { src, len, head: buf, windows: Vec::new(), reads: 0 })
    }

    pub(super) fn file_len(&self) -> u64 {
        self.len
    }

    /// The first bytes of the file (up to `n`).
    pub(super) fn start(&self, n: usize) -> &[u8] {
        self.head.get(..n.min(self.head.len())).unwrap_or_default()
    }
}

impl<R: Read + Seek> Bytes for Reader<R> {
    /// `len` bytes at the absolute offset `off`; `None` past the end of the file, for values longer
    /// than [`MAX_LEN`] or when the extra reads are used up.
    fn bytes(&mut self, off: u64, len: usize) -> Option<Vec<u8>> {
        if len > MAX_LEN || off.checked_add(len as u64)? > self.len {
            return None;
        }
        if let Some(b) = slice_at(&self.head, 0, off, len) {
            return Some(b.to_vec());
        }
        for (start, w) in &self.windows {
            if let Some(b) = slice_at(w, *start, off, len) {
                return Some(b.to_vec());
            }
        }
        if self.reads >= MAX_READS {
            return None;
        }
        self.reads += 1;
        let size = usize::try_from((WINDOW.max(len) as u64).min(self.len.checked_sub(off)?)).ok()?;
        self.src.seek(SeekFrom::Start(off)).ok()?;
        let mut w = vec![0u8; size];
        self.src.read_exact(&mut w).ok()?;
        let out = slice_at(&w, off, off, len).map(<[u8]>::to_vec);
        self.windows.push((off, w));
        out
    }
}

/// `len` bytes at absolute `off` from a buffer that starts at absolute `start`.
fn slice_at(buf: &[u8], start: u64, off: u64, len: usize) -> Option<&[u8]> {
    let rel = usize::try_from(off.checked_sub(start)?).ok()?;
    buf.get(rel..rel.checked_add(len)?)
}
