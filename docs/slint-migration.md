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

## Shared vs rewritten

Shared unchanged: `rawgraph-core`, `-engine`, `-io`, `-project` (library, resume selection, ThumbCache), `-scopes`,
`-gpu`, `-fx`, `-batch`, `-rename`. Rewritten: everything in `rawgraph-app` that touches egui, plus `-scope-views`.

## Extraction of frontend-agnostic logic

`rawgraph-app` is a binary crate; the Slint crate currently carries small copies of: `live_save.rs` (scheduler),
the file `Provider` (from `provider.rs`), the render worker (from `render.rs`), the data-dir logic (`datadir.rs`) and
the project session handling (from `session.rs`). Before phase 3 move these into a library crate (`rawgraph-session`):
`DataDirs`, `LiveSave`, `FileProvider` + LRU, render worker with coalescing, `Session` (project, selection, dirty,
`saveable_project`, undo `History`), then make both frontends depend on it and delete the copies.

## Controls widgets (Slint, code only — not yet compiled or run)

Done in `crates/rawgraph-slint`:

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
