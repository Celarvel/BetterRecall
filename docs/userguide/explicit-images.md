---
title: Explicit images and text
group: Privacy and security
order: 230
summary: Drop screens that show nudity and hide windows with explicit text.
asks: don't save porn | it deleted a harmless picture | a naked picture was saved anyway | the filter for adult images is too strict | hide a sex story or an explicit chat | a window is black in my history
settings: nsfw
keys: privacy.nsfwFilter, privacy.nsfwLevel, privacy.nsfwText, privacy.nsfwThreshold, privacy.nsfwPrecision, privacy.nsfwDevice, privacy.nsfwGpuAdapter
related: privacy, models, performance
---
**Filter explicit images** is on by default. A screen that the filter finds explicit is deleted and does not appear in search. The check runs on this PC, before a screen appears in your history. The filter never deletes a screen that you can already see, also when you change the level, the model or the edition.

The list has four levels:

- **Off**: no check.
- **Fast**: the search model checks each screen while it indexes it. It needs no extra model, unless the search model on your PC cannot check images. Then BetterRecall downloads the image filter model by itself. This level can also drop harmless pages that are mostly text.
- **Normal**: like Fast, but before a screen is dropped, the image filter model takes a second look. If it sees nothing, the screen stays. This is the level of a new installation.
- **Strict**: the image filter model checks every screen too, and drops what it finds. This level can also drop harmless pages.

Normal and Strict need the image filter model. If it is not installed, BetterRecall asks before the download and shows the size. The old level stays until the model is downloaded and checked. If you change the setting again before the download ends, your last choice counts. A lower level does not delete the model.

BetterRecall Lite, and a PC that indexes screens by text or with SigLIP 2, always use the image filter model. There you see only **On** and **Off**. An installation from before 0.8.0 keeps its level: "Fast" is still Fast, "Balanced" is Normal and "Strongest" is Strict.

If the image filter model is needed but missing, for example because the PC is offline, new screens that it has to check are stored but do not show in Timeline and Search. They are checked and appear when the model is there.

## Explicit text

**Hide windows with explicit text** is on by default and works while the image filter is on. BetterRecall checks the text of each window on its own. A window with sexually explicit text is covered in black in the saved screen and in replays, and its text and title are not saved. The other windows stay. If almost the whole screen would be black, the screen is not saved. Swearing does not count, and a title alone never hides a window.

A live picture for an AI app or a Recall Gate rule gets the same check. If the picture shows one app and its text is explicit, or the check fails, BetterRecall does not send it. In a picture of a whole monitor only the explicit windows are black.

The check runs on this PC and needs text recognition and the model for explicit text (4.4 MB), which BetterRecall downloads with its other models. It works on new screens only. If the model is not installed, Settings says so below the switch, and no window is covered. If the check of a saved screen fails, the screen is saved as it is, and BetterRecall tells you when it fails again and again.

An instant replay can show such a window for a few seconds, until the check of the first saved screen is done. A single explicit paragraph in a long harmless text can be missed.

## More settings

You see these settings only where they have an effect:

- **Limit for explicit images** (under Advanced): for the check with the search model, at every level. 0.8 is the tested value. Lower drops more.
- **Image filter precision**: the version of the filter model. Automatic uses the version that fits the device. The smallest version catches a little less. On an NPU, the filter always uses fp16.
- **Device for the image filter**: where the filter model runs. Automatic lets BetterRecall choose. If the device fails, the processor is used.
- **Graphics card for the image filter**: which card to use when you chose "Graphics card".

The last three are under Settings > Inference & Performance > Performance and hardware > Advanced.

The filter makes mistakes. It can miss an image or drop a harmless screen. Turn a level down if pages are missing from your history, or use Normal instead of Fast if they are pages with much text.
