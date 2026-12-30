# BetterRecall NER 2.0

A model that finds names, addresses and other private text in 41 languages, the same ones that [OCR 2.0](../OCR/ocr-2.0.md) reads. Published on 2026-12-30 as [Celarvel/BetterRecall-NER-2.0](https://huggingface.co/Celarvel/BetterRecall-NER-2.0) (MIT). The app does not use it yet and still loads [1.0](1.0.md).

It continues 1.0. The labels and the architecture are the same. The tokenizer is not.

## Goal

1.0 often hid harmless text on screens, such as the date in the Windows taskbar or the name of a browser tab. 2.0 had to hide less of it without finding less private text than 1.0. It also had to cover the 31 languages that OCR 2.0 reads and 1.0 was never trained on.

## Limits

- It must come with OCR 2.0. OCR 1.0 turns Russian into Latin letters that make no sense, and 2.0 leaves them visible. On drawn screens read with OCR 1.0 it hid 7 of 74 Russian names, NER 1.0 hid 30. With OCR 2.0 it hid all 74.
- On real text, English, Chinese and Croatian names are up to 0.7 points below 1.0 in the tables below. Chance can explain these differences.
- In ordinary sentences it hides slightly more than 1.0 in Korean (19.0 against 18.1 characters per 1,000) and Vietnamese (44.8 against 43.9).
- On real text it hides more harmless characters than 1.0 in Thai, Telugu and Tamil. 1.0 found few names there at all.
- The aim of at most 30 wrongly hidden characters per 1,000 in every language was not reached. 14 of 41 languages are there.
- About one in three names is missed in Telugu, Korean and Vietnamese real text.
- It was tested on the processor only, with the app's code but not in the running app.

## Files

| File | Size | Use |
|---|---|---|
| `model.onnx` | 140.1 MB | fp16 weights, 32-bit calculation |
| `model-int8-mixed.onnx` | 116.8 MB | about 1.35 times as fast on the processor |
| `tokenizer.json` | 12.6 MB | 202,327 tokens, 3,523 more than 1.0 |

Model and tokenizer have to be changed together. The new tokens are Thai, Telugu, Tamil and Arabic-script pieces from mmBERT-small. 1.0 read much of that text byte by byte.

## Evaluation

1.0 and 2.0 both ran through the app's own detector and redaction code, with its checks and patterns. "Hidden" is the share of names, in %, with at least 90 % of their characters covered. "Wrong" is the number of hidden characters per 1,000 harmless ones. These numbers cannot be compared with the page of 1.0, which used another script.

| Test | Documents | Hidden, 1.0 | Hidden, 2.0 | Wrong, 1.0 | Wrong, 2.0 |
|---|---|---|---|---|---|
| Short screen text, first 10 languages | 6,400 | 93.9 | **98.2** | 46.2 | **3.8** |
| Screens, 31 added languages | 3,100 | 81.2 | **96.6** | 68.4 | **14.3** |
| Chats, forms, e-mails and orders | 8,400 | 99.7 | **99.9** | 8.8 | **4.8** |
| Ordinary sentences | 6,900 | 95.1 | **95.7** | **22.1** | 22.2 |
| Real text, first 10 languages | 8,435 | 83.4 | **85.3** | 27.0 | **21.2** |
| Real text, 31 added languages | 13,775 | 79.7 | **90.3** | 49.2 | **39.9** |

The first four tests are made-up text and the best case.

300 app windows were also drawn in 10 languages and read with OCR 2.0. 1.0 hid 460 of 518 names, 2.0 hid 489. Wrongly hidden characters fell from 63.5 to 7.4 per 1,000.

Other private text in chats, forms, e-mails and orders is level with 1.0 or slightly better (passwords 97.3 to 97.6, IDs 87.8 to 87.9, addresses 99.8 to 99.9). Addresses in Vietnamese news rose from 69.0 to 93.2 %.

The int8 file is within 0.3 points on names and 0.2 on wrongly hidden characters in all six tests.

### Real text by language

These tables use the half of the documents that nobody looked at while the training data was made. The labels are mostly automatic and miss some names, so part of the "wrong" count is correct work. The blend was chosen with the scores of all documents, which flatters small differences a little.

First 10 languages:

| Language | Names in the test | Hidden, 1.0 | Hidden, 2.0 | Wrong, 1.0 | Wrong, 2.0 |
|---|---|---|---|---|---|
| Chinese | 743 | **85.2** | 84.9 | 59.5 | **46.5** |
| English | 1058 | **86.5** | 86.3 | 16.8 | **13.9** |
| French | 484 | 91.7 | **92.4** | 54.0 | **33.4** |
| German | 645 | 88.5 | **89.0** | 11.0 | **8.1** |
| Japanese | 406 | 77.6 | **83.3** | 119.6 | **89.2** |
| Korean | 460 | 60.7 | **65.7** | 96.6 | **78.6** |
| Portuguese | 907 | 89.5 | **92.8** | 10.9 | **8.0** |
| Russian | 548 | 85.8 | **88.5** | 20.2 | **15.3** |
| Spanish | 374 | 95.5 | **97.1** | 82.0 | **47.2** |
| Vietnamese | 530 | 63.0 | **67.5** | 27.1 | **22.6** |

Added languages, on which 1.0 was not trained:

| Language | Names in the test | Hidden, 1.0 | Hidden, 2.0 | Wrong, 1.0 | Wrong, 2.0 |
|---|---|---|---|---|---|
| Arabic | 389 | 82.8 | **87.1** | 68.4 | **48.1** |
| Bulgarian | 375 | 90.4 | **92.5** | 45.8 | **31.9** |
| Catalan | 385 | 90.9 | **91.9** | 73.9 | **45.4** |
| Croatian | 455 | **89.9** | 89.2 | 56.2 | **34.8** |
| Czech | 485 | 95.5 | **96.5** | 42.7 | **25.7** |
| Danish | 467 | 87.6 | **90.6** | 34.1 | **24.6** |
| Dutch | 469 | 90.0 | **92.5** | 30.0 | **21.2** |
| Estonian | 414 | 93.0 | **94.4** | 49.4 | **30.9** |
| Finnish | 511 | 94.7 | **95.5** | 42.6 | **26.7** |
| Greek | 399 | 85.5 | **87.5** | 47.2 | **33.8** |
| Hindi | 225 | 73.8 | **93.3** | 124.3 | **99.9** |
| Hungarian | 468 | 85.9 | **88.2** | 39.6 | **22.1** |
| Indonesian | 391 | 84.4 | **90.3** | 88.8 | **47.6** |
| Italian | 515 | 94.0 | **94.8** | 41.8 | **24.6** |
| Latvian | 351 | 91.2 | **92.9** | 113.9 | **77.3** |
| Lithuanian | 354 | 91.0 | **92.1** | 78.8 | **44.5** |
| Marathi | 174 | 54.0 | **81.6** | 59.7 | **43.0** |
| Nepali | 19 | 84.2 | **100.0** | 139.4 | **97.4** |
| Norwegian | 438 | 89.7 | **94.1** | 32.3 | **20.4** |
| Persian | 348 | 64.9 | **87.1** | 127.0 | **53.7** |
| Polish | 486 | 94.4 | **94.9** | 47.4 | **31.9** |
| Romanian | 440 | 84.8 | **89.8** | 51.8 | **34.6** |
| Slovak | 457 | 94.7 | **95.2** | 45.9 | **31.5** |
| Slovenian | 374 | 93.9 | **95.2** | 63.2 | **38.5** |
| Swedish | 435 | 88.5 | **92.9** | 20.6 | **15.0** |
| Tamil | 209 | 16.7 | **80.9** | **35.7** | 40.1 |
| Telugu | 193 | 2.6 | **64.2** | **6.2** | 48.6 |
| Thai | 823 | 7.7 | **83.7** | **18.4** | 81.4 |
| Turkish | 415 | 82.9 | **83.9** | 38.0 | **28.1** |
| Ukrainian | 381 | 92.4 | **92.7** | 84.3 | **70.3** |
| Urdu | 170 | 67.6 | **81.2** | 267.9 | **97.3** |

## Data and licences

| Data | Used for | Licence |
|---|---|---|
| Made-up screens and lines (own templates, Faker) | Training and test | own, MIT |
| Firefox interface strings | Screen text | MPL 2.0 |
| Python standard library | Code on screens | PSF |
| Wikipedia | Real sentences, partly with exchanged names | CC BY-SA 4.0 |
| Wikidata | Names of people, places, films, apps and companies | CC0 |
| Tatoeba | Real sentences | CC BY 2.0 FR |
| WikiANN, Universal NER, PhoNER_COVID19 | Test only | not stated, CC BY-SA 4.0, research release |

## Training

All rounds ran on 2026-12-28 and 2026-12-29 on one RTX 3050 with 6 GB, with the token embedding frozen. Real sentences are labelled only where the name is known. Elsewhere the model copies a teacher, which is an earlier checkpoint.

| Round | What was new | Result |
|---|---|---|
| a1 to a4 | Short screen text with app names, tabs and dates, 10 languages | Far fewer wrong finds. The blend p7 became the internal 1.1 |
| b1 to e1 | 31 languages, larger vocabulary | No bigger model needed. Telugu, Tamil and Marathi stayed weak |
| h1, i1 | Wikipedia names for the weak languages, common words as "not a name" | Telugu names 47 to 59 %, Tamil 62 to 82 % (blend j1) |
| k1, m1, o1 | The model's own mistakes as "not a name", more names for 22 languages | Fewer wrong finds, but Chinese and Russian names lost (blend p2) |
| r1 | 42,000 texts with "Surname, Given name" lines and Chinese names with "·" | Russian names back above 1.0 |
| **rc** | 70 % r1 and 30 % j1 | No significant name loss in any language. **Published** |

What to keep for the next training:

- Averaging a new round with an earlier checkpoint repaired small losses in almost every round.
- Teaching the model its own mistakes lowers wrong finds and costs names. The last rounds only traded one for the other.
- Score with the app's code. The training scripts counted a name only under the name label and did not show the Russian loss.
- Names from Wikidata can be ordinary phrases. "Indian people" was half of all Tamil labels until it was filtered out.

## What the app needs

- The two files, the tokenizer, sizes and checksums in the list of models. The int8 file has a new name.
- OCR 2.0 in the same release.
- A test on graphics chips and NPUs.
- The fix for a date joined to a time (commit 2a1c619a). OCR 2.0 sometimes drops the space between them, and the phone number pattern then hid both.

## Reproduce

The training and test scripts are not in this repository.

Sources: model card, records of the training work up to 2026-12-30.
