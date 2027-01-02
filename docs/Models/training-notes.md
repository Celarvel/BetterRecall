# Training notes for all models

Names, decisions, precision variants, hardware fallback, compute and incidents, the verdict on the first round and the plans that came out of it. Except for the next section, this page is a record of December 2026, kept as it was written at that time. Where a later result changed something, the notes in the section "What changed later" win.

The models themselves: [SUMMARY.md](SUMMARY.md).

## What changed later

| The record says | What holds |
|---|---|
| NER: ft4 is the pick to ship | ft5 shipped as BetterRecall NER 1.0. The hashes in the app's model list are those of ft5 ([NER](NER/README.md)) |
| Embedding: run 3 is the pick | Run 4 is what was published as Embedding 1.0 ([record](Embedding/training-record.md#the-pick)) |
| Medium OCR has no approved int8 | Plain int8 was accepted later the same day and ships ([int8](OCR/int8.md)) |
| Every int8 is made with quantization-aware training | That failed. Every shipped int8 is made after training |
| `BetterRecall-NSFW-Filter-1.0`, a detector made from NudeNet | Dropped for one classifier, `Celarvel-NSFW-Filter-1.0` ([NSFW](NSFW/README.md)) |
| A second fine-tune for photos in all languages | Done in [OCR 2.0](OCR/ocr-2.0.md) and [OCR 2.0 Lite](OCR/ocr-2.0-lite.md), except for Chinese photos |
| "No images of minors were used" (cards of Filter 1.0 and Embedding 1.1) | Stands for those versions. The larger 1.1 filter set has its own wording: files whose labels, tags, titles or categories point to children were filtered out. This relies on those records, so children may still appear in some ordinary safe photos |

## State on 2026-12-04

Written 2026-12-03, updated 2026-12-05. This was the working record for the models fine-tuned for 0.4.5-beta (OCR, embedding, NER, NSFW): every decision, the quality gates, the data, how each run went, the precision variants, the hardware fallback work, and every test result measured so far. Items still running are marked **pending**. The original OCR plan is in [v0.4.5-vi-ocr-plan.md](../versions/plan/v0.4.5-vi-ocr-plan.md); the gates here replace its gates and scope.

**Status (2026-12-04, evening):**
- **OCR v3 is final and published.** BetterRecall-OCR-1.0-Lite (a 0.3 blend toward v3) and BetterRecall-OCR-1.0 (Medium, a 0.4 blend) keep every screen set within 0.5 points of v2 and win back part of the real-photo loss. Both are public on Hugging Face with fp32 and fp16 files ([The v3 run](OCR/training-record.md#the-v3-run)).
- **Photo text is still below stock**, mostly Chinese scene text; this trade-off is accepted for 0.4.5-beta ([Verdict: what failed, and the trade-off for 0.4.5-beta](#verdict-what-failed-and-the-trade-off-for-045-beta)).
- **int8:** the Lite post-training mixed variant G is published as `rec-int8.onnx` (6.3 MB). Screen text is within about 0.5 points of fp32, except Japanese UI at −1.3; photo text loses up to 2.6. Quantization-aware training failed twice. Medium has no approved int8 yet ([Export, precision variants, quantization](OCR/int8.md#export-precision-variants-quantization)).
- **Embedding:** run2 is done (stopped at step 219 of 260; better than base on every screenshot metric; [Run 2](Embedding/training-record.md#run-2)). Run3 (run2 + 420 steps with real Ubuntu and Office screenshots, on a Colab G4) is done and is the pick: it beats run2 on most sets and fixes run2's drop on Office screens ([Run 2](Embedding/training-record.md#run-2)). The embedding ships in 0.4.5 part 3.
- **NER:** ft4 is the pick to ship, covering every redaction category ([Status on 2026-12-05](NER/training-record.md#status-on-2026-12-05)). **NSFW:** merge plan and prototype, detector training running ([How this plan started](NSFW/first-plan.md#how-this-plan-started)).
- **Next fine-tunes run on rented cloud GPUs** ([Second fine-tune (plan)](#second-fine-tune-plan)).

## Names and first publication

| Published name | Base model | Licence of base | What changes in the app |
|---|---|---|---|
| **BetterRecall-OCR-1.0-Lite** | PaddleOCR PP-OCRv6_small rec (SVTR_LCNet, CTC + NRTR heads) | Apache 2.0 | replaces `rec-main` (about 21 MB fp32) |
| **BetterRecall-OCR-1.0** | PaddleOCR PP-OCRv6_medium rec | Apache 2.0 | larger OCR option (about 77 MB fp32, 38 MB fp16) |
| **BetterRecall Embedding** | google/embeddinggemma-2 (740M, text + vision towers) | Apache 2.0 | image vectors become screenshot-aware |
| **BetterRecall Embedding Lite** | same checkpoint, text tower only | Apache 2.0 | same architecture as today's `embeddinggemma-2-lite` |

- **Model cards:** each one names its base model, for example "fine-tuned from PaddleOCR PP-OCRv6_small" and "a fine-tune of google/embeddinggemma-2".
- **Uploads:** only after the maintainer confirms the benchmark. No AI agent handles access tokens.
- **Published (2026-12-04, public, org Celarvel):**
  - [Celarvel/BetterRecall-OCR-1.0-Lite](https://huggingface.co/Celarvel/BetterRecall-OCR-1.0-Lite)
  - [Celarvel/BetterRecall-OCR-1.0](https://huggingface.co/Celarvel/BetterRecall-OCR-1.0)
  - **Each repo holds:** the model card (purpose, trade-off, an eval table with stock, Lite and Medium side by side, training data and credits), a banner, `rec-fp32.onnx`, `rec-fp16.onnx`, the Paddle inference model and `dict-vi.txt`.
  - **Repo metadata:** each repo is tagged as a fine-tune of `PaddlePaddle/PP-OCRv6_small_rec` or `PaddlePaddle/PP-OCRv6_medium_rec`, with 27 languages.

## Decision log

| When (2026-12-03 unless dated) | Decision |
|---|---|
| morning | English and every Latin-script language must also reach the gates, not only Vietnamese |
| morning | After training: benchmark against the shipped models; upload only after the maintainer confirms. The models are named "BetterRecall OCR" and state that they are fine-tuned from PaddleOCR |
| ~17:00 | All training moves to Colab (A100 80 GB). The local T2 run is stopped and its checkpoints kept |
| ~17:30 | Two OCR models: **Lite** = small model, continued from T2, trained in fp16 AMP. **OCR** = medium model, fine-tuned the same way, then int8 mixed precision. The benchmark decides which one is the default |
| ~17:30 | OCR line gates: every language ≥ 90%; Vietnamese and every Latin-script language ≥ 95%. Word gates: Latin ≥ 99.5%, all others ≥ 99% |
| ~17:30 | Improve the training set and add anti-overfitting data; Colab has the disk space for it |
| ~17:45 | Training data must include images, not only rendered text: text on real photos, for every language, for both models |
| ~17:50 | Real Windows fonts may be copied to Colab for rendering |
| ~18:00 | New model: **BetterRecall Embedding**, a screenshot-aware fine-tune of EmbeddingGemma 2. A full-screen screenshot of a lion photo must not embed like wildlife photography. Covers code editors, video players and other screen types, using public datasets |
| ~18:20 | **BetterRecall Embedding Lite** keeps the architecture of today's `embeddinggemma-2-lite` |
| ~18:30 | Download all data straight into Colab, with no sync through the PC. The 368 GB Colab local-scratch disk holds the bulk data |
| ~19:15 | New real-photo set (multilingual scene text): every language ≥ 90% per line, Latin-script ≥ 95% per line |
| ~19:30 | Every quantization is **mixed precision plus quantization-aware training** |
| ~19:40 | Every fine-tuned model ships in **both fp16 and int8**. Tests plus a hardware check on each PC decide which file runs. The UI needs a banner explaining that fp16 is not higher quality than int8 |
| ~19:50 | Fallback work must cover all x64 hardware: PCs without an NPU, without a dGPU, AMD and NVIDIA GPUs, older CPUs. **ARM is unsupported for now** |
| ~19:55 | Ryzen AI NPU support is separate work; it was then moved out of 0.4.5-beta |
| ~19:45 | `REPORT.md` lists, for each shipped file, its precision, SHA-256 and the gate results measured on that file |
| ~21:00 | When every fine-tune is done and verified, end the Colab runtime (`runtime.unassign()`) and hand over to the app work |
| 12-04 | Research-licensed real zh/ja photo data may be used for training (BCTR scene crops). **Withdrawn later the same day**, see below |
| 12-04 | Colab paused; run the robustness work (L2-SP, WiSE-FT, real data) unattended on the two local GPUs |
| 12-04 | New training data goes straight to Google Drive, prepared on the PC so the A100 can start at once |
| 12-04 | Spend the remaining ~87 Colab units on one A100 session: embedding run2, Lite v3 and Medium v3 in parallel, checkpoints on Drive, `runtime.unassign()` at the end |
| 12-04 | Loose training files move off Drive to a local disk, so only the tars upload |
| 12-04 | The fine-tune is recorded as failed. For 0.4.5-beta the trade-off is accepted: OCR is used much less on video frames than on system UI, and system UI reading is much better. A second fine-tune follows later |
| 12-04 | v3 gets a licence-clean stand-in for BCTR: text rendered onto licensed photos, plus screen-text replay mixed in against forgetting (on request), plus two-teacher distillation |
| 12-04 | No pilot runs: the A100 trains the full recipe directly. Embedding run2 has priority on the shared runtime |
| 12-04 | Embedding: bare-photo gates relaxed to base − 3; content-in-screenshot recall and screenshot gates stay strict; distillation kept and fixed |
| 12-04 | **Training on research-only datasets is not approved** (the earlier approval was an oversight). BCTR is removed from v3 training and its crops deleted; research-licensed sets (BCTR, VinText, MLT) stay eval and dev only |
| 12-04 10:05 | Medium v3 stopped in epoch 8; its epoch-7 best (Paddle dev 0.6625) is final, to free the GPU for the embedding |
| 12-04 10:30 | Embedding run2 shortened from 420 to 260 steps at the step-50 checkpoint, so the learning rate decays before the Colab units run out |
| 12-04 | **Lite final = 0.7 × v2-A + 0.3 × v3**; **Medium final = 0.6 × v2 + 0.4 × v3**, accepting a 0.37-point dip on real English photos (`textocr-val`) for 9-12 points on zh/ja photos |
| 12-04 | Both OCR models published on Hugging Face as public repos, with fp32 and fp16 files; int8 follows after quantization-aware training |
| 12-04 | MLT scored and added to the model cards |
| 12-04 | QAT runs locally on the RTX 3050, Lite first, then Medium. The RX 6600 cannot run it: Paddle has no AMD GPU backend on Windows |
| 12-04 | Further fine-tuning moves to rented cloud GPUs ([Second fine-tune (plan)](#second-fine-tune-plan)) |
| 12-04 | QAT dropped for 0.4.5: both rounds left even the float weights worse than the fp32 final. The Lite post-training mixed int8 (variant G) is published instead, with its full eval table on the model card |
| 12-04 | 0.4.5-beta.part2 ships the OCR models (Lite and Medium; fp32, fp16, and int8 where approved) with a choice on the Models page. Embedding and the other models move to part 3 |
| 12-04 | Medium plain post-training int8 ships too. Both models offer int8 as the faster, less accurate choice; QAT is recorded as failed for both |
| 12-04 | Embedding run3: continue run2 for 420 more steps (about 640 in total) with real MIT-licensed screenshots (AgentNet Ubuntu, GUI-360 Office) on 240 Colab units from a second account. The text tower stays frozen |
| 12-05 | Embedding run3 is picked over run2 for part 3 ([Run 2](Embedding/training-record.md#run-2)) |
| 12-04 | NER and NSFW models get their own work: the NER model is evaluated and fine-tuned locally, and extended to every redaction category if possible; the NSFW classifier and detector are to be merged into one model |

## Precision variants (fp16 and int8) and the notice in the app

Two statements in this section did not hold for every model. Computing in fp16 is not faster for the embedding: its fp16 files store fp16 weights and compute in fp32 ([record](Embedding/training-record.md#the-published-package)). And int8 is not equally accurate everywhere: the OCR and the image filter lose some accuracy, so "both pass the same tests" is not true for them.

Every fine-tuned model ships in both fp16 and int8.

**int8 build:**
- Mixed precision: sensitive layers stay in float, chosen by accuracy control.
- Quantization-aware trained where a training loop exists.
- Shipped only if it passes the same gates as fp16.

**Choice per PC:**
1. **Tests:** both variants must pass the gates.
2. **Hardware check on that PC:** the fastest variant that runs with finite outputs and passes the golden self-test ([Hardware fallback and golden self-tests](#hardware-fallback-and-golden-self-tests)).
3. The choice is cached per device and driver.

Expected pattern:
- NPU and CPUs with VNNI: int8.
- DirectML dGPUs: fp16.
- Intel iGPU: decided by the bench.

Switching precision keeps the embedding space (same `id`/`revision`, like Lite's `variant`), so it needs no re-embed.

**Banner copy** (models page and bench view):

> **INT8 or FP16?** These are two builds of the same model. Both pass the same accuracy tests, so neither one is "better quality". BetterRecall picks the one that runs fastest on your hardware: INT8 is usually faster on NPUs and processors, FP16 on graphics cards.

> **INT8 hay FP16?** Đây là hai bản dựng của cùng một mô hình. Cả hai đều vượt qua cùng một bộ kiểm tra độ chính xác, nên không bản nào "chất lượng cao hơn". BetterRecall tự chọn bản chạy nhanh nhất trên phần cứng của bạn: INT8 thường nhanh hơn trên NPU và bộ xử lý, FP16 nhanh hơn trên card đồ họa.

**Expected int8 gains** (estimates until measured):

| Device | Expected gain |
|---|---|
| NPU | 1.5-2× |
| CPU with VNNI | 1.3-2× |
| Intel iGPU (no XMX on this generation) | 1.0-1.4× |
| DirectML dGPU | none, sometimes slower |

The image tower dominates embedding time per keyframe.

**int8 test of the shipped EmbeddingGemma 2** (NNCF 3.5, MIXED preset, transformer model type, accuracy control on the 5th-percentile cosine vs float): **pending**.

## Hardware fallback and golden self-tests

**Fallback chain per model**, always ending at a variant that cannot fail:
1. NPU int8
2. NPU fp16
3. iGPU (bench decides)
4. dGPU fp16 via DirectML
5. CPU int8, only on CPUs with VNNI/AMX
6. **CPU fp32 via ONNX Runtime**. Its files are always installed.

**Golden self-test pack:**
- Small inputs with fp32 CPU reference outputs, shipped with each model.
- The worker runs it per variant and device at install, and after every driver or model update.
- A failure marks that variant bad for that device and driver, and the chain moves on.

**Embedding pack** (`golden_emb.py`):
- 23 images: screens, photos, and a tall, a wide and a tiny image.
- Each image at 70/140/280 tokens, plus 15 texts in 6 languages: 84 checks, 3.5 MB.
- Pass rule: finite, cosine ≥ 0.99 against the reference, and the same top-1 image for 10 text queries.

**The OCR pack** (about 200 lines, accuracy against labels within 1 point of fp32) is built when the models land.

**Results on the shipped EmbeddingGemma 2** (Core Ultra 7 265K):

| Device | Settings | cos min | cos mean | top-1 | Result |
|---|---|---|---|---|---|
| CPU | worker settings (f32) | 1.0000 | 1.0000 | 100% | pass |
| NPU (AI Boost) | worker settings | 0.9994 | 0.9999 | 100% | pass |
| iGPU (Intel Graphics) | OpenVINO default (fp16 compute) | **0.0000** | 0.7499 | **0%** | **fail**: 21 of 84 outputs are zero vectors |
| iGPU | worker settings (f32) | 1.0000 | 1.0000 | 100% | pass |
| iGPU | vision graph fp16, text graph f32 | 0.9992 | 0.9999 | 100% | pass |

**What the iGPU result shows:**
- fp16 compute in the **text graph** on Intel GPUs produces zero vectors for short texts and for image fusion at sequence 64/256.
- The worker already forces `INFERENCE_PRECISION_HINT=f32` on GPU and CPU (`inference\openvino.rs`), so the app is not affected.
- Running the vision graph in fp16 is safe and may be faster; the bench decides.
- OpenVINO also lists the AMD RX 6600 (gfx1032) and RTX 3050 as GPU devices through OpenCL. The worker maps only Intel adapters to OpenVINO GPUs (`gpu_selection.rs`), which this result supports.

**Other fallback requirements** for the app:
- Cross-variant compatibility: embedding vectors from any two variants have cosine ≥ 0.99, so a device switch never needs a re-embed.
- Runtime guards: NaN/Inf and norm checks, compile and inference watchdogs, demote the device and re-queue the frame on failure.
- CPU feature detection: int8 is only fast with VNNI, AMX or AVX-512; AVX2-only CPUs are benchmarked, not assumed.
- Memory checks for low-VRAM dGPUs and shared-memory iGPUs.
- Power policy: prefer the NPU on battery.
- Contention: keep OCR and the embedding off the same accelerator when that is slower.
- Out of scope for 0.4.5-beta: ARM and the Ryzen AI NPU.

## Compute and incidents

Where the first models were trained, and what went wrong on the way. The times are from 2026-12-03 and 2026-12-04. "Drive" is the project's folder on Google Drive, "the PC" is the training PC with an RTX 3050 (6 GB) and an RX 6600.

**Setup:**
- Colab A100-SXM4-80GB, driven through the colab-mcp server.
- Checkpoints and logs go to Google Drive.
- Bulk embedding data sits on the runtime's 368 GB local-scratch NVMe.
- Long jobs write `.done` and `alert.txt` markers to Drive, and the controlling agent waits on those signals instead of polling.
- The embedding training uses its own venv, because Paddle's NCCL replaced the one the base env's torch was built against.

**Compute:** about 13.1 units per hour; 200 units at the start, 158 at about 20:00.

| Time | Incident | Cause | Fix |
|---|---|---|---|
| 18:00 | medium crashed at start | Paddle AMP's "found inf/nan" log line calls `float()` on a 1-element array, which numpy 2 rejects | patched `paddle/base/dygraph/math_op_patch.py` (`reshape(-1)[0]`); re-apply after every runtime reset |
| 18:05 | synthetic screenshots rendered without photos | `file://` images blocked from a `set_content` page | write the HTML to a file and `goto` it |
| 18:52 | main disk at 212/236 GB | the first download script fetched a second 118 GB AgentNet copy | verified identical file lists, deleted the duplicate |
| 19:18 | lite-s2 crashed at step ~4950 | same Paddle bug; that process loaded Paddle before the patch | resumed as lite-s2b from the step-4000 best checkpoint; added a crash watcher |
| 20:10 | embedding run filled the GPU (79/80 GB) | PyTorch cache growth next to the two Paddle runs | capped PyTorch at 60% (`EMB_MEM_FRAC`), mini-batch 16; the stuck old process needed `kill -9` |
| earlier | OCR export needed Paddle 3.1.1 | Paddle 3.3.1 + paddle2onnx 2.1.0 fail on DLLs and ops | separate export venv |
| 12-04 night | **Colab runtime reset; embedding run1 lost** | run1 wrote its checkpoints and merged model to the runtime's local-scratch disk, not to Drive. The reset wiped that disk. The OCR runs survived because their checkpoints were on Drive | run2 writes checkpoints straight to Drive every 25 steps (about 15 min) and resumes from the last one; setup markers live on the local disk so setup re-runs after a reset |
| 12-04 night | about 30 compute units spent with no result | the runtime stayed assigned overnight while the agent waited for the maintainer | the A100 launcher ends with a cell that waits for the last run and calls `runtime.unassign()` itself |
| 12-04 | JaWildText crops came out mirrored | counter-clockwise polygons gave a flipped perspective transform | sort polygon points by angle around the centre and start from the top-left; rebuilt and re-scored `jawild-dev` |
| 12-04 | AgentNet download stalled at 9k of 21.5k images | Hugging Face rate limit (HTTP 429) on unauthenticated range requests | 10 retries with backoff up to 5 min, 3 threads; finished 21,500 of 21,500 |
| 12-04 | moving the loose v3 files off Drive ran at ~30 files/s (4+ h for 470k) and robocopy stalled on half-deleted BCTR files (3 retries × 5 s each) | Drive for desktop was busy with its upload queue; the BCTR folder was mid-delete | regenerated all v3 sets on a local disk from their generators and seeds (6 min), packed there, copied only the tars to Drive |
| 12-04 | Colab could not see some uploaded tars | the web re-upload created second folders with the same names as folders Drive for desktop had already made; Colab shows only one of them | an extra `emb-fix` folder that the run2 setup also reads; the missing files also arrived through Drive for desktop |
| 12-04 08:27 | embedding run2 smoke test: `IndexError` in `set_widget_examples` | the sentence-transformers model-card widget builder expects at least two text columns; the distillation set has one image column plus a label | widget examples switched off (model card only, training unaffected) |
| 12-04 08:43 | smoke test: CUDA out of memory | the distillation loss embedded the whole batch (256 images in the real run) in one forward pass with gradients, next to the two OCR runs | `CosDistill` rewritten GradCache-style like `CachedMNRL`: embed in mini-batches of 16 without gradients, take the loss gradient per embedding, then redo each mini-batch with gradients in a backward hook |
| 12-04 09:00 | smoke test: "element 0 of tensors does not require grad" | autograd runs backward hooks with gradients switched off | `torch.enable_grad()` around the re-forward in the hook; the smoke test passed at 09:08 |
| 12-04 | edit to `train_emb2.py` did not reach the runtime | Drive for desktop had not synced the file after 10 minutes | the fixed file is written to the runtime directly from a notebook cell |
| 12-04 09:33 | embedding run2: CUDA out of memory at the first training step | CachedMNRL's mini-batch re-forward at mini-batch 16 hit the 47.5 GB cap next to the two OCR runs (33.5 GB) | relaunched with mini-batch 8 and `expandable_segments`; distillation targets reused from Drive |
| 12-04 | `pkill -f` in a notebook cell killed its own shell | the pattern matched the cell's own command line | targeted PIDs instead of command-line patterns |
| 12-04 | the keepalive cell crashed with `UnicodeDecodeError` | `cut` split a multi-byte progress-bar character | `errors="replace"` when reading command output |
| 12-04 | dev summary files lost rows | `dev_eval.sh` truncates `<tag>_dev.tsv` to the sets of the current call | the per-set dumps are cached; re-running with all sets rebuilds the summary in seconds |
| 12-04 | stock Medium scored 11% on English | untrained added Vietnamese rows were not suppressed in the anchor checkpoint | CTC bias of the added rows set to −10⁴ for the stock comparison |
| 12-04 | first int8 files were as large as fp32 | paddle2onnx `Constant`/`Identity` weight wrappers; the quantizer saw weights as activations | `fold_weights.py` before quantization |
| 12-04 | percentile calibration crashed | its histograms need fixed input shapes; the crops have variable widths | calibration crops padded to a fixed width (`QFIXW`) |
| 12-04 | first local QAT run at 2.2 h, spilling past the 6 GB card | batch 64 reserved 7.4 GB; 4 data workers could not keep up | batch 48, 8 workers: 4.8 GB peak, about 1.5 h for Lite |
| 12-04 | Lite QAT rounds 1 and 2 left the float weights worse than the fp32 final (`gate-ja` −8.0, then −4.4) | v3-mix pull and BN drift (round 1); weights adapted to Paddle's fake-quant scales, which the float export and ORT re-calibration drop, plus Adam drift (both rounds) | QAT dropped; post-training mixed int8 G published for Lite |
| 12-04 | Colab SSH (`colab ssh`, CLI 0.8.0 in WSL) returns HTTP 403 | the account's runtime-proxy token is not allowed SSH | `colab upload` + `colab exec` with `nohup` jobs; the T4 was stopped (2 vCPU too slow for QAT data loading) |
| 12-04 | no A100 on the second account | "Service Unavailable" on every request for about 30 min | retry loop over A100 and G4; a G4 was assigned at 23:24 local |
| 12-04 | files written into the shared Drive folder vanish | the second account can read the shared folder but its writes are dropped | outputs go to a folder in that account's own Drive; scripts run from local copies |
| 12-04 | Google Drive for desktop went offline on the PC | the Drive app stopped and was restarted | the run3 scripts were copied to the shared folder once it was back |
| 12-04 | Drive upload would take many hours | about 700k loose crop and photo files queued next to the tars; Drive for desktop uploads small files slowly | loose folders moved to a local disk once packed; only the tars (about 34 GB) upload |

## Verdict: what failed, and the trade-off for 0.4.5-beta

**The fine-tune failed its goals.**
- **OCR:** no model passes every gate ([Results](OCR/training-record.md#results)). The fine-tuned models read real photos worse than the stock `rec-main`; Chinese and Japanese scene text lost 20-45 points. Latin word accuracy misses 99.5% on almost every language, and a few held-out-font Latin sets miss 95% per line.
- **Embedding:** run1 was lost with the Colab runtime ([Compute and incidents](#compute-and-incidents)). Run2 ([Run 2](Embedding/training-record.md#run-2)) passes the screenshot gates; run3 (picked) improves on it.

**Why OCR failed on real photos:**
- The training mix was mostly rendered text on screens. The only real crops were English (TextOCR); there was no real Chinese or Japanese scene text.
- Full fine-tuning with a high learning rate moved the whole network away from the stock weights, so the model forgot scene text that the stock model could read (catastrophic forgetting).
- Video frames and photos have blur, compression, perspective and vertical CJK lines; the renders had little of that.

**Trade-off accepted for 0.4.5-beta:**
- BetterRecall reads system UI far more often than video frames or photos: windows, menus, chats, documents and code.
- On screen text the fine-tuned OCR is much better: Vietnamese 51% → 98% of lines, Japanese UI 50% → 94%, Chinese UI 86% → 99%, Latin mean 89.5% → 96.5-97.3%.
- Video frames and photos read worse than before. They are a small part of what the app OCRs, so for this beta the screen gain outweighs the loss. The release notes and model cards state the regression and the measured numbers.

**After v3 (2026-12-04):** the v3 blends keep the screen gains and shrink the photo loss. Compared with v2, the Lite final gains 5 points on Chinese photos and 7 on Japanese signs; the Medium final gains 9 and 12. Chinese scene text is still 30-38 points below stock, because no real Chinese scene-text data with a training licence was available ([The v3 run](OCR/training-record.md#the-v3-run)).

## Second fine-tune (plan)

A second fine-tune of BetterRecall OCR and BetterRecall Embedding is planned for a later release. It starts from the findings above:

**OCR:**
- **Real data first.** Pseudo-label 300-500k real crops (video frames and photos) with the PP-OCRv6 server model as teacher, and keep only lines where teacher and student agree. Add COCO-Text (CC BY 4.0) and real zh/ja data under a licence that allows training; research-only sets (BCTR, VinText, MLT, CTW) stay eval only. Finding a commercially usable real Chinese scene-text source is the main open problem.
- **Mix:** about 50% rendered (Vietnamese-heavy, video artefacts, 25% vertical CJK, text over real photos), 10% TextOCR, 25% pseudo-labelled real crops from licensed images and video frames, 15% other licensed real sets (JaWildText, COCO-Text).
- **Don't forget the stock model:**
  - linear probe first (heads only), then a short full fine-tune with L2-SP;
  - CTC knowledge distillation from the stock model on every non-Vietnamese sample, so Chinese and Japanese stay as the stock model reads them.
- **After training:** WiSE-FT against stock and a greedy soup of the best runs, with α picked on the non-MLT dev sets.
- **In the app**, at no training cost:
  - the kana→Han look-alike map;
  - tall-crop rotation with a confidence pick;
  - a confidence fallback: re-run low-confidence lines with the stock model and keep the more confident result.
- **Gates:** separate scores for system UI and for video frames/photos, so a trade-off like this beta's is visible per use case.

**Embedding:**
- Vision LoRA rank 32 plus a small attention-only text LoRA, and two seeds or mixes averaged into a LoRA soup.
- Per-tower WiSE scaling picked on the gates.
- More real screenshots (GUI-360 Office apps, once licences are confirmed).

**Process:**
- Every checkpoint on Drive from the first step.
- Compute budgeted before the run, and the runtime released by the run itself.
- Dev sets fixed before training starts.
- The real-photo eval (MLT) scored once, at the end.

**Compute: next fine-tunes run on rented cloud GPUs** (decided 2026-12-04). Colab units ran short in this round: the embedding schedule had to be cut, and QAT moved to the local RTX 3050, where it is slow and limited to 6 GB.

**Rented A100 option (ckey.vn).** Seen 2026-12-04 on ckey.vn, a GPU rental marketplace. Pricing and availability change, so re-check before renting.

| Item | Offer seen |
|---|---|
| GPU | 1× A100 PCIe 40 GB |
| CPU, RAM | 32 vCPU (Xeon Silver 4216), 188 GB |
| Disk | 36 GB, about 460 MB/s |
| Network | about 877 Mbit/s, public IP, US host |
| Software | CUDA 13.2 |
| Listing | community, 99.83% uptime |
| Price then | 14,194 VND per hour (about US$0.55); Colab Pro's A100 at 13.1 units per hour costs several times more |

- **Use it for:**
  - OCR QAT for Lite and Medium, if the local RTX 3050 runs are too slow or miss the 0.5-point rule;
  - the embedding follow-up;
  - this second fine-tune.
- **Disk:** 36 GB is tight for the embedding data (about 22 GB), the base model and checkpoints. Extract tars as needed and prune old checkpoints.
- **GPU memory:** 40 GB is half the Colab A100. Run the embedding and OCR jobs one after another, not side by side, and keep a PyTorch memory cap (`EMB_MEM_FRAC`).
- **Checkpoints:** there is no Drive mount. Sync checkpoints off the machine (rclone or periodic download), so a lost machine costs at most one save interval.
- **Account and payment** stay with the maintainer; agents never handle the login or keys.

## Open items on 2026-12-08

- OCR v3: done and published (fp32, fp16; [The v3 run](OCR/training-record.md#the-v3-run)). Still open:
  - Medium int8: full 15-set table on the card and the HF upload (plain int8 accepted, [Export, precision variants, quantization](OCR/int8.md#export-precision-variants-quantization));
  - CPU / NPU / iGPU timing per variant for the Models page;
  - every gate per language (the Latin per-language word gates);
  - device bench, OCR golden pack, `REPORT.md` per file (precision, SHA-256, gate results);
  - the app switch from `rec-main` to the new files.
- Embedding: run4 picked (best mean; AgentNet still below base at 70/140, [Run 2](Embedding/training-record.md#run-2)). int8 built; ONNX package published on HF (Celarvel/BetterRecall-Embedding-1.0); check the fp32 vision IR at 70/280 on the PC; README banner; golden pack regenerated for the new revision; device bench.
- Measured fp16 vs int8 matrix on CPU (VNNI and AVX2-only), iGPU, NPU, and DirectML on the RTX 3050 and RX 6600.
- Release notes and model cards: state the real-photo regression with the measured numbers ([Verdict: what failed, and the trade-off for 0.4.5-beta](#verdict-what-failed-and-the-trade-off-for-045-beta)).
- NER ([Status on 2026-12-05](NER/training-record.md#status-on-2026-12-05)): ft4 is the pick to ship (manifest routes every redaction category through it, IBAN has its own `iban` label); ft5 is training as a possible replacement. Not uploaded.
- NSFW ([How this plan started](NSFW/first-plan.md#how-this-plan-started)): Celarvel-NSFW-Filter-1.0 trained and passes its bar (86% of explicit screens blocked vs 57% today, 1 of 30 real screens); fp32, fp16 and int8 builds. BetterRecall-Embedding-1.1 uploaded with per-build NSFW heads (fp32/fp16, int8) over 70/140/280 tokens, calibrated to `privacy.nsfwThreshold`. Worker wiring in another session. Licence finding: NudeNet is AGPL-3.0, not Apache-2.0 as the manifest and `v1-design.md` say.
- NSFW eval set (sweep 21 J2, 2026-12-22): `Scripts/nsfw/fetch_commons.py` has a shorter list of rejected words than the training fetchers. Use the list `BAD` of `fetch_train_commons.py` there too, and run it over the titles and categories of the existing eval images; drop every match. Do this before the eval set is used again; old and new scores are then not directly comparable.
- End the Colab runtime once everything is verified, then hand over for manifest, device-choice and banner work, and the maintainer decides on uploads.
