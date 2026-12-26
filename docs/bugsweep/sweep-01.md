# Bug sweep 1

Bug sweep 1 ran on 2026-11-12 and 2026-11-13 against the pre-0.2.1-dev C# codebase, searching across the agent, core, worker, UI, and tests for privacy, data-loss, isolation, reliability, and hardening faults; no standalone sweep report exists, so this page is reconstructed from the commits.

## Result

The commits land one standalone key-loss fix and four grouped fix batches (A through D), merged in `248ad1c8` before the bump to 0.2.1-dev (`d63fcb6f`). The sources do not record finding IDs or a full severity breakdown. Batch A groups privacy and data-loss fixes, batch B groups test and dev-build isolation fixes, batch C groups reliability fixes, and batch D is labeled medium and low. In total, 33 distinct fixes are recorded across those commits.

## Findings

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| - | Unknown | Core / crypto | The installed agent got stuck "waiting for passphrase" and its store became unreadable after tests ran. | `KeyVault` used one shared TPM key name for every data folder, and `DestroyKey` deleted it regardless of the folder's own key file; Core tests purging temp folders deleted the real install's TPM key, and a store-open failure fell back to the passphrase state. | Derive the TPM key name per data folder, keep the wrapping name in key files, report `keylost` instead of waiting for a passphrase, and run Core test homes on DPAPI. | `29a8ddf0` |
| - | Unknown | Core / storage | `purge all` failed when the store had never opened (such as after key loss). | Purge all required an open store handle. | Delete store files directly by path even when the store is not open. | `29a8ddf0` |
| - | Unknown | Core / crypto | Purge could delete a TPM key that did not belong to the folder, and older key files used the shared legacy TPM name. | Key destruction was not restricted to the folder's own TPM key. | Delete only the folder's own TPM key on purge and re-wrap legacy-named keys under the per-folder name. | `1617602a` |
| - | Unknown | Core / crypto | Switching an existing TPM- or DPAPI-wrapped key to passphrase protection did not take effect. | Passphrase wrapping was not applied on unlock for an already wrapped key. | Apply passphrase protection to an existing TPM or DPAPI key on unlock. | `1617602a` |
| - | Unknown | Agent / core | In-flight keyframes, OCR results, and transcripts finished after `purge last N` and landed inside the purged window; panic left queued keyframes in flight. | Encodes and samples had no purge fence, and panic did not flush the keyframe queue. | Fence the store on `purge last N` so in-flight keyframes, OCR, and transcripts stamped inside the purged window are refused (`PurgedWindowException`), and flush queued frames on panic. | `1617602a` |
| - | Unknown | Agent / replay | Replay frames were left unmasked when the guardrail thread stalled. | Replay kept painting masks from an old guardrail snapshot. | Mask the whole replay canvas when no fresh guardrail snapshot is available. | `1617602a` |
| - | Unknown | Worker / agent | A missing NER model caused every OCR request to fail, dropping all screen text and pattern redaction. | The worker errored the entire `ocr` request when the NER model was absent. | Return OCR lines with `entitiesMissing` when NER is missing so OCR and pattern redaction continue, and have the agent warn. | `1617602a` |
| - | Unknown | Agent / privacy | Private browser windows on background monitors were captured. | The Chromium private-badge check inspected only the foreground window. | Check every titled Chromium window across all monitors and cache failed probes for 5 seconds. | `1617602a` |
| - | Unknown | Core / AI chat | Chat turns kept running and saved output after panic, lock, or turning cloud AI off. | Chat turns received no stop signal from lock, panic, or settings changes. | Stop all chat turns (`StopAll`) on panic, lock, and AI off, and save nothing after. | `1617602a` |
| - | Unknown | Core / AI chat | A stored cloud API key could be sent to a changed endpoint, and chat approvals and transcripts were not tied to the endpoint. | Keys, approvals, and saved transcripts were not bound to the configured endpoint. | Bind the API key (`BRA2` format), chat approvals, and saved transcripts to the endpoint. | `1617602a` |
| - | Unknown | Core / storage | Retention and app, site, or ID purges left saved chats and search history quoting deleted captures. | Purge and retention cleaned only capture tables. | Delete citing saved chats on app, site, and ID purges, and extend retention to cover chats and search history. | `1617602a` |
| - | Unknown | Tests / worker | Real-model worker tests overwrote the installed app's `settings.json` and deleted `<parent>\e2e-exe`. | Worker tests did not refuse the installed data folder. | Refuse the installed data folder in real-model worker tests and run them inside isolated `TestEnv` folders. | `c22f4532` |
| - | Unknown | Agent / isolation | Dev and test agents overwrote the installed app's autostart registry entry and CLI/MCP trust path. | Every agent instance registered autostart and trust paths unconditionally. | Register autostart and the CLI/MCP trust path only from the installed agent running on the default data folder. | `c22f4532` |
| - | Unknown | Agent / isolation | A dev or test agent could claim the installed agent's single-instance mutex or send it a quit signal. | Mutex and quit event names were fixed across all data homes. | Scope the single-instance mutex and quit event per data folder while keeping plain names on the default installed folder for launcher hand-off. | `c22f4532` |
| - | Unknown | Build / scripts | Starting a dev build risked running against the real data folder with autostart enabled. | `dev_build` did not emit an isolated start command. | Make `dev_build` print a start command with its own `BETTERRECALL_HOME` and `--no-autostart`. | `c22f4532` |
| - | Unknown | Agent / worker | A re-queued embedding job lost its image, worker error replies retried forever, and a missing model looped without warning. | One exception type treated all worker errors as retryable, and re-queueing dropped the image payload. | Keep a re-queued job's image, settle jobs rejected with `WorkerReplyException`, and defer `Model not installed` for 10 minutes with a warning. | `9f158b63` |
| - | Unknown | Agent / worker | A slow first NPU compile hung or looped worker startup without backoff or cleanup. | Worker start had a short hello wait and did not count timeouts as failures or kill the timed-out process. | Cap hello at 10 minutes, count a start timeout as a failure with backoff, and kill the started worker process on timeout. | `9f158b63` |
| - | Unknown | Agent / worker | Cancelling a worker frame mid-transfer desynchronized the pipe stream. | The connection stayed open after a partial frame cancellation. | Close the worker connection when a frame is cancelled part-way. | `9f158b63` |
| - | Unknown | Worker | The worker exited for idle while a request was already waiting in the pipe. | Idle exit did not check for pending pipe input. | Skip the idle exit when a request is already in the pipe. | `9f158b63` |
| - | Unknown | Core / crypto | Any store-open failure triggered `keylost`, and a damaged key file stopped the agent. | Store-open errors were not separated from key loss. | Report `keylost` only for a lost TPM key, DPAPI failure, or damaged key file (without stopping the agent); retry other store-open failures every 30 seconds as `storeerror`. | `9f158b63` |
| - | Unknown | Agent / capture | Removing or resetting a GPU left capture dead until restart. | Removed D3D11 devices were kept in use. | Drop and recreate removed or reset D3D11 devices. | `9f158b63` |
| - | Unknown | Agent / audio | Unplugging a microphone left microphone capture dead until restart. | The lost microphone device was not reopened. | Reopen a lost microphone on the default device (every 10 seconds). | `9f158b63` |
| - | Medium/Low | Core / security | Security, AI, and IPC settings could be changed while the read gate was closed (including re-wrapping a passphrase key without the passphrase), and setting a first password while locked raced the Hello check. | Locked-state guards were missing on those settings groups and the first-password path. | Refuse `settings set` for `security`, `ai`, and `ipc` groups while locked, and wait for the Hello check before setting a first password while locked. | `d2ac6609` |
| - | Medium/Low | Core / IPC | Public `purge` did not check the read gate, and reconnecting reset the search rate limit. | Public purge lacked a gate check and rate limiting was scoped per connection. | Require the read gate for public `purge` and track the search rate limit per pipe instead of per connection. | `d2ac6609` |
| - | Medium/Low | Core / IPC | Long chat questions and large settings arrays exceeded the UI pipe request limit. | The UI pipe used a small request cap. | Raise the UI pipe request cap to 64 KiB. | `d2ac6609` |
| - | Medium/Low | Core / IPC | `ipc.pipeName` could collide with the internal UI, MCP, or worker pipes. | Reserved pipe names were not rejected in validation. | Reject the UI, MCP, and worker pipe names for `ipc.pipeName`. | `d2ac6609` |
| - | Medium/Low | Core / storage | `purge last N` purged relative to the preview time instead of the confirm time. | The window end was captured during preview rather than at confirmation. | Recompute the `purge last N` window at confirm time. | `d2ac6609` |
| - | Medium/Low | UI | Danger zone date ranges were off by 1 hour across daylight saving time boundaries. | Range math used today's UTC offset instead of the chosen date's offset. | Use the UTC offset of the chosen moment (`LocalTime.At`). | `d2ac6609` |
| - | Medium/Low | UI | One invalid key already stored on disk blocked saving unrelated settings in the UI. | Settings save rejected any invalid key present in the loaded settings. | Block save only on newly invalid keys and ignore keys the agent already accepted. | `d2ac6609` |
| - | Medium/Low | Agent / replay | Replay samples stayed in memory across lock, and a carry-in sample could stay valid indefinitely. | Lock did not clear replay samples and carry-in samples had no expiry. | Clear replay samples on lock and expire a stale carry-in sample after 60 seconds. | `d2ac6609` |
| - | Medium/Low | Agent / capture | Reconnecting over Remote Desktop left capture stuck in the session-lock pause. | RDP reconnect did not clear the lock pause. | Clear the lock pause on RDP reconnect. | `d2ac6609` |
| - | Medium/Low | Worker | A half-loaded embedder leaked before a re-benchmark. | Partial load state was not disposed before re-benchmarking. | Dispose a half-loaded embedder before the re-bench. | `d2ac6609` |
| - | Medium/Low | Agent / capture | Keyframe encoding could exceed the CPU budget when using JPEG XL or encoding replay samples. | `libjxl` used all CPU cores and replay sample encodes were not charged to `EncodeGovernor`. | Encode JPEG XL keyframes on one thread and charge replay sample encodes against the keyframe CPU budget. | `d2ac6609` |

