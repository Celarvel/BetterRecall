# BetterRecall Embedding

The model behind search by meaning. It turns a screenshot or a text into a list of 768 numbers (a vector). Things with a similar meaning get similar vectors, so "the chat about the lion photo" finds that screen although the words are not on it.

It is a fine-tune of Google's EmbeddingGemma 2 (Apache-2.0). The stock model treated a screenshot of an app that shows a lion like a photo of a lion. The fine-tune teaches it what a screen is.

## Versions

| Version | What is new | App |
|---|---|---|
| [1.0](1.0.md) | The fine-tuned image side | 0.4.5-beta.part3 |
| [1.1](1.1.md) | 1.0 plus a small check for explicit images, the [NSFW head](../NSFW/head.md) | 0.5.0-beta |
| [1.2](1.2.md) | A better head; corrected manifests | 0.8.0 (not released) |

The vectors of all three are the same, so a new version does not need a new index. In 0.8.0 this is written down as index version 1 for all of them.

## Full and Lite

| | Full | Lite |
|---|---|---|
| Folder | `embeddinggemma-2` | `embeddinggemma-2-lite` |
| Reads | Images and text | Text only (the text that OCR found) |
| Files used | `text` and `vision` in fp16 or int8, token table, NSFW head | `text` in fp16 or int8, token table |
| Size of the download set | 1.43 GB for both precisions together | 764 MB for both precisions together |

The text side is Google's original, unchanged. That is why Lite and Full put texts into the same space.

## How the app runs it

- **Devices:** NPU and Intel graphics through OpenVINO (fp16 file), other graphics cards through DirectML, the processor through ONNX Runtime. int8 runs only through ONNX Runtime.
- **Choice:** on the first start and in the benchmark, the app measures the devices. A device is refused if its results are not numbers or differ too much from the processor's.
- **fp16** means that the weights are stored in 16 bits. The calculation is 32-bit, because the values inside this model get too large for 16-bit calculation.
- **Image detail:** 70, 140 or 280 image tokens per screenshot. More is more accurate and slower. The automatic choice uses the benchmark, else 140. Vectors of different detail can be mixed in one index.
- **Vector length:** 768, 512 or 256 numbers.
- **Fallback:** if a device fails, the next one is tried, down to the processor. SigLIP 2 is a second model for PCs where this one can't run on the NPU, or by choice. Its vectors are not compatible.

Settings: `inference.embeddingModel`, `inference.embeddingPrecision`, `inference.runtime`.

## More

- [Training record](training-record.md): all runs and tables
- [Precision variants and fallback](../training-notes.md#precision-variants-fp16-and-int8-and-the-notice-in-the-app)
- Export: `Scripts/models/export_embeddinggemma2.py`, `export_onnx.py`, `export_lite.py`
