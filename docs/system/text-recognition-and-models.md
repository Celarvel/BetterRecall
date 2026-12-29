# Text recognition and models

This page describes the AI models that run on the PC, which device runs them and how they are downloaded.

## What it does

All models run locally. One reads the text on the screen, one makes captures searchable by meaning, one filters explicit images, one finds names and addresses for redaction, and one turns speech into text. BetterRecall picks the AI accelerator, the graphics card or the processor by itself. The Models page downloads, changes and removes models. Until a model is there, the function that needs it says so.

## The models

| Model | Purpose | Full | Minimal | Lite |
|---|---|---|---|---|
| BetterRecall Embedding (1.2 in 0.8.0) | Search by meaning for text and images, first stage of the explicit-image filter | Yes | Yes | Text-only version |
| Celarvel NSFW Filter (1.1 in 0.8.0) | Explicit-image filter | Yes | Yes | Yes |
| BetterRecall OCR (2.0 and 2.0 Lite in 0.8.0) | Text recognition | Yes | Yes | Yes |
| BetterRecall NER 1.0 | Names, addresses and other private values | Yes | Yes | No |
| SigLIP 2 | Image search if the main model does not fit the device | If needed | No | No |
| Whisper large-v3-turbo, small, base | Speech to text | Yes | On demand | No |
| Silero VAD | Finds speech | Yes | On demand | No |

Minimal is a download choice in Setup and on the Models page. It is not an edition.

## How it works

**Download.** The list of files is part of the program: names, sizes and hashes for one fixed version of the model repository on Hugging Face. Only files that this PC can use are loaded. A download goes on after a break. Every file is checked before it is used. A new version is loaded beside the old one and put in place in one step. Only one program at a time may change the model folder.

**Devices.** Intel devices run through OpenVINO, graphics cards through DirectML, Qualcomm accelerators through QNN and the processor through ONNX Runtime or OpenVINO. With `auto` the agent chooses the device and may change it while the app runs (0.8.0, see "Automatic balancing" in [Agent and worker](agent-and-worker.md)). If a model fails twice in a row, it moves to another device until the worker restarts.

**Text recognition.** A first model finds the lines, a second one reads them. Text in other scripts goes to the model for that script. Windows' own text recognition can be chosen instead.

**Search vectors.** Text and image each become a list of 768 numbers (`index.dim`). Image detail is chosen automatically.

**Explicit-image filter.** The levels are Normal (search model only), High (filter model) and Strictest (both). New installations start with Normal since 0.8.0. The filter checks screens before they become visible. If it cannot check, the screen stays hidden and is tried again later.

**Names.** The name model runs with the text recognition of a capture. Its results are checked, for example card numbers by their check digit, and joined with the fixed patterns.

## Features

### Benchmark, models, updates and approvals in the agent

| Feature | Code entry point | Notes |
|---|---|---|
| Model catalog & download | `rust/crates/br-agent/src/host/models.rs`, `download_models` | Downloads the model set of the edition or single models. Since 0.8.0 a download by the agent shows its progress and can be stopped. |
| Edition sizes = download selection | `rust/crates/br-agent/src/host/agent_host/model_files.rs`, `AgentHost::keep_measured_files` | The sizes on the Models page and the download use the same list of files. |
| Models later after edition change | `rust/crates/br-agent/src/host/agent_host/model_updates.rs`, `AgentHost::apply_setup_models_later` | If the user chose "Install models later" in Setup, the missing set is only offered. |
| Stale model & edition pruner | `rust/crates/br-agent/src/host/agent_host/model_updates.rs`, `AgentHost::prune_stale_models` | Deletes models and variants that this PC does not use, only after the new set is complete. |
| Filter model on demand | `rust/crates/br-agent/src/host/agent_host/model_fetch.rs`, `AgentHost::filter_model_lacking` | New in 0.8.0. The model of the explicit-image filter is loaded only when the chosen level needs it. |
| Outdated head fetch | `rust/crates/br-agent/src/host/models.rs`, `head_update` | New in 0.8.0. From Embedding 1.1 to 1.2 only the small filter part is loaded. |

### Engines and devices

