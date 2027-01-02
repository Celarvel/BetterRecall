# Check for explicit images

BetterRecall can keep explicit images out of its history. A new screen is stored hidden until it was checked. If the check blocks it, it is deleted and never gets searchable. Two models do this, alone or together.

| Model | What it is | Versions |
|---|---|---|
| Celarvel NSFW Filter | A classifier for the whole screen, 9 to 32 MB. It looks at every cell of 32 x 32 pixels, so it also finds small pictures in a large window | [1.0](Filter-1.0.md) (0.5.0 to 0.7.1), [1.1](Filter-1.1.md) (0.8.0) |
| NSFW head | A very small network that reads the search vector of the screen. Part of [BetterRecall Embedding](../Embedding/README.md) | [1.1 and 1.2](head.md) |

Both sort images into three classes: safe, borderline (suggestive) and explicit. Photos and drawings count. Borderline is blocked too by default. Sport, swimwear, portraits and ordinary drawings count as safe.

Up to 0.4.5 there were two other models: a classifier by Falconsai (430 MB) and the NudeNet detector. On screens they blocked 59 % of explicit images; the classifier added little because it shrank the screen to 224 x 224 pixels. See [evaluation](evaluation.md) and [the first plan](first-plan.md).

## Levels

| Setting `privacy.nsfwLevel` | Name in 0.8.0 | What runs |
|---|---|---|
| filter off | Off | Nothing |
| `fast` | Fast | The head only. If there is no head, the filter |
| `balanced` | Normal | The head; when it blocks, the filter takes a second look |
| `strongest` | Strict | The filter on every screen, then the head like at Normal |

- Up to 0.7.1 the default is `strongest`. In 0.8.0 new installs start with Normal (`balanced`), and existing installs keep their level.
- **Second look (0.8.0).** The head takes many harmless text pages for explicit. Of 324 such pages it dropped 10, 36 and 66 at 70, 140 and 280 image tokens; with the second look it dropped none. On the sets with real explicit images it loses between 0 and 0.7 points (± 0.6). The screen is dropped only when the borderline score of the filter is at least 0.02. Pages with explicit text only are no longer dropped here; the check for explicit text covers them.
- Lite, and a Full install that searches by text only, have no vector of the picture and so no head. There the filter runs alone. 0.8.0 shows only On and Off for them.
- `privacy.nsfwThreshold` sets how strict the head is. 0.8 is the tuned value; lower blocks more. The lowest value in the settings window is 0.5 up to 0.7.1 and 0.3 in 0.8.0. It does not change the filter, which uses the fixed thresholds in its manifest.
- `privacy.nsfwPrecision` chooses automatic, fp32, fp16 or int8 for the filter.

## Failure

Checked in the code of 0.8.0 (`br-agent/src/scheduling/embedding_scheduler.rs`, `br-worker/src/engine/real.rs`, `br-worker/src/models/nsfw_gate.rs`):

- An error never counts as "safe". The screen stays hidden and is tried again later, at first with the check alone. While a model is missing, the next try comes after 10 minutes.
- If the filter can't run on a device, the next one is tried: NPU, Intel graphics chip, graphics card, processor.
- With Strictest and BetterRecall Embedding in use, a missing head stops the check until the head is there. With Normal, the filter takes over.
- An unknown or missing level counts as Strictest.
- Only hidden screens are checked. A screen that is already visible is never deleted by the filter, for example after a change of the model (`6f8a963b`, in 0.7.0, 0.7.1 and 0.8.0).

## Good to know

- Both models make mistakes in both directions. They are a help, not a guarantee.
- The training images are not published. The public ones are listed with author and licence in `ATTRIBUTION.csv` of each model.
- Files whose labels, tags, titles or categories point to children were filtered out of every downloaded source. For 1.1 this relies on those records; the maintainer also checked images by hand alongside the AI agent, but not every safe photo.
- Some training drawings (Danbooru) have no open licence of their own. LAION-derived and research-only sets were not used for training.

## Pages

[Filter 1.0](Filter-1.0.md), [Filter 1.1](Filter-1.1.md), [head](head.md), [evaluation](evaluation.md), [training record](training-record.md), [first plan](first-plan.md). Scripts: `Scripts/nsfw`, described in `Scripts/Scripts.md`.
