//! Real-model Depth Map test (ignored by default; needs the ~99 MB model and a RAW file).
//!
//! RAWGRAPH_MODEL_DIR=/path/to/models RAWGRAPH_DEPTH_RAW=/path/to/photo.ARW \
//!   cargo test -p rawgraph-engine --test depth_model -- --ignored --nocapture
//!
//! A missing model is downloaded (and SHA-256 verified) into RAWGRAPH_MODEL_DIR, which must be set
//! so the test never writes into a home directory. Optional: RAWGRAPH_DEPTH_MAX_DIM (long edge of
//! the decoded proxy, default 2048; 0 = full resolution).
#![cfg(feature = "depth-model")]


use std::path::PathBuf;
use std::time::Instant;

use rawgraph_engine::onnx::{self, ModelStatus};
use rawgraph_engine::{depth, CancelToken};

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("set {name}")))
}

#[test]
#[ignore = "needs RAWGRAPH_MODEL_DIR, RAWGRAPH_DEPTH_RAW and (on first run) network access"]
fn real_model_on_a_real_raw() {
    let model_dir = env_path("RAWGRAPH_MODEL_DIR");
    let raw = env_path("RAWGRAPH_DEPTH_RAW");
    let max_dim = match std::env::var("RAWGRAPH_DEPTH_MAX_DIM").ok().and_then(|v| v.parse::<u32>().ok()) {
        Some(0) => None,
        Some(n) => Some(n),
        None => Some(2048),
    };
    assert_eq!(onnx::model_dir(), model_dir);

    let cancel = CancelToken::new();
    let t = Instant::now();
    let path = onnx::ensure_model(&depth::MODEL, &cancel).expect("model available");
    println!("model {} ready in {:.1} s ({:?})", path.display(), t.elapsed().as_secs_f64(), onnx::model_status());
    assert_eq!(std::fs::metadata(&path).unwrap().len(), depth::MODEL.size);

    let t = Instant::now();
    let loaded = rawgraph_io::load(&raw, max_dim).expect("decode RAW");
    let (w, h) = (loaded.image.width(), loaded.image.height());
    println!("decoded {w}x{h} (full {:?}) in {:.2} s", loaded.full_size, t.elapsed().as_secs_f64());

    // First call: loads the session. Second call: reuses it.
    let t = Instant::now();
    let first = depth::estimate(w, h, loaded.image.data(), &cancel).expect("first estimate");
    let first_s = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let second = depth::estimate(w, h, loaded.image.data(), &cancel).expect("second estimate");
    let second_s = t.elapsed().as_secs_f64();
    println!("model input {:?}", depth::model_input_size(w, h));
    println!("output {w}x{h}: first call (incl. session load) {first_s:.2} s, reused session {second_s:.2} s");
    assert!(matches!(onnx::model_status(), ModelStatus::Ready { .. }));

    assert_eq!(first.len(), (w * h) as usize);
    let (lo, hi) = first.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(l, h), &v| (l.min(v), h.max(v)));
    println!("depth range {lo}..{hi}");
    assert!(lo >= 0.0 && hi <= 1.0 && hi - lo > 0.9, "range {lo}..{hi}");
    let max_diff = first.iter().zip(&second).map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
    assert!(max_diff < 1e-3, "repeat runs differ by {max_diff}");

    // Cancelling while an inference runs returns promptly.
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis((second_s * 1000.0 * 0.3) as u64));
        c2.cancel();
    });
    let t = Instant::now();
    let r = depth::estimate(w, h, loaded.image.data(), &cancel);
    canceller.join().unwrap();
    println!("cancelled run returned {:?} after {:.2} s (full run {second_s:.2} s)", r.as_ref().map(|_| "ok"), t.elapsed().as_secs_f64());
    assert!(r.is_err());
}
