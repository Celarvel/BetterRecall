# BetterRecall 0.4.5-beta.part3.hf2: changelog (fixes and problems)

Covers `v045-hf2` on top of 0.4.5-beta.part3.hf1 (`556b118`). Sources: the worker at 8,336 MB on the low-end Optiplex (i5-7500, HD 630, part3), a memory dump of that worker, and the logs of a beta tester who ran part2 for three days with nothing saved.

Status is "fixed" unless an entry says otherwise. Like the earlier hotfixes, this one skips the sandbox recheck and the VirusTotal check.

## Worker memory

- **GPU OCR grew to 8.3 GB (Optiplex, part3).** Cause: on a GPU or NPU each screen size and text-line width compiles its own fixed-shape OCR graph, up to 48 of them, and each keeps its buffers in shared system RAM. Fix: at most 2 detector and 3 recogniser shapes stay compiled; the least recently used one is dropped (logged at Debug). On the Core Ultra test PC with OCR on the iGPU the worker peaked at 4.7 GB private instead of 8.3 GB.
- **The benchmark kept every compiled candidate (peak 6.8 GB).** The device benchmark kept every embedding model it tried (each device and precision) until it finished. It now keeps none: the winner is loaded again after the run, and a failed reload reports the device as failed instead of stopping the worker.
- **Windows may trim the worker.** The worker runs at low memory priority, so Windows takes its pages before the user's apps. Its working set is emptied after the start-up preload, after the benchmark, after a model is dropped, and after 120 s with no request (never while a request runs). On the test PC the idle trim freed about 1 GB.
- **Lean ONNX Runtime sessions on the processor.** CPU sessions run without the memory arena, the memory pattern and weight pre-packing. A single OCR detector run on the processor added 38 MB instead of 561 MB. Sessions on DirectML and QNN are unchanged.
- **Memory log lines.** The worker logs its private memory and working set after each model load and drop (`mem after ...`).
- Still open, planned for 0.4.6 (`docs\v0.4.6-plan.md`, section 6): the embedding text tower is compiled once per text length on OpenVINO with FP32 weights (about 530 MB each in the Optiplex dump), and the whole-app targets (under 3 GB Full, under 1 GB Lite) are not met yet.

## Debug logging

- With the Debug log level, the worker writes one line per model run: model, device, wall time, process CPU time, GPU and NPU engine time, private memory and working set. The agent, UI and worker each write a usage line every 60 s. NPUs are told apart from GPUs by their DXCore adapter type.
- The UI now writes its own log (`ui`).

## Developer Mode

- **Developer Mode and fake inference are two switches.** Turning on Developer Mode no longer turns on fake inference. A separate "Fake inference" switch shows on the About page only while Developer Mode is on, and a banner shows while fake inference runs. Re-reading text and re-embedding are blocked while it runs. The Developer Mode caption is reworded in all 10 languages.

## About and Update

- **Update moved into the About page.** The update controls sit in the Version card on the About page. The Update group is gone from Settings, and links to it (search, onboarding) open About.

## Alerts

- **Nothing said that no screens were saved (beta tester, part2).** OCR failed on every read for three days (the part2 dictionary bug, fixed in part3). Privacy fails closed, so 24,979 keyframes were dropped and 1 kept. The only signs were a log line and a banner in a window that stayed minimized in the tray. Fix:
  - New warning `ocr-failing-dropping` when OCR keeps failing and keyframes are dropped; `ocr-failing` stays for screens saved without their text.
  - A tray notification, "BetterRecall is not saving new screens", when it starts, repeated at most every 6 hours while it lasts and not while the screen is busy with a full-screen app or presentation. Clicking it opens Home.
  - The status line and tray tooltip read "Not saving new screens: text recognition failing".
  - An error banner, "New screens are not being saved", with Retry. It cannot be closed. The `ocr-failing` banner now describes only the saved-without-text case.

## Checked

- Workspace clippy and tests on the merged branch: see the release notes' "Not checked" for anything left.
- Worker memory with real models on the Core Ultra test PC, OCR on the iGPU (`memory_breakdown_tests`): peak 4.7 GB private (4.1 GB working set) over a 100-image soak, 3.7 GB after 130 s idle.
- `update_tests::cancel_mid_download_keeps_part_and_second_download_resumes` failed once under load and passed twice alone (timing).
- Not checked: the new build on the Optiplex, the tray notification on a real failing install, the About page Update card in the sandbox.
