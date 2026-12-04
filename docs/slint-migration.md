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

## Shared vs rewritten

Shared unchanged: `rawgraph-core`, `-engine`, `-io`, `-project` (library, resume selection, ThumbCache), `-scopes`,
`-gpu`, `-fx`, `-batch`, `-rename`. Rewritten: everything in `rawgraph-app` that touches egui, plus `-scope-views`.

## Extraction of frontend-agnostic logic

`rawgraph-app` is a binary crate; the Slint crate currently carries small copies of: `live_save.rs` (scheduler),
the file `Provider` (from `provider.rs`), the render worker (from `render.rs`), the data-dir logic (`datadir.rs`) and
the project session handling (from `session.rs`). Before phase 3 move these into a library crate (`rawgraph-session`):
`DataDirs`, `LiveSave`, `FileProvider` + LRU, render worker with coalescing, `Session` (project, selection, dirty,
`saveable_project`, undo `History`), then make both frontends depend on it and delete the copies.
