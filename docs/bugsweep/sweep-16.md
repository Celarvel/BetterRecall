# Bug sweep 16

Bug sweep 16 ran on 2026-12-09 against BetterRecall 0.5.0-beta (branch `v046`, after Part A and Part B AMD Experimental landed) as a full-codebase trace by six Gemini 4 Neon Medium agents across slices A through F (agent capture/replay, agent host/models/reindex, core/chat/store, worker/contracts, UI/i18n, and installer/MCP/scripts/conformance), with Claude verifying and fixing every finding.

## Result

[v0.5.0-beta-release-notes.md](../releases/v0.5.0-beta-release-notes.md) reports 62 findings across sweep 16 (`A-1` to `A-12`, `B-1` to `B-5`, `C-1` to `C-7`, `D-1` to `D-7`, `E-1` to `E-20`, `F-1` to `F-9` across the 6 slices; `BetterRecall.agents.md` timeline notes 46 findings fixed in slices A to F, while 57 distinct finding IDs appear in the fix commits). Severity counts were not recorded in the commits or plans. All fixed findings shipped in 0.5.0-beta (released).

## Findings

### Slice A: agent capture, keyframes, replay, and thumbnails

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| A-1 | Unknown | Agent/replay | On the CPU replay path, restoring the cursor patch could expose unmasked screen pixels to the encoder. | Restoring the cursor patch did not re-apply redaction slot masks in the same tick. | Re-apply slot masks after restoring the cursor patch in the same tick. | `403393c5` |
| A-2 | Unknown | Agent/capture | User purge (`forget_recent`) kept in-flight keyframe grabs and could still save them afterward. | Only panic discarded in-flight keyframe grabs. | Call `discard_pending_keyframe` during user purge as well as panic. | `077c80a9` |
| A-3 | Unknown | Agent/keyframes | Encodes already queued before a flush (such as panic or purge) could still finish and store frames. | `PendingEncode` had no flush generation check. | Tag `PendingEncode` with `flush_gen`; skip work and zeroize bytes if a flush occurred before or during encode. | `5924ce5b` |
| A-4 | Unknown | Agent/capture | When draining the WGC frame pool, dirty rectangles from skipped frames were lost. | Only the final frame's dirty rectangles were passed to replay and the change gate. | Merge dirty rectangles of skipped frames into the delivered frame; treat a skipped frame with no dirty data as a full frame. | `3ea020af` |
| A-5 | Unknown | Agent/capture | A single transient `WgcCapture::start` error latched `wgc_failed` until a full capture rebuild, stalling hybrid-GPU PCs where Desktop Duplication is unsupported. | Retry paths did not clear `wgc_failed`, and there was no timed retry. | Clear `wgc_failed` on `retry_now` (`02ed7dde`), and automatically clear the latch 60 s after a transient failure (`3a092b86`). | `02ed7dde`, `3a092b86` |
| A-6 | Unknown | Agent/replay | Replay tried to build pipelines while suspended, and `pipeline_stats` was not answered while replay was stopped. | Missing suspension guard on config apply and missing stopped-state response. | Apply new config only when not suspended, and answer `pipeline_stats` while replay is not running. | `42e97fe5` |
| A-7 | Unknown | Agent/keyframes | Status, diagnostics, and `set_budget` blocked waiting on the encode governor lock during AVIF encoding and database writes. | The governor lock stayed held across encode and store operations. | Hand out one job at a time (`next_job`), encode outside the lock, and charge the governor in `finish`. | `5924ce5b` |
| A-8 | Unknown | Agent/thumbs | Thumbnail byte buffers dropped by the cache or transcode remained in memory unzeroized. | Missing zeroize on drop. | Zeroize thumbnail bytes dropped by the cache and transcode. | `81345e4e` |
| A-9 | Unknown | Agent/keyframes | Keyframe OCR made an extra full BGRA frame copy per call and spawned a dedicated timer thread per OCR call. | Unnecessary frame copy and hand-rolled per-call timeout thread. | Read the grab in place and use `CancelSource::with_timeout` (`0495cf45`), backed by one shared lazy timer thread (`312d4ff7`). | `0495cf45`, `312d4ff7` |
| A-10 / A-11 | Unknown | Agent/capture | Dead capture code (`text_warning_due`, `WARN_AFTER_READING_MS`, `AvifWriter`, empty `CaptureSubsystem::start`, unused constants) and obsolete C# file names in module headers remained in the tree. | Leftovers from earlier refactors and the C# port. | Delete dead code, reuse `gpu_devices::normalize_refresh`, and remove C# file names from headers. | `31c23af6` |
| A-12 | Unknown | Agent/replay | On the GPU replay path, hiding the cursor did not submit a new frame. | Visible-to-hidden cursor transition did not mark the canvas changed. | Mark the canvas changed when the cursor transitions from visible to hidden. | `403393c5` |

