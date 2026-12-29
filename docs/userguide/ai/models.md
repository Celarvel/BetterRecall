---
about: download, remove, precision, by hand
full: c86a40b5c34c
---
Read text, search by meaning, filter images, find names, speech to text. On this PC. From Hugging Face, each file checked. Settings > Inference & Performance > Models.

## The page
Top: which models are used. `ocr.model` `auto` (default: Full, Lite with preset Throttled), `medium`, `lite`. `audio.whisperModel` speech, default `auto`. `inference.embeddingModel` search, default `auto`. `ocr.engine` see page text-recognition. `inference.modelDir` "Model folder": default empty = data folder.
Card per model: installed, size, purpose. Download, cancel, uninstall. Uninstalled: its function stops until downloaded again, history stays. Text recognition uninstalled: private text not found any more (page redaction).

## Versions
Precisions: smaller = faster, less space, some a few more mistakes. Automatic = the one for the device the model runs on. Set under Performance and hardware > Advanced. Change downloads new file, removes old. Automatic keeps several versions on the disk, a model can move to another device. Name and address model: `inference.nerPrecision`, default `auto`.

## Install by hand
Offline: "Install manually", copy model folder with `manifest.json` into models folder, Refresh. New models of a new version come with the update (page updates).

## Downloads that wait
Metered connection: automatic ones wait, own ones run. Stopped download keeps its part.
