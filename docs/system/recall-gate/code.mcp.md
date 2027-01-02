# Recall Gate rules: agent ref (compressed from code.md)

One TOML file. Rule = trigger + steps (in order). gate_set takes ONE `[[rule]]` (replaces same name, else adds). Save checks parse, protection, presence; errors give line/col.
Unknown key, also inside a step = error when saving. Rules saved by an earlier version with one still run, key ignored.

## File layout
- `version = 1` required.
- `[limits] actions_per_minute` int, def 60; counts ipc/notify/powershell/program/write/http across rules.
- `[vars]` saved vars + start values; read `state.x`, change via `set`; survive restarts; user delete of captures resets them to start values; 64 KB.
- `[[rule]]` max 200, names unique.

## Rule keys
- `name` str required unique, no line breaks, max 128 bytes.
- `enabled` bool def true.
- `while_locked` bool def = setting ipc.workWhileLocked. On = needs user Hello/password -> agent write refused. User lock/panic holds every rule until unlock.
- `outside` bool def false. Lets pinned outside callers run via `gate run`. Turning on = needs presence -> agent write refused.
- `mcp` bool def false. Lets MCP `gate_run` skip AskEveryCall. Turning on = needs presence -> agent write refused.
- `public_name` bool def false. Include rule name in `gate subscribe` lines.
- `max_running` int 1..32 def 1.
- `on_busy` `drop`(def)|`queue`|`replace`. Outside + MCP runs too: drop -> error "rule is busy"; queue -> `{"held":true}` (same as waiting for unlock), no `reply` image.
- `debounce` / `throttle` / `cooldown` duration.
- `between = ["HH:MM","HH:MM"]` start window, may cross midnight.
- `[rule.trigger]` required. `[[rule.step]]` max 100 per rule incl nested.
- debounce/throttle/cooldown/between also allowed inside trigger.

## Triggers
Exactly 1 source + filters.
- `schedule = { every = "5m" }` (1s..366d) | `{ at = "09:00", days = ["mon","fri"] }` | `{ cron = "*/15 9-17 * * 1-5" }` (5 fields, 0/7=Sun, `*` `N` `A-B` `*/S` `A-B/S` commas). Exactly one of every/at/cron.
- `capture = true` | `{ app, title_contains, text_contains, text_matches (regex, ci, ≤256, linear-time: no look-around/backrefs), kind, entity (str|[str]: email, phone, card always (own patterns); person, address, iban, ... need NER) }`. payload `{ id, ts, delay_ms, kind, app, title, text, entities }` (text redacted; entities only when a rule asks). Screen only; speech = `transcript`. NSFW filter on: rules using screen text (text_contains, text_matches, payload.text) run after the image check, a little later.
- `app_switch = true` | `{ app, title_contains }`. payload `{ app, title }`; title redacted, "" for private/excluded windows.
- `idle` `active` `locked` `unlocked` `paused` `resumed` `started` `manual` = `true`. No payload. `locked` after user lock runs at unlock, never after panic.
- `power = { on_battery = bool, below = 0..100 }`. payload `{ on_battery, percent }`. Fires on plug/unplug; with `below` once when level falls below it, or on plug/unplug below it (`on_battery = true` = unplug only). PC start below level = no event.
- `app_open` / `app_exit` = `true` | `{ path (glob, ci), signer }`. payload `{ path, pid }`. 2 s poll.
- `model` = `true` | `{ kind: ocr|nsfw|ner|whisper|embed|capture|other, result: failed|flagged|recovered }`. from fallback alerts. payload `{ ts, delay_ms, kind, result, component, fallback }`. start-of-gate fallbacks = baseline, pause ≠ recovered. `capture` accepted, never fires since 0.8.0. `flagged` = model verdict (now: nsfw filter rejected frame; component/fallback empty).
- `update` = `true` | `{ result: successful|failed, changelog: bool def false }`. result of an update the app started itself. payload `{ ts, result, version (tried), running (now), recording, reason }`; `changelog = true` adds `{ changelog (short text, ≤1,800 chars), changelog_url, banner: bool }` + built-in picture `image = "changelog"` for write/http/pipe (no `gate.screenshotsOut` needed, step skipped when banner false). successful = first screen saved, or capture off/paused (recording false). failed = once per version, also when installed but not recording (running == version); changelog/url empty, no picture. text + picture from installed files, no network. New version does not start = no event, Setup notifies.
- `transcript` = `true` | `{ text_contains, source: mic|system|any }`. payload `{ ts, delay_ms, source, text }` (redacted). after transcription.
- `blocked` = `true` | `{ reason: str|[no_ocr|nsfw|explicit_text|deny_list|capture_excluded|private_browser|unscanned_hold], app }`. payload `{ ts, delay_ms, app, reason }`, no image/text/title. app "" if unknown. explicit_text (0.8.0+) = one window covered for explicit text, app = that window, rest of screen may be stored. same reason+app ≤1/5s.
- `dropped` = `true` | `{ reason: str|[duplicate|behind_queue|encode_budget] }`. payload `{ ts, reason }`. same reason ≤1/5s.
- Delayed (not real-time, seconds..minutes): transcript, capture text/entity, blocked no_ocr/nsfw/explicit_text, model. Editor shows "Delayed" badge.
- `message = "name"` | `{ name, from: rules|outside|mcp|any }` (def `rules`). payload = sender's (`{ source, payload }` for outside/mcp; never hits `wait_for`/`cancel_on`).
- `file = { folder, pattern, on: created|changed|deleted|[...] }`. folder in `gate.writeFolders` or `gate.watchFolders`, plain path. payload `{ folder, path, name, event }`. 2 s poll, top-level files only, folder > 20,000 files = no events.
- `home_assistant = { entity "domain.name" (req), from, to }` (state text, ci). needs integrations.homeAssistant + URL + token. payload `{ ts, entity, from, to }`, no attributes; attribute-only changes ignored. One WebSocket link while a rule uses it, auto reconnect; HA off closes it.
- Filters: `when = "expr"` (event in `payload`); `cancel_on = "msg"` | `{ message, where }`.

