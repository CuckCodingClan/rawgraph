//! Engine tests of the Displace node and the Colour / Displacement paint modes of Draw (#163).
use super::*;
use rawgraph_core::graph::{DRAW_PAINT_COLOUR, DRAW_PAINT_DISPLACEMENT};
use rawgraph_core::BrushStroke;

const A: ImageId = ImageId(1);
const SIZE: u32 = 32;

/// Red = x, green = y / 2.
struct RampProvider;

impl ImageProvider for RampProvider {
    fn image(&self, _: ImageId) -> Result<Arc<ImageBuf>, String> {
        let mut img = ImageBuf::new(SIZE, SIZE);
        for y in 0..SIZE {
            for x in 0..SIZE {
                img.set_pixel(x, y, [x as f32, y as f32 * 0.5, 0.25, 1.0]);
            }
        }
        Ok(Arc::new(img))
    }
}

fn set(g: &mut Graph, n: NodeId, name: &str, v: f32) {
    assert!(g.node_mut(n).unwrap().set_param(name, A, v));
}

fn strokes(g: &mut Graph, n: NodeId, s: Vec<BrushStroke>) {
    assert!(g.node_mut(n).unwrap().set_data(A, Some(NodeData::Strokes(s))));
}

fn push(points: &[[f32; 2]]) -> BrushStroke {
    BrushStroke { points: points.to_vec().into(), radius: 0.2, hardness: 1.0, flow: 1.0, erase: false, tool: 0, colour: None }
}

/// Source -> Displace (image), Source -> Draw (size) -> Displace (map).
fn setup(paint: usize) -> (Graph, NodeId, NodeId, NodeId) {
    let mut g = Graph::new();
    let src = g.add_node(NodeKind::Source, [0.0; 2]);
    let draw = g.add_node(NodeKind::Draw, [0.0; 2]);
    let disp = g.add_node(NodeKind::Displace, [0.0; 2]);
    g.connect(src, draw, 0).unwrap();
    g.connect(src, disp, 0).unwrap();
    g.connect(draw, disp, 1).unwrap();
    set(&mut g, draw, "paint", paint as f32);
    (g, src, draw, disp)
}

fn eval(ev: &mut Evaluator, g: &Graph, n: NodeId) -> Arc<ImageBuf> {
    ev.eval_image(g, n, A, &RampProvider, &CancelToken::new()).unwrap()
}

#[test]
fn displace_without_a_map_or_amount_passes_the_input_through() {
    let mut g = Graph::new();
    let src = g.add_node(NodeKind::Source, [0.0; 2]);
    let disp = g.add_node(NodeKind::Displace, [0.0; 2]);
    g.connect(src, disp, 0).unwrap();
    let mut ev = Evaluator::new();
    assert!(Arc::ptr_eq(&eval(&mut ev, &g, src), &eval(&mut ev, &g, disp)));
    let (mut g, src, _, disp) = setup(DRAW_PAINT_DISPLACEMENT);
    set(&mut g, disp, "amount", 0.0);
    assert!(Arc::ptr_eq(&eval(&mut ev, &g, src), &eval(&mut ev, &g, disp)));
}

