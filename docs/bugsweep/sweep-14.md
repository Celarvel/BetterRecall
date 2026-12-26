# Bug sweep 14

Bug sweep 14 ran on 2026-12-05 against BetterRecall 0.4.5-beta.part3 (branch `v045`) across the UI (`A` slice), agent (`B` slice), and worker/models (`C` slice) after the 0.4.5 part 2 and part 3 changes.

## Result

Two fix commits (`34a9d96b` and `37076ddb`) landed 19 tracked finding IDs (7 UI items in `A1` to `A8` excluding `A6`, and 12 agent/worker items covering `B1` to `B8` excluding `B5` and `C1` to `C7` with `B4`/`C4` and `B6`/`C2` paired), plus one follow-up commit (`38df243a`) for background fetching of missing OCR files linked to `B4`. Severity counts were not recorded in the commits or changelog. Note: `BetterRecall.agents.md` timeline mentions "14 UI + 14 agent/worker", while the two fix commits list 7 distinct UI finding IDs and 12 distinct agent/worker entries (covering 14 IDs when counting paired IDs `B4`/`C4` and `B6`/`C2`). All fixed items shipped in 0.4.5-beta.part3 (released).

Note on numbering: [v0.4.7-plan.md](../versions/plan/v0.4.7-plan.md) originally reserved "Bug sweep 14" for the later consolidation release, which [v0.5.0-plan.md](../versions/plan/v0.5.0-plan.md) moved to sweep 16 after 0.4.5 part 3 took number 14.

