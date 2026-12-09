# Migration from egui to Slint

> **Finished: the egui frontend was removed in #112 (2026-12-09).** `rawgraph-slint` is the only frontend;
> `rawgraph-app`, `rawgraph-scope-views` and `rawgraph-icons` are gone. This page is the historical record of the
> migration: "egui stays the default", "both frontends", "copies of `rawgraph-app` functions" and file paths under
> `rawgraph-app/src/` below describe the state at the time they were written. The Slint ports are now the only copy
> of that logic. Current build and run instructions are in the [README](../README.md).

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
   `256 | 1<<24`, JPEG q85, 1 GiB budget) using the `image` crate (jpeg only).
  **Thumbnails + vertical grid (`feat/slint-gallery-thumbs`, not yet built/run):** the `Gallery` component is a
  vertical grid filling its column (1 tile per row below 260 px, 2 up to 340 px, else 3; 4:3 tiles, picture `contain`ed,
  name only on hover or while there is no picture, elided; flag/label/stars overlays, accent border when selected; only tiles
  near the viewport are drawn). Host properties: `items`, `selected-index`, `count-text`, `active`, `show-filters` (hide the
  built-in 3-row filter bar), out `columns`; callbacks `select`, `key`, `filter-changed`, `visible-range(first,last)`.
  Up/Down move one grid row inside the component, Left/Right/Home/End stay in `gallery::step`. `thumbs::Pool` = half the cores
  (2-6) of workers fed by `Scheduler` (visible rows first, then nearest); a job = shared disk-cache hit, else
  `rawgraph_io::load_thumbnail` (same call as the egui `ThumbLoader`) and store. Results reach the model through
  `upgrade_in_event_loop` and are checked against the row's image id; `replace` (filter change / project switch) drops queued
  and in-flight results. Decode failures go to stderr (first 10) instead of being swallowed. Previous code: one thread, row
  order, errors dropped with `.ok()`. Logic is in `src/gallery.rs` and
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
   *Second increment (graph usability, not yet compiled or run):* split into `graph_view.rs` (geometry, view, fit,
   visuals), `graph_input.rs` (selection + pointer state machine), `graph_nav.rs` (open-group path/breadcrumb),
   `graph_edit.rs` (paste/group/ungroup/insert-on-wire), `history.rs` (snapshot undo/redo) and `graph_glue.rs`
   (Slint wiring; `main.rs` only registers callbacks). Fit-all on project open and on panel resize until the user
   pans/zooms; fit never goes below 70 % zoom (bigger graphs start at the top-left and are panned). Node cards are
   150 px wide, 13 px bold title, egui category colours (`kind_accent`), round letter badge as icon. Double-click a
   group (or context menu "Open group") shows its members with boundary stubs; breadcrumb at the top, Esc goes up.
   Ctrl+G groups, context menu ungroups. Shift/Ctrl-click toggles, left-drag on empty canvas box-selects, pan is
   middle-drag or Space+drag; dragging one of several selected boxes moves all. Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y undo
   and redo (snapshots of the `Graph`; committed after each discrete edit and by the 250 ms timer, skipped while a
   gesture is active). Controls code needs nothing: any param edit is caught by that timer and is one step; it can
   also call `History::commit(&graph)` directly. Ctrl+C/V copy/paste with remapped internal wires (internal
   clipboard, not the system one; pasted under the pointer, else shifted 48 px per repeat), Ctrl+A select all,
   Ctrl+D bypass on all selected. Drop a free node on a direct wire (highlighted green) to splice it in.
   Marching-dash wires (60 ms timer). Remaining: system-clipboard text copy/paste (egui format), cut, snapping,
   parameter inputs and Layer add/remove ports, Source folder picking on a new Source, viewer follow of a
   different image on node add, undo of selection/pan, Ctrl+Z while a text field has focus (not routed).

4. **Remaining panels and tools.** Curves, crop handles, brush, gradient editor, export, keywords, metadata,
   rename, recipes, settings, multi-monitor workspaces. Choice/Toggle/Group controls get proper widgets.
5. **Switch default, delete egui.** `rawgraph-app` is removed together with `rawgraph-scope-views` and `rawgraph-icons`'
   egui painters; the Slint crate is renamed to the app.

### Phase 2 status

