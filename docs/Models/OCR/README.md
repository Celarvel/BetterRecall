# BetterRecall OCR

The model that reads the text on the screen. Search by words, redaction of private text, and the text side of the search by meaning depend on it.

Reading has two steps. A detector finds the lines of text. A recogniser turns each line into letters. BetterRecall trained the recogniser; the detector is PaddleOCR's PP-OCRv6 small.

## Versions

| Model | Base | State | App |
|---|---|---|---|
| [OCR 1.0](1.0.md), called Medium | PP-OCRv6 medium | Published 2026-12-04 | 0.4.5-beta.part2 |
| [OCR 1.0 Lite](Lite-1.0.md) | PP-OCRv6 small | Published 2026-12-04 | 0.4.5-beta.part2 |
| [OCR 2.0](2.0.md) | grown from OCR 1.0 Medium | Data ready, training not started (2026-12-26) | none |

**There is no OCR Lite 2.0.** The new scripts of 2.0 go only into Medium. Lite stays at 1.0.

## Which languages

OCR 1.0 and Lite read Vietnamese, English and other languages in Latin script, Chinese and Japanese. Korean, Cyrillic, Arabic, Devanagari, Thai, Greek, Tamil and Telugu are read by PaddleOCR's own recognisers (PP-OCRv5 mobile), which BetterRecall did not train. If the models are missing, Windows' own text recognition can be chosen.

## How the app runs it

- **Choice of the model:** the setting `ocr.model`: automatic, Medium, Lite or the original PaddleOCR model. Automatic uses the result of the benchmark on this PC.
- **Choice of the precision:** `ocr.precision`: automatic, fp32, fp16 or int8.
- **Devices:** NPU and Intel graphics through OpenVINO, the processor through ONNX Runtime, other graphics cards through DirectML when chosen.
- **Advice from the measurements of 2026-12-09:** on the processor Lite; on a graphics chip or NPU Medium in fp16. Never Medium in fp32 on the processor (52 ms per line, Lite 4 ms). All numbers: [ocr-lite-vs-full-2026-12-09.md](../../versions/plan/research/ocr-lite-vs-full-2026-12-09.md).
- **Failure:** the next device is tried. From 0.7.0 on, no screen is saved while the text recognition model is missing and redaction of any text is on, because private text could not be hidden.

## Files

| File | fp32 | fp16 | int8 |
|---|---|---|---|
| Medium, `rec-br.*` | 76.7 MB | 38.4 MB | 19.8 MB |
| Lite, `rec-br-lite.*` | 21.2 MB | 10.7 MB | 6.3 MB |

Both use the dictionary `dict-vi.txt` with 18,796 characters.

## More

- [Training record of 1.0 and Lite 1.0](training-record.md): gates, data, runs, all tables
- [Export and int8](int8.md)
- Put the files together: `Scripts/models/export_ocr.py`, `Scripts/models/stage_ocr_variants.py`
