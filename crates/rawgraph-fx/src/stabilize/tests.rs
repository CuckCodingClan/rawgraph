use rawgraph_core::ImageBuf;

use super::*;

/// Deterministic textured scene in normalised world coordinates (blobs of many sizes plus fine texture).
pub(crate) fn scene(p: [f64; 2]) -> f64 {
    let mut seed = 12345u64;
    let mut rnd = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((seed >> 33) as f64) / (1u64 << 31) as f64
    };
    let mut v = 0.2;
    for _ in 0..90 {
        let (cx, cy) = (rnd() * 1.6 - 0.8, rnd() * 1.2 - 0.6);
        let sigma = 0.008 + rnd() * 0.05;
        let amp = rnd() * 2.0 - 1.0;
        let d2 = (p[0] - cx).powi(2) + (p[1] - cy).powi(2);
        v += amp * 0.25 * (-d2 / (2.0 * sigma * sigma)).exp();
    }
    for _ in 0..12 {
        let (fx, fy, ph) = (rnd() * 90.0 - 45.0, rnd() * 90.0 - 45.0, rnd() * std::f64::consts::TAU);
        v += 0.03 * (fx * p[0] + fy * p[1] + ph).sin();
    }
    v.max(0.01)
}

/// Picture of the scene as seen by a frame whose `frame -> world` similarity is `t`.
pub(crate) fn render(w: usize, h: usize, t: &Sim) -> ImageBuf {
    render_with(w, h, t, scene)
}

pub(crate) fn render_with(w: usize, h: usize, t: &Sim, f: impl Fn([f64; 2]) -> f64) -> ImageBuf {
    let l = w.max(h) as f64;
    let mut data = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let u = [(x as f64 + 0.5 - w as f64 / 2.0) / l, (y as f64 + 0.5 - h as f64 / 2.0) / l];
            let v = f(t.apply(u)) as f32;
            data.extend_from_slice(&[v, v, v, 1.0]);
        }
    }
    ImageBuf::from_rgba(w as u32, h as u32, data).unwrap()
}

fn frame(img: &ImageBuf) -> Frame {
    Frame { pyr: Pyramid::from_image(img), roll_deg: None }
}

fn px_err(a: &Sim, b: &Sim, l: f64) -> f64 {
    ((a.tx - b.tx).hypot(a.ty - b.ty)) * l
}

#[test]
fn sim_algebra() {
    let a = Sim { tx: 0.1, ty: -0.2, rot: 0.3, scale: 1.1 };
    let b = Sim { tx: -0.05, ty: 0.07, rot: -0.1, scale: 0.9 };
    let p = [0.2, 0.3];
    let c = a.compose(&b).apply(p);
    let d = a.apply(b.apply(p));
    assert!((c[0] - d[0]).abs() < 1e-12 && (c[1] - d[1]).abs() < 1e-12);
    let i = a.compose(&a.inverse());
    assert!(i.tx.abs() < 1e-12 && i.ty.abs() < 1e-12 && i.rot.abs() < 1e-12 && (i.scale - 1.0).abs() < 1e-12);
}

#[test]
fn registers_translation_subpixel() {
    let (w, h) = (1024, 683);
    let a = frame(&render(w, h, &Sim::IDENTITY));
    for (tx, ty) in [(0.0231, -0.0147), (-0.0617, 0.0333), (0.1, 0.0)] {
        let t = Sim { tx, ty, rot: 0.0, scale: 1.0 };
        let b = frame(&render(w, h, &t));
        let r = register(&a, &b, None, &RegOptions::default());
        assert!(px_err(&r.sim, &t, 1024.0) < 0.2, "translation {:?} -> {:?} (ncc {})", t, r.sim, r.ncc);
        assert!((r.sim.rot - t.rot).to_degrees().abs() < 0.1, "rot {:?}", r.sim);
        assert!(r.ncc > 0.9);
    }
}

#[test]
fn registers_rotation_within_a_tenth_of_a_degree() {
    let (w, h) = (1024, 683);
    let a = frame(&render(w, h, &Sim::IDENTITY));
    for deg in [0.7f64, -2.3, 5.1, -9.0, 14.0] {
        let t = Sim { tx: 0.02, ty: -0.015, rot: deg.to_radians(), scale: 1.0 };
        let b = frame(&render(w, h, &t));
        let r = register(&a, &b, None, &RegOptions::default());
        assert!((r.sim.rot - t.rot).to_degrees().abs() < 0.1, "{deg} deg -> {:?} ncc {}", r.sim, r.ncc);
        assert!(px_err(&r.sim, &t, 1024.0) < 0.2, "{deg} deg -> {:?}", r.sim);
    }
}

