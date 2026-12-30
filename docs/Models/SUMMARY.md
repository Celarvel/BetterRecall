# Models

Every AI model that BetterRecall uses, its versions, and where each one is described. All models run on the user's PC. State: 2026-12-30.

## BetterRecall's own models

| Model | Version | State | In the app | Download | Licence | Page |
|---|---|---|---|---|---|---|
| BetterRecall Embedding | 1.0 | Published 2026-12-05 | 0.4.5-beta.part3 | Page not public | Apache-2.0 | [1.0](Embedding/1.0.md) |
| | 1.1 | Published 2026-12-08 | 0.5.0-beta to 0.7.1 | [Hugging Face](https://huggingface.co/Celarvel/BetterRecall-Embedding-1.1) | Apache-2.0 | [1.1](Embedding/1.1.md) |
| | 1.2 | Published 2026-12-25 | 0.8.0 (not released) | [Hugging Face](https://huggingface.co/Celarvel/BetterRecall-Embedding-1.2) | Apache-2.0 | [1.2](Embedding/1.2.md) |
| Celarvel NSFW Filter | 1.0 | Published 2026-12-07 | 0.5.0-beta to 0.7.1 | [Hugging Face](https://huggingface.co/Celarvel/Celarvel-NSFW-Filter-1.0) | Apache-2.0 | [1.0](NSFW/Filter-1.0.md) |
| | 1.1 | Published 2026-12-25 | 0.8.0 (not released) | [Hugging Face](https://huggingface.co/Celarvel/Celarvel-NSFW-Filter-1.1) | Apache-2.0 | [1.1](NSFW/Filter-1.1.md) |
| NSFW head | 1.1, 1.2 | Part of Embedding 1.1 and 1.2 | as above | with the embedding | Apache-2.0 | [head](NSFW/head.md) |
| BetterRecall OCR (Medium) | 1.0 | Published 2026-12-04 | 0.4.5-beta.part2 | [Hugging Face](https://huggingface.co/Celarvel/BetterRecall-OCR-1.0) | Apache-2.0 | [1.0](OCR/1.0.md) |
| | 2.0 | Published 2026-12-27 | 0.8.0 (planned) | [Hugging Face](https://huggingface.co/Celarvel/BetterRecall-OCR-2.0) | Apache-2.0 | [2.0](OCR/ocr-2.0.md) |
| BetterRecall OCR Lite | 1.0 | Published 2026-12-04 | 0.4.5-beta.part2 | [Hugging Face](https://huggingface.co/Celarvel/BetterRecall-OCR-1.0-Lite) | Apache-2.0 | [Lite 1.0](OCR/Lite-1.0.md) |
| | 2.0 | Published 2026-12-28 | 0.8.0 (planned) | [Hugging Face](https://huggingface.co/Celarvel/BetterRecall-OCR-2.0-Lite) | Apache-2.0 | [2.0 Lite](OCR/ocr-2.0-lite.md) |
| BetterRecall NER | 1.0 | Published 2026-12-05 | 0.4.5-beta.part3 | [Hugging Face](https://huggingface.co/Celarvel/BetterRecall-NER-1.0) | MIT | [1.0](NER/1.0.md) |
| | 2.0 | Published 2026-12-30 | not planned yet | [Hugging Face](https://huggingface.co/Celarvel/BetterRecall-NER-2.0) | MIT | [2.0](NER/ner-2.0.md) |

0.7.1 is finished but not released either. The newest release, 0.7.0-beta, uses Embedding 1.1, Filter 1.0, OCR 1.0, OCR Lite 1.0 and NER 1.0.

## Models by others

| Model | Job | Licence | Page |
|---|---|---|---|
| Whisper large-v3-turbo, small, base (OpenAI) | Speech to text | MIT (large-v3-turbo) | [speech.md](speech.md) |
| Silero VAD 6.2.3 | Finds speech before Whisper runs | MIT | [speech.md](speech.md) |
| SigLIP 2 base (Google) | Replacement for the embedding where that can't run on the NPU, or by choice | Apache-2.0 | [Embedding](Embedding/README.md) |
| PaddleOCR text detector and script recognisers | Finds text lines; reads Korean, Cyrillic, Arabic, Devanagari, Thai, Greek, Tamil and Telugu | Apache-2.0 | [OCR](OCR/README.md) |

The app does not download from these pages. It uses converted copies in [Celarvel/BetterRecall-models](https://huggingface.co/Celarvel/BetterRecall-models) at a fixed revision. The list with every file, size and SHA-256 is `rust/crates/br-fetch/models-catalog.json`.

## Pages in this folder

| Page | Content |
|---|---|
| [Embedding/README.md](Embedding/README.md) | What the search model does and how it runs; [1.0](Embedding/1.0.md), [1.1](Embedding/1.1.md), [1.2](Embedding/1.2.md), [training record](Embedding/training-record.md) |
| [NSFW/README.md](NSFW/README.md) | The check for explicit images and its levels; [Filter 1.0](NSFW/Filter-1.0.md), [Filter 1.1](NSFW/Filter-1.1.md), [head](NSFW/head.md), [evaluation](NSFW/evaluation.md), [first plan](NSFW/first-plan.md), [training record](NSFW/training-record.md) |
| [OCR/README.md](OCR/README.md) | Reading text on screens; [1.0](OCR/1.0.md), [Lite 1.0](OCR/Lite-1.0.md), [2.0](OCR/ocr-2.0.md), [2.0 Lite](OCR/ocr-2.0-lite.md), [int8](OCR/int8.md), [training record](OCR/training-record.md) |
| [NER/README.md](NER/README.md) | Finding names, addresses and other private text; [1.0](NER/1.0.md), [2.0](NER/ner-2.0.md), [training record](NER/training-record.md) |
| [speech.md](speech.md) | Speech models by others |
| [training-notes.md](training-notes.md) | Names, decision log, fp16 and int8 builds, hardware fallback and self-tests, compute and incidents, verdict of the first round, plans |

These pages replace the old single document `model-finetune-version1.md`.

## Rules for every model

- A set with a research-only or unclear licence is never used for training. It may be used for testing.
- Test images and lines are fixed before training and never trained on.
- Every model exists in more than one precision, and the app chooses by measuring on the PC.
- A new version is compared with the old one on the same test set. Losses are written on the model card.
- Nothing is published without the maintainer's approval.
