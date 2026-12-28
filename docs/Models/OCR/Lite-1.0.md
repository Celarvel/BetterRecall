# BetterRecall OCR 1.0 Lite

The small and fast text recogniser. Published on 2026-12-04 as [Celarvel/BetterRecall-OCR-1.0-Lite](https://huggingface.co/Celarvel/BetterRecall-OCR-1.0-Lite), used since 0.4.5-beta.part2, in the Lite and the Full edition.

The next version is [2.0 Lite](ocr-2.0-lite.md). It reads the same languages. The new scripts are only in [OCR 2.0](ocr-2.0.md).

- **Goal, data and licences:** the same as [OCR 1.0](1.0.md).
- **Base:** PaddleOCR PP-OCRv6 small (Apache-2.0).
- **Training:** started on a local PC, then two stages in the cloud. v2-A keeps the early layers fixed and pulls the weights towards the stock model. v3 adds photos (8 short passes). **Published: 0.7 × v2-A + 0.3 × v3.**

## Evaluation

Lines read completely right, in %, fp32 and the published int8 file:

| Test set | Kind | Stock | Lite fp32 | Lite int8 |
|---|---|---|---|---|
| `val` | Screen, Vietnamese and mixed | 51.47 | 97.67 | 97.30 |
| `eval-fonts` | Screen, fonts not trained on | 19.80 | 92.65 | 92.10 |
| `eval-text` | Screen, texts not trained on | 20.93 | 94.35 | 93.88 |
| `gate-en` | Screen, English | 91.34 | 97.07 | 96.66 |
| `gate-zh` | Screen, Chinese | 86.20 | 98.63 | 98.58 |
| `gate-ja` | Screen, Japanese | 50.21 | 94.00 | 92.73 |
| `val3` | Drawn text on photos | 54.76 | 87.11 | 86.48 |
| `vintext-dev` | Photos, Vietnamese | 42.93 | 52.10 | 51.23 |
| `textocr-val` | Photos, English | 55.13 | 54.37 | 51.77 |
| `jawild-dev` | Signs, Japanese | 58.65 | 49.12 | 47.60 |
| `bctr-dev` | Photos, Chinese | 62.60 | 24.73 | 23.50 |
| `mlt-latin`, `mlt-zh`, `mlt-ja` | Photos, MLT 2019 | 81.43, 72.08, 52.73 | 78.60, 36.88, 46.73 | 78.43, 35.82, 45.87 |
| `photo-check` | Drawn photo text, Chinese and Japanese | 72.54 | 60.43 | 59.15 |

Lite and Medium are close on clean screen text. Medium is 2 to 4 points better on small and compressed text (fp32), but about 13 times slower on the processor in fp32.

- **What failed:** another variant, v2-B, was better on photos but lost more than a point on screens and was rejected. Quantization-aware training failed twice; the int8 file is made after training and keeps 28 sensitive steps in float ([int8.md](int8.md)).
- **Limits:** as OCR 1.0. Photos in Chinese and Japanese are read worse than by the stock model.
- **Reproduce:** as OCR 1.0.

Sources: [training record](training-record.md), [int8.md](int8.md), model card.