### Slice B: agent host, reindex, models, and security

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| B-1 | Unknown | Agent/audio | With screen capture and replay off, browser badge checks returned `NotChecked` and blocked audio capture in Chromium windows. | Guard probes paused whenever visual capture was off. | Keep guard probes running while system audio or microphone capture is active and continuous capture is not paused (`AgentHost::guard_probes_paused`). | `0f9c7aef` |
| B-2 | Unknown | Agent/reindex | When names or addresses were redacted and the NER detector was missing (`entities_missing`), reindex overwrote already-redacted text and stamped `ocr_rev` so the row was never re-read. | Reindex treated `entities_missing` reads as complete OCR results. | Write nothing, leave `ocr_rev` unchanged, and back off until NER is available again. | `13ed5f9f` |
| B-3 | Unknown | Agent/security | Revoking the release key did not push the status warning to connected clients immediately. | `update_status` was a pure read, delaying notification until the next 1 s tick. | Push status immediately when the release key is revoked. | `b0fe358c` |
| B-4 | Unknown | Agent/indexing | After a panic flush, background embedding and reindex kept pulling and decrypting keyframes into RAM; during benchmarks they skewed measured picks. | Pause reason lists omitted `panic` and `bench`. | Pause embedding scheduler and reindex on `panic` and `bench` via named pause-reason lists. | `67c64a60` |
| B-5 | Unknown | Agent/models | A refused (busy or unknown) `models download` could still mutate `selection.json`, and group targets cleared the raw group name instead of resolved components in `models-used.json`. | Target resolution and busy claim happened after editing `selection.json`. | Resolve target and claim download flag before editing `selection.json` or `models-used.json`, and clear every resolved component. | `72e35b18` |

### Slice C: core, chat, store, and crypto

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| C-1 | Unknown | Core/security | After `purge all`, every later startup reported `BadMac`, raised a false privacy warning, and failed to restore tampered settings. | `purge all` destroyed the key but left `keys\settings-guard.json` signed with the old key. | Delete `keys\settings-guard.json` during `purge all` so the next reconcile creates a fresh first-use guard. | `df0591ff` |
| C-2 | Unknown | Core/IPC | The `embedding_switch_estimate` IPC verb alias was unreachable. | `UI_ONLY_VERBS` rejected the underscore form before dispatch; UI uses only `embedding-switch-estimate`. | Remove the dead `embedding_switch_estimate` alias. | `12a18393` |
| C-3 | Unknown | Core/security | A 60 s unlock, presence, or no-Hello purge stamp stayed valid even after `lock`, `panic`, or a pipes-closing relock. | Stamps did not bind to the pipe lock epoch. | Tag stamps with the pipe lock epoch and reject stamps from before the last lock, panic, or relock (re-stamping inside the forgot-passphrase flow). | `463661fb` |
| C-4 | Unknown | Core/chat | Chat bypass audit entries were written to a no-op dependencies audit sink instead of the turn audit. | Wrong audit sink reference. | Write chat bypass audit entries to the turn audit. | `c4e84bf3` |
| C-5 | Unknown | Core/chat | Period tools (`app_timeline`, `get_transcript`) requested up to 40 items while the share gate clamped every plan to 20. | Mismatch between tool cap and share gate cap. | Initially raised `ChatShareGate::MAX_HITS` to 40 (`c4e84bf3`), then set period tools to share at most 20 items like search by maintainer decision (`7d2be830`). | `c4e84bf3`, `7d2be830` |
| C-6 | Unknown | Core/store | `VectorFilter::ALL` excluded replay frames (`kind_mask: 3`). | Bitmask omitted the replay frame kind bit. | Update `VectorFilter::ALL` to include replay frames (`kind_mask: 7`). | `f78fe20d` |
| C-7 | Unknown | Core/crypto | Settings guard and Win32 code kept separate HMAC-SHA256 implementations without zeroizing intermediate state. | Duplicated unzeroized HMAC helper. | Share one zeroizing `secure_key::hmac_sha256` implementation across settings guard and Win32. | `8dbf9cf4` |

