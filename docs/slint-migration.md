# Migration from egui to Slint

Goal: replace the egui frontend (`rawgraph-app`) by a Slint frontend (`rawgraph-slint`). egui stays the default
until Slint reaches parity; both open the **same project library** (`projects.sqlite3` in the data dir,
`--data-dir` supported), so projects, last-opened project and per-project resume selection are shared.

Slint is pinned to `=1.19.1` (features `std`, `backend-winit`, `renderer-software`, `renderer-femtovg-wgpu`, `unstable-wgpu-30`, `compat-1-2`). Launch with `RawGraph Slint.cmd`.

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
   UI-free; replace `rawgraph-scope-views` (egui) by Slint paths or by images rendered in Rust.
   **Gallery parity (done, `feat/slint-gallery`, not yet built/run):** ratings (0-5), flags (P/X/U), colour labels
   (6-9, same key again clears) with the egui shortcuts and overlays on the strip; filter bar (minimum rating, flag,
   label, sort by name/date/rating, direction); Left/Right/Home/End navigation; edits via `Project::image_mut`
   with Live Save; thumbnails go through the egui app's disk cache (`<data dir>/cache/thumbs`, key
   `256 | 1<<24`, JPEG q85, 1 GiB budget) using the `image` crate (jpeg only). Logic is in `src/gallery.rs` and
   `src/app.rs` (unit-tested), UI in `ui/gallery.slint`. Open: keywords/text/ISO filters, multi-selection,
   move the cache codec into `rawgraph-project` to drop the duplicate in `thumbs.rs`.
3. **Node graph editor.** Canvas with nodes, wires, groups, undo history; custom Slint element drawing via `Path`
   or a rendered image; interaction logic (hit testing, snapping) written as pure Rust first.
   *Progress (first increment, not yet compiled or run):* the left node list is replaced by a graph panel under the
   viewer (splitter-resizable, ~35 % high). `crates/rawgraph-slint/src/graph_view.rs` holds the pure, unit-tested logic
   (port layout, node/port/wire hit testing, bezier distance, pan/zoom-at-cursor, fit-all, pointer state machine,
   add-node filter); `ui/graph.slint` draws nodes, ports and wires (Slint `Path` with SVG commands built in Rust).
   Done: select (drives viewer + Controls), drag move (one Live Save touch on release), drag output<->input to connect
   (`Graph::connect_ports`, invalid = no change + status text), click wire + Delete, Delete node, Ctrl+D bypass,
   right-click add-node list (type to filter, Enter adds the top hit at the cursor), wheel zoom at cursor, drag-empty /
   middle-drag pan, fit-all button, groups drawn as one box.
   Remaining: group open/inner editing, create/ungroup, multi-select + box select, copy/paste, undo/redo history,
   snapping/insert-on-wire, parameter inputs and Layer add/remove ports, node-kind icons and category colours,
   Source folder picking on a new Source, marching-dash wires, keyboard Space-pan, boundary stubs of open groups,
   viewer follow of a different image on node add.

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
  readouts, dock/resize (fixed 290 px tall in the Controls column).
* **Gallery and node graph:** see the notes under phases 2 (gallery parity) and 3 (node graph editor, first increment) above.
* **GPU viewer (done in code, not yet compiled or run).**
- `src/gpu.rs`: `GpuSetup` creates the wgpu 30.0.2 instance/adapter/device/queue itself (limits as the egui app's
  `wanted_limits`, GL backend excluded), hands them to Slint with `WGPUConfiguration::Manual` and builds
  `rawgraph_gpu::GpuContext::from_device` on the same device. `GpuViewer` keeps one base image on the GPU
  (keyed by image + engine base fingerprint), runs the tail chain (`gpu_nodes`, same fusing as the egui app) and the
  display transform (`render_chain_into`) into one of two alternating `DisplayTarget`s.
- `rawgraph-gpu`: `DisplayTarget::new_for_ui` adds `RENDER_ATTACHMENT`, which `slint::Image::try_from(wgpu::Texture)`
  requires (plus `Rgba8Unorm`, `TEXTURE_BINDING`).
- `src/render.rs`: worker plans the tail (`plan_tail_gpu`), evaluates the base on the CPU once per image, uploads it, and
  sends the `wgpu::Texture` (Send) to the UI thread, which wraps it in a `slint::Image` (no pixel copy; Slint holds the
  clone). GPU error -> that frame is rendered on the CPU (status says why); 3 failures in a row or a lost device -> CPU
  for the session. Status line shows `GPU` or `CPU` and ms.
- `src/main.rs` `select_backend`: wgpu device + `require_wgpu_30`; if there is no GPU-backed adapter (Slint refuses CPU
  adapters unless `SLINT_WGPU_CPU=1`) or the device is refused, the winit software renderer and the CPU viewer are used.
  `RAWGRAPH_SOFTWARE=1` forces the software path.
- Scopes on the GPU path: the shown texture has no CPU copy, so after each GPU frame the worker calls
  `GpuViewer::scope_samples` (`rawgraph_gpu::display_samples`, step 2) and hands that `DisplayImage` to `scopes::submit`;
  the scope thread's idle refinement then re-analyses that same sampled image (half resolution, not a full-resolution pass).
- Left out compared to egui's `GpuSession`: several cached bases (LRU of 3), per-size classes, full-resolution
  resting-scope readback, `--gpu-fail` injection, renderer modes, OOM retry, exposure/tone selection (fixed ACES 2.0, 0 EV),
  cancellation of a running evaluation. `gpu_nodes`/`gpu_tone` are copies of `rawgraph-app` functions (that crate cannot
  be a dependency); move them into a shared crate when egui is removed.
