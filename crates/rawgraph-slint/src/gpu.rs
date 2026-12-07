//! GPU viewer path: our own wgpu device (shared with Slint through `WGPUConfiguration::Manual`),
//! the `rawgraph-gpu` tail chain and display transform, and a ring of three Slint-importable
//! display textures.
//!
//! Same idea as the egui app's `gpu_session` + `gpu_real`, minus what the Slint viewer does not
//! have yet: several cached bases with an LRU (one base is kept), picture-size classes (one size),
//! scope readback (`display_samples`), `--gpu-fail` injection, renderer modes and the OOM
//! retry/fallback bookkeeping. Those live in `rawgraph-app` behind egui's `TextureId` and move here
//! when the scopes panel needs them. `gpu_nodes`/`gpu_tone` are copies of the egui app's
//! functions (that crate cannot be a dependency); they should move into a shared crate when
//! the egui app is removed.

use std::sync::Arc;

use rawgraph_core::ops::LocalToneGrid;
use rawgraph_core::{ImageBuf, ImageId};
use rawgraph_engine::TailOp;
use rawgraph_gpu::{
    display_samples, render_chain_into, ChainScratch, DisplayTarget, FilterOp, GpuContext, GpuDisplayProfile, GpuError, GpuImage, GpuNode, GpuToneMap, Loc,
    LocalToneOp, PointOp, SharpenOp,
};
use rawgraph_scopes::{DisplayImage, ToneMap};
use slint::wgpu_30::WGPUConfiguration;

/// What Slint and the render worker share: the four wgpu objects of one device.
pub struct GpuSetup {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

impl GpuSetup {
    /// Creates instance, adapter, device and queue. Errors (never panics) when there is no adapter
    /// or the device is refused; the caller then falls back to the software renderer.
    pub fn new() -> Result<Self, GpuError> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle().with_env();
        desc.backends.remove(wgpu::Backends::GL);
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            ..Default::default()
        }))
        .map_err(|e| GpuError::NoAdapter(e.to_string()))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&device_descriptor(&adapter)))
            .map_err(|e| GpuError::DeviceRequest(e.to_string()))?;
        Ok(Self { instance, adapter, device, queue })
    }

    /// Slint renders with exactly these objects.
    pub fn configuration(&self) -> WGPUConfiguration {
        WGPUConfiguration::Manual {
            instance: self.instance.clone(),
            adapter: self.adapter.clone(),
            device: self.device.clone(),
            queue: self.queue.clone(),
        }
    }

    /// The `rawgraph-gpu` context on the same device and queue.
    pub fn context(&self) -> Arc<GpuContext> {
        Arc::new(GpuContext::from_device(self.device.clone(), self.queue.clone()))
    }

    pub fn summary(&self) -> String {
        let i = self.adapter.get_info();
        format!("{} ({:?})", i.name, i.backend)
    }
}

/// Limits the preview needs beyond the wgpu defaults, never above what the adapter offers
/// (same rule as `rawgraph-app`'s `gpu_real::wanted_limits`).
pub fn wanted_limits(adapter: &wgpu::Limits, gl_backend: bool) -> wgpu::Limits {
    let base = if gl_backend { wgpu::Limits::downlevel_webgl2_defaults() } else { wgpu::Limits::default() };
    wgpu::Limits {
        max_texture_dimension_2d: adapter.max_texture_dimension_2d.min(16384).max(base.max_texture_dimension_2d.min(adapter.max_texture_dimension_2d)),
        max_buffer_size: adapter.max_buffer_size.min(1 << 30).max(base.max_buffer_size.min(adapter.max_buffer_size)),
        max_storage_buffer_binding_size: adapter.max_storage_buffer_binding_size.min(1 << 30).max(base.max_storage_buffer_binding_size.min(adapter.max_storage_buffer_binding_size)),
        ..base
    }
}

/// Slint's own request (every non-experimental adapter feature) with [`wanted_limits`].
pub fn device_descriptor(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
    let gl = adapter.get_info().backend == wgpu::Backend::Gl;
    wgpu::DeviceDescriptor {
        label: Some("rawgraph slint wgpu device"),
        required_features: adapter.features() - wgpu::Features::all_experimental_mask(),
        required_limits: wanted_limits(&adapter.limits(), gl),
        ..Default::default()
    }
}

