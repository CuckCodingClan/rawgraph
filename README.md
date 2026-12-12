# RawGraph

Local-first RAW photo analysis, organization, and non-destructive editing through reusable node graphs. A professional tool inspired by the node workflows of Cinema 4D Xpresso and Fusion.

## Design rule: dimensions and positions are relative

**This applies throughout RawGraph, not just in the viewer.** Express every ordinary editing dimension and position relative to the thing it acts on: the image or canvas for crop, placement, and generator handles; the relevant frame or container for layout. Use normalized coordinates, percentages of the relevant extent, or multipliers. The same settings must preserve the same framing, placement, and proportions across resolutions, previews, and exports. Pixel counts are an implementation detail unless the operation explicitly requires an exact pixel count.

**Fit is the reference for viewer zoom.** Fit shows the whole image. Click zoom uses **2× or 3× Fit**, and **Ctrl+scroll** zooms continuously around the pointer. Show zoom as **Fit** or a multiple of Fit, not as a percentage of native pixels. Do not add a default **100% / 1:1** mode, snap to pixel size, or make a zoom-in action shrink a small image. When zoom is retained across photos, retain the same multiple of each photo’s Fit, regardless of resolution.

**Sharper pixels must not move the picture.** Preview resolution, native resolution, and display density determine how much detail to render, not how big the image appears. Replacing a proxy with a sharper render must preserve the zoom, pan, and image point under the cursor. A small image may have no more detail to reveal; it still zooms in normally.

**Use pixels only for controls where an exact pixel count is the point**, such as export dimensions. For ordinary viewing and editing, prefer fit-relative or image-relative controls. Keep pixel-based options explicit and opt-in; never use them as the default way to size or zoom an image.

## Quick start

New projects start with **Source → Develop → Export**. Choose a folder in Source, select Develop to edit and preview, then set an output folder in Export. Source files stay external; your project stores the graph and edits.

Select processing nodes and press **D** in the graph to bypass them, or use **Disable (Bypass)** / **Enable (Bypass)** in the node context menu. Bypass retains settings and wires, is saved with the project, and can be undone. Nodes without supported pass-through semantics cannot be bypassed.

Projects live only in the local Project Manager library; there are no standalone project files to open, save or drop onto the window. **New project** asks for a name and creates a library project. **Live Save** is always on (there is no switch): edits are written to the library about 1.5 s after you stop (at most every 10 s while you keep editing, never during a slider drag), and switching projects or closing writes pending edits first. The status bar shows Saving... / Saved / Save failed; a failed or conflicting write keeps your edits open and unsaved. Ctrl+S saves immediately. Untitled work is asked for a project **name** once before its first save (Cancel keeps the edits), never for a file path. If the library is unavailable the error is shown and your edits stay open. Crash-recovery copies stay internal and are offered at the next start. In the Project Manager, **Import project...** adds a `.rawgraph` package as a new, independent library project (the package file is only read), and **Export project...** writes a copy to a package file without changing the open project or what Ctrl+S and Live Save write to.

In the viewer toolbar, **Click: 2× Fit / 3× Fit** switches the target for the next image click without changing the current zoom. The target is shared with Split View and saved on exit. Click the image again to return to Fit; plain scroll changes photos and Ctrl+scroll zooms continuously.

In Single View, arm Develop's white-balance eyedropper and hover over the picture to preview a neutral correction. Click to commit the outlined sample, or drag a box to average a larger area. The cursor box has a fixed screen size, so zooming in samples a smaller part of the image. Moving out of the picture or pressing Escape discards the preview. Split View does not yet show the live correction.

Open **View → Settings...** for program-wide viewer, preview, renderer, cache and save options. These preferences are saved on exit; view tone is an exception and lasts only for the current session. It affects the preview and scopes and can optionally be applied on export (EXR remains linear). The Project tab points to project-specific settings in the node Controls; those settings are saved in the project.

Build and run with stable Rust (Windows also needs the MSVC build tools):

```text
cargo run --release -p rawgraph-slint
cargo test --workspace
```

The ONNX depth / normal / AI mask models are the cargo feature `depth-model` (on by default in `rawgraph-engine`, `rawgraph-slint`, `rawgraph-batch`). `ort` has no prebuilt ONNX Runtime for every target, so for example the cross build for Windows gnullvm turns it off. The Depth Map, Normal Map and AI Mask nodes still exist (projects load) but fail with "Depth model not available in this build" (AI Mask: "AI models not available in this build"):

```text
cargo build --target x86_64-pc-windows-gnullvm -p rawgraph-slint --no-default-features
```

Turning the feature off also drops `ort`, `ureq` (rustls, `ring`) and `sha2`, which are only used for the model. Other C-built dependencies may still need a cross C compiler on `PATH` (for example `x86_64-w64-mingw32-clang`).

For quick testing on Windows, double-click `RawGraph Dev.cmd` in the repository root (or press Ctrl+Shift+B in VS Code). It builds and runs the current source checkout with the `iter` profile: release optimisation without link-time optimisation and with incremental compilation, for quicker rebuilds after the first compile. Build output goes to the local disk (`%LOCALAPPDATA%\rawgraph-target`; set `RAWGRAPH_TARGET` to change it), because compiling into a network share is much slower. Shipped preview builds still use `--release`. If the build fails, the window stays open to show the error.

CI (`.github/workflows/ci.yml`): Linux clippy + tests on every push to `main` and every pull request, Windows tests on pull requests, macOS only when started manually.

## Versioning

Versions are written **`YYMM.N`**: two-digit year and month, then the release number within that month, starting at `1` and not zero-padded. Example: `2611.3` is the third release of November 2026.

- **Use this form everywhere people read a version:** window title, splash screen, `--version`, package and file names, the changelog, release pull requests, branches (`release/2611.3`), and Git tags (`2611.3`).
- **`Cargo.toml` is the only exception.** Cargo requires SemVer, so the workspace version is the same three numbers with dots: `26.11.3`. Do not use that form anywhere else.
- **A release** is its own small pull request that bumps the workspace version and adds the changelog line, followed by the tag on `main`.

## Third-party data

The Lens Correction node's Profile mode uses the [lensfun](https://lensfun.github.io) lens database (data only, no lensfun code): the XML files in `assets/lensfun/` are licensed under CC BY-SA 3.0 (`assets/lensfun/LICENSE-CC-BY-SA-3.0.txt`) and are built into the program. Software dependencies are listed in `THIRD-PARTY-NOTICES.txt` of every package.

## Documentation

| Looking for | Start here |
| --- | --- |
| Viewer, gallery, workspaces, editing, and export | [User guide](docs/user-guide.md) |
| Node types, ports, and settings | [Node reference](docs/node_structure.md) |
| Loading, caching, and benchmark commands | [Performance and benchmarks](docs/performance.md) |
| Project storage, migration, and recovery | [Project file format](docs/project-format.md) |
| Bundled Depth Map and Normal Map models, download and build notes | [ML models](docs/depth-estimate.md) |
| AI Mask models (subject, background, sky, person), licences and limits | [AI masks](docs/ai-masks.md) |
| Requirements, milestones, and crate layout | [Roadmap](docs/roadmap.md) |
| Publishing a graph as a Windows camera (Virtual Webcam node) | [Virtual Webcam](docs/virtual-webcam.md) |
| How the UI moved from egui to Slint (historical; finished, egui removed in #112) | [Slint migration](docs/slint-migration.md) |
| Known limitations and open questions | [Open points (German)](docs/offene-punkte.md) |
| Release history | [Changelog](CHANGELOG.md) |
