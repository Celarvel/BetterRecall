# Recall Gate: technical design (0.6.0)

Reviewed 2026-12-17 22:00; decisions in section 10. Plan: `docs\versions\plan\v0.6.0-plan.md` section 2.4.

## 1. Where it runs

- Inside the agent (`br-agent`), new host module `host\gate\`. The agent is the only process holding the data key and the store, so rules never need a key outside it, and the HMAC key for the rules file comes from the same `KeyVault` as `keys\settings-guard.json`.
- One scheduler thread `BetterRecall.RecallGate` plus a small action pool `BetterRecall.GateAction` (2 threads for programs, PowerShell, HTTP, pipes and screenshots, 1 for the short steps `ipc`, `notify`, `write` and `append`). Scheduler work is CPU-light (match events, evaluate guards, advance runs). Anything that blocks (IPC verbs like `search`, spawning PowerShell, HTTP, file writes) runs on the pool with a timeout, counted from when a pool thread takes the step, and posts its result back to the scheduler channel.
- No thread per rule or per run. `sleep`, `wait_for`, debounce and cron are entries in one timer heap (`BinaryHeap<(due_ms, run_id, step)>`) or one waiter map (message name -> run ids). Parked runs cost a small struct.
- Eco QoS like the other agent background threads; the scheduler wakes only on events, timers or results.

## 2. Event sources (triggers)

All come from things the agent already produces. No new hooks.

| Trigger | Source today |
|---|---|
| new capture (app, title, text match) | the capture event bus that feeds `subscribe captures` (`CaptureEvent {id,ts,kind,app}`); title and redacted text read with `get` only when a rule's match needs them |
| app switch | foreground WinEvent hook in `message_window.rs` |
| idle / active | presence tracker (`AUTO_IDLE_THRESHOLD_MS`-style idle) |
| lock / unlock, pause / resume | `AgentState` gate and pause state changes (same as status `subscribe`) |
| battery / power | `laptop_power.rs` |
| BetterRecall start | after store open and rules load |
| schedule | gate timer heap: `every = "30s"`, `at = "08:00"`, `days = ["mon".."fri"]`, and 5-field cron (own small parser, no new crate) |
| message | gate bus (`emit` action) |
| manual | UI button (UI pipe verb `gate run <rule>`), hotkey (`RegisterHotKey`, same table as the existing hotkeys). CLI/public pipe: public verb `gate run <rule>`, only when setting `gate.allowOutsideTrigger` is on (default off) and the client passes `ipc.allowClients`; audited like other public verbs |

## 3. Rules file format (TOML)

One file, `%LOCALAPPDATA%\BetterRecall\gate\rules.toml`. Parsed with `toml_edit` (already in the workspace via `br-mcp-clients`) so GUI edits keep the user's comments and order.

```toml
version = 1

[limits]
actions_per_minute = 60        # global rate limit, all rules

[vars]
count = 0                      # shared state, persisted

[[rule]]
name = "chat-seen"
enabled = true
max_running = 1
on_busy = "drop"               # drop | queue | replace
cooldown = "10s"
[rule.trigger]
capture = { app = "Telegram.exe", text_contains = "invoice" }
[[rule.step]]
emit = "chat.seen"
payload = { app = "{{payload.app}}" }

[[rule]]
name = "notify-on-chat"
[rule.trigger]
message = "chat.seen"
debounce = "2s"
[[rule.step]]
if = "state.count < 5"
set = { count = "state.count + 1" }
[[rule.step]]
notify = { title = "Chat", text = "Seen in {{payload.app}}" }

