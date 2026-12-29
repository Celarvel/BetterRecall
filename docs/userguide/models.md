---
title: Models
group: Speed and models
order: 520
summary: Download, change and remove the AI models.
asks: the download does not finish | #install-by-hand how do I add a model without internet | delete a model I don't need | #versions which model size should I take | why does it need so many gigabytes of models
settings: models
keys: inference.nerPrecision, inference.modelDir
related: redaction, editions, performance, text-recognition, network, updates
---
The models read text, search by meaning, filter images, find names and turn speech into text. They run on this PC. Downloads come from Hugging Face, and each file is checked before it is used.

## The page

At the top you choose which models are used: the speech model, the text recognition engine with its Full or Lite model, and the search model. After a change to or from SigLIP 2, your whole history is indexed again. **Model folder** sets another place for the models. Empty means the normal data folder.

Below, there is a card for each model. It shows whether the model is installed, its size, and what it is for. You can download it, cancel, or uninstall it. When you uninstall a model, what it does stops until you download it again. Your history stays.

Uninstalling text recognition has a special effect: private text can't be found any more. See [Private text](redaction.md#without-text-recognition).

## Versions

Some models come in several precisions. Smaller ones are faster and need less space, and some make a few more mistakes. "Automatic" uses the one that fits the device the model runs on. You choose the precision under Performance and hardware > Advanced. After a change, the new file is downloaded and the old one is removed. With "Automatic" several versions stay on the disk, because a model can move to another part of the PC.

This also holds for the **Precision of name and address detection**.

## Install by hand

Without internet, use "Install manually": copy a model folder with its manifest.json into the models folder, then select Refresh.

## Downloads that wait

On a metered connection, automatic downloads wait. Downloads you start yourself still run. A download that stops keeps the part it has.

New models of a new version come with the update. See [Updates and About](updates.md).
