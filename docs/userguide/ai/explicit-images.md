---
about: nudity filter, strength, device
full: 0ba00830ffda
---
`privacy.nsfwFilter` "Filter explicit images": default on. Explicit screen deleted before it appears in history or search. Check on this PC. Never deletes a screen already visible in history, also after change of level, model, edition. Settings > Privacy & Security > Explicit images.

`privacy.nsfwLevel`: default `fast`. Levels in the list:
- Off: `privacy.nsfwFilter` off, no check.
- Normal, `fast`: search model checks while indexing. No extra model, unless the search model on this PC cannot check images: then the image filter model downloads by itself.
- High, `balanced`: separate image filter model.
- Strictest, `strongest`: both, either drops.

High, Strictest need the image filter model: asks before download, shows size; old level stays until downloaded and checked. Changed again before the download ends: last choice counts. Lower level does not delete the model.

Lite, and PC indexing by text or with SigLIP 2: always the image filter model, only On and Off. Installation from before 0.8.0 keeps its level: Fast is Normal, Balanced is High, Strongest is Strictest.

Model needed but missing (offline): new screens stored, not shown in Timeline and Search until checked.

Shown only where they have an effect:
- `privacy.nsfwThreshold` "Limit for explicit images": default 0.8, 0.3 to 0.95. Search-model check, Normal, Strictest. Lower drops more.
- `privacy.nsfwPrecision` "Image filter precision": default `auto` (fits the device), `fp32`, `fp16`, `int8` (smallest, catches a little less). On an NPU always `fp16`.
- `privacy.nsfwDevice` "Device for the image filter": default `auto`, `npu`, `igpu`, `gpu`, `cpu`. Failure: processor.
- `privacy.nsfwGpuAdapter` "Graphics card for the image filter": default `auto`. Only with `gpu`. These three: Settings > Inference & Performance > Performance and hardware > Advanced.

Makes mistakes: misses images, drops harmless screens. Pages missing: lower level.
