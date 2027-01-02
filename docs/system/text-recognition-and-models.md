# Text recognition and models

This page describes the AI models that run on the PC, which device runs them and how they are downloaded.

## What it does

All models run locally. One reads the text on the screen, one makes captures searchable by meaning, one filters explicit images, one finds names and addresses for redaction, and one turns speech into text. BetterRecall picks the AI accelerator, the graphics card or the processor by itself. The Models page downloads, changes and removes models. Until a model is there, the function that needs it says so.

## The models

| Model | Purpose | Full | Minimal | Lite |
|---|---|---|---|---|
| BetterRecall Embedding (1.2 in 0.8.0) | Search by meaning for text and images, first stage of the explicit-image filter | Yes | Yes | Text-only version |
| Celarvel NSFW Filter (1.1 in 0.8.0) | Explicit-image filter | Yes | Yes | Yes |
| Celarvel Text NSFW Filter (1.0 Lite, new in 0.8.0) | Explicit-text check of each window | Yes | Yes | Yes |
| BetterRecall OCR (2.0 and 2.0 Lite in 0.8.0) | Text recognition | Yes | Yes | Yes |
| BetterRecall NER (2.0 in 0.8.0) | Names, addresses and other private values | Yes | Yes | No |
| SigLIP 2 | Image search if the main model does not fit the device | If needed | No | No |
| Whisper large-v3-turbo, small, base | Speech to text | Yes | On demand | No |
| Silero VAD | Finds speech | Yes | On demand | No |

Minimal is a download choice in Setup and on the Models page. It is not an edition.

## How it works

**Download.** The list of files is part of the program: names, sizes and hashes for one fixed version of the model repository on Hugging Face. Only files that this PC can use are loaded. A download goes on after a break. Every file is checked before it is used. A new version is loaded beside the old one and put in place in one step. Only one program at a time may change the model folder.

**Devices.** Intel devices run through OpenVINO, graphics cards through DirectML, Qualcomm accelerators through QNN and the processor through ONNX Runtime or OpenVINO. With `auto` the agent chooses the device and may change it while the app runs (0.8.0, see "Automatic balancing" in [Agent and worker](agent-and-worker.md)). If a model fails twice in a row, it moves to another device until the worker restarts.

**Text recognition.** A first model finds the lines, a second one reads them. Text in other scripts goes to the model for that script. Windows' own text recognition can be chosen instead.

**Search vectors.** Text and image each become a list of 768 numbers (`index.dim`). Image detail is chosen automatically.

**Explicit-image filter.** The levels are Fast (search model only), Normal (search model, and the filter model takes a second look before a screen is dropped) and Strict (the filter model checks every screen too). A screen that only the search model blocks is dropped at Normal and Strict when the filter gives at least a hint (borderline score 0.02); this keeps harmless text pages, which the search model often takes for explicit. New installations start with Normal since 0.8.0. The filter checks screens before they become visible. If it cannot check, the screen stays hidden and is tried again later.

**Explicit text.** With `privacy.nsfwText` the text of each window is scored on its own, block by block, by a small text model (Celarvel-Text-NSFW-Filter 1.0 Lite, int8, 4.4 MB, on the processor). A window is explicit when its highest block scores 2.56, or 2.18 with a title of 1.26. Its visible area is painted black in the saved picture and in replay pictures, and its lines, the title and the site are left out before anything is stored. When 90 % of the screen would be black, the screen is not stored. If the check fails, screens are stored as they are; after three failures in a row there is a notification and a banner. Live pictures (`capture_app_now` and a Recall Gate `screenshot` with the source `now`) use the text that redaction reads anyway: an explicit window is black, and nothing is sent when it fills the picture or the check fails. Without text recognition or without the model they are sent as before. A stored capture is not checked again. The model (`adult-text`, 4.4 MB) is part of every download set. An install without it fetches it in the background while `privacy.nsfwFilter` and `privacy.nsfwText` are on, unless the user removed it on the Models page or left the models for later. Without it nothing is covered, and a note in Settings says so.

**Names.** The name model runs with the text recognition of a capture. Its results are checked, for example card numbers by their check digit, and joined with the fixed patterns.

## Features

### Models, updates and approvals in the agent

