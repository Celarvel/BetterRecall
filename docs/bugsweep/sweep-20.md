# Bug sweep 20

A limited read-only code sweep on 2026-12-21 against BetterRecall 0.7.0-beta before its release (branch `v070` at `7d3f616`, covering the 124 files and +26.9k lines changed since 0.6.1-beta). Four Claude sweepers read the Recall Gate runtime (`A`), core IPC/MCP (`B`), UI (`C`), and installer/notifications/capture (`D`).

## Result

Four read-only sweepers found 24 bugs across the 0.7.0 changes (no tester run; all confirmed by reading except `D3`, rated plausible): 1 high (`B1`), 8 medium, and 15 medium-low/low. All 24 were fixed on branch `v070` (finished, frozen, in hand checks, not released as of 2026-12-26), followed by two post-sweep hardening fixes in `ac862a21` and 9-locale translations in `918c6216`.

| Severity (0.7.0 limited) | Count |
|---|---|
| High | 1 |
| Medium | 8 |
| Medium-low / low | 15 |

## Findings

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| B1 | High | Core/upgrade | Upgrading from 0.6.x with saved Recall Gate rules turned Recall Gate (and internet HTTP) off at first unlock and raised a false "privacy restored" notice. | 0.7.0 migrations turned on `gate.enabled` and `integrations.http`, but the 0.6.1 `settings-guard.json` lacked both keys, so reconcile compared them against off defaults and reverted them. | Reconcile treats `gate.enabled` and `integrations.http` as migrated baseline keys rather than tampering when upgrading from older guard files. | `ac4e868c` |
| A1 | Medium | Agent/Recall Gate | Outside data saved in `state.x` passed the path and host taint guard after an engine or agent restart. | `tainted_vars` was stored only in RAM while `vars` persisted in the store. | Persist taint alongside saved vars in envelope `{__br_gate_vars:1, vars, tainted}` (still loading old plain maps); untainted `set` clears taint. | `af943ab7` |
| A2 | Medium | Agent/Recall Gate | A named-pipe server that accepted without reading blocked one of the 2 gate action workers forever; two hangs stalled all Recall Gate actions, and a stuck screenshot outlived lock unzeroized. | `open_pipe` used synchronous I/O (`write_all`) without overlapped timeouts or cancel. | Use overlapped pipe I/O (`write_all_overlapped`, `read_overlapped`, `CancelIoEx`) bounded by step deadline, cancel, shutdown, and lock. | `af943ab7` |
| A3 | Medium | Agent/Recall Gate | Outside and MCP `gate run` started disabled rules, and held copies fired later with stale payloads once re-enabled. | `handle_manual_run` did not check `def.enabled`. | Refuse outside and MCP runs of disabled rules. | `af943ab7` |
| A4 | Medium | Agent/Recall Gate | A screenshot could still be sent to an internet host if HTTP integration was turned off or the host removed from `gate.allowHosts` while the 60 s confirm dialog was open. | Image sends copied `live_cfg` before confirmation and were not tracked in `remote_http`. | Re-check live `IntegrationSwitches` and `gate.allowHosts` before and after confirm (`http_shot_allowed`) and cancel pending image HTTP sends via `drop_remote_http`. | `af943ab7` |
| B2 | Medium | Core/localhost API | `GET /gate/subscribe` (SSE) always returned `501 Not available over HTTP.` while auditing the call as `ok`. | `gate subscribe` returned a pipe-style `Subscription::Gate` with `stream: None`. | Convert Gate subscriptions into an HTTP SSE `StreamProducer` (`gate_subscribe_stream`). | `ac4e868c` |
| B3 | Medium | Core/localhost API | Localhost API served `/search` and `/status` while `ipc.enabled` was off and without `gate.outsideClients` pinning, and `/status` and refusals were not audited. | Local API created `PipeKind::Public` sessions without checking `ipc.enabled` and skipped audit on `/status`. | Enforce lock and access rules on localhost API endpoints and audit `/status` and throttled refusals (`audit_http_throttled`). | `ac4e868c` |
| C1 | Medium | UI/Recall Gate | The rule-save Review dialog displayed raw details for 0.7.0 `screenshot`, `reply`, `outside`, and `mcp` lines without explaining what they do, and left `outside`/`mcp` untranslated. | `review_lines` had no match arms for the four new kinds. | Add translated review descriptions for `screenshot`, `reply`, `outside`, and `mcp` across all 9 locales. | `ad79b662`, `918c6216` |
| D1 | Medium | Agent/capture | Recall Gate monitor screenshots skipped the exclude check for untitled windows (leaking excluded overlays), and failed whenever any BetterRecall window was visible on that monitor. | `capture_monitor` skipped empty-title windows and `refusal()` rejected own windows instead of masking/skipping them. | Check all visible windows regardless of title and handle BetterRecall's own windows safely. | `71bd2649` |
| A5 | Low | Agent/Recall Gate | A cancelled outside run with a `reply` step left the caller blocked for 90 s and emitted no end event to subscribers. | `cancel_run_inner` skipped `replies.finish` and `public_event`. | Finish the reply slot and emit a cancelled end event on cancellation. | `af943ab7` |
| A6 | Low | Agent/Recall Gate | `ReplyBox` leaked one entry for every outside run whose rule had no `reply` step. | Every outside run registered a `ReplyBox` slot even when nothing waited on it. | Register a reply slot only for rules that actually have a `reply` step. | `af943ab7` |
| A7 | Low | Agent/Recall Gate | Saving rules silently dropped all queued triggers (held outside runs and `on_busy = "queue"` calls, hanging callers until timeout). | `handle_load` rebuilt `RuleRuntime` with empty queues. | Preserve queued triggers for unchanged rules across rule saves. | `af943ab7` |
| A8 | Low | Agent/Recall Gate | Reply image base64 bytes copied into outgoing JSON were freed without zeroizing. | `json!` copied `data` by reference before `zeroize(&mut data)`. | Zeroize the serialized reply buffer as well as the base64 string. | `af943ab7` |
| B4 | Medium-low | Core/Recall Gate | Blocking or unpinning an outside caller did not close its already-open `gate subscribe` stream. | Subscribe loop checked only `gate.enabled` and `gate.allowOutsideTrigger`, not caller block/pin changes. | Close open `gate subscribe` streams when the caller is blocked or unpinned. | `ac4e868c` |
| B5 | Medium-low | Core/localhost API | Any web page could trigger a global 60 s `429` lockout on the localhost API for all valid callers by sending 10 cross-origin fetches. | Global lockout ran before token verification and counted `Origin`/`Host` refusals. | Count only bad tokens toward lockout after token check, and audit `Origin`/`Host` refusals separately with throttling. | `ac4e868c` |
| B6 | Low | Core/MCP | `gate_diff` allocated an `(n+1)*(m+1)` LCS table before the approval prompt, reaching ~3.6 GB on a 60 KB comment-only rule. | Full 2D LCS table with no line or cell cap. | Trim common prefix/suffix, flatten table, cap at `GATE_DIFF_MAX_LINES` (4,000/side) and `GATE_DIFF_MAX_CELLS` (1M) (`ac4e868c`), and refuse writes over cap instead of blind approval (`ac862a21`). | `ac4e868c`, `ac862a21` |
| B7 | Low | Core/Recall Gate | Panic did not clear outside-caller "Allow once" grants or pending caller prompts. | `GateCallers::clear` had no callers on panic or lock. | Call `GateCallers::clear` on `panic` verb, agent panic hook, and pipe lock. | `ac4e868c` |
| B8 | Low | Agent/Recall Gate | Inline-code script-host callers (`python -c`, `powershell -Command`) could never be pinned and gave no explanation why. | `describe_caller` tried to hash a script file path on disk (which fails safe for inline code). | Keep inline-code callers Allow-once only, and explain in the toast and UI banner that they run code typed on the command line. | `ac4e868c`, `918c6216` |
| C2 | Low | UI/Recall Gate | New screenshot, pipe, and write step templates inserted empty `""` keys that prevented switching modes in Properties; new webhook template omitted required `secret`. | `StepNode::default_for` inserted empty strings and `commit_field` returned early when blank equaled `""`. | Fix default step templates and clear empty keys properly in Properties. | `ad79b662` |
| C3 | Low | UI | Pressing or holding Enter confirmed destructive content dialogs. | `handle_keys` fired primary action on Enter and Fluent controls acted on held key repeats. | Make Enter act as Close (never primary) on danger dialogs, and ignore `is_held` key repeats in dialogs and Fluent controls. | `ad79b662` |
| D2 | Medium-low | Agent/Recall Gate | Webhook and Home Assistant failure banners remained visible after Recall Gate stopped or the failing rule was deleted. | Failure alerts cleared only when integration switches turned off. | Clear alerts on gate stop/off (`clear_all_alerts`) and after rule load/save (`clear_unused_integration_alerts`). | `af943ab7` |
| D3 | Low (plausible) | Worker/agent | Worker fallback list could be overwritten by an older lane's reply, or lost if a reply exceeded size limits. | `fallbacks_sent` swapped before acquiring the write lock, and agent accepted any differing generation. | Attach fallbacks under the write lock (`attach_fallbacks`), mark sent only after write (`mark_fallbacks_sent`), and enforce monotonic generation on the agent. | `71bd2649` |
| D4 | Low | Agent/notify | Screen-capture fallback balloon (`capture-wgc`) reappeared after every pause of 30 minutes or more. | `check_fallbacks` cleared `capture-wgc` during pause, and re-notify counted from first notice. | Leave `capture-wgc` intact while paused (clear only when capture is off) and count the 30-minute re-notify window after clearing. | `71bd2649` |
| D5 | Low | Agent/notify | "Quiet during full screen" also held notifications during Do Not Disturb/Focus while the summary said "while you were in full screen". | `is_balloon_quiet_state` included `QuietTime`. | Restrict to Busy, FullscreenD3D, and Presentation states, and update summary wording to "full screen or presentation mode". | `71bd2649`, `de08b4b2` |