## Findings

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| A1 | Unknown | UI | The automatic donation prompt could appear before unlock or while Recovery/Reset dialogs were open, and stole focus from the password box. | Donation prompt did not gate on unlock state or open recovery/reset dialogs. | Wait until unlocked with no Recovery or Reset dialog open, and stop taking focus from the password box. | `34a9d96b` |
| A2 | Unknown | UI | Rapid OCR model and quantization changes could race each other and trigger overlapping downloads. | Picks were saved and downloaded concurrently without serialization. | Save OCR model and quantization picks one at a time and start the download after the last pick. | `34a9d96b` |
| A3 | Unknown | UI | Reindex start and stop errors were missing from Settings or appeared only on Home. | Error reporting routed banner errors to Home only and skipped the Settings card. | Show reindex start/stop errors on the Settings card and route banner errors to the action bar. | `34a9d96b` |
| A4 | Unknown | UI | The Timeline filter remained open after Escape, changing day, opening the calendar, locking, or leaving the page. | Filter open state was not cleared on navigation, lock, or Escape events. | Close the Timeline filter on Escape, day change, calendar open, lock, and leaving the page. | `34a9d96b` |
| A5 | Unknown | UI | Danger zone date/time pickers allowed scrolling the page behind them and stayed open behind confirmation dialogs. | Picker popups did not block background scroll or close on dialog open. | Block scrolling behind Danger zone pickers and close them when a confirmation dialog opens. | `34a9d96b` |
| A7 | Unknown | UI | A failed load of Timeline page 2 or later displayed the 50,000-capture cap message instead of the real error. | Page 2+ error branch reused the cap text. | Display the actual error message on failed page 2+ loads. | `34a9d96b` |
| A8 | Unknown | UI | Export logs wrote stale UI status into `ui.md`. | Export did not refresh status before generating `ui.md`. | Refresh status before writing `ui.md`. | `34a9d96b` |
| B1 | Unknown | Agent | `gpu yield` replied before a GPU-holding worker actually stopped, leaving the GPU occupied briefly. | Yield handler did not stop the worker synchronously before replying. | Stop a GPU-holding worker before replying to `gpu yield`. | `37076ddb` |
| B2 | Unknown | Agent/capture | A guard snapshot captured while paused could be reused after resume. | Paused snapshots were not discarded on resume. | Discard guard snapshots taken while paused so they are never used after resume. | `37076ddb` |
| B3 | Unknown | Agent/models | `apply_ocr_choice` and `models download ocr` could race, and the old recogniser stayed on disk after switching. | OCR choice and OCR download were not serialized and did not prune the replaced recogniser on completion. | Serialize `apply_ocr_choice` and `models download ocr`, and prune the old recogniser when the download ends. | `37076ddb` |
| B4 / C4 | Unknown | Agent/installer/models | Fresh installs downloaded the original PaddleOCR recogniser or listed it as needed even while a BetterRecall recogniser was active. | Model selection still included or requested the original recogniser alongside BetterRecall OCR. | Do not download the original recogniser on fresh install or list it as needed while a BetterRecall recogniser is in use. Follow-up `38df243a` added automatic background fetching of missing OCR files requested via `models-needed.json` when fallback is needed. | `37076ddb`, `38df243a` |
| B6 / C2 | Unknown | Agent/worker | Reindex resume check ran before the worker completed its `hello` handshake. | Reindex resume did not wait for worker `hello`. | Wait for the worker's `hello` before running the reindex resume check. | `37076ddb` |
| B7 | Unknown | Agent/privacy | A browser pop-up whose owner check failed was left unmasked. | Failed owner lookup failed open. | Mask pop-ups whenever the owner check fails (fail closed). | `37076ddb` |
| B8 | Unknown | Agent | Process enumeration via Toolhelp could fail transiently with `ERROR_BAD_LENGTH` and cache the failure. | Missing retry loop on `ERROR_BAD_LENGTH` and caching of failed lookups. | Retry Toolhelp snapshots on `ERROR_BAD_LENGTH` and stop caching failures. | `37076ddb` |
| C1 | Unknown | Agent/worker | Re-OCR stored Windows OCR fallback text under the ONNX model revision ID. | Re-OCR stamped the configured ONNX model ID even when Windows OCR ran as fallback. | Do not store Windows OCR text under the ONNX model ID during re-OCR. | `37076ddb` |
| C3 | Unknown | Agent/worker | Re-OCR on Lite did not requeue text embeddings after updating capture text. | Re-OCR skipped embedding requeue on the Lite path. | Requeue embeddings after re-OCR on Lite. | `37076ddb` |
| C5 | Unknown | Worker | `npuElseWindowsOcr` laptop mode failed instead of falling back when the NPU lacked a usable recogniser file. | Missing fallback check when no NPU recogniser file was available. | Fall back to Windows OCR when the NPU has no usable recogniser file. | `37076ddb` |
| C6 | Unknown | Worker | NER ran on another device when no explicit NER device setting was chosen. | Default NER device selection did not default to CPU. | Run NER on the CPU unless a setting selects another device. | `37076ddb` |
| C7 | Unknown | Contracts/core | Setting `governance.gpuYield` to `null` in settings JSON failed deserialization. | Missing null tolerance on `governance.gpuYield`. | Tolerate `null` for `governance.gpuYield`. | `37076ddb` |

## False alarms and rejected findings

IDs `A6` and `B5` do not appear in the fix commits (`34a9d96b`, `37076ddb`); no source states whether they were false alarms, duplicates, or dropped.

## Left open or moved

None recorded as open from sweep 14. The follow-up interaction with `B4` (when a fresh install's chosen recogniser failed on a dictionary bug and needed the original recogniser as fallback) was addressed immediately in `38df243a` so missing OCR files download automatically in the background.

## Lessons

- Removing a fallback model from fresh installs (`B4`) requires an automatic background download path (`38df243a`) so that a runtime fallback does not stall text recognition until the user clicks Download.
- Privacy ownership checks on pop-up windows must fail closed (`B7`) when Windows process or owner queries fail.

## Sources

- [CHANGELOG-0.4.5-beta.part3.md](../releases/CHANGELOG-0.4.5-beta.part3.md) (Sweep 14 section)
- [v0.4.7-plan.md](../versions/plan/v0.4.7-plan.md) and [v0.5.0-plan.md](../versions/plan/v0.5.0-plan.md) (sweep numbering note)
- Git commits on `v045` / `main`: `34a9d96b`, `37076ddb`, `38df243a`.
