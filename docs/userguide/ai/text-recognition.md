---
about: OCR engine, languages, model
full: c11fa511b5b3
---
`ocr.enabled` "Read text in screenshots": default on. On this PC, text encrypted. Off: only titles searchable, private text on screen not hidden. Settings > Capture & Search > Text recognition.

## Engine and languages
- `ocr.engine` "Text recognition engine" (Settings > Inference & Performance > Models): default `onnx` = BetterRecall OCR (languages: see The model), `windows` (for other languages, add language in Windows settings). Windows misses lines, for example some card numbers; missed text is not hidden.
- `ocr.languages` "Languages": Windows engine only. Default `auto` = Windows display languages.
- `ocr.device` "Device for text recognition" (Settings > Inference & Performance > Performance and hardware > Advanced): `auto` (default), `npu`, `igpu`, `gpu`, `cpu`. Failure: processor.

## The model
Models page: `ocr.model` default `auto` (`medium`; `lite` with the preset Throttled). Performance and hardware > Advanced: `ocr.precision` default `auto`. `medium` = BetterRecall OCR 2.0, 41 languages: Latin with Vietnamese, Chinese, Japanese, Korean, Thai, Arabic, Persian, Urdu, Hindi, Marathi, Nepali, Telugu, Tamil, Greek, Russian, Ukrainian, Bulgarian. `lite` = 2.0 Lite: faster, only Latin with Vietnamese, Chinese, Japanese; other scripts not searchable, private text in them not hidden. `auto`: benchmark picks; if Lite fits better than 2.0 it is only a suggestion on the Benchmark page, user applies it. Half, int8: faster, few more mistakes.

## Older captures
Newer model: "Update older captures" in Settings > Capture & Search > Search and index.
