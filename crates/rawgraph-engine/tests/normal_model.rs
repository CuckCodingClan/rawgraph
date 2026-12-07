//! Real model smoke test; intentionally ignored (large download and CPU inference).
#![cfg(feature = "depth-model")]

use rawgraph_engine::{normals, onnx, CancelToken};

#[test]
#[ignore = "requires RAWGRAPH_MODEL_DIR, RAWGRAPH_NORMAL_RAW and a downloaded model"]
fn real_normal_model_on_raw() {
    let _dir = std::env::var_os("RAWGRAPH_MODEL_DIR").expect("set RAWGRAPH_MODEL_DIR");
    let raw = std::env::var_os("RAWGRAPH_NORMAL_RAW").expect("set RAWGRAPH_NORMAL_RAW");
    let image = rawgraph_io::load(std::path::Path::new(&raw), Some(1024)).unwrap().image;
    let cancel = CancelToken::new();
    let first = normals::estimate(image.width(), image.height(), image.data(), 1200, &cancel).unwrap();
    let second = normals::estimate(image.width(), image.height(), image.data(), 1200, &cancel).unwrap();
    assert_eq!(first.len(), image.width() as usize * image.height() as usize * 4);
    assert!(first.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
    assert!(first.iter().zip(second).all(|(a, b)| (a - b).abs() < 1e-3));
    assert!(matches!(onnx::model_status(), onnx::ModelStatus::Ready { .. }));
}