* **Scopes (done in code, not yet compiled or run).** The UI-free parts of `rawgraph-scope-views` (prepare, render,
  trace tints/mode enums, clip/saturation readout text) live in the egui-free crate `rawgraph-scope-prep`;
  `rawgraph-scope-views` re-exports them. `rawgraph-slint` scopes panel (`ui/scopes.slint`, `scope_parts.slint`,
  `scope_freq.slint`; `src/scopes/`):
  * Layouts single / side by side / 2x2 / four stacked / 3x3 (icon row, `assets/icons/layout-*.svg`), one slot per
    cell, each with its own scope selector (Waveform, Parade, Vectorscope, Histogram, Frequency; duplicates allowed).
    All nine slots keep kind and settings when the layout shrinks (`scopes/layout.rs::Panel`). One `PrepareSettings`
    pane per visible slot goes to the scope thread (same fields as egui's `prepare_settings`).
  * Gear popover per slot (`settings.svg`): waveform Luma/RGB/R/G/B, parade RGB/YRGB/YCbCr, histogram Log + Stacked,
    frequency Curve/2D. Only modes backed by rendering. Gain/colourise/glow/lowpass are not exposed (defaults).
  * Axis labels in Slint: 10-bit codes 0..1023 on waveform/parade, 0/256/512/768/1023 on the histogram (scaled to
    its tallest inner bin, end bins excluded, `scopes/raster.rs::inner_scale`), frequency axes as egui.
  * Frequency (`scopes/freq.rs`, `scope_freq.slint`): log amplitude 0.1-1000 codes, x = share of Nyquist with
    "100 % . N lp" at the end, Y/Cb/Cr curves as Slint `Path`s (viewbox 1000x1000), dashed orange noise floor,
    resolution marker, readout "Noise Y .. . Cb .. . Cr .. codes" / "Resolution N % of Nyquist . measured at WxH";
    2D view = greyscale spectrum square with DC centred.
  * Every pixel for frequency: `scopes::sample_step()` is 1 while a visible pane is Frequency (`effective_step`);
    `render.rs` GPU path reads back with that step (was always FAST_STEP = 2), CPU frames are always step 1. Choosing
    Frequency while the last frame was sampled at 2 calls the resample hook (re-render of the current image).
  * Hover readouts (code value, Cb/Cr %, frequency curve text, 2D fx/fy) through `Hover` (TouchArea).
  * Open: dock/resize is the layout worker's; per-slot gain/colourise/glow/lowpass/clip markers, persistence of the
    panel settings across runs, zoomed vectorscope, per-pixel value readout (egui's readout.rs) are not done.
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
  tooltips/hints.
  - **Group Controls** (`src/group_controls.rs`, `GroupItem` in `ui/types.slint`, `Controls.group-*` in `ui/controls.slint`; code only, not compiled).
    `rows(graph, group, image, ui)` turns a group into a flat list: section header (name, fold state, power icon = bypass of that child),
    that node's own param rows (same `param_row`/`controls::hidden` as the node Controls), single published sliders as plain rows under
    their group label, a `Curve editor` placeholder row for Curves nodes (HOOK: swap in `CurveEditor` in `controls.slint`, kind 2).
    Row edits write the child node's param (`set_row`) and go through `request_render` + Live Save like a direct edit. Title row: name,
    info icon (hover tooltip: node count, custom node origin), pencil. All/Individual only for top-level groups (existing `mode_info`).
    Sections are open by default; fold state and edit mode live in `App.groups` (memory only; persistence is open).
    Edit mode is minimal: rename (Enter) and a list of published entries with remove. TODO: reorder, rename entries, intensity inputs,
    add/publish, persistence.

## Window layout (done in code, not yet compiled or run)

* Structure after egui, cleaner: top bar (project name left, toggles Gallery / Scopes / Metadata / Controls with icon + label right),
  left column (`MetadataPanel` on top, Gallery below: filter bar, vertical thumbnails), centre viewer over node graph,
  right column Controls / Scopes (docked at the bottom), status bar (status, save state, home icon = Project Manager).
  The old project-list column is gone; the picker overlay replaces it (click outside closes it once a project is open).
* `src/layout.rs` `LayoutState` (unit-tested: toggles, clamping, Scopes + Metadata leave room for Controls) owns visibility and splitter
  fractions (window width / body height). `main.slint` only displays them (`show-*`, `*-frac`) and reports `toggle-panel(int)` and
  `drag-split(int, float)`. Not persisted yet: add file persistence (e.g. next to `projects.sqlite3`) later.
* Slots for other workers: `ui/metadata.slint` (`MetadataPanel`), `ui/gallery_info.slint` (`GalleryInfo`).
* Theme tokens (spacing `s1..s5`, `radius-*`, `font-*`, `bar-h`, `header-h`) in `ui/types.slint`; shared widgets (`Icons`, `RgIcon`,
  `IconButton`, `PanelHeader`, `Splitter`) in `ui/widgets.slint`. SVGs are embedded via `@image-url` (`build.rs` uses `EmbedFiles`);
  new `assets/icons/fit.svg` (graph "fit all"; replaces the missing-glyph button; registered in `rawgraph-icons`).
* Removed: `graph-height` property (replaced by `graph-frac`). Viewer `status` text is no longer set (status is in the status bar).

* **Metadata, Keywords, capture info (done in code, not yet compiled or run; branch `feat/slint-metadata`).**
  - `src/metadata.rs`: pure, unit-tested formatting (`format_shutter` 1/250 s, `format_aperture` f/2.8, `format_iso`, `format_focal`,
    `format_date` (camera-local, no zone), `format_size` (MiB), `aspect_text` = long/short "1.5 (3:2)", `orientation_text` separate),
    `summary_rows` (only fields the file has; EV100 and aspect/orientation flagged "derived"; dimensions labelled "Source size"),
    `detail_rows` (grouped full list from `rawgraph_io::inspect_metadata`, search, raw EXIF/XMP/IPTC groups behind a toggle),
    8-entry inspect cache keyed by (path, mtime, size), background reader thread, `capture_lines` for the gallery capture info.
  - `src/keywords.rs`: port of the egui keyword logic (rows with counts, `parse_input`, `suggestions`, `complete`, add/remove/remove-exact/
    rename-everywhere on `Project::image_mut`); each edit calls `App::touch` (Live Save) and `Provider::set_keywords`.
  - `src/panels.rs`: glue to the Slint globals `MetadataState` / `KeywordsState`; `panels::wire` (main), `panels::refresh` on image/project change,
    `panels::tick` from the 250 ms timer (shows finished reads).
  - `ui/metadata.slint`: `MetadataPanel` (icon + value summary; "All fields" list with search, selectable values), `CaptureInfo`.
    `ui/keywords.slint`: `KeywordsPanel` (add field, Tab completes, Enter adds, suggestion chips, list with rename/remove-level/remove).
    Exported from `main.slint`; **not placed** (TODO(layout) comment there): MetadataPanel in the right column, KeywordsPanel + CaptureInfo under the gallery.
  - Open: multi-selection (functions take id lists, the panel passes the current image only), K shortcut (set `KeywordsState.focus-request`),
    keyword filter in the gallery, copy button for the full list, icons are simple Slint paths (not `rawgraph-icons`), keyword counts recomputed
    per keystroke (O(images)), no cache of suggestions.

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
`-gpu`, `-fx`, `-batch`, `-rename`, `-capture` (Live Capture, see below). Rewritten: everything in `rawgraph-app` that touches egui, plus `-scope-views`.

## Extraction of frontend-agnostic logic

`rawgraph-app` is a binary crate; the Slint crate currently carries small copies of: `live_save.rs` (scheduler),
the file `Provider` (from `provider.rs`), the render worker (from `render.rs`), the data-dir logic (`datadir.rs`) and
the project session handling (from `session.rs`). Before phase 3 move these into a library crate (`rawgraph-session`):
`DataDirs`, `LiveSave`, `FileProvider` + LRU, render worker with coalescing, `Session` (project, selection, dirty,
`saveable_project`, undo `History`), then make both frontends depend on it and delete the copies.

## Live Capture (`rawgraph-capture`)

Done: the webcam/monitor backends (Windows only; other targets return "only implemented on Windows"), the per-node
runtime (`LiveCaptures`: Start/Stop, device listing, region crop, rate counters, paused-when-bypassed, latest frame
wins) and the capture-metadata refresh moved out of `rawgraph-app` into the toolkit-free library `rawgraph-capture`.
Frontends differ only in two seams: a `Notify` callback (egui: `request_repaint`; Slint: none, a UI timer polls) and
`LiveSink` implemented on their image provider (`set_live` / `clear_live` / `preview_size`). The egui inspector section
stays in `rawgraph-app/src/live_capture.rs`; behaviour is unchanged.

Slint: `src/capture.rs` + `ui/capture.slint` (`CaptureState` global, `CapturePanel` at the top of the Controls scroll
area, shown only when a Live Capture node is selected): source (Webcam/Monitor), Find/Refresh devices, device
dropdown, Start/Stop, status and "N fps capture · N fps view · N fps scopes". Frames go to `Provider` (live map, `1<<63`
revision as in egui), the UI timer (8 ms) calls `request_render` when the provider's live revision changed, so the
render worker coalesces (latest wins). The viewer image of a Live Capture node is its generated image
(`capture::view_image`, same rule as egui's `image_for_target`). Stop keeps the last frame; project switch clears all.
Not yet in Slint: monitor region drag preview (`LiveNode::thumb`/`set_region` are ready), project switch from other
paths than `show_project`, deleting a node while streaming is handled by `LiveCaptures::sync` each tick.

## Virtual Webcam (`rawgraph-vcam`)

The Virtual Webcam node has its own Controls section in both frontends (`rawgraph-slint/src/vcam.rs` + `ui/vcam.slint`, `rawgraph-app/src/vcam_ui.rs`) over the shared toolkit-free `Vcam` runtime; see [Virtual Webcam](virtual-webcam.md). It renders on its own thread from a graph snapshot pushed by a UI timer, so it does not touch the viewer render worker.