#[test]
fn an_unpainted_displacement_field_changes_nothing() {
    let (g, src, draw, disp) = setup(DRAW_PAINT_DISPLACEMENT);
    let mut ev = Evaluator::new();
    let field = eval(&mut ev, &g, draw);
    assert_eq!((field.width(), field.height()), (SIZE, SIZE), "the field takes the size of the connected picture");
    assert_eq!(field.pixel(3, 3), [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(*eval(&mut ev, &g, disp), *eval(&mut ev, &g, src));
}

#[test]
fn painted_push_moves_the_picture_and_updates_incrementally() {
    let (mut g, src, draw, disp) = setup(DRAW_PAINT_DISPLACEMENT);
    let mut ev = Evaluator::new();
    let s1 = push(&[[0.4, 0.5], [0.6, 0.5]]);
    strokes(&mut g, draw, vec![s1.clone()]);
    let out = eval(&mut ev, &g, disp);
    let base = eval(&mut ev, &g, src);
    assert!(out.pixel(16, 16)[0] < base.pixel(16, 16)[0], "content moved to the right");
    assert_eq!(out.pixel(1, 1), base.pixel(1, 1), "outside the brush nothing moves");
    // A second stroke is applied on top of the cached field and equals a rebuild.
    let s2 = push(&[[0.5, 0.4], [0.5, 0.6]]);
    strokes(&mut g, draw, vec![s1.clone(), s2.clone()]);
    let incremental = eval(&mut ev, &g, draw);
    let rebuilt = fx::liquify_field(SIZE, SIZE, &[s1, s2]);
    assert_eq!(*incremental, rebuilt);
}

#[test]
fn amount_scales_the_move_and_direction_mode_reads_hue() {
    let (mut g, _, draw, disp) = setup(DRAW_PAINT_DISPLACEMENT);
    strokes(&mut g, draw, vec![push(&[[0.4, 0.5], [0.6, 0.5]])]);
    let mut ev = Evaluator::new();
    let moved = |ev: &mut Evaluator, g: &Graph| 16.0 - eval(ev, g, disp).pixel(16, 16)[0];
    let a = moved(&mut ev, &g);
    set(&mut g, disp, "amount", 200.0);
    let b = moved(&mut ev, &g);
    assert!(a > 0.0 && (b / a - 2.0).abs() < 0.05, "{a} {b}");
    // Direction mode on a solid red map (a Generator): 50 per mille of 32 px = 1.6 px to the right.
    let mut g = Graph::new();
    let src = g.add_node(NodeKind::Source, [0.0; 2]);
    let map = g.add_node(NodeKind::Generator, [0.0; 2]);
    let disp = g.add_node(NodeKind::Displace, [0.0; 2]);
    g.connect(src, map, 0).unwrap();
    g.connect(src, disp, 0).unwrap();
    g.connect(map, disp, 1).unwrap();
    for (k, v) in [("output", 1.0), ("type", 3.0), ("solid_r", 1.0), ("solid_g", 0.0), ("solid_b", 0.0)] {
        set(&mut g, map, k, v);
    }
    set(&mut g, disp, "mode", 1.0);
    set(&mut g, disp, "amount", 50.0);
    let out = eval(&mut ev, &g, disp);
    assert!((out.pixel(16, 8)[0] - (16.0 - 1.6)).abs() < 1e-3, "{:?}", out.pixel(16, 8));
}

#[test]
fn the_map_is_part_of_the_fingerprint() {
    let (mut g, _, draw, disp) = setup(DRAW_PAINT_DISPLACEMENT);
    let (p, ev) = (RampProvider, Evaluator::new());
    let f0 = ev.fingerprint(&g, disp, A, &p).unwrap();
    strokes(&mut g, draw, vec![push(&[[0.4, 0.5], [0.6, 0.5]])]);
    let f1 = ev.fingerprint(&g, disp, A, &p).unwrap();
    assert_ne!(f0, f1);
    let mut tool = push(&[[0.4, 0.5], [0.6, 0.5]]);
    tool.tool = 3;
    strokes(&mut g, draw, vec![tool]);
    assert_ne!(f1, ev.fingerprint(&g, disp, A, &p).unwrap(), "the tool changes the result");
}

#[test]
fn colour_paint_is_a_layer_or_paints_over_the_input() {
    let (mut g, _, draw, _) = setup(DRAW_PAINT_COLOUR);
    let red = BrushStroke { points: vec![[0.5, 0.5]].into(), radius: 0.2, hardness: 1.0, flow: 1.0, erase: false, tool: 0, colour: Some([1.0, 0.0, 0.0, 0.5]) };
    strokes(&mut g, draw, vec![red.clone()]);
    let mut ev = Evaluator::new();
    // With the input connected the paint lies over the picture: 50 % red over (16, 8, 0.25).
    let over = eval(&mut ev, &g, draw);
    assert_eq!(over.pixel(0, 0), [0.0, 0.0, 0.25, 1.0], "outside the stroke the picture shows");
    let p = over.pixel(16, 16);
    assert!((p[0] - 8.5).abs() < 1e-4 && (p[1] - 4.0).abs() < 1e-4 && (p[2] - 0.125).abs() < 1e-4 && p[3] == 1.0, "{p:?}");
    // Without an input the output is the transparent layer at width x height.
    let mut g2 = Graph::new();
    let d = g2.add_node(NodeKind::Draw, [0.0; 2]);
    // A Draw node starts in Individual mode: its own image is the one evaluated without an input.
    let own = ImageId(u64::MAX - d.0);
    for (name, v) in [("paint", DRAW_PAINT_COLOUR as f32), ("width", 16.0), ("height", 16.0)] {
        assert!(g2.node_mut(d).unwrap().set_param(name, own, v));
    }
    assert!(g2.node_mut(d).unwrap().set_data(own, Some(NodeData::Strokes(vec![red]))));
    let layer = ev.eval_image(&g2, d, own, &RampProvider, &CancelToken::new()).unwrap();
    assert_eq!((layer.width(), layer.height()), (16, 16));
    assert_eq!(layer.pixel(0, 0), [0.0; 4]);
    assert!((layer.pixel(8, 8)[3] - 0.5).abs() < 1e-6);
}

#[test]
fn mask_mode_is_unchanged_and_old_strokes_load_as_mask() {
    let json = r#"{"points":[[0.5,0.5]],"radius":0.1,"hardness":0.5,"flow":1.0,"erase":false}"#;
    let s: BrushStroke = serde_json::from_str(json).unwrap();
    assert_eq!((s.tool, s.colour), (0, None));
    // Not written back when unset: the file stays byte-compatible with older builds.
    assert!(!serde_json::to_string(&s).unwrap().contains("colour"));
    assert!(!serde_json::to_string(&s).unwrap().contains("tool"));
    let mut g = Graph::new();
    let d = g.add_node(NodeKind::Draw, [0.0; 2]);
    assert_eq!(g.node(d).unwrap().choice("paint", A), 0, "the default paint mode is Mask");
    let coloured = BrushStroke { colour: Some([0.2, 0.4, 0.6, 0.5]), tool: 4, ..s };
    let back: BrushStroke = serde_json::from_str(&serde_json::to_string(&coloured).unwrap()).unwrap();
    assert_eq!(back, coloured);
}
