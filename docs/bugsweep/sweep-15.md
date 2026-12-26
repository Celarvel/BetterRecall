# Bug sweep 15

Bug sweep 15 ran on 2026-12-09 against the 0.4.6 feature work (branch `v046`, which later shipped as BetterRecall 0.5.0-beta) across four slices: worker and contracts (`A`), agent capture/audio/pipeline (`B`), bench/models/core (`C`), and UI (`D`).

## Result

[v0.5.0-plan.md](../versions/plan/v0.5.0-plan.md) and [v0.5.0-beta-release-notes.md](../releases/v0.5.0-beta-release-notes.md) report 46 findings fixed on branch `v046-fix` (merged in `95e52510`), alongside the `O8` pick-time memory budget (2,200 MB Full / 600 MB Lite) and review follow-ups (`545d1c64`, `94a0082c`, `12b102ce`, `eaf1a4f7`). Severity counts were not recorded in the commits or plans. All findings shipped in 0.5.0-beta (released).

## Findings

### Slice A: worker and contracts

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| A-1 | Unknown | Worker/audio | Speech rarely or never reached Whisper through Silero VAD. | Silero VAD `speech_ms` counted frames instead of milliseconds. | Convert `speech_ms` to milliseconds so speech reaches Whisper. | `ac6e8f66` |
| A-2 | Unknown | Worker/NSFW | The NSFW CNN gate was skipped after an embedder fallback load. | Fallback load path did not re-enable or attach the NSFW CNN gate. | Run the NSFW CNN gate after the embedder fallback load. | `ac6e8f66` |
| A-3 / A-4 | Unknown | Worker/bench | Pick caches did not record which model files they picked, and `bench_ocr` left `models-used.json` out of sync with the chosen pick or wrote it early during a cancelled bench. | Cache records omitted file names and `models-used.json` wrote eagerly. | Include file names in pick caches, keep `models-used.json` in step with `bench_ocr`, and defer `bench_ocr` `models-used.json` writes until bench completion (`545d1c64`, `12b102ce`). | `ac6e8f66`, `545d1c64`, `12b102ce` |
| A-5 | Unknown | Worker/OCR | A GPU OCR benchmark candidate that silently fell back to CPU was recorded as a valid GPU candidate. | CPU fallback during GPU OCR benchmark was not flagged. | Treat a GPU OCR candidate that fell back to CPU as the wrong model. | `ac6e8f66` |
| A-6 | Unknown | Worker/audio | Whisper `auto` device ignored the benchmark pick device, and an explicit unusable Whisper device setting failed instead of falling back. | Device selection omitted the pick device and lacked fallback. | Include the benchmark pick device in Whisper `auto` and fall back when an explicit setting is unusable. | `ac6e8f66` |
| A-7 | Unknown | Worker/NER | A cached NER GPU pick overrode explicit CPU or NPU device settings. | Cached GPU pick took precedence over user device settings. | Make NER GPU pick give way to explicit CPU/NPU device settings. | `ac6e8f66` |
| A-9 | Unknown | Worker/bench | A partial or cancelled benchmark overwrote `device.json` and `nsfw.json`. | Caches were written mid-benchmark before the full run finished. | Write `device.json`, `nsfw.json`, and deferred `models-used.json` records only after a full benchmark run finishes. | `ac6e8f66`, `545d1c64` |
| A-10 | Unknown | Worker/bench | Benchmark CPU runs ignored the worker CPU thread limit. | Bench path did not apply the CPU threads rule. | Apply the CPU threads rule to benchmark runs. | `ac6e8f66` |
| A-12 | Unknown | Worker/memory | Model residency counted the text and vision embedding towers as one slot and could fail to free both. | Single residency entry tracked both towers together. | Charge text and vision towers separately in residency and free both on eviction. | `ac6e8f66` |
| A-13 | Unknown | Worker/models | Lite `missing()` reported Full-only model components as missing. | `missing()` did not filter out non-Lite components. | Filter Lite `missing()` to Lite components only. | `ac6e8f66` |