Note: Two post-sweep 19 security follow-ups landed in `ac862a21` on 2026-12-21: refusing `gate_set`, `gate_delete`, and Rule Assist writes when `gate_diff` exceeds its cap (instead of showing "Too many changes to show." and allowing blind approval), and always refusing shell programs (`cmd.exe` and other shells) with tainted outside args or stdin even when `protectSystem` is off.

## False alarms and rejected findings

- Sweeper A settled and did not report five candidates: `A?1` (held outside run loses reply caller by design), `A?2` (cosmetic `DropHeld` log), `A?4` (HTTP screenshot body already zeroized), and `A?5` (Home Assistant events not tainted per spec at the time; later revisited in sweep 21 `G12`). `A?3` became `A6`.

## Left open or moved

- All 24 findings are fixed on unreleased branch `v070` (frozen, in hand checks). Follow-up sweep 21 found that the `A7` fix still dropped waiting debounced triggers across rule saves (fixed as sweep 21 `A5` in `4e25c602`).

## Lessons

- Adding new guarded privacy keys (`B1`) must be coordinated with upgrade migrations so older valid `settings-guard.json` files do not silently revert migrated user settings.
- Synchronous Windows named-pipe I/O in a fixed-size worker pool (`A2`) lets a single unresponsive external server deadlock every unrelated rule; external I/O must be overlapped and cancellable.

## Sources

- [CHANGELOG-0.7.0-beta.md](../releases/CHANGELOG-0.7.0-beta.md)
- Raw sweep 19 files (`19-triage.md`, `19-tested.md`, `19-report.md`, `19-a.md` to `19-d.md`)
- Git commits on `v070`: `af943ab7`, `ac4e868c`, `ad79b662`, `71bd2649`, `918c6216`, `ac862a21`, `de08b4b2`.
