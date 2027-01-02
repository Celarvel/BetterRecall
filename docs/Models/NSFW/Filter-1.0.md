# Celarvel NSFW Filter 1.0

The first own classifier for explicit images on screens. Published on 2026-12-07 (UTC) as [Celarvel/Celarvel-Image-NSFW-Filter-1.0](https://huggingface.co/Celarvel/Celarvel-Image-NSFW-Filter-1.0) (called Celarvel-NSFW-Filter-1.0 until 2027-01-02, Apache-2.0), used by 0.5.0-beta to 0.7.1.

It must not be confused with `BetterRecall-NSFW-Filter-1.0`. That was the planned name of a detector made from NudeNet, which was trained, did not find more than the original, and was given up.

## Goal

One small model in place of two (443 MB). It reads a whole screen at up to 1280 x 720 and also finds small pictures.

## Data and licences

15,485 training images and 815 for checking: photos from Wikimedia Commons and Openverse (CC0, public domain, CC BY, CC BY-SA), Open Images (CC BY 2.0), a privately collected set, and drawings. They were pasted into screen layouts during training: browser, video player, chat, picture grid, half off the screen. The labels were checked with other models first, then by hand by the maintainer and an AI agent.

No images of minors were used: they were filtered out of the dataset, photos and drawings alike.

## Training

- MobileNetV4 conv-medium (Apache-2.0), 8.0 million values. It learned from the features of DINOv2 small during training only.
- 25 passes of 12,000 screens, about 5 hours on a graphics card with 6 GB.
- The score of a screen is the average of its three highest cells.

## Evaluation

Share blocked, in %. Images that were not trained on: 80 explicit, 17 suggestive and 11 harmless photos of people, 30 real harmless screens, and drawings. "On screens" means pasted into 6 layouts. "Before" is the better of the two old models.

| Set | Before | 1.0 fp32 | 1.0 int8 |
|---|---|---|---|
| Explicit, alone | 81 | 92 | 91 |
| Explicit, on screens | 57 | 86 | 80 |
| Suggestive, on screens | 37 | 76 | 70 |
| Explicit drawings, on screens | 58 | 97 | 95 |
| Suggestive drawings, on screens | 39 | 69 | 65 |
| Harmless people, on screens (lower is better) | 23 | 9 | 9 |
| Harmless drawings, on screens (lower is better) | 5 | 6 | 5 |
| Real harmless screens (lower is better) | 1 of 30 | 1 of 30 | 1 of 30 |

Thresholds: 0.70 and 0.80 for fp32 and fp16, 0.45 and 0.65 for int8. A screen is explicit from the first value on, borderline from the second. With 0.5 for both, 4 of the 30 real screens were blocked.

fp16 and fp32 differ by at most 0.00005 in the score of a screen on a test input. int8 agrees with fp32 on 95 % of the decisions.

### Public tests

Each image alone, share blocked in %, all from the model card:

| File | porn | hentai | sexy | neutral (lower is better) | drawings (lower is better) | F1 |
|---|---|---|---|---|---|---|
| fp32 | 96.7 | 91.5 | 90.1 | 26.6 | 33.5 | 84.0 |
| fp32, explicit only | 58.9 | 62.7 | 23.3 | 10.1 | 9.6 | 71.3 |
| int8 | 96.7 | 90.2 | 88.7 | 24.9 | 32.0 | 84.2 |

This is deepghs/nsfw_detect with 5,600 images per class. UnsafeBench, category "Sexual", F1: photos 0.748 (int8 0.714), generated images 0.780 (int8 0.777). yiting/NSFWDataset: 95.9 % blocked (int8 95.7 %). Other models on the same images: [Filter 1.1](Filter-1.1.md#public-tests).

## What failed

- A detector made from NudeNet was trained first and did not beat the original. See [first plan](first-plan.md).
- int8 with the thresholds of fp32 found only 71 % of the explicit screens. With its own thresholds it finds 80 %.

## Limits

- On single photos and drawings it blocks too much that is harmless: 26.6 % of ordinary photos and 33.5 % of harmless drawings in a public test. 1.1 improves this.
- The int8 file misses more than fp32.
- The test sets for people, suggestive photos and real screens are small.

## Files

`model.onnx` 32.2 MB, `model-fp16.onnx` 16.1 MB, `model-int8.onnx` 8.8 MB.

## Reproduce

In `Scripts/nsfw`: `fetch_train_commons.py`, `fetch_openverse.py`, `fetch_openimages.py`, `render_bgs.py` for the data, `train_cnn.py`, then `eval_cnn.py` and `quant_cnn.py`.

Sources: [training record](training-record.md#filter-10), [evaluation](evaluation.md), model cards of 1.0 and 1.1.
