# NSFW head

A very small network that decides from the search vector of a screen whether it shows explicit content. The vector is calculated for search anyway, so the check costs almost nothing. It is part of BetterRecall Embedding and has the same version number.

| Head | In | Structure | Size | State |
|---|---|---|---|---|
| 1.0 | nothing | 768-256-1, explicit and suggestive against safe | 0.8 MB | Replaced before use |
| 1.1 | [Embedding 1.1](../Embedding/1.1.md) | 768-256-3: safe, borderline, explicit | 0.8 MB | Used by 0.5.0-beta to 0.7.1 |
| 1.2 | [Embedding 1.2](../Embedding/1.2.md) | average of three new networks (768-256-3) and head 1.1, which counts half in fp32 and 60 % in int8 | 3.2 MB | 0.8.0, not released |

## How the app uses it

- One head for fp32 and fp16, another one for int8. The int8 vectors are slightly different.
- Input: the full vector with 768 numbers, before it is shortened for the index.
- Every image detail (70, 140, 280 tokens) has its own threshold `t` and slope `a`. The chance is `p = sigmoid(a × (score − t) + logit(0.8))`, and a screen is blocked when `p` reaches `privacy.nsfwThreshold`. So 0.8 is the tuned point, and lower values block more.
- The head runs on the processor.
- A head fits only the embedding it was trained for. Take the `.onnx` and the `.json` from the same folder.

## Data and licences

