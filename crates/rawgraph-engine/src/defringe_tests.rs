//! Engine tests of the Defringe node.
use super::*;

const A: ImageId = ImageId(1);

/// Black left, white right, a purple fringe column on the white side of the edge, and a flat purple
/// patch in the far right corner.
struct FringeProvider;

const PURPLE: [f32; 3] = [0.5, 0.1, 0.7];

impl ImageProvider for FringeProvider {
    fn image(&self, _: ImageId) -> Result<Arc<ImageBuf>, String> {
        let mut img = ImageBuf::new(64, 8);
        for y in 0..8 {
            for x in 0..64 {
                let rgb = match x {
                    0..=19 => [0.0; 3],
                    20..=21 => PURPLE,
                    48..=63 => PURPLE,
                    _ => [1.0; 3],
                };
                img.set_pixel(x, y, [rgb[0], rgb[1], rgb[2], 1.0]);
            }
        }
        Ok(Arc::new(img))
    }
}

fn chroma(px: [f32; 4]) -> f32 {
    let (a, b) = (px[0] - 0.5 * (px[1] + px[2]), 0.866 * (px[1] - px[2]));
    a.hypot(b)
}

fn setup() -> (Graph, NodeId, NodeId) {
    let mut g = Graph::new();
    let src = g.add_node(NodeKind::Source, [0.0; 2]);
    let n = g.add_node(NodeKind::Defringe, [0.0; 2]);
    g.connect(src, n, 0).unwrap();
    (g, src, n)
}

fn set(g: &mut Graph, n: NodeId, name: &str, v: f32) {
    assert!(g.node_mut(n).unwrap().set_param(name, A, v));
}

#[test]
fn defaults_pass_the_input_arc_through() {
    let (g, src, n) = setup();
    let (p, mut ev) = (FringeProvider, Evaluator::new());
    let base = ev.eval_image(&g, src, A, &p, &CancelToken::new()).unwrap();
    let out = ev.eval_image(&g, n, A, &p, &CancelToken::new()).unwrap();
    assert!(Arc::ptr_eq(&base, &out), "amount 0 returns the input Arc");
}

#[test]
fn removes_the_fringe_at_the_edge_and_keeps_flat_purple() {
    let (mut g, src, n) = setup();
    set(&mut g, n, "purple_amount", 20.0);
    let (p, mut ev) = (FringeProvider, Evaluator::new());
    let base = ev.eval_image(&g, src, A, &p, &CancelToken::new()).unwrap();
    let out = ev.eval_image(&g, n, A, &p, &CancelToken::new()).unwrap();
    let before = chroma(base.pixel(20, 4));
    assert!(before > 0.3);
    assert!(chroma(out.pixel(20, 4)) < before * 0.05, "fringe chroma {:?}", out.pixel(20, 4));
    assert_eq!(out.pixel(55, 4), base.pixel(55, 4), "flat purple far from an edge is untouched");
    assert_eq!(out.pixel(3, 4), base.pixel(3, 4));
    assert_eq!(out.pixel(35, 4), base.pixel(35, 4));
    // The expected pixels are the fx result.
    let params = fx::Defringe { purple_amount: 20.0, ..Default::default() };
    assert_eq!(*out, fx::defringe(&base, &params));
}

#[test]
fn hue_range_and_amount_changes_invalidate_the_cache() {
    let (mut g, _, n) = setup();
    set(&mut g, n, "purple_amount", 20.0);
    let (p, mut ev) = (FringeProvider, Evaluator::new());
    let first = ev.eval_image(&g, n, A, &p, &CancelToken::new()).unwrap();
    // Moving the purple range away from the fringe's hue keeps it.
    set(&mut g, n, "purple_hue_lo", 100.0);
    set(&mut g, n, "purple_hue_hi", 140.0);
    let moved = ev.eval_image(&g, n, A, &p, &CancelToken::new()).unwrap();
    assert!(chroma(moved.pixel(20, 4)) > chroma(first.pixel(20, 4)) * 10.0);
    let restored = Graph::from_json(&g.to_json()).unwrap();
    assert_eq!(restored, g);
}
