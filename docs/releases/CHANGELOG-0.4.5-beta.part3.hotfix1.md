# BetterRecall 0.4.5-beta.part3.hotfix1: changelog (fixes and problems)

Covers `v045-hf1` on top of 0.4.5-beta.part3 (`dd3f4f7`). Source: the user's report on the main PC with part3 installed (Settings > Models, 2026-12-06).

Status is "fixed" unless an entry says otherwise. Like the earlier hotfixes, this one skips the sandbox recheck and the VirusTotal check.

## Models

- **NER row named the old model and counted both variants (main PC, part3).** Symptom: Settings > Models listed "NER, Name and address redaction, 266.6 MB, Not installed" and offered "Download Minimal (266.6 MB)". The model that downloads is BetterRecall NER 1.0, and each PC needs only one of its two variants (132.3 MB on the processor). Causes:
  - The agent's component table still had the old title.
  - The NER variant choice is written into `selection.json` only when an OCR, NER or embedding setting changes. An install upgraded from part2 never changed one, so nothing left the other variant out of the sizes. The download itself already fetched only the variant in use.

  Fix: the row is titled "BetterRecall NER 1.0, Redaction of names, addresses and other personal data". At start the agent writes the NER variant this PC uses into `selection.json` when the file holds no NER choice yet. Only the NER entry changes, and nothing is deleted, so the embedding precision chosen by the benchmark and the OCR choice stay.
- **The model is called BetterRecall NER 1.0 everywhere.** The "Model files needed on this PC" bar takes the same title. The warning shown when text recognition is retried without the model now names "the personal data detector (BetterRecall NER 1.0)" instead of "the name and address detector (NER)", in all 10 languages.
- **The OCR model card is called BetterRecall OCR** (it was "OCR").
- **Download buttons came last.** The "Download Minimal / Download Full" row now sits at the top of the Models page, under the "Model files needed on this PC" bar and above the Edition card.
- **Each model showed up twice (user report).** The Models page had separate choice cards at the top ("Text recognition (OCR)", the embedding precision card) and a download card per model further down, so OCR and Embedding looked doubled. Now each model has one card: the download row on top and its choices in a folding section at the bottom, folded by default and showing what is chosen. OCR: "Model and quantization". Embedding: "Precision", with the INT8 or FP16 notice. NER: "Quantization" (new, below).
- **NER quantization choice (new).** New setting `inference.nerPrecision` (`auto`, `full`, `int8`). `auto` keeps the rule from part3: INT8 on the processor, Full on an iGPU or GPU. `full` uses `model.onnx` on any device. `int8` uses `model.int8.onnx` and runs NER on the processor, because the INT8 mix is an ONNX Runtime CPU graph. The worker, agent (selection, tidy and worker restart), Setup and the Models page follow it. Only the chosen file is downloaded.
- **The INT8 or FP16 notice can be closed.** Closing it saves its id in the new setting `ui.noticesHidden` (comma-separated notice ids), so it stays closed.
- **The INT8 or FP16 note named the wrong devices.** Since part3, INT8 runs only on the processor (ONNX Runtime) and is never tried on an Intel NPU or GPU, but the note said INT8 was usually faster on NPUs. It now says "INT8 runs on the processor; FP16 also runs on Intel NPUs and graphics." Updated in all 10 languages.

## Benchmark

- **Old recommendations stayed on the Benchmark page (main PC, part3).** Symptom: the page offered "Apply selected" for recommendations from a benchmark run the evening before (encoder, encoder adapter, frame rate, bitrate). The PC's load and the settings may have changed since. Fix: recommendations of a benchmark older than one hour are no longer shown. The measured numbers stay, and the page says to run the benchmark again for new recommendations.
- **Switching pages cancelled the benchmark.** A run now keeps going when you open another page. A "Cancel benchmark" button sits beside "Run benchmark" at all times and is active while a run is going. Hiding the window still cancels the run.

## Old NER model removed

- The export pipeline of the stock NER model (`Wismut/nym-pii-multilingual-small`) is gone: `Scripts/models/export_ner.py`, its `prepare_all.py` step, its download pin in `common.py`, and its rows in `Scripts.md` and `Scripts/models/README.md`. BetterRecall NER 1.0 is staged with `Scripts/models/stage_ner.py`.
- `LICENSING.md` lists BetterRecall NER 1.0 (`Celarvel/BetterRecall-NER-1.0`, a fine-tune of `Wismut/nym-pii-multilingual-small`, MIT) instead of the stock model.

## Checked

- `br-agent` models tests (22, 1 new: the start-time NER choice is written once, keeps an OCR choice and does not overwrite an existing NER choice): pass.
- Translation catalogs (`i18n_catalog.py check`): pass.
- `br-ui` tests (203, 1 new: recommendations older than an hour are dropped), `br-agent`, `br-contracts`, `br-fetch` tests, and workspace clippy (`-D warnings`): pass.
- `br-contracts` (NER precision rules), `br-agent` (pinned worker keys gain `inference.nerPrecision`), `br-worker`, `br-installer`, `br-fetch`, `br-conformance` tests: pass. `embedding_scheduler_tests` failed once under the full parallel run and passed three times alone (timing).
- Screenshots of the release UI in mock mode in Windows Sandbox: Models page (download row on top, one card per model with folded choices, OCR, Embedding and NER unfolded, closable INT8 notice, BetterRecall NER 1.0 at 132.3 MB), Benchmark page (Cancel benchmark beside Run benchmark, old recommendations hidden). Not checked there: a live run kept going across page switches.
- Main PC, NER row and sizes after the update: pending.
