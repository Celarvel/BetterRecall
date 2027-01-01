---
about: search model, vector size, reindex
full: 8e793e921b60
---
Numbers per capture describe its meaning; finds pictures by words. Settings > Capture & Search > Text recognition and search.
- `inference.embeddingModel` "Search model" (Models page): `auto` (default), `betterrecall`, `siglip2`, `text`. Change to or from `siglip2` rereads whole history (others share one index); until done, search by meaning covers only finished captures.
- `index.dim` "Search index detail": 768 (default, most accurate), 512, 256. Smaller: less space, faster; shortens stored vectors. Going up needs the pictures.
- `index.weakMatchBelow` "Weak match limit": default 0.65. Label only, hides nothing.
- `inference.embeddingPrecision` "Precision of the search model": Settings > Inference & Performance > Performance and hardware > Advanced, default `auto`.

## After an update
New search model needs its own index: history read again in background, by itself. Text search complete meanwhile; search by meaning only finished captures. Nothing deleted. One way: older BetterRecall can't use that history.

## Update older captures
Rereads old captures with present models. Background; waits while PC busy or on battery.
