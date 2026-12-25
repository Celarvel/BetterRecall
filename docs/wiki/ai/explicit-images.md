---
about: nudity filter, strength, device
full: 52c6256ac29a
---
`privacy.nsfwFilter` "Filter explicit images": default on. Explicit screen deleted before it appears in history. Check on this PC. Never deletes a screen already visible in history, also after change of level, model, edition. Settings > Privacy & Security > Explicit images.

- `privacy.nsfwLevel` "Filter strength": `strongest` (default: two checks, either drops), `balanced` (image filter only), `fast` (search model data only). Lite: `balanced`.
- `privacy.nsfwThreshold` "Sensitivity of the search-vector check": default 0.8, 0.3 to 0.95. Lower drops more.
- `privacy.nsfwPrecision` "Image filter precision": `auto` (default, benchmark), `fp32`, `fp16`, `int8` (smallest, catches a little less).
- `privacy.nsfwDevice` "Filter device": `auto` (default), `npu`, `igpu`, `gpu`, `cpu`. Failure: processor.
- `privacy.nsfwGpuAdapter` "Graphics card for the filter": only with `gpu`.

Makes mistakes: misses images; strongest drops some harmless plain pages. Pages missing: lower level.