### Slice D: worker and contracts

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| D-1 | Unknown | Worker/bench | A benchmark could run alongside background OCR, NER, or NSFW preloads. | Benchmark waited only for the embedder preload. | Wait up to 300 s for every background preload step, returning `Model loading: bench.` on timeout. | `7c30189e` |
| D-2 | Unknown | Contracts/worker | An AMD NPU NER benchmark pick (`npu`) was silently dropped instead of applied. | `NER_PICK_DEVICES` omitted `"npu"`. | Add `"npu"` to `NER_PICK_DEVICES`. | `2c6aea8f` |
| D-4 | Unknown | Worker/memory | With residency enabled, embedder loads reserved room only for the text tower, failed runs leaked a phantom vision slot, and absorbing a preload did not evict down to budget. | Residency accounted for one tower on load, did not release failed vision reservations, and skipped post-absorb eviction. | Reserve both text and vision towers (text-only when configured), release vision slot on run failure, and evict down to budget after absorbing a preload. | `4159db4d` |
| D-5 | Unknown | Worker/contracts | Per-section settings fallback dropped `capture` and `performance` sections. | Fallback list omitted those sections, and `budget` was not skipped on serde load. | Merge `capture` and `performance` in settings fallback and skip reading `budget` from `settings.json`. | `d2ae84e8` |
| D-6 | Unknown | Worker | Under non-ASCII Windows user profile paths, narrow `char*` paths passed to OpenVINO and OpenVINO GenAI (Whisper, `CACHE_DIR`, blob export) failed. | `br-worker` lacked a UTF-8 `activeCodePage` manifest (and version info). | Embed `app.manifest` with UTF-8 `activeCodePage` and version info via `build.rs`. | `194adca8` |
| D-7 | Unknown | Worker/contracts | Dead `WorkerSettings.eco_qos` field remained alongside `budget.worker_eco_qos`. | Leftover field from earlier EcoQoS wiring. | Remove `WorkerSettings.eco_qos` and apply `budget.worker_eco_qos`. | `d2ae84e8` |

