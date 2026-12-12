//! Slider -> frame, CPU against GPU, without the window (port of `slider_to_frame_cpu_against_gpu`
//! of the egui app). Run:
//! `RG_BENCH_EDGE=1280 cargo test -p rawgraph-slint --release slider_to_frame -- --ignored --nocapture`
//!
//! The CPU time is the evaluator recomputing from the changed node on (cached upstream). The GPU
//! time is plan + grid lookup + the chain + display transform + `wait_idle` (no readback), the same
//! steps the render worker takes for a slider tick (`render::Worker::render_gpu`).

use std::sync::{Arc, Mutex};
use std::time::Instant;

use rawgraph_core::{CaptureInfo, Graph, ImageBuf, ImageId, NodeId, NodeKind};
use rawgraph_engine::{CancelToken, Evaluator, ImageProvider, TailOp};
use rawgraph_gpu::GpuContext;
use rawgraph_scopes::ToneMap;

use crate::gpu::{gpu_nodes, gpu_tone, BaseKey, GpuViewer};

const IMG: ImageId = ImageId(1);

/// One picture for every image id.
struct Synth(Mutex<Arc<ImageBuf>>);

impl ImageProvider for Synth {
    fn image(&self, _id: ImageId) -> Result<Arc<ImageBuf>, String> {
        Ok(self.0.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }
    fn capture(&self, _id: ImageId) -> Option<CaptureInfo> {
        Some(CaptureInfo { raw: Some(false), ..Default::default() })
    }
    fn images(&self) -> Vec<ImageId> {
        vec![IMG]
    }
}

/// Detail, a bright sky over dark ground, an edge and saturated colours.
fn synthetic(w: u32, h: u32) -> ImageBuf {
    let mut img = ImageBuf::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let area = if fy < 0.45 { 0.3 + 3.0 * (1.0 - fy) } else { 0.02 + 0.1 * fx };
            let edge = if fx > 0.55 && fy > 0.3 && fy < 0.8 { 4.0 } else { 1.0 };
            let texture = 1.0 + 0.3 * ((x as f32 * 0.9).sin() * (y as f32 * 1.1).cos());
            let v = area * edge * texture;
            img.set_pixel(x, y, [v, v * (0.4 + 0.6 * fx), v * (0.3 + 0.7 * fy), 1.0]);
        }
    }
    img
}

/// Source -> the given nodes -> Output.
fn graph(specs: &[(NodeKind, Params)]) -> (Graph, Vec<NodeId>, NodeId) {
    let mut g = Graph::new();
    let mut ids = vec![g.add_node(NodeKind::Source, [0.0, 0.0])];
    for (kind, params) in specs {
        let n = g.add_node(*kind, [0.0, 0.0]);
        g.connect(ids[ids.len() - 1], n, 0).unwrap();
        for (name, v) in *params {
            assert!(g.node_mut(n).unwrap().set_param(name, IMG, *v), "{name}");
        }
        ids.push(n);
    }
    let out = g.add_node(NodeKind::Output, [0.0, 0.0]);
    g.connect(ids[ids.len() - 1], out, 0).unwrap();
    (g, ids, out)
}

fn median(mut v: Vec<f32>) -> f32 {
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

/// Parameters set on a node: name and value.
type Params = &'static [(&'static str, f32)];

/// One slider case: name, nodes between Source and Output, index of the node moved, its parameter and the range.
struct Case {
    name: &'static str,
    nodes: Vec<(NodeKind, Params)>,
    moved: usize,
    param: &'static str,
    range: [f32; 2],
}

fn cases() -> Vec<Case> {
    vec![
        Case { name: "Tone Lights", nodes: vec![(NodeKind::DevelopTone, &[("shadows", 0.3)])], moved: 1, param: "highlights", range: [-0.8, 0.8] },
        Case { name: "Filter radius", nodes: vec![(NodeKind::Blur, &[("radius", 8.0)])], moved: 1, param: "radius", range: [6.0, 24.0] },
        Case { name: "Sharpen amount", nodes: vec![(NodeKind::Sharpen, &[("amount", 30.0), ("radius", 1.0)])], moved: 1, param: "amount", range: [20.0, 100.0] },
    ]
}

