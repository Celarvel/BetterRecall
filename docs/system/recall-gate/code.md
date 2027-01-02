# Recall Gate rules: code reference

Recall Gate rules live in one TOML file. Each rule has a trigger (what starts it) and steps (what it does, in order). The editor checks the file when you save; errors show the line and column. A key that BetterRecall does not know, also inside a step, is an error. Rules saved by an earlier version with such a key still run, and the key is ignored.

## File layout

```toml
version = 1

[limits]
actions_per_minute = 60

[vars]
count = 0

[[rule]]
name = "focus-reminder"
enabled = true
[rule.trigger]
schedule = { every = "30m" }
[[rule.step]]
notify = { title = "Recall Gate", text = "Time for a break" }
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `version` | integer | required | Must be `1`. |
| `[limits] actions_per_minute` | integer | 60 | Steps that do something (IPC, notify, PowerShell, program, write, HTTP) allowed per minute across all rules. |
| `[vars]` | table | empty | Saved variables with their starting values. Read with `state.name`, change with `set`. Values survive restarts. Deleting captures or a panic delete sets them back to their starting values. 64 KB total. |
| `[[rule]]` | array of tables | | Up to 200 rules, names unique. |

## Rule keys

| Key | Type | Default | Notes |
|---|---|---|---|
| `name` | string | required | Unique, not empty. Any text without line breaks, up to 128 bytes. |
| `enabled` | bool | true | Off rules keep their text but never run. |
| `while_locked` | bool | follows Settings | Run while BetterRecall is locked. Absent: follows "Keep scripts, MCP and Recall Gate working while BetterRecall locks itself" (`ipc.workWhileLocked`). Turning it on asks for Windows Hello or your password. When you lock BetterRecall yourself or press the panic key, every rule waits until you unlock. |
| `outside` | bool | false | Allow other programs to start this rule with public `gate run <rule> [json]`. Needs `gate.allowOutsideTrigger` and a pinned caller in `gate.outsideClients`. Turning it on asks for Windows Hello or your password. |
| `mcp` | bool | false | Allow MCP clients to call `gate_run` on this rule without asking every call. Turning it on asks for Windows Hello or your password. |
| `public_name` | bool | false | Include this rule's `name` in `gate subscribe` event lines. Off by default. |
| `max_running` | integer | 1 | Runs of this rule at once, 1 to 32. |
| `on_busy` | string | `"drop"` | When a run is already going and `max_running` is reached: `drop`, `queue` or `replace`. Also applies to runs started by other programs and MCP: `drop` answers "rule is busy", `queue` answers `{"held": true}` and never returns a `reply` image. The Run button always starts a run. |
| `debounce` | duration | none | Wait until the trigger has been quiet this long, then run once. |
| `throttle` | duration | none | Run at most once per this long. |
| `cooldown` | duration | none | After a run ends, ignore the trigger this long. |
| `between` | `["HH:MM", "HH:MM"]` | none | Only start inside this clock window (may cross midnight). |
| `[rule.trigger]` | table | required | See Triggers. |
| `[[rule.step]]` | array of tables | none | See Steps. Up to 100 steps per rule, counting nested ones. |

`debounce`, `throttle`, `cooldown` and `between` can also be written inside `[rule.trigger]`.

## Triggers

A trigger has exactly one event source plus optional filters.

| Source | Value | Fires when |
|---|---|---|
| `schedule` | table | A time comes round (below). |
| `capture` | `true` or table | A screen capture is stored. Speech has its own trigger, `transcript`. Table keys: `app` (with or without `.exe`, also for `app_switch` and `blocked`), `title_contains`, `text_contains`, `text_matches` (a regular expression on the redacted on-screen text, case ignored, up to 256 characters; no look-around or back-references), `kind`, `entity` (a kind name or a list, such as `["email", "phone"]`: fires when that kind of text was found on screen; `email`, `phone` and `card` are found by BetterRecall's own patterns and always work, other kinds such as `person`, `address` and `iban` come from the name and address detector and need it installed and name or address redaction on). Text and entity triggers fire after BetterRecall has read the frame, which takes seconds, or minutes when it is behind. With the explicit-image filter on, rules that use the screen text (`text_contains`, `text_matches` or `payload.text`) run after the image check, a little later than other rules. |
| `app_switch` | `true` or table | Another app comes to the front. Table keys: `app`, `title_contains`. The title is redacted like stored titles, and empty for private browser windows, excluded apps and titles, and windows that block capture, so `title_contains` never matches those. |
| `app_open` | `true` or table | A program started. Keys: `path` (full path, `*` allowed, case ignored), `signer` (publisher name from the program's signature). Payload: `path`, `pid`. Checked every 2 seconds, so very short-lived programs can be missed. |
| `app_exit` | `true` or table | A program exited. Same keys and payload as `app_open`. |
| `model` | `true` or table | A part of BetterRecall started running on a fallback (`failed`) or works again (`recovered`). Keys: `kind` (`ocr`, `nsfw`, `ner`, `whisper`, `embed`, `capture` or `other`), `result` (`failed`, `flagged` or `recovered`). Payload: `ts` (when the fallback started, or when it ended), `delay_ms`, `kind`, `result`, `component`, `fallback`. Fires when the fallback alert starts or ends, so it can be minutes after the first failure; not real-time. Fallbacks already running when Recall Gate starts are not reported as `failed`. `capture` is still accepted as `kind`, but never fires since 0.8.0: a change of the capture method is no failure. A pause does not count as `recovered`. `flagged`: a model gave a verdict, today the nudity filter (`kind = "nsfw"`) rejecting a frame; payload `component` and `fallback` are empty then. |
| `update` | `true` or table | An update that BetterRecall started itself has a result. Keys: `result` (`successful` or `failed`; leave out for both), `changelog` (`true` adds the changelog and the picture, default `false`). Payload: `ts`, `result`, `version` (the version it tried), `running` (the version you have now), `recording`, `reason` (empty when it worked). `successful` comes when the new version has saved its first screen, or at once when you had capture off or paused (`recording` is `false` then). `failed` comes once per version, also when the new version runs but saves no new screens for 5 minutes while you use the PC; `running` equals `version` then. With `changelog = true` the payload also has `changelog` (the short text of "What's new", up to 1,800 characters, so it fits in a Discord message), `changelog_url` (the complete list) and `banner` (`true` when there is a picture). The picture of "What's new" is then ready under the name `changelog` for `image = "changelog"` in `write`, `http` and `pipe` steps, without the permission for screenshots; without a picture that step is skipped. All of it is part of the installed app, nothing is downloaded. After a failed update `changelog` and `changelog_url` are empty and there is no picture. If the new version does not start at all, no rule can run; Setup shows a notification instead. A result while BetterRecall is locked waits for the unlock. |
| `transcript` | `true` or table | Whisper turned speech into text and it was stored. Keys: `text_contains` (case ignored, matched on the redacted text), `source` (`mic`, `system` or `any`). Payload: `ts` (when the speech started), `delay_ms`, `source`, `text` (redacted). Fires after transcription, seconds to minutes later; not real-time. |
| `blocked` | `true` or table | A frame, or one window in it, was not stored for privacy. Keys: `reason` (one or a list of `no_ocr`, `nsfw`, `explicit_text`, `deny_list`, `capture_excluded`, `private_browser`, `unscanned_hold`), `app`. Payload: `ts`, `delay_ms`, `app`, `reason`; never an image, text or title. `app` is empty when it is not known (`nsfw`, and a denied window on another screen). The same reason and app fire at most once every 5 seconds. `nsfw` is the image filter. `explicit_text` (since 0.8.0) is a window covered for explicit text, with the app of that window; the rest of the screen can still be stored. `no_ocr`, `nsfw` and `explicit_text` come after processing, so they are late. |
| `dropped` | `true` or table | A frame was skipped to save work. Keys: `reason` (one or a list of `duplicate`, `behind_queue`, `encode_budget`). Payload: `ts`, `reason`. The same reason fires at most once every 5 seconds. |
| `home_assistant` | table | A Home Assistant entity changed state. Keys: `entity` (required, such as `light.desk` or `binary_sensor.front_door`), `from` and `to` (state text such as `on`, `off`, `home`; case ignored; leave out for any). Needs Settings > Integrations > Home Assistant (`integrations.homeAssistant`) with its URL and access token. Payload: `ts`, `entity`, `from`, `to` (state text only, no attributes). Changes of attributes alone do not fire. BetterRecall keeps one connection to Home Assistant open while a rule uses this trigger and reconnects on its own; turning Home Assistant off closes it at once. |
| `idle` | `true` | You stop using the PC. |
| `active` | `true` | You come back. |
| `locked` | `true` | BetterRecall locks. If you lock it yourself, the rule runs when you unlock. It does not run after the panic key. |
| `unlocked` | `true` | BetterRecall unlocks. |
| `paused` | `true` | Capture pauses. |
| `resumed` | `true` | Capture resumes. |
| `power` | table | You plug in or unplug the PC. Keys: `on_battery` (bool), `below` (battery percent 0 to 100). With `below`, it fires once when the level falls below the value, and when you plug in or unplug below it; add `on_battery = true` to leave out plugging in. Starting the PC below the level does not fire it. |
| `started` | `true` | Recall Gate starts (app start, rules reloaded). |
| `message` | string or table | Another rule emits this message name. Table form: `{ name = "x", from = "outside" }` where `from` is `rules` (default), `outside` (public `gate emit`), `mcp` (MCP `gate_emit`) or `any`. Outside and MCP payloads arrive as `{ source, payload }` and never trigger `wait_for` or `cancel_on`. |
| `file` | table | A file is created, changed or deleted in a folder listed in `gate.writeFolders` or `gate.watchFolders`. Keys: `folder` (plain path, required), `pattern` (glob, optional), `on` (`created`, `changed`, `deleted`, or a list). Payload: `{ folder, path, name, event }`. Checked every 2 seconds, top-level files only. A folder with more than 20,000 files gives no events. A folder that answers slowly and then fails, such as a network drive that is offline, is tried again after a minute. |
| `manual` | `true` | Only when you press Run (or `gate run`). |

Schedule (exactly one of `every`, `at`, `cron`):

| Key | Example | Notes |
|---|---|---|
| `every` | `{ every = "5m" }` | 1 s to 366 days. |
| `at` | `{ at = "09:00", days = ["mon", "fri"] }` | Clock time; `days` optional (mon..sun, full names too). |
| `cron` | `{ cron = "*/15 9-17 * * 1-5" }` | 5 fields: minute hour day month weekday (0 or 7 = Sunday). `*`, `N`, `A-B`, `*/S`, `A-B/S`, lists with commas. |

When the clock changes for daylight saving: a time in the skipped hour runs right after it. In the repeated hour a cron line with `*` for the hour runs both times; `at` and cron lines with set hours run once.

Filters:

| Key | Notes |
|---|---|
| `when` | Expression; the rule starts only when it is true. The event is in `payload`. |
| `cancel_on` | Message name, or `{ message = "name", where = "expression" }`. A running run stops when that message arrives. |

Event payloads: capture `{ id, ts, kind, app, title, text }` (text is the redacted on-screen text); app_switch `{ app, title }`; power `{ on_battery, percent }`; app_open and app_exit `{ path, pid }`; model `{ ts, delay_ms, kind, result, component, fallback }`; update `{ ts, result, version, running, recording, reason }`, with `changelog = true` also `{ changelog, changelog_url, banner }`; transcript `{ ts, delay_ms, source, text }`; blocked `{ ts, delay_ms, app, reason }`; dropped `{ ts, reason }`; file `{ folder, path, name, event }`; home_assistant `{ ts, entity, from, to }`; capture also carries `delay_ms` and `entities` (the entity kinds found, empty unless a rule asks for `entity`); message: the payload the sender emitted (`{ source, payload }` for outside or MCP messages). Other sources have no payload.

## Steps

Each `[[rule.step]]` has exactly one action key and any of these common keys:

| Key | Type | Notes |
|---|---|---|
| `id` | string | Name the step so later steps can read `steps.<id>.result`. |
| `if` | expression | Skip the step when false. |
| `between` | `["HH:MM", "HH:MM"]` | Skip outside this clock window. |
| `timeout` | duration | 1 s to 1 h. Default 60 s for actions. Two long steps (programs, PowerShell, HTTP, pipes, screenshots) run at a time; the next one waits, and its timeout starts when it does. |
| `retry` | `{ times = 3, backoff = "5s" }` | `times` 1 to 20, `backoff` 1 s to 24 h (default 1 s). |
| `on_error` | array of inline steps | Run these when the step fails after its retries. |

Nested steps (`on_error`, `for_each`, `parallel`) go at most 4 levels deep and are written as inline tables: `[{ notify = { text = "a" } }, { sleep = "2s" }]`.

### Actions

| Action | Form | Notes |
|---|---|---|
| `sleep` | `sleep = "30s"` | 1 s to 24 h. Does not block other rules. |
| `notify` | `notify = { title = "...", text = "..." }` | Windows notification. `title` defaults to "Recall Gate". |
| `ipc` | `ipc = "pause 10m"` or `{ line = "..." }` | One BetterRecall command line. Verbs: ping, version, status, search, latest, get, pauses, pause, resume, lock, replay save, gpu. In a run started by a capture, `latest` counts from that capture back, so it returns the capture that started the run even when newer ones exist. `thumb` and `timeline` are refused; use a `screenshot` step with `source = "capture"` for a stored picture. Pause, resume, replay save and gpu yield work without "Allow control" when the run is your own: started by any trigger, also `file` and `home_assistant`, or with Run in the window. A run that another program or an MCP client started needs "Allow control", also through `call` or `emit`. `search`, `latest` and `get` find a capture only after BetterRecall has checked and indexed it, so a `capture` rule can be faster: `get {{ payload.id }}` then fails with "not found" and `latest 1` gives an older capture. Give the `get` step a `retry`, such as `{ times = 10, backoff = "10s" }`. The same goes for a `screenshot` step with `source = "capture"`. Put `lock` last: later steps wait until you unlock. With `while_locked = true`, steps that start within a second of `lock` still run. |
| `emit` | `emit = "name"` or `{ message = "name", payload = { ... }, public = true }` | Send a message to rules with a `message` trigger. With `public = true` (also allowed as a step key), the emit is also streamed to pinned `gate subscribe` callers. |
| `call` | `call = "rule"` plus optional step key `payload` | Run another rule and wait for it. Call chains go 4 deep, no cycles. |
| `stop` | `stop = "rule"` | Stop the runs of another rule. |
| `reset` | `reset = "rule"` | Clear another rule's debounce, throttle and cooldown. |
| `wait_for` | `{ message = "name", where = "expr", timeout = "10m" }` | Pause the run until the message arrives. Timeout 1 s to 24 h, default 60 s. |
| `set` | `set = { count = "state.count + 1" }` | Change saved variables. String values are expressions; other values are stored as written. |
| `let` | `let = { name = "payload.app" }` | Variables for this run only. |
| `for_each` | `for_each = "payload.items"`, `as = "item"`, `max = 20`, `do = [ ... ]` | Run `do` once per item. `max` 1 to 100 (default 100). |
| `parallel` | `parallel = [[ ...steps ], [ ...steps ]]`, `join = "all"` | Run branches at once. `join`: `all` waits for every branch, `first` for the first one. |
| `powershell` | `{ command = "...", args = [ ... ] }` or `{ file = "C:\\path\\script.ps1" }` | Powerful. Values from the screen or other programs go in `args` and arrive in `$args`; they are refused inside `command` (see Values from outside). A value filled in with `{{ }}` in `args` counts as plain text, not as script. Runs outbound only, in a job with 1 GB and 16 processes, 60 s default timeout. |
| `program` | `{ path = "C:\\full\\path.exe", args = [ ... ], capture = false, stdin = "text", wait = true }` | Powerful. Absolute path only. Never runs `.bat` or `.cmd` files (use `powershell`). `capture = true` puts `{ exitCode, stdout, stderr, json }` in the step result (60 KB each, `json` is stdout parsed when it is valid JSON, at most 16 levels deep). `stdin` is sent to the program (template, 60 KB). `wait = false` starts the program and moves on; the result only has `pid`, and the program is still stopped at the step timeout. `capture` needs `wait = true`. Output from a program is untrusted. |
| `write` / `append` | `write = { path = "...", text = "..." }` or `write = { path = "...", image = "shot" }` | Powerful. Only inside `gate.writeFolders` (default Documents\BetterRecall Gate). `%USERPROFILE%` works at the start of the path itself; in a value that a variable puts there (`{{ }}`) it is not filled in. `write` can save a screenshot step's redacted image (no `text`, up to 12 MB); `append` takes text only. |
| `http` | `{ url = "...", method = "POST", body = "...", headers = { Name = "value" }, timeout = "10s", image = "shot", multipart = true }` | Powerful. GET, POST, PUT, PATCH or DELETE; local hosts, or hosts listed in `gate.allowHosts`. PUT, PATCH and DELETE (and `image`) are powerful even to local hosts. With `image` (POST, PUT or PATCH, no `body`), sends the redacted screenshot bytes, or a `multipart/form-data` upload when `multipart = true` (field `file`) or a field name. Up to 16 headers; Host, Content-Length, Connection, Transfer-Encoding and Proxy-* can't be set. Result: `{ status, headers, body, json }` with content-type, content-length, location, etag, last-modified and retry-after headers, body up to 60 KB, and `json` when the body is valid JSON. The step fails when the connection drops or the timeout ends before the whole body has arrived. |
| `pipe` | `{ name = "\\\\.\\pipe\\name", send = "text", read = false, server = { signer = "Publisher" } }` or `{ ..., image = "shot" }` | Powerful. Sends one message (or a screenshot step's redacted image, up to 12 MB) to another program's named pipe in your Windows session. BetterRecall's own pipes are refused (use `ipc`). `read = true` waits for one reply (60 KB) until the step timeout; the result is `{ sent, reply, json }`. `server` pins the program that owns the pipe by `signer` or `sha256`; without it the message goes to whoever owns the pipe name, and the rule list says so. The pipe server can't act as you. |
| `screenshot` | `{ source = "now", app = "notepad.exe", format = "png", max_px = 1920 }` or `{ source = "capture", id = "{{ payload.id }}" }` | Powerful. Needs a step `id`, `gate.enabled` and `gate.screenshotsOut` (default off). `source = "now"` captures one visible window (`app`) or screen (`monitor` 1 to 16); `source = "capture"` loads a stored capture by `id`. `format`: `png` (default) or `jpg`. `max_px`: 64 to 7680 (default 1920). Every frame goes through deny lists, capture exclusion, private-browser check, fresh OCR redaction and the explicit-image filter, all fail closed. From 0.8.0 `source = "now"` also checks for explicit text: an explicit app window is refused, in a picture of a `monitor` it is black. The image handle works only in `http`, `write`, `pipe` and `reply`; step result holds metadata `{ image, mime, width, height, bytes }` only. With `gate.screenshotsOutConfirm` on (default), every send asks Send / Block for 60 s. Refused while locked; lock, panic and purge cancel pending sends. |
| `reply` | `reply = { image = "shot" }` | Powerful. Sends a screenshot step's redacted image (up to 8 MB) back to the outside program that started the rule with `gate run`. Requires an outside caller and `gate.screenshotsOut` on. |
| `webhook` | `{ url = "https://...", event = "meeting", secret = "phone", data = "{\"room\": \"{{ payload.room }}\"}" }` | Powerful. Needs Settings > Integrations > Webhooks (`integrations.webhooks`). POSTs JSON `{ event, time, source, data }` to this PC or a host in `gate.allowHosts`; `data` is parsed as JSON when valid, else sent as text (60 KB). Internet hosts need https; plain http only on your home network. `secret` is optional and names a secret saved in Settings > Integrations: the body is then signed with HMAC-SHA256 in `X-BetterRecall-Signature: sha256=<hex>`. Without `secret` the message is sent unsigned. The secret never appears in rules. Result: `{ status, headers, body, json }`. |
| `home_assistant` | `{ service = "light.turn_on", data = { entity_id = "light.desk" } }` | Powerful. Needs Settings > Integrations > Home Assistant (`integrations.homeAssistant`) with its URL and access token. Calls `<url>/api/services/<domain>/<service>` with `data` as the JSON body (16 KB). Text values in `data` can use `{{ }}`, such as `message = "{{ payload.app }} opened"`. The token is kept encrypted by Windows, never in rules or exports. Result: `{ status, headers, body, json }`. |

Powerful actions (PowerShell, program, write, append, HTTP, pipe, screenshot, reply, webhook, Home Assistant) ask for Windows Hello or your password when a rule that has them is turned on, or is added or changed while it is on. With "Block system changes" on (`gate.protectSystem`, default on), BetterRecall refuses scripts that touch the registry, device settings or BetterRecall's own files, hidden or encoded commands, and other shells, and runs PowerShell and programs at low integrity. `gate.writeFolders`, `gate.watchFolders` and `gate.allowHosts` hold only for the `write`, `append`, `http` and `webhook` steps and the `file` trigger. A script or program that a rule runs can reach any website, and with "Block system changes" off it can write to any folder of yours.

An AI client cannot save such a rule with `gate_set`. The same goes for rules with any `http` step, a public `emit`, pause, resume, replay save or gpu with an argument, and rules that start one of these with `call` or `emit`. It also cannot change what a step with a hidden value sends or where it goes. Save these rules yourself in the Recall Gate Editor.

## Expressions and templates

Expressions are used in `when`, `if`, `where`, `for_each` and as `set` / `let` values. Templates are text with `{{ expression }}` parts, used in notify, ipc, emit, PowerShell, program, write and HTTP text fields.

| Item | Syntax |
|---|---|
| Values | `12`, `1.5`, `"text"`, `true`, `false`, `null` |
| Read | `payload.app`, `state.count`, `steps.check.result`, `run.id`, `run.rule`, `run.start`, `now`, `item`, `items[0]` |
| Compare | `==`, `!=`, `<`, `<=`, `>`, `>=` |
| Text tests | `a contains b`, `a starts_with b`, `a ends_with b`, `a glob "*.pdf"` |
| Logic | `and`, `or`, `not` (also `&&`, `\|\|`, `!`) |
| Maths | `+`, `-`, `*`, `/` (`+` joins text) |
| Functions | `len(x)`, `contains(a, b)`, `starts_with(a, b)`, `ends_with(a, b)`, `glob(a, pattern)` |

Example: `when = "payload.app == \"chrome.exe\" and payload.title contains \"Invoice\""`.

## Durations and times

Durations: number plus unit, joined: `ms`, `s`, `m`, `h`, `d`, e.g. `"90s"`, `"1h30m"`. Timers (`debounce`, `throttle`, `cooldown`, `sleep`) are 1 s to 24 h. Clock times are `"HH:MM"` in 24-hour local time.

## Limits

200 rules; 100 steps per rule; nesting 4 levels; 32 runs per rule; 100 items per `for_each`; payloads and `[vars]` 64 KB; actions per minute from `[limits]`; screenshots 12 MB per image (8 MB for `reply`) and 12 MB per minute shared with MCP; rules file 1 MB.

## Talking to other programs

When `gate.enabled` and `gate.allowOutsideTrigger` are on, pinned callers in `gate.outsideClients` can use the public named pipe:

- `gate run <rule> [json]`: runs a rule with `outside = true`; payload arrives as `payload.payload` (`payload.source = "outside"`). `{"held": true}` means the run waits: for the unlock, or for its turn when the rule is busy with `on_busy = "queue"`.
- `gate emit <message> [json]`: fires rules whose `message` trigger has `from = "outside"` or `from = "any"`; payload arrives as `payload.payload`.
- `gate subscribe`: streams one JSON line per event (`started`, `finished`, `failed`, and `emit` steps marked `public = true`). Rule names are omitted unless `public_name = true`. Panic, purge, or turning Recall Gate or outside triggers off closes the stream.
- `gate status` / `gate list`: rule names, enabled, while-locked, last run time and result class (never rule text).
- `gate history <rule>`: recent runs with start/end time and result class (`ok`, `dry`, `cancelled`, `skipped`, `held`, `error`; no error text).

A rule name may be written as it is or as a JSON string: `gate run "Lamp 1" {"on": true}`. Use the JSON string when the name has spaces and could be mistaken for the payload: `gate run Lamp 1` runs the rule `Lamp` with the payload `1`.

## Values from outside

A web page, a mail, a window title or a voice in a call can choose the text a rule sees. BetterRecall marks such values as outside data and refuses a step that builds a write/append path, an http/webhook host, a program path, PowerShell text or a shell command line from them. The step fails with "refused: ..." in the rule's history.

| Marked as outside data | Fields |
|---|---|
| `capture`, `app_switch`, `transcript` payloads | `title`, `text` |
| `app_open` and `app_exit` payloads | `path` |
| `home_assistant` payload | `from`, `to` |
| `capture`, `app_switch` and `blocked` payloads | `app`: allowed in a write/append path, refused everywhere else in this list |
| `file` triggers, `gate run` and `gate emit` payloads | everything |
| Step results | `program` output, `http` bodies, `pipe` replies, `ipc` results of `search`, `latest`, `get`, `status` and `gpu` (the last two name running programs), and `error` after a failed `call` or `parallel` step |

The mark follows a value through `set`, `let`, `for_each`, `emit` and `call`. Comparisons, functions such as `len()` and maths give plain values.

Outside data is fine in notifications, file text, http bodies, webhook data and `args`. To use it in PowerShell, pass it with `args` and read it from `$args`:

```toml
[[rule]]
name = "log-invoice-titles"
[rule.trigger]
capture = { title_contains = "Invoice" }
[[rule.step]]
powershell = { command = "Add-Content -Path \"$env:USERPROFILE\\AppData\\LocalLow\\titles.txt\" -Value $args[0]", args = ["{{ payload.title }}"] }
```

With "Block system changes" on, a value filled in this way counts as plain text: a title that contains a command or a program name does not stop the step. It is still refused when it names BetterRecall's data or install folder, one of its registry keys or the `reg` command. It gets the same full check as script text when it starts with a dash (write `-Name:` in front of it in the rule to avoid that), and when the script can run a value, for example with `&`, `Start-Process` or `powershell.exe`, or mentions a program or script file.

BetterRecall does not recognise your own helper scripts and programs when the script calls them by bare name, such as `mytool $args[0]`. It then treats the value as plain text, so make sure the helper does not run what it is given.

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

[vars]
invoices = 0

[[rule]]
name = "count-invoices"
[rule.trigger]
capture = { text_contains = "Invoice" }
debounce = "1m"
[[rule.step]]
set = { invoices = "state.invoices + 1" }
[[rule.step]]
if = "state.invoices == 10"
notify = { text = "{{ state.invoices }} invoices seen" }

[[rule]]
name = "battery-low"
[rule.trigger]
power = { on_battery = true, below = 20 }
[[rule.step]]
ipc = "pause"
on_error = [{ notify = { text = "Could not pause capture" } }]

[[rule]]
name = "read-tool-output"
[rule.trigger]
schedule = { every = "30m" }
[[rule.step]]
id = "disk"
program = { path = "C:\\Tools\\diskcheck.exe", args = ["--json"], capture = true }
[[rule.step]]
if = "steps.disk.result.json.freeGb < 10"
notify = { text = "Only {{ steps.disk.result.json.freeGb }} GB free" }

[[rule]]
name = "tell-my-app"
[rule.trigger]
locked = true
[[rule.step]]
id = "reply"
pipe = { name = "\\\\.\\pipe\\my-app", send = "locked", read = true, server = { signer = "My Company" } }
timeout = "5s"
[[rule.step]]
notify = { text = "My app answered: {{ steps.reply.result.reply }}" }

[[rule]]
name = "phone-on-lock"
[rule.trigger]
locked = true
[[rule.step]]
webhook = { url = "https://ntfy.example.com/my-topic", event = "locked", secret = "phone" }

[[rule]]
name = "send-redacted-window"
outside = true
[rule.trigger]
manual = true
[[rule.step]]
id = "shot"
screenshot = { source = "now", app = "notepad.exe", format = "png", max_px = 1280 }
[[rule.step]]
reply = { image = "shot" }

[[rule]]
name = "meeting-light"
[rule.trigger]
app_open = { path = "C:\\Program Files\\Meetings\\*.exe", signer = "Meetings Inc" }
[[rule.step]]
home_assistant = { service = "light.turn_on", data = { entity_id = "light.office_door", color_name = "red" } }

[[rule]]
name = "door-opened"
[rule.trigger]
home_assistant = { entity = "binary_sensor.front_door", to = "on" }
[[rule.step]]
ipc = "pause"
[[rule.step]]
home_assistant = { service = "notify.mobile_app_phone", data = { message = "Front door opened, capture paused at {{ now }}" } }

[[rule]]
name = "meeting-started"
[rule.trigger]
app_open = { path = "C:\\Program Files\\Meetings\\*.exe", signer = "Meetings Inc" }
[[rule.step]]
ipc = "pause"

[[rule]]
name = "ocr-fell-back"
[rule.trigger]
model = { kind = "ocr", result = "failed" }
[[rule.step]]
notify = { title = "BetterRecall", text = "Text recognition now uses {{ payload.fallback }}" }

[[rule]]
name = "nudity-filter-hit"
[rule.trigger]
model = { kind = "nsfw", result = "flagged" }
[[rule.step]]
notify = { title = "BetterRecall", text = "A frame was rejected by the nudity filter" }

[[rule]]
name = "heard-budget"
[rule.trigger]
transcript = { text_contains = "budget", source = "mic" }
[[rule.step]]
notify = { text = "Budget came up {{ payload.delay_ms }} ms ago" }

[[rule]]
name = "email-on-screen"
[rule.trigger]
capture = { entity = ["email", "phone"] }
throttle = "10m"
[[rule.step]]
notify = { text = "Contact details on screen in {{ payload.app }}" }

[[rule]]
name = "frame-blocked"
[rule.trigger]
blocked = { reason = ["no_ocr", "private_browser"] }
[[rule.step]]
notify = { text = "A frame was not stored: {{ payload.reason }}" }

[[rule]]
name = "falling-behind"
[rule.trigger]
dropped = { reason = "behind_queue" }
cooldown = "30m"
[[rule.step]]
notify = { text = "BetterRecall is behind and skips frames" }

[[rule]]
name = "from-my-script"
outside = true
public_name = true
[rule.trigger]
message = { name = "deploy-done", from = "outside" }
[[rule.step]]
notify = { text = "Deploy finished: {{ payload.payload.version }}" }
[[rule.step]]
emit = { message = "deploy-seen", public = true }

[[rule]]
name = "watch-drops"
[rule.trigger]
file = { folder = "%USERPROFILE%\\Documents\\BetterRecall Gate", pattern = "*.json", on = "created" }
[[rule.step]]
notify = { text = "New file: {{ payload.name }}" }
```

Sending a message from a PowerShell script over the public pipe (the script must be allowed by BetterRecall first; use Allow once for untrusted scripts):

```powershell
$sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$pipe = [System.IO.Pipes.NamedPipeClientStream]::new('.', "BetterRecall.$sid", [System.IO.Pipes.PipeDirection]::InOut)
$pipe.Connect(3000)
$writer = [System.IO.StreamWriter]::new($pipe)
$writer.AutoFlush = $true
$reader = [System.IO.StreamReader]::new($pipe)
$writer.WriteLine('gate emit deploy-done {"version":"1.2.3"}')
$reader.ReadLine()
$pipe.Dispose()
```