Notes on related pre-sweep cleanup: commit `5816252a` (2026-11-12) also fixed worker end-to-end test folders filling the scratch drive (~500 MB copied per run without deletion).

## Left open or moved

- A regression introduced by the batch C GPU-loss fix (`9f158b63`) caused an agent crash on GPU loss with two monitors on one GPU; fixed in bug sweep 2 (`590519d8`, finding A1).
- One batch C guard (treating an unreadable `datakey.bin` due to a sharing violation or antivirus scan as retryable `storeerror` instead of `keylost`, tracked as C5) was later lost during the 0.3.0-dev Rust port and restored in bug sweep 6 (`7ca50f3d`).
- Additional gaps in purge reach, lock-state UI hiding, FTS5 secure-delete, and process isolation were found and fixed in bug sweep 2.

## Lessons

- Tests and development builds must never share key names, mutexes, autostart entries, or data folders with a real install on the same machine.
- Privacy features such as guardrails and private-window detection must fail closed across all monitors, and destructive actions like purge must fence in-flight asynchronous work rather than only deleting committed rows.

## Sources

- Git commits: `29a8ddf0`, `1617602a`, `c22f4532`, `9f158b63`, `d2ac6609`, merge `248ad1c8`, version bump `d63fcb6f`, and pre-sweep test fix `5816252a`.
- Internal architecture notes (past problems timeline and component logs for 2026-11-12 and 2026-11-13).
