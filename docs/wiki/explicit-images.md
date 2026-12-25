---
title: Explicit images
group: Privacy and security
order: 230
summary: Drop screens that show nudity.
settings: nsfw
keys: privacy.nsfwFilter, privacy.nsfwLevel, privacy.nsfwThreshold, privacy.nsfwPrecision, privacy.nsfwDevice, privacy.nsfwGpuAdapter
related: privacy, models, performance
---
**Filter explicit images** is on by default. A screen that the filter finds explicit is deleted and does not appear in search. The check runs on this PC, before a screen appears in your history. The filter never deletes a screen that you can already see, also when you change the level, the model or the edition.

- **Filter strength**: "Strongest" uses two checks and drops the screen when one of them finds something. "Balanced" uses only the image filter. "Fast" uses only the data of the search model. Lite uses "Balanced".
- **Sensitivity of the search-vector check**: 0.8 is the tested value. Lower drops more.
- **Image filter precision**: the version of the filter model. Automatic uses the result of the benchmark. The smallest version catches a little less.
- **Filter device**: where the filter runs. If the device fails, the processor is used.
- **Graphics card for the filter**: which card to use when you chose "Graphics card".

The filter makes mistakes. It can miss an image, and at the strongest level it also drops some harmless plain pages. Choose a lower level if pages are missing from your history.
