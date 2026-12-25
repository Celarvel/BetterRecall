---
title: Search by meaning
group: Capture and search
order: 450
summary: The model that finds pictures and text by what they mean.
settings: index
keys: inference.embeddingModel, inference.runtime, index.dim, index.weakMatchBelow, inference.embeddingPrecision
related: search, models, benchmark
---
BetterRecall stores a row of numbers for each capture. It describes what the capture is about. That is how a search finds a picture that shows what you typed.

- **Search model**: a change makes BetterRecall read your whole history again. Until that is done, search by meaning finds only the captures that are already done.
- **Runtime and device**: where the model runs. If your choice does not work on this PC, Automatic is used.
- **Vector size**: smaller needs less space and is faster but less accurate. A smaller size also shortens what is already stored. Going back up needs the pictures.
- **Label results below this score as weak matches (0 turns it off)**: only changes the label of a result. Nothing is hidden.

The precision of the model is chosen on the Models page.

## Update older captures

This reads old captures again with the present models. It runs in the background and waits while the PC is busy or on battery.