#[test]
fn registers_scale_when_enabled() {
    let (w, h) = (1024, 683);
    let a = frame(&render(w, h, &Sim::IDENTITY));
    let t = Sim { tx: 0.01, ty: 0.02, rot: 0.02, scale: 1.04 };
    let b = frame(&render(w, h, &t));
    let r = register(&a, &b, None, &RegOptions { scale: true, ..Default::default() });
    assert!((r.sim.scale - t.scale).abs() < 0.002, "{:?}", r.sim);
    assert!((r.sim.rot - t.rot).to_degrees().abs() < 0.1, "{:?}", r.sim);
}

fn drift(i: usize) -> Sim {
    let f = i as f64;
    Sim { tx: 0.004 * f + 0.01 * (f * 0.9).sin(), ty: -0.003 * f + 0.008 * (f * 1.3).cos(), rot: (0.15 * f + 0.4 * (f * 0.7).sin()).to_radians(), scale: 1.0 }
}

#[test]
fn sequence_poses_follow_the_truth_without_drift() {
    let (w, h) = (640, 427);
    let truth: Vec<Sim> = (0..10).map(drift).collect();
    let imgs: Vec<ImageBuf> = truth.iter().map(|t| render(w, h, t)).collect();
    let refs: Vec<&ImageBuf> = imgs.iter().collect();
    let a = analyze(&refs, &[], RegOptions::default(), 0, None, None, 0).unwrap();
    let t0 = truth[0].inverse();
    for (i, f) in a.frames.iter().enumerate() {
        let want = t0.compose(&truth[i]);
        assert!(px_err(&f.sim, &want, 640.0) < 0.4, "frame {i}: {:?} vs {:?}", f.sim, want);
        assert!((f.sim.rot - want.rot).to_degrees().abs() < 0.1, "frame {i} rot");
    }
    // Middle image as reference: that image is the identity.
    let b = analyze(&refs, &[], RegOptions::default(), 5, None, None, 0).unwrap();
    assert!(px_err(&b.frames[5].sim, &Sim::IDENTITY, 640.0) < 1e-9);
}

fn horizon_scene(p: [f64; 2]) -> f64 {
    let step = 0.5 / (1.0 + (-(p[1] - 0.1) / 0.003).exp());
    scene(p) + step
}

#[test]
fn horizon_line_levels_every_image() {
    let (w, h) = (640, 427);
    let truth: Vec<Sim> = (0..6).map(|i| Sim { tx: 0.003 * i as f64, ty: 0.002 * i as f64, rot: (1.5 + 0.9 * i as f64 - 0.4 * (i * i) as f64 * 0.2).to_radians(), scale: 1.0 }).collect();
    let imgs: Vec<ImageBuf> = truth.iter().map(|t| render_with(w, h, t, horizon_scene)).collect();
    let refs: Vec<&ImageBuf> = imgs.iter().collect();
    // The horizon as it appears in frame 0: world y = 0.1 seen through T_0^-1.
    let inv0 = truth[0].inverse();
    let (la, lb) = (inv0.apply([-0.4, 0.1]), inv0.apply([0.4, 0.1]));
    let norm = |u: [f64; 2]| [(u[0] + 0.5) as f32, (u[1] + 0.5 * h as f64 / w as f64) as f32 * (w as f32 / h as f32)];
    let mut set = rawgraph_core::TrackSet::new(None);
    set.add_line(norm(la), norm(lb), rawgraph_core::LineKind::Horizontal).unwrap();
    let a = analyze(&refs, &[], RegOptions::default(), 0, Some(&set), None, 0).unwrap();
    for (i, f) in a.frames.iter().enumerate() {
        assert!((f.sim.rot - truth[i].rot).to_degrees().abs() < 0.1, "frame {i}: rot {:.3} deg, want {:.3} ({:?})", f.sim.rot.to_degrees(), truth[i].rot.to_degrees(), f.lines);
        assert!(f.lines[0].used, "frame {i}");
    }
    // The measured line angle is the negative of the camera rotation.
    assert!((a.frames[3].lines[0].angle_deg as f64 + truth[3].rot.to_degrees()).abs() < 0.1);
}

