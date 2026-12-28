# BetterRecall OCR

The model that reads the text on the screen. Search by words, redaction of private text, and the text side of the search by meaning depend on it.

Reading has two steps. A detector finds the lines of text. A recogniser turns each line into letters. BetterRecall trained the recogniser; the detector is PaddleOCR's PP-OCRv6 small.

## Versions

| Model | Base | State | App |
|---|---|---|---|
| [OCR 1.0](1.0.md), called Medium | PP-OCRv6 medium | Published 2026-12-04 | 0.4.5-beta.part2 |
| [OCR 1.0 Lite](Lite-1.0.md) | PP-OCRv6 small | Published 2026-12-04 | 0.4.5-beta.part2 |
| [OCR 2.0](ocr-2.0.md) | grown from OCR 1.0 Medium | Published 2026-12-27 | 0.8.0, not released |
| [OCR 2.0 Lite](ocr-2.0-lite.md) | OCR 1.0 Lite | Published 2026-12-28 | 0.8.0, not released |

The new scripts of 2.0 are only in the larger model. 2.0 Lite reads the same languages as Lite 1.0 and is better on photos.

## Which languages

OCR 1.0, Lite 1.0 and 2.0 Lite read Vietnamese, English and other languages in Latin script, Chinese and Japanese. In the app, Korean, Cyrillic, Arabic, Devanagari, Thai, Greek, Tamil and Telugu are read by PaddleOCR's own recognisers (PP-OCRv5 mobile), which BetterRecall did not train. OCR 2.0 reads all of them with one model. If the models are missing, Windows' own text recognition can be chosen.

## How the app runs it

- **Choice of the model:** the setting `ocr.model`: automatic, Medium or Lite. Automatic uses the result of the benchmark on this PC.
- **Choice of the precision:** `ocr.precision`: automatic, fp32, fp16 or int8.
- **Devices:** NPU and Intel graphics through OpenVINO, the processor through ONNX Runtime, other graphics cards through DirectML when chosen.
- **Advice from the measurements of 2026-12-09:** on the processor Lite; on a graphics chip or NPU Medium in fp16. Never Medium in fp32 on the processor (52 ms per line, Lite 4 ms). All numbers: [ocr-lite-vs-full-2026-12-09.md](../../versions/plan/research/ocr-lite-vs-full-2026-12-09.md).
- **Failure:** the next device is tried. From 0.7.0 on, no screen is saved while the text recognition model is missing and redaction of any text is on, because private text could not be hidden.

## Files

| File | fp32 | fp16 | int8 |
|---|---|---|---|
| 1.0 (up to 0.7.1), `rec-br.*` | 76.7 MB | 38.4 MB | 19.8 MB |
| 1.0 Lite (up to 0.7.1), `rec-br-lite.*` | 21.2 MB | 10.7 MB | 6.3 MB |
| 2.0 (from 0.8.0), `rec-br.*` | 86.4 MB | 43.3 MB | 22.4 MB |
| 2.0 Lite (from 0.8.0), `rec-br-lite.*` | 21.2 MB | 10.7 MB | 5.7 MB |

1.0, 1.0 Lite and 2.0 Lite use the dictionary `dict-vi.txt` with 18,796 characters. 2.0 has its own, `dict-2.txt` in the app, with 31,431.

## More

- [Training record of 1.0 and Lite 1.0](training-record.md): gates, data, runs, all tables
- [Export and int8](int8.md)
- Put the files together: `Scripts/models/export_ocr.py`, `Scripts/models/stage_ocr_variants.py`
