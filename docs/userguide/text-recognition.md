---
title: Text recognition
group: Capture and search
order: 440
summary: How BetterRecall reads the text on your screen.
asks: it can't read the text in my screenshots | #the-model it does not read Korean, Russian or Thai | the recognized text is full of mistakes | turn off reading text
settings: ocr
keys: ocr.enabled, ocr.engine, ocr.languages, ocr.device, ocr.model, ocr.precision
related: redaction, search, models, performance
---
**Read text in screenshots** reads each saved picture on this PC. The text is stored encrypted. Without it you can search only window titles, and private text on the screen can't be found and hidden.

## Engine and languages

- **Text recognition engine**: BetterRecall OCR reads the languages of the chosen model, see below. For other languages choose "Windows", and add the language in the Windows settings. Windows can miss lines, for example some card numbers. What it misses is not hidden.
- **Languages**: used by Windows. "auto" takes the display languages of Windows.
- **Device for text recognition** and **Precision of text recognition**: where the model runs and in which version. Automatic lets BetterRecall choose. If the device fails, the processor is used. Both are under Settings > Inference & Performance > Performance and hardware > Advanced. The engine is on the page Models.

## The model

On the Models page you choose the model and its size:

- **BetterRecall OCR 2.0** reads 41 languages: Latin script with Vietnamese, Chinese, Japanese, Korean, Thai, Arabic, Persian, Urdu, Hindi, Marathi, Nepali, Telugu, Tamil, Greek, Russian, Ukrainian and Bulgarian.
- **BetterRecall OCR 2.0 Lite** is faster. It reads only Latin script with Vietnamese, Chinese and Japanese. It turns other scripts into wrong letters, so that text can't be found, and private text in it is not hidden.

With "Automatic" the benchmark picks the model that fits your PC. If Lite fits better than 2.0, the Benchmark page suggests it and says which languages you lose. Nothing changes until you tick the suggestion and choose "Apply selected". Smaller versions of a model (half, int8) read faster and make a few more mistakes.

## Older captures

After you change to a newer model, such as from OCR 1.0 to 2.0, you can read old captures again with "Update older captures" in Settings > Capture & Search > Search and index.