/// What the render worker does for one frame on the GPU, up to the end of the display transform.
fn gpu_frame(ev: &mut Evaluator, viewer: &mut GpuViewer, g: &Graph, out: NodeId, provider: &Synth, cancel: &CancelToken) -> Result<(), String> {
    let plan = ev.plan_tail_gpu(g, out, IMG, provider).map_err(|e| e.to_string())?;
    let key = BaseKey { image: IMG, fingerprint: plan.base_fingerprint };
    if !viewer.has_base(&key) {
        let base = ev.eval_base(g, &plan, IMG, provider, cancel).map_err(|e| e.to_string())?;
        viewer.set_base(key, &base).map_err(|e| e.to_string())?;
    }
    let mut grids = Vec::new();
    for (i, op) in plan.ops.iter().enumerate() {
        grids.push(match op {
            TailOp::LocalTone { .. } => Some(ev.tail_grid(g, &plan, i, IMG, provider, cancel).map_err(|e| e.to_string())?),
            _ => None,
        });
    }
    let size = viewer.base_size().ok_or("no base on the GPU")?;
    let nodes = gpu_nodes(&plan.ops, &grids, size).map_err(|e| e.to_string())?;
    viewer.render(&nodes, 0.0, gpu_tone(ToneMap::Aces2)).map(|_| ()).map_err(|e| e.to_string())
}

#[test]
#[ignore = "timing report; needs a GPU"]
fn slider_to_frame_cpu_against_gpu() {
    let edge: u32 = std::env::var("RG_BENCH_EDGE").ok().and_then(|v| v.parse().ok()).unwrap_or(1280);
    let Ok(ctx) = GpuContext::new() else {
        eprintln!("skipped: no GPU adapter");
        return;
    };
    let ctx = Arc::new(ctx);
    println!("{}", ctx.adapter_summary());
    let provider = Synth(Mutex::new(Arc::new(synthetic(edge, edge * 2 / 3))));
    let cancel = CancelToken::new();
    for case in cases() {
        let (mut g, ids, out) = graph(&case.nodes);
        let mut viewer = GpuViewer::new(ctx.clone());
        let mut gpu_ev = Evaluator::new();
        // Warm both paths: the base, the pipelines and the evaluator caches are in place before timing.
        gpu_frame(&mut gpu_ev, &mut viewer, &g, out, &provider, &cancel).unwrap();
        let mut cpu_ev = Evaluator::new();
        cpu_ev.eval_image(&g, out, IMG, &provider, &cancel).unwrap();
        let [lo, hi] = case.range;
        let (mut cpu, mut gpu) = (Vec::new(), Vec::new());
        for i in 0..9 {
            let v = lo + (hi - lo) * i as f32 / 8.0;
            assert!(g.node_mut(ids[case.moved]).unwrap().set_param(case.param, IMG, v));
            let t = Instant::now();
            cpu_ev.eval_image(&g, out, IMG, &provider, &cancel).unwrap();
            cpu.push(t.elapsed().as_secs_f32() * 1000.0);
            let t = Instant::now();
            gpu_frame(&mut gpu_ev, &mut viewer, &g, out, &provider, &cancel).unwrap();
            ctx.wait_idle();
            gpu.push(t.elapsed().as_secs_f32() * 1000.0);
        }
        println!("{edge} px {}: CPU median {:.1} ms, GPU median {:.1} ms", case.name, median(cpu), median(gpu));
    }
}

#[test]
fn the_slider_cases_build_valid_graphs() {
    // No GPU needed: the cases must name real parameters (the ignored test asserts it too, but only on a GPU box).
    for case in cases() {
        let (mut g, ids, out) = graph(&case.nodes);
        assert!(g.node_mut(ids[case.moved]).unwrap().set_param(case.param, IMG, case.range[0]), "{}", case.name);
        let provider = Synth(Mutex::new(Arc::new(synthetic(48, 32))));
        let plan = Evaluator::new().plan_tail_gpu(&g, out, IMG, &provider).unwrap();
        assert!(!plan.ops.is_empty() || plan.base != ids[0], "{}", case.name);
    }
    assert_eq!(median(vec![3.0, 1.0, 2.0]), 2.0);
}