### Slice E: UI and translations

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| E-1 | Unknown | UI | `AgentExitWatch` could race across agent spawns. | State lock was not held across spawn. | Hold the `AgentExitWatch` lock across spawn. | `a7d00957` |
| E-2 | Unknown | UI/audio | WASAPI audio player released COM interfaces after `CoUninitialize`, risking undefined behavior or crashes on shutdown. | Drop order called `CoUninitialize` before releasing COM objects. | Explicitly release COM interfaces before calling `CoUninitialize`. | `5ac69268` |
| E-4 | Unknown | UI | Long menu item labels overflowed instead of truncating cleanly. | Menu labels lacked ellipsis truncation. | Ellipsize long menu labels. | `9f91db4f` |
| E-5 | Unknown | UI | Clicking "Ignore all" on the OS Integrity banner failed silently when the store was locked or on other errors. | Error responses were not handled. | Open the unlock overlay when locked and show other errors in the action bar. | `a1aa9e75` |
| E-6 | Unknown | UI | Toggling privacy-lowering switches on Home or MCP failed with "Presence confirmation required" instead of prompting. | Home and MCP switches did not invoke the shared presence prompt. | Confirm presence via `PresencePrompt` (Windows Hello or password fallback) and retry `settings set` once. | `ae1869a4` |
| E-7 | Unknown | UI/i18n | 31 agent and server error texts showed in English only, and `bench last` compared a localized string against a wire string it never received. | `friendly_error_text` and `friendly_server_error` were untranslated; `bench last` matched after localization. | Translate all 31 texts across 9 locales via `tr`/`trf`, match raw wire `"Not found."` in `bench last`, and parse translated `Invalid value for {0}.` in `agent_invalid_key`. | `df0a35af` |
| E-8 | Unknown | UI | Benchmark raw results tables clipped when the card was narrow. | Tables lacked horizontal scroll. | Enable horizontal scrolling for benchmark raw results tables when narrow. | `f4158a49` |
| E-9 | Unknown | UI | Background IPC streams could outlive `PipeAgent` shutdown. | Streams did not follow shutdown cancellation. | Wire streams to `PipeAgent` shutdown cancellation. | `a7d00957` |
| E-10 | Unknown | UI | Starting the Home benchmark offer while locked failed instead of waiting for unlock. | Offer did not defer execution until unlock. | Wait for unlock and run the benchmark only if the Benchmark page is still open. | `a1aa9e75` |
| E-11 | Unknown | UI | Settings dropdown did not highlight the shown value, the API key row did not wrap, and Escape did not close the Bypass dialog. | Missing selection mark, missing wrap, and missing Escape binding. | Mark the shown dropdown value, wrap the API key row, and close the Bypass dialog on Escape. | `ea0a92b8` |
| E-13 | Unknown | UI | Deleting a capture from the Launcher viewer left the deleted capture shown. | Viewer did not update or close after deletion. | Advance or close the Launcher viewer when its capture is deleted. | `2ca1b170` |
| E-14 | Unknown | UI | In narrow windows, the viewer top bar pushed the Close button out of view. | Fixed top-bar controls did not collapse at narrow widths. | Drop position label and Actual size button below 680 px card width so Close stays visible. | `c4a5f41c` |
| E-15 | Unknown | UI | Clicking Unlock on the Timeline page did not open the unlock overlay. | Missing handler wiring to open the unlock overlay. | Open the unlock overlay from Timeline Unlock. | `a1aa9e75` |
| E-16 | Unknown | UI | The Developer Mode presence password dialog lost focus and keyboard input. | Focus was not retained on the password field. | Keep focus and keyboard handling inside the Developer Mode presence password dialog. | `95615b3d` |
| E-17 | Unknown | UI | Ask source detail pane did not display the real keyframe in live mode. | Live keyframe fetch was not wired for Ask source detail. | Load the real keyframe in live mode and release it on close, leave, and removal. | `70419c20` |
| E-18 | Unknown | UI | Ask detail pane, Replays in-app player, and Audit table broke in narrow windows. | Missing responsive layout breakpoints. | Switch Ask detail to an overlay below 900 px, shrink Replays player below 600 px, and narrow Audit Request/Client columns below 840 px. | `f177b1b1` |
| E-19 | Unknown | UI | Consent failed when Windows Hello was missing even with a password set, Enter did not submit, and the player skip button had an inaccurate label. | Missing `HELLO_MISSING` password fallback, missing Enter handler, and wrong label text. | Fall back to password dialog on missing Hello, submit on Enter, and label the player button "Forward 30 seconds". | `a3307e67` |
| E-20 | Unknown | UI/MCP | The MCP approval prompt window briefly appeared before display affinity and topmost flags took effect, exposing it to capture. | Window was shown before setting display affinity and topmost. | Open hidden, apply display affinity and topmost, then show. | `9f91db4f` |

### Slice F: installer, MCP, scripts, and conformance

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| F-1 / F-2 | Unknown | Tests/conformance | Conformance silently skipped when the staged layout version differed from the test crate, and several tests drifted behind preload, log pruning, settings usage, and fail-closed strongest behavior. | `layout_dir()` skipped on mismatch and test expectations were outdated. | Fail on stale layout version (reading worker version info from D-6), log worker at info, and update tests to match current behavior. | `58cb4836` |
| F-3 | Unknown | Contracts/security | `security.backgroundRelockMin`, `ai.endpoint`, and `ai.provider` were not guarded by presence confirmation or `settings-guard.json`. | Keys were absent from `GUARDED_PRIVACY_KEYS`. | Guard all three keys (endpoint and provider while `ai.enabled` is on) and verify onboarding presence (`bd3708e5`). | `e37291d8`, `bd3708e5` |
| F-4 | Unknown | Scripts/models | Signed builds accepted placeholder SHA-256 hashes in the model catalog, and `whisper-small`/`whisper-base` carried placeholder hashes and MIT instead of Apache-2.0. | Build script had no release-catalog check; catalog had unpinned placeholder entries. | Refuse placeholder hashes or mismatched component byte totals in signed builds (`0595d472`), and pin real Hugging Face hashes and Apache-2.0 licenses (`85cad1b8`). | `0595d472`, `85cad1b8` |
| F-5 | Unknown | MCP | The MCP relay install check ignored Developer Mode, unlike every other entry point. | Relay did not route its install check through `enforce_outcome_in`. | Apply Developer Mode to the relay install check via `enforce_outcome_in` while keeping copy detection strict. | `fddbb271` |
| F-6 | Unknown | Scripts/models | `model_catalog.py` dropped optional `whisper-small` and `whisper-base` entries when regenerating the catalog. | Script required every entry to belong to an install set. | Preserve `whisper-small` and `whisper-base` with no install set. | `225b58b7` |
| F-7 | Unknown | Scripts/build | Changes to `LICENSE`, `LICENSING.md`, `LICENSES`, or `docs/releases` allowed a re-sign without rebuilding the installer. | Those paths were missing from `BUILD_INPUTS`. | Add license files and release notes to `BUILD_INPUTS`. | `0595d472` |
| F-8 | Unknown | Installer | Setup started the new agent before writing `selection.json`, racing startup model selection. | `selection.json` write ran after `start_agent`. | Write `selection.json` before starting the new agent. | `fa1a630d` |
| F-9 | Unknown | Tests/conformance | Black-box conformance coverage was missing for presence guard, confirm-presence, OS Integrity lock refusal, settings-guard restore/tamper, MCP `tools/list_changed`, and search cursors. | No end-to-end black-box tests existed for those contracts. | Add black-box conformance tests covering all of those flows. | `55b29ef6`, `3cce7235` |

