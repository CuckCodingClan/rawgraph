# RawGraph node structure

Current inventory for graph format 6 (sub-graph format 5). Node labels, stable keys, port types, choice order and defaults come from the core graph definitions (`crates/rawgraph-core/src/graph.rs`). Tables list stored settings; Controls may group settings or hide ones that do not apply. There is no compatibility layer for older Develop tone settings: files written before the Develop split do not load.

## Propose changes here

Edit the relevant node section in Git. To distinguish a request from an implemented setting, add a `**Requested changes:**` block under the node. For a new node, give its category, input and output types, defaults, and expected behavior. Keep the node ID and setting keys when proposing a display-name change. Git diffs will then show exactly what to implement.

## Shared graph controls

The read-only [Metadata panel](user-guide.md#metadata-panel) follows the Primary photo and does not alter graph settings or exported metadata.

- **Rename:** Right-click a node and choose Rename…, press F2, or double-click its title strip. Enter commits; Escape cancels. Names are trimmed, at most 80 characters, and an empty name resets the default. Group names remain their group labels; double-click the group body to open it.
- **All / Individual:** One shared setting set, or per-image overrides that inherit shared values when unset. These are distinct from a node’s own mode selector.
- **Ports:** All fixed ports carry `Images` collections. Merge and Layer have multiple collection inputs; Metadata Filter has multiple collection outputs.
- **Add Input:** Use the inset blue **+** tab at the left of the title bar. Each exposed input sits on the left edge beside its parameter name and value, which remain visible even at the default value. A scalar control reads clamped linear ACEScg luminance and scales the slider's effect per pixel (black = no effect / neutral value, white = the slider value). Filter Direction instead reads encoded XY in R/G. The matching image is used, otherwise a single-image output applies to every photo; a disjoint multi-image output is ignored. Controls do not join the main collection and a disconnected control leaves its slider in charge.
- **Bypass (Ctrl+D or right-click → Disable):** every node. A bypassed node passes its first connected image input to every output unchanged (Merge and Layer: the first connected input; Split: everything on every output). A node without an image input (Source, an unconnected generator) and Export are muted: they output or write nothing. Bypassing a group bypasses every node inside it. Undoable; settings are kept.
- **Image inputs (Add Input):** implemented on Exposure (`ev`), Contrast (`amount`), Tone (all four), Presence (`vibrance`, `amount`), Sharpen (`amount`) and Filter (`radius`, `direction`).
- **Add Output:** Use the inset red **+** tab at the far right of the title bar, outside the A/I badge; image-producing nodes can expose Luma, R, G, B and A from the first built-in image output. These are additional labelled edge ports, not replacements for the original image output. Right-click an added port to remove it; additions and removals are undoable.

## Structure

### Group (`Group`)
A structural node, not part of the add-node menu: Ctrl+G turns selected nodes into one, a custom node inserts one. It is never evaluated and has no stored settings of its own; the evaluator sees the nodes inside it exactly as before (they keep their ids, wires and values).

- **Inputs / Outputs:** defined by the group, all `Images`. An input stands for an inner input port (a wire into the box is stored as a wire into that inner port), an output for an inner output port (a wire out of the box starts at that inner port). Labels are editable; they start as "<inner node>: <inner port>". Viewing a group shows the node behind its first output.
- **Stored in the node:** `label`, optional `color` (RGB), optional `origin` (the custom node it was inserted from; a note only, the group is a copy), `members` (direct children, nodes and nested groups), `inputs`, `outputs` (`label`, inner `node`, `port`), `published` (`label`, inner `node`, parameter key).
- **Group Controls:** a group publishes whole nodes (shown as a collapsible section with exactly the node's own Controls and a bypass switch) and single parameters (a slider with its own label), in the group's order. Sections are open by default; open/closed and edit mode are remembered. The pencil switches to edit mode: rename, drag to reorder, remove, add node sections, port names, and the input icon per slider that can take an image.
- **Published parameters:** read and write the inner node's own parameter. A published parameter with an implemented image input can be turned into a group input ("Expose intensity input"): the wire goes to the inner node's control port, black = neutral, white = the slider value.
- **Mapped published controls:** an entry may carry a `map` (value map for its primary target), a `fan` (more targets, each with its own map) and a `range` (min, max, default of the control itself). A value map is `scale * v + offset` with optional `clamp_min` / `clamp_max`, `abs`, `neg_only` / `pos_only` (a signed control splits into two halves) and `exp2` (`2^(scale * v + offset)`, a gain from stops). The control value itself is not stored: it is read back from the first target that is not at its rest value (inverse of its map), so per-image (Individual) values keep living in the inner nodes, and a plain entry (no map, no fan, no range) is exactly the 1:1 control of older files. New fields are skipped when neutral, so old files load and files without mapped controls save as before. The Vignette and Grain groups use them.
- **All / Individual:** set on the outermost group only and applied to every node inside it; nodes inside a group show no A/I badge and cannot be switched on their own.
- **Rules checked on load:** every group has members; a node is in at most one group; groups never contain themselves and nest at most 16 deep; ports and published entries are unique and point at real ports and parameters of nodes inside the group; every wire across a group boundary has a port on each group it crosses; wires never end at a group node.

## Collection

### Merge (`Merge`)

- **Inputs:** A: Images (optional); B: Images (optional); C: Images (optional); D: Images (optional)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Same file name | `collision` | Keep both | Keep both / First input wins / Last input wins |

### Metadata Filter (`MetadataSplit`)

The one filter node (the former Metadata Filter and Split by Metadata, merged in project format 10). One **key** per node; up to 12 editable **ranges**, each with its own output, plus **Unmatched**. An image leaves through the first range that matches its value (an unnamed range keeps the label *Range n*, a named one shows its name); everything else leaves through Unmatched. One range with the Range 1 output is what the old Metadata Filter did; Unmatched is what its Invert did.

- **Inputs:** Images: Images (required)
- **Outputs:** Range 1 ... Range 12: Images; Unmatched: Images (port 12; it was port 6 before format 10). The graph shows the ranges that exist (and any range port that has a wire).
- **Structured settings:** `Ranges` (a list of `name`, `min`, `max`, `choices`, `from`, `to`; the new fields are skipped when empty)

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Key | `measure` | ISO | see below (stored index; the first six never changed) |
| Missing metadata | `missing` | Unmatched | Unmatched / Exclude |
| Text test | `keyword_op` | contains | contains / does not contain (Text keys only) |

| Kind | Keys (stored index) | A range is |
| --- | --- | --- |
| Number | ISO (0), Shutter time (1), Aperture (2), EV100 (3), Flash (4), Focal length (8), Focal length 35 mm eq. (9), Exposure compensation (10), Rating (13), As-shot white balance in K (26) | `min..=max`, limits included |
| Text | Keyword (5), Camera (6), Lens (7), File name (18), Folder (19), Body serial (20), Lens serial (21) | the range **name** is the text to look for: case-insensitive "contains" (Keyword: any part of the path, `rom` finds `Travel|Italy|Rome`); with "does not contain" the test is inverted |
| Choice | Pick / reject flag (14), Colour label (15), File type RAW / rendered (16), Orientation landscape / portrait / square (17), Exposure mode (22), Exposure program (23), Metering mode (24), White balance mode (25), GPS position (27) | a set of options (`choices`, option indices 0 to 31) |
| Date-time | Capture date / time (11) | `from..=to` in Unix milliseconds on the camera-local timeline; an open side is `null` |
| Time of day | Time of day (12) | `from..=to` in minutes since midnight; `from > to` wraps midnight (22:00 to 02:00) |

Missing metadata: an image without a value for the key (no ISO, no GPS check done, ...) goes to Unmatched or, with *Exclude*, to no output. Rating, flag and colour label always have a value; the Keyword key has no missing value (an image without keywords contains nothing). Orientation is the stored size turned by the EXIF orientation (5 to 8 swap width and height). Capture time and time of day use the time as the provider reports it (a time correction of a Metadata Edit node is not applied).

**Migration (format 9 -> 10).** An old Metadata Filter becomes this node with one range `[min, max]` (the keyword text becomes the range name; the measure and `keyword_op` are kept) and its wires are moved: not inverted: Range 1; inverted: Unmatched. *Missing metadata*: Exclude stays Exclude; inverted + Include becomes Unmatched (exact: outside the range plus the missing values); **not inverted + Include cannot be kept** (a range cannot carry missing values), it becomes Exclude and the migration reports it. Per-image values become per-image ranges; a per-image Invert that differs from the node-wide one is dropped (reported). An old Split keeps its ranges; its Unmatched wires, group output ports and output aliases move from port 6 to 12 (aliases from 7 to 13). Published controls of the removed `min`, `max`, `invert`, `missing` of a Filter are dropped.

### HDR Merge (`HdrMerge`)

Cuts the incoming collection into image groups (an exposure bracket per group) and merges each group into one scene-linear HDR image at the exposure of the group's reference (the member with the median exposure value; with an unknown value the middle one in capture order, and the result is then expressed at the median measured exposure; the f-number is ignored for the whole group when one member lacks it). The output collection is the references, in the input order. A group of one image passes through unchanged. Category: Collection.

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Group by | `group_by` | Bracket | Capture time / Bracket / Manual / Whole collection |
| Max gap | `gap_s` | 2 s | 0 to 60 |
| Max group size | `max_size` | 9 | 2 to 25 (whole numbers) |
| Group number | `group` | 0 | 0 to 999; per image (Individual), 0 = none; used by Manual |
| Exposure ratios | `exposure` | Measured | Measured / Metadata |
| Align frames | `align` | On | Off / On |
| Max shift | `max_shift_pct` | 3 % of the long side | 0 to 10 |
| Deghost | `deghost` | 0.5 | 0 to 1 (0 = off) |
| Clip level | `clip` | 0.95 of each frame's white level | 0.5 to 1 |

Group by, gap and size are read from the All values even in Individual mode. The gap is measured from the end of the previous exposure; a Bracket spreads over at least 0.7 stop, otherwise its images stay single.

### Panorama (`Panorama`)

Cuts the incoming collection into image groups (a sweep of overlapping frames per group) and stitches each group into one panorama (see [Panorama](user-guide.md#panorama)). The output collection is the references (the middle frame of each group in capture order, the lower middle for an even count), in the input order; each output image has the identity of its reference and the size of the panorama, not of the reference frame. A group of one image passes through unchanged. Behind an HDR Merge the groups are formed from the HDR images (HDR panorama). Category: Collection.

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Group by | `group_by` | Capture time | Capture time / Manual / Whole collection |
| Max gap | `gap_s` | 5 s | 0 to 120 |
| Max group size | `max_size` | 25 | 2 to 25 (whole numbers; the stitcher accepts 25 frames, a larger group is refused before any frame is loaded) |
| Group number | `group` | 0 | 0 to 999; per image (Individual), 0 = none; used by Manual |
| Projection | `projection` | Cylindrical | Cylindrical / Spherical / Planar |
| Blend | `blend` | Multiband | Multiband / Feather |
| Blend levels | `levels` | 5 | 2 to 6 |
| Match exposure | `exposure_comp` | On | Off / On |
| Crop to content | `crop` | On | Off / On |
| Focal length | `focal` | From metadata | From metadata / Estimate |
| Focal length (35 mm equiv.) | `focal_mm_35` | 0 (automatic) | 0 to 400; a value above 0 replaces the metadata and the estimate |
| Keep typed focal length fixed | `focal_fixed` | Off | Off / On; with a typed value, On keeps it exactly (otherwise it is the start value and the alignment may move it by up to 10 %) |
| Feature resolution | `work_px` | 1200 px | 600 to 3000 |

Group by, gap and size are read from the All values even in Individual mode. The gap runs from the end of the previous exposure to the start of the next; behind an HDR Merge it runs from the end of a bracket's last exposure to the start of the next bracket's first.

### Layer (`Layer`)

Any number of layer inputs, listed bottom to top; Controls adds, removes and reorders layers. Each layer has a stable id `N`, used in its keys.

- **Inputs:** Layer N: Images (optional), one per layer
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Mode | `mode` | Match | Match / All combinations |
| Layer on | `lN_on` | On | Off / On |
| Blend | `lN_blend` | Normal | Normal / Add / Subtract / Multiply / Screen / Overlay / Darken / Lighten / Difference / Soft Light / Hard Light / Color Dodge / Color Burn / Exclusion |
| Opacity | `lN_opacity` | 1 | 0 to 1 |
| Fit | `lN_fit` | Fit | Fit / Fill / Crop / Stretch |
| Filter | `lN_filter` | Linear | Linear / Bicubic / Nearest |

The bottom layer has no blend, fit or filter. All combinations is not implemented yet; Match is used.

## Colour

### Colour (`HueSaturation`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images
- **Add Input:** Vibrance (`vibrance`), Saturation (`saturation`)

Vibrance and saturation are applied before the six colour bands.

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Vibrance | `vibrance` | 0 | -1 to 1 (boosts low-saturation colours more) |
| Saturation | `saturation` | 1 | 0 to 2 x |
| Red hue | `red_h` | 0 | -1 to 1 |
| Red saturation | `red_s` | 0 | -1 to 1 |
| Red luminance | `red_l` | 0 | -1 to 1 |
| Yellow hue | `yellow_h` | 0 | -1 to 1 |
| Yellow saturation | `yellow_s` | 0 | -1 to 1 |
| Yellow luminance | `yellow_l` | 0 | -1 to 1 |
| Green hue | `green_h` | 0 | -1 to 1 |
| Green saturation | `green_s` | 0 | -1 to 1 |
| Green luminance | `green_l` | 0 | -1 to 1 |
| Cyan hue | `cyan_h` | 0 | -1 to 1 |
| Cyan saturation | `cyan_s` | 0 | -1 to 1 |
| Cyan luminance | `cyan_l` | 0 | -1 to 1 |
| Blue hue | `blue_h` | 0 | -1 to 1 |
| Blue saturation | `blue_s` | 0 | -1 to 1 |
| Blue luminance | `blue_l` | 0 | -1 to 1 |
| Magenta hue | `magenta_h` | 0 | -1 to 1 |
| Magenta saturation | `magenta_s` | 0 | -1 to 1 |
| Magenta luminance | `magenta_l` | 0 | -1 to 1 |

### Black & White (`BlackWhite`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Red | `red` | 0.3 | -1 to 2 |
| Green | `green` | 0.59 | -1 to 2 |
| Blue | `blue` | 0.11 | -1 to 2 |

### Lift / Gamma / Gain (`ColorWheels`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Lift | `lift` | 0 | -0.5 to 0.5 |
| Lift red | `lift_r` | 0 | -0.5 to 0.5 |
| Lift green | `lift_g` | 0 | -0.5 to 0.5 |
| Lift blue | `lift_b` | 0 | -0.5 to 0.5 |
| Gamma | `gamma` | 0 | -1 to 1 |
| Gamma red | `gamma_r` | 0 | -1 to 1 |
| Gamma green | `gamma_g` | 0 | -1 to 1 |
| Gamma blue | `gamma_b` | 0 | -1 to 1 |
| Gain | `gain` | 0 | -2 to 2 EV |
| Gain red | `gain_r` | 0 | -2 to 2 EV |
| Gain green | `gain_g` | 0 | -2 to 2 EV |
| Gain blue | `gain_b` | 0 | -2 to 2 EV |

### LUT (`Lut`)

Applies an Adobe / Resolve `.cube` lookup table (1D, 3D, or a 1D shaper followed by a 3D cube). Without a readable file the image passes through and `validate()` reports the reason.

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images
- **Structured settings:** `LutFile` (absolute path of the `.cube` file; per image in Individual mode)

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Strength | `strength` | 1 | 0 to 1 |
| Input space | `input_space` | Display (view transform) | Display (view transform) / sRGB / Rec.709 display (clamped) / ACEScct (log) / Linear ACEScg |

## Detail

### Filter (`Blur`)

Controls displays Radius as a percentage of the long edge; stored values are per mille. For Motion Blur, Direction (hue) adds its hue to Direction: red 0°, green 120°, blue 240°. Saturation, brightness and alpha do not matter; grey and non-finite colours add zero. Control maps are evaluated as data, preserving Generator colours without display conversion.

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images
- **Add Input:** Radius (`radius`), Direction (hue) (`direction`)

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Radius | `radius` | 5 | 0 to 1000 ‰ of long edge (log scale) |
| Pass | `pass` | Low pass | Low pass / High pass |
| Kernel | `kernel` | Gaussian | Gaussian / Box / Lens (disk) / Motion / Radial zoom / Radial spin / Shape (diamond) / Median / Bilateral |
| Direction | `angle` | 0 | 0 to 360 deg |

GPU preview: Gaussian and Box, low and high pass, without a connected Radius map, run in the GPU tail (separable passes). The other kernels and a connected Radius or Direction map are a CPU base.

### Noise Reduction (`NoiseReduction`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Luma | `luma` | 0 | 0 to 1 |
| Chroma | `chroma` | 0 | 0 to 1 |
| Radius | `radius` | 0.3 | 0.05 to 2 ‰ of long edge |
| ISO adaptive | `iso_adaptive` | Off | Off / On |

### Sharpen (`Sharpen`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images
- **Add Input:** Amount (`amount`)

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Amount | `amount` | 40 | 0 to 150 |
| Radius | `radius` | 1.0 | 0.5 to 3 px (of the full-size file) |
| Detail | `detail` | 25 | 0 to 100 |
| Masking | `masking` | 0 | 0 to 100 |

Luminance-only unsharp mask in linear light (see the Sharpen section of the user guide). GPU preview: runs in the GPU tail unless an Amount map is connected (then the node is a CPU base).

### Clarity / Texture (`Clarity`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Clarity | `clarity` | 0 | -1 to 1 |
| Texture | `texture` | 0 | -1 to 1 |

### Dehaze (`Dehaze`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Amount | `amount` | 0 | -100 to 100 |

Dark channel prior on scene-linear data: atmospheric light from the brightest 0.1 % of the patch dark channel, transmission `t = 1 - 0.95 * amount/100 * dark(I / A)` refined with a guided filter and clamped to 0.1 to 1, `J = (I - A) / t + A`. A negative amount blends uniformly toward the atmospheric light (adds haze, up to 60 %). Estimation runs on a fixed 960 px grid of cell means (smoothed over 5 x 5 cells against noise; radii are fractions of the long edge), so preview and export agree. The guide of the guided filter is `Y / (Y + 0.2 A_Y)` and cells above the 99th percentile of the cell luminances (light sources) are never candidates for A, so the result does not depend on exposure (scaling the image scales the result) and small bright lights do not raise A. Amount 0 passes the image through unchanged. CPU base node (no GPU tail). Added without a graph format change: older files simply do not contain the kind.

### Defringe (`Defringe`)

Removes purple and green colour fringes along high-contrast edges (longitudinal chromatic aberration), like Lightroom's Defringe. Category Detail.

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Purple amount | `purple_amount` | 0 | 0 to 20 |
| Purple hue start | `purple_hue_lo` | 260 deg | 0 to 360 |
| Purple hue end | `purple_hue_hi` | 320 deg | 0 to 360 |
| Green amount | `green_amount` | 0 | 0 to 20 |
| Green hue start | `green_hue_lo` | 70 deg | 0 to 360 |
| Green hue end | `green_hue_hi` | 130 deg | 0 to 360 |
| Edge radius | `edge_radius` | 2 px | 0 to 16 |

A range whose start is above its end wraps through 0 (350 to 10). Algorithm (`rawgraph_fx::defringe`, scene-linear ACEScg): Sobel gradient of the perceptual luminance `Y / (Y + 0.18)` (exposure independent), edge weight = smoothstep(0.03, 0.12) of the gradient, dilated by the edge radius with a separable max filter. Hue is the chroma-vector hue (0 red, 120 green, 240 blue, 300 magenta of the ACEScg hexagon), weighted 1 inside the range and falling to 0 over 10 degrees outside. Each pixel moves towards its own luminance by `k = amount / 20 * hue weight * edge weight` (purple and green terms added, at most 1): `rgb' = rgb - k (rgb - Y)`, so luminance is kept and amount 20 turns a fully weighted fringe grey. Alpha is untouched. Both amounts 0 return the input image itself (bit exact). The edge radius is in full-resolution pixels and is divided by the proxy scale of the preview, so preview and export agree. CPU base node (no GPU tail). Added at the end of the kind list without a graph format change.

**Why a dedicated node and not a preset group.** The colour part of the job exists as nodes (Colour Range for the hue / saturation mask, Colour with its hue bands for desaturating, Layer / masks to combine). The edge part does not: there is no node that yields a luminance gradient magnitude and none that dilates (max filter) a mask. Filter high pass or Clarity give a signed detail signal, not an edge strength, and a blur of a mask only widens it softly, so a preset would defringe flat coloured areas (a purple flower) or miss fringes a few pixels from the edge. The three-way mask product (edge x hue x region) also would need several mask nodes per colour and would not expose the Lightroom controls (two amounts, two hue ranges) as one card. A dedicated node is therefore the only way that is both correct and simple to operate.

## Develop

### Develop preset group

Add Node → Develop → Develop preset group; new projects start with it. It is a normal group (see Group) of the nodes below, in this order, with every setting published, so clicking the group shows all sliders in Controls (labelled "Node · Setting") and the Curves editor:

| Step | Node | Lightroom section |
| --- | --- | --- |
| 1 | White Balance (`Develop`) | Basic: white balance |
| 2 | Exposure | Basic: exposure |
| 3 | Contrast | Basic: contrast |
| 4 | Tone (`DevelopTone`) | Basic: highlights, shadows, whites, blacks |
| 5 | Clarity / Texture | Basic: presence (clarity, texture) |
| 6 | Curves (`PointCurve`) | Tone Curve |
| 7 | Colour (`HueSaturation`) | Basic presence and Color Mixer |
| 8 | Sharpen | Detail |
| 9 | Noise Reduction | Detail |
| 10 | Lens Correction | Lens Corrections |

Each node also exists on its own; the group is a copy, editing it never changes the preset. Crop / Rotate, Vignette and Lift / Gamma / Gain are not part of the group.

### White Balance (`Develop`)

The node applies white balance to its input in graph order, with no tone controls. Absolute mode adjusts relative to the capture white balance; Relative mode applies the legacy WB Shift matrix to the incoming pixels anywhere in the chain.

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Mode | `wb_relative` | Absolute | Absolute / Relative |
| White balance | `wb` | As shot | As shot / Custom / Daylight / Cloudy / Shade / Tungsten / Fluorescent / Flash |
| Temperature | `temperature` | 6500 | 2000 to 25000 K (log scale) |
| Tint | `tint` | 0 | -150 to 150 |
| Temperature shift | `shift_temp` | 0 | -150 to 150 mired (Relative) |
| Tint shift | `shift_tint` | 0 | -100 to 100 (Relative) |

The RAW gain (DNG BaselineExposure or +0.35 EV, plus the fixed rendering offset) is applied by the decoder for every RAW file, independent of this node. Evaluation dispatches Develop by kind, not by position; relative mode resolves the old shift matrix instead of absolute settings, and operates on the already evaluated input. It never requests a RAW re-decode. The tail planner likewise uses that matrix in order; the pre-tone path is not a RAW decoder. Older projects that still store `baseline`, `baseline_default` or `brightness` on this node load with those values dropped.

The viewer's white-balance picker sets Custom temperature and tint; in single view it previews live while hovering.

### Tone (`DevelopTone`)

Category: Tone (not Develop).

Scene-linear, coupled local tone: a 512 px guided-filter grid separates base and detail, the four sliders act on the base.

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images
- **Add Input:** all four settings

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Lights | `highlights` | 0 | -1 to 1 |
| Shadows | `shadows` | 0 | -1 to 1 |
| White | `whites` | 0 | -1 to 1 |
| Black | `blacks` | 0 | -1 to 1 |

GPU preview: the grid is estimated on the CPU (cached) and the per-pixel part runs in the GPU tail. A connected control map keeps the node on the CPU.

## Effects

### Liquify (preset group)

Built by `liquify_preset` (Add Node -> Effects -> Liquify (group)): an entry Exposure (the group's one input, so one wire feeds the picture and the size of the field) -> a Draw (`paint` = Displacement, Individual mode) -> the Map input of a Displace (Offset mode), with the entry also feeding the Displace's Image input. Published: Amount (`amount`), Edges, Interpolation. Selecting the group and painting in the viewer paints into its Draw member (`brush::draw_node`); the tool, size and flow are the Draw card's.

### Vignette (preset group)

Vignette is not a node kind any more: Add Node → Effects → Vignette (group), or the search, inserts a group built from ordinary nodes: an entry Exposure (neutral), two Generators (radial gradient, Data output, input-sized, frame axes) and two Layer nodes (blend Multiply). The first Generator holds the darkening half, the second the brightening half of the signed Amount, so the control is a mapped published control (see Group: `neg_only` / `pos_only` with a `2^(2 a)` gain per half). Published: Amount, Midpoint, Feather.

| Control | Range | Default | Drives |
| --- | --- | --- | --- |
| Amount | -1 to 1 | 0 | end gain `2^(2 a)` of the ramp: negative values darken (dark Generator), positive brighten (light Generator) |
| Midpoint | 0 to 1 | 0.5 | ramp start `m - 0.25` of the corner distance (both Generators) |
| Feather | 0 to 1 | 0.5 | ramp end `0.5 + f / 2` of the corner distance (radial scale of both Generators) |

Old files: a Vignette node is converted on load to this group at the same id and position, wires and per-image values kept (see the migration note below). Measured difference to the removed node (`rawgraph_fx::vignette`): centre and the outer end of the ramp match; the gain between them is linear between 1 and `2^(2 a)` instead of in stops, and on a non-square frame the ramp is an ellipse following the frame instead of a circle in pixels. Midpoint and Feather match exactly only at the defaults, because each moves one end of the ramp. The old on-picture ring handles are gone with the node kind.

### Grain (preset group)

Grain is not a node kind any more: Add Node → Effects → Grain (group) inserts an entry Exposure (neutral), a Generator (Noise, style Grain, input-sized, Data output) and a Layer (layer 2 = the noise, blend **Grain Merge**, opacity = Amount / 100). Published: Amount (0 to 100, default 25), Size (0.5 to 8 px), Roughness, Colour, Seed.

- **Generator Noise, style Grain** (`noise_style` 1): the field of `rawgraph_fx::grain_noise` (multi-scale noise from the full-resolution pixel position and the seed; the preview averages the full-resolution pixels it covers; size in pixels of the full-resolution file; Roughness mixes in a second octave at half that size; Colour off gives all channels the same noise). The old white noise stays style 0.
- **Layer blend Grain Merge**: `rawgraph_fx::grain_merge`, the pixel rule of the removed node (log-domain, luminance weighted, mean preserving, zero and negative values unchanged), with the layer opacity as the amount. Opacity 0 passes the picture.

Old files: a Grain node is converted to this group on load. Difference to the removed node: the noise field is the same function; the merge reproduces the old pixel rule within 2e-3 of full scale in the unit tests (`grain_noise_is_the_field_grain_uses_and_grain_merge_reproduces_grain`, `grain_group_matches_the_old_grain_node_follows_seed_scale_and_amount`). The group runs on the CPU like the node did.

### Vignette and Grain migration

`catalog_vignette_grain` (migrate.rs, one call in `catalog_step`; also run for current-format files that still contain the kinds): each old Vignette or Grain node becomes the preset group with the same id and position. A wire into input 0 ends at the group's entry node, a wire out of output 0 starts at the exit node, a group that contained the node keeps its ports and its published entries (label kept, now the mapped control). The old values (All and each image's own) are written into the inner nodes through the maps of the controls; an old default stays a default. A bypassed node bypasses the Layer nodes of the group. Wires into exposed control inputs are dropped (the note says so). Note text: `Node {id} "Grain" became a Grain group (looks slightly different: ...)`.

### Pixel Sort (`PixelSort`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Sort by | `metric` | Brightness | Brightness / Saturation / Hue |
| Reverse | `reverse` | Off | Off / On |

## Generators

### Draw (`Draw`)

Paint or erase in the viewer. Size, Hardness and Flow are brush-tool settings; the node stores normalized strokes. Draw starts in Individual mode. **Paint** (`paint`, appended; old files are Mask) chooses the output: *Mask* renders white coverage on opaque black (an optional input supplies dimensions and membership, not background pixels; with no input the canvas is a standalone image at Width x Height); *Colour* renders the strokes' colours with normal over blending as straight-alpha RGBA, a transparent layer at Width x Height, or painted over the input when one is connected; *Displacement* renders the liquify field (R = dx, G = dy, B = 0, A = 1, signed, in units of 10 % of the long edge) at the input size, or at Width x Height without an input.

Strokes (`BrushStroke`) gained two optional fields that older files do not have and that are only written when set: `tool` (Displacement: 0 Push, 1 Twirl CW, 2 Twirl CCW, 3 Bloat, 4 Pucker, 5 Reconstruct; the stroke's `erase` flag resets the field) and `colour` (Colour: linear ACEScg `[r, g, b, opacity]`, straight alpha; missing = opaque white). No graph format bump: an older build loads a file with these fields by ignoring them.

Liquify strokes compose by advection: every dab of a stroke with displacement `v(x)` (Push: the movement of the pointer times the brush falloff; Twirl: a small rotation about the centre; Bloat / Pucker: a radial move) updates the field as `d'(x) = d(x - v(x)) + v(x)` (first-order approximation of composing two warps, exact for a constant `v`); Reconstruct multiplies the field by `1 - 0.2 w`, Erase by `1 - w` (`w` = flow x falloff). The engine keeps the field of the last evaluation, so a new stroke or point only applies its own dabs.

- **Inputs:** Images: Images (optional)
- **Outputs:** Images: Images
- **Structured settings:** `Strokes`

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Width | `width` | 1024 | 1 to 8192 px |
| Height | `height` | 1024 | 1 to 8192 px |
| Paint | `paint` | Mask | Mask / Colour / Displacement |

### Normal Map (`NormalMap`)

Estimates photo surface normals with the MoGe-2 ViT-B model by default (in-process ONNX on the CPU; about 420 MB, downloaded on first use and checked by SHA-256). From height instead interprets linear luminance as height; choose Data output on an upstream Generator for literal height values. Output is RGB-encoded XYZ with +X right, +Y up, +Z toward the viewer.

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Source | `source` | Model | Model / From height |
| Detail | `detail` | Medium | Low / Medium / High (model only) |
| Strength | `strength` | 1 | 0 to 100 (height only) |
| Smoothing | `smoothing` | 0 | 0 to 8 px (height only) |
| Flip Y | `flip_y` | Off | Off / On (height only) |

### Colour Range (`ColourRange`)

Selects pixels by hue, saturation and luminance range and outputs an opaque grayscale map (white = selected, black = not selected, soft edges in between). Wire it into any intensity input: white gives the consumer's full slider value, black its neutral value. Defaults select every pixel.

The selection is evaluated on the **stored RGB values**, with no display transform, so data maps are selected by their encoded channels: a Normal Map stores tangent XYZ as `0.5 + 0.5 * n` in R/G/B, a Depth Map stores depth as grey, and Generator **Data** output stores literal values. Photos are evaluated as their linear working values. Hue is the HSV hue of those RGB values (0 red, 120 green, 240 blue) and wraps at 360 deg: centre 0 with width 20 selects 350 to 10. Saturation is `chroma / max` and luminance is the AP1 luma, both clamped to 0..1 (HDR values above 1 count as 1). Pixels without chroma (greys) have no hue and are selected only when Hue width is 360. Softness extends each range outward (smoothstep falloff; hue by degrees, saturation and luminance by value); 0 is a hard edge. The three tests multiply; Invert returns `1 - map`. Non-finite pixels select as 0 (1 when inverted).

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images
- **Placement:** CPU base (like Normal Map); preview and export use the same CPU evaluation.

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Hue centre | `hue_center` | 0 | 0 to 360 deg |
| Hue width | `hue_width` | 360 | 0 to 360 deg |
| Hue softness | `hue_soft` | 0 | 0 to 180 deg |
| Saturation min | `sat_min` | 0 | 0 to 1 |
| Saturation max | `sat_max` | 1 | 0 to 1 |
| Saturation softness | `sat_soft` | 0 | 0 to 1 |
| Luminance min | `luma_min` | 0 | 0 to 1 |
| Luminance max | `luma_max` | 1 | 0 to 1 |
| Luminance softness | `luma_soft` | 0 | 0 to 1 |
| Invert | `invert` | Off | Off / On |

### AI Mask (`AiMask`)

Outputs an opaque grayscale map (white = selected) of the chosen target, estimated by a downloaded ONNX model on the CPU ([AI masks](ai-masks.md)). Wire it into any intensity input. Pixel amounts are per 2048 px of long edge.

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images
- **Placement:** CPU base; never evaluated by the background preview or gallery thumbnails.

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Target | `target` | Subject | Subject / Background / Sky / Person |
| Quality | `quality` | Medium | Low / Medium / High (hidden for Sky) |
| Refine edges | `refine` | 4 px | 0 to 64 px |
| Invert | `invert` | Off | Off / On |
| Expand / contract | `expand` | 0 px | -100 to 100 px |
| Feather | `feather` | 0 px | 0 to 100 px |

### Depth Map (`DepthMap`)

Outputs opaque grayscale relative depth (black near, white far). Runs the Depth Anything V2 Small model in-process (ONNX on the CPU); the model is downloaded on first use and checked by SHA-256 ([Depth Map](depth-estimate.md)).

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

### Generator (`Generator`)

Controls shows only settings used by the selected type; Radial has independent X/Y scales relative to the shorter frame edge and an angle, so equal scales form a circle. Smoothness is shown only for smooth ramp interpolation. Solid stores its colour in `solid_r`, `solid_g`, and `solid_b` (each -4 to 4), edited together with a colour picker. Gradient angle is edited with a dial that wraps around; colour stops and the Solid colour use the shared colour picker.

Image input is optional: it supplies dimensions and collection membership when connected; otherwise Generator produces a standalone image. Gradient has separate draggable colour and opacity ramps, each with 2–256 stops. Select a stop to edit its position, value or midpoint to the next stop, or to delete it. The structured setting is `GradientRamp`; old scalar ramp values are fallback data. Noise remains a separate mode. Display values are inverse-view transformed with the current session tone map (excluding preview exposure); Data preserves numeric values. Control-input evaluation uses data values. Export evaluation uses the session view tone. Saturated ACES-fit colours outside the invertible gamut are projected and can change hue. Gradient center X / Y place the gradient origin in percent of the frame (50 / 50 is the centre, the old fixed origin, so existing graphs render identically); the viewer handles edit center, angle and scale on the picture.

- **Inputs:** Images: Images (optional)
- **Outputs:** Images: Images
- **Structured settings:** `GradientRamp`

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Width | `width` | 1024 | 1 to 8192 px |
| Height | `height` | 1024 | 1 to 8192 px |
| Type | `type` | Gradient | Gradient / Noise / Pattern / Solid / Chart |
| Chart | `chart` | SMPTE HD bars (RP 219) | SMPTE HD bars (RP 219) / EBU 75 % bars |
| Gradient style | `gradient_style` | Linear | Linear / Radial / Angle / Reflected / Diamond |
| Gradient angle | `gradient_angle` | 0 | -180 to 180 deg |
| Gradient scale (Radial X) | `gradient_scale` | 100 | 1 to 400 % |
| Radial scale Y | `gradient_scale_y` | 100 | 1 to 400 % |
| Gradient center X | `gradient_center_x` | 50 | -100 to 200 % |
| Gradient center Y | `gradient_center_y` | 50 | -100 to 200 % |
| Reverse gradient | `gradient_reverse` | Off | Off / On |
| Start red | `start_r` | 0 | -4 to 4 |
| Start green | `start_g` | 0 | -4 to 4 |
| Start blue | `start_b` | 0 | -4 to 4 |
| End red | `end_r` | 1 | -4 to 4 |
| End green | `end_g` | 1 | -4 to 4 |
| End blue | `end_b` | 1 | -4 to 4 |
| Use middle colour stop | `ramp_middle_color` | Off | Off / On |
| Middle colour position | `ramp_color_position` | 50 | 0 to 100 % |
| Middle red | `ramp_color_r` | 0.5 | -4 to 4 |
| Middle green | `ramp_color_g` | 0.5 | -4 to 4 |
| Middle blue | `ramp_color_b` | 0.5 | -4 to 4 |
| Colour midpoint 1 | `ramp_color_midpoint_1` | 50 | 1 to 99 % |
| Colour midpoint 2 | `ramp_color_midpoint_2` | 50 | 1 to 99 % |
| Start opacity | `ramp_alpha_start` | 100 | 0 to 100 % |
| Use middle opacity stop | `ramp_middle_alpha` | Off | Off / On |
| Middle opacity position | `ramp_alpha_position` | 50 | 0 to 100 % |
| Middle opacity | `ramp_alpha_middle` | 100 | 0 to 100 % |
| End opacity | `ramp_alpha_end` | 100 | 0 to 100 % |
| Opacity midpoint 1 | `ramp_alpha_midpoint_1` | 50 | 1 to 99 % |
| Opacity midpoint 2 | `ramp_alpha_midpoint_2` | 50 | 1 to 99 % |
| Ramp interpolation | `ramp_interpolation` | Linear | Linear / Smooth |
| Ramp smoothness | `ramp_smoothness` | 100 | 0 to 100 % |
| Ramp dither | `ramp_dither` | Off | Off / On |
| Noise seed | `seed` | 0 | 0 to 65535 |
| Noise style | `noise_style` | White | White / Grain (the film-grain field of the Grain group) |
| Noise size | `noise_size` | 1 | 0.5 to 8 px (full-resolution pixels; style Grain) |
| Noise roughness | `noise_roughness` | 50 | 0 to 100 (style Grain) |
| Noise colour | `noise_colour` | Off | Off / On (style Grain) |
| Noise seed (grain) | `noise_seed` | 0 | 0 to 65535 (style Grain) |
| Pattern cell size | `cell_size` | 32 | 1 to 1024 px |
| Invert pattern | `invert` | Off | Off / On |
| Output | `output` | Display | Display / Data |

## Geometry

### Displace (`Displace`)

Moves the pixels of the image by a map: `out(x) = in(x - d(x))`, so a map that points right moves content right. Without a Map connection, or with Amount 0, the input Arc passes through. The map is resampled bilinearly to the image size. CPU only (the GPU tail planner treats it as a base node); frames and pickers behind it are treated like behind Lens Correction (`frames::is_geometry`). The Map input is resolved like a control input (it may be a generated picture, e.g. a Draw without an image input).

- **Inputs:** Images: Image (required), Map (optional)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Mode | `mode` | Offset (RG) | Offset (RG) / Direction (hue). Offset: d = (R, G) x amount (signed, 0 = none). Direction: hue = angle (0 red = right, 60 deg sectors, y down), max channel = strength 0..1, grey = none |
| Amount | `amount` | 100 | 0 to 500 per mille of the long edge (a map value of 1.0) |
| Edges | `edges` | Clamp | Clamp / Mirror / Transparent |
| Interpolation | `interpolation` | Bilinear | Bilinear / Bicubic (Catmull-Rom) |

### Lens Correction (`LensManual`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Mode | `mode` | Manual (new nodes: Profile for non-DNG files) | Manual / Auto (DNG) / Profile (lensfun); indices 0, 1, 2 are stable |
| Distortion | `distortion` | 0 | -0.5 to 0.5 (Manual, Auto) |
| Vignetting | `vignetting` | 0 | 0 to 3 EV at corner (Manual, Auto) |
| Red fringe | `ca_red` | 0 | -5 to 5 ‰ (Manual, Auto) |
| Blue fringe | `ca_blue` | 0 | -5 to 5 ‰ (Manual, Auto) |
| Distortion (on) | `lf_distortion` | on | on / off (Profile) |
| Chromatic aberration (on) | `lf_ca` | on | on / off (Profile) |
| Vignetting (on) | `lf_vignetting` | on | on / off (Profile) |
| Distortion amount | `lf_distortion_amount` | 100 | 0 to 200 % (Profile) |
| Vignetting amount | `lf_vignetting_amount` | 100 | 0 to 200 % (Profile) |

Profile mode looks the lens up in the bundled lensfun database from the file's metadata (see the user guide, Lens Correction) and, like Auto, needs the uncropped frame: place the node before Crop / Rotate.

### Stabilize (`Stabilize`)

Aligns every image of the incoming collection (typically a timelapse; images are taken in capture-time order, project order when times are missing) to a reference image or to a smoothed camera path. One input, one output; each image keeps its identity.

Analysis is an explicit job (Slint app: Controls > Analysis > Analyze / Re-analyze, with progress, Cancel and Continue), not part of the evaluation. Each image is loaded at a fixed analysis size (long edge at most 1024 px, through `ImageProvider::image_at_most`, never at full resolution), reduced to a grey plane (a perceptual `Y / (Y + 0.18)`) and registered against its predecessor by log-polar phase correlation (rotation, scale) and phase correlation (translation) on a 256 px level, refined by a brightness-normalised, robust Gauss-Newton fit of a similarity through the 512 and 1024 px levels. To stop errors adding up along the chain, an image is also registered straight against an anchor image (the first one, then the last image that still matched); the anchor moves on when the match gets weak. The pixels of an image are freed as soon as it is done; grey copies are only kept during the job (and only when points or lines are wanted). Images that cannot be read, differ in shape from the first usable one or cannot be matched are skipped: they take the pose of their predecessor and are named in the notes. A stopped job keeps the images done (`complete == false`) and continues with the next image; the finished result equals that of one uninterrupted run.

The result is node data (`TrackSet.analysis`, a `StabilizeAnalysis`): per image its `ImageId`, the pose (translation, rotation, scale as a similarity in units of the image's long side, so it does not depend on the size an image is evaluated at), the confidence, whether it was registered or skipped, plus notes and a fingerprint of the inputs (the image list, what each image looks like at the node's input, the registration settings, the reference image, points and lines; the provider revision and the preview size are left out). It is stored in the entry of the reference image (Individual mode: the settings of the first image apply to the whole sequence and the analysis, points and lines are those of the reference image). Projects without an analysis load as before.

The evaluation only reads the stored poses (path smoothing, uniform crop, warp). Without an analysis, with a stopped one, or when the inputs changed since (the state is `NotAnalysed`, `Partial` or `OutOfDate`), the image passes through unchanged with the note "Stabilize: analysis needed / out of date" - never an error. Preview, thumbnails and export use the same poses and the same crop factor; the per-image fingerprint depends on the plan parameters and the digest of the stored analysis only, so a long sequence does not cost the cache anything per image. Smoothing and crop settings are not part of the analysis and take effect at once.

Parameters: **Mode** (Fix to reference / Smoothed path: only the shake is removed, the slow camera movement stays), **Smoothing width** in images and **Smoothing filter** (Gaussian with sigma = width / 4 and the path continued past both ends by point mirroring, or Savitzky-Golay quadratic), **Reference image** (First / Middle / Keyframe) and **Keyframe number**, **Rotation** and **Scale** (off = translation only), **Edges** (Uniform crop: the largest crop with the picture's aspect ratio that lies inside every moved image, same size for all images, smaller than the input; the crop never gets smaller than half the width - images that would need more are left out of the crop (outliers, named in the notes) and the node says so when even that is not possible; Mirror edges: same size, borders mirrored; None: same size, transparent borders), **Analysis area** (left / top / right / bottom in %, to leave out e.g. a moving sky), **Use camera roll** (the roll angles from the file's maker notes add start values for the rotation; the registration stays authoritative) and **Automatic points** (number of corner points that are tracked in addition).

Tracking points and guide lines (node data `Tracking`, coordinates normalised to the image, set in `TrackSet::add_point` / `add_line`): points are followed through the sequence by patch matching (normalised cross-correlation search, Lucas-Kanade refinement, re-snap to the reference patch) and give a robust (RANSAC) similarity per image, which replaces the registration's translation and scale. A line has two end points in the reference image and a kind: Horizontal (a horizon, stands level in every output image), Vertical (stands upright) or Free (keeps its reference angle). Lines are found again in every image from the edge profile across the line and a robust line fit; they take priority for the rotation, points for translation and scale. Points and lines below a confidence of 0.5 are left out for that image and reported as a note. A single usable point fixes the position only (rotation and scale stay those of the registration), which the notes say. A Free line keeps its own angle in the reference image as the target (not horizontal). Lines of length 0 and duplicate point or line ids are refused when node data is validated.

Warp: Catmull-Rom interpolation in linear light. Runs on the CPU; a base node of the GPU chain.

### Crop / Rotate (`Transform`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Rotate | `angle` | 0 | -45 to 45 (degrees, clockwise) |
| Orientation | `rotate` | 0° | 0° / 90° / 180° / 270° |
| Flip horizontal | `flip_h` | Off | Off / On |
| Flip vertical | `flip_v` | Off | Off / On |
| Aspect | `aspect` | Free | Free / Original / 1:1 / 1:1.5 (3:2) / 1:1.33 (4:3) / 1:1.78 (16:9) / 1:1.25 (4:5) |
| Aspect swapped | `aspect_swap` | Off | Off / On (portrait / landscape of the aspect) |
| Crop left | `left` | 0 | 0 to 1 |
| Crop top | `top` | 0 | 0 to 1 |
| Crop right | `right` | 1 | 0 to 1 |
| Crop bottom | `bottom` | 1 | 0 to 1 |
| Show the whole picture | `show_all` | Off | Off / On (set only on the viewer's copy while the node is selected) |

`aspect` and `aspect_swap` only lock the crop tool's ratio; they do not change the picture. With
`show_all` on, the node outputs the whole flipped, turned and rotated picture on its bounding box
(empty corners) and ignores the crop; the crop edges are fractions of the inscribed rectangle the
normal output keeps.

## Input/Output

### Source (`Source`)

Choose a source folder; a new Source is empty until it is bound. Include subfolders is optional.

- **Inputs:** None
- **Outputs:** Images: Images
- **Structured settings:** `Folder`

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Include subfolders | `subfolders` | On | Off / On |
| Order | `order` | File name | File name / Capture time |

Capture time sorts timed images first, then untimed images, with image ID breaking ties. Timelapse always applies this ordering to its input, regardless of Source order.

### Live Capture (`LiveCapture`)

Inputless Images source for one explicitly chosen local webcam or monitor (Windows only; other systems report that capture is unsupported). In Controls pick Webcam or Monitor, press **Find devices**, choose a device, then **Start**; **Stop** releases the device. Nothing starts automatically, and nothing is saved, recorded or sent: frames, device and region exist in memory for the open session only and are cleared on Stop, project switch and node removal. The node has one stable image identity; each new frame replaces its pixels and bumps its revision, so the ordinary viewer and graph show the newest frame (30 frames/s and more when the machine keeps up; the scopes follow every shown frame at a coarse pixel step and are read exactly once the stream stops). While running, the Controls show the measured rates (capture, view, scopes). The capture device is read on its own thread, so processing a frame never delays the next grab; a webcam opens at its fastest mode of at least 30 fps up to 1080p. On the GPU, each new frame is written into the same texture instead of allocating a new one. The graph is not rendered speculatively while a stream runs. Bypass mutes the node (no image output) and pauses the stream's reads.

For a Monitor, drag a rectangle over the fitted full-screen preview to crop; the region is stored as fractions of the screen (clamped to it, so it is resolution independent). **Clear crop** returns to the whole screen. The preview is never cropped, so the region can be redrawn. Known limits: GDI cannot see protected or some exclusive-fullscreen content (black); OS camera privacy settings may deny access; the preview region UI exists only in the Controls panel (no on-viewer drag handles yet).

- **Inputs:** None
- **Outputs:** Images: Images
- **Structured settings:** None (device and region are session-only)

### Virtual Webcam (`VirtualWebcam`)

Sink that publishes its input live as the Windows camera "RawGraph", which Teams, Zoom, OBS and browsers can select (Windows 11 only; other systems report that it is not implemented). Controls show **Start / Stop**, **Install / Update / Uninstall camera driver** (one administrator confirmation; the driver is copied to `%ProgramFiles%\RawGraph\VirtualCamera\` and registered there) and the status (stopped, waiting for an app, streaming size and rate, error). Nothing is published until Start; the camera and its state are session-only (never saved) and end on Stop, project switch, node removal and app exit. Frames are only rendered while a client app streams, in the size and rate it asked for (up to 1920 x 1080), from the node's input with the viewer's display transform (SDR sRGB, ACES). If the graph cannot keep up the camera repeats the last frame. One camera exists per session: a second Virtual Webcam node cannot start while another runs. Bypass pauses new frames. Saved graphs contain the kind `VirtualWebcam`, which older builds cannot open. See [Virtual Webcam](virtual-webcam.md).

- **Inputs:** Images: Images (required)
- **Outputs:** None
- **Structured settings:** None (Start/Stop is runtime state)

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Fit | `fit` | Fit (bars) | Fit (bars) / Fill (crop) |
| Mirror | `mirror` | Off | Off / On |

### Output (`Output`)

Legacy compatibility only: hidden from the add-node UI and no longer part of new graphs.

- **Inputs:** Images: Images (required)
- **Outputs:** None

### Metadata (`Metadata`)

Category Input/Output. One image input, one image output; the pixels pass through unchanged. The node holds the metadata edits that the Export node downstream writes. Structured data: `MetaEdits` (per image in Individual mode, like other structured data): a list of field edits and a *Strip all* flag. A field is a group (`EXIF`, `IPTC`, `XMP`, `Custom`) and a name, as the Metadata panel names them. A field without an entry passes the original through (a new node copies everything, GPS and serial numbers included); an entry is *Exclude* (left out) or *Set* (the text is written instead of the original, or added; `{Model}`, `{DateTimeOriginal}` and `{filename}` tokens are replaced). *Strip all* drops every original field that has no *Set*. Limits: 2000 edited fields, 4096 characters per value, no NUL. The fields come from the source file of the selected image (`rawgraph_io::read_all_metadata`).

An Export applies the edits of every Metadata node upstream of it, nearest to the Export last; bypassed Metadata nodes are skipped. With no Metadata node upstream the Export writes what its defaults always wrote (camera, exposure, date, author, software and keywords of the source; no GPS).

**What the writer can write.** Make, Model, LensModel, ISO (`PhotographicSensitivity`, `ISOSpeedRatings`, `ISO`), ExposureTime, FNumber, FocalLength, DateTimeOriginal, Artist, Copyright, Software, ImageDescription, GPSLatitude / GPSLongitude (with their references) and GPSAltitude, and the keywords (IPTC `Keywords`, XMP `dc:subject`). Text for a numeric field is parsed (`1/500`, `f/4`, `35 mm`, `2024:05:01 10:00:00`, `10.5 S`); a text that does not parse is left out and reported in the export report. Every other EXIF, IPTC or XMP field, and every `Custom` field, is not written: excluding it is therefore already the case, and a *Set* on it is ignored and reported. Writing arbitrary tags is not implemented.

**Migration.** Graph format 8 (sub-graph 7) moved the metadata settings out of the Export node: a former Export with any non-default choice (an include switch changed, or artist, copyright or description set) gets a Metadata node directly in front of it with the equivalent edits (a switched-off group excludes its fields; every switch off is *Strip all*; texts become *Set*; artist and copyright only if Author was on). Exports with default settings get no node. The parameters `meta_camera` ... `meta_keywords` stay in the Export parameter list only for loading old files and no longer have an effect once a Metadata node is upstream.

### Export (`Export`)

Structured fields: output folder, filename template (`{name}`, `{index}`, `{id}`, and with a loaded caption sheet `{sheet_name}`, `{caption}`, `{no:03}`; an image without a sheet row fails on its own). Controls order: Format, Bit depth (only the current format's, none for JPEG / WebP / HEIC / XMP), Raw values (PNG, TIFF, EXR), Quality, WebP lossless, Size, the size rows, Allow enlarging, Colour space, Embed colour profile, If the file exists. Each format keeps its own Bit depth choice. Raw values writes the stored values without display transform, colour conversion, profile or metadata. Metadata is not an Export setting: a Metadata Edit node in front of the Export decides what is written. Viewing the node shows what the codec does to the picture, without writing a file: JPEG, PNG/TIFF 8-bit, WebP and HEIC (system decoder) are encoded and decoded again; PNG/TIFF 16-bit, TIFF 32-bit float, Raw values and EXR are lossless and shown unchanged with a note; AVIF has no decoder in this build and says so. XMP is metadata-only. HEIC is written through the operating system's encoder (Windows with the HEVC Video Extensions; elsewhere unavailable) and is greyed out with the reason when missing. WebP embeds the ICC profile of the output space. Graph format 11 / sub-graph 10 converted the old 11-entry format list (`PNG 16-bit`, `TIFF 16-bit`, `PNG 16-bit data map`, ...) and removed the `meta_*` switches (see `migrate/export_formats.rs`, `migrate/export_meta.rs`).

- **Inputs:** Images: Images (required)
- **Outputs:** None
- **Structured settings:** `Export`

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Format | `format` | JPEG | JPEG / PNG / TIFF / EXR / AVIF / WebP / HEIC / Adobe XMP sidecar |
| Bit depth (PNG) | `png_depth` | 8-bit | 8-bit / 16-bit |
| Bit depth (TIFF) | `tiff_depth` | 8-bit | 8-bit / 16-bit / 32-bit float |
| Bit depth (AVIF) | `avif_depth` | 8-bit | 8-bit / 10-bit |
| Bit depth (EXR) | `exr_depth` | 32-bit float | 16-bit half float / 32-bit float |
| Raw values (no colour conversion) | `raw_values` | Off | Off / On (PNG, TIFF, EXR) |
| Quality | `quality` | 92 | 1 to 100 (JPEG, AVIF, HEIC, lossy WebP) |
| WebP lossless | `webp_lossless` | Off | Off / On |
| Size | `size` | Original | Original / Long edge / Percent / Short edge / Width / Height / Fit inside / Megapixels (the first three keep their stored index) |
| Long edge | `long_edge` | 2048 | 16 to 65535 px (log scale); used by Long edge |
| Percent | `percent` | 100 | 1 to 1000 % (log scale); used by Percent |
| Short edge | `short_edge` | 2048 | 16 to 65535 px (log scale); used by Short edge |
| Width | `width` | 3000 | 16 to 65535 px (log scale); used by Width |
| Height | `height` | 2000 | 16 to 65535 px (log scale); used by Height |
| Max width | `fit_width` | 3840 | 16 to 65535 px (log scale); Fit inside box |
| Max height | `fit_height` | 2160 | 16 to 65535 px (log scale); Fit inside box |
| Megapixels | `megapixels` | 12 | 0.01 to 500 MP (log scale); used by Megapixels |
| Allow enlarging | `enlarge` | Off | Off / On |
| Colour space | `color_space` | sRGB | sRGB / Display P3 / Adobe RGB (1998) / Rec. 2020 |
| Embed colour profile | `profile` | On | Off / On |
| If the file exists | `collision` | Skip | Skip / Overwrite / Rename |

Size rules keep the aspect ratio. Long edge, Short edge, Width and Height make that edge exactly the given size; Fit inside is the largest size within the Max width x Max height box; Megapixels scales so width x height is about the given millions of pixels; Percent scales both edges. With Allow enlarging off, no rule makes the picture larger than the rendered image (a larger target keeps the original size); on, the picture is enlarged with bilinear interpolation. The written image never exceeds 500 megapixels: a larger target is reduced proportionally and the item reports a warning. The live Export preview applies the same rule to the viewer picture, never beyond 16 megapixels; a larger target is shown at the viewer size with the note "Preview shown at screen size; the export is W x H".

**Keywords in exports.** The keywords of an image are written into rendered files as an XMP packet (a Metadata Edit node in front of the Export can exclude them): `dc:subject` (flat: the last level of every keyword) and `lr:hierarchicalSubject` (`Parent|Child` paths of the keywords that have levels), the same fields Lightroom writes. Where: JPEG (APP1 `http://ns.adobe.com/xap/1.0/`, after the Exif segment, shortened to fit 65,000 bytes when a list is huge), PNG (uncompressed `iTXt` chunk `XML:com.adobe.xmp` before the pixel data), TIFF 8 and 16 bit (tag 700), WebP lossy and lossless (`XMP ` chunk and the XMP flag of the `VP8X` header). **Not written:** AVIF (the container writer has no XMP item), EXR, Raw values; HEIC is not implemented. An image without keywords gets no packet. File names: the template token `{keywords}` is the last level of every keyword joined with `-`, with characters that are not allowed in file names replaced by `_`, at most 80 characters (`untagged` for an image without keywords or when the text leaves no usable name, e.g. only dots or a reserved device name such as `CON`). A JPEG XMP segment is limited to about 65,000 bytes: keywords that do not fit are dropped from the end of the sorted list and reported as "N keywords not embedded (JPEG XMP limit)". HEIC exports carry no keywords yet.

## Tone

### Exposure (`Exposure`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images
- **Add Input:** Exposure (`ev`)

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Exposure | `ev` | 0 | -6 to 6 stops |
| Mode | `ev_mode` | Edit | Edit / Capture correction |

Both modes apply the same gain. Capture correction also contributes to the displayed absolute EV100 and shows capture metadata. Older Capture EV nodes migrate to this mode.

### Contrast (`Contrast`)

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images
- **Add Input:** Amount (`amount`)

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Amount | `amount` | 0 | -1 to 1 |
| Pivot | `pivot` | 0.18 | 0.02 to 1 scene linear (log scale) |

### Curves (`PointCurve`)

Points offers interactive control points per channel (including legacy single curves); Parametric bends a fixed curve using four tonal ranges.

- **Inputs:** Images: Images (required)
- **Outputs:** Images: Images
- **Add Input:** Shadows, Darks, Lights, Highlights (Parametric)
- **Structured settings:** `Curve`, `CurveSet`

| Setting | Key | Default | Range or choices |
| --- | --- | --- | --- |
| Channel | `channel` | Luminance | Luminance / Red / Green / Blue / Sat vs Sat / Hue vs Hue / Hue vs Sat |
| Mode | `curve_mode` | Points | Points / Parametric |
| Shadows | `shadows` | 0 | -1 to 1 |
| Darks | `darks` | 0 | -1 to 1 |
| Lights | `lights` | 0 | -1 to 1 |
| Highlights | `highlights` | 0 | -1 to 1 |
