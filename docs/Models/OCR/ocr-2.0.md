# BetterRecall OCR 2.0

One text recogniser for 41 languages. Published on 2026-12-27 as [Celarvel/BetterRecall-OCR-2.0](https://huggingface.co/Celarvel/BetterRecall-OCR-2.0) (Apache-2.0). The app does not use it yet. It is planned for 0.8.0.

It is grown from [OCR 1.0 Medium](1.0.md) and keeps its languages. New are Thai, Arabic, Persian, Urdu, Hindi, Marathi, Nepali, Telugu, Tamil, Greek, Korean, Russian, Ukrainian and Bulgarian. The small model has its own page: [OCR 2.0 Lite](ocr-2.0-lite.md). It does not read the new scripts.

## Limits

- Arabic script comes out in the order in which the letters appear on screen, left to right. The app has to reorder it.
- Chinese photos are read worse than by the stock model, 44.3 % against 67.4 %. There was no real Chinese photo set that may be used for training.
- English screen text is 0.5 points below 1.0 (97.7 % against 98.2 %). The lost lines are mostly tiny, blurred code. The maintainer accepted this.
- Arabic photos beat the stock model on one set (86.7 against 82.4) and are below it on MLT 2019 (67.5 against 68.9).
- Of Thai and Arabic text 9 to 12 px tall, the model reads 53 % and 57 % of the lines.

## Files

| File | Size | Accuracy |
|---|---|---|
| `rec-fp32.onnx` | 86.4 MB | reference |
| `rec-fp16.onnx` | 43.3 MB | same as fp32 on 2,100 test lines |
| `rec-int8.onnx` | 22.4 MB | 0.4 points lower over all lines, table below |
| `dict.txt` | 125 KB | 31,431 characters, 12,635 more than 1.0 |

Input and output are the same as in 1.0. The dictionary is not, so model and dictionary have to be changed together. Speed has not been measured.

## Evaluation

Lines read completely right, in %. 91,607 lines, none of them used for training. 1.0 and 2.0 ran with the line padded to a multiple of 64 px, as the app does it. The stock models ran without padding.

### Languages of 1.0

Stock is PP-OCRv6 medium.

| Set | What it is | Stock | 1.0 | 2.0 |
|---|---|---|---|---|
| **Screen text** | | | | |
| val | Vietnamese and mixed | 52.7 | 97.5 | **98.4** |
| eval-text | Vietnamese, text not seen in training | 21.9 | **95.8** | 95.6 |
| eval-fonts | Vietnamese, fonts not seen in training | 20.8 | **94.3** | 94.1 |
| eval-wikt | Vietnamese words | 26.6 | **95.0** | 94.8 |
| gate-en | English | 91.2 | **98.2** | 97.7 |
| gate-zh | Chinese | 86.4 | **99.2** | 99.0 |
| gate-ja | Japanese | 54.9 | 93.6 | **95.8** |
| latin | 24 Latin-script languages | 90.2 | **96.8** | **96.8** |
| **Real photos** | | | | |
| vintext-dev | Vietnamese (VinText) | 42.3 | 55.9 | **74.3** |
| textocr-val | English (TextOCR) | 57.9 | 61.0 | **64.6** |
| jawild-dev | Japanese (JaWildText) | 59.6 | 52.5 | **70.1** |
| bctr-dev | Chinese (BCTR) | **67.4** | 30.2 | 44.3 |

Only the English loss against 1.0 is statistically significant.

### New languages

Stock is the PP-OCRv5 mobile model for the script. "Clean" is 12 to 20 px, "small" is 9 to 12 px with JPEG, "fonts" uses fonts not trained on. Each cell shows stock → 2.0.

| Script | Clean | Small | Fonts | Tatoeba sentences | Real photos |
|---|---|---|---|---|---|
| Thai | 69.3 → **87.5** | 28.7 → **53.3** | 79.5 → **95.5** | 75.5 → **78.0** | 71.9 → **81.8** |
| Arabic, Persian, Urdu | 35.8 → **74.0** | 18.6 → **57.1** | 36.0 → **89.8** | 16.8 → **69.5** | 74.5 → **75.4** |
| Hindi, Marathi, Nepali | 69.3 → **96.2** | 48.9 → **90.0** | 62.7 → **92.4** | 66.2 → **96.8** | 49.9 → **77.3** |
| Telugu | 61.2 → **87.3** | 44.2 → **79.3** | 75.7 → **93.6** | 48.4 → **66.5** | 26.9 → **60.6** |
| Tamil | 82.9 → **98.9** | 62.7 → **90.5** | 83.3 → **99.3** | 87.5 → **95.2** | 38.6 → **72.2** |
| Greek | 79.5 → **95.9** | 50.9 → **92.9** | 83.9 → **96.6** | 91.5 → **98.2** | not tested |
| Korean | 61.8 → **93.4** | 41.4 → **90.1** | 61.8 → **92.9** | **90.8** → 87.5 | 69.4 → **79.0** |
| Russian, Ukrainian, Bulgarian | 90.1 → **96.9** | 77.0 → **92.5** | 84.9 → **97.3** | 99.8 → 99.8 | not tested |

### int8

| Text | fp32 | int8 | Change |
|---|---|---|---|
| Vietnamese screen (4 sets) | 95.7 | 95.4 | −0.3 |
| English screen | 97.7 | 97.2 | −0.6 |
| Chinese screen | 99.0 | 98.9 | −0.2 |
| Japanese screen | 95.8 | 95.5 | −0.4 |
| Latin-script languages | 96.8 | 96.8 | −0.1 |
| Photos: Vietnamese, English, Japanese, Chinese | 63.3 | 62.8 | −0.6 |
| Thai, screen | 78.5 | 77.6 | −0.9 |
| Arabic, Persian, Urdu, screen | 72.6 | 71.5 | −1.1 |
| Hindi, Marathi, Nepali, screen | 93.4 | 92.9 | −0.5 |
| Telugu, screen | 85.6 | 85.5 | −0.1 |
| Tamil, screen | 96.1 | 95.8 | −0.3 |
| Greek, screen | 95.4 | 95.4 | +0.0 |
| Korean, screen | 91.8 | 91.7 | −0.1 |
| Russian, Ukrainian, Bulgarian, screen | 95.9 | 95.3 | −0.6 |
| Photos: new languages | 76.9 | 76.2 | −0.6 |
| **All 91,607 lines** | 86.3 | 85.8 | −0.4 |

The recipe of 1.0 cost 5 points on Korean. This file therefore calculates the output layer, the attention layers and the most sensitive convolutions in float, and only stores their weights as int8.

## Data and licences

Most lines are drawn text. The photos:

| Photos | Script | Licence | Use |
|---|---|---|---|
| TextOCR | English | annotations CC BY 4.0, images CC BY 2.0 | training and test |
| JaWildText | Japanese | Apache 2.0 | training and test |
| BSTD | Hindi, Marathi, Telugu, Tamil | per photo on Wikimedia Commons | training and test |
| EvArEST | Arabic | BSD-3 | training and test |
| GIST-Signboard | Korean | CC BY 4.0 | training and test |
| TEMS | Thai | CC BY 4.0 | training and test |
| Open Images, DOCCI | background for drawn text | CC BY 2.0, CC BY 4.0 | training |
| KAIST | Korean | CC BY-SA 3.0 | test only |
| FATDR | Persian | none stated | local test only |
| MLT, VinText, BCTR | several | research only | test only |

For 13 of the 3,637 BSTD photos the licence can no longer be found on Commons. They supplied 40 training crops. The model card says so and lists every photo.

There are no real training photos for Greek, Russian and Persian.

**Labels were checked.** 466 were repaired (444 Telugu labels had the digit zero in place of a letter, 22 Hindi and Marathi ones the digit two), and 2,264 doubtful ones were removed.

## Training

Seven passes on rented graphics cards (an 80 GB A100, then an L4) on 2026-12-26 and 2026-12-27. The published weights are the average of pass 6 and pass 7.

| Pass | What changed | Result |
|---|---|---|
| 1 | Grown model, all scripts, 22 % old lines | New scripts learned, tone marks and rare kanji of the old languages lost |
| 2 | 46 % old lines, copying the answers of 1.0 (distillation), averaged weights | Better, old languages still behind 1.0 |
| 3 | 200,000 lines with rare Japanese and Chinese characters, more Vietnamese and Latin lines | All new scripts above stock, photos below 1.0 |
| 4 | Real English and Japanese photos, drawn signs | Photos above 1.0, screen text of the new scripts 0.5 to 2 points worse |
| 5 | All screen lines again, copying 1.0 only where 1.0 is right, pass 3 as second teacher | Vietnamese and English screen text still below 1.0 |
| 6 | Lines with long and short dashes, more Vietnamese and English | Only English screen text below 1.0 |
| 7 | 39,908 drawn code lines | English 97.8 against 98.2 |

What to keep for the next training:

- Old and new languages can take turns getting worse. After every pass, all groups were compared with 1.0 or stock and also with the best earlier pass.
- Copying a teacher only helps on lines that the teacher reads right.
- Accuracy numbers during training were misleading, because they pad every line to 720 px. Test the way the app pads.

## What the app still needs

- The order of right-to-left text.
- Search that treats the Arabic and Persian forms of two letters (yeh and kaf) as the same.
- The new dictionary, sizes and checksums in the list of models.
- Speed measurements before a model is preselected.

## Reproduce

The scripts are not in this repository yet.

Sources: model card, records of the training work up to 2026-12-28, [training record of 1.0](training-record.md).
