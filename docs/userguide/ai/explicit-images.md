---
about: nudity filter, explicit text, strength, device
full: 5730cfedcb8a
---
`privacy.nsfwFilter` "Filter explicit images": default on. Explicit screen deleted before it appears in history or search. Check on this PC. Never deletes a screen already visible in history, also after change of level, model, edition. Settings > Privacy & Security > Explicit images.

`privacy.nsfwLevel`: default `balanced`. Levels in the list:
- Off: `privacy.nsfwFilter` off, no check.
- Fast, `fast`: search model checks while indexing. No extra model, unless the search model on this PC cannot check images: then the image filter model downloads by itself. Can drop harmless text pages.
- Normal, `balanced`: like Fast, image filter model takes a second look before a drop; sees nothing: screen stays.
- Strict, `strongest`: image filter model checks every screen too, drops what it finds. Can drop harmless pages. Settings shows a note at Fast and Strict: "Could filter out harmless pages."

Normal, Strict need the image filter model: asks before download, shows size; old level stays until downloaded and checked. Changed again before the download ends: last choice counts. Lower level does not delete the model.

Lite, and PC indexing by text or with SigLIP 2: always the image filter model, only On and Off. Installation from before 0.8.0 keeps its level: Fast stays Fast, Balanced is Normal, Strongest is Strict.

Model needed but missing (offline): new screens it has to check stored, not shown in Timeline and Search until checked.

`privacy.nsfwText` "Hide windows with explicit text": default on, only while `privacy.nsfwFilter` is on. Each window judged on its own text. Explicit: window black in saved screen and replays, text and title not saved, other windows stay. Almost whole screen black: not saved. Swearing does not count, title alone never hides. Live pictures for AI apps (`capture_app_now`) and Recall Gate `screenshot` with source `now`: same check; explicit app window or failed check = not sent, whole monitor = explicit windows black. New screens only. Needs text recognition and the explicit text model. Check fails: saved as is, message after repeated failures. Model 4.4 MB, downloaded with the other models. Model not installed: note below the switch, nothing covered. Instant replay can show the window for some seconds before it turns black.

Shown only where they have an effect:
- `privacy.nsfwThreshold` "Limit for explicit images": default 0.8, 0.3 to 0.95. Search-model check, every level. Lower drops more.
- `privacy.nsfwPrecision` "Image filter precision": default `auto` (fits the device), `fp32`, `fp16`, `int8` (smallest, catches a little less). On an NPU always `fp16`.
- `privacy.nsfwDevice` "Device for the image filter": default `auto`, `npu`, `igpu`, `gpu`, `cpu`. Failure: processor.
- `privacy.nsfwGpuAdapter` "Graphics card for the image filter": default `auto`. Only with `gpu`. These three: Settings > Inference & Performance > Performance and hardware > Advanced.

Makes mistakes: misses images, drops harmless screens. Pages missing: lower level; text pages missing at Fast: Normal.