[[rule]]
name = "backup-check"
[rule.trigger]
schedule = { at = "08:00", days = ["mon", "tue", "wed", "thu", "fri"] }
[[rule.step]]
powershell = { file = "C:\\Scripts\\backup.ps1", args = ["{{now}}"] }
timeout = "60s"
retry = { times = 3, backoff = "10s" }
on_error = [{ notify = { title = "Backup", text = "failed" } }]
```

Patterns map to keys:

| Pattern | Keys |
|---|---|
| Sequence + sleep | `[[rule.step]]` in order; `sleep = "10s"` |
| On trigger -> message / On message | `emit`, `trigger.message` |
| On time | `trigger.schedule` (`every`, `at`, `days`, `cron`) |
| Conditional / guard | `if` on a step; `trigger.when` on the trigger; time windows `between = ["09:00","18:00"]` |
| Retry / fallback / timeout | `timeout`, `retry`, `on_error` |
| Debounce / throttle / cooldown | `debounce`, `throttle`, `cooldown` on trigger or rule |
| State / variables / counters | `[vars]` (shared, persisted), `let` (run-local), `payload` (trigger data), step results `steps.<id>.result` |
| Wait-for / correlation | `wait_for = { message = "pong", where = "payload.id == run.id", timeout = "5s" }` |
| Chain / sub-flow / call | `call = "daily-summary"` (waits for it) |
| Cancel / stop / reset | `stop = "backup-flow"`, `reset = "counter-rule"`, trigger `cancel_on = { message = "cancel_job" }` |
| For each | `for_each = "steps.hits.result.results"`, `max = 100`, nested `do = [...]` |
| Parallel + join | `parallel = [[...],[...]]`, `join = "all" | "first"` |
| Concurrency limit | `max_running`, `on_busy` |
| Global rate limit | `[limits] actions_per_minute` |
| Enable / disable / dry run | `enabled`; Dry run button runs the rule with every action logged instead of done |

Expressions (`if`, `set`, `where`, `{{ }}` templates) use a small built-in evaluator: numbers, strings, booleans, `== != < <= > >=`, `and or not`, `+ - * /`, `contains`, `starts_with`, `ends_with`, `glob` (`*`/`?`), `len`. No regex (no regex crate in the agent today), no function calls, no loops. Each evaluation has a step budget so a bad expression can't spin.

Hard limits (checked at load): 200 rules, 100 steps per rule, for-each 100 items, nesting depth 4, 32 runs alive in total, timers at least 1 s apart, `wait_for` and `sleep` at most 24 h, payload strings 64 KB.

## 4. Actions

| Action | How | Gate |
|---|---|---|
| IPC verbs (`search`, `get`, `thumb`, `latest`, `timeline`, `pauses`, `pause`, `resume`, `lock`, `replay save`, `gpu`) | called in-process through `CommandProcessor` with an internal `ClientSession` (kind Public, client name `Recall Gate: <rule>`), no pipe | same `ipc.allow*` checks, rate limit and audit lines as an outside script; result JSON into `steps.<id>.result` |
| Windows notification | existing tray balloon (`message_window.rs` `notify`) | none |
| PowerShell | `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe -NoProfile -NonInteractive -File <script> <args...>` or `-Command <text>` with values only as `$args` | outbound only (below) |
| Run a program | `CreateProcessW` with exe path + argument list, no shell string | outbound only |
| Write / append file | only inside folders listed in a new setting `gate.writeFolders` (default `Documents\BetterRecall Gate`); path canonicalised, no reparse points | |
| Local endpoint | `ureq` (already in `br-core`), `localhost`/`127.0.0.1`/`::1` only unless the host is in `gate.allowHosts` | |
| emit / set / call / stop / reset | in the engine | |

Outbound only (user decision): processes start with `bInheritHandles = FALSE`, stdin/stdout/stderr on NUL, no pipe handle, no token, no environment variable naming the pipes, inside a Job object (kill on close, CPU and memory caps, killed at `timeout`). Their output is never read into the rule; only the exit code is (for `on_error`). A started program that opens the public pipe is an outside client like any other: it needs `ipc.allowClients`, and it can't trigger rules (no inbound trigger exists).

### 4.1 Threat model change in 0.7.0: output comes back

User decision 2026-12-20 (v0.7.0 plan section 17): rules may read output from other programs. This replaces the outbound-only rule above for steps that ask for it; steps that don't ask keep it.

- **What comes back.** `program` with `capture = true` (stdout and stderr), `program` with `stdin` (input goes out through a pipe), `http` responses (status, a fixed set of headers, body, `json`), `pipe` replies, and, once built, outside payloads from `gate run` / `gate emit` and MCP.
- **Untrusted input.** Everything that comes back is untrusted. Size caps: 60 KB per stream, body or reply, cut with a marker. JSON is only parsed when the text is complete and at most 16 levels deep, else `json` is null. Bytes are read as UTF-8 with replacement.
- **Handles.** `program` with `capture` or `stdin` inherits only its own three pipe ends (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`), never other handles. The Job object, low integrity under `gate.protectSystem` and the filtered environment stay. `wait = false` keeps the Job object open in a watcher thread so the timeout still kills the program.
- **Pipes.** `pipe` opens only `\\.\pipe\` names in the user's session, refuses `BetterRecall*` names and BetterRecall's own process, and opens with `SECURITY_IDENTIFICATION` so the server can't impersonate the user. An optional `server` pin (signer or SHA-256) is checked against the pipe server's image before writing.
- **Batch files.** `program` refuses `.bat` / `.cmd` targets at save and at run (cmd.exe argument parsing).
- **Taint.** Values from outside (screen text, titles, transcripts, Home Assistant states, program paths, payloads from other programs, `program` output, `http` bodies, `pipe` replies) are marked per value and the mark follows them through variables, messages and calls. A `write` / `append` path, an `http` or webhook host, a program path, PowerShell text or a shell command line built from a marked value is refused; an app name may still name a file. `args`, bodies, file text and notifications may carry them. The run-time checks stay behind this: `run_http` checks the final host against local hosts and `gate.allowHosts`, `run_write_file` the final path against `gate.writeFolders`.
- **Powerful.** `pipe`, and `http` with PUT, PATCH or DELETE, are powerful steps (presence on save), like `program`.
- **Outside callers.** Public pipe `gate run <rule> [json]`, `gate status`, `gate list` and `gate history <rule>` need `gate.enabled`, `gate.allowOutsideTrigger` and a caller pinned in `gate.outsideClients` (exe SHA-256 or signer; for script hosts such as `python.exe` or `node.exe` the script path plus the script file's SHA-256, re-hashed on every call). Empty list means nobody. Identity is bound to the process that connected (PID, creation time and image checked on every call), so a reused PID is refused. An unpinned caller is refused, audited and gets a Windows notification (at most one every 30 s, later ones counted into the next); the UI answers with `gate caller <id> allow|once|deny|never` (Allow needs presence and goes through the same privacy log, settings-guard and notification steps as `settings set`; Allow once lets one call through within 2 minutes; never adds the key to `gate.outsideBlocked`). Pending prompts are capped (16, 3 per program) and a flood never pushes out an earlier prompt. Callers that cannot be identified (no image, relay copy) are refused without a prompt. Allow once is tied to the caller key plus the program file, never to the shown name, and the next call may come from a new process, because command-line callers have ended by the time the user answers. Callers without a key (inline code, a script given by a relative path) can only be allowed once and are matched by their full command line. `gate run` only reaches rules with `outside = true`; the JSON payload (60 KB, depth 16; `gate` lines may be 128 KB on the public pipe, other public lines stay at 4096 bytes) reaches the rule as `payload.payload`, `payload.source` is `outside`. While locked, pinned callers still get status/list/history, and runs follow the rule's `while_locked` (a held rule refuses). Status, list and history return only name, enabled, while-locked, last run time and a result class (`ok`, `dry`, `cancelled`, `skipped`, `held`, `error`), never rule text or step errors.
- **Script-host pins are not a boundary.** A script-host pin trusts any same-user code that can start that interpreter: the command line is read from the caller's own process memory, environment variables (`NODE_OPTIONS`, `PYTHONPATH`) change what runs, and a script can restore the pinned bytes before calling. The Allow prompt says so and suggests Allow once. Exe pins by signer or SHA-256 are the real identity check.

## 5. Storage and tamper protection

Reuses the `settings_guard.rs` pattern.

- Write path (GUI save, Import, Direct Edit apply), agent only: validate -> write `rules.toml` atomically -> write `keys\recall-gate-guard.json` = `{v, seq, sha256(file bytes), mac}` with an HMAC-SHA256 subkey (label `betterrecall-recall-gate`) over `seq:sha256`, and mirror both the guard and the full file text in the encrypted store meta (`recall_gate_guard`, `recall_gate_rules`). The meta copy is the protected last-good copy: it sits inside the encrypted database, so a program that edits files can't change it.
- `seq` only goes up (max of file and meta, like the settings guard), so an old signed file copied back in is caught too.
- Load once at start into RAM. Reload only after the write path above.
- While running: a `FindFirstChangeNotificationW` watcher on `gate\`. On any change, hash the file. Same hash as the last write = own write, ignore. Different: keep the rules in RAM, write the last-good copy back from meta, notify the user, add a `privacy.log` line (`rules file changed outside BetterRecall; restored`).
- At start, file hash doesn't match the guard (changed while the app was off): don't load it. Move it to `gate\rejected\rules-<time>.toml`, load the meta copy, notify. Settings > Recall Gate shows "A changed rules file was found" with View and Accept. Accept needs `confirm-presence` (Hello or password), then goes through the normal write path.
- Guard and meta both missing (first run, or keys reset) but a rules file exists: start with no rules, move the file to `gate\rejected\`, and offer it through the same View / Accept banner (Accept needs presence).
- Store not open (key waiting for the passphrase): the engine doesn't start, since nothing can be verified or read. It starts after unlock.

Direct Edit: UI verb `gate edit-begin` makes `gate\edit\rules-<nonce>.toml` (copy of RAM rules), the UI opens it in the user's editor (`ShellExecute` "edit") and watches it. On save the UI shows a diff and Apply; Apply needs presence, then `gate edit-apply <nonce>` re-reads, validates and writes through the guarded path. The temp file is deleted after apply or cancel.

Presence for powerful edits: any save, import or apply that adds or enables a rule with PowerShell, run program, file write or a non-local host needs `confirm-presence` (like weakening privacy settings).

## 6. Locked use

- New setting `ipc.workWhileLocked` (default true) replaces `ipc.requireUnlocked`: when on, public pipe, MCP and Recall Gate keep working after an automatic relock, never after a user Lock or the panic key. Allowed = `!user_locked && (workWhileLocked || unlocked_for_pipes)`. Upgrades keep their behaviour: a saved `ipc.requireUnlocked` maps to `workWhileLocked = !requireUnlocked`; new installs get true. Turning it on is a privacy weakening (presence). Shown in Settings > IPC and MCP and onboarding as "Keep scripts, MCP and Recall Gate working while BetterRecall locks itself".
- Rules pause on user Lock, panic key and passphrase wait. Timers keep their due times; a run that was due during the pause runs once at unlock (no catch-up storm). Each locked run is logged and marked in Settings.
- Stricter clients while locked: `ipc.allowClients` entries gain an optional pin, `path|sha256:<hex>` or `path|signer:<subject>`. While locked, only pinned entries whose file hash or Authenticode signer matches at connect are accepted; everything else gets `Client not allowed.` even with an empty list. Unlocked behaviour is unchanged. The Settings list shows a "Pin" action that fills in the current hash or signer.

## 7. Agent verbs (UI pipe only)

`gate list` (rules, on/off, last run, last result, locked-run flag), `gate get` (TOML text), `gate set <toml>` (validate + guarded write; errors with line/column; the payload is the TOML as a JSON string, or `{"toml", "base"}` where `base` is the SHA-256 of the rules the edit started from, and the agent refuses when the rules changed since), `gate import <toml>`, `gate export`, `gate run <rule>`, `gate dry-run <rule>`, `gate enable|disable <rule>`, `gate history <rule>`, `gate rejected` / `gate accept-rejected` (presence), `gate edit-begin` / `gate edit-apply <nonce>` (presence). Status adds `gate {rules, running, paused}`. Run history: last 50 per rule, in the encrypted store.

## 8. UI

Settings > Recall Gate (new page): rule list (toggle, name, trigger summary, last run, result), rule editor (form for the common triggers and actions plus a raw TOML tab with validation), history panel, Dry run, Import / Export / Direct Edit buttons, rejected-file banner. Same WinUI look as the rest of Settings (Expander per rule).

## 9. Build order

1. Engine + TOML parser + evaluator with unit tests on the pattern table (no actions beyond emit/set/notify).
2. Event sources wired in, IPC actions through `CommandProcessor`.
3. Storage, guard, watcher, rejected-file flow.
4. Outbound actions (PowerShell, program, file, HTTP) with Job objects.
5. Locked use + client pinning.
6. UI page and editor; translations.
7. Docs: System Capabilities + architecture doc (new thread, verbs, setting keys).

## 10. Review decisions (2026-12-17)

1. New setting key `ipc.workWhileLocked` instead of reusing `ipc.requireUnlocked` (section 6).
2. Manual trigger from CLI/public pipe: built in 0.6.0, default off (`gate.allowOutsideTrigger`).
3. File write only inside `gate.writeFolders`.
4. Presence when adding or enabling rules with powerful actions.
5. Rules file found with no guard: offer to accept with presence.
6. DeskMatey items in 2.2 wait for DeskMatey's runtime decision.