## False alarms and rejected findings

IDs `D-3`, `E-3`, and `E-12` do not appear in the fix commits or O10 as-built notes; no source states whether they were false alarms, duplicates, or dropped.

## Left open or moved

- **Non-ASCII user profile check (`D-6`)**: noted in O10 as needing a sandbox check with a non-ASCII account on a CP1252/CP1258 code page, and listed under "Needs testing" in [v0.5.0-beta-release-notes.md](../releases/v0.5.0-beta-release-notes.md).
- **Hybrid-graphics laptops and capture/replay hardware paths**: listed under "Needs testing" in [v0.5.0-beta-release-notes.md](../releases/v0.5.0-beta-release-notes.md) as unit-tested only.
- **Deferred items recorded after the post-sweep test run on a slow test PC (i5-7500)** in [v0.5.0-plan.md](../versions/plan/v0.5.0-plan.md) section 6 (not findings of sweep 16 itself): Save hang (fixed in 0.6.0 `8e4580c6`), index backlog on slow PCs, benchmark and capture workers overlapping, Whisper large CPU speech drops, garbled CPU OCR seen once, "Not running" for 10 s at first search (fixed in 0.6.0 `81dd3c76`), NSFW false positives on news video (model retrain), and right-to-left OCR ordering.

## Lessons

- Destroying the vault key during `purge all` must also remove HMAC-signed guard files (`C-1`), and lock/panic events must invalidate short-lived presence epochs (`C-3`), otherwise security state leaks across lifecycle boundaries.
- Release build scripts must reject placeholder catalog hashes and include license and release-note files as build inputs (`F-4`, `F-7`) so packaging cannot ship stale metadata.
- Translating error messages at the source requires matching protocol sentinel strings before localization (`E-7`).

## Sources

- [v0.5.0-plan.md](../versions/plan/v0.5.0-plan.md)
- [v0.5.0-beta-release-notes.md](../releases/v0.5.0-beta-release-notes.md)
- O10 as-built notes in git commits `ae5d1ad5` and `81c36ae9`
- Git commits on `v046` / `main`: `403393c5`, `077c80a9`, `5924ce5b`, `3ea020af`, `02ed7dde`, `3a092b86`, `42e97fe5`, `81345e4e`, `0495cf45`, `312d4ff7`, `31c23af6`, `0f9c7aef`, `13ed5f9f`, `b0fe358c`, `67c64a60`, `72e35b18`, `df0591ff`, `12a18393`, `463661fb`, `c4e84bf3`, `7d2be830`, `f78fe20d`, `8dbf9cf4`, `7c30189e`, `2c6aea8f`, `4159db4d`, `d2ae84e8`, `194adca8`, `a7d00957`, `5ac69268`, `9f91db4f`, `a1aa9e75`, `ae1869a4`, `df0a35af`, `f4158a49`, `ea0a92b8`, `2ca1b170`, `c4a5f41c`, `95615b3d`, `70419c20`, `f177b1b1`, `a3307e67`, `58cb4836`, `e37291d8`, `bd3708e5`, `0595d472`, `85cad1b8`, `fddbb271`, `225b58b7`, `fa1a630d`, `55b29ef6`, `3cce7235`, `8cf89e00`.
