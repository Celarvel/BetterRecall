# BetterRecall 0.4.5-beta.part2: changelog

Covers `v045` after 0.4.5-beta.part1 (`ee1f9f2`). BetterRecall OCR (Medium and Lite, with a model and quantization choice) ships here; BetterRecall Embedding and more models move to part 3 (user decisions 2026-12-04).

Status is "fixed" unless an entry says otherwise.

## Privacy

- **Brave private windows recorded (user report 2026-12-04, Brave Nightly)**. Symptom: a Brave Nightly private window that was not in front showed up in Timeline captures. Causes, both new in 0.4.5-beta.part1:
  - The private-window check walks the browser's own controls through UI Automation's control view, which leaves out much of Brave's toolbar, the profile button among them ("You're Private" in a private window). Measured on the reporter's PC: the walk saw 92 of 321 elements of a normal window and never reached the button, so a private window was found only in layouts where the button happened to be reachable. The walk now uses the raw view (all 321 elements, 80-135 ms a window instead of about 40) and skips each tab's insides, so many tabs do not use up the 600-element cap.
  - While screens and replay were both paused the checks were skipped and no browser window was masked; a grab right after the pause ended (or after a restart) could use that snapshot, up to 2 s old. Every browser window now counts as not checked (masked) while the checks are paused.
  - Browser pop-ups (Translate, permission and download bubbles) are top-level windows of their own with no profile button, so they read as not private; one that reaches past the private window's mask showed. A pop-up now takes its owner window's answer when that window is private. Checked live: Chrome's Translate pop-up over an incognito window reads Private.
  - Also: a Brave window whose toolbar is built but whose profile button is not yet (a new window) counts as not checked (hidden) and is checked again after 1 s, instead of "not private" for up to 10 s. A Brave web-app window (no profile button) keeps counting as not private.
- Checked: unit tests for the rules, and a live run of the agent's detector against the reporter's open Brave Nightly windows: the private window reads Private, three normal windows and a web-app window read not private.

## Update

- **"An update download is already running" after the download finished (user report 2026-12-04)**. Symptom: Download and install fetched 0.4.5-beta.part1, then showed that error instead of installing; pressing the button again installed it. Cause: the agent sent the final "done" progress line while the download still counted as running (the flag cleared only when the download call returned), and the app sends `update apply` the moment it reads "done", so apply refused. Fix: the download counts as finished before "done" goes out. Checked: the update test now applies at "done" time.

## Timeline

- **Timeline lag on a big day (user report 2026-12-04, about 15,800 captures in the store)**. Cause: the grid built a tile element for every capture of the day (up to 5,000, each with its handlers) and laid them all out on every frame, including each scroll step and each thumbnail that arrived; the app and website filter lists counted every capture on every frame too. Fix:
  - Only the rows near the viewport are built; the rest of the grid is two spacers of the right height, so the scroll bar and positions stay the same.
  - Thumbnails load ahead in the direction you scroll, further the faster you scroll (about 0.6 s of scrolling, up to 30 rows ahead), nearest first, at most 12 at once. Rows left behind are released (6 rows kept when scrolling slowly, 2 when fast) and load again when you scroll back.
  - The filter lists and the "x of y" count are worked out when the day's captures change, not on every frame.
  - Arrow keys, Home and End scroll the selected tile into view; changing the day goes back to the top.
- **Busy days were cut at 5,000 captures**. The Timeline asked for the newest 5,000 captures of a day, so on a busy day the morning was missing from the grid and from the hour bars ("the first 5,000 of the day"). The day now loads page by page, newest first, each page shown as it arrives, up to 50,000 captures ("the newest 50,000 of the day" beyond that).
- Checked: unit tests for the windows (still, slow, fast up and down, caps, ends of the grid), the speed estimate, scroll-into-view, page joining at a shared timestamp, thumbnail release; br-ui 178 tests and clippy clean. Not checked yet: a real scroll test in the app (sandbox).

## Text recognition (new)

