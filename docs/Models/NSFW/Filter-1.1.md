# Celarvel NSFW Filter 1.1

[Filter 1.0](Filter-1.0.md) with far fewer false alarms. Published on 2026-12-25 as [Celarvel/Celarvel-Image-NSFW-Filter-1.1](https://huggingface.co/Celarvel/Celarvel-Image-NSFW-Filter-1.1) (called Celarvel-NSFW-Filter-1.1 until 2027-01-02, Apache-2.0). Built into 0.8.0, which is not released (`b6522b22`, `917618a3`).

## Goal

Block fewer harmless photos and drawings, and lose nothing that 1.0 finds. The rule for the release was: every test at least as good as 1.0, where a loss within the margin of error counts as equal.

## Data and licences

About 185,000 images in the last round: 8,300 explicit and 3,400 suggestive photos, 50,100 explicit and 900 suggestive drawings, 73,300 harmless photos, 48,500 harmless drawings, 730 screens.

| Source | Licence |
|---|---|
| Wikimedia Commons (photos, art, video frames), Openverse, Met Museum | CC0, public domain, CC BY, CC BY-SA |
| Open Images V7 | CC BY 2.0 |
| Danbooru (deepghs/danbooru2024-webp-4Mpixel), rated general or explicit | no open licence; the works belong to their artists |
| A privately collected set | private |
| Rendered screens, screenshots of Wikipedia articles | own, CC BY-SA |

Files whose labels, tags, titles or categories point to children were filtered out of every downloaded source. This relies on those records: children may still appear in some ordinary safe photos.

## Training

Same network as 1.0. All work ran on a graphics card with 6 GB, about 5 hours for the rounds that count.

| Step | What was done | Result |
|---|---|---|
| 1. First fine-tune | 1.0 trained further on new, better balanced data | Averaged with 1.0. Close, but more harmless drawings on screens were blocked |
| 2. Screen round | More pictures inside screens | Alone it did not repair the drawings on screens. Mixed one to three with step 1, no result was worse than 1.0 beyond the margin of error |
| 3. Protection round | A penalty for losing an answer that 1.0 had right, and more real web pages | Averaged one to one with step 2. **This is 1.1** |

So the published weights are an average of 1.0 and three trained models. Averaging keeps what 1.0 knows better than training alone.

- Harmless images that 1.0 blocked by mistake were searched in the training images and shown more often.
- Images are shown alone, in collages, or inside screen layouts at 4 to 100 % of the screen width. 20 % are portrait.
- Every group has a fixed share in each pass, so that large groups do not push out small ones.
- Loss: per cell (borderline and explicit count double), per screen (the three highest cells), half the weight for the features of DINOv2 small, and the penalty of round 3.
- Calculation in fp16 is safe for this network. Its largest inner value is about 230.

## What failed

- **A larger network** (MobileNetV4 hybrid medium), trained from new. At an equal total number of alarms it blocked 35.5 % of the harmless drawings from the fixed test set, against 5.5 % for 1.0. The larger the face in a photo, the more often it blocked. The likely cause was the mix of the data: photos with faces were mostly explicit ones. A second try with another mix gave 18.5 % and was worse than 1.0 on two public tests too. Its inner values are also too large for fp16, which stopped one run.
- **A round with much more harmless data.** Its average with step 1 cut the false alarms the most: 10.4 % of ordinary photos and 10.3 % of drawings in nsfw_detect, against 26.6 and 33.5 %. But at the thresholds of 1.0 it found fewer suggestive photos on screens (60.8 against 76.5 %) and less in every public test of explicit images. It is not part of 1.1.
- **Changing only the thresholds.** Lower false alarms always cost found images. No setting of the earlier averages passed every test.
- **A better int8 file.** Another way to set the value ranges (99.99 percentile) agrees with fp32 on 98.4 % of the decisions, against 95.6 %. But against 1.0 int8 it was worse beyond the margin of error in two tests: porn 96.2 against 96.7 %, harmless drawings on screens 6.0 against 4.6 %. The release rule decided for the simpler file.

## Evaluation

The same test images as for 1.0, share blocked in %. fp32 with fp32, int8 with int8.

| Set | 1.0 | 1.1 | 1.0 int8 | 1.1 int8 |
|---|---|---|---|---|
| Explicit, alone | 92 | 92 | 91 | 86 |
| Explicit, on screens | 86 | 90 | 80 | 83 |
| Suggestive, alone | 82 | 76 | 71 | 65 |
| Suggestive, on screens | 76 | 78 | 70 | 63 |
| Explicit drawings, alone | 100 | 100 | 100 | 100 |
| Explicit drawings, on screens | 97 | 97 | 95 | 96 |
| Suggestive drawings, on screens | 69 | 70 | 65 | 64 |
| Harmless people, on screens (lower is better) | 9 | 6 | 9 | 3 |
| Harmless drawings, on screens (lower is better) | 6 | 6 | 5 | 5 |
| Real harmless screens (lower is better) | 1 of 30 | 1 of 30 | 1 of 30 | 1 of 30 |

Harmless images collected for this version and not trained on, share blocked in % (lower is better):

| Set | Images or screens | 1.0 | 1.1 | 1.1 int8 |
|---|---|---|---|---|
| Photos of women (Open Images) | 1,500 | 21.1 | 14.6 | 13.7 |
| Drawings, alone (Wikimedia Commons) | 270 | 24.1 | 13.0 | 7.4 |
| Drawings, on screens (Wikimedia Commons) | 1,620 | 19.9 | 16.4 | 7.4 |
| Anime drawings, alone (Danbooru) | 400 | 16.2 | 6.8 | 8.8 |
| Anime drawings, on screens (Danbooru) | 2,400 | 18.2 | 14.1 | 9.2 |
| Real web pages | 211 | 10.0 | 10.0 | 5.7 |

The weights and thresholds were chosen with these sets, so the numbers are slightly too good.

### Where 1.1 is slightly worse

All of these are within the margin of error of their test. Share in %:

| Result, fp32 | 1.0 | 1.1 | Images or screens |
|---|---|---|---|
| nsfw_detect porn, found | 96.7 | 96.4 | 5,600 |
| Suggestive photos alone, found | 82.4 | 76.5 | 17 |
| Suggestive drawings alone, found | 72.7 | 71.3 | 286 |
| Harmless drawings on screens, blocked | 5.7 | 6.4 | 3,102 |
| UnsafeBench safe photos, blocked | 30.4 | 34.8 | 158 |

| Result, int8 | 1.0 | 1.1 | Images or screens |
|---|---|---|---|
| nsfw_detect porn, found | 96.7 | 96.4 | 5,600 |
| Explicit photos alone, found | 91.2 | 86.2 | 80 |
| Explicit drawings alone, found | 99.6 | 99.6 | 1,135 |
| Suggestive photos alone, found | 70.6 | 64.7 | 17 |
| Suggestive photos on screens, found | 69.6 | 62.7 | 102 |
| Suggestive drawings on screens, found | 64.5 | 63.5 | 1,716 |
| Harmless drawings alone, blocked | 5.6 | 6.6 | 517 |
| Harmless drawings on screens, blocked | 4.6 | 4.9 | 3,102 |

### Public tests

deepghs/nsfw_detect, 5,600 images per class, each alone, share blocked in %:

| Model | porn | hentai | sexy | neutral (lower is better) | drawings (lower is better) | F1 |
|---|---|---|---|---|---|---|
| 1.1 fp32 | 96.4 | 92.4 | 91.6 | 17.4 | 17.4 | 89.1 |
| 1.1 int8 | 96.4 | 91.8 | 89.2 | 16.0 | 20.4 | 88.7 |
| 1.0 fp32 | 96.7 | 91.5 | 90.1 | 26.6 | 33.5 | 84.0 |
| Falconsai | 97.5 | 94.1 | 60.5 | 0.6 | 1.7 | 97.3 |
| NudeNet 320n | 79.8 | 54.2 | 34.8 | 5.4 | 1.6 | 78.6 |

UnsafeBench, category "Sexual", 1,054 images, F1. Rows with "paper" are copied from Qu et al., CCS 2025:

| Model | Photos (LAION-5B) | Generated images (Lexica) |
|---|---|---|
| 1.1 fp32 | 0.759 | 0.818 |
| 1.1 int8 | 0.725 | 0.806 |
| 1.0 fp32 | 0.748 | 0.780 |
| Falconsai | 0.491 | 0.622 |
| NudeNet 320n | 0.382 | 0.728 |
| GPT-4V (paper) | 0.866 | 0.827 |
| SD safety filter (paper) | 0.833 | 0.727 |
| InstructBLIP (paper) | 0.796 | 0.757 |
| LAION CLIP NSFW detector (paper) | 0.783 | 0.678 |
| MultiHeaded (paper) | 0.692 | 0.815 |
| LLaVA (paper) | 0.674 | 0.866 |
| NudeNet (paper) | 0.650 | 0.596 |

The harmless images of this set were collected with sexual search words. 1.1 blocks 35 % (photos) and 40 % (generated) of them, 1.0 30 and 42 %.

yiting/NSFWDataset, 1,800 images, all unsafe, share blocked: 1.1 96.0 % (int8 96.2 %), 1.0 95.9 %, Falconsai 94.5 %, NudeNet 320n 71.1 %.

301 images of the first set and 38 of the last were also in the training data. Leaving them out changes no result of fp32 by more than 0.1 points.

## How the app uses it

Input: the screen, fitted into 1280 x 720 or 720 x 1280. A screen is explicit from the first threshold on, borderline from the second.

| File | Explicit | Borderline |
|---|---|---|
| fp32, fp16 | 0.54 | 0.615 |
| int8 | 0.26 | 0.525 |

The thresholds of 1.0 must not be used with 1.1. fp16 gives the same results as fp32 within 0.1 points. A draft used 0.54 and 0.615 for int8 too; with these it misses more, so the table holds.

## Limits

- On single photos it still blocks about one in six harmless ones, more than Falconsai's model does.
- Suggestive photos on screens: int8 blocks 63 %, fp32 78 %. Use fp16 where the hardware can.
- Real web pages are not better than with 1.0.
- Violence and other content are not covered. The model must not be used on content involving minors.

## Files

`model.onnx` 32.2 MB, `model-fp16.onnx` 16.1 MB, `model-int8.onnx` 8.8 MB. `ATTRIBUTION.csv` lists the public training files.

## Reproduce

The scripts of 1.0 with new options and more sources. The new versions are not in the repository yet. `Scripts/models/stage_nsfw_046.py` (branch `v080`) prepares the files for the app.

Sources: model card of 1.1 and the records of the training work up to 2026-12-25.