| Feature | Code entry point | Notes |
|---|---|---|
| Model catalog & download | `rust/crates/br-agent/src/host/models.rs`, `download_models` | Downloads the model set of the edition or single models. Since 0.8.0 a download by the agent shows its progress and can be stopped. |
| Edition sizes = download selection | `rust/crates/br-agent/src/host/agent_host/model_files.rs`, `AgentHost::effective_catalog` | The sizes on the Models page and the download use the same list of files. |
| Models later after edition change | `rust/crates/br-agent/src/host/agent_host/model_updates.rs`, `AgentHost::apply_setup_models_later` | If the user chose "Install models later" in Setup, the missing set is only offered. |
| Stale model & edition pruner | `rust/crates/br-agent/src/host/agent_host/model_updates.rs`, `AgentHost::prune_stale_models` | Deletes models and variants that this PC does not use, only after the new set is complete. |
| Filter model on demand | `rust/crates/br-agent/src/host/agent_host/model_fetch.rs`, `AgentHost::filter_model_lacking` | New in 0.8.0. The model of the explicit-image filter is loaded only when the chosen level needs it. |
| Outdated head fetch | `rust/crates/br-agent/src/host/models.rs`, `head_update` | New in 0.8.0. From Embedding 1.1 to 1.2 only the small filter part is loaded. |

### Engines and devices

