//! Real AI Mask model smoke test; intentionally ignored (model downloads and CPU inference).
#![cfg(feature = "depth-model")]

use rawgraph_engine::ai_mask::{self, Params, Target};
use rawgraph_engine::{onnx, CancelToken};

/// Runs all four targets on `RAWGRAPH_AI_MASK_RAW` (any image the loader reads) and checks that
/// each gives one value in 0..1 per pixel and that Background is the inverse of Subject.
#[test]
#[ignore = "requires RAWGRAPH_MODEL_DIR, RAWGRAPH_AI_MASK_RAW and downloads three models (about 345 MB)"]
fn real_ai_mask_models_on_a_photo() {
    let _dir = std::env::var_os("RAWGRAPH_MODEL_DIR").expect("set RAWGRAPH_MODEL_DIR");
    let raw = std::env::var_os("RAWGRAPH_AI_MASK_RAW").expect("set RAWGRAPH_AI_MASK_RAW");
    let image = rawgraph_io::load(std::path::Path::new(&raw), Some(1024)).unwrap().image;
    let (w, h) = (image.width(), image.height());
    let cancel = CancelToken::new();
    let run = |target: Target| {
        let p = Params { target, quality: 0, refine_px: 4.0, invert: false, expand_px: 0.0, feather_px: 0.0 };
        ai_mask::generate(w, h, image.data(), &p, &cancel).unwrap()
    };
    let subject = run(Target::Subject);
    let background = run(Target::Background);
    assert_eq!(subject.len(), w as usize * h as usize);
    assert!(subject.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
    assert!(subject.iter().zip(&background).all(|(a, b)| (a + b - 1.0).abs() < 1e-4));
    for target in [Target::Sky, Target::Person] {
        let m = run(target);
        assert_eq!(m.len(), subject.len());
        assert!(m.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)), "{target:?}");
    }
    // The session is reused for a second run of the same target.
    let again = run(Target::Person);
    assert_eq!(again.len(), subject.len());
    assert!(matches!(onnx::model_status(), onnx::ModelStatus::Ready { .. }));
}