/// Identifies the base pixels on the GPU: the image and the engine's base fingerprint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BaseKey {
    pub image: ImageId,
    pub fingerprint: u64,
}

/// Number of display textures in the ring. Slint holds a clone of the texture it shows and a finished
/// frame waits in the event loop for its turn; with two textures a fast producer (slider drag, Live
/// Capture) wrote the next frame into the texture that was still on screen (tearing). Three leave one
/// texture being shown, one queued and one being written.
const RING: usize = 3;

/// One base image on the GPU, the chain scratch and [`RING`] display textures used in turn: the next
/// frame is written into the texture after the last one (so the `Image` also compares unequal and
/// Slint redraws).
pub struct GpuViewer {
    ctx: Arc<GpuContext>,
    base: Option<(BaseKey, GpuImage)>,
    scratch: ChainScratch,
    profile: Option<(rawgraph_core::color::DisplayProfile, GpuDisplayProfile)>,
    targets: [Option<DisplayTarget>; RING],
    secondary_targets: [Option<DisplayTarget>; RING],
    secondary_next: usize,
    last_display: (f32, GpuToneMap),
    next: usize,
    /// Where the float result of the last `render` lives (the scope readback samples it).
    last: Option<Loc>,
}

impl GpuViewer {
    pub fn new(ctx: Arc<GpuContext>) -> Self {
        Self { ctx, base: None, scratch: ChainScratch::new(), profile: None, targets: [None, None, None], secondary_targets: [None, None, None], secondary_next: 0, last_display: (0.0, GpuToneMap::Aces2), next: 0, last: None }
    }

    pub fn set_profile(&mut self, p: &rawgraph_core::color::DisplayProfile) -> Result<(), GpuError> {
        if p.is_srgb() { self.profile = None; }
        else if self.profile.as_ref().is_none_or(|(old, _)| old != p) {
            self.profile = Some((p.clone(), GpuDisplayProfile::new(&self.ctx, p)?));
        }
        Ok(())
    }

    pub fn device_lost(&self) -> bool {
        self.ctx.is_device_lost()
    }

    pub fn has_base(&self, key: &BaseKey) -> bool {
        self.base.as_ref().is_some_and(|(k, _)| k == key)
    }

    pub fn base_size(&self) -> Option<(u32, u32)> {
        self.base.as_ref().map(|(_, b)| b.size())
    }

    /// Uploads `image` as the base (replacing the previous one).
    pub fn set_base(&mut self, key: BaseKey, image: &ImageBuf) -> Result<(), GpuError> {
        self.base = None;
        if !self.ctx.limits_ok_for(image.width(), image.height()) {
            return Err(GpuError::TooLarge { width: image.width(), height: image.height(), max_dimension: self.ctx.max_texture_dimension() });
        }
        self.base = Some((key, GpuImage::upload(&self.ctx, image)?));
        Ok(())
    }

    /// Drops everything the GPU holds for the picture (after an error, on a project switch).
    pub fn reset(&mut self) {
        self.base = None;
        self.scratch.release();
        self.targets = [None, None, None];
        self.secondary_targets = [None, None, None];
        self.last = None;
        self.ctx.clear_grid_cache();
    }

    /// Runs `nodes` on the base and the display transform into the next texture, which is returned
    /// (a clone: Slint keeps it alive while it shows it). `Rgba8Unorm`, `TEXTURE_BINDING` and
    /// `RENDER_ATTACHMENT`, as `slint::Image::try_from` requires.
    pub fn render(&mut self, nodes: &[GpuNode], exposure_ev: f32, tone: GpuToneMap) -> Result<wgpu::Texture, GpuError> {
        let Some((_, base)) = self.base.as_ref() else {
            return Err(GpuError::InvalidArgument("no base image on the GPU".into()));
        };
        let size = base.size();
        let slot = self.next;
        if self.targets[slot].as_ref().map(DisplayTarget::size) != Some(size) {
            self.targets[slot] = None;
            self.targets[slot] = Some(DisplayTarget::new_for_ui(&self.ctx, size.0, size.1)?);
        }
        let Some(target) = self.targets[slot].as_ref() else {
            return Err(GpuError::InvalidArgument("display target missing".into()));
        };
        self.last = Some(render_chain_into(&self.ctx, base, &mut self.scratch, target, nodes, exposure_ev, tone, self.profile.as_ref().map(|(_, p)| p))?);
        self.last_display = (exposure_ev, tone);
        self.next = (slot + 1) % RING;
        Ok(target.texture().clone())
    }

