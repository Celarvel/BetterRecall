---
title: Explicit images
group: Privacy and security
order: 230
summary: Drop screens that show nudity.
asks: don't save porn | it deleted a harmless picture | a naked picture was saved anyway | the filter for adult images is too strict
settings: nsfw
keys: privacy.nsfwFilter, privacy.nsfwLevel, privacy.nsfwThreshold, privacy.nsfwPrecision, privacy.nsfwDevice, privacy.nsfwGpuAdapter
related: privacy, models, performance
---
**Filter explicit images** is on by default. A screen that the filter finds explicit is deleted and does not appear in search. The check runs on this PC, before a screen appears in your history. The filter never deletes a screen that you can already see, also when you change the level, the model or the edition.

The list has four levels:

- **Off**: no check.
- **Normal**: the search model checks each screen while it indexes it. This is the level of a new installation. It needs no extra model, unless the search model on your PC cannot check images. Then BetterRecall downloads the image filter model by itself.
- **High**: a separate image filter model checks each screen.
- **Strictest**: both check, and the screen is dropped when one of them finds something.

High and Strictest need the image filter model. If it is not installed, BetterRecall asks before the download and shows the size. The old level stays until the model is downloaded and checked. If you change the setting again before the download ends, your last choice counts. A lower level does not delete the model.

BetterRecall Lite, and a PC that indexes screens by text or with SigLIP 2, always use the image filter model. There you see only **On** and **Off**. An installation from before 0.8.0 keeps its level: "Fast" is now Normal, "Balanced" is High and "Strongest" is Strictest.

If the image filter model is needed but missing, for example because the PC is offline, new screens are stored but do not show in Timeline and Search. They are checked and appear when the model is there.

You see these settings only where they have an effect:

- **Limit for explicit images** (under Advanced): for the check with the search model, in Normal and Strictest. 0.8 is the tested value. Lower drops more.
- **Image filter precision**: the version of the filter model. Automatic uses the version that fits the device. The smallest version catches a little less. On an NPU, the filter always uses fp16.
- **Device for the image filter**: where the filter model runs. Automatic lets BetterRecall choose. If the device fails, the processor is used.
- **Graphics card for the image filter**: which card to use when you chose "Graphics card".

The last three are under Settings > Inference & Performance > Performance and hardware > Advanced.

The filter makes mistakes. It can miss an image or drop a harmless screen. Choose a lower level if pages are missing from your history.