## Steps
Common keys (+ exactly 1 action):
- `id` -> later `steps.<id>.result`. `if` expr skip when false. `between` window.
- `timeout` 1s..1h def 60s. `retry = { times = 1..20, backoff = "5s" }` (1s..24h, def 1s).
- `on_error = [ {inline step}, ... ]` runs after retries fail.
- Nested (on_error, for_each do, parallel) = inline tables, max 4 deep.

### Actions
- `sleep = "30s"` 1s..24h, non-blocking.
- `notify = { title, text }` title def "Recall Gate".
- `ipc = "pause 10m"` | `{ line }`. verbs: ping version status search latest get pauses pause resume lock replay save gpu. `thumb` and `timeline` are refused (stored picture = `screenshot` source "capture"). pause/resume/replay save/gpu yield work without the "Allow control" setting in the user's own runs: every trigger incl. `file` and `home_assistant`, and Run in the window; a run started by another program or MCP needs it, also via call/emit. Agent write that adds or changes them = refused, only the user can save. search/latest/get see a capture only once checked + indexed: in a capture rule `get {{ payload.id }}` can fail "not found", `latest 1` can give an older one -> `retry = { times = 10, backoff = "10s" }` on the `get` step (also on `screenshot` source "capture"). `lock` last: later steps wait for unlock (while_locked = true: steps starting within 1 s still run). Capture-started run: `latest` = that capture first, then older ones; newer ones never.
- `emit = "name"` | `{ message, payload = {..}, public = bool }` (`public = true` also streams to pinned `gate subscribe`).
- `call = "rule"` (+ step key `payload`), waits; depth 4, no cycles. `stop = "rule"`. `reset = "rule"` clears debounce/throttle/cooldown.
- `wait_for = { message, where, timeout }` timeout 1s..24h def 60s.
- `set = { k = "expr" }` saved vars; strings = expr, others literal. `let = { k = "expr" }` run-only.
- `for_each = "expr"`, `as = "item"`, `max` 1..100 def 100, `do = [..]`.
- `parallel = [[..],[..]]`, `join = "all"|"first"`.
- POWERFUL (agent write refused, user must save in editor): `powershell = { command, args }` | `{ file }`; `program = { path (absolute, no .bat/.cmd), args, capture, stdin, wait }` (capture -> result `{ exitCode, stdout, stderr, json }` 60KB each; wait=false -> `{ pid }`, capture needs wait); `write`/`append = { path, text }` (or `write = { path, image = "shot_id" }`, no append) only in gate.writeFolders, leading `%USERPROFILE%` ok (literal in the path; not filled in when it comes from a `{{ }}` value); `http = { url, method GET|POST|PUT|PATCH|DELETE, headers {<=16}, body <=60KB, timeout, image = "shot_id", multipart = true|"field" }` local hosts, or gate.allowHosts + integrations.http (internet https only) -> result `{ status, headers, body, json }`; `pipe = { name "\\\\.\\pipe\\x", send | image = "shot_id", read, server = { signer } | { sha256 } }` -> `{ sent, reply, json }`, BetterRecall pipes refused; `screenshot = { source "now"|"capture", app | monitor (1..16) | id, format "png"|"jpg", max_px 64..7680 def 1920 }` needs `id`, `gate.screenshotsOut` on, unlocked, full OCR redaction + NSFW check fail-closed (source "now": explicit text too, app window refused, monitor picture blacked out there), 12 MiB/min shared with MCP; `reply = { image = "shot_id" }` returns redacted image (<=8 MiB) to outside `gate run` caller; `webhook = { url, event (<=64), secret (name, optional), data (template, JSON or text, <=60KB) }` needs integrations.webhooks, same host rule as http, with secret signed `X-BetterRecall-Signature: sha256=<hmac hex>`, without unsigned; `home_assistant = { service "domain.service", data {table <=16KB, {{ }} in text values} }` needs integrations.homeAssistant + URL + token. Secrets by name only, never in rules.
- Agent write also refused (user saves it in the editor): rule with `http` to any host incl. localhost, public emit, `ipc` pause/resume/replay save/gpu with argument, or `call`/`emit` that starts a rule or `wait_for` with such steps. With `<secret-N>`: keep step/trigger unchanged; no new read of a value it fills; no `set`/`let`/`call`/`emit` that feeds a step with a hidden value; no delete, removal or reorder of steps such a value depends on.
- gate.protectSystem (def on) refuses registry/device/BetterRecall-file/hidden/encoded/other-shell scripts.