### Slice B: agent capture, audio, and pipeline

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| B-1 | Unknown | Agent/capture | A slow or late check of an older frame cleared redaction masks already set by a newer frame. | Mask update did not compare frame order/generation. | Ensure older frame checks never clear masks set by a newer frame. | `edaf4e3e` |
| B-2 | Unknown | Agent/capture | Grabs taken solely to refresh masks could turn into stored keyframes or evict a pending keyframe for the same monitor. | Mask-only grabs shared the same pending slot and conversion path as real keyframes. | Never store mask-only grabs as keyframes; queue them beside a pending keyframe of the same monitor (replacing only another mask refresh and carrying over its replay sample). | `edaf4e3e`, `545d1c64` |
| B-3 | Unknown | Agent/replay | Replay ring memory stayed capped even in High, Highest, and Full Steam Ahead modes (or ignored battery mode). | Replay ring budget did not check active performance mode. | Leave replay ring budget uncapped when the active mode (using battery mode on battery) is High, Highest, or Full Steam Ahead. | `edaf4e3e`, `545d1c64` |
| B-4 | Unknown | Agent/worker | Worker idle exit read raw saved settings instead of effective settings. | Idle exit path bypassed effective settings resolution. | Read effective settings for idle exit. | `edaf4e3e` |
| B-5 | Unknown | Worker/contracts | Worker monitor count did not match attached displays and user-selected monitors. | Monitor count was not derived from attached displays intersected with chosen monitors. | Derive worker monitor count from attached displays and chosen monitors. | `ac6e8f66` |
| B-6 | Unknown | Agent/indexing | The fresh-signal embedding scheduler path missed newly arriving captures. | Fresh-signal path did not pull new embeddings. | Take new embeddings on the fresh-signal path. | `edaf4e3e` |
| B-7 (A-Q6) | Unknown | Agent/audio | System audio was still transcribed while a denied app played sound behind an allowed foreground window. | Audio blocking checked only foreground guard spans. | Block system audio whenever the session meter sees a denied process playing sound (falling back to foreground rule if the meter cannot run). | `edaf4e3e` |
| B-8 | Unknown | Agent/capture | A stale timed-out keyframe could enter the hold queue after a flush or generation change. | `push_hold` did not check hold generation before inserting. | Check hold generation before calling `push_hold`. | `edaf4e3e` |
| B-9 | Unknown | Agent/audio | Guard spans could miss speech right at segment boundaries, or unrelated spans could block a segment. | Unpadded span boundaries and coarse overlap check. | Pad guard spans and block a segment only when spans overlap it. | `edaf4e3e` |
| B-10 | Unknown | Agent/capture | Replay unchecked-screen tracking checked monitors on the skip list. | `unchecked_for` did not filter by the skip list. | Apply the skip list in `unchecked_for`. | `edaf4e3e` |
| B-11 | Unknown | Agent/capture | WGC border-required error (`HRESULT` code 10) was not recognized as `BorderRequired`. | Error mapping lacked code 10. | Map `HRESULT` code 10 to `BorderRequired`. | `edaf4e3e` |
| B-12 | Unknown | Agent/audio | Audio transcription batches mixed sound from different applications together. | Batching did not separate segments by sound-source application. | Group audio batches by the app that produced the sound. | `edaf4e3e` |

### Slice C: bench, models, and core

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| C-1 | Unknown | Agent/core | Full benchmark recommendations read saved settings instead of live settings. | `bench full` passed saved settings into recommendation logic. | Run `bench full` recommendations from live settings (pinned by test `eaf1a4f7`). | `edaf4e3e`, `eaf1a4f7` |
| C-3 | Unknown | Worker/bench | Benchmark kept OCR, NSFW, Whisper, and NER models loaded after writing picks, so the old models stayed in RAM instead of switching to the picks. | Worker did not unload bench models after writing picks. | Unload OCR, NSFW, Whisper, and NER after writing bench picks so the next request loads the picked models. | `ac6e8f66` |
| C-4 | Unknown | Agent/audio | Audio-ready check ignored the user-chosen or actually installed Whisper model. | Check assumed a single default Whisper model. | Base audio models readiness on the chosen or installed Whisper model. | `edaf4e3e` |
| C-5 / D-1 | Unknown | Agent/models | `models-needed.json` omitted files requested by saved settings (chosen Whisper + VAD, search model, NSFW precision file), or listed speech models when audio was off. | Needed-files list came only from worker failure reports, not saved settings. | Include files named by saved settings immediately on save (`94a0082c`), listing Whisper and VAD only while system audio or mic is enabled (`545d1c64`). | `edaf4e3e`, `545d1c64`, `94a0082c` |
| C-6 / D-3 | Unknown | UI/core | Setting a performance-mode key back to its already-stored value in Settings lost its custom pin. | Diff against stored value cleared the custom override marker. | Keep a mode key set back to its stored value pinned as custom. | `01faf277` |
| C-7 | Unknown | Agent/models | Lite edition did not block audio model downloads. | Download handler lacked an edition guard for audio models. | Block audio model downloads in Lite. | `edaf4e3e` |
| C-8 | Unknown | Agent/audio | Audio-models readiness stayed stale after downloading or removing speech models. | Cached check was not invalidated after model changes. | Reset the audio models check after model download and removal. | `edaf4e3e` |
| C-9 | Unknown | Agent/models | An edition set download failed immediately if another model operation was busy. | No retry on busy models state. | Retry edition set downloads while models are busy. | `edaf4e3e` |
| C-10 / D-6 | Unknown | Agent/UI | Clicking "Cancel test" in the UI did not stop a running benchmark on the agent, and benchmarks could overlap. | No `bench cancel` IPC verb and no `bench_lock` serialization. | Add UI-only `bench cancel` verb, wire Cancel test to send it, and guard benchmarks with `bench_lock`. | `edaf4e3e`, `01faf277` |

