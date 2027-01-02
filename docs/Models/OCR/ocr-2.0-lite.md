# BetterRecall OCR 2.0 Lite

The small text recogniser, trained again for photos. Published on 2026-12-28 as [Celarvel/BetterRecall-OCR-2.0-Lite](https://huggingface.co/Celarvel/BetterRecall-OCR-2.0-Lite) (Apache-2.0). The app does not use it yet. It is planned for 0.8.0.

It reads the languages of [Lite 1.0](Lite-1.0.md): Vietnamese, English, Chinese, Japanese and 23 other languages in Latin script. Dictionary, input and fp32 size are the same, so the app only has to swap the model file. Thai, Arabic, Korean, Russian and the other new scripts are only in [OCR 2.0](ocr-2.0.md).

## Files

| File | Size | Accuracy |
|---|---|---|
| `rec-fp32.onnx` | 21.2 MB | reference |
| `rec-fp16.onnx` | 10.7 MB | same as fp32 on the full test (11 of 40,198 lines differ in result) |
| `rec-int8.onnx` | 5.7 MB | last column of the table below |
| `dict-vi.txt` | 75 KB | 18,796 characters, the file of Lite 1.0 |

Speed has not been measured. The fp32 network has the same structure as Lite 1.0.

## Evaluation

Lines read completely right, in %. 40,198 lines, none of them used for training, padded to a multiple of 64 px as the app does it. Stock is PP-OCRv6 small. The numbers of 1.0 on its own page were measured without this padding.

| Test set | Kind | Stock | Lite 1.0 | 2.0 Lite | 2.0 Lite int8 |
|---|---|---|---|---|---|
| `val` | Screen, Vietnamese and mixed | 51.3 | 97.7 | 97.3 | 97.3 |
| `eval-fonts` | Screen, fonts not trained on | 20.0 | 92.9 | 93.0 | 93.1 |
| `eval-text` | Screen, texts not trained on | 20.9 | 94.7 | 94.9 | 94.9 |
| `eval-wikt` | Screen, Vietnamese words | 25.7 | 94.3 | 94.4 | 94.5 |
| `gate-en` | Screen, English | 91.1 | 97.0 | 96.8 | 96.7 |
| `gate-zh` | Screen, Chinese | 85.8 | 98.8 | 98.4 | 98.3 |
| `gate-ja` | Screen, Japanese | 50.1 | 93.4 | 92.8 | 92.2 |
| `lat` | Screen, 24 languages in Latin script | 88.9 | 96.1 | 96.1 | 95.9 |
| `vintext-dev` | Photos, Vietnamese | 43.5 | 53.1 | 65.2 | 64.6 |
| `textocr-val` | Photos, English | 57.7 | 55.6 | 61.3 | 61.1 |
| `jawild-dev` | Signs, Japanese | 58.5 | 48.8 | 64.0 | 63.9 |
| `bctr-dev` | Photos, Chinese | 63.6 | 25.0 | 36.2 | 35.3 |

- Chinese screen text is the only significant loss against Lite 1.0: a net 12 of 3,000 lines. Many of them differ by a space or a punctuation mark.
- Japanese screen text is 0.6 points lower. That is just within the noise of the test.
- Chinese photos are better than in 1.0 but far below the stock model. There was no real Chinese photo set that may be used for training.
- The mixing ratio below was picked with these test sets, so the numbers of 2.0 Lite may be slightly too good.

## Training

Two passes on a rented 40 GB A100 on 2026-12-28, 27 compute units in all. Training started from Lite 1.0. About half of the lines are screen text, the rest are photos and text drawn over photos.

Three teachers were copied, each only on lines that it reads right. The first in charge was the better model for that kind of text:

| Text | Teacher in charge |
|---|---|
| Chinese photos | PP-OCRv6 medium |
| Japanese, English and Vietnamese photos | OCR 2.0 |
| Screen text | Lite 1.0 |

| Pass | Lines | Result |
|---|---|---|
| 1 | 1,459,933, twice | Photos 6 to 18 points above Lite 1.0, Japanese screen text 2.2 points below |
| 2 | 1,325,674, once, started from 70 % pass 1 and 30 % Lite 1.0 | Same picture, Japanese screen text 3.6 points below |

Neither pass was good enough alone. **Published: 0.4 × pass 1 + 0.4 × pass 2 + 0.2 × Lite 1.0.** Mixes of Lite 1.0 with only one pass read fewer photo lines at the same screen accuracy.

**What failed:** mixing parts of the stock model into Lite 1.0, by layers, by the output rows of Chinese characters or by single neurons. Chinese photos rose, but Japanese and Chinese screen text fell each time.

## Data and licences

| Source | Use | Licence |
|---|---|---|
| Training text of Lite 1.0 | drawn screen lines | as [OCR 1.0](1.0.md) |
| Python standard library | drawn code lines | PSF License |
| TextOCR | English photos | annotations CC BY 4.0, images CC BY 2.0 |
| JaWildText | Japanese signs | Apache 2.0 |
| Open Images, DOCCI | background for drawn text | CC BY 2.0, CC BY 4.0 |
| VinText, BCTR | test only | research only |

## int8

Made after training, with 600 training lines for calibration. The attention layers, the output layer and the most sensitive convolutions are calculated in float and only store their weights as int8. This keeps more accuracy than the int8 file of Lite 1.0 and is 0.6 MB smaller.

## Reproduce

The scripts are not in this repository yet.

Sources: model card, records of the training work up to 2026-12-28.