    pub fn render_secondary(&mut self, p: &GpuDisplayProfile) -> Result<wgpu::Texture, GpuError> {
        let (Some((_, base)), Some(loc)) = (self.base.as_ref(), self.last) else {
            return Err(GpuError::InvalidArgument("nothing rendered".into()));
        };
        let size = base.size();
        let slot = self.secondary_next;
        if self.secondary_targets[slot].as_ref().map(DisplayTarget::size) != Some(size) {
            self.secondary_targets[slot] = Some(DisplayTarget::new_for_ui(&self.ctx, size.0, size.1)?);
        }
        let target = self.secondary_targets[slot].as_ref().ok_or_else(|| GpuError::InvalidArgument("secondary target missing".into()))?;
        rawgraph_gpu::display_profiled_into(&self.ctx, self.scratch.resolve(base, loc), target, self.last_display.0, self.last_display.1, Some(p))?;
        self.secondary_next = (slot + 1) % RING;
        Ok(target.texture().clone())
    }

    pub fn make_profile(&self, p: &rawgraph_core::color::DisplayProfile) -> Result<GpuDisplayProfile, GpuError> {
        GpuDisplayProfile::new(&self.ctx, p)
    }

    /// The picture of the last `render`, display-encoded and sampled at every `step`-th pixel, for
    /// the scopes (the shown texture has no CPU copy). Not clamped; analyse it with step 1.
    pub fn scope_samples(&self, exposure_ev: f32, tone: GpuToneMap, step: u32) -> Result<DisplayImage, GpuError> {
        let (Some((_, base)), Some(loc)) = (self.base.as_ref(), self.last) else {
            return Err(GpuError::InvalidArgument("nothing rendered".into()));
        };
        display_samples(&self.ctx, self.scratch.resolve(base, loc), exposure_ev, tone, step)
    }

    /// The texture last returned by [`GpuViewer::render`] read back (tests).
    #[cfg(test)]
    fn read_last(&self) -> Result<Vec<u8>, GpuError> {
        match &self.targets[(self.next + RING - 1) % RING] {
            Some(t) => t.read_rgba8(&self.ctx),
            None => Err(GpuError::InvalidArgument("nothing rendered".into())),
        }
    }
}

fn point_op(op: &TailOp) -> Option<PointOp> {
    Some(match op {
        TailOp::Gain(g) => PointOp::Gain(*g),
        TailOp::Matrix(m) => PointOp::Matrix(*m),
        TailOp::Saturation(a) => PointOp::Saturation(*a),
        TailOp::Contrast { amount, pivot } => PointOp::Contrast { amount: *amount, pivot: *pivot },
        TailOp::HighlightsShadows { highlights, shadows } => PointOp::HighlightsShadows { highlights: *highlights, shadows: *shadows },
        TailOp::Cdl { slope, offset, power } => PointOp::Cdl { slope: *slope, offset: *offset, power: *power },
        TailOp::ToneCurve { shadows, darks, lights, highlights } => {
            PointOp::ToneCurve { shadows: *shadows, darks: *darks, lights: *lights, highlights: *highlights }
        }
        TailOp::PointCurve { points, channel } => PointOp::PointCurve { points: points.clone(), channel: *channel },
        TailOp::HueSaturation { bands } => PointOp::HueSaturation { bands: *bands },
        TailOp::Vignette { amount, midpoint, feather } => PointOp::Vignette { amount: *amount, midpoint: *midpoint, feather: *feather },
        TailOp::WhitesBlacks { whites, blacks } => PointOp::WhitesBlacks { whites: *whites, blacks: *blacks },
        TailOp::Vibrance(a) => PointOp::Vibrance(*a),
        TailOp::Lut { lut, space, strength } => PointOp::Lut { lut: Arc::clone(lut), space: *space, strength: *strength },
        TailOp::LocalTone { .. } | TailOp::Filter { .. } | TailOp::Sharpen { .. } => return None,
    })
}

