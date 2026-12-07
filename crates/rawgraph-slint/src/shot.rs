//! `--screenshot <path.png>`: after the first frame and a few seconds for thumbnails, save the window
//! contents as a PNG and quit (headless UI review under Xvfb). The PNG is written here with stored
//! (uncompressed) deflate blocks so no extra crate or image feature is needed.

use std::path::PathBuf;
use std::time::Duration;

use slint::ComponentHandle;

use crate::MainWindow;

const DELAY: Duration = Duration::from_secs(5);

/// Starts the one-shot timer. Keep the returned timer alive until `run()` ends.
pub fn install(ui: &MainWindow, path: PathBuf) -> slint::Timer {
    // Without a window manager (Xvfb) the window would come up at the platform default size.
    let size = std::env::var("RAWGRAPH_SHOT_SIZE").ok().and_then(|s| {
        let (w, h) = s.split_once('x')?;
        Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
    });
    let (w, h) = size.unwrap_or((1600.0, 900.0));
    ui.window().set_size(slint::LogicalSize::new(w, h));
    let timer = slint::Timer::default();
    let weak = ui.as_weak();
    // RAWGRAPH_SHOT_DELAY (seconds) lets scripted reviews click through the window first.
    let delay = std::env::var("RAWGRAPH_SHOT_DELAY").ok().and_then(|s| s.parse::<u64>().ok()).map_or(DELAY, Duration::from_secs);
    timer.start(slint::TimerMode::SingleShot, delay, move || {
        if let Some(ui) = weak.upgrade() {
            match ui.window().take_snapshot() {
                Ok(buf) => match std::fs::write(&path, encode_png(buf.width(), buf.height(), buf.as_bytes())) {
                    Ok(()) => eprintln!("screenshot saved: {}", path.display()),
                    Err(e) => eprintln!("screenshot not saved ({}): {e}", path.display()),
                },
                Err(e) => eprintln!("screenshot failed: {e}"),
            }
        }
        let _ = slint::quit_event_loop();
    });
    timer
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
}

/// RGBA8 rows to a PNG file (filter 0, stored deflate).
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let stride = width as usize * 4;
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    for row in rgba.chunks(stride).take(height as usize) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65535).peekable();
    if blocks.peek().is_none() {
        z.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(b) = blocks.next() {
        z.push(u8::from(blocks.peek().is_none()));
        z.extend_from_slice(&(b.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
        z.extend_from_slice(b);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_checksums() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn png_has_signature_and_end_chunk() {
        let png = encode_png(2, 2, &[255; 16]);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }
}
