# Embedding 1.0: training record

Goal, data, gates and all five training runs of BetterRecall Embedding 1.0. Run 4 is the published one. Short version: [1.0.md](1.0.md).

In the sections up to "Gates and first results", "pending" and "none" describe the state after the first run, whose result was lost. The later runs fill these gaps. Scripts named without a path are not in this repository.

## Goal and method

**Goal:**
- A screenshot of an app showing a lion photo should embed as "a screen showing a lion photo", not as wildlife photography.
- Content must stay searchable: a query for "lion" still finds that screen.
- Screen types learned: photo viewer, video player (web and desktop), code editor, terminal, browser, chat, document, spreadsheet, file explorer, settings, game HUD, email, desktop.

**Method:**
- Sentence Transformers 6.3, `CachedMultipleNegativesRankingLoss` wrapped in `MatryoshkaLoss` (768/512/256/128), with hard negatives.
- **LoRA on the vision tower only** (`^vision_tower\.`, 113 Linear layers, rank 16, 4.5M trainable parameters). The language model and token table stay frozen.
  - Image soft tokens pass through the frozen language model, so the vision side learns to place screenshots where the existing text side already understands "screenshot of …".
  - Every text-only input embeds exactly as before. Verified: fp32 cosine 1.0 between base and fine-tuned text vectors.
  - The OCR text, transcripts and queries already in the index keep their vectors.
