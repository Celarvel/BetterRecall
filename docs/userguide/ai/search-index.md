---
about: search model, vector size, reindex
full: 29d47a3cf0ea
---
Numbers per capture describe its meaning; finds pictures by words. Settings > Capture & Search > Search and index.
- `inference.embeddingModel` "Search model": `auto` (default), `betterrecall`, `siglip2`, `text`. Change to or from `siglip2` rereads whole history (others share one index); until done, search by meaning covers only finished captures.
- `inference.runtime` "Runtime and device": `auto` (default), `openvino:npu`, `openvino:gpu`, `openvino:cpu`, `ort:cpu`, `directml:gpu`. Not working here: Automatic.
- `index.dim` "Vector size": 768 (default, most accurate), 512, 256. Smaller: less space, faster; shortens stored vectors. Going up needs the pictures.
- `index.weakMatchBelow` "Label results below this score as weak matches (0 turns it off)": default 0.65. Label only, hides nothing.
- `inference.embeddingPrecision`: Models page, default `auto`.

## After an update
New search model needs its own index: history read again in background, by itself. Text search complete meanwhile; search by meaning only finished captures. Nothing deleted. One way: older BetterRecall can't use that history.

## Update older captures
Rereads old captures with present models. Background; waits while PC busy or on battery.