| Feature | Code entry point | Notes |
|---|---|---|
| Real inference engine | `rust/crates/br-worker/src/engine/real.rs`, `RealEngine::new` | Answers at once and loads the models in the background. After 2 failures in a row a model moves to another device. |
| OCR/embed run outside engine lock | `rust/crates/br-worker/src/engine/real.rs`, `RealEngine::paddle_read` | Models run without blocking each other. Each device takes one job at a time, text and speech first. |
| Unbenched device order | `rust/crates/br-worker/src/engine/balance.rs`, `unmeasured_rank` | Order of devices before the first benchmark. Small models first in Lite. |
| Bench balance rows deferred | `rust/crates/br-worker/src/engine/balance.rs`, `BalanceStore::defer_writes` | Results of a benchmark are saved only when it finishes. |
| Balance of devices | `rust/crates/br-worker/src/engine/balance.rs`, `pick` | Spreads the models over AI accelerator, graphics card and processor within limits for time and memory. |
| Device policy & budget pick | `rust/crates/br-worker/src/inference/device_selection.rs`, `DevicePolicy::choose_in_budget` | Takes the fastest device that gives correct results and fits the memory limit. |
| Chosen device wins | `rust/crates/br-worker/src/inference/device_selection.rs`, `DevicePolicy::preference` | `inference.device`: `auto` prefers the AI accelerator while it is fast enough. A chosen device wins. |
| Device cache per setting | `rust/crates/br-worker/src/inference/device_selection.rs`, `DeviceCache::merged_for_write` | Remembers up to 6 earlier choices, so going back to an old setting needs no new test. |
| OpenVINO C API backend | `rust/crates/br-worker/src/inference/openvino.rs`, `OpenVinoBackend::try_create` | Intel AI accelerator, Intel graphics and processor. |
| ONNX Runtime backend | `rust/crates/br-worker/src/inference/onnx.rs`, `OnnxBackend::new` | Qualcomm accelerator, graphics cards through DirectML, processor, and AMD as an experiment. |
| AMD WinML EP catalog | `rust/crates/br-worker/src/inference/winml_catalog.rs`, `amd_providers` | Experimental, `inference.amdExperimental`: AMD devices through Windows ML on Windows 11 24H2 or newer. Not tested on AMD hardware. |
| AMD CPU-ref cache | `rust/crates/br-worker/src/inference/amd_checked.rs`, `AmdChecked::record` | Each AMD device must give the same results as the processor before it is used. |
| DXGI adapter & GPU picker | `rust/crates/br-worker/src/inference/gpu_selection.rs`, `GpuSelection::resolve` | `inference.gpuAdapter`: automatic or by name. |
| Compiled graph cache | `rust/crates/br-worker/src/inference/compile_cache.rs`, `CompileCache::classify` | Compiled models are kept per model, device and driver version. |
| Needed & used model tracker | `rust/crates/br-worker/src/models/needs.rs`, `need` | `models-needed.json` and `models-used.json` in the cache folder say which files are missing and which are used. |

### Models

