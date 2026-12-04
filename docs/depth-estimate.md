# Depth Map (bundled, CPU)

## Normal Map model

Normal Map's default Model source uses the separately downloaded [MoGe-2 ViT-B Normal ONNX](https://huggingface.co/Ruicheng/moge-2-vitb-normal-onnx) (MIT), pinned revision `2d247a122ada42ce700fe59273cd62e076da1f32`, `model.onnx`, 419,411,850 bytes, SHA-256 `bbf14e07a30f11e69d36ab861590123f5598ababcbc8946a063eb4a966f35a21`. It shares the download, verification, status, cancellation and single-session cache described below; switching models releases the other session. A failed download is an evaluation error with a manual download hint. The normal model is not fetched until needed.

Low, Medium and High use 1200, 2500 and 3600 tokens respectively. Images are converted from ACEScg to clipped sRGB, resized around the token budget to multiples of 14 and passed as NCHW RGB 0..1. The upstream [ONNX documentation](https://github.com/microsoft/MoGe/blob/main/docs/onnx.md) specifies `image` and scalar `num_tokens` inputs; its model code outputs `normal` as NHWC and `mask` as NHW. Raw camera-space normals are converted to +X right, +Y up, +Z toward viewer and encoded `0.5 + 0.5*n`; vectors are bilinearly resized and renormalised. Mask values at or below 0.5 yield flat normals. Inference is CPU-only, off the UI thread, and cancellable. This is an estimate, not measured geometry; clipped HDR and occlusions limit accuracy.

The ignored test `normal_model::real_normal_model_on_raw` requires `RAWGRAPH_MODEL_DIR` and `RAWGRAPH_NORMAL_RAW` and can download the model if absent; run only on a suitable machine.

Depth Map takes an Images input and produces an opaque grayscale Images output (linear RGB, black near and white far), not metric distance. The model runs **inside RawGraph** through ONNX Runtime. There is no Python, no worker process and nothing to configure.

## First use and the model download

The model file is not part of the installer. The first time a Depth Map is evaluated, RawGraph downloads it once (about 99 MB) into `<data directory>\models` (`%LOCALAPPDATA%\rawgraph\models` by default, or below `--data-dir`), checks size and SHA-256, and only then uses it. The status bar shows `Downloading model Depth Anything V2 Small: 12.3 / 94.5 MB (13%)`, then `Verifying` and `Loading`. Nothing is fetched before a Depth Map is evaluated and nothing is fetched silently. Later runs hash the file on disk and load it without network access.

- A blocked, offline or interrupted download makes the Depth Map evaluation fail with a message that names the URL, the target file, the expected SHA-256 and the manual alternative (download the file yourself and save it under that exact name). The error also stays in the status bar. The next evaluation tries again.
- A file with the wrong size or hash (damaged, truncated, replaced) is never loaded. A bad download is deleted; the next evaluation fetches it again.
- Cancelling the evaluation stops the download or the inference and leaves no partial file.
- `RAWGRAPH_MODEL_DIR` overrides the folder (tests, shared model folder).

## Runtime

- One ONNX Runtime session is created on the first evaluation and reused for every later one. Requests are serialised, because ONNX Runtime already uses all cores for one run. The session is released when RawGraph exits.
- Download, load and inference run on the evaluation thread, never on the UI thread. Cancelling (the engine's `CancelToken`) terminates the running inference through ONNX Runtime's run options (polled every 10 ms) instead of waiting for the end of the run.
- CPU only. Inference time depends on the model input (long side about 518), the pre- and post-processing on the photo's pixel count.
- The graph cache key contains the model's hash.

## Build and shipping

RawGraph depends on [`ort`](https://crates.io/crates/ort) `=2.0.0-rc.15` (MIT OR Apache-2.0; ONNX Runtime 1.31 is MIT) with `download-binaries`. Its build script downloads a prebuilt, statically linked ONNX Runtime for the target from `cdn.pyke.io`, checks it against the hash table inside the crate, and caches it in the user cache directory. So `cargo run` on Windows x64 MSVC needs no manual DLL install, but the **first build needs internet access** to `cdn.pyke.io`. For offline builds or your own ONNX Runtime see the `ort` linking documentation (`ORT_LIB_PATH`, `ORT_SKIP_DOWNLOAD`). The model download uses rustls, not OpenSSL or the system TLS stack. RawGraph uses the CPU execution provider only.

Cargo feature `depth-model` (default on) gates `ort`, the model download (`ureq`/rustls) and the SHA-256 check. Without it (`--no-default-features` on `rawgraph-app`, `rawgraph-slint` or `rawgraph-batch`) the nodes stay in the graph, but evaluating them returns "Depth model not available in this build". Cross build: `cargo build --target x86_64-pc-windows-gnullvm -p rawgraph-slint --no-default-features`.

## Model provenance

The published [onnx-community/depth-anything-v2-small](https://huggingface.co/onnx-community/depth-anything-v2-small) model is Apache-2.0; the [original project](https://github.com/DepthAnything/Depth-Anything-V2#license) confirms Small is Apache-2.0 (larger variants differ). Pinned revision `4472b7362082ad9968fee890ca0f1e5aca36b93d`, file `onnx/model.onnx`, 99,060,839 bytes, SHA-256 `afb6a5c28f3b6bf1618c6e43f02073ef9dfdc70e937502d51603e57b0a1df10c`. The pin is `DEPTH_ANYTHING_V2_SMALL` in `crates/rawgraph-engine/src/onnx.rs`.

Another model (for example normals) is another `ModelSpec` (URL, size, SHA-256, file name) plus its own pre- and post-processing next to `depth.rs`. Download, verification, status, session reuse and cancellation are shared in `onnx.rs`. One session is kept; evaluating a different model replaces it.

## Processing

The upstream pinned [preprocessor config](https://huggingface.co/onnx-community/depth-anything-v2-small/blob/4472b7362082ad9968fee890ca0f1e5aca36b93d/preprocessor_config.json) specifies bicubic, aspect-preserving 518 resize, multiple of 14, 1/255 rescaling and ImageNet mean/std. In order:

1. Linear ACEScg to linear sRGB, clipped to 0..1, sRGB-encoded. This is an approximate SDR display rendering, not a calibrated colour-managed view transform; extreme HDR and out-of-gamut values lose detail.
2. Separable bicubic resize (a = -0.5, widened when shrinking): the side closest to 518 becomes 518, both sides are rounded to a multiple of 14.
3. ImageNet mean/std, NCHW float32.
4. Inference. The model outputs relative inverse depth (larger = closer).
5. The float output is resized bicubically to the frame, min-max normalised independently per image (values are not comparable between images) and inverted: black near, white far. A completely flat output becomes uniformly white.

Unlike the Pillow reference, resizing is done in float without rounding to 8 bit first, so results differ in the last digits. Non-finite pixels are rejected. Memory: about 3 extra float planes at full size plus the model input.

## Tests

Unit tests cover preprocessing, the resampler, postprocessing, download verification against a local HTTP server (good file, wrong hash, wrong size, unreachable server, cancelled) and the status text. The real-model test is `#[ignore]`:

```sh
RAWGRAPH_MODEL_DIR=/path/to/models RAWGRAPH_DEPTH_RAW=/path/to/photo.ARW \
  cargo test -p rawgraph-engine --test depth_model -- --ignored --nocapture
```

It downloads the model into `RAWGRAPH_MODEL_DIR` if missing, decodes the RAW (`RAWGRAPH_DEPTH_MAX_DIM` long edge, default 2048, `0` = full resolution), estimates twice (session load, then reuse), checks range and repeatability, and checks that cancelling during inference returns early.
