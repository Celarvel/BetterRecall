# Speech models

BetterRecall can turn speech from the PC's sound and the microphone into text. It uses models by others for this and has not trained its own. They are part of the Full edition.

| Model | Folder | Size | Licence | Job |
|---|---|---|---|---|
| Silero VAD 6.2.3 | `silero-vad` | 2.3 MB | MIT | Decides whether a piece of sound has speech. Runs on the processor. Only speech goes on to Whisper |
| Whisper large-v3-turbo | `whisper-large-v3-turbo` | 822 MB | MIT | Speech to text, finds the language by itself |
| Whisper small | `whisper-small` | 255 MB | see the `LICENSE` in the folder | Smaller and faster, less accurate |
| Whisper base | `whisper-base` | 83 MB | see the `LICENSE` in the folder | Smallest |

- **How it runs:** the Whisper files are int8 models for OpenVINO GenAI. They run on the NPU, the graphics chip or the processor. With the automatic choice the app prefers the NPU, then the processor. The setting `audio.whisperModel` chooses the model.
- **Make the files again:** `Scripts/models/export_whisper.py` for Whisper, `Scripts/models/fetch_models.py` for Silero. Sources and revisions: `Scripts/models/README.md`.
- **Limits:** no accuracy test of our own is recorded for these models.

Sources: `rust/crates/br-fetch/models-catalog.json`, `Scripts/models/README.md`, `LICENSING.md`.
