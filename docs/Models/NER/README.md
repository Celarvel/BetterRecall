# BetterRecall NER

The model that finds private text on the screen: names, addresses, passwords, card numbers, IDs, bank accounts, birth dates, e-mail addresses and phone numbers. The app covers what it finds with black bars before a picture is saved, if redaction of that category is on. NER stands for "named entity recognition".

## Versions

| Version | Base | State | App |
|---|---|---|---|
| [1.0](1.0.md) | Wismut/nym-pii-multilingual-small (MIT) | Published 2026-12-05 | 0.4.5-beta.part3 and later |
| [2.0](ner-2.0.md) | 1.0 | Published 2026-12-30 | none yet |

1.0 was trained on 10 languages, 2.0 on 41. 2.0 hides far less harmless text on screens. It has to come with OCR 2.0, see its [limits](ner-2.0.md#limits).

Before 1.0 the app used the base model itself, for names and addresses only. 1.0 is the fifth training run, **ft5**. Older notes name ft4 as the one that ships; ft5 replaced it the same day, and the file hashes in the app are those of ft5.

## How the app runs it

- The model reads the text that OCR found, not the picture, in pieces of up to 510 tokens.
- It works together with fixed patterns, for example for card numbers. What a pattern finds is always covered. What the model finds must pass a check where one exists: a card number needs a valid check digit, an e-mail address needs an `@`.
- **Precision:** `inference.nerPrecision`: automatic, full or int8. int8 runs on the processor, the full file also on graphics chips. Automatic uses the benchmark.
- **Failure:** the patterns go on working. A missing model is looked for again on the next screen, other errors after 10 minutes. A banner in the app says that names and addresses are not covered while the model is missing or broken (0.6.1-beta and later at least).
- Password fields in the active window are found by asking Windows, not by the model.

The files of 1.0:

| File | Size | Use |
|---|---|---|
| `model.onnx` | 138.7 MB | fp16 weights, 32-bit calculation |
| `model.int8.onnx` | 115.4 MB | 1.36 times as fast on the processor |

Lite has no NER model; there the patterns work alone.

More: [training record](training-record.md), `Scripts/models/stage_ner.py`.