### Slice D: UI and agent index trigger

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| D-2 | Unknown | UI | Onboarding audio card refused to enable audio unless the default Whisper model was installed. | Check required the default Whisper model rather than any installed Whisper model. | Accept any installed Whisper model on the onboarding audio card. | `01faf277` |
| D-4 | Unknown | UI | `capture-wgc`, `capture-border-policy`, and `capture-border-off:*` Home banners displayed generic fallback copy. | Dedicated banner strings were missing. | Add dedicated copy for `capture-wgc` and capture-border banners. | `01faf277` |
| D-5 | Unknown | Agent/indexing | Pressing "Update the index" right after a model switch before stale items appeared did nothing. | Reindex exited immediately when stale item count was 0. | Wait up to 10 minutes and start automatically once stale items appear. | `edaf4e3e` |
| D-7 | Unknown | UI | Changing the runtime picker to `auto` left a stale explicit device selected, or left an invalid device/runtime pair selected. | Pickers did not reset incompatible paired selections. | Reset device when runtime becomes `auto`, and reset runtime on an invalid device/runtime pair. | `01faf277` |
| D-8 | Unknown | UI | Home's 7-day benchmark offer did not appear after unlocking or reconnecting. | Offer eligibility was not rechecked on unlock or reconnect. | Recheck the benchmark offer on unlock and reconnect. | `01faf277` |
| D-9 | Unknown | UI | A deferred donation prompt could stay suppressed even after blocking conditions cleared. | Deferral gate was not rechecked on status updates. | Recheck deferred donation on status changes. | `01faf277` |
| D-10 | Unknown | UI | Capture viewer leaked keyframe pins when closing or switching images. | Viewer released keyframes without unpinning them first. | Unpin keyframes before releasing them in the viewer. | `01faf277` |
| D-11 | Unknown | UI | Clicking Finish in onboarding asked for presence confirmation even when saving needed no presence. | Finish prompted for presence unconditionally before trying to save. | Try saving first and ask for presence only if required. | `01faf277` |
| D-12 | Unknown | UI | Navigating away from the Benchmark page cancelled an in-progress benchmark. | Page unmount triggered cancellation. | Keep the benchmark running when leaving the Benchmark page. | `01faf277` |
| D-13 | Unknown | UI | Benchmark page monitor count did not match captured monitors, and performance mode display stayed stale after a run. | Wrong monitor count source and missing post-run mode refresh. | Count captured monitors and refresh performance mode after a benchmark run. | `01faf277` |
| D-14 | Unknown | UI | Capped OCR benchmark rows did not explain why runs were skipped. | Missing status label for capped rows. | Label capped OCR rows "too slow, runs skipped". | `01faf277` |
| D-15 | Unknown | UI | "Back to window" did not leave F11 fullscreen, and the Timeline index-queue banner stayed visible offline. | Exit button did not clear OS fullscreen; banner ignored connection state. | Leave F11 fullscreen on "Back to window" and hide the Timeline queue banner while offline. | `01faf277` |
| D-16 | Unknown | UI | Unlock settings remained editable in Settings > Security while Developer Mode disabled unlock. | Security page did not disable unlock rows under Developer Mode. | Show unlock as Off and disable unlock toggle and method chips while Developer Mode is active (scoping the lookup to unlock rows in `545d1c64`). | `01faf277`, `545d1c64` |

Note: The `O8` memory-budget change landed in the same batch (`ac6e8f66`, `01faf277`) with pick-time budgets of 2,200 MB (Full) / 600 MB (Lite) and an "Over the memory budget" caption on the Benchmark page.

## False alarms and rejected findings

IDs `A-8` and `A-11` do not appear in the fix commits (`ac6e8f66`, `edaf4e3e`, `01faf277`); no source states whether they were false alarms or skipped.

## Left open or moved

- **Action buttons and one-time dialog for screenshot border banners (`D-4` follow-up)**: noted as not yet built in the O9 notes of `01faf277`, then built on 2026-12-09 in `e5be4595` for 0.5.0-beta.
- **Memory budget for embedder and NSFW picks (`O8` follow-up)**: noted in `01faf277` as lacking measured memory during sweep 15, then added on 2026-12-09 in `a7b43813` for 0.5.0-beta.
- **Denied background audio in replay clips (`B-7` follow-up)**: `B-7` covered system audio transcripts only; replay clip muting for background denied apps was later found in sweep 17 (`S17-1-01`) and fixed in 0.5.3-beta.

## Lessons

- Benchmarks that write caches or `models-used.json` incrementally leave corrupt or misleading state if cancelled; all benchmark outputs must be committed atomically at completion.
- Foreground-only audio privacy rules miss denied apps playing sound in the background, requiring per-session audio monitoring (`B-7`).

## Sources

- [v0.5.0-plan.md](../versions/plan/v0.5.0-plan.md)
- [v0.5.0-beta-release-notes.md](../releases/v0.5.0-beta-release-notes.md)
- Git commits on `v046` / `main`: `ac6e8f66`, `edaf4e3e`, `01faf277`, `545d1c64`, `95e52510`, `94a0082c`, `12b102ce`, `eaf1a4f7`.