/// The tail as a GPU chain for a base of `size`: consecutive pointwise operations fuse into one
/// pass, every neighbourhood operation is its own node. `grids` has one entry per operation, `Some`
/// for [`TailOp::LocalTone`]. Pixel radii are per mille of the long edge, as on the CPU.
pub fn gpu_nodes(ops: &[TailOp], grids: &[Option<Arc<LocalToneGrid>>], size: (u32, u32)) -> Result<Vec<GpuNode>, GpuError> {
    let long = size.0.max(size.1) as f32;
    let mut nodes: Vec<GpuNode> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        if let Some(p) = point_op(op) {
            match nodes.last_mut() {
                Some(GpuNode::Point(run)) => run.push(p),
                _ => nodes.push(GpuNode::Point(vec![p])),
            }
            continue;
        }
        nodes.push(match op {
            TailOp::LocalTone { highlights, shadows, whites, blacks, grid } => {
                let Some(Some(data)) = grids.get(i) else {
                    return Err(GpuError::InvalidArgument("the local tone grid is missing".into()));
                };
                GpuNode::LocalTone(LocalToneOp {
                    id: *grid,
                    grid: Arc::clone(data),
                    highlights: *highlights,
                    shadows: *shadows,
                    whites: *whites,
                    blacks: *blacks,
                })
            }
            TailOp::Filter { radius, box_kernel, high } => {
                GpuNode::Filter(FilterOp { sigma: radius / 1000.0 * long, box_kernel: *box_kernel, high: *high })
            }
            TailOp::Sharpen { amount, radius, threshold } => {
                GpuNode::Sharpen(SharpenOp { amount: *amount, radius_px: radius / 1000.0 * long, threshold: *threshold })
            }
            _ => continue,
        });
    }
    Ok(nodes)
}

