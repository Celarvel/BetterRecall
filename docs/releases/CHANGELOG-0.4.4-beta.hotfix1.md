# BetterRecall 0.4.4-beta.hotfix1: changelog (fixes and problems)

Covers `v044-hf` on top of 0.4.4-beta (`943192a`). Sources: the user's first run of the signed 0.4.4-beta installer on the main PC (screenshots, agent and worker logs of 2026-12-02, a read-only CPU probe of the running processes).

Status is "fixed" unless an entry says otherwise. This hotfix skips the sandbox recheck and the VirusTotal check. The checks it did get are listed under "Checked".

## Worker/audio

- **Text recognition still failing (main PC, 0.4.4-beta)**. Symptom: "Replay cannot check screen text right now" stayed on, and the logs showed no OCR error. Cause: the worker serves one request at a time, and Whisper loaded on the request thread the first time speech arrived. That load ran under EcoQoS and background priority, and the first compile on the NPU took 4.5 minutes in the morning and over 26 minutes in the evening. Every OCR read queued behind it hit the agent's 120 s wait and was cancelled. After the first two backoff lines nothing more was logged. Fix: Whisper now loads on the background preload thread, like PaddleOCR, the embedder and the NSFW gate, and runs at full speed (EcoQoS and background mode lifted) while it loads. Until it is ready, transcription requests get "Model loading" back. After a failed load, requests get that error for 60 s before another try.
- **Transcription while Whisper loads**. The agent keeps a segment while the worker answers "Model loading" and asks again every 5 s. These waits do not count toward the 7 tries. The queue limit (8 segments, oldest dropped) still applies.

## Benchmark

- **Replay fps recommendation (main PC)**. Symptom: the benchmark proposed the lowest fps on every PC. Cause: the CPU budget was 1% of one core, and no encoder meets that; the whole agent uses about 15% of one core. Fix (user decision): the budget is 1% of the whole processor (the bench's per-core reading divided by the logical processor count). When nothing fits, the recommendation keeps the current fps if it keeps up in real time, and the cheapest fps that keeps up otherwise. The reason text now says "% of the processor" and no longer says "on a still screen", because the bench measures moving frames.
- **Encoder CPU readings**. Cause: the bench measures the whole agent process, so the keyframe encodes (AVIF, about 200 ms each) landed in whichever encoder run they overlapped. Fix: keyframe capture is held while the encoder runs measure, and starts again for the capture run and when the bench ends or fails.
- **Recommendations columns**. The header widths (0.5/0.25/0.25) did not match the rows (0.63/0.165/0.205), so "Current" and "Proposed" sat off their values. The header now uses the row widths.
- **Inference table**. Devices measured at one image-token budget only showed "—" in every token column, and two GPUs both read "GPU (DirectML)". A device's image time now shows under the set budget, and GPU rows name their adapter.

## Worker/CPU

- **CPU threads on hybrid CPUs (main PC benchmark)**. Symptom: image embedding on the CPU took 9.9 s per image, against 2.6 s in 0.4.3-beta. Cause: 0.4.4 capped background AI work on a hybrid CPU at 4 threads (a quarter of the logical processors, 2 to 4). Fix (user rule): background AI work uses every efficiency core (12 on the main PC), still E-cores only. Uniform CPUs keep a quarter of the logical processors. A setting for this, and a benchmark step that recommends a thread count on uniform CPUs, are planned for 0.4.5. This only matters on PCs whose models run on the CPU; the main PC embeds on the NPU.

## Checked

- Tests and clippy (`-D warnings`) for `br-core`, `br-worker`, `br-agent` and `br-ui`: all pass.
- Main PC, signed hotfix installer (2026-12-03): installed over 0.4.4-beta; the worker logged `cpu: hybrid, 20 logical, 12 efficiency`, and OCR, the embedder and the NSFW gate loaded on the NPU in the background. Synthetic speech played through the speakers started the Whisper load: `whisper: loading in the background`, the transcription requests got "Model loading" at once, the worker ran at full speed and logged `preload: whisper ready in 5796 ms` (compile cache warm). No `ocr took over` lines and no OCR timeouts. The segments held during the load filled the 8-segment queue once and the oldest was dropped, as before.
- Not checked: a cold Whisper compile (empty cache) with this build, and the "Replay cannot check screen text right now" banner on screen (the agent logs the warning only when it starts, not when it clears).
