---
about: OCR engine, languages, model
full: ef5bb825f51d
---
`ocr.enabled` "Read text in screenshots": default on. On this PC, text encrypted. Off: only titles searchable, private text on screen not hidden. Settings > Capture & Search > Text recognition.

## Engine and languages
- `ocr.engine` "Engine": default `onnx` = BetterRecall OCR (Latin with Vietnamese, Greek, Chinese, Japanese; not Korean, Russian, Thai), `windows` (use for those, add language in Windows settings). Windows misses lines, for example some card numbers; missed text is not hidden.
- `ocr.languages` "Languages": Windows engine only. Default `auto` = Windows display languages.
- `ocr.device` "Device": `auto` (default), `npu`, `igpu`, `gpu`, `cpu`. Failure: processor.

## The model
Models page: `ocr.model` default `auto`, `ocr.precision` default `auto`. Full: BetterRecall OCR. Lite: BetterRecall OCR Lite, faster, a little less accurate. Half, int8: faster, few more mistakes.

## Older captures
Newer model: "Update older captures" in Settings > Capture & Search > Search and index.
