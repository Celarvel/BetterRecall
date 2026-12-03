# BetterRecall 0.4.5-beta: changelog

Covers `v045` on top of 0.4.4-beta.hotfix3 (`35b92d8`).

Status is "fixed" unless an entry says otherwise.

## Inference

- **CPU threads**. New setting `inference.cpuThreads` (Settings > Inference > "CPU threads for background AI"): Auto (0, the default) or a fixed count from 1 up to the PC's logical processors (at most 64). A fixed count applies on any CPU and covers image and text embedding, PaddleOCR, the NSFW gate and Whisper on the CPU. On a hybrid CPU, a fixed count above the number of efficiency cores also lets OpenVINO use the performance cores. Auto keeps the 0.4.4-beta.hotfix1 rule on hybrid CPUs (every efficiency core). On CPUs without efficiency cores, Auto now uses the benchmark's pick: the benchmark times CPU embedding at 2, 4, half and all but one of the logical processors and keeps the fewest threads within 10% of the fastest, at most half the logical processors. Before a benchmark, Auto uses a quarter of the logical processors, at least 2, as before. The pick is stored in `cache\cpu-threads.json` for the worker and in the benchmark report (`cpuThreads`). The worker logs `cpu threads: N (setting|auto-hybrid|auto-bench|auto-default)` after its `cpu:` line. Changing the setting restarts the worker.

## Checked

- Unit tests for the setting (defaults, validation, worker hand-off), the thread rule and the pick (candidates, 10% rule, cap, ties), the benchmark step order, the `benchThreads` worker op and its client.
- Real benchmark on a uniform CPU: pending (not run on the build PC).
- Settings card look: pending (UI not started on the build PC).