- LoRA is merged after training, so the architecture and the existing export path (`Scripts/models/export_embeddinggemma2.py`) are unchanged.
- Image soft tokens in training: run1 used 140 (280 did not fit next to the OCR runs). Run2 and run3 used 280, the processor default (logged as `image soft tokens 280`; neither script sets the budget). The 140 and 280 evals are in [Run 2](#run-2).
- Prompts follow the worker: queries use `task: search result | query: {text}`; images are documents without a prompt.

**BetterRecall Embedding Lite:**
- Built from the fine-tuned full export by `Scripts/models/export_lite.py`, unchanged.
- Text tower only, mixed int8 (dynamic int8, per-channel, MLP `down_proj` kept in fp32), `variant: text-int8-mixed`.
- Same `id`/`revision` as the full model.
- Because the text side is frozen, its vectors are identical to the current Lite's.

**Re-embed:** the fine-tune changes the image vectors, so the full model gets a new `revision`, and stored image vectors must be re-embedded once.

## Data

| Source | Licence | Role | Rows built |
|---|---|---|---|
| Synthetic screenshots (Playwright, 13 screen types, Windows 11 light/dark, windowed or maximised, taskbar, vi/en captions and queries) | ours; content from the rows below | main signal | 70k+ rendered (capped at 100k); 39k plain + 31k hard-negative pairs |
| OpenImages photos + Localized Narratives captions | CC BY 2.0 / 4.0 | raw-photo hard negatives (photo caption → raw photo, not its screenshot) and general replay | 40k photos; 22.8k reverse hard negatives; 18k replay |
| AgentNet (Windows/macOS desktop trajectories) | MIT | real desktop screenshots; captions from each step's screen description or the task text | 50,536 images extracted from 124 GB; 2,560 held out |
| Screen2Words (RICO) | CC BY 4.0 | mobile app screens with summaries | 15.7k train, 2k eval |
| GUI-360 (Office apps) | MIT | real Word/Excel/PowerPoint | downloaded; not yet used |

**Hard-negative design:** each photo X yields a screenshot S(X) that shows it.
- Query "screenshot of … X": S(X) positive, X negative.
- X's own caption: X positive, S(X) negative.
- The bare content query ("lion") is not contrasted, so content recall stays.

**Held-out rule:** 5% of photos (crc32 of the id) and 5% of AgentNet tasks never enter training. The eval screenshots use their own seed and only held-out photos.

**Not used:**
- UGround (non-commercial, share-alike), Mind2Web (research only), ChartQA (GPL).
- WebUI, raw RICO, AITW and ScaleCUA until their licences are confirmed.

## Gates and first results

| Test | Metric | Gate | Base (280 tokens) |
|---|---|---|---|
| Screen vs photo: "screenshot of … X" ranks S(X) above X | % of 1,326 held-out pairs | ≥ 95 | 98.04 |
| Screen vs photo: X's caption ranks X above S(X) | % | ≥ 95 | **74.13**: the problem the fine-tune fixes |
| Synthetic screenshot retrieval, en / vi captions | text→image R@1 | ≥ base + 15 | 42.27 / 36.73 |
| Synthetic screenshot retrieval | R@10 | - | 61.43 |
| Content-only query finds the screenshot | R@10 | ≥ base − 1 | 51.89 |
| Mobile screens (Screen2Words) | R@10 | ≥ base + 5 | 55.2 |
| Real desktops (AgentNet held-out) | R@10 | ≥ base + 5 | pending |
| General photo retrieval (XM3600 en / vi) | R@1 | ≥ base − 3 | pending (first run read mismatched caption files; fixed) |
| Text side unchanged | fp32 cosine vs base | 1.0 | 1.0 |
| Export parity, each graph and budget | cosine vs PyTorch | ≥ 0.999 (NPU ≥ 0.995) | pending |

**Fine-tuned model results: none.** Run1 trained on Colab, but its checkpoints and merged model sat on the runtime's local disk and were lost when the runtime was reset ([Compute and incidents](../training-notes.md#compute-and-incidents)). Run2 is prepared ([Run 2](#run-2)).

**Gates added for run2:**
- `docci_r1` / `docci_r10`: DOCCI test photos (2,000) retrieved from the first sentence of their description; a stock-photo gate, ≥ base − 3 (relaxed 2026-12-04, like XM3600).
- Per-category breakdowns, to check that "what is on screen" retrieval works for every kind of content and not only for photo subjects like the lion example:
  - `content_r10_by_genre` and `content_r10_by_subject`: the photo content query per app type and per photo subject (animal, person, food, vehicle, building, nature, other);
  - `synth_r1_by_genre`;
  - `content_all_r10` and its per-genre table: the content of any screen type (a code file name, an email or document title, a settings page, a photo) finds its screenshot.
- Rule for the breakdowns: no bucket with at least 50 samples may fall more than 3 points below base.

## Run 2

**Embedding run2** (same session):
- Checkpoints on Drive every 25 steps, with resume.
- **Distillation fixed:** `1 − cos(student, frozen base)` with weight 1.0 on 20k replay photos. Run1's planned `MSELoss` on normalised 768-dim vectors gives about 3e-4 per 0.1 cosine drop, so next to the ranking loss it did nothing.
- **New `train_content` set:** for every screenshot that contains a photo, its content query ("a lion …") is a positive for that screenshot. Before, those screenshots appeared only in hard-negative rows, one of which pushes the screenshot away from the photo's caption.
- DOCCI stock photos (14.8k) in the replay set.
- 100k new synthetic screenshots, 21.5k real AgentNet desktop screenshots, Screen2Words.
- Vision-only LoRA as before, so the text side and Embedding Lite are unchanged.
- **Gates:** bare-photo retrieval (XM3600, DOCCI) relaxed to base − 3, because BetterRecall never queries bare photos. Content-in-screenshot recall (`content_r10` and its per-app and per-subject buckets) and the screenshot gates stay strict.
- **After training:** a local strength sweep, base + α × (run2 − base) for α from 0 to 1, picks the largest α that passes every gate.
- **Status:**
  - The smoke test passed on the fourth try. Before the first step, the run embeds the 20k distillation photos with the frozen base model. That takes 20+ minutes on the shared GPU and about 74 GB of host RAM, because all photos are decoded first. The targets are cached on Drive, so a restart skips it.
  - The first full start ran out of GPU memory at step 1 (CachedMNRL mini-batch 16 next to the two OCR runs) and was relaunched with mini-batch 8.
  - Once Medium had stopped, a watcher restarted the run from its next checkpoint with the whole GPU: memory cap 0.92, mini-batch 16, 10 data workers. The run proved compute-bound at 45-60 s per step.
  - 420 steps did not fit the remaining units, so the schedule was cut to 260 at the step-50 checkpoint. The cosine schedule jumps slightly at that restart.
  - The automatic `STOP` at 13:30 UTC saved step 219 (of 260; learning rate near 7% of peak). The merged model is on Drive (`emb/run2/merged`); the A100 eval finished at 13:50 UTC and the runtime was released.

## Run 2 results

**Run2 results** (held-out sets; recall %; `emb/out/base2.json`, `run2.json`):

| Metric | Base | Run2 | Δ |
|---|---|---|---|
| Screenshot ↔ text pairs (`pair_screen`) | 96.30 | 98.57 | +2.27 |
| Photo ↔ text pairs (`pair_photo`) | 76.45 | 95.25 | +18.80 |
| Synthetic screens R@1 / R@10 | 50.90 / 70.77 | 58.37 / 76.77 | +7.47 / +6.00 |
| Synthetic screens R@1, Vietnamese captions | 41.43 | 47.83 | +6.40 |
| Content in screenshot R@10 (photo screens / all genres) | 76.23 / 65.33 | 79.55 / 68.33 | +3.32 / +3.00 |
| DOCCI stock photos R@10 | 94.20 | 95.00 | +0.80 |
| AgentNet real desktops R@10 | 78.93 | 78.27 | −0.66 |
| Screen2Words (mobile) R@10 | 55.20 | 57.10 | +1.90 |
| XM3600 R@1 en / vi | 71.40 / 81.40 | 73.50 / 83.20 | +2.10 / +1.80 |
| Text embeddings vs base (cosine) | 1.0 | 1.0 | unchanged |

- Weak genres (synthetic R@1): file explorer 0.6, terminal 1.5, settings 9.7, spreadsheet 18.9. They are just as low for the base model: these screens look alike, so the captions rarely identify one screen.
- The `pair_screen` gate (≥ 95) passes; the synthetic R@1 gate (≥ base + 15) does not (+7.5).

## Run 3

**Embedding run3** (2026-12-04 evening, second Colab account, 240 units):
- **Recipe:** start from run2's merged model with a fresh vision LoRA (rank 16), LR 5e-5 (half of run2), 420 steps, so about 640 steps in total. The distillation targets stay those of the untouched base (copied from run2), so photo replay still pulls toward the base. Text tower frozen.
- **New real data** (MIT; `emb/build_real3.py`):
  - AgentNet Ubuntu (xlangai): about 18k screens, up to four steps per task, captioned with the annotator's screen observation, plus the task text as a query variant. It covers terminal, file manager, settings, LibreOffice and browsers.
  - GUI-360 grounding (Microsoft): about 12k Excel, Word and PowerPoint screens, captioned with the app and the agent's description of the step.
  - Both are repeated twice, so they make up about 20% of the samples. About 6% of tasks are held out by task id for two new eval sets (`an_ubuntu_r10`, `gui360_r10`).
- **Runtime:** no A100 was free ("Service Unavailable" for half an hour), so the run uses a **G4**. That is an RTX PRO 6000 Blackwell with 96 GB of VRAM, 48 vCPUs, 176 GB of RAM and a 236 GB disk, at 12.35 units/hour.
- **Stages** (`colab_run3.sh`): run2's setup and data build, real data, smoke test, train (checkpoint every 25 steps, resumes), then eval of base, run2 and run3 on the same sets.
- **Drive access from the second account:**
  - The shared project folder is reached through a shortcut. A bind mount, a tmpfs and a symlink make it appear at the usual path on the runtime only.
  - Writes into the shared folder vanish within a minute, so every output goes to `BetterRecall-run3/` in that account's own Drive: logs, checkpoints, the real-data tar and the eval files.
- **Control from the PC:**
  - Google's Colab CLI (`google-colab-cli` 0.8.0, `uv tool install`) runs in WSL Ubuntu 24.04, because the CLI does not support Windows.
  - Each account needs a wrapper with its own `HOME`, because CLI 0.8.0 has no logout.
  - `colab ssh` returns HTTP 403 on this plan, so jobs run through `colab exec` (`nohup`) and files go up with `colab upload`.
  - A 10-minute keepalive checks progress.
- **Run:** training 17:12-20:29 UTC (420 steps, 22-40 s/step, checkpoint every 25), then the eval of all three; the runtime was then stopped. Total cost about 52 units.
- **Output:** `BetterRecall-run3/run3/merged` in the second account's Drive is a full model (run2 and run3 adapters both merged; `model.safetensors`). Run2's `emb/run2/merged` turned out to hold only the adapter; its eval loaded base + adapter, so run2's numbers stand.

## Run 3 results

**Run3 results** (held-out sets, recall %; `BetterRecall-run3/out/{base3,run2b,run3}.json`, copies in the shared folder's `emb/out-run3/`):

| Metric | Base | Run2 | Run3 | Run3 vs run2 |
|---|---|---|---|---|
| Screenshot ↔ text pairs (`pair_screen`) | 96.60 | 98.64 | **98.79** | +0.15 |
| Photo ↔ text pairs (`pair_photo`) | 76.00 | 95.09 | **96.30** | +1.21 |
| Synthetic screens R@1 / R@10 | 51.00 / 70.73 | 58.47 / 77.00 | **59.47 / 77.97** | +1.00 / +0.97 |
| Synthetic screens R@1, Vietnamese captions | 41.60 | 47.87 | **49.13** | +1.26 |
| GUI-360 Office screens R@10 (new, held out) | 27.25 | 19.25 | **30.00** | +10.75 |
| AgentNet Ubuntu screens R@10 (new, held out) | 86.97 | 85.75 | **87.32** | +1.57 |
| Content in screenshot R@10 (photo screens / all genres) | 75.92 / 65.33 | **79.55 / 68.27** | 77.74 / 67.80 | −1.81 / −0.47 |
| DOCCI stock photos R@10 | 94.25 | **95.05** | 94.90 | −0.15 |
| AgentNet real desktops R@10 | **79.00** | 78.33 | 77.93 | −0.40 |
| Screen2Words (mobile) R@10 | 55.65 | 57.10 | **57.30** | +0.20 |
| XM3600 R@1 en / vi | 71.40 / 80.90 | 73.90 / 83.20 | **74.20 / 84.00** | +0.30 / +0.80 |
| Text embeddings vs base (cosine) | 1.0 | 1.0 | 1.0 | unchanged |

- Run2 had made Office screens worse than base (27.25 → 19.25); the real Office and Ubuntu screens bring it back above base.
- Per genre: spreadsheet R@1 18.88 → 23.78 and content R@10 31.47 → 40.56; code editor, photo viewer, game and video player gain too. Content-in-screenshot loses on desktop (83.33 → 73.68), photo viewer (75.09 → 69.40) and chat (84.38 → 81.25). File explorer, terminal and settings stay near zero at R@1 for all three models.
- Gates: `pair_screen` ≥ 95 passes; synthetic R@1 ≥ base + 15 still fails (+8.47).
- **Pick (maintainer, 2026-12-05): run3**, for the gains on real screens and most other sets, accepting −1.8 on content in photo-style screenshots.

## Run 3 at 140 and 280 image tokens

**Run3 at 140 and 280 image tokens** (2026-12-05, Colab G4, second account, about 45 min and 10 units; `emb/eval3.sh`, results in the shared folder's `emb/out3/`):
- The run3 eval above used `eval_emb2.py`'s default budget, 280. The worker's middle budget is 140, so all three models were scored again at both budgets on the same held-out sets, rebuilt from Drive (`prep_eval_colab.py`, an eval-only copy of `build_data.py`).
- The 280 column reproduces the earlier Colab numbers exactly, except AgentNet: here its queries always use the screen description, while the training-time build sometimes used the task text.
- A local run on the RX 6600 (exported ONNX graphs on DirectML, checked against sentence-transformers: image cosine ≥ 0.9999, text 1.0) was stopped for this: at about 0.4 s per item it would have taken most of a day.

| Metric (recall %) | Base 140 | Run2 140 | Run3 140 | Base 280 | Run2 280 | Run3 280 |
|---|---|---|---|---|---|---|
| Screenshot ↔ text pairs | 94.64 | 98.94 | **99.09** | 96.60 | 98.64 | **98.79** |
| Photo ↔ text pairs | 70.26 | 81.51 | **83.70** | 76.00 | 95.09 | **96.30** |
| Synthetic screens R@1 | 41.30 | 46.20 | **48.50** | 51.00 | 58.47 | **59.47** |
| Synthetic screens R@10 | 60.37 | 67.23 | **69.47** | 70.73 | 77.00 | **77.97** |
| Synthetic screens R@1, Vietnamese | 31.90 | 36.60 | **37.70** | 41.60 | 47.87 | **49.13** |
| Content in screenshot R@10 (photo screens) | 75.32 | 78.26 | **79.40** | 75.92 | **79.55** | 77.74 |
| Content in screenshot R@10 (all genres) | 59.70 | 62.20 | **63.47** | 65.33 | **68.27** | 67.80 |
| DOCCI stock photos R@10 | 94.80 | **95.00** | 94.95 | 94.25 | **95.05** | 94.90 |
| AgentNet real desktops R@10 | **80.33** | 77.20 | 76.67 | **86.07** | 84.93 | 84.80 |
| Screen2Words (mobile) R@10 | 54.90 | 54.90 | **55.20** | 55.65 | 57.10 | **57.30** |
| AgentNet Ubuntu R@10 | **78.19** | 71.85 | 76.37 | 86.97 | 85.75 | **87.32** |
| GUI-360 Office R@10 | **22.62** | 18.00 | 22.00 | 27.25 | 19.25 | **30.00** |
| XM3600 R@1 en / vi | 73.0 / 82.6 | **75.0 / 84.3** | **75.0** / 84.1 | 71.4 / 80.9 | 73.9 / 83.2 | **74.2 / 84.0** |
| Text vs base (cosine, min) | 1.0 | 1.0 | 1.0 | 1.0 | 1.0 | 1.0 |

- At 140, run3 is still the best fine-tune: it leads on pairs, synthetic screens, content and XM3600, and it recovers most of run2's loss on real desktops (Ubuntu 71.85 → 76.37, Office 18.00 → 22.00).
- At 140, real desktop screens stay slightly below base (AgentNet −3.7, Ubuntu −1.8, Office −0.6). At 280 run3 beats base on Ubuntu and Office. High-resolution desktop screens lose detail at 140 for every model.
- Photo ↔ text pairs gain much less at 140 than at 280 (+13 vs +20 over base).

## Run 4

**Run4: mixed-budget continuation** (maintainer, 2026-12-05; ran on a G4 the same day, results below):
- **Goal:** keep run3's results at 280 image tokens and get above base at 70 and 140.
- **Why:** run2 and run3 trained at 280 only ([Goal and method](#goal-and-method)), and at 140 run3 stays slightly below base on real desktop screens.
- **Recipe** (`emb/make_train_emb4.py`, `emb/run4.sh`; every run4, eval and int8 script named here is in the shared folder's `emb/`): continue run3's merged model with a fresh vision LoRA, 360 steps, LR 3e-5, same data as run3. Each collated batch picks its image budget at random: 70 (35%), 140 (40%), 280 (25%), via a patch on the image processor's `preprocess`. Photo-replay distillation targets come from the untouched base at all three budgets, and the loss uses the slice matching the batch's budget (read from the padded patch count). `check_mixed.py` verifies the patch (every encode must equal a fixed-budget encode) before a 3-step smoke run.
- **Eval:** base, run3 and run4 at 70, 140 and 280. `pick4.py` takes run4 only if it is ≥ base on every metric at 70 and 140 (photo sets ≥ base − 1) and within 0.5 of run3 at 280 (1.0 on the Ubuntu and Office sets); otherwise run3. The reasons are written to `pick.json`.
- **Mixed-budget index check** (needed because the app's Automatic image detail can switch budget without re-embedding old screens): `mixed_eval.py` encodes every eval image at 70, 140 and 280 and scores indexes that mix budgets per image (half 70 / half 280, half 70 / half 140, half 140 / half 280, thirds) against all-70, all-140 and all-280, for base, run3 and run4. A large drop would mean the app must re-embed on a budget switch.
- **int8 of the pick** (`int8.sh`): export to OpenVINO IR with the repo exporters, then NNCF MIXED post-training int8 with the MLP `down_proj` layers kept in float (`emb_quant.py --ignore-re down_proj`). On the base model this kept cosine vs fp32 ≥ 0.994 on text and every image budget, and the golden self-test passed on CPU, iGPU and NPU. Calibration uses training-side screens and photos (`make_qdata_colab.py`); the earlier calibration set came from the eval pairs. `eval_ov.py` scores fp32 against int8 on the OpenVINO CPU path at 70, 140 and 280. The int8 graphs go to the shared folder as one tar.
- **Colab access:** G4 requests on the second account returned "Service Unavailable" for hours; a 4-hour retry loop got one at 11:03. Mounting Drive needs a sign-in by hand each time, so the run waited for it.
- **Host memory:** the first try was killed at step 33 by the runtime's memory cgroup: one data-loader worker reached 77 GB. With 4 workers instead of 10, resumed from checkpoint 25, host memory stayed at 35-54 GB.

## Run 4 results

**Run4 results** (PyTorch bf16, recall %; `BetterRecall-run3/out5/`):

| Metric | Base 70 | Run3 70 | Run4 70 | Base 140 | Run3 140 | Run4 140 | Base 280 | Run3 280 | Run4 280 |
|---|---|---|---|---|---|---|---|---|---|
| pair_photo | 61.21 | 77.96 | 89.13 | 70.26 | 83.70 | 89.96 | 76.00 | 96.30 | 96.68 |
| synth R@1 | 31.53 | 35.53 | 40.33 | 41.30 | 48.50 | 50.27 | 51.00 | 59.47 | 59.63 |
| synth_vi R@1 | 24.50 | 25.60 | 31.07 | 31.90 | 37.70 | 40.43 | 41.60 | 49.13 | 49.10 |
| content_all R@10 | 52.40 | 53.90 | 56.57 | 59.70 | 63.47 | 63.80 | 65.33 | 67.80 | 68.53 |
| AgentNet R@10 | 71.27 | 64.47 | 65.53 | 80.33 | 76.67 | 77.47 | 86.07 | 84.80 | 84.73 |
| AN-Ubuntu R@10 | 58.38 | 54.82 | 58.47 | 78.19 | 76.37 | 78.02 | 86.97 | 87.32 | 87.32 |
| GUI-360 R@10 | 14.75 | 13.25 | 16.12 | 22.62 | 22.00 | 24.62 | 27.25 | 30.00 | 31.62 |
| XM3600 R@1 vi | 84.40 | 83.50 | 85.30 | 82.60 | 84.10 | 85.70 | 80.90 | 84.00 | 84.10 |

- Run4 misses the goal on three checks: AgentNet at 70 (−5.7 vs base) and 140 (−2.9), AN-Ubuntu at 140 (−0.17). Everything else at 70 and 140 is above base, and 280 holds run3.
- **Mixed-budget index:** mixes land between the pure-budget scores for every model, with no collapse. Run4 synth R@1: all-70 40.3, half 70/half 280 48.6, all-280 59.7. The app does not need to re-embed when the budget changes.

## Run 5

**Run5: cross-budget self-distillation** (the maintainer approved an automatic run5 if run4 missed, with a different method):
- Teacher: frozen run3 at 280 tokens for screens (frozen base for AgentNet, where base scores higher). 40k screen images (synthetic, AgentNet, AN-Ubuntu, GUI-360), repeated twice, with label = the teacher's 280-token embedding; the student sees each batch at a random budget (70: 40%, 140: 40%, 280: 20%), loss `1 − cos` with weight 1.5. Photo distillation and retrieval losses as run4. `make_train_emb5.py`, `after4.sh`.
- The first start built its targets in the training process and grew to 90 GB plus 72 GB per worker; restarted in a fresh process from the cached targets at about 50 GB.
- **Result:** run5 misses only AgentNet (65.67 at 70, 77.67 at 140) and fixes AN-Ubuntu at 140 (78.28). Every other metric is within about 1 point of run4.
- **AgentNet:** the drop already exists in run3 (64.5 at 70); neither continuation recovered more than about 1 point, even with base as the teacher on those screens. The likely cause is the caption style of the AgentNet training rows versus the eval anchors, not the budget.

## The pick

**Pick:** no run met the goal, so the maintainer's rule applies: ship the best by full-precision mean over every metric at 70/140/280 (`best.py`). Run4 69.85, run5 69.77, run3 68.19 → **run4**. App export manifest `revision` `1b1bd175ea6bde4a4140be6404cb4b4af9122aa3`.

## int8 with OpenVINO

**int8** (OpenVINO NNCF MIXED, `down_proj` in float): cosine vs fp32 mean 0.995-0.998 on every image budget, text ≥ 0.997. Run3 int8 retrieval matches its PyTorch numbers within 0.5. The fp32 OpenVINO IR scored far below PyTorch at 70 and 280 (not at 140) in `eval_ov.py`, while its int8 and the fp32 text graph (cosine 1.0 vs PyTorch on 8,000 texts) are fine: the fp32 vision IR path at those budgets needs a check on the PC before fp32 IR ships. Text graph int8 vs fp32 (OpenVINO): retrieval within 0.5, cosine mean 0.9994, min 0.985.

## The published package

**HF package** (BetterRecall-Embedding-1.0, ONNX only):
- `full/{fp32,fp16,int8}` (`text.onnx` + one `vision.onnx` for all budgets) and `lite/{fp32,fp16,int8}` (text only), each with the token table, tokenizer and manifest.
- **fp16:** fp16 compute fails (EmbeddingGemma 2 activations reach about 2.2 million: vision NaN, text cosine 0.95, even with every overflowing node kept fp32). The shipped fp16 stores weights in fp16 and computes in fp32: cosine 1.0 text, 0.99999 vision, half the size, no speed-up (`fix_fp16.py`).
- **int8:** ONNX Runtime dynamic int8, per-channel, `down_proj` kept fp32 (the repo Lite recipe, also applied to vision). Vision min cosine vs fp32 0.970.
- **Eval** (ONNX Runtime): fp32 and fp16 match PyTorch within about 0.4 on every metric at 140. int8 vs fp32 on the same 1,000 rows per set: within 1 point except pair_photo −2.0 and content R@10 −1.4. Lite text → text retrieval: fp16 equal to fp32, int8 within 0.7; text cosine int8 mean 0.9985, min 0.983.
- Published 2026-12-05 with the maintainer's OK: `Celarvel/BetterRecall-Embedding-1.0` (public then, not reachable on 2026-12-26; commit `cce215b`; README + banner, `full/` and `lite/`; eval files kept local).
- Colab cost: about 128 units for run4, run5, int8, the package and its evals.

## Run 3 export

**Run3 export** (2026-12-05, on the PC):
- The second account can now write to the shared folder (its writes did land before too; only its own view of the folder hid them). The merged weights were copied to `emb/run3/merged`, the small files fetched with `colab download`, and the run3 folder was deleted from the second account's Drive.
- `emb/export_ft.py` runs the repo's unchanged exporters (`export_embeddinggemma2.py`, `export_onnx.py`, `export_lite.py`) in a CPU venv (torch 2.15, transformers 5.26, sentence-transformers 6.3, OpenVINO 2026.5, ONNX Runtime 1.32).
- Manifest `id` `Celarvel/BetterRecall-Embedding-1.0`, `revision` `299376ee1eeb4aaaaa1842331cac9bf17d0452ca` (first 40 hex of the SHA-256 of `model.safetensors`).
- Checks: every IR graph on OpenVINO CPU vs PyTorch, cosine ≥ 0.999999, no NaN; every ONNX graph (text, vision at 70/140/280 on four frame sizes) cosine 1.000000; Lite gate min 0.9951, mean 0.9981, same top hit as Full on every query.
- The text tower is unchanged: the new `text.onnx` gives the same output as the shipped one (max difference 0), and the token table is byte-identical. Only image vectors change, so only stored image vectors need a re-embed.