#[test]
fn points_give_translation_and_report_lost_points() {
    let (w, h) = (640, 427);
    let truth: Vec<Sim> = (0..6).map(|i| Sim { tx: 0.006 * i as f64, ty: -0.004 * i as f64, rot: (0.3 * i as f64).to_radians(), scale: 1.0 }).collect();
    let imgs: Vec<ImageBuf> = truth.iter().map(|t| render(w, h, t)).collect();
    let refs: Vec<&ImageBuf> = imgs.iter().collect();
    let a = analyze(&refs, &[], RegOptions::default(), 0, None, None, 60).unwrap();
    for (i, f) in a.frames.iter().enumerate() {
        let want = truth[0].inverse().compose(&truth[i]);
        assert!(px_err(&f.sim, &want, 640.0) < 0.5, "frame {i}: {:?} vs {:?}", f.sim, want);
        assert!((f.sim.rot - want.rot).to_degrees().abs() < 0.15, "frame {i}");
        assert!(f.points.len() > 10, "{} auto points", f.points.len());
        assert!(f.points.iter().filter(|p| p.used).count() > 8);
    }
}

#[test]
fn warp_moves_the_picture_onto_the_reference() {
    let (w, h) = (320, 213);
    let t = Sim { tx: 0.02, ty: -0.01, rot: 0.03, scale: 1.0 };
    let moved = render(w, h, &t);
    let target = render(w, h, &Sim::IDENTITY);
    let out = warp(&moved, &t, &Crop::FULL, Edge::Mirror, Interp::Bicubic);
    let mut worst = 0.0f32;
    for y in 30..h - 30 {
        for x in 30..w - 30 {
            let i = (y * w + x) * 4;
            worst = worst.max((out.data()[i] - target.data()[i]).abs());
        }
    }
    assert!(worst < 0.02, "worst {worst}");
    let cropped = warp(&moved, &t, &Crop { cx: 0.0, cy: 0.0, k: 0.8 }, Edge::Transparent, Interp::Bilinear);
    assert_eq!((cropped.width(), cropped.height()), (256, 170));
}

#[test]
#[ignore]
fn timing_per_frame() {
    let (w, h) = (1024, 683);
    let imgs: Vec<ImageBuf> = (0..12).map(|i| render(w, h, &drift(i))).collect();
    let t0 = std::time::Instant::now();
    let mut tr = Tracker::new(RegOptions::default(), false);
    for i in &imgs {
        tr.push(i, None).unwrap();
    }
    let dt = t0.elapsed().as_secs_f64() / 12.0;
    println!("analysis: {:.1} ms per frame (1024 px analysis)", dt * 1000.0);
}

#[test]
fn a_single_point_fixes_the_position_only_and_says_so() {
    let (w, h) = (640, 427);
    let truth: Vec<Sim> = (0..6).map(|i| Sim { tx: 0.006 * i as f64, ty: -0.004 * i as f64, rot: (0.4 * i as f64).to_radians(), scale: 1.0 }).collect();
    let imgs: Vec<ImageBuf> = truth.iter().map(|t| render(w, h, t)).collect();
    let refs: Vec<&ImageBuf> = imgs.iter().collect();
    let plain = analyze(&refs, &[], RegOptions::default(), 0, None, None, 0).unwrap();
    // A point on the scene at the centre of the first picture.
    let mut set = rawgraph_core::TrackSet::new(None);
    set.add_point([0.5, 0.5]).unwrap();
    let a = analyze(&refs, &[], RegOptions::default(), 0, Some(&set), None, 0).unwrap();
    for (i, f) in a.frames.iter().enumerate() {
        let want = truth[0].inverse().compose(&truth[i]);
        assert!(px_err(&f.sim, &want, 640.0) < 1.5, "frame {i}: {:?} vs {:?}", f.sim, want);
        // Rotation and scale stay those of the registration: one point cannot tell them.
        assert!((f.sim.rot - plain.frames[i].sim.rot).abs() < 1e-9 && (f.sim.scale - plain.frames[i].sim.scale).abs() < 1e-9, "frame {i}");
    }
    assert!(a.notes.iter().any(|n| n.contains("only one point")), "{:?}", a.notes);
}
