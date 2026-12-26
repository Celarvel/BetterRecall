# Bug sweep 17

Bug sweep 17 ran on 2026-12-12 against BetterRecall 0.5.3-beta (branch `v053`, from `v052`) as a read-only code sweep in six slices (agent capture/audio, agent host/worker/scheduling, worker, core, UI, and contracts/installer/MCP/OS Integrity) that checked past fixes for regressions and searched for new bugs, with every finding verified against the code before fixing.

## Result

[v0.5.3-plan.md](../versions/plan/v0.5.3-plan.md) summarizes sweep 17 as 2 regressions and 25 new findings, while its tables list 30 distinct finding IDs across 29 rows (`S17-1-04` and `S17-4-03` are paired in one row): 2 regressions, 9 privacy IDs, 2 crashes, 6 worker, 6 agent, and 5 MCP/UI. Individual severities were not assigned. All findings were fixed in one commit (`bcd1132b`) and shipped in 0.5.3-beta (released).

## Findings

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| S17-3-01 | Unknown (regression) | Worker | Lite unbenched OCR and NSFW ran on the iGPU instead of CPU first when no device fit the 8/12 GB budget. | Commit `07e1cc8` ordered unbenched devices only by whether they fit the budget, leaving iGPU first when none fit (undoing `dc166248`, `4578e5b9`, `4899ebf6`). | Keep plan order for devices that fit and rank devices that do not fit smallest estimate first (`balance::unmeasured_rank`). | `bcd1132b` |
| S17-5-01 | Unknown (regression) | UI | On a cold bare launch, the search window did not hide on focus loss, did not hide or reset chat on Lock/Panic, and did not load history properly. | Cold launch showed the window directly without `prepare_for_show`, leaving `is_shown` false (undoing earlier hide/lock fixes). | Route cold bare launch through `LauncherView::show_launcher` like a hotkey show. | `bcd1132b` |
| S17-1-01 | Unknown | Agent/audio | A denied app playing sound behind an allowed foreground window was audible in saved replay clips. | Sweep 15 `B-7` (`denied_spans`) wired background session denial to system transcripts only; replay mute checked the foreground gate only. | Share one host-owned `SessionMeter` between system transcripts and replay audio, muting replay while a denied session is audible (`CaptureService::replay_mute_now`). | `bcd1132b` |
| S17-1-02 | Unknown | Agent/audio | Background audio from apps denied by folder (`privacy.denyPathPrefixes`) was still transcribed. | Audio session meter checked `denyProcesses` only. | Check `GuardrailPolicy::is_denied_exe` (both process list and path prefixes) in the meter. | `bcd1132b` |
| S17-1-03 | Unknown | Agent/audio | A reused Windows process ID inherited an earlier exited allowed app's cached path in the audio meter. | Meter cached process labels keyed by bare PID. | Key cached labels by PID plus process creation time. | `bcd1132b` |
| S17-1-04 | Unknown | Agent/logging | Password-probe warning lines in the agent log named the foreground application. | `process_name()` was formatted into the warning log line. | Remove the foreground app name from the warning log line. | `bcd1132b` |
| S17-1-05 | Unknown | Agent/capture | The encode governor counted flushed frames as 0 ms encodes, skewing budget estimates. | Flushed frames called `finish(0.0)`. | Count only frames that were actually encoded (`encode_and_store` returns `Option`). | `bcd1132b` |
| S17-2-01 | Unknown | Agent/worker | A worker crash blamed requests queued behind an exclusive op (such as `bench` or `benchThreads`) that the worker never read, advancing their 3-crash poison counter. | `serving_ids` scanned past exclusive ops. | Stop crash blame at the first exclusive op in the queue. | `bcd1132b` |
| S17-2-02 | Unknown | Agent/worker | A drain race sent a request to a dying worker. | `check_idle` took a pending restart while a drain was still running. | Make `check_idle` wait while draining. | `bcd1132b` |
| S17-2-03 | Unknown | Agent/GPU | Games running as administrator or under kernel anti-cheat never triggered GPU yield. | Access-denied module probe removed the app from `known`. | Keep the app recorded with no detected runtime so the fullscreen-game rule applies, and retry the probe after 60 s. | `bcd1132b` |
| S17-2-04 | Unknown | Agent/worker | After an idle exit or crash, the next worker started immediately without the retire wait. | `on_closed` did not retire the closed worker's PID. | Retire the closed worker's PID before starting a replacement. | `bcd1132b` |
| S17-2-05 | Unknown | Agent/integrity | OS Integrity ignore list stayed modified in memory when saving to disk failed. | No rollback on save failure. | Restore the previous ignore list in memory when saving fails. | `bcd1132b` |
| S17-3-02 | Unknown | Worker/bench | A device failure during one benchmark kind marked that device failed for the rest of the benchmark and the final embedder reload. | Bench mutated shared `failed_devices` and `run_failures`. | Isolate each kind's benchmark so `failed_devices` and `run_failures` remain unchanged (`bench_isolated`). | `bcd1132b` |
| S17-3-03 | Unknown | Worker/memory | With `inference.residencyEnabled`, eviction could pick an actively checked-out model and free no memory. | Eviction did not skip checked-out slots. | Skip checked-out slots during eviction (`Residency::make_room_except`). | `bcd1132b` |
| S17-3-04 | Unknown | Worker/NSFW | NSFW checks at `fast` or `strongest` (default) ran image embedding while holding the worker state lock without a device turn, blocking OCR and audio lanes. | NSFW path ran embedding inline under the worker lock. | Check out the embedder, drop the lock, and take a `DeviceGate` turn like `embed_image`. | `bcd1132b` |
| S17-3-05 | Unknown | Worker/bench | A cancelled benchmark left partial rows written to `balance.json`. | Rows were written to `balance.json` mid-benchmark. | Hold rows in memory during the benchmark and save on commit (`BalanceStore::defer_writes` / `end_deferred`). | `bcd1132b` |
| S17-3-06 | Unknown | Worker | When the oldest request finished, keepalive messages went out in a burst. | Next keepalive deadline could be computed in the past. | Clamp the next keepalive beat to no earlier than now. | `bcd1132b` |
| S17-3-07 | Unknown | Worker/memory | The Lite edition memory balancer omitted the NSFW filter's memory usage. | NSFW memory demand was skipped on Lite. | Count NSFW filter memory demand on Lite too. | `bcd1132b` |
| S17-4-01 | Unknown | Core/security | Unlock and confirm-presence stamps stayed valid up to 60 s after a UI relock while the pipe window stayed open. | Status transitioning to locked did not bump the pipe lock epoch. | Bump the pipe lock epoch whenever status becomes locked. | `bcd1132b` |
| S17-4-02 | Unknown | Core/CLI | `purge all password` followed by a non-ASCII whitespace character panicked. | Separator slice assumed a 1-byte ASCII space. | Skip the separator by its actual UTF-8 byte length. | `bcd1132b` |
| S17-4-03 | Unknown | Core/logging | Agent log printed the full path of a moved pipe client. | Full client path was included in the log line. | Remove the client path from the log line. | `bcd1132b` |
| S17-4-04 | Unknown | Core/store | Vector index memory was freed without zeroing on clear, purge all, or close. | `Segment` did not zero its buffers on drop. | Zero `Segment` bits and timestamps on drop. | `bcd1132b` |
| S17-5-02 | Unknown | UI | After an agent restart, a search could switch the exit watch to the old dead PID and close the UI. | Exit watch attached to a stale PID instead of the answering connection. | Watch the PID of the connection that answered. | `bcd1132b` |
| S17-5-03 | Unknown | UI | Exit watch raced its own handle close and treated "no handle yet" as a dead agent. | State lock was not held across the 0 ms handle wait and missing handles reported dead. | Hold the state lock over the 0 ms wait and treat a PID without a handle as alive. | `bcd1132b` |
| S17-5-04 | Unknown | UI | Clicking Benchmark Undo left the Benchmark and Settings pages showing old values. | Settings were not refreshed after undo. | Refresh settings after Benchmark Undo. | `bcd1132b` |
| S17-5-05 | Unknown | UI/privacy | A large purge reloaded Timeline data into RAM even while another page was open. | Purge handler triggered a Timeline reload unconditionally. | Reload Timeline only when Timeline is the active page. | `bcd1132b` |
| S17-5-06 | Unknown | UI/i18n | Password validation errors appeared beside the wrong field on non-English UIs. | Error placement matched English strings only. | Match error fields against translated catalog text as well. | `bcd1132b` |
| S17-6-01 | Unknown | OS Integrity | OS Integrity panicked on non-ASCII user or program paths in services, scheduled tasks, and Winlogon entries. | Prefix stripping sliced strings by byte offset. | Strip prefixes using `str::get`. | `bcd1132b` |
| S17-6-02 | Unknown | Contracts/logging | Crash-line redaction leaked words between escaped quotes (`\"`) inside Debug-formatted text. | Redactor ended a quoted span at the first `"` without handling backslash escapes. | Honour backslash escapes inside quoted spans in `redact()`. | `bcd1132b` |
| S17-6-03 | Unknown | MCP | Relay self-check bypassed `integrity.log` and Developer Mode. | Self-check did not go through `enforce_outcome_in`. | Route `br_mcp::verify_relay_copy` through `enforce_outcome_in`. | `bcd1132b` |

