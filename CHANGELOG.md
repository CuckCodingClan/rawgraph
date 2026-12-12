# Changelog

- 2026-12-12 — Sharpen (#135): Lightroom's controls and defaults (Amount 40 of 0-150, Radius 1.0 of 0.5-3.0 px, Detail 25, Masking 0), luminance-only unsharp mask in linear light with halo damping and an edge mask; the radius is in full-size pixels and scales with the preview. Graph format 9 / sub-graph format 8 convert saved Sharpen nodes (old defaults stay off).

- 2026-12-07 — Stabilize node (Geometry, TL-2): aligns every image of a sequence to a reference or a smoothed path (phase correlation + Gauss-Newton similarity registration, drift-free anchors), tracking points / guide lines as node data, uniform crop (not below half the width); the analysis is an explicit background job (progress, Cancel, Continue) at 1024 px that stores its poses in the node, so evaluation, preview and export only read them and a 300-image sequence costs the cache nothing per image; camera roll / pitch read from Canon, Panasonic, OM System / Olympus, Fujifilm (embedded JPEG) maker notes and DJI XMP, read once more for projects saved before (`angles_read`).
- 2026-12-06 — Grain node (Effects): deterministic, resolution-independent film grain (amount, size, roughness, colour, seed); CPU only.
- 2026-12-03 — Colour Range node (Generators): hue / saturation / luminance ranges with softness and invert, outputs a 0..1 intensity map evaluated on stored values.
- 2026-11-28 — Release 2611.3: mask migration (graph formats 1-4 -> 6), GPU Develop local tone / Filter / Sharpen, export preview for more codecs, WebP with ICC, HEIC export (Windows encoder), Depth Map worker process, project-file safety fixes, LUT node, node groups and macros, HDR Merge, Panorama and HDR panorama, keywords, caption-sheet naming and batch rename, multi-monitor workspaces, gallery remembers the last photo per node.
- 2026-11-28 — Caption sheets and batch rename (Library > Rename files, `{sheet_name}` / `{caption}` / `{no}` export tokens).

- 2026-11-28 — Keywords: project format 3 (`keywords` table, migration from 2), keyword panel and filter, Keyword measure of Metadata Filter / Split by Metadata, XMP keyword import and sidecar export, keywords in exported JPEG / PNG / TIFF / WebP, `{keywords}` file name token.
- 2026-11-28 — Project defects: save during a folder scan, in-place incremental project saves (rollback journal, atomic conflict check), XMP import on a dedicated 8-thread pool, undo history shares unchanged nodes (`Graph` nodes are `Arc`, copy on write).
- 2026-11-15 — Wave 8: nodes in the [node reference](docs/node_structure.md) (Source folders, Merge rule, Layer, Develop tone, Curves set, Lens Correction auto, Export node), colourised scopes, output colour spaces, AVIF, project format 2 with history and conflict check; new requirements (platforms, project storage and collaboration).
- 2026-11-15 — Wave 7: Lift/Gamma/Gain, Clarity/Texture, more GPU operations, brush behind crop, curve histogram, packaging script.
- 2026-11-15 — Wave 6: GPU preview path in the application with CPU fallback.
- 2026-11-15 — Waves 4 and 5: Develop stage, effects crate, masks, split node, curve, brush, crop, 16-bit export, GPU prototype (see [crate layout](docs/roadmap.md#structure)).
- 2026-11-13 — First working prototype: eight workspace crates, real RAW files in the application (see [crate layout](docs/roadmap.md#structure)).
- 2026-11-13 — Added persistent per-image Individual-node settings and RAW/JPEG parity of controls, including absolute/relative white-balance requirements.