| Feature | Code entry point | Notes |
|---|---|---|
| Model catalog & manifests | `rust/crates/br-worker/src/models/catalog.rs`, `ModelCatalog::load` | Reads which models are installed from their `manifest.json` files. |
| Multimodal & Lite embedder | `rust/crates/br-worker/src/models/embedder.rs`, `Embedder::embed_image` | Turns text and images into search vectors: BetterRecall Embedding (1.2 since 0.8.0), SigLIP 2, or a text-only model in Lite. `inference.imageTokens` sets the image detail. |
| Mmap BF16 token table | `rust/crates/br-worker/src/models/embedding_table.rs`, `EmbeddingTable::open` | Reads the word table from the file as needed instead of loading it whole. |
| SentencePiece Gemma tokenizer | `rust/crates/br-worker/src/models/tokenizer.rs`, `GemmaTokenizer::encode` | Splits text into the pieces that the search model reads. |
| Image patch preprocessor | `rust/crates/br-worker/src/models/image_pipeline.rs`, `ImagePipeline::to_patches` | Brings images into the form that the search model reads and keeps the proportions. |
| Matryoshka slice & L2 norm | `rust/crates/br-worker/src/vectors.rs`, `VectorMath::matryoshka` | Shortens vectors to `index.dim` and refuses broken values. |
| Fail-closed NSFW gate | `rust/crates/br-worker/src/models/nsfw_gate.rs`, `NsfwGate::load` | `privacy.nsfwFilter` with the levels Normal, High and Strictest (`privacy.nsfwLevel`). If the model is missing or returns nonsense, the screen stays hidden. |
| Celarvel NSFW CNN filter | `rust/crates/br-worker/src/models/nsfw_filter.rs`, `NsfwFilter::score` | The separate filter model looks at the whole screen in cells (1.1 since 0.8.0). |
| Embedding 1.2 NSFW head | `rust/crates/br-worker/src/models/nsfw_head.rs`, `NsfwHead::score` | The filter part of the search model. `privacy.nsfwThreshold` acts between 0.3 and 0.95 (0.7.1: from 0.5). |
| NSFW precision & device picker | `rust/crates/br-worker/src/inference/nsfw_precision.rs`, `pick_device_in_budget` | Picks precision and device of the filter (`privacy.nsfwPrecision`, `privacy.nsfwDevice`). On an NPU only fp16 runs, whatever is set: int8 gave about 0 for every picture there. Without the fp16 file the filter uses another device and the file is asked for. |
| ONNX OCR runner | `rust/crates/br-worker/src/models/ocr/paddle_ocr.rs`, `PaddleOcr::read` | Finds text lines and reads them with BetterRecall OCR or OCR Lite. At most 3,000 lines per screen. |
| Reading order of right-to-left lines (0.8.0) | `rust/crates/br-worker/src/models/ocr/direction.rs`, `reading_order` | OCR 2.0 returns Arabic, Persian and Urdu as drawn, from left to right. This puts the line into reading order. `OcrLine.edges` then holds the place of each character, and redaction uses it. |
| Question before Lite (0.8.0) | `rust/crates/br-contracts/src/ocr_models.rs`, `ask_before_lite` | If the benchmark prefers Lite while the full model runs, the full model stays and the Benchmark page suggests Lite with the languages that are lost. |
| Dictionaries (0.8.0) | `rust/crates/br-contracts/src/ocr_models.rs`, `OcrModel::dict` | `dict-2.txt` for OCR 2.0, `dict-vi.txt` for 2.0 Lite. |
| OCR geometry, CTC & router | `rust/crates/br-worker/src/models/ocr/ocr_math.rs`, `OcrMath::boxes` | Geometry, decoding and the choice of the model for each script. |
| Long low lines in parts | `rust/crates/br-worker/src/models/ocr/ocr_math.rs`, `OcrMath::join_parts` | Reads very long lines in overlapping parts and joins them. |
| Windows WinRT OCR fallback | `rust/crates/br-worker/src/models/ocr/windows_ocr.rs`, `WindowsOcr::read` | `ocr.engine` set to `windows`, or on battery with the matching `inference.laptopMode`. It does not stand in while the other model loads. |
| OCR benchmark & picker | `rust/crates/br-worker/src/models/ocr/bench.rs`, `measure` | Compares model, precision and device with a known text. |
| PII NER 1.0 detector | `rust/crates/br-worker/src/models/ner/pii_ner.rs`, `PiiNer::find` | Finds names, addresses, phone numbers, mail addresses, IDs and dates for redaction. |
| NER failure backoff gate | `rust/crates/br-worker/src/models/ner/ner_gate.rs`, `NerGate::apply` | Pauses the name model for 10 minutes after repeated failures. The text is still returned with a warning. |
| Silero VAD speech gate | `rust/crates/br-worker/src/audio/silero_vad.rs`, `SileroVad::speech_ms` | Finds out if there is speech at all before the speech model runs. |
| Speech to text | `rust/crates/br-worker/src/audio/whisper_genai.rs`, `WhisperGenAi::transcribe` | Turns speech into text on the AI accelerator or the processor. |
| Whisper selector & bench | `rust/crates/br-worker/src/audio/whisper_choice.rs`, `WhisperModel::pick` | `audio.whisperModel`: large-v3-turbo, small or base. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Whisper keep-up check | `rust/crates/br-contracts/src/whisper_models.rs`, `keeps_up` | A speech model is kept only if it is fast enough. |
| Model pick & memory budget | `rust/crates/br-contracts/src/model_pick.rs`, `pick_in_budget` | The most accurate model that is fast enough and fits the memory limit. |
| Hardware load solver | `rust/crates/br-contracts/src/hw_balance.rs`, `solve` | Solves the split of the models over the devices. |
| Inference.amdExperimental | `rust/crates/br-contracts/src/settings.rs`, `InferenceSettings.amd_experimental` | Experimental AMD devices. |
| Privacy.nsfwLevel | `rust/crates/br-contracts/src/settings.rs`, `PrivacySettings.nsfw_level` | `fast`, `balanced` or `strongest`. New installs start with `fast`. An older file without the key keeps `strongest`. |
| Ocr.model | `rust/crates/br-contracts/src/settings.rs`, `OcrSettings.model` | `auto`, `medium` or `lite`. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Models management page | `rust/crates/br-ui/src/views/models_page.rs`, `ModelsView::new` | Download, choose and remove models, change the edition. |
| Engine & AMD Experimental UI | `rust/crates/br-ui/src/views/engine_choice.rs`, `runtime_pairs` | Marks the choice of the benchmark and warns before a new index. |

### Model download

| Feature | Code entry point | Notes |
|---|---|---|
| Pinned HF model catalog | `rust/crates/br-fetch/src/catalog.rs`, `Catalog::embedded` | The list of all model files with sizes and hashes, for one fixed version of the model repository. |
| Per-PC backend model selector | `rust/crates/br-fetch/src/selection.rs`, `Selection::for_hardware` | Loads only files that this PC can use. |
| Resumable hash-checked downloader | `rust/crates/br-fetch/src/download.rs`, `install_components` | Downloads over HTTPS, goes on after a break and checks the hash of every file. |
| Staged model update | `rust/crates/br-fetch/src/staged.rs`, `stage` | New versions are loaded beside the old ones and put in place in one step. |
| Installed-model file check | `rust/crates/br-fetch/src/download.rs`, `files_present` | A model counts as installed when all its files have the right size. |
| Models directory lock | `rust/crates/br-fetch/src/download.rs`, `ModelsDirLock::acquire` | Only one program writes to the model folder at a time. |
| Component uninstaller & pruner | `rust/crates/br-fetch/src/download.rs`, `remove_components` | Removes models and unused variants. |

## Settings

See `ocr.*`, `inference.*`, `privacy.nsfw*` and `audio.whisperModel` in [settings](settings.md).

## Known limits

- Models make mistakes. Text recognition misses small or unusual text, and the filters can miss a picture or hide a harmless one.
- AMD support is experimental and not tested on AMD hardware. It does not cover speech.
- PCs with an ARM processor are not supported.
- A change of the search model needs a new index for older captures. This runs in the background and can take long.