Note: `S17-1-04` and `S17-4-03` appear together in one row in [v0.5.3-plan.md](../versions/plan/v0.5.3-plan.md) and are listed individually above for 30 finding rows total.

## False alarms and rejected findings

None recorded in [v0.5.3-plan.md](../versions/plan/v0.5.3-plan.md) or commit `bcd1132b`.

## Left open or moved

All sweep 17 findings were fixed in `bcd1132b` for 0.5.3-beta. Post-sweep soak testing on a slow test PC (i5-7500) found separate backlog and memory issues (`O53-01`, `O53-02`, fixed in `b2607734`, `fea80a7d`, and `29ea0a09`).

## Lessons

- Checking past fixes from the architecture history against recent changes caught two real regressions (`S17-3-01`, `S17-5-01`) introduced by later refactors.
- Byte-index string slicing on Windows paths and user input repeatedly caused panics on non-ASCII profiles and whitespace (`S17-4-02`, `S17-6-01`), matching the earlier 0.5.1 `app_name` crash class.
- Sharing one policy/meter component across both transcripts and replay (`S17-1-01`) prevents privacy rules from drifting between capture outputs.

## Sources

- [v0.5.3-plan.md](../versions/plan/v0.5.3-plan.md) (section 1)
- [v0.5.3-beta-release-notes.md](../releases/v0.5.3-beta-release-notes.md)
- Git commit on `v053` / `main`: `bcd1132b`.