pub fn gpu_tone(tone: ToneMap) -> GpuToneMap {
    match tone {
        ToneMap::Clip => GpuToneMap::Clip,
        ToneMap::SoftHighlights => GpuToneMap::SoftHighlights,
        ToneMap::Aces2 => GpuToneMap::Aces2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_scopes::DisplayTransform;

    #[test]
    fn wanted_limits_never_exceed_the_adapter() {
        let small = wgpu::Limits { max_texture_dimension_2d: 4096, max_buffer_size: 64 << 20, max_storage_buffer_binding_size: 64 << 20, ..wgpu::Limits::default() };
        let w = wanted_limits(&small, false);
        assert_eq!(w.max_texture_dimension_2d, 4096);
        assert_eq!(w.max_buffer_size, 64 << 20);
        let big = wgpu::Limits { max_texture_dimension_2d: 32768, max_buffer_size: 8 << 30, ..wgpu::Limits::default() };
        let w = wanted_limits(&big, false);
        assert_eq!(w.max_texture_dimension_2d, 16384);
        assert_eq!(w.max_buffer_size, 1 << 30);
    }

    #[test]
    fn pointwise_runs_fuse_and_neighbourhood_ops_split() {
        let ops = [
            TailOp::Gain(2.0),
            TailOp::Saturation(1.2),
            TailOp::Filter { radius: 4.0, box_kernel: false, high: false },
            TailOp::Gain(0.5),
        ];
        let nodes = gpu_nodes(&ops, &[None, None, None, None], (2000, 1000)).unwrap();
        assert_eq!(nodes.len(), 3);
        assert!(matches!(&nodes[0], GpuNode::Point(p) if p.len() == 2));
        // 4 per mille of the long edge (2000 px).
        assert!(matches!(&nodes[1], GpuNode::Filter(f) if (f.sigma - 8.0).abs() < 1e-5));
        assert!(matches!(&nodes[2], GpuNode::Point(p) if p.len() == 1));
    }

    #[test]
    fn local_tone_without_its_grid_is_an_error_and_empty_tail_is_empty() {
        let op = TailOp::LocalTone { highlights: 0.0, shadows: 0.0, whites: 0.0, blacks: 0.0, grid: 1 };
        assert!(matches!(gpu_nodes(&[op], &[None], (10, 10)), Err(GpuError::InvalidArgument(_))));
        assert!(gpu_nodes(&[], &[], (10, 10)).unwrap().is_empty());
    }

    #[test]
    fn tone_map_names_map_one_to_one() {
        assert_eq!(gpu_tone(ToneMap::Clip), GpuToneMap::Clip);
        assert_eq!(gpu_tone(ToneMap::SoftHighlights), GpuToneMap::SoftHighlights);
        assert_eq!(gpu_tone(ToneMap::Aces2), GpuToneMap::Aces2);
    }

    #[test]
    fn base_keys_compare_by_image_and_fingerprint() {
        let a = BaseKey { image: ImageId(1), fingerprint: 7 };
        assert_eq!(a, BaseKey { image: ImageId(1), fingerprint: 7 });
        assert_ne!(a, BaseKey { image: ImageId(1), fingerprint: 8 });
        assert_ne!(a, BaseKey { image: ImageId(2), fingerprint: 7 });
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
        L.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Needs an adapter (skips without one, like `rawgraph-gpu/tests`): the texture is what Slint
    /// accepts, and its pixels equal the CPU frame within one code value.
    #[test]
    fn gpu_texture_is_importable_and_matches_the_cpu_frame() {
        let _g = lock();
        let ctx = match GpuContext::new() {
            Ok(c) => Arc::new(c),
            Err(e) => {
                eprintln!("skipped: no GPU adapter ({e})");
                return;
            }
        };
        let (w, h) = (53u32, 31u32);
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[x as f32 / w as f32 * 4.0, y as f32 / h as f32, 0.2, 1.0]);
            }
        }
        let base = ImageBuf::from_rgba(w, h, data).expect("buffer size");
        let ops = [TailOp::Gain(1.5), TailOp::Saturation(1.2)];
        let mut viewer = GpuViewer::new(ctx);
        assert!(viewer.render(&[], 0.0, GpuToneMap::Aces2).is_err(), "no base yet");
        let key = BaseKey { image: ImageId(1), fingerprint: 1 };
        viewer.set_base(key, &base).unwrap();
        assert!(viewer.has_base(&key));
        assert_eq!(viewer.base_size(), Some((w, h)));
        let nodes = gpu_nodes(&ops, &[None, None], (w, h)).unwrap();
        let first = viewer.render(&nodes, 0.0, GpuToneMap::Aces2).unwrap();
        let second = viewer.render(&nodes, 0.0, GpuToneMap::Aces2).unwrap();
        let third = viewer.render(&nodes, 0.0, GpuToneMap::Aces2).unwrap();
        assert!(first != second && second != third && first != third, "frames rotate through three textures");
        let fourth = viewer.render(&nodes, 0.0, GpuToneMap::Aces2).unwrap();
        assert_eq!(first, fourth, "the ring wraps after three");
        let first = fourth;
        assert!(first.usage().contains(wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING));
        assert_eq!(first.format(), wgpu::TextureFormat::Rgba8Unorm);
        assert!(slint::Image::try_from(first).is_ok());
        let gpu = viewer.read_last().unwrap();
        let cpu = rawgraph_engine::apply_tail_cpu(&base, &ops);
        let (_, cpu) = DisplayTransform { exposure_ev: 0.0, tone_map: ToneMap::Aces2 }.apply_with_rgba8(&cpu);
        assert_eq!(gpu.len(), cpu.len());
        let worst = gpu.iter().zip(&cpu).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(worst <= 1, "largest difference {worst} code values");
        viewer.reset();
        assert!(!viewer.has_base(&key));
    }
}