| Feature | Code entry point | Notes |
|---|---|---|
| Real inference engine | `rust/crates/br-worker/src/engine/real.rs`, `RealEngine::new` | Answers at once and loads the models in the background. After 2 failures in a row a model moves to another device. |
| OCR/embed run outside engine lock | `rust/crates/br-worker/src/engine/real.rs`, `RealEngine::paddle_read` | Models run without blocking each other. Each device takes one job at a time, text and speech first. |
| Device of the search model | `rust/crates/br-worker/src/engine/real/search_model.rs`, `select_embedder` | Loads the search model on the device that the agent names. Without a named device it takes a fixed order: the first device that loads the model and passes the test. |
| Chosen device wins | `rust/crates/br-worker/src/inference/device_selection.rs`, `DevicePolicy::allowed` | `inference.device`: a chosen device wins over the automatic choice. If it fails, the processor stands in. |
| OpenVINO C API backend | `rust/crates/br-worker/src/inference/openvino.rs`, `OpenVinoBackend::try_create` | Intel AI accelerator, Intel graphics and processor. |
| ONNX Runtime backend | `rust/crates/br-worker/src/inference/onnx.rs`, `OnnxBackend::new` | Qualcomm accelerator, graphics cards through DirectML, processor, and AMD as an experiment. |
| AMD WinML EP catalog | `rust/crates/br-worker/src/inference/winml_catalog.rs`, `amd_providers` | Experimental, `inference.amdExperimental`: AMD devices through Windows ML on Windows 11 24H2 or newer. Not tested on AMD hardware. |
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
| Fail-closed NSFW gate | `rust/crates/br-worker/src/models/nsfw_gate.rs`, `NsfwGate::load` | `privacy.nsfwFilter` with the levels Fast, Normal and Strict (`privacy.nsfwLevel`). If the model is missing or returns nonsense, the screen stays hidden. |
| Celarvel NSFW CNN filter | `rust/crates/br-worker/src/models/nsfw_filter.rs`, `NsfwFilter::score` | The separate filter model looks at the whole screen in cells (1.1 since 0.8.0). |
| Embedding 1.2 NSFW head | `rust/crates/br-worker/src/models/nsfw_head.rs`, `NsfwHead::score` | The filter part of the search model. `privacy.nsfwThreshold` acts between 0.3 and 0.95 (0.7.1: from 0.5). |
| NSFW precision per device | `rust/crates/br-worker/src/inference/nsfw_precision.rs`, `order` | Precision of the filter (`privacy.nsfwPrecision`), checked against fp32 at each load. The saved choice also depends on whether the built-in graphics may be used at the moment. On an NPU only fp16 runs, whatever is set: int8 gave about 0 for every picture there. Without the fp16 file the filter uses another device and the file is asked for. |
| ONNX OCR runner | `rust/crates/br-worker/src/models/ocr/paddle_ocr.rs`, `PaddleOcr::read` | Finds text lines and reads them with BetterRecall OCR or OCR Lite. At most 3,000 lines per screen. |
| Explicit text check (0.8.0) | `rust/crates/br-agent/src/privacy/window_text.rs`, `split`, `note`; `rust/crates/br-worker/src/models/explicit_text.rs`, `ExplicitText` | Splits the text by window and scores the title and each text block. The highest block counts, so one explicit paragraph is found in a full window. Model: Celarvel-Text-NSFW-Filter 1.0 Lite (int8, 10 languages). Runs while `privacy.nsfwText` is on and the model is installed. An explicit window is covered in the picture, and its text and title are not saved. The log gets scores, never text. |
| Order of the text on a screen (0.8.0) | `rust/crates/br-agent/src/privacy/text_blocks.rs`, `TextBlocks::order` | Groups the lines into blocks and columns by gaps, edges and text height. A column with at least 40 % of the text comes first. Blocks are split by an empty line. Redaction still works on all lines in its own order. |
| Icons read as letters (0.8.0) | `rust/crates/br-worker/src/models/ocr/icons.rs`, `joined`, `mark_alone` | Marks single signs made up from icons and profile pictures. They are left out of the saved text only. When the model is sure, the sign stays. |
| Letters that look the same (0.8.0) | `rust/crates/br-worker/src/models/ocr/look_alikes.rs`, `one_script` | Keeps one word in one script, so a Latin word gets no Cyrillic or Greek letter. |
| Lost spaces (0.8.0) | `rust/crates/br-worker/src/models/ocr/ocr_math.rs`, `add_lost_spaces` | Puts back a space where the gap between two letters is wide. |
| Reading order of right-to-left lines (0.8.0) | `rust/crates/br-worker/src/models/ocr/direction.rs`, `reading_order` | OCR 2.0 returns Arabic, Persian and Urdu as drawn, from left to right. This puts the line into reading order. `OcrLine.edges` then holds the place of each character, and redaction uses it. |
| Dictionaries (0.8.0) | `rust/crates/br-contracts/src/ocr_models.rs`, `OcrModel::dict` | `dict-2.txt` for OCR 2.0, `dict-vi.txt` for 2.0 Lite. |
| OCR geometry, CTC & router | `rust/crates/br-worker/src/models/ocr/ocr_math.rs`, `OcrMath::boxes` | Geometry, decoding and the choice of the model for each script. |
| Long low lines in parts | `rust/crates/br-worker/src/models/ocr/ocr_math.rs`, `OcrMath::join_parts` | Reads very long lines in overlapping parts and joins them. |
| Windows WinRT OCR fallback | `rust/crates/br-worker/src/models/ocr/windows_ocr.rs`, `WindowsOcr::read` | `ocr.engine` set to `windows`, or on battery with the matching `inference.laptopMode`. It does not stand in while the other model loads. |
| PII NER 2.0 detector | `rust/crates/br-worker/src/models/ner/pii_ner.rs`, `PiiNer::find` | Finds names, addresses, phone numbers, mail addresses, IDs and dates for redaction. |
| NER failure backoff gate | `rust/crates/br-worker/src/models/ner/ner_gate.rs`, `NerGate::apply` | Pauses the name model for 10 minutes after repeated failures. The text is still returned with a warning. |
| Silero VAD speech gate | `rust/crates/br-worker/src/audio/silero_vad.rs`, `SileroVad::speech_ms` | Finds out if there is speech at all before the speech model runs. |
| Speech to text | `rust/crates/br-worker/src/audio/whisper_genai.rs`, `WhisperGenAi::transcribe` | Turns speech into text on the AI accelerator or the processor. |
| Whisper selector | `rust/crates/br-worker/src/audio/whisper_choice.rs`, `WhisperModel::pick` | `audio.whisperModel`: large-v3-turbo, small or base. Automatic takes the largest size that the preset allows. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Limits of the presets | `rust/crates/br-contracts/src/hw_balance.rs`, `plan_memory_limit_mb` | Memory limit from the preset, the user's own limit and the free memory. The split over the devices is planned in the agent, see [Agent and worker](agent-and-worker.md). |
| Inference.amdExperimental | `rust/crates/br-contracts/src/settings.rs`, `InferenceSettings.amd_experimental` | Experimental AMD devices. |
| Privacy.nsfwLevel | `rust/crates/br-contracts/src/settings.rs`, `PrivacySettings.nsfw_level` | `fast`, `balanced` or `strongest`. New installs start with `balanced` (Normal). An older file without the key keeps `strongest`. |
| Ocr.model | `rust/crates/br-contracts/src/settings.rs`, `OcrSettings.model` | `auto`, `medium` or `lite`. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Models management page | `rust/crates/br-ui/src/views/models_page.rs`, `ModelsView::new` | Download, choose and remove models, change the edition. |
| Filter and engine choices | `rust/crates/br-ui/src/views/engine_choice.rs`, `switch_needs_reembed` | Texts of the filter levels and precisions; warns before a new index. |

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