* **Controls widgets (done in code, not yet compiled or run).**
  - `ui/controls.slint`: the Controls panel as one component (`Controls { ... }` in `main.slint`), sized relative (20 % of the window).
  - Two-line slider (`ui/slider.slint`): label left and value right, track below. Click the value to type; Enter commits, Esc cancels,
    `,` accepted as decimal point. Double-click the track or the label resets; no reset buttons. Shift/Ctrl-drag is a fine, relative drag
    (1/10 speed, no jump to the cursor). Arrow keys step 1 % (Shift 0.1 %), Home/End. Log/cube curves as in the egui slider.
  - Choice dropdown (`ui/dropdown.slint`): typing filters (case-insensitive contains), Up/Down move, Enter picks the highlighted item or
    the top match, Esc closes. It opens on the current item with an empty query, so Down + Enter picks the item below the current one.
  - Toggle switch; All | Individual switch with the "Inherits All / Own values · N images adjusted" line (not for Source, Merge or inside groups).
  - `src/controls.rs`: pure, unit-tested rules: parameter visibility per node state (Generator type/gradient style/ramp, Blur direction,
    Normal Map, Metadata filter/split, curve channel), value formatting (≤ 3 decimals, Filter radius shown in %), type-ahead logic.
  Open: unit tests and the Slint code have never been compiled; Reset this image, Publish-to-group menu, per-image multi-selection
  (`edit_targets`), colour picker/gradient/curve editors, angle dial, paired X/Y rows, node-specific sections (Crop, Lens, Export, …),
  group Controls (`group_controls`), tooltips/hints.

### Specialised Controls editors (done in code, not yet compiled or run; branch `feat/slint-editors`)

* **Curve editor** (`ui/curve_editor.slint`, logic `src/curve_logic.rs`): tabs L R G B S-S H-H H-S (same 7 channels as
  `CURVE_CHANNELS`, dot on tabs whose curve is not neutral), grid + neutral line + curve as `Path` commands built in Rust
  (96 samples of `rawgraph_fx::curve_eval`, viewbox 1000x1000). Press on empty space adds a point and drags it, drag moves
  (x stays between neighbours), release far outside the plot or double-click / right-click a point deletes it (min 2 points),
  double-click empty space resets the channel (neutral curve; the other channels stay), Hue vs Hue keeps both end points at
  one height. Stored per channel in `NodeData::CurveSet` (older single `Curve` read and converted on first edit).
  Missing vs egui: luminance histogram behind the curve, numeric in/out fields of the selected point.
* **Gradient editor** (`ui/gradient_editor.slint`): ramp image (256x24 RGBA from `GradientRamp::sample`, checkerboard),
  opacity stops above, colour stops below; click adds, drag moves, double-click deletes (2 minimum); selected stop has
  position / opacity / midpoint sliders and a colour picker. Scalar start/end ramp params are read as a ramp until first edit.
* **Colour picker** (`ui/color_picker.slint`): swatch, S/V square, hue strip, new/previous swatches, hex field. Used for the
  Generator solid colour (one row replaces `solid_r/g/b`) and for gradient stop colours. Out-of-range stored values stay until edited.
  Missing vs egui: R G B / H S V number fields.
* **Angle dial** (`ui/angle_dial.slint`): Generator `gradient_angle` and Blur `angle`; drag around the centre (0 right, 90 down),
  carries on past the range end, arrows step 1 (Shift 10), double-click resets.
* Wiring: `ui/editor_types.slint` (`EditorState` / `EditorLogic` globals), `src/editors.rs` (reads the selected node, forwards
  events, stores through `set_data` / `set_param`, pushes visuals; hooked from `refresh_params` and `editors::wire`),
  `ParamItem.kind` 3 (dial) and 4 (colour). The editors are appended below the parameter rows in `controls.slint`
  (`EditorState.kind` 1 curves, 2 gradient); the group-Controls worker can place `CurveEditor {}` / `GradientEditor {}` elsewhere.
* Edits mark the project dirty on every change; `EditorState.gesture` holds Live Save back during a drag. There is no undo history in the Slint
  frontend yet, so "one undoable edit per drag release" is: one Live Save revision after release.
* Logic duplicated from `rawgraph-app` (`curve_logic.rs`, `curve_editor.rs`, `color_picker.rs`, `gradient_editor.rs`,
  `angle_dial.rs`), without egui; fold into a shared crate when egui goes. Tests: `cargo test -p rawgraph-slint curve_logic editor_logic controls`.

## Shared vs rewritten

Shared unchanged: `rawgraph-core`, `-engine`, `-io`, `-project` (library, resume selection, ThumbCache), `-scopes`,
`-gpu`, `-fx`, `-batch`, `-rename`. Rewritten: everything in `rawgraph-app` that touches egui, plus `-scope-views`.

## Extraction of frontend-agnostic logic

`rawgraph-app` is a binary crate; the Slint crate currently carries small copies of: `live_save.rs` (scheduler),
the file `Provider` (from `provider.rs`), the render worker (from `render.rs`), the data-dir logic (`datadir.rs`) and
the project session handling (from `session.rs`). Before phase 3 move these into a library crate (`rawgraph-session`):
`DataDirs`, `LiveSave`, `FileProvider` + LRU, render worker with coalescing, `Session` (project, selection, dirty,
`saveable_project`, undo `History`), then make both frontends depend on it and delete the copies.
