---
title: Text recognition
group: Capture and search
order: 440
summary: How BetterRecall reads the text on your screen.
asks: it can't read the text in my screenshots | #engine-and-languages it does not read Korean, Russian or Thai | the recognized text is full of mistakes | turn off reading text
settings: ocr
keys: ocr.enabled, ocr.engine, ocr.languages, ocr.device, ocr.model, ocr.precision
related: redaction, search, models, performance
---
**Read text in screenshots** reads each saved picture on this PC. The text is stored encrypted. Without it you can search only window titles, and private text on the screen can't be found and hidden.

## Engine and languages

- **Engine**: BetterRecall OCR reads Latin script with Vietnamese, Greek, Chinese and Japanese. It does not read Korean, Russian or Thai. For those choose "Windows", and add the language in the Windows settings. Windows can miss lines, for example some card numbers. What it misses is not hidden.
- **Languages**: used by Windows. "auto" takes the display languages of Windows.
- **Device**: where the model runs. If the device fails, the processor is used.

## The model

On the Models page you choose the model and its size. BetterRecall OCR is the default in the full edition, and BetterRecall OCR Lite in Lite. Lite is faster and a little less accurate. Smaller versions of a model (half, int8) read faster and make a few more mistakes.

## Older captures

After you change to a newer model you can read old captures again with "Update older captures" in Settings > Capture & Search > Search and index.
