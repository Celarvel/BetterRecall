# BetterRecall 0.4.5-beta.part3: changelog

Covers `v045` after 0.4.5-beta.part2 (`fe8372a`). Part 3 ships BetterRecall Embedding 1.0 and BetterRecall NER 1.0, the fixes found on the low-end test PC (Optiplex, i5-7500, HD 630) and in sweep 14, privacy hardening and Developer Mode. The NSFW model is not part of this release and stays as it was (user decision 2026-12-06).

Status is "fixed" unless an entry says otherwise.

## Text recognition

- **Every OCR read failed after part 2 (dictionary bug).** Symptom: no text was stored and keyframes were dropped. Cause: part 2 shipped `dict-vi.txt` with a trailing newline. `load_dict` kept the empty last line as a class, so the table had 18,799 entries against the model's 18,798. Fix: trailing empty lines are dropped. If the BetterRecall recogniser still fails to build and the original is on disk, the worker reads with the original, warns once, and skips the failed one until the manifest changes or the worker restarts.
- **Missing OCR files download on their own.** A fresh install downloads only the chosen recogniser. When that one could not read, the worker fell back to the original, which was not on disk, and nothing was read until you pressed Download. The agent now downloads the OCR files the worker asks for (`models-needed.json`) in the background. It does this once per missing set per run, never while another download or an update is running, never for another component, and never on Lite where they are excluded.
- **The engine name follows the chosen model.** Settings > Text recognition showed "PaddleOCR" whatever model the Models page picked. It now shows BetterRecall OCR, BetterRecall OCR Lite or PP-OCRv6 small.
- **PaddleOCR is its own Engine choice again.** The Engine list offers BetterRecall OCR (Lite on Lite), PaddleOCR and Windows. PaddleOCR maps to `ocr.engine=onnx` plus `ocr.model=original` and downloads the original recogniser after Save. Automatic, the benchmark and the recommender never pick it.
- **The int8 caption states the measured cost.** Medium plain int8 against fp32 over 15 sets: screen text -0.09 to -1.73 points, photos +0.34 to -4.86. The caption says up to 1.7 points on screens and 4.9 on photos.

## Search (new model)

- **BetterRecall Embedding 1.0 and Embedding 1.0 Lite** (HF `Celarvel/BetterRecall-Embedding-1.0`, revision `1b1bd17`; catalog pinned to models commit `bec48e3`).
  - Text and vision towers ship as ONNX only, each in FP16 and INT8. OpenVINO reads the ONNX graph directly and compiles each image budget once into the compile cache. Old IR manifests still load.
  - New setting `inference.embeddingPrecision` (`auto`, `fp16`, `int8`) with a picker on the Models page. `auto` benchmarks both builds on each device and keeps the fastest one whose output is finite and within cosine 0.95 of the FP16 CPU result. A forced build that fails falls back to the other. The unused build is removed from the models folder.
  - INT8 always runs through ONNX Runtime on the CPU. Through OpenVINO it gave wrong results (text cosine 0.83 on the CPU, about 0 on the NPU), so it is never tried on an OpenVINO GPU or NPU.
  - The text tower is unchanged from the previous model (manifest `textRevision`). Text vectors keep their place in the index, and only screen (image) vectors are offered for "Update older captures". Old image vectors stay searchable until they are replaced. Lite re-embeds nothing.
  - Download sizes: Full set about 5.5 GB, Minimal about 2.4 GB, Lite about 1.0 GB.
- **Model chain fixes found before release** (traced from the catalog through selection, download, tidy and manifest to the worker):
  - The catalog script tagged the new ONNX-only graphs "onnx", so a PC with any Intel device (OpenVINO back end) would never download them. A component without IR is now untagged.
  - An update would delete the old embedding graphs at the next start while the old `manifest.json` still named them; the manifest downloads last. Tidy now leaves a component alone until its manifest matches the catalog.
  - A precision manifest with no precision given resolves to the first build on disk.
- Checked: every file's size and SHA-256 against a download at the pinned commit. The new text graph matches the old one (cosine 1.0), and Lite INT8 text is byte-identical to the old Lite. A real-model chain test (ignored, `BR_EMB_CHAIN`) covers both precisions, pruned folders, Lite text equal to Full text, NPU fallback to FP16, and a spreadsheet query ranking the spreadsheet screen above a chat screen (margin 0.18 FP16, 0.20 INT8). FP16 against INT8 on the CPU: image cosine 0.996, text 0.998.

## Image detail

- **Automatic image detail is the default.** `inference.imageTokens` 0 means Automatic; a stored 70, 140 or 280 stays as it is. The agent resolves Automatic from the last benchmark for the image embedding device, using the recommender's rule: the most detail within the duty limit, else 70, and 140 with no benchmark. The worker gets a concrete budget, and a benchmark that changes the pick restarts the worker. Settings lists Automatic first, and diagnostics show "Automatic (140)". A budget change does not requeue image embeddings.

## Redaction