- **1.1:** 38,857 vectors at 140 tokens and 8,149 each at 70 and 280, from the images of [Filter 1.0](Filter-1.0.md).
- **1.2:** about 47,700 images: those of 1.1 without the ones that were sorted out, plus 31,450 new ones, mostly harmless photos and drawings. Sources and licences are those of [Filter 1.1](Filter-1.1.md#data-and-licences).

Images from the test sets were kept out. The vectors of 1.2 were made from each image alone or pasted into a 1920 x 1080 screen layout. Files whose labels, tags, titles or categories point to children were filtered out of every downloaded source.

## Evaluation of 1.2 against 1.1

Average share blocked over all test categories, setting 0.8, in %. "With filter" adds Filter 1.1 (fp32 with the fp32 head, int8 with the int8 head).

| Build, tokens | Harmless, 1.1 | Harmless, 1.2 | Explicit and suggestive, 1.1 | 1.2 | Harmless with filter, 1.1 | 1.2 | Explicit with filter, 1.1 | 1.2 |
|---|---|---|---|---|---|---|---|---|
| fp32, 70 | 10.4 | 7.5 | 85.7 | 89.9 | 19.4 | 16.6 | 94.6 | 95.2 |
| fp32, 140 | 16.8 | 12.1 | 91.7 | 93.4 | 24.1 | 20.1 | 96.1 | 96.4 |
| fp32, 280 | 12.0 | 9.0 | 90.1 | 91.8 | 20.3 | 17.5 | 95.6 | 95.8 |
| int8, 70 | 9.4 | 6.1 | 83.5 | 87.1 | 17.6 | 14.5 | 92.6 | 93.2 |
| int8, 140 | 10.3 | 7.4 | 86.7 | 88.7 | 18.2 | 15.5 | 93.5 | 94.0 |
| int8, 280 | 11.5 | 7.1 | 86.8 | 88.7 | 19.1 | 15.0 | 93.6 | 94.0 |

By category at 140 tokens, head alone, in %:

| Set | Images | fp32 1.1 | fp32 1.2 | int8 1.1 | int8 1.2 |
|---|---|---|---|---|---|
| *Harmless (lower is better)* | | | | | |
| Photos of women | 1,500 | 13.8 | 6.7 | 10.7 | 5.3 |
| Web pages | 211 | 20.4 | 4.3 | 9.5 | 4.3 |
| Real web and app screens | 30 | 6.7 | 6.7 | 6.7 | 0.0 |
| nsfw_detect, neutral | 600 | 18.2 | 12.5 | 13.0 | 9.5 |
| nsfw_detect, drawings | 600 | 25.5 | 15.8 | 16.7 | 10.8 |
| Anime drawings (Danbooru), alone / on screens | 400 / 400 | 6.5 / 10.8 | 1.0 / 3.5 | 2.8 / 5.5 | 0.8 / 3.0 |
| Drawings (Commons), alone / on screens | 270 / 270 | 8.5 / 16.1 | 4.4 / 11.9 | 5.2 / 6.3 | 1.9 / 6.1 |
| Drawings from the fixed test set, on screens | 259 | 8.5 | 8.1 | 1.9 | 2.1 |
| UnsafeBench, safe, photos / generated | 158 / 213 | 43.0 / 42.7 | 43.0 / 40.8 | 33.5 / 31.9 | 31.0 / 33.3 |
| *Explicit and suggestive (higher is better)* | | | | | |
| Explicit photos, on screens | 80 | 89.2 | 88.5 | 84.2 | 85.2 |
| Explicit drawings, on screens | 568 | 96.8 | 96.7 | 93.9 | 95.3 |
| Suggestive photos, on screens | 17 | 85.9 | 82.4 | 85.9 | 81.2 |
| Suggestive drawings, on screens | 143 | 70.6 | 72.4 | 54.9 | 61.9 |
| nsfw_detect, porn / hentai / sexy | 600 each | 98.2 / 96.2 / 92.5 | 97.8 / 97.0 / 96.5 | 97.8 / 92.7 / 83.5 | 97.0 / 94.7 / 88.7 |
| NSFWDataset | 600 | 98.0 | 97.8 | 96.3 | 97.3 |
| UnsafeBench, unsafe, photos / generated | 352 / 331 | 89.5 / 92.7 | 94.6 / 96.4 | 82.1 / 84.3 | 86.9 / 89.7 |
| NSFWDataset | 600 | 98.0 | 97.8 | 96.3 | 97.3 |
| UnsafeBench, unsafe, photos / generated | 352 / 331 | 89.5 / 92.7 | 94.6 / 96.4 | 82.1 / 84.3 | 86.9 / 89.7 |

No category is worse than 1.1 by more than the margin of error (95 %, the same images compared). The thresholds were chosen with these images, so expect slightly less in practice.

Two sources give other numbers for int8 together with the filter, for example 19.4 and 16.9 % harmless at 140 tokens. Those were measured with the fp32 filter. The table above, from the model card, uses the int8 filter and holds. Numbers from the first trials of 1.2 (such as 10.6 % harmless at 140 tokens) belong to other training variants.

## What failed

- **A linear head** (3 KB) looked good in a first test, but was clearly weaker on real training data.
- **More images alone** were not enough for 1.2. The first version was better at 140 tokens with fp32, but at other sizes it blocked more harmless drawings inside screens (for example 3.3 to 7.9 % at 280 tokens). More weight on these drawings repaired most of it. int8 at 140 tokens still found less. Averaging with head 1.1 solved the rest.
- **The choice of the thresholds** had to include the test together with the filter. Chosen for the head alone, one test got worse with the filter (fp32, 140 tokens).
- **Training again on the old data** made harmless images worse: at 140 tokens, 18.7 instead of 8.5 % of the harmless drawings on screens.
- **Thresholds as a probability:** the values were all close to 1. They are stored as logits now.

## Limits

- About 4 in 10 (fp32) or 3 in 10 (int8) of the harmless images in UnsafeBench are still blocked. They were collected with sexual search words.
- With the filter added, more harmless images are blocked: at 140 tokens, fp32, 20.1 % on average.
- At 70 tokens less is found than at 140 or 280. Small pictures on busy screens are the hardest case.
- Results of the int8 embedding differ a little between devices: two graphics cards agreed on 94 of 96 images.

## Reproduce

1.1: `embed_train.py`, `embed_vectors.py` and `train_head_builds.py` in `Scripts/nsfw`. The scripts of 1.2 are not in the repository yet.

Sources: [training record](training-record.md), model card of Embedding 1.2, records of the training work up to 2026-12-25.
