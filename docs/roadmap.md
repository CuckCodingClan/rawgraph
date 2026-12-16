# Requirements and roadmap

See the [RawGraph design rules](../README.md#design-rule-dimensions-and-positions-are-relative) and [performance benchmarks](performance.md) for project-wide constraints. This checklist tracks targets and validation work, not a feature inventory; see the [user guide](user-guide.md) for current behavior.

## Requirements

- **Desktop platforms:** native desktop application for Windows, macOS, and Linux, with consistent project/workflow behavior across platforms.
- **Project storage and collaboration:** work toward one local, versioned library database containing multiple projects, with external source images referenced rather than embedded. Design for a future authenticated project server that owns its database on server-local storage and serves multiple PCs; never share a live SQLite database over a network or sync folder. Stable identities, transactions, migrations, history, conflict handling, and recovery must support that path.
- **Rust performance core:** RAW processing, image operations, graph evaluation, metadata/catalog ingestion, caching, batch execution, and export. Keep pixel data and hot paths in Rust; any UI boundary must be efficient and versioned.
- **Professional scopes:** histogram, waveform, RGB parade, and vectorscope, targeting DaVinci Resolve-level capability and usability. Colorized. Define color-space semantics and validate accuracy with known test patterns.
- **Display layouts:** provide Resolve-like selectable single- and dual-monitor workspaces, with optional clean feed and/or scopes on a third or fourth display; restore sensibly when displays are disconnected or rearranged.
- **Node workflows:** typed data flow for images, collections, metadata, and scopes; editable graphs, batch execution, reusable recipes, and clear validation/errors.
- **RAW compatibility:** prioritize broad camera/file compatibility in the initial product; matching Adobe Camera Raw or Capture One rendering quality is a later optimization, not an MVP gate.
- **Parametric, non-destructive editing:** preserve editable operation parameters and source data throughout the graph; make edits reproducible, adjustable, and reversible.
- **Batch and per-image control:** nodes are created in **All** mode (same parameters for every incoming image) or **Individual** mode. Individual-mode nodes store parameter values keyed to each adjusted image identity, so settings persist independently of the current selection. Nodes compose in graph order, allowing shared edits and per-image tweaks together.
- **RAW and JPEG editing:** JPEGs use the same adjustment controls and graph workflow as RAWs, while respecting their lower latitude and already-rendered image data. White balance supports absolute settings and relative offsets on both formats; RAW absolute WB uses capture metadata as reference, while JPEG behavior accounts for baked-in WB and limited recovery.
- **Exposure values:** calculate and expose a capture-derived exposure value per image from ISO, shutter time, and aperture metadata. Let users edit values per image and apply collection-wide offsets (adding the same offset to each image's value), using parametric nodes that compose in graph order. Define units/reference and missing/inaccurate metadata behavior. Keep this distinct from pixel-based exposure compensation; JPEGs share controls but cannot recover clipped/discarded data.
- **Image controls:** effects can expose image inputs to modulate numeric parameters where spatial variation is meaningful (for example, blur radius). For scalar controls, black means no effect and white means the slider’s chosen strength; curves/remapping nodes can reshape the mapping. Discrete or categorical controls need explicit semantics rather than blindly interpolating values. This is distinct from merely blending the effect output.
- **HDR and precision:** use ACES as the internal working-space foundation, with a 32-bit floating-point image-processing flow and correct HDR handling throughout preview, scopes, and export. Specify the ACES variant, transfer/display transforms, and output targets during architecture work.

## Roadmap

### 1. Define and benchmark
- [ ] Set target cameras/formats, minimum hardware, display/GPU expectations, and project/license requirements; support Windows, macOS, and Linux.
- [ ] Build a permitted reference RAW corpus covering cameras, ISO, skin, saturated colors, highlights, fine detail, and difficult lighting.
- [ ] Benchmark candidate RAW engines and converters for rendering quality, camera coverage, performance, licensing, and distribution constraints.
- [ ] Specify color management, output formats/bit depths, scope behavior, and measurable performance budgets.

### 2. Architecture and interaction prototype
- [ ] Prototype a Rust-first processing core and select desktop UI technology based on performance, packaging, accessibility, and multi-monitor behavior.
- [ ] Define typed graph schema, execution model, caching, incremental recomputation, cancellation, errors, and project versioning.
- [ ] Build the local library: one versioned database for multiple separately identified projects, their catalogs, graphs, parameters, metadata and history, with transactional saves, migrations and backup/restore. Existing test projects need not remain compatible.
- [ ] Plan stable project, node and media IDs independent of paths; map external media locations per PC, detect missing assets and support relinking without changing identity.
- [ ] After single-user workflows are proven, add an authenticated, permission-controlled project server owning its database on server-local storage; multiple PCs use its API, never a shared live SQLite file. Provide consistent backups and tested restore.
- [ ] Design explicit per-node collaborative leases: show lock owner and state, acquire/renew/release, expire abandoned leases, and enforce expiry and fencing tokens transactionally with each write so stale owners cannot commit.
- [ ] Define atomic graph operations: connections and node deletion must validate all affected nodes, edges, permissions and leases in one transaction, with no partial changes. Define coordination for project-global actions (including catalog changes, undo and project deletion).
- [ ] Reject stale-client writes against revisions; preserve offline or disconnected edits as drafts and offer explicit review, rebase/merge or discard on reconnect, never silent overwrite. Validate concurrent edits, lease expiry, disconnects, conflicts and recovery across PCs.
- [ ] Define All/Individual node semantics, with Individual-mode parameters stored per image identity and persistent across selection changes; specify how nodes compose and serialize.
- [ ] Define RAW/JPEG input behavior and white-balance semantics: absolute settings use RAW capture metadata when available; relative-offset nodes remain composable after absolute WB; JPEG handling accounts for baked-in WB and limited recovery latitude.
- [ ] Specify ACES configuration, 32-bit float processing, HDR preview/display transforms, scope interpretation, and HDR export targets.
- [x] Prototype Resolve-like single-/dual-monitor layouts with optional clean feed and scopes on third/fourth displays; verify display loss/reconnect behavior. (Workspaces; the matching and fallback rules are unit-tested, real-hardware checks remain in the release test below.)
- [ ] Prototype graph interaction in an Xpresso/Fusion-inspired style: navigation, selection, typed ports, previews, inspector, search, grouping, undo/redo.

### 3. Library and graph MVP
- [ ] Rust-based folder scanning, metadata extraction, thumbnail/preview cache, filtering, sorting, selection, comparison, and culling.
- [ ] Source/folder and image-sequence nodes; metadata filter/split nodes with multiple named ranges and explicit unmatched handling.
- [ ] Analysis filters for image measures such as brightness; make heuristic nature clear. Support configurable flash-related filtering.
- [ ] Merge/collect and export nodes with defined ordering, duplicate, partial-failure, and retry behavior.
- [ ] Virtual Webcam output node: publish the graph result live as a virtual camera device that video-call and streaming apps (Teams, Zoom, OBS, browsers) can select, e.g. a Live Capture source graded through the graph. Windows first (Media Foundation virtual camera, Windows 11 `MFCreateVirtualCamera`; check the Windows 10 fallback), later macOS (CoreMediaIO camera extension) and Linux (v4l2loopback). Defined output size, frame rate and SDR encoding (display transform applied, like the viewer), explicit Start/Stop with nothing published until started, and behaviour when the graph cannot keep up (repeat the last frame).
- [ ] Rust graph evaluator with validation, bounded scheduling, progress, cancellation, caching, logs, and reproducible execution.
- [ ] Demonstrate end-to-end: folder → ISO ranges → separate noise-reduction settings → merge → export.

### 4. RAW development and scopes
- [ ] Integrate and benchmark RAW decode/demosaic for priority cameras, using Rust libraries or bounded FFI where necessary.
- [ ] Support RAW and JPEG with the same adjustment controls; absolute WB uses RAW capture metadata when available, while relative WB offsets compose afterward. Preserve JPEG baked-in-WB limitations.
- [ ] Define exposure-value calculation from ISO, shutter time, and aperture; specify units/reference, per-image edits, collection-wide offsets, graph composition, and missing/inaccurate metadata behavior. Distinguish this capture-derived value from pixel-based exposure compensation.
- [ ] Add All- and Individual-mode adjustment nodes; persist Individual parameters per image identity and verify sequential composition without flattening edits.
- [ ] Extend per-pixel image controls to more effects and add composable curve/range remapping.
- [ ] Establish camera/lens profile and color-managed preview/export strategy using ACES and a 32-bit floating-point pipeline; validate HDR scopes, display transforms, and HDR export.
- [x] Frequency scope (radial spectrum, noise floor per channel, resolution marker, 2D spectrum; measured on the analysed preview at every pixel).
  - [ ] Detail-map overlay in the viewer.
  - [ ] A/B curve overlay before/after a node.
  - [ ] Region-of-interest analysis at full resolution.
- [ ] Implement histogram, waveform, RGB parade, and vectorscope in the Rust rendering path; define sampling, modes, scales, color-space interpretation, and update behavior.
- [ ] Verify scope values against generated reference patterns and high-bit-depth inputs; compare capabilities and workflow with DaVinci Resolve.
- [ ] Compare RAW output against selected reference converters; document camera-specific limitations rather than claiming unverified parity.

### 5. Professional release
- [ ] Expand local adjustments, batch presets and reusable templates. (Graph groups and custom nodes: done, see "Groups and custom nodes".)
- [ ] Profile Rust hot paths and enforce performance/regression budgets for import, preview, scopes, graph evaluation, batches, memory, and export.
- [ ] Add project recovery, crash handling, accessibility, keyboard workflows, packaging, privacy/licensing review, and documentation.
- [ ] Test representative photo batches and Resolve-like single-/dual-monitor layouts, optional third-/fourth-screen clean feed/scopes, and display reconnect behavior on supported systems before release.
- [ ] Grading panel support (#162): DaVinci Resolve Mini Panel first (trackballs and rings for Lift / Gamma / Gain, knobs for the selected node's parameters, soft keys and both screens for node and parameter names). No official SDK and no public description of the Mini Panel's USB protocol (the Micro Color Panel's is public); starts with USB captures of the panel driven by Resolve.

## Structure

```text
README.md                      # Overview, design rules, quick start
docs/node_structure.md         # List of required nodes and their capabilities
Cargo.toml                     # Workspace; pixel crates are fully optimised in dev builds
crates/
  rawgraph-core/               # Float image buffers (ACEScg), colour math, capture EV, typed graph
                               #   with All/Individual parameters, CPU reference pixel operations
  rawgraph-engine/             # Caching, cancellable graph evaluator per image identity
  rawgraph-scopes/             # Provisional SDR display transform, histogram/waveform/parade/
                               #   vectorscope computation, test patterns
  rawgraph-scope-prep/         # UI-free scope picture preparation (traces, histogram raster, readout text)
  rawgraph-io/                 # RAW/DNG (rawler) and JPEG/PNG/TIFF decoding, metadata, export writers
  rawgraph-project/            # Project file (SQLite), stable image ids with relinking, culling data,
                               #   filter/sort, parallel folder scan
  rawgraph-fx/                 # Effects on the CPU reference path: tone curve, hue/saturation, sharpen,
                               #   vignette, crop/rotate, lens correction, brush rasterization, curves,
                               #   colour wheels, clarity, layer placement and blending
  rawgraph-batch/              # Export pipeline: progress, cancel, partial failure, retry, 16-bit, ICC, metadata
  rawgraph-rename/             # Caption sheets (.xlsx/.csv), naming rules, safe two-phase batch rename of files,
                               #   undo log, block check
  rawgraph-gpu/                # GPU pixel path (wgpu): display transform and pointwise operations, verified
                               #   against the CPU reference; used by the application's interactive preview
  rawgraph-slint/              # Desktop application (Slint 1.19, wgpu 30); the only frontend since #112
docs/offene-punkte.md          # Open questions and open points (German)
docs/project-format.md         # Project file format 3: schema, migration, revisions, conflict rule
packaging/                     # Script that builds the distributable folder and zip (static runtime, licences)
```