- **BetterRecall NER 1.0 covers every Redaction category** (catalog pinned to models commit `c5268ce`). Person, address, password, card, ID, IBAN, birth date, email and phone. The agent asks the worker for entities whenever any category is on, and keeps a model span only after its check:
  - card: Luhn over the digit groups
  - IBAN: mod 97
  - ID: 4 or more digits
  - birth date: the date part only
  - email: contains `@`
  - phone: 9 to 15 digits and no `#` or `No.` prefix

  The regex detectors stay, and the model's spans are added to theirs. The NER-missing warning still needs names or addresses.
- **Each PC downloads one NER variant.** `model.onnx` for the iGPU and GPU, `model.int8.onnx` for the CPU (1.36x faster, same accuracy; manifest `cpuFile`). Agent and installer write the choice into `selection.json` and remove the unused variant. A file counts as on disk only at its catalog size, so an upgrade does not download the full model next to the int8 one.

## Privacy hardening

- **Lowering privacy protection needs you.** Same-user programs could edit `settings.json` or click consent; this was seen on the Optiplex test.
  - Any settings change that lowers privacy needs Windows Hello or the password within the last 60 s. The password is throttled. This replaces the old rule that applied to Bypass only.
  - Consent needs presence when Hello or a password exists.
  - A settings guard (HMAC-SHA256 with a monotonic sequence, kept in `keys\settings-guard.json` and in the encrypted store) restores weakened keys when the store opens. A deleted, corrupt or replayed guard is reported as tampering in the audit log, `privacy.log`, a toast and a banner.
  - `logs\privacy.log` is hash-chained and always written. Every lowering shows a toast.
  - This raises the cost for programs running as you; it cannot stop them. VBS enclaves are planned for 1.0.

## Developer Mode (new)

- **Developer Mode on the About page replaces Fake inference.** Turning it on takes three steps:
  1. a 10 s warning
  2. Windows Hello or the unlock password
  3. a UAC prompt for Microsoft's PowerShell, which creates `HKLM\SOFTWARE\Celarvel\BetterRecall\DeveloperMode`. You can only read and delete this key.

  Developer Mode is active only when the setting and the machine flag both exist, so a program running as you cannot turn it on by editing `settings.json`.
- While it is active:
  - the unlock password and Windows Hello unlock are not required (the stored `security.requireUnlock` stays as it is)
  - presence counts as fresh
  - the settings guard is not enforced
  - the install check warns instead of stopping
  - banners say so
- `privacy.log` and the audit log record each on and off once. Turning it off deletes the flag first and then saves `false`. Uninstall deletes the flag. Declining UAC rolls the setting back with a message.

## Stability (low-end PC)

- **Worker crashed on Intel HD 630 PCs (integrity exit 86).** On Gen9 iGPUs with the legacy driver, the GPU compiler writes `kernel.errors.txt` into the process's current directory. The worker and Setup's benchmark ran from the install folder, so the file landed in the signed tree, and every later worker start failed the integrity check: no OCR, no embedding.
  - Agent, worker, UI, MCP relay and Setup now run from `<home>\cache\run`, and so do their child processes. The Start menu shortcut starts there too.
  - Integrity removes `kernel.errors.txt` (only that name) from the install tree before the startup check, uninstall and modify, and logs it. The check itself stays strict.
- **Worker crashed 2 s after capture was first allowed.** Cause: an access violation inside `GlobalizationPreferences::Languages` (WinRT factory cache) while Windows OCR was set up from the preload thread. The MTA was joined per thread only, so it could be torn down when a short-lived thread exited while a cached factory was still in use. Fix:
  - Worker and agent hold `CoIncrementMTAUsage` for their whole life.
  - The profile languages are read once on the worker's main thread and cached.
  - Checked by tests (a cached result across 4 threads x 50 calls; the MTA is set up before the first model step). Not checked yet on the Optiplex, which still runs part 2: the crash was seen once there and has not come back in a 7.6 h soak.

## Sweep 14

- UI:
  - The automatic donation prompt waits until you have unlocked and no Recovery or Reset dialog is open, and it no longer takes focus from the password box.
  - OCR model and quantization picks are saved one at a time, and the download starts after the last one.
  - Reindex start and stop errors show on the Settings card; banner errors go to the action bar.
  - The Timeline filter closes on Escape, a day change, the calendar, lock and leaving the page.
  - Danger zone pickers block scrolling behind them and close when a confirmation dialog opens.
  - A failed page 2 or later shows its own error, not the 50,000-capture cap text.
  - Export logs refreshes status before it writes `ui.md`.
- Agent and worker:
  - `gpu yield` stops a GPU-holding worker before it replies.
  - A guard snapshot taken while paused is not used after resume.
  - The OCR choice and OCR downloads run one at a time, and the old recogniser is removed when the download ends.
  - The original recogniser is neither downloaded on a fresh install nor listed as needed while a BetterRecall recogniser is in use.
  - The reindex resume check waits for the worker's hello.
  - A pop-up whose owner check failed is masked (fail closed).
  - Toolhelp snapshots retry on `ERROR_BAD_LENGTH`, and failures are not cached.
  - Re-OCR does not store Windows OCR text under the ONNX model id. On Lite it requeues embeddings.
  - `npuElseWindowsOcr` falls back to Windows OCR when the NPU has no usable recogniser file.
  - NER runs on the CPU unless a setting says otherwise.
  - `governance.gpuYield` accepts `null`.

## Not in this release

- NSFW classifier: still the old model.
