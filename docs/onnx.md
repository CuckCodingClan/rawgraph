# ONNX models used by RawGraph

All models are downloaded on first use into the model folder (`RAWGRAPH_MODEL_DIR`, else the application data directory `models`), pinned to a fixed revision and checked by size and SHA-256 before they are loaded (`crates/rawgraph-engine/src/onnx`). Nothing is downloaded silently: the background analysis below only starts when the three AI Mask models are already on disk, and fetches the two small face models itself on its first run.

The depth, normal and AI Mask models are listed in [depth-estimate.md](depth-estimate.md) and [ai-masks.md](ai-masks.md).

## Content metadata: faces and closed eyes (#143)

| Use | Model | Licence | Size | Pinned file |
| --- | --- | --- | --- | --- |
| Face detection (count, boxes, 5 landmarks) | [YuNet 2023 mar](https://huggingface.co/opencv/face_detection_yunet) (OpenCV Zoo, from [libfacedetection.train](https://github.com/ShiqiYu/libfacedetection.train)) | MIT (`LICENSE` of the repo: copyright 2020 Shiqi Yu) | 232,589 bytes | rev `3cc26e7f1014a5ee5d74a42acee58bafc9d0a310`, `face_detection_yunet_2023mar.onnx`, SHA-256 `8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4` |
| Eye state (eye contour points) | [MediaPipe Face Landmarker landmarks](https://huggingface.co/naklitechie/face-landmarks-onnx) (Google, ONNX conversion by naklitechie) | Apache-2.0 (card and `LICENSE`; weights (c) Google) | 4,920,995 bytes | rev `575c33816c840c5b156398adb485e4f8d138adc2`, `face_landmarks.onnx`, SHA-256 `f38c3321ceffbc9e95103480ad38cc3f52e7e1bde2bcee7cd9355d0b9138ac0c` |

Size and SHA-256 come from the Hugging Face file listing (`lfs.oid`, `lfs.size`); nothing was downloaded while writing the code. The first real download verifies them. The pins are `YUNET` and `FACE_LANDMARKS` in `crates/rawgraph-engine/src/ai_content/`.

### Choice of the eye model

YuNet gives only five landmarks (eye centres, nose, mouth corners), not enough for an eye opening. No small open / closed-eye classifier with a clearly permissive licence and a verifiable file was found, so the eye state comes from the 478-point MediaPipe face mesh: the eye aspect ratio `EAR = (|p2-p6| + |p3-p5|) / (2 |p1-p4|)` of the six contour points of each eye (mesh indices 33 160 158 133 153 144 and 362 385 387 263 373 380). **Both eyes with EAR < 0.2 = the face has closed eyes.** A face with only one eye closed (a wink) does not count.

### Processing

- Source picture only, never an edited one: neutral RAW decode (as-shot white balance, default display transform), long edge 2048 px through the decode budget (`mem_guard`). The brightness values use the 1024 px picture of the content pass.
- YuNet input is a fixed 640 x 640 BGR 0..255 tensor: the picture is searched once shrunk to 640 px (large faces) and in overlapping 640 px tiles at full size (small faces in group shots); detections cut by an inner tile edge are dropped, the rest merged by non-maximum suppression (score >= 0.6).
- Eye state: a square crop of 1.5 x the larger side of the face box, rolled so the eyes are level, 256 x 256 RGB 0..1. Faces with an eye distance below **40 px** in the analysed picture are not judged (their eyes are a few pixels tall) and never count as closed. A crop whose face-presence probability is below 0.5 is not judged.
- Persons: connected components (4-neighbourhood) of the MODNet matte > 0.5 that cover more than 0.5 % of the picture. Sky share: % of the sky mask > 0.5. Subject brightness: mean L* weighted by the BiRefNet subject mask; an empty subject mask (weight below 0.1 % of the picture) stores the overall mean L*.
- Limits: estimates. MODNet is a portrait matte (small people in landscapes and crowds are missed); faces turned away, in heavy shadow or smaller than about 10 px are missed; sunglasses and strong squints can read as closed.
