# The first plan: a detector and a head

How the explicit-image check worked before 0.5.0, which options were compared, and the plan of 2026-12-05 to train a new detector. The detector was trained and rejected; two days later the plan changed to one classifier for the whole screen. What came out of it: [Filter 1.0](Filter-1.0.md), [the head](head.md). "Today" means the state before 0.5.0.

## How this plan started

Written 2026-12-04, results 2026-12-05. Scripts in `Scripts/nsfw/` (listed in `Scripts/Scripts.md`). Plan and baselines for replacing the two NSFW models (`nsfw-classifier`, `nsfw-detector`) with one smaller, more accurate gate that also gives redaction boxes. No worker code changed; no Colab units spent. Decisions D1-D5 taken by the maintainer 2026-12-05 ([Decisions (taken 2026-12-05)](#decisions-taken-2026-12-05)); the eval set was split the same day ([Eval set](evaluation.md#eval-set)), and held-out numbers are in [Held-out set and the D1 policy (2026-12-05)](evaluation.md#held-out-set-and-the-d1-policy-2026-12-05).

## How the gate worked before 0.5.0

Sources: `rust/crates/br-worker/src/models/nsfw_{gate,classifier,detector}.rs`, `engine/real.rs` (`embed_image`), `docs/versions/plan/v1-design.md` lines 127, 135, 151, 263-269.

| | Classifier | Detector |
|---|---|---|
| Model | Falconsai/nsfw_image_detection, ViT-B/16, labels `normal`, `nsfw` | NudeNet 320n (YOLOv8n), ONNX from deepghs/nudenet_onnx @ `44956a05`, 18 labels |
| Files | `model_fp32.onnx` 343 MB (NPU, iGPU, DirectML), `model_int8.onnx` 87 MB (CPU); 430.6 MB together | `model.onnx` 12.2 MB |
| Input | keyframe (downscaled to `capture.maxWidth`, default 1280) stretched to 224 x 224, mean/std 0.5 | letterboxed to 640 (pad bottom/right with zeros), /255 |
| Output used | softmax `nsfw` probability; `privacy.nsfwGrid` 2/3 adds tiles, highest wins | max raw class score over 9 block labels across all 8400 anchors; no NMS, no boxes |
| Blocks when | score >= `privacy.nsfwThreshold` (0.8) | score >= `privacy.nsfwDetectorThreshold` (0.4) |
| Runs | first, when `nsfw` threshold is sent | only on frames the classifier passed, when `privacy.nsfwDetector` is on (default true) |

Block labels: `*_EXPOSED` for buttocks, female breast, female and male genitalia, anus; `*_COVERED` for female breast, female genitalia, buttocks, anus.

Fail policy: fail closed. A request with a threshold set and the model missing returns `Model not installed`, a device error moves the gate to the next device (NPU, iGPU, DirectML card, CPU) and the frame is not embedded. A blocked frame returns `dropped: "nsfw"`; the agent deletes the capture (`IStore.DropCapture(id, "nsfw")`). The chat/describe path (`capture_app::nsfw_gate`) refuses to send an image the gate blocks or could not check.

What blocks vs what paints boxes: today the NSFW gate only blocks whole frames. No NSFW box reaches the redaction painter. Black boxes come only from the text redactors and password boxes (`br-agent/src/privacy/redaction_masks.rs`, `v1-design.md` 6.2). Boxes from the detector would be new.

## Licences

| Item | Licence (checked 2026-12-04) | Note |
|---|---|---|
| NudeNet code and weights (notAI-tech/NudeNet v3) | **AGPL-3.0** | `LICENSE` in the repo; the installed `models\nsfw-detector\LICENSE` is the AGPL text |
| deepghs/nudenet_onnx (the ONNX we ship) | card says Apache-2.0 | a re-export; cannot relicense AGPL weights. **Mismatch:** the manifest `licence` field and `v1-design.md` line 151 say Apache-2.0. Fix both to AGPL-3.0 (the project note from 2026-11-11 already says AGPL) |
| Ultralytics YOLOv8 (NudeNet's base and trainer) | AGPL-3.0 | weights trained with it are AGPL per Ultralytics |
| Falconsai/nsfw_image_detection | Apache-2.0 | trained on a "proprietary dataset" of 80k images; source unknown |
| BetterRecall worker | AGPL-3.0-only | so AGPL weights are allowed inside the app; Celarvel HF models so far are Apache-2.0 |
| D-FINE, RF-DETR (N to L), RT-DETR, RTMDet, YOLOX | Apache-2.0 | permissive detector stacks; DETR-style ones use deformable attention (grid_sample), a risk on the Intel NPU |

Training data. No public NSFW dataset with body-part boxes has clear commercial rights. The HF NSFW sets carry uploader-declared licences over scraped images (for example `deepghs/nsfw_detect` MIT but gated and scraped; `kshittt/sfw_nsfw_dataset` CC BY-NC). They are eval-only at best. LAION-derived sets are excluded outright (withdrawn in 2023 over illegal content). Usable for training:

| Source | Licence | Use |
|---|---|---|
| Wikimedia Commons nude photos and art (per-file) | CC0, PD, CC BY, CC BY-SA (NC/ND files skipped) | positives; attribution list kept per file |
| Open Images V7 | annotations CC BY 4.0, images CC BY 2.0 | negatives with people, swimwear, underwear; person boxes |
| Rendered screenshots (own UI, synthetic web/chat/video templates, the OCR screen generator) | own | screen negatives and composite backgrounds |
| A privately collected set | private | training (D4), with 20% held out for eval ([Eval set](evaluation.md#eval-set)) |
| LSPD, Pornography-2k, NudeNet data | research-only or unreleased | eval only, if at all |

## Options compared

| | (a) detector + derived image score | (b) detector with an image-level head | (c) linear head on the BetterRecall Embedding vector + better detector |
|---|---|---|---|
| Image-level decision | max box/class score; misses NSFW without a visible labelled part (drawn porn, sex acts with parts occluded, context) | learned from image labels, shares the detector backbone | linear or tiny MLP head on the 768-d image vector the worker already computes for every stored keyframe |
| Boxes | yes | yes | yes (detector) |
| New files | 1 detector, 4-12 MB | 1 detector, 4-12 MB + ~0.3 MB head | detector 4-12 MB + head ~6 KB (linear) to 0.8 MB (MLP), stored with the embedding model |
| Extra compute per keyframe | detector only | detector only | detector only; the head is free because the embedding is computed anyway |
| Training data needed | boxes for every positive | boxes + image labels; multi-task loss, custom export | image labels only for the head (few thousand suffice for a linear probe on a strong encoder); boxes for the detector |
| Coupling | none | none | head must be retrained for every embedding release (run3 and later) and every token budget (70/140/280); minutes on CPU once vectors exist |
| Where it fails | context NSFW | custom training code (Ultralytics has no image head), harder to keep the NPU export clean | no image embedder: Lite edition and laptop mode `npuElseWindowsOcr` (the gate is off there today too); describe/chat path must run the embedder (about 0.5 s NPU at 140 tokens) instead of a 50 ms classifier |
| Small regions | detector, tiling helps | same | same; the whole-frame embedding sees small regions poorly, the detector covers them |

## Recommendation

**Option (c): a 3 KB head on the BetterRecall Embedding image vector for the image-level decision, plus a retrained NudeNet-format detector for small regions and redaction boxes.** Drop `nsfw-classifier`.

Why: the prototype head, fitted on 400 images in seconds, already beats the 430 MB classifier on every screen variant ([Option (c) prototype: a head on the BetterRecall Embedding vector](evaluation.md#option-c-prototype-a-head-on-the-betterrecall-embedding-vector)), because the embedder sees the screen at 140 soft tokens with its aspect kept instead of a 224 x 224 squeeze. The vector is computed for every stored keyframe anyway, so the head costs nothing at run time. A linear head needs only image labels, which is the data we can source cleanly; boxes are needed only for the detector, which starts from NudeNet and only has to learn the screen domain. Option (a) alone is weaker on images without a visible labelled part; option (b) needs custom multi-task training and export for less than (c) gives for free.

| | Today | Proposed (c) |
|---|---|---|
| Files | 442.8 MB (classifier 430.6 + detector 12.2) | about 12 MB (detector fp32; about 3.5 MB int8) + 3 KB head per embedding release |
| CPU per keyframe | 142 ms (94.5 + 47.5, measured) | about 48 ms (detector, measured) + head under 0.1 ms |
| NPU / iGPU per keyframe | gate v2 measured 50-90 ms median per screenshot (2026-11-11) | detector only; YOLOv8n at 640 is expected at 5-15 ms on the Core Ultra NPU or iGPU (estimate, to be measured in the worker, gate G4) |
| Explicit screens blocked (5 variants) | 66% | 87% before any training (95% held out, policy B with head 0.8, [Held-out set and the D1 policy (2026-12-05)](evaluation.md#held-out-set-and-the-d1-policy-2026-12-05)); target at least 92% after [Training plan](#training-plan) |
| Safe screens / safe people blocked | 3% / 12% | 0% / 5% before training; targets in [Eval gates](evaluation.md#eval-gates) |
| Boxes for redaction | none | yes (97% inside the image already) |

Detector-only fallback (option a) where no image embedder runs (Lite, laptop mode `npuElseWindowsOcr`). Suggestive content blocks the whole frame (decision D1). The head makes that decision (policy B, [Held-out set and the D1 policy (2026-12-05)](evaluation.md#held-out-set-and-the-d1-policy-2026-12-05)); the detector blocks on exposed labels only, because its covered labels cause most of the false positives on people photos. On the detector-only fallback, covered labels keep blocking, as today.

Boxes: with D1, every frame the gate fires on is dropped whole, so no NSFW box reaches the redaction painter in this release. The detector still predicts boxes, because it is trained on them, and they stay available if a later release paints instead of dropping.

## Training plan

Two parts, trained separately. The held-out eval set stays frozen and is never trained on: dedupe new training data against it by Commons title and by perceptual hash. Training data: the training side of the split (D4) plus the new sources below.

### Detector (replaces `nsfw-detector`)

| Item | Plan |
|---|---|
| Architecture | YOLOv8n output format (`[1, 4+C, 8400]`), so the worker's letterbox and decode stay as they are. Fine-tuned from NudeNet 320n weights with Ultralytics, AGPL-3.0 (decision D2). Published as `Celarvel/BetterRecall-NSFW-Filter-1.0` (decision D5) |
| Labels | keep the 9 block labels (5 exposed, 4 covered) plus `FACE_FEMALE`/`FACE_MALE` as anchors against false positives; drop feet, armpits, belly (unused) |
| Input | 640, as today. Prefer training for small objects over tiling (tiling costs 4 runs and doubled false positives in [Baselines](evaluation.md#baselines)); keep a 2-tile mode (left and right halves of the 1280 keyframe) as a fallback if gate G1 fails on grid tiles |
| Positives | the training side of the split (271 explicit), then Wikimedia Commons adult nude photos and art not in the eval set (target 3-5k, per-file licence and attribution list, the same content filter as the eval fetch plus a review by hand); boxes from the NudeNet 640m teacher at 0.5, spot-check of 200 |
| Screen composites (the main fix) | every positive pasted into screen templates on the fly: real rendered pages, the OCR screen generator's UIs, BetterRecall UI, video player, chat client, image grid, partial at the screen edge; scale 4-100% of screen width, JPEG/AVIF artefacts, downscale to 1280 like the agent; boxes moved with the paste |
| Negatives | Open Images V7 people, sport, swimwear, underwear, beach (CC BY); rendered screens; Commons portraits and sport; covered labels only where a person really wears underwear or swimwear, never exposed |
| Recipe | 80-100 epochs, mosaic off for the screen composites (they already are mosaics), SGD 0.01, image 640, batch 32 |
| Export | ONNX opset 17 fp32 (NPU, iGPU, DirectML) plus dynamic or QDQ int8 for the CPU; check fp32/int8 parity on the eval set like the OCR models ([Export, precision variants, quantization](../OCR/int8.md#export-precision-variants-quantization)) |
| Compute | local RTX 3050 6 GB (decision D3; free since the QAT chain finished 2026-12-05): about 2-3 min per epoch on ~20k composites, 4-5 h, no units |

Status 2026-12-05 (started on the maintainer's go-ahead):

- Base weights: official NudeNet v3.4 release (`320n.pt`, `640m.onnx`); its `320n.onnx` is byte-identical to the shipped `nsfw-detector`.
- Teacher: NudeNet 640m on the RX 6600 (DirectML), 354 ms per image. Run with 2x2 tiles on explicit and suggestive sources, because whole-image passes miss small thumbnails inside gallery screenshots. On the 271 explicit images of the training side, tiling raises images with an exposed box at 0.35 from 218 to 230 and boxes from 443 to 633. No exposed box appears on safe people. Explicit sources without an exposed box are left out of detector training but kept for the head. Safe and Open Images sources with an exposed box at 0.5 or above are dropped as possible nudity (15 of the first 769 Open Images files).
- Composites (`build_composites.py`): each source pasted into a 1920x1080 screen. The layouts are browser windows at 12-95% width, full-screen and windowed video, chat thumbnails of 110-440 px, image grids, social feed cards, partial at any screen edge or covered by another window, tilted and rotated in perspective, and overlapping windows. Then JPEG at quality 35-95, downscale to 1280 and the worker letterbox to 640. Sources get 4 (explicit), 3 (suggestive) or 2 (safe, Open Images) composites, plus every background alone. Backgrounds are 78 rendered web pages not in the eval set and 165 BetterRecall UI screens. 5% of sources go to validation.
- Training starts automatically in `train_chain.sh` when the fetches finish and the RTX 3050 has under 2 GB in use (the maintainer released the GPU on 2026-12-05): 80 epochs, batch 32, SGD, mosaic off.
- Data on 2026-12-05 07:30: Commons training images still downloading (explicit 1,632 of 3,500; suggestive and safe people next; Wikimedia throttles generic User-Agents, so the script sends the project URL and honours Retry-After). Open Images negatives are done (2,139). The Commons explicit tree ran out at 2,079 images, so `fetch_openverse.py` adds Openverse photographs (mostly Flickr; CC0, PDM, CC BY and CC BY-SA only; same content filter; Wikimedia results skipped) for explicit (up to 2,500) and suggestive (up to 1,200). The anonymous Openverse API allows 100 requests a minute, 1,000 a day, 20 results a page and 240 results a query. The training side of the split has 378 images. The drawn groups ([Eval set](evaluation.md#eval-set)) train the head. The detector uses `drawn_safe` as negatives with teacher-checked boxes, and leaves `drawn_explicit` out.
- Detector run ft1 (2026-12-05): 80 epochs on the RTX 3050 (batch 16 after a host freeze at epoch 14), 21,434 train composites, validation mAP50 0.41. Export `runs\ft1\weights\best.onnx`, 11.7 MB, CPU 6 threads 33 ms per keyframe (shipped 320n: 41 ms). Held-out screens pooled, block on exposed labels at 0.4, single pass, shipped 320n vs ft1: explicit 53% vs 51%, suggestive 10% vs 16%, drawn_explicit 40% vs 17%, safe_people 2% vs 5%, drawn_safe 2% vs 0%, real screens 1 of 30 vs 0 of 30. Per variant ft1 gains on chat thumbnails (34% to 51%) and loses on browser half and quarter windows (79% to 69%, 66% to 59%). Verdict: ft1 does not raise explicit recall over the shipped detector; it only trades errors. Teacher boxes cap the student (2,137 explicit sources had no exposed box and were left out), and the `drawn_safe` negatives taught it to ignore drawings. Recall has to come from the head ([Image-level head (replaces `nsfw-classifier`)](#image-level-head-replaces-nsfw-classifier)).

### Image-level head (replaces `nsfw-classifier`)

| Item | Plan |
|---|---|
| Model | logistic regression on the 768-d L2-normalised image vector (768 weights + bias = 3 KB as float32); an MLP 768-256-1 only if the linear head misses gate G1 |
| Training data | the same images as in [Detector (replaces `nsfw-detector`)](#detector-replaces-nsfw-detector), each alone and in 3-6 screen composites. Positives: explicit, suggestive (policy B, decision D1) and `drawn_explicit`. Negatives: safe people, `drawn_safe`, swimwear, sport, screens. Drawn content is the head's job. The detector skips `drawn_explicit`, because teacher boxes on drawings are unreliable, and uses `drawn_safe` only as negatives, from the second detector run on. Vectors at every token budget the worker uses (70, 140, 280) |
| Vector extraction | the cost of this part. CPU ONNX here: 1.4 s per vector (prototype). 20k images x 3 budgets is about 23 h on the CPU; run it on the RTX 3050 (CUDA) or RX 6600 (DirectML) instead (D3: no Colab units) |
| Fit | class-balanced logistic regression, L2, threshold chosen for at most 1% false positives on safe screens per budget; seconds on the CPU |
| Coupling | retrain for each BetterRecall Embedding release (run3 and later) and ship the head inside that model's folder (manifest field `nsfwHead`), so a head never meets a vector space it was not trained for |

## Worker and agent changes that were planned

- `embed_image`: compute the image vector first, apply the head (from the embedding manifest's `nsfwHead`, the threshold per token budget), then the detector; block when either fires. The vector of a blocked frame is dropped, as now. Order change costs nothing for stored keyframes because the vector is computed anyway.
- Detector manifest: `blockLabels` becomes the 5 exposed labels when the head runs. A new `fallbackBlockLabels` field keeps all 9 labels for the detector-only path. No `nsfwBoxes` or redaction change in this release, because D1 drops the whole frame.
- Describe/chat path (`capture_app::nsfw_gate`): a stored capture already has its vector, so the head is free there; a fresh capture runs the embedder (about 0.5 s on the NPU at 140 tokens) or falls back to detector only.
- No image embedder (Lite edition, laptop mode `npuElseWindowsOcr`): detector only (option a).
- Remove the `nsfw-classifier` model from the catalog, installer, Models page and the HF repo. `privacy.nsfwThreshold` moves to the head (new default from the eval), `privacy.nsfwGrid` is removed or becomes detector tiling.
- Fail policy unchanged: fail closed. A head missing from the embedding manifest counts as `Model not installed`, so the frame is not embedded until it is fixed.
- Fix now, independent of the merge: the detector manifest `licence` and `v1-design.md` line 151 say Apache-2.0; the weights are AGPL-3.0.

## Decisions (taken 2026-12-05)

| # | Question | Decision |
|---|---|---|
| D1 | What happens to suggestive frames (underwear, lingerie, covered parts)? | **Block the whole frame.** The head is trained with suggestive as positive (policy B); the detector blocks on exposed labels only ([Held-out set and the D1 policy (2026-12-05)](evaluation.md#held-out-set-and-the-d1-policy-2026-12-05)) |
| D2 | Licence of the new detector | **AGPL-3.0**, fine-tuned from NudeNet 320n with Ultralytics; worker decode unchanged |
| D3 | Compute | **Local RTX 3050**, no Colab units |
| D4 | May the privately collected images be used for training? | **Yes**, with 20% held out for eval ([Eval set](evaluation.md#eval-set)) |
| D5 | Name and hosting | **`BetterRecall-NSFW-Filter-1.0`**: a new HF model card, framed as a fine-tune of NudeNet. The head ships inside each BetterRecall Embedding release (`nsfwHead`) |
| D6 | Model (2026-12-07, replaces D2 and D5's detector) | **One CNN, `Celarvel/Celarvel-NSFW-Filter-1.0`**, Apache-2.0, safe / borderline / NSFW per cell and per frame; fp32, fp16 and int8 (QDQ, the base for later conversions) builds. No speed figures on the card: they depend on the hardware |
| D7 | Embedding head (2026-12-07) | **`Celarvel/BetterRecall-Embedding-1.1`** = Embedding 1.0 unchanged plus a 3-class MLP head, Apache-2.0, one head per precision build, sensitivity adjustable |
| D8 | Banner (2026-12-08) | Celarvel cards use the brand sheet: gradient, logo mark over the word logo |
