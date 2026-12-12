# AI Mask (subject, background, sky, person)

The **AI Mask** node (Generators) turns a photo into an opaque grayscale map, white where the chosen thing is. It plugs into any intensity input like Colour Range or Depth Map: wire it into an effect's control input and white applies the full slider value, black leaves the pixel neutral. The models run **inside RawGraph** through ONNX Runtime on the CPU, off the UI thread, and can be cancelled. Download, verification, status bar progress, session reuse and cancellation are the shared machinery described in [depth-estimate.md](depth-estimate.md).

## Settings

| Setting | Key | Default | Meaning |
| --- | --- | --- | --- |
| Target | `target` | Subject | Subject, Background, Sky, Person |
| Quality | `quality` | Medium | Low / Medium / High: size of the model input (not used by Sky, which has one fixed size; the control is hidden then) |
| Refine edges | `refine` | 4 px | Guided filter radius against the image luma; 0 = off |
| Invert | `invert` | Off | `1 - mask` |
| Expand / contract | `expand` | 0 px | Positive grows the selection, negative shrinks it (square window) |
| Feather | `feather` | 0 px | Softens the edge (three box passes, close to a Gaussian) |

Pixel amounts are per 2048 px of long edge and scale with the image, so a reduced preview and the full export give the same look.

Order of the tail, shared by all targets: bilinear resize of the model mask to the image, guided-filter refinement, invert (Background = `1 - Subject`, XOR with Invert), expand / contract, feather.

## Models

Each model is downloaded on first use (not part of the installer) into `<data directory>\models`, size and SHA-256 are checked before it is loaded, and a bad download is deleted. One session is kept; switching Target to another model replaces it. Subject and Background share a model. The cache key of the node contains the model's SHA-256 and all settings.

| Target | Model | Licence | Size | Pinned file |
| --- | --- | --- | --- | --- |
| Subject, Background | [BiRefNet lite](https://huggingface.co/onnx-community/BiRefNet_lite-ONNX) (ONNX export by onnx-community) | [MIT](https://github.com/ZhengPeng7/BiRefNet/blob/main/LICENSE) (card: `license: mit`) | 224,005,088 bytes (214 MB) | rev `de15b22ba131738a16dff04aab8bdf8dc32e3ac1`, `onnx/model.onnx`, SHA-256 `5600024376f572a557870a5eb0afb1e5961636bef4e1e22132025467d0f03333` |
| Person | [MODNet](https://huggingface.co/Xenova/modnet) portrait matting (ONNX export by Xenova) | [Apache-2.0](https://github.com/ZHKKKe/MODNet/blob/master/LICENSE) (card: `license: apache-2.0`) | 25,888,640 bytes (25 MB) | rev `fa2fa546052fba4c08921230a26cc69a333fca12`, `onnx/model.onnx`, SHA-256 `07c308cf0fc7e6e8b2065a12ed7fc07e1de8febb7dc7839d7b7f15dd66584df9` |
| Sky | [EoMT-S COCO panoptic 640](https://huggingface.co/jessolmstead/greycard-sky) (ONNX export of [tue-mps/coco_panoptic_eomt_small_640_2x](https://huggingface.co/tue-mps/coco_panoptic_eomt_small_640_2x)) | [MIT](https://github.com/tue-mps/eomt/blob/master/LICENSE) (copyright Mobile Perception Systems Lab, TU/e; the DINOv2 ViT-S backbone is Apache-2.0); the export repo [carries the same MIT notice](https://huggingface.co/jessolmstead/greycard-sky/blob/c30732066a8e738b971a458906af01ca02174728/LICENSE) | 96,025,182 bytes (92 MB) | rev `c30732066a8e738b971a458906af01ca02174728`, `eomt-s-coco-640.onnx`, SHA-256 `805ed0fb363784811a7f3979335c2c64a7d40f91ae943326f79a56ff477f372d` |

Size and SHA-256 come from the Hugging Face file listing (`https://huggingface.co/api/models/<repo>/tree/<rev>?recursive=1`, field `lfs.oid` and `lfs.size`), not from a download made while writing this code. The first real download verifies them; a mismatch is reported with the manual alternative. The pins are `BIREFNET_LITE`, `MODNET` and `EOMT_S_COCO_640` in `crates/rawgraph-engine/src/ai_mask/`.

Rejected: NVIDIA SegFormer ADE20K weights (non-commercial licence), RMBG-1.4 (non-commercial), and an ONNX export whose licence could not be confirmed from the weights' origin. The Sky export is hosted by a third party (the weights are untouched); if that repo disappears, the pin stops downloading and the node reports the manual download hint, so mirror it before shipping a release.

## Processing per model

- **Subject** (BiRefNet lite): whole frame squashed to a square of 512 / 768 / 1024 px (Low / Medium / High), ImageNet mean/std (upstream preprocessor config of the pinned revision), logits through a sigmoid. If the export rejects a non-native size, one retry at 1024.
- **Person** (MODNet): aspect preserved, shortest side 384 / 512 / 768 px, both sides a multiple of 32, RGB mapped to -1..1; the output is the alpha matte.
- **Sky** (EoMT-S): picture letterboxed to 640 x 640 (black padding bottom / right), ImageNet mean/std. The mask is the semantic score of the COCO class `sky-other-merged` (119): the sum over the 200 queries of `softmax(class_logits)[119] * sigmoid(mask_logits)`, with the padding cut off, then resized to the image. The mask logits have 160 x 160 resolution, so Refine edges matters most here.

Input colour: linear ACEScg to linear sRGB, clipped, sRGB encoded (an SDR rendering, as for Depth Map).

## Accuracy limits

- These are estimates from small models. Fine structure (hair, fur, wire fences, foliage against sky) is approximate even after Refine edges; the guided filter follows luma edges, so it can also pull the mask toward unrelated edges (a shadow edge near the object).
- **Subject** is a salient-object model: it picks what stands out, which may not be what you mean; with several objects it may select all or one. **Background** is its exact inverse.
- **Person** is a portrait matting model: best for one or a few people at moderate distance; small people in a wide landscape, crowds and partial bodies are weaker.
- **Sky** was trained on COCO panoptic: reflections of the sky in water, fog and blown-out clouds near bright ground can be misjudged, and a frame without sky gives an almost empty mask. Night skies and heavy HDR are untested. Not the sky classes of other datasets (no ADE20K model with a usable licence was found).
- Clipped highlights or extreme colour grading before the node change what the model sees. Put the AI Mask early (after white balance and exposure) and feed it a graded-neutral image, then use its output on later nodes.
- CPU only: Medium takes seconds on a laptop; High on Subject (1024 px, 214 MB model) several seconds. The idle background preview and gallery thumbnails never run it (like Depth Map).

## Build

Gated by the existing cargo feature `depth-model`. Without it the node stays in the graph (projects load) and evaluating it fails with "AI models not available in this build".

## Tests

Unit tests (no model): resize, invert, expand / contract, feather, guided refine, per-model pre- and post-processing on synthetic data, model table sanity (sizes, 64 hex characters, https, 40-character revision pins), node parameters, cache key. The real-model test is `#[ignore]`:

```sh
RAWGRAPH_MODEL_DIR=/path/to/models RAWGRAPH_AI_MASK_RAW=/path/to/photo.ARW \
  cargo test -p rawgraph-engine --test ai_mask_model -- --ignored --nocapture
```

It downloads the three models (about 345 MB) into `RAWGRAPH_MODEL_DIR` if missing and runs all four targets.
