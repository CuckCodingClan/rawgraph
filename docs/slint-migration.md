# Migration from egui to Slint

Goal: replace the egui frontend (`rawgraph-app`) by a Slint frontend (`rawgraph-slint`). egui stays the default
until Slint reaches parity; both open the **same project library** (`projects.sqlite3` in the data dir,
`--data-dir` supported), so projects, last-opened project and per-project resume selection are shared.

Slint is pinned to `=1.19.1` (features `std`, `backend-winit`, `renderer-software`, `compat-1-2`). Launch with `RawGraph Slint.cmd`.

Cross build for Windows gnullvm (no prebuilt ONNX Runtime there, so the depth model is off):
`cargo build --target x86_64-pc-windows-gnullvm -p rawgraph-slint --no-default-features`.

## Phases

1. **Milestone 1 (this crate).** Project picker, gallery strip with background thumbnails, node list of the project
   graph, Controls generated from `NodeKind::params()` (two-line sliders, double-click resets, Choice/Toggle shown
   as value text), CPU viewer (`Evaluator` + ACES 2.0 display transform) with a coalescing render worker,
   Fit / 2x / 3x Fit, Ctrl+scroll zoom at cursor, drag pan, Live Save (1.5 s quiet, 10 s max, never during a drag,
   on close and on project switch), selected image/node remembered in `Project::resume_image/resume_node`.
2. **GPU viewer, scopes, gallery parity.** Enable Slint's `unstable-wgpu-30` and the femtovg-wgpu renderer and
   share the wgpu device with `rawgraph-gpu`: set the wgpu settings in the window's `BackendSelector`, render the
   display transform into a `wgpu::Texture`, and hand it to Slint with `slint::Image::try_from(wgpu::Texture)`
   (Rust API of the feature). Same fit-relative viewer code, no CPU readback. Scopes: `rawgraph-scopes` is already
   UI-free; replace `rawgraph-scope-views` (egui) by Slint paths or by images rendered in Rust. Gallery: ratings,
   flags, labels, filter/sort, thumbnail disk-cache sharing (needs a JPEG decoder in the Slint crate or moving the
   cache codec into `rawgraph-project`).
3. **Node graph editor.** Canvas with nodes, wires, groups, undo history; custom Slint element drawing via `Path`
   or a rendered image; interaction logic (hit testing, snapping) written as pure Rust first.
4. **Remaining panels and tools.** Curves, crop handles, brush, gradient editor, export, keywords, metadata,
   rename, recipes, settings, multi-monitor workspaces. Choice/Toggle/Group controls get proper widgets.
5. **Switch default, delete egui.** `rawgraph-app` is removed together with `rawgraph-scope-views` and `rawgraph-icons`'
   egui painters; the Slint crate is renamed to the app.

### Phase 2 status

* **Scopes (done in code, not yet compiled or run).** The UI-free parts of `rawgraph-scope-views` (prepare, render,
  trace tints/mode enums, clip/saturation readout text) moved into the new egui-free crate `rawgraph-scope-prep`;
  `rawgraph-scope-views` re-exports them, so `rawgraph-app` is unchanged. `rawgraph-slint` has a scopes panel
  (`ui/scopes.slint`, `src/scopes.rs`): 2x2 waveform / parade / vectorscope / histogram images from the prepared
  premultiplied RGBA, graticule drawn in Slint, clip + saturation readout line. A scope thread takes the newest
  display image from the render worker (`scopes::submit`, latest wins), analyses with step 2 and refines with step 1
  after 250 ms idle. Open: panel toggles / modes (waveform mode, parade mode, log histogram), axis labels, hover
  readouts, dock/resize (fixed 290 px tall in the Controls column), source-aware scopes for the GPU viewer path.

## Shared vs rewritten

Shared unchanged: `rawgraph-core`, `-engine`, `-io`, `-project` (library, resume selection, ThumbCache), `-scopes`,
`-gpu`, `-fx`, `-batch`, `-rename`. Rewritten: everything in `rawgraph-app` that touches egui, plus `-scope-views`.

## Extraction of frontend-agnostic logic

`rawgraph-app` is a binary crate; the Slint crate currently carries small copies of: `live_save.rs` (scheduler),
the file `Provider` (from `provider.rs`), the render worker (from `render.rs`), the data-dir logic (`datadir.rs`) and
the project session handling (from `session.rs`). Before phase 3 move these into a library crate (`rawgraph-session`):
`DataDirs`, `LiveSave`, `FileProvider` + LRU, render worker with coalescing, `Session` (project, selection, dirty,
`saveable_project`, undo `History`), then make both frontends depend on it and delete the copies.
