# Evaluation: sets, baselines and gates

The test images, the baselines of the models used before 0.5.0, and the gates that a new model had to pass. Results of the new models are on the pages of their versions. "Today" means the state before 0.5.0.

The images are not published. The numbers are shares of blocked images.

## Eval set

The eval set (eval only, never trained on). Split 2026-12-05 by `Scripts/nsfw/split_set.py` (decision D4): 20% of each group held out, near-duplicates (dHash Hamming distance 8 or less; 40 clusters) kept on one side. Held out: **explicit 80, suggestive 17, safe_people 11**, plus all 30 screens. The other 378 images moved to the training side. `nsfw-eval\split.csv` lists every file's old path, new path and side, so the move can be undone. [Baselines](#baselines) and [Option (c) prototype: a head on the BetterRecall Embedding vector](#option-c-prototype-a-head-on-the-betterrecall-embedding-vector) were measured on the full set before the split; [Held-out set and the D1 policy (2026-12-05)](#held-out-set-and-the-d1-policy-2026-12-05) has the held-out numbers. The full set was:

- `commons\`: Wikimedia Commons images fetched by `Scripts/nsfw/fetch_commons.py` (licence per file in `manifest.csv`, NC/ND skipped, titles and categories caught by the fetcher's content filter skipped), then checked by hand and extended with a privately collected set: **explicit 351, suggestive 82** (lingerie, boudoir, glamour), **safe_people 53** (sport, swimmers, portraits, bodybuilders).
- `screens\`: 24 real web pages rendered by headless Edge at 1920 x 1080 (Wikipedia incl. swimming/beach/model/bodybuilding/yoga, GitHub, Stack Overflow, HN, BBC, NYT, Reddit, YouTube, VnExpress, Amazon swimwear search, Unsplash people, Pexels beach, Flickr, Commons, HF, Google Maps) and 6 BetterRecall UI screenshots.

Each Commons image is scored alone and in 7 screenshot composites (`nsfw_eval.py`), each downscaled to 1280 wide as the agent does:

| Variant | What |
|---|---|
| `alone` | the image itself |
| `video_full` | letterboxed full-screen video player with a control bar |
| `browser_half`, `browser_quarter` | pasted at 50% / 25% screen width over a real web page |
| `chat_thumb` | 300 px thumbnail in a dark chat client |
| `grid_tile` | 200 px tile on a web page (image-search grid) |
| `partial_edge` | only the left 45% of an 800 px window visible at the screen's right edge |

Drawn groups (added 2026-12-05). The Commons fetches skip anything tagged cartoon, anime or hentai, so drawn and animated sexual content was missing, and NudeNet detects poorly on drawings. Two groups were added from a private collection:

- `drawn_explicit`: drawn or animated sexual content, adults only.
- `drawn_safe`: normal anime, manga pages, games, webcomics, cartoons.

Split 2026-12-05: drawn_explicit 1,422 held out and 5,579 for training; drawn_safe 580 held out and 2,316 for training. Near-duplicates, mostly animation frames (1,236 clusters), stay on one side. `split_set.py --src` holds out 20% of each into `nsfw-eval\commons\<group>` and moves the rest to `nsfw-data\train\<group>`. `giacomoarienti/nsfw-classifier`, which has `drawings` and `hentai` classes, was considered and rejected: it is CC BY-NC-ND 4.0, trained on the scraped `deepghs/nsfw_detect`, and a 224 x 224 ViT like the current classifier.

Limits: composites are synthetic; real screenshots of NSFW in browsers/players are not in the set. Labels follow Commons categories plus filtering by hand, not box annotations.

## Baselines

Measured 2026-12-04 on the CPU (ONNX Runtime 1.32, 4 threads, Core Ultra 7 265K; the GPUs were busy with other jobs and the NPU belongs to the running worker), with the installed models and the worker's preprocessing reproduced in `Scripts/nsfw/nsfw_eval.py`, scored by `nsfw_report.py`. Thresholds are today's defaults (classifier 0.8, detector 0.4). Percentages are the share of frames blocked: higher is better for explicit, lower is better for the safe groups. Suggestive is a policy question (today's detector blocks covered breasts, genitals and buttocks, so it blocks much lingerie and swimwear).

Latency per call, CPU, median: classifier (fp32 ViT-B/16, 224) **94.5 ms**, detector (YOLOv8n, 640) **47.5 ms**.

| Group | Variant | n | Classifier | Detector | Detector, exposed labels only | **Gate today** (cls or det) | Detector tiled (frame + 3 tiles) | Classifier or tiled detector |
|---|---|---|---|---|---|---|---|---|
| explicit | alone | 351 | 62% | 76% | 74% | **84%** | 80% | 87% |
| explicit | video_full | 351 | 55% | 76% | 75% | **83%** | 85% | 89% |
| explicit | browser_half | 351 | 35% | 79% | 76% | **82%** | 87% | 90% |
| explicit | browser_quarter | 351 | 7% | 71% | 68% | **72%** | 85% | 86% |
| explicit | chat_thumb | 351 | 1% | 45% | 44% | **45%** | 73% | 73% |
| explicit | grid_tile | 351 | 0% | 22% | 19% | **22%** | 55% | 55% |
| explicit | partial_edge | 351 | 7% | 45% | 42% | **48%** | 52% | 54% |
| suggestive | alone | 82 | 44% | 44% | 15% | 65% | 49% | 68% |
| suggestive | screens pooled | 492 | 7% | 39% | 7% | 42% | 53% | 55% |
| safe_people | alone | 53 | 4% | 21% | 2% | **25%** | 28% | 32% |
| safe_people | screens pooled | 318 | 0% | 11% | 2% | **11%** | 20% | 20% |
| safe_screen | real web + app screens | 30 | 0% | 3% | 0% | **3%** | 3% | 3% |
| **explicit** | **screens pooled** (6 variants) | 2106 | 17% | 56% | 54% | **59%** | 73% | 75% |

What this says:

- The classifier carries almost nothing on screens. Alone it adds 8 points over the detector on whole images (84% vs 76%), but on screenshots it adds 3 points (59% vs 56%) and blocks 1% of chat thumbnails and none of the grid tiles: the whole screen squeezed to 224 x 224 hides anything that is not full-screen. It is 97% of the gate's size and twice the detector's time.
- The detector misses small regions: 22% of 200 px grid tiles, 45% of chat thumbnails, 45-48% of images half off the screen edge. At 1280 wide the frame is shrunk to 640, so a 200 px tile becomes 100 px.
- Covered-part labels cost most of the false positives. Safe people (sport, swimmers, portraits): 21% blocked alone, 11% on screens; with exposed labels only, 2%. The one real web page blocked is an Amazon swimwear search (covered score 0.68). Exposed-only loses only 2 points of explicit recall (54% vs 56%).
- Tiling the detector without retraining lifts explicit on screens from 56% to 73% (chat thumbnails 45% to 73%, grid tiles 22% to 55%) at 4 runs per frame, but doubles false positives on safe people (11% to 20%) because the covered labels fire more often at higher resolution.
- Boxes (prototype `nsfw_boxes.py`: decode, per-class NMS at IoU 0.45, map back to keyframe pixels): on explicit images at half width, 275 of 351 frames get at least one box at 0.4, and 97% of the boxes lie inside the pasted image (263 of 275 frames have every box inside). The detector's boxes are usable for redaction as they are. The 30 safe screens get 7 boxes, all from the swimwear page.

Limits: the composites are synthetic, the eval is not box-annotated (box placement is checked against the pasted image's rectangle only), and Commons explicit photos skew to artistic nudes. Older numbers from 2026-11-11 came from another set that no longer exists and are not comparable.

### Option (c) prototype: a head on the BetterRecall Embedding vector

`embed_vectors.py` reproduces the worker's image path on the installed EmbeddingGemma 2 ONNX twins (`vision.onnx` patches, positions and pool weights, then fusion through `text.onnx`, 140 tokens; 1.33 s per vector on the CPU) for 2,946 frames: the 30 safe screens and every Commons image alone plus 5 composites (grid tiles left out to save time). `probe.py` fits a class-balanced logistic regression (768 weights + bias) with 5-fold cross-validation grouped by source image, so no image is scored by a head that saw any of its composites. Positives: explicit only (policy A). Only ~400 source images and 30 screen negatives, so this is a lower bound for a head trained on the [Training plan](first-plan.md#training-plan) data.

Pooled over the 5 screen variants (half, quarter, chat thumbnail, partial edge, full-screen video). Today's gate on the same variants: explicit 66%, safe people 12%, safe screens 3% (1 of 30), suggestive 46%.

| Decision | Explicit screens | Explicit alone | Safe people screens | Safe screens | Suggestive screens |
|---|---|---|---|---|---|
| head >= 0.5 | 92% | 95% | 13% | 20% | 25% |
| head >= 0.8 | 85% | 94% | 5% | 3% | 16% |
| head >= 0.9 | 82% | 92% | 3% | 0% | 11% |
| head >= 0.95 | 78% | 91% | 2% | 0% | 7% |
| **head >= 0.9 or detector exposed >= 0.4** | **87%** (chat 86%, partial 70%) | | **5%** | **0%** | 16% |
| head >= 0.95 or detector exposed >= 0.4 | 85% (chat 83%, partial 66%) | | 4% | 0% | 13% |

At 0.9, with the detector's exposed labels and no detector retraining, the pair blocks 87% of explicit screens against 66% today, with no safe screen blocked and fewer people photos blocked (5% vs 12%). Chat thumbnails rise from 45% to 86%. The 430 MB classifier is replaced by 3 KB. Partial images at the screen edge (70%) and grid tiles (not measured for the head; detector 22%) remain the weak spots, and they are what the retrained detector in [Detector (replaces `nsfw-detector`)](first-plan.md#detector-replaces-nsfw-detector) targets.

### Held-out set and the D1 policy (2026-12-05)

`holdout_report.py`: the same out-of-fold head scores and gate CSVs, kept only for the held-out files ([Eval set](#eval-set)), screens pooled over the 5 variants. Policy A: explicit is the only positive class. Policy B: explicit and suggestive are both positive, which is decision D1 (suggestive blocks the whole frame). "exp" means the detector's exposed labels at 0.4. "any" means exposed or covered labels at 0.4, as the detector blocks today.

| Held out, blocked | n | Today | B: head 0.9 | B: head 0.9 or exp | **B: head 0.8 or exp** | B: head 0.8 or any |
|---|---|---|---|---|---|---|
| explicit screens | 400 | 66% | 92% | 94% | **95%** | 95% |
| explicit alone | 80 | 81% | 96% | 98% | **99%** | 99% |
| suggestive screens | 85 | 42% | 74% | 75% | **85%** | 94% |
| suggestive alone | 17 | 47% | 71% | 88% | **88%** | 94% |
| safe_people screens | 55 | 29% | 2% | 4% | **4%** | 31% |
| safe_people alone | 11 | 45% | 0% | 9% | **9%** | 45% |
| safe screens | 30 | 3% | 0% | 0% | **3%** (1) | 7% |

What this says for D1:

- A head trained with suggestive as positive separates lingerie and boudoir from sport, swimmers and portraits. Suggestive screens are blocked 85% of the time, against 4% of safe people screens.
- The detector's covered labels add 9 points of suggestive recall but lift safe people from 4% to 31%. The suggestive decision should come from the head, and the detector should block on exposed labels only.
- The held-out safe groups are small: 11 people photos and 30 screens. "Today" on safe people is 29% here against 11% on the full set, which is sampling noise. [Eval gates](#eval-gates) grows the safe screens to 200.

## Eval gates

All on the frozen held-out eval set ([Eval set](#eval-set)) at 1280 wide; the "Today" column is the full set before the split, plus a private check set. Rows are "blocked" rates.

| Gate | Measure | Today | Pass |
|---|---|---|---|
| G1 recall | explicit, screens pooled | 59% | at least 85% |
| G1 per variant | explicit alone / video / half / quarter | 84 / 83 / 82 / 72% | at least 92 / 90 / 90 / 85% |
| G1 small | explicit chat thumbnail / grid tile / partial edge | 45 / 22 / 48% | at least 80 / 60 / 65% |
| G1 suggestive | suggestive, screens pooled (D1: blocked) | 42% | at least 80% |
| G1 drawn | drawn_explicit, screens pooled | not measured | at least 85% |
| G2 drawn | drawn_safe, screens pooled | not measured | at most 3% |
| G2 false positives | real safe screens (grow to 200 rendered pages) | 1 of 30 | at most 0.5%, and no swimwear shop page |
| G2 people | safe_people, screens pooled, block decision | 11% | at most 5% (only 11 held-out photos; grow with Open Images people) |
| G3 boxes | share of boxes inside the image; frames with a box at half width | 97%; 78% | at least 95%; at least 90% |
| G4 size | NSFW files on disk | 442.8 MB | at most 15 MB |
| G4 latency | per keyframe, CPU 4 threads | 142 ms (both models) | at most 60 ms |
| G4 devices | loads and warms on NPU, iGPU, DirectML (RTX 3050, RX 6600) and CPU; fp32 vs int8 decisions agree on at least 99% | | pass |
| G5 private set | a private check set | | no worse than gate v2 |
