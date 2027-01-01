---
title: Search by meaning
group: Capture and search
order: 450
summary: The model that finds pictures and text by what they mean.
asks: it reads my whole history again | #after-an-update why is it busy after the update | the results have nothing to do with what I typed
keys: inference.embeddingModel, index.dim, index.weakMatchBelow, inference.embeddingPrecision
related: search, models, performance, troubleshooting
---
BetterRecall stores a row of numbers for each capture. It describes what the capture is about. That is how a search finds a picture that shows what you typed.

- **Search model** (Settings > Inference & Performance > Models): changing to SigLIP 2 or back makes BetterRecall read your whole history again. Automatic, BetterRecall and Text only share one index. Until that is done, search by meaning finds only the captures that are already done.
- **Search index detail** (under Advanced): smaller needs less space and is faster but less accurate. A smaller size also shortens what is already stored. Going back up needs the pictures.
- **Weak match limit** (under Advanced): results found by meaning with a lower score are marked as weak. Nothing is hidden. 0 turns this off.

The **Precision of the search model** and its device are chosen under Settings > Inference & Performance > Performance and hardware > Advanced.

## After an update

Most updates of our search model work with what is already stored, so nothing is read again. If a new model needs its own index, BetterRecall reads your history again by itself, in the background. Search by text finds everything during that time. Search by meaning finds only the captures that are already done. Nothing is deleted.

This works in one direction only. An older version of BetterRecall can't use a history that a newer version has read again. See [Something does not work](troubleshooting.md).

## Update older captures

This reads old captures again with the present models. It runs in the background and waits while the PC is busy or on battery.
