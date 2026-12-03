# BetterRecall 0.4.5-beta: changelog

Covers `v045` on top of 0.4.4-beta.hotfix3 (`35b92d8`).

Status is "fixed" unless an entry says otherwise. Plan: [v0.4.5-plan.md](../v0.4.5-plan.md); OCR details: [v0.4.5-vi-ocr-plan.md](../v0.4.5-vi-ocr-plan.md).

## From 0.4.4-beta.hotfix3 (never released on its own)

- **Windows Hello prompt behind BetterRecall** and **"Replay cannot check screen text" during Unlock**: see [CHANGELOG-0.4.4-beta.hotfix3.md](CHANGELOG-0.4.4-beta.hotfix3.md).

## OCR

- **All text recognisers installed (user decision D1)**. Every install keeps all OCR recognisers (main, Cyrillic, Korean, Arabic, Devanagari, Thai, Greek, Tamil, Telugu). The agent no longer deletes the scripts no read used after a benchmark, and Setup selects again the ones 0.4.3 to 0.4.4 deleted, so an upgrade downloads them.
- **Russian and other scripts read as punctuation (main PC test, D2)**. Symptom: "Россия, Москва: погода сегодня" was read as `, :` at 0.89 confidence; Ukrainian and Greek lost their letters too. Cause: the main recogniser drops characters its dictionary lacks, and confidence is the mean over the characters it kept, so the read stayed above the 0.85 retry line and the script recognisers were never asked (and were only loaded for profile languages). Fix: every installed recogniser takes part; a box also counts as weak when it has fewer than 0.5 characters per unit of width/height (boxes at least 4 times wider than tall; correct reads measured at 1.0 or more). Weak boxes are retried in this order: the recogniser the read's letters point to, recent winners, then the rest in turn, at most 3 per box per read, so a script nobody guessed is reached within a few reads. Recognisers after the first load on first use and are freed after 10 minutes unused; a good read never loads them.
- **Laptop mode and languages Windows OCR lacks**. With Vietnamese (or another language Windows OCR has no pack for, but PaddleOCR reads) among the OCR languages, the power-limited laptop mode keeps PaddleOCR instead of switching to Windows OCR.
- **Manifest field `replacesMain`** for a recogniser whose dictionary holds all of main's (the Vietnamese one): it reads first and main is not loaded.

## Inference

- **CPU threads**. New setting `inference.cpuThreads` (Settings > Inference > "CPU threads for background AI"): Auto (0, the default) or a fixed count from 1 up to the PC's logical processors (at most 64). A fixed count applies on any CPU and covers image and text embedding, PaddleOCR, the NSFW gate and Whisper on the CPU. On a hybrid CPU, a fixed count above the number of efficiency cores also lets OpenVINO use the performance cores. Auto keeps the 0.4.4-beta.hotfix1 rule on hybrid CPUs (every efficiency core). On CPUs without efficiency cores, Auto now uses the benchmark's pick: the benchmark times CPU embedding at 2, 4, half and all but one of the logical processors and keeps the fewest threads within 10% of the fastest, at most half the logical processors. Before a benchmark, Auto uses a quarter of the logical processors, at least 2, as before. The pick is stored in `cache\cpu-threads.json` for the worker and in the benchmark report (`cpuThreads`). The worker logs `cpu threads: N (setting|auto-hybrid|auto-bench|auto-default)` after its `cpu:` line. Changing the setting restarts the worker.

## Checked

- OCR: unit tests for the coverage rule, script hints, retry order, recogniser order with `replacesMain`, the Windows-OCR language rule and Setup's selection; worker tests with a mock backend: a wide box main reads as one character is read by the second recogniser, which loads once; good reads never load it. The agent test for pruning now keeps OCR scripts.

- Unit tests for the setting (defaults, validation, worker hand-off), the thread rule and the pick (candidates, 10% rule, cap, ties), the benchmark step order, the `benchThreads` worker op and its client.
- Real benchmark on a uniform CPU: pending (not run on the build PC).
- Settings card look: pending (UI not started on the build PC).