- **BetterRecall OCR Medium and Lite, with a model and quantization choice.** New settings `ocr.model` (`auto`, `medium`, `lite`, `original`) and `ocr.precision` (`auto`, `fp32`, `fp16`, `int8`), chosen on the Models page. `auto` model: Medium on the full edition, Lite on Lite. `auto` quantization: int8 on the CPU, fp32 on OpenVINO (Intel NPU and iGPU), fp16 on DirectML; on Lite always int8. fp16 on the CPU reads the fp32 file; int8 runs on the CPU only.
  - Files in the `ocr` component: `rec-br.onnx`, `rec-br.fp16.onnx`, `rec-br.int8.onnx` (Medium), `rec-br-lite.onnx`, `rec-br-lite.fp16.onnx`, `rec-br-lite.int8.onnx` (Lite), `dict-vi.txt` (18,798 classes). Manifest entries carry `model` and `replacesMain`.
  - Accuracy (exact-line %, stock PP-OCRv6 small / Lite / Medium): val 51.5 / 97.7 / 97.6; eval-fonts 19.8 / 92.7 / 93.4; gate-ja 50.2 / 94.0 / 93.6. Photos of text are worse than the original: bctr 62.6 / 24.7 / 29.7; mlt-zh 72.1 / 36.9 / 42.9. Lite int8 against Lite fp32: screen sets -0.05 to -1.3 (val -0.4, eval-fonts -0.6, gate-ja -1.3), photo sets -0.2 to -2.6 (textocr -2.6, jawild -1.5). Medium int8 (plain dynamic) against Medium fp32: -1.6 eval-fonts, -1.2 gate-ja. The UI says smaller and int8 models trade accuracy for speed.
  - The worker loads the chosen file; a missing one falls back to another precision of the same model on disk (or to the original when none is there) and is listed in `models-needed.json`, so the Models page offers it. int8 is skipped on NPU and GPU.
  - Agent and installer write the choice into `selection.json` (`keep_only_in`): only the chosen file is downloaded and other recogniser files are removed; the original stays until the chosen file is on disk. A settings change applies the choice at once.
  - Checked: worker tests for auto, fp32, fp16 on the CPU, fallback with a download request, first run with only the original, the original by choice; br-contracts tests for resolution and keep lists; agent, fetch and installer suites; clippy clean. Not checked: speed per model on real PCs, the sandbox flow.

## GPU sharing (new)

- **Other programs' AI work comes first on the graphics card (report 2026-12-04: ComfyUI crashed while loading models with BetterRecall running, fine with it closed)**. New setting `governance.gpuYield` (Settings, Power and load, "When another program runs AI on the GPU"):
  - `cpu` (default): while another program runs AI work on a GPU, BetterRecall restarts its worker with every model on the NPU, or the CPU without one, which frees the video memory its models held. Capture, OCR and indexing go on.
  - `pause`: the same, and indexing waits until the program is gone.
  - `off`: keep using the GPU.
- How a program is found, every 5 s: Windows' per-process GPU counters (video memory held, compute engine use), then the program's loaded modules. It counts with an AI runtime (CUDA, DirectML, OpenVINO, TensorRT, ROCm or a llama.cpp GPU back end) and at least 512 MB of video memory or 10% compute. BetterRecall's own processes never count. A scan takes under 10 ms.
- No restart loop: the yield starts at once but ends only after a minute with no such program and after a cooldown since it started (2 minutes, doubled each time a new yield starts within 10 minutes of the last one, up to 30 minutes; reset after 10 quiet minutes). The worker restarts only when the change moves a model (a model set to CPU stays put).
- Home shows "GPU: Left to python.exe" while yielding; `status.gpuYield` carries the programs for the app and IPC clients.
- Checked: unit tests for the rules (runtime modules, thresholds, PDH instance names, device rewrite, hold and cooldown, a flapping program ends at the 30-minute cap); a live probe on the build PC found a Python process holding 768 MB through CUDA and nothing when it was gone. Not checked yet: the full agent with ComfyUI on the reporter's PC.

## IPC and add-ons

- New public pipe verbs for add-ons, each under the existing switches:
  - `gpu` (status), `gpu yield <seconds> [name]` and `gpu release` (`ipc.allowControl`): an add-on asks for the GPU before it loads models; the request goes through the same hold and cooldown, so a client that asks and releases in a loop cannot restart the worker in a loop.
  - `lock`, `replay save` (`ipc.allowControl`) and `replay list`, `pauses <from> <to>` (read gate, audited), which were app-only. Replay export and delete stay in the app.
- `docs/addons.md`: how an add-on connects (pipe name, trust checks, Python example), the GPU example and the limits. `docs/research.md` 7.6 lists the new verbs.
- Checked: command processor tests for the new verbs and their switches; br-core, br-contracts and br-ui tests and clippy clean.
