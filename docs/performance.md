# Performance and benchmarks

RawGraph should feel snappy on the first view of a RAW, not just after it is cached. A wait of over two seconds for the first visible frame from an unedited Source is unacceptable. Treat responsiveness as a requirement for new features, and prioritize measured performance improvements when no feature requests are queued.

When you select a photo, the viewer replaces the old picture with a cached proxy or
filmstrip thumbnail if one is ready. Otherwise it shows **Rendering…** and tries the
on-disk thumbnail cache and the camera's embedded preview on a background worker.
**Preview** means the displayed picture is provisional; the graph render replaces it
and clears the badge. Edits to the current photo retain the last frame and show the
badge only after 150 ms. Scopes wait for the graph result; Clean Feed can show the preview.

Gallery edits use a separate, lower-priority worker and 512-pixel linear image
bases, not the viewer's large proxies. Visible rows are scheduled first, nearby
rows next. Slider drags schedule at most ten updates per second, with a final pass
on release. This is a scheduling cap, not a frame-rate guarantee. The gallery
worker uses half the CPU cores (2 to 8) at below-normal priority. Run the synthetic
CPU and available GPU benchmark with:

```text
cargo test -p rawgraph-app gallery_benchmark -- --ignored --nocapture
```

**Selection to first visible frame** is measured with the application itself (release build;
it opens the folder like a user, selects the images one after another and exits):

```text
rawgraph-app --bench-first-frame <folder> --preview-size 2560 --data-dir <fresh folder> ^
             [--runs N] [--uncached] [--bench-out first-frame.csv]
```

Per image it records the time from the selection request until (a) the first picture of any
kind is on screen (source in the CSV: edited thumbnail, proxy cache, thumbnail, thumbnail cache, embedded preview or final frame) and (b) the
final graph render is on screen. A picture is noticed when a frame put it into a texture and stamped at the start of the next frame (after the previous one was presented), so times are accurate to about one frame interval; the CSV also has the worker-side `eval_ms` and `display_ms` of the final frame. It prints a table with median and p95
(per camera format when the folder mixes formats) for the *uncached* and the *cached* views
separately, plus file size, proxy size and the GPU/CPU path, and writes one CSV row per
selection to `--bench-out` and a `<name>-summary.csv` next to it. `--runs N` repeats the
passes over the folder; `--uncached` skips the cached passes (default: an uncached pass, an
unmeasured warm-up pass, then a cached pass per run). Without `--data-dir` a temporary data
folder is used and removed afterwards.

- **Uncached** means RawGraph's own caches for the selected image are emptied before every
  selection, after waiting until no decode or thumbnail job is running: decoded proxies
  (a decode already running cannot refill them), the render worker's evaluator cache and GPU
  base images, the image's thumbnail in memory and on disk, and its edited gallery picture.
  Neighbours are not prefetched during uncached passes. The rest of the gallery keeps its
  thumbnails and the background thumbnail and gallery workers run as in normal use. All
  cache files live below `--data-dir`, which must be a fresh folder (not inside the photo
  folder, no existing recovery or recipe data); `--bench-out` must not be inside the photo folder.
- **The operating system's file cache cannot be flushed** by the benchmark. Only the first
  uncached pass over a folder (labelled "uncached (first pass)") can be cold for the files, and only
  if nothing read them before (the folder scan already reads the start of every file); with
  `--runs 2` or more the repeats ("uncached (repeat)") find the files in the OS cache. For a
  NAS, read the cold figure from the first pass, after a reboot or after not having touched
  the folder.
- The folder is only read. The run snapshots files and directories (size, modification time)
  before the scan and after the run and reports "unchanged". Exit codes: 2 invalid setup,
  empty or unreadable folder, or the folder not shown within 3 minutes; 3 folder changed;
  4 some selections failed (render error, no frame in 2 minutes; marked `failed` in the CSV);
  5 a CSV could not be written.
- Close other GPU-heavy programs first: with the GPU saturated by another job the window
  needs minutes to start and every number is inflated. Check free video memory
  (`nvidia-smi --query-gpu=memory.used,memory.total --format=csv,noheader`) before a run.
- NAS result (28.11.2026, release build, `--bench-first-frame`, 33 DNG of 31 MB, preview 2560, two rounds): first picture (thumbnail or embedded preview) median 43 ms (p95 59 ms) uncached, 10 ms cached; finished render 0.66 s (p95 0.71 s) uncached, 0.57 s cached. Final frames ran on the CPU because another job held 6.3 of 8 GB of video memory. This was measured after the scan; representative Windows SSD and active-scan results still need to be measured.
- First scan on the NAS: about 35 ms per file, roughly two minutes for 3,700 images (before staged scanning).

Source scans run in stages so a large folder is usable at once:

1. **Count**: the directory listing alone (no image file is opened). The Source
   node and status bar show a running count while subfolders are listed.
2. **List**: every image appears in the gallery with a placeholder thumbnail, in
   natural name order, sortable by name or modified date. Unchanged files keep
   their hash, thumbnail and metadata without any file access.
3. **Thumbnails**: new or changed files are hashed (64 KiB head and tail),
   on-screen gallery items first; thumbnails load as hashes arrive.
4. **Metadata**: full capture details are read last, one file at a time, and pause
   while visible thumbnails are still loading.

The viewer does not wait for the gallery’s collection calculation during a scan.
Hashing and metadata workers finish any file read already in progress, then wait
until the current viewer render finishes before starting another.

On a synthetic folder of 10,000 tiny PNGs in 100 subfolders (Linux, NFS share,
warm cache) the count arrives after about 55 ms and the full list after about
100 ms. The previous scanner added images one at a time, each only after its hash
and metadata were read; the full list took about 950 ms here with 8 workers and
far longer for RAWs over SMB. A cold NFS cache made the first listing much slower
(0.3–9.6 s for the same folder), so cold numbers vary with the server.
Each later file stage costs one network open per file. Listing speed still
depends on the NAS and the number of subfolders; Windows SMB numbers are
unmeasured. Reproduce with:

```text
cargo run --release -p rawgraph-project --example scan_stages -- <folder-of-pngs> [staged|legacy|rescan]
```

Measure RAW decode stages and embedded preview extraction on your own files:

```text
cargo run --release -p rawgraph-io --example first_draw -- <RAW-folder>
```

The example times the 2560-pixel proxy and embedded preview separately; it does not
flush OS caches or measure click-to-display. Baseline gain is timed with the matrix
because it is applied in the same pixel loop. To run the generated DNG fixture:

```text
cargo test -p rawgraph-io --test synthetic_raw synthetic_first_draw -- --ignored --nocapture
```

- [ ] Benchmark selection-to-first-visible-frame on Windows with representative RAWs on both local SSD and NAS. Record median and p95 separately for uncached and cached views, along with camera format, preview size, and hardware. Use the baseline to set explicit regression budgets.
- [ ] Profile the uncached path first: file I/O, decompression, proxy generation, display conversion, and upload. Remove redundant pixel passes, publish a useful preview before scopes or other secondary work, and make prefetch yield to the selected image.
- [ ] Compare before/after timings for changes to preview hot paths. Preserve colour accuracy and full-resolution export fidelity; don't use fast cache hits to hide slow first draws.
