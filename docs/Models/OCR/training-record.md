# OCR 1.0: training record

Gates, data, runs and all results of BetterRecall OCR 1.0 (Medium) and OCR 1.0 Lite. Both were trained together, so they share this record. Short versions: [OCR 1.0](1.0.md) and [OCR 1.0 Lite](Lite-1.0.md). The int8 files have their own page: [int8.md](int8.md).

The baseline tables give two numbers for the stock model on Vietnamese `val`: 15.6 % in the first table and 51.47 % in the later ones. The later one holds: it was measured with `eval_rec.py`, which feeds the model the way the worker does.

Scripts named here without a path are not in this repository.

## Gates

All gates are exact line or word matches after NFC normalisation, measured on held-out sets.

| Gate | Threshold |
|---|---|
| Line accuracy, every language | ≥ 90% |
| Line accuracy, Vietnamese and every Latin-script language | ≥ 95% |
| Word accuracy, Latin-script | ≥ 99.5% |
| Word accuracy, other languages (CJK characters count as words) | ≥ 99% |
| zh and ja line accuracy vs the shipped `rec-main` | within 0.5 points |
| Real photos (MLT, VinText, TextOCR), per line | every language ≥ 90%, Latin-script ≥ 95% |
| ONNX vs Paddle | identical argmax on 100 crops |
| Device agreement | the golden self-test ([Hardware fallback and golden self-tests](../training-notes.md#hardware-fallback-and-golden-self-tests)) |

**Worker contract:**
- Input: BGR, x/127.5−1, height 48, `[N,3,48,W]` with dynamic width; greedy CTC decoding.
- Non-CPU devices use static batch 8 with width buckets 256/512/768/1024/1536/2048/3200.

**Dictionary:** `dict-vi.txt` has 18,796 entries: the 18,708 of `dict-main` plus 88 precomposed Vietnamese letters. The heads are grown to match it, keeping the old rows.

**Eval sets:**
- Rendered:
  - `val`, `val2`, `val3`;
  - `eval-text` (held-out text), `eval-fonts` (held-out fonts), `eval-wikt` (Wiktionary);
  - `gate-en`, `gate-zh`, `gate-ja`;
  - `lat-eval/<lang>-{train,heldout}` for 24 Latin-script languages, split by font group.
- Real photos:
  - `textocr-val`: 3,000 crops, English;
  - `vintext-eval`: 16,959 crops, Vietnamese. Research licence, so **eval only**;
  - `mlt-latin`, `mlt-zh`, `mlt-ja`: 3,000, 2,923 and 3,000 crops from ICDAR MLT 2019. Labels must fit the dictionary, and illegible `###` crops are dropped. Research licence, so **eval only**.

`eval_rec.py` scores a model the way the worker feeds it and reports CER, line accuracy and word accuracy.

## Data

| Set | Size | Content | Source and licence |
|---|---|---|---|
| `train` | 499k | Vietnamese lines (viwiki, Wiktionary, Tatoeba) | CC BY-SA / CC BY text |
| `train-lat` | 250k | 24 Latin-script languages, balanced to 20k lines each | Wikipedia, Tatoeba |
| `train2` | 698k | screen augmentation: subpixel anti-aliasing, gradient and noise backgrounds, line bleed, clipping, tilt | same |
| `train3` | 299k | rendered over 76k real photo patches, with stroke | same text; CC BY 2.0 images |
| `textocr` | 602k | real scene-text crops | TextOCR, CC BY 4.0 (images CC BY 2.0) |

**Fonts:**
- Real Windows fonts (copy approved by the maintainer).
- Open substitutes: Liberation, Carlito, Caladea, Cascadia, Noto, DejaVu.
- Noto CJK collection faces: zh face #2, ja face #0.
- A font split file keeps the held-out fonts out of training.

**Stage-2 mix ratios:** train 0.4, train-lat 0.8, train2 0.6, train3 0.8, textocr 0.25.

**Rejected sources:**
- Google Images scraping (licence).
- VinText and MLT for training (research licences; eval only).

## Training runs

Common settings:
- PaddleOCR `tools/train.py` with the MultiScaleSampler.
- Adam, cosine LR, L2 3e-5.
- AMP fp16 O1 with dynamic loss scaling (initial scale 1024).
- Eval every 2,000 steps on `val_all` = val + val2 + val3 + textocr-val. The best checkpoint is kept on Drive.

| Run | Init | LR / warmup | Epochs | Batch | Status |
|---|---|---|---|---|---|
| T2 (local, small) | official small + grown heads | - | - | - | vi val 95.35%; stopped when training moved to Colab |
| lite (stage 1) | T2 best | 1e-4 / 0.1 | stopped early | 192 | best val 0.970 (older val set); archived as `lite-s1` |
| lite-s2 | lite-s1 best | 8e-5 / 0.05 | 2 | 192 | crashed at step ~4950 ([Compute and incidents](../training-notes.md#compute-and-incidents)); best 0.841 at step 4000 |
| lite-s2b (= Lite v1) | lite-s2 best (step 4000) | 6e-5 / 0.02 | 1 | 192 | finished |
| medium (= Medium v2) | official medium pretrained + grown heads | 1.5e-4 / 0.2 | 2 | 128 | finished; best 0.846 at step ~10k |
| Lite v2-A | Lite v1 | 2e-5 | 1 | 192 | finished. L2-SP toward the stock weights (λ 3e-3), early backbone (`conv1`, `blocks2`, `blocks3`) frozen. Kept as the current Lite |
| Lite v2-B | Lite v1 | 2e-5 | 1 | 192 | finished; rejected. L2-SP λ 1e-2, nothing frozen. Better on real photos but eval-fonts −1.13 and eval-wikt −1.04 against v1, above the 0.5-point screen rule |
| WiSE-FT blends (no training) | stock ↔ Lite v2-A, stock ↔ Medium, α 0.3/0.5/0.7 | - | - | - | rejected: every blend that recovers real-photo accuracy loses more than 0.5 points on the screen sets ([Results](#results)) |
| Lite v3, Medium v3 | Lite v2-A, Medium v2 | 2e-5, 3e-5 | 8 × 25% | 192, 128 | **running** on the A100, two-teacher distillation; [The v3 run](#the-v3-run) |

**Medium architecture overrides:**
- Backbone `model_size: medium`.
- Neck dims 192, mlp_ratio 4.0, use_guide False.
- NRTR dim 512.

**About the val scores:** the stage-2 validation set includes text on real photos and real TextOCR crops. Its scores (0.84) are not comparable with stage 1's 0.970, which was measured on rendered text only.

**Anti-overfitting measures:**
- Several data generations mixed by ratio.
- Real crops.
- Photo backgrounds and augmentation.
- Held-out fonts and texts.
- Real-photo eval sets that are never trained on.

## Results

Baselines (line accuracy, %):

| Model | vi val | en | zh | ja | Latin mean (24) |
|---|---|---|---|---|---|
| shipped `rec-main` | 15.6 | 91.34 | 86.20 | 50.21 | 89.48 |
| medium, official weights | 17.1 | 91.59 | 86.74 | 54.87 | 90.58 |
| `rec-main` plain int8 | - | 89.68 | - | 47.84 | - |
| T2 (small, local) | 95.35 | - | - | - | - |

Real photos, shipped `rec-main`:

| Set | Lines | CER | Line acc | Word acc | Gate |
|---|---|---|---|---|---|
| mlt-latin | 3,000 | 8.69% | 81.47% | 81.52% | ≥ 95% |
| mlt-zh | 2,923 | 12.46% | 72.08% | 87.45% | ≥ 90% |
| mlt-ja | 3,000 | 25.69% | 52.73% | 74.01% | ≥ 90% |

**Note on the real-photo gates:** MLT crops are single words, often small, blurred or curved. 95/90/90 on them is above published results for models of this size. The report will give measured numbers for every model side by side. If a gate is missed, the planned fix is a short stage-3 fine-tune that adds COCO-Text (CC BY 4.0) and more photo-background renders in zh/ja, not tuning against the eval set.

**Fine-tuned results** (fp32 ONNX, scored with `eval_rec.py` the way the worker feeds the model; line accuracy %, word accuracy in brackets where it matters):

| Set | `rec-main` (stock) | Lite v1 | **Lite v2-A** | Lite v2-B | **Medium v2** |
|---|---|---|---|---|---|
| vi `val` (rendered screen text) | 51.47 | 97.67 | 97.67 (99.14) | 97.30 | 97.57 (99.15) |
| `eval-fonts` (held-out fonts) | 19.80 | 92.63 | 92.65 | 91.50 | 93.51 |
| `eval-text` (held-out text) | 20.93 | 94.33 | 94.68 | 93.90 | 95.41 |
| `eval-wikt` | 25.90 | 93.94 | 93.89 | 92.90 | 94.27 |
| `gate-en` | 91.34 | 97.02 | 96.98 | 96.66 | 97.93 |
| `gate-zh` | 86.20 | 98.51 | 98.46 | 98.29 | 99.05 |
| `gate-ja` | 50.21 | 93.80 | 94.27 (99.18) | 93.36 | 93.85 (99.13) |
| Latin, mean of 48 sets / lowest | 89.48 / 77.7 | 96.33 / 90.3 | 96.50 / 91.7 | 96.02 / 90.3 | 97.33 / 93.0 |
| `textocr-val` (real photos, en) | 55.13 | 52.33 | 54.10 | 56.67 | 58.20 |
| `vintext-eval` (real photos, vi) | 43.33 | 50.90 | 52.50 | 52.70 | 54.20 |
| `mlt-latin` (real photos) | 81.47 | 77.43 | 77.90 | 79.87 | 79.37 |
| `mlt-zh` (real photos) | **72.08** | 27.54 | 30.89 | 37.50 | 35.68 |
| `mlt-ja` (real photos) | **52.73** | 39.03 | 40.67 | 45.77 | 42.87 |

Dev sets added on 2026-12-04 to pick models without touching MLT (real crops held out from the new training data):

| Set | stock | Lite v1 | Lite v2-A | Lite v2-B | Medium v2 | stock↔Lite v2-A α 0.3 / 0.5 / 0.7 | stock↔Medium α 0.3 / 0.5 / 0.7 |
|---|---|---|---|---|---|---|---|
| `bctr-dev` (zh scene crops) | 62.60 | 16.23 | 19.67 | 25.83 | 20.30 | 54.37 / 35.47 / 23.33 | 59.60 / 41.10 / 29.53 |
| `jawild-dev` (ja signboards) | 58.65 | 37.37 | 42.16 | 44.67 | 41.54 | 57.09 / 49.61 / 44.07 | 59.01 / 55.63 / 47.46 |
| `eval-fonts` | 19.80 | 92.63 | 92.65 | 91.50 | 93.51 | 70.57 / 85.16 / 90.80 | 77.26 / 88.12 / 92.20 |
| `gate-ja` | 50.21 | 93.80 | 94.27 | 93.36 | 93.85 | 73.38 / 82.22 / 90.02 | 77.43 / 85.56 / 92.07 |

**What the numbers say:**
- **Screen text (system UI):** a large, real gain. Vietnamese goes from 51% to 98% of lines, Japanese UI text from 50% to 94%, Chinese from 86% to 99%, and the Latin mean from 89.5% to 96.5-97.3%. Medium v2 is best on every screen set.
- **Real photos:** worse than the stock model, badly for Chinese and Japanese. `mlt-zh` falls from 72% to 28-38%, `mlt-ja` from 53% to 39-46%, and Chinese scene crops (`bctr-dev`) from 63% to 16-26%. The training mix was dominated by rendered text; the model forgot how to read CJK scene text.
- **WiSE-FT blends do not fix it:** at α 0.3 the blends recover most of the real-photo accuracy, but they give back most of the screen gain (`eval-fonts` 70-77%). The blends that keep the screen gain (α 0.7) keep most of the real-photo loss.
- **Gates missed by every model:**
  - Latin word accuracy ≥ 99.5%: 46 of 48 Latin sets miss it.
  - Latin line accuracy ≥ 95%: held-out-font sets miss it, cs/hu/sk for Medium and cs/hu/lt/lv/pl/sk for Lite v2-A.
  - Real photos: every real-photo gate.
- **Overfitting check** (Medium v2, `overfit_check.py`): 98.3% line accuracy on a training sample against 92.2% on held-out fonts and 94.5% on held-out text, a 4-6 point gap. Mild overfitting to the rendered data.

**Zero-cost fixes measured** (in `eval_rec.py`, applied at scoring time):
- Kana→Han look-alike map in lines with Han and no real kana (ロ→口, エ→工, カ→力, ニ→二, ハ→八, タ→夕, ー→一): +0.4 to +0.8 points on real photos.
- Rotating tall crops 90° and keeping the more confident of 90°/270°.
- Removing spaces between CJK characters: rejected, it cost 3 points on `gate-zh`, because screen labels keep real spaces between table cells.

## The v3 run

**Goal:** keep the screen gains and win back real-photo accuracy, with training data whose licences allow training.

**Research behind the recipe** (2026-12-04):
- No permissively licensed real Chinese scene-text set exists. CTW is CC BY-NC-SA. RCTW, ReCTS, LSVT, ArT and MTWI have no stated licence. COCO-Text and HierText are clean but mostly English.
- For synthetic scene text, realistic photo backgrounds are the single most important rendering step (TCSynth, arXiv 2111.13327).
- Distillation from a teacher model is the standard defence against forgetting.

**Recipe:**
- **Init:** Lite v2-A and Medium v2.
- **L2-SP and freezing:** L2-SP toward the stock weights (λ 3e-3); `conv1`, `blocks2` and `blocks3` of the backbone frozen.
- **Two-teacher distillation (new):** both teachers stay frozen.
  - The teachers are the stock model and v2 (Lite v2-A or Medium v2).
  - For each sample, the target is the CTC output of the teacher with the lower CTC loss on the ground-truth label. Added as `KD_BETA × KL(teacher‖student)`, β 1.0.
  - Photo zh/ja text then follows the stock model, while screen and Vietnamese text follow v2.
  - Distilling from the stock model alone would hurt: it reads Japanese UI text at 50%.
  - In practice the two teachers are picked about equally often.
- **Screen-text replay:** about 48% of samples, so a photo-heavy run doesn't forget the screen gains.
- **Training schedule:** LR 2e-5 (Lite) and 3e-5 (Medium). 8 short epochs, each a fresh random 25% of every set: the same total as 2 full epochs, but `latest.*` is written to Drive about every 15 minutes and a re-run resumes from it.
- **Dev picking:** `val`, `bctr-dev`, `jawild-dev`, `textocr-val` and `vintext-dev`. `bctr-dev` and `vintext-dev` are research-licensed and used only for evaluation. MLT is scored once, at the end.

**Data** (built on the PC, about 620k lines). BCTR (200k real Chinese scene crops) was built for v3 but removed before training, because its licence is research-only. v3 therefore has no real Chinese scene text.

| Set | Size | Content | Licence |
|---|---|---|---|
| `cjk-photo` | 103k | zh/ja Wikipedia lines composited onto real photos: low-texture region or sign plate, contrast colour, stroke and shadow, perspective, 25% vertical (stacked, then turned 90° CCW as the worker does), blur, small capture size, JPEG | photos: OpenImages CC BY 2.0, DOCCI CC BY 4.0; text CC BY-SA |
| `vilat-photo` | 37.7k | the same for vi/Latin/en lines | same |
| `jawild-train` | 24.7k (+4.3k held out as `jawild-dev`) | real Japanese signboard crops (JaWildText), perspective-corrected, vertical lines rotated | Apache 2.0 |
| `cjk-video` | 60k | zh/ja lines, screen augmentation plus video artefacts | CC BY-SA text |
| `vilat-video` | 60k | vi/Latin/en lines with video artefacts | CC BY-SA text |
| `cjk-screen` + `cjk-screen2` | 40k + 40k | zh/ja screen text, doubled because `gate-ja` is the weakest screen set | CC BY-SA text |
| `replay-vi` / `replay-lat` | 150k / 87.5k | 30% / 35% of the stage-1 renders, 30% of them with video artefacts | as stage 1 |

**Fonts for the photo sets:** 15 zh and 24 ja faces, including 28 OFL fonts from google/fonts: Noto Sans/Serif SC and JP, ZCOOL, Ma Shan Zheng, Long Cang, M PLUS, Zen Maru, Dela Gothic, Reggae One, Klee One and others. Signs and posters use display, rounded and brush styles that the 9 Windows CJK faces lack.

**Realism check of the photo-text renderer** (2,000 held-out crops, line accuracy):

| Set | stock | Lite v2-A | Medium v2 |
|---|---|---|---|
| synthetic `photo-check` (zh/ja) | 72.5 | 54.6 | 51.2 |
| `bctr-dev` (real zh) | 62.6 | 19.7 | 20.3 |
| `jawild-dev` (real ja) | 58.7 | 42.2 | 41.5 |

The synthetic set behaves like real photos (stock best, fine-tuned models lower), but it is easier and the gap is smaller, so it is a partial stand-in.

**Where it runs:** one Colab A100 session (80 GB, 12 vCPU, about 13.1 compute units per hour), started 2026-12-04 07:35 UTC.
- Lite v3 (`runs/lite-v3a`) and Medium v3 (`runs/medium-v3`) run in parallel next to embedding run2.
- Paddle runs in its own venv. The Medium anchor and teacher (`model/medium_vi_init.pdparams`) were rebuilt on the runtime from the official pretrained weights with `prep_model.py`.
- The embedding job starts once its data is complete. The OCR jobs run at `nice +10` so the embedding data loaders come first.
- A check every 10 minutes keeps the runtime busy, resumes crashed jobs from Drive, and calls `runtime.unassign()` after the last job.
- The planned local pilot (three short arms on the RTX 3050) was skipped at the maintainer's request; the A100 runs the full recipe directly.

## Progress of the v3 run

**Training progress** (best checkpoints during the run; ONNX exports checked against Paddle on 100 images with identical output; scored on the PC, RTX 3050):

| Check | stock | v2 | v3, epoch 2 | v3, best so far |
|---|---|---|---|---|
| Combined dev set, Lite (Paddle metric, spaces ignored) | ~54.5 | ~52.2 | 59.3 | 61.1 (epoch 6) |
| Combined dev set, Medium | ~54.5 | ~53.2 | 64.7 | 66.2 (epoch 5) |
| Lite: `eval-fonts` (screen) | 19.80 | 92.65 | 91.78 (−0.87) | 91.48 (−1.17, epoch 6) |
| Lite: `bctr-dev` (real zh) | 62.60 | 19.67 | 27.43 (+7.8) | 31.40 (+11.7, epoch 6) |
| Medium: `eval-fonts` (screen) | 19.80 (Lite) | 93.51 | - | 91.65 (−1.86, epoch 5) |
| Medium: `bctr-dev` (real zh) | 62.60 (Lite) | 20.30 | - | 39.47 (+19.2, epoch 5) |

- Real Chinese photos keep improving, and Medium recovers faster than Lite, but both stay well below stock.
- Screen text slipped a little further each epoch, so neither raw v3 passes the 0.5-point screen rule. The WiSE v3↔v2 blend was the route taken.

**End of the OCR runs:**
- **Lite v3:** finished 8 epochs; its best checkpoint is epoch 8 (Paddle dev 0.6123).
- **Medium v3:** stopped in epoch 8 at the maintainer's request; its epoch-7 best (0.6625) is final.

## Blend sweep

**Blend sweep** (w = (1 − α) · v2 + α · v3 over every tensor, `wise_pair.py`; full dev table per candidate; change vs v2 in points):

| Candidate | worst screen set | `bctr-dev` | `jawild-dev` | `photo-check` | Result |
|---|---|---|---|---|---|
| Lite α 0.7 | `gate-ja` −4.83 | +9.46 | +18.56 | +11.01 | fails |
| Lite α 0.5 | `gate-ja` −1.98 | +7.53 | +12.91 | +8.64 | fails |
| Lite α 0.4 | `gate-ja` −1.10 | +6.33 | +9.92 | +7.42 | fails |
| **Lite α 0.3** | `eval-text` −0.33 | +5.06 | +6.96 | +5.80 | **ships** |
| Lite α 0.2 | `eval-text` −0.25 | +2.96 | +4.47 | +4.35 | passes, smaller gain |
| Medium α 0.5 | `gate-ja` −1.05 | +11.63 | +15.82 | +15.35 | fails |
| **Medium α 0.4** | `gate-ja` −0.29 | +9.40 | +12.01 | +11.93 | **ships** (`textocr-val` −0.37) |
| Medium α 0.3 | `gate-ja`/`val3` −0.20 | +7.17 | +8.25 | +8.23 | passes, smaller gain |

The photo gain costs Japanese UI text first: `gate-ja` is the set that limits α.

## Final results

**Final results** (line accuracy, %; stock Lite is the shipped `rec-main`; stock Medium is PP-OCRv6_medium with the added Vietnamese rows switched off):

| Set | Kind | Stock small | **Lite** | Stock medium | **Medium** |
|---|---|---|---|---|---|
| `val` | screen, vi and mixed | 51.47 | 97.67 | 52.67 | 97.57 |
| `eval-fonts` | screen, held-out fonts | 19.80 | 92.65 | 20.48 | 93.38 |
| `eval-text` | screen, held-out text | 20.93 | 94.35 | 21.51 | 95.23 |
| `gate-en` | screen, English | 91.34 | 97.07 | 91.59 | 97.78 |
| `gate-zh` | screen, Chinese | 86.20 | 98.63 | 86.74 | 99.19 |
| `gate-ja` | screen, Japanese | 50.21 | 94.00 | 54.87 | 93.56 |
| `val3` | screen text on photos | 54.76 | 87.11 | 56.33 | 90.65 |
| `vintext-dev` | real photos, Vietnamese | 42.93 | 52.10 | 42.27 | 53.87 |
| `textocr-val` | real photos, English | 55.13 | 54.37 | 57.87 | 57.83 |
| `jawild-dev` | real signs, Japanese | 58.65 | 49.12 | 60.10 | 53.55 |
| `bctr-dev` | real photos, Chinese | 62.60 | 24.73 | 67.40 | 29.70 |
| `mlt-latin` | MLT 2019, Latin | 81.43 | 78.60 | 82.27 | 80.47 |
| `mlt-zh` | MLT 2019, Chinese | 72.08 | 36.88 | 73.49 | 42.90 |
| `mlt-ja` | MLT 2019, Japanese | 52.73 | 46.73 | 55.43 | 52.33 |
| `photo-check` | synthetic photo text, zh/ja | 72.54 | 60.43 | 74.68 | 63.09 |

- **Screen text:** both finals are far above stock.
- **Photo text:** Vietnamese is above stock; English is at stock (Medium) or slightly below (Lite). Japanese and above all Chinese scene text stay below stock.
- **Lite vs Medium:** Medium is ahead on almost every set; Lite is ahead only on `gate-ja` and `val`.
- **Stock Medium column:** the first stock Medium run scored 11% on English. The added Vietnamese rows of its anchor checkpoint are untrained but not suppressed, so accented look-alikes won over plain letters ("status code" read as "stầtứs cợdẹ"). Setting the CTC bias of rows 18709-18796 to −10⁴ gives the published model's behaviour (English 91.6%).

**Ship rule** (unchanged): a v3 model ships only if every screen set stays within 0.5 points of v2 and the real-photo sets improve. If the final v3 misses the screen rule, a WiSE blend of v3 and v2 is tried first. Otherwise 0.4.5-beta keeps Lite v2-A and Medium v2 under the trade-off in [Verdict: what failed, and the trade-off for 0.4.5-beta](../training-notes.md#verdict-what-failed-and-the-trade-off-for-045-beta).