## Expressions and templates
- Expr in when, if, where, for_each, set/let values. Template = text with `{{ expr }}` in notify ipc emit powershell program write http.
- Values `12 1.5 "t" true false null`. Read `payload.app state.x steps.id.result run.id run.rule run.start now item items[0]`.
- `== != < <= > >=`; `contains starts_with ends_with glob` (op or fn); `and or not` / `&& || !`; `+ - * /` (`+` joins text; no `%`); `len(x)`.

## Durations and times
- `ms s m h d`, joinable `"1h30m"`. Timers 1s..24h. Clock `"HH:MM"` 24h local.

## Limits
- 200 rules, 100 steps/rule, nest 4, 32 runs/rule, 100 items/for_each, payload+vars 64 KB, file 1 MB.

## Talking to other programs
- Public pipe (pinned callers in `gate.outsideClients`, `gate.enabled` + `gate.allowOutsideTrigger`): `gate run <rule> [json]`, `gate emit <msg> [json]`, `gate subscribe`, `gate status`, `gate list`, `gate history <rule>` (class only, no error text). `<rule>` may be a JSON string; use it for names with spaces. MCP tools: `gate_run`, `gate_emit`, `gate_status`, `gate_history`.

## Values from outside
- Tainted = output from program/http/pipe (60 KB caps, depth 16), ipc search/latest/get/status/gpu results, `error` after a failed call/parallel, all of outside/mcp payloads and file triggers, payload `text` `title` (capture, app_switch, transcript), `path` (app_open/app_exit), `from` `to` (home_assistant). Taint follows set/let/for_each/emit/call. Refused in: write/append path, http/webhook host, program path, PowerShell `command`/`file`, args of a shell program. `payload.app` = same, but allowed in write/append paths.
- Never put `{{ payload.text }}`, `{{ payload.title }}` or `{{ payload.app }}` in PowerShell `command`. Right: `powershell = { command = "Set-Clipboard $args[0]", args = ["{{ payload.title }}"] }`. Values filled into `args` = plain text for Block system changes. Still refused in a value: BetterRecall data/install folder, its registry keys, `reg`/`reg.exe`. Full script check stays for a value starting with a dash (unless the rule writes `-Name:` in front) and when the script can run a value (`&`, Start-Process, interpreters, any .exe/.ps1/.bat). Limit: own helper scripts called by bare name are not recognised, their value counts as plain text.

## Examples

```toml
[[rule]]
name = "pause-in-bank"
[rule.trigger]
app_switch = { app = "bank.exe" }
[[rule.step]]
ipc = "pause 15m"
[[rule.step]]
notify = { text = "Capture paused for 15 minutes" }
```

```toml
[[rule]]
name = "battery-low"
[rule.trigger]
power = { on_battery = true, below = 20 }
[[rule.step]]
ipc = "pause"
on_error = [{ notify = { text = "Could not pause capture" } }]
```

```toml
[[rule]]
name = "from-my-script"
outside = true
public_name = true
[rule.trigger]
message = { name = "deploy-done", from = "outside" }
[[rule.step]]
notify = { text = "Deploy finished: {{ payload.payload.version }}" }
```

```toml
[[rule]]
name = "watch-drops"
[rule.trigger]
file = { folder = "%USERPROFILE%\\Documents\\BetterRecall Gate", pattern = "*.json", on = "created" }
[[rule.step]]
notify = { text = "New file: {{ payload.name }}" }
```
