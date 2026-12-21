# BetterRecall 0.7.0-beta: changelog (fixes and problems)

Covers `v070` after 0.6.1-beta (tag `v0.6.1-beta`, `a458659`). 0.6.2 was merged into this release (plan sections 10-17). Sources: `docs\v0.7.0-plan.md`, the commit log, the Optiplex visual checks of the 0.7.0 dev build (rounds 1-3, low-end i5-7500, HD 630, LTSC) and sweep 19 (limited, 4 read-only sweepers on `7d3f616`: A gate runtime, B core IPC/MCP, C UI, D installer/notify/capture/seams; 24 findings, 1 high, 8 medium; confirmed by reading, D3 plausible; no tester run).

Status is "fixed" unless an entry says otherwise. Plan section numbers are shown as s1..s23.

## Features (for reference)

- **Fallback alerts (s10)** `6910470`: worker reports active fallbacks, agent registry sent as status, sticky self-clearing banners, Windows notification once, log lines on start/end.
- **Recall Gate off by default (s21)** `6910470`: `gate.enabled` (guarded); engine starts only when on; MCP and pipe refuse gate calls while off; turn-on warning + presence; 0.7.0 migration keeps it on when a rules file exists.
- **AI Features and Local AI (s9)** `6910470` `cd521fd` `88041ec` `a8b9f1b` `a818106`: provider `local` (OpenAI-compatible, loopback only, key optional), native Ollama `/api/chat` (`ai.localApi`), `ai probe` / `ai detect`, vision flag (`ai.localVision`), cloud-model warning, feature switches `ai.askEnabled` / `ai.ruleAssist`, Local AI setup card (port presets 11434/1234/8080), AI Ask off state, Local AI fallback alert.
- **AI Rule Assist (s14)** `cd521fd` `a8b9f1b` `a818106`: system prompt + `code.mcp.md` docs, secret placeholders (headers, URL userinfo/query, tokens, match patterns, user folder), `ai.rulePlaceholders`, `ai ruleassist-preview` exact-text preview, restore with dropped/invented flags, editor dialog.
- **Honest MCP rule diff (s12)** `6910470`: ordered diff, full new rule, same-meaning warning, `ERR_GATE_NOTHING` for identical rules.
- **UI items (s4-s8, s15)** `6910470`: stretch pill motion, unlock in place, "AI Ask" rename, nav stays open in Settings, "BetterRecall is currently locked." wording, editor Discard confirm, docs tables scroll, no fixed pane maximum.
- **Related link + editor maximized (s13, s16)** `04158e8`: `resolve_route` finds subs outside nav groups; `HKCU ...\UI\EditorMaximized` via shared helpers.
- **No-network banner snooze (s22)** `6910470` `72c1c22`: `ui.noticesSnoozed`, 30 days, new reason shows again.
- **Recall Gate outside access (s17)** `76bf8c7` `de09a9f` `fc10c78` `e560636` `859af14`: `program` capture/stdin/`wait = false`, `http` PUT/PATCH/DELETE + headers + result body/json, `pipe` step with optional server pin, `app_open` / `app_exit`, `.bat`/`.cmd` refused (`6910470`), pinned callers (`gate.outsideClients`, `gate.outsideBlocked`, script-host pinning), public `gate status/list/history`, `gate run <rule> [json]` with `outside = true`, `gate emit`, `gate subscribe`, taint guard, held outside runs, MCP `gate_run`/`gate_emit`/`gate_status`/`gate_history`, `file` trigger (`gate.watchFolders`), signer audit, callers banner + Settings allow-list + last 20 calls.
- **Screenshots out (s18)** `9e1b8fe`: `screenshot` step, `gate.screenshotsOut`, `gate.screenshotsOutConfirm` per-send prompt (60 s timeout blocks), shared image budget, `reply` step.
- **New triggers (s19)** `f42e6e7` `5b1f88c` `8367ab5` `223c912`: `capture.text_matches` (linear-time regex, 256 chars), `capture.entity`, `transcript`, `blocked`, `dropped`, `model` (failed/recovered/flagged), Delayed badge in the editor.
- **Integrations (s20)** `7163423` `72c1c22` `b1d8df7` `76bf8c7` `28201ce` `a2a392e`: `integrations.http` (migration on when `gate.allowHosts` non-empty), `webhook` step (HMAC-signed), `home_assistant` step + trigger, DPAPI named secrets, Settings > Integrations, localhost API (loopback, bearer token, pipe mirror, `POST /hook/<name>`, SSE subscribe), integration audit, retries 1 s / 4 s.
- **Notification switches (s23)** `8bcbc61` `c1ed298`: `notifications.muted`, `notifications.quietFullscreen`, `br_contracts::notifications` catalog, held summary after full screen.
- **Main pages vs Settings (s3)** `c404b10` `8ad39ba` `c9dc94c` `9001d69`: MCP options to Settings > MCP tools and approvals; Home in Settings/PowerToys layout with feature switches following Settings `enabled_when`.
- **Setup (s1, s2)** `e5fe02a` `7b0e488` `af04ea5`: upgrade mode, Full/Lite switch on upgrade, real missing-model download size, same version not an upgrade, up-front downgrade refusal with exit code, owner-drawn Fluent Setup (theme, Catppuccin, accent, Mica, reduced motion), unchanged app files kept (byte compare + hard link).
- **Build and tests (s11)** `76bf8c7`: `run_tests.py` runs timing-sensitive tests after the main pass one at a time (`Scripts/timing_tests.txt`), failed tests rerun alone once (FLAKY vs FAILED).
- **Translations** `6910470` `76bf8c7` `791d87b` `b560955` `918c621`: 211 missed editor strings plus all new strings in 9 locales (220 in `b560955`), stale keys pruned.

## Upgrade and settings guard

- **Sweep 19 B1 (high): upgrade from 0.6.x turned Recall Gate and internet HTTP off at the first unlock, with a "privacy restored" notice.** Cause: the 0.7.0 migrations set `gate.enabled` / `integrations.http` on, but the 0.6.1 settings guard lacked both keys, so their baseline defaults counted as weakened and were restored. Fix: `check_and_reconcile` trusts the file value for keys absent from the guard (`restore_weakened_keys_trusting`): `gate.enabled` only if a rules file exists, `integrations.http` only if `gate.allowHosts` is non-empty. `ac4e868`
- **UI settings save could drop pinned outside callers.** The br-ui settings shape lacked `ai.localApi`, `gate.outsideClients`, `gate.outsideBlocked`. Found before release. `2327ede`
- Pinning an outside caller goes through the settings-guard and privacy-log path. `fc10c78`
- `notifications.muted` is guarded for the `privacy`, `developerMode` and `recallGate` ids. `c1ed298`

## Recall Gate runtime

- **Sweep 19 A1: outside data saved in `state.x` passed the path/host guard after an engine restart.** Cause: taint marks lived in RAM only. Fix: saved vars carry a `{__br_gate_vars:1, vars, tainted}` envelope (old plain maps still load); an untainted `set` clears the mark. `af943ab`
- **Sweep 19 A2: a pipe step whose server never replied blocked an action worker forever (2 workers); a stuck screenshot was kept past lock.** Cause: blocking file write/read with no timeout. Fix: overlapped pipe I/O bounded by the step deadline; cancel, shutdown, lock and the shot epoch stop it. `af943ab`
- **Sweep 19 A3 + A7: outside and MCP runs started disabled rules, and a held copy fired later with an old payload; saving rules dropped all queued triggers (held runs never ran, a `call` parent hung to its timeout).** Fix: non-UI runs of a disabled rule are refused (`rule disabled`) and its queue dropped; queues are kept by rule name for enabled rules (`manual:outside` dropped when `outside` is off); dropped `call` children fail the parent at once. `af943ab`
- **Sweep 19 A4: a screenshot could reach an internet host after HTTP was turned off or the host removed during the 60 s confirm.** Cause: config snapshot taken before the confirm. Fix: `deliver_shot` re-applies the live integration switches and `gate.allowHosts` before and after the confirm; removing a host cancels in-flight remote requests. `af943ab`
- **Sweep 19 A5 + A6 + A8: a cancelled outside run with a reply step left the caller waiting 90 s and subscribers got no end event; one reply slot leaked per outside run without a reply step; the reply's base64 copy was not zeroized.** Fix: cancel goes through `ReplyBox::cancel` and sends a finished/failed public event (`{"runId","cancelled":true}`); slot only when the rule has a reply step; reply built without a `json!` copy, base64 zeroized. `af943ab`
- **Sweep 19 D2: webhook and Home Assistant failure banners stayed after Recall Gate stopped or the rule was deleted.** Fix: alerts cleared on gate off/stop and for integrations no longer used after load/save; the Home Assistant link alert clears when the link stops. `af943ab`
- **Post-sweep 19: `program = cmd.exe` (or another shell) with outside data in its arguments or stdin got through when `gate.protectSystem` was off.** Fix: `is_shell_program` plus tainted args/stdin refuses the step, always. `ac862a2`
- s19 review: gate signal mask and queue cleared when Recall Gate stops or turns off, the store closes, on panic or purge; behind-queue drops no longer also send `duplicate`; reasons `secret` and `static` removed (no producer); `capture.entity` maps NER labels like entity events; NSFW flagged/blocked only for fresh frames, from the agent scheduler with 5 s quieting. `223c912`
- s20 review: turning webhooks or Home Assistant off fails waiting steps and drops queued results at once; webhook secret required; each call logged (kind, host, status class); `integrations.homeAssistantUrl` validated in core. `b1d8df7`
- s17 review: caller identity bound to connect-time PID creation time and image; Python and Node script parsing follows real argv order; public results are classes only; pinned callers get status/list/history while locked; caller prompts capped and throttled. `fc10c78`

## Core IPC, MCP and localhost API

- **Sweep 19 B2 + B4: localhost `GET /gate/subscribe` always returned 501 (audited as ok); an open subscribe kept running after its caller was blocked or unpinned.** Fix: HTTP gets an SSE stream (ack first, disconnect watch, ends on gate/outside off, block/unpin, API off, new token); pipe and HTTP subscribe check `gate.outsideBlocked` and the pin. `ac4e868`
- **Sweep 19 B5 + B3: any web page could lock the localhost API for every caller; `/status` and refusals were not audited.** Cause: lockout checked before the token, Origin/Host refusals counted. Fix: lockout counts bad tokens only, after the token check; Origin/Host refusals not counted and audited with throttling; `/status` and search/gate refusals audited; the API stays its own switch (not `ipc.enabled`), lock rules match the public pipe. `ac4e868`
- **Sweep 19 B6: MCP `gate_set` with a 60 KB comment-only rule allocated about 3.6 GB in `gate_diff` before the approval prompt.** Cause: full (n+1)x(m+1) LCS table. Fix: common prefix/suffix trimmed, flat table, caps `GATE_DIFF_MAX_LINES` 4000 per side and `GATE_DIFF_MAX_CELLS` 1M. `ac4e868`
- **Post-sweep 19: a diff over the cap showed only "Too many changes to show." and the user approved blind.** Fix: `gate_diff` returns None over the cap; MCP `gate_set` / `gate_delete` refuse with `ERR_GATE_DIFF`, AI Rule Assist review refuses too. `ac862a2`
- **Sweep 19 B7: panic kept outside-caller Allow-once grants and pending prompts.** Fix: `GateCallers::clear` on the `panic` verb, the agent panic hook and pipe lock. `ac4e868`
- **Sweep 19 B8: inline-code callers (`python -c`, `powershell -Command`, cmd) could never be pinned and no reason was shown.** Stays Allow once only (no script file to hash, fails safe); the toast and the UI banner now say the caller runs code typed on its command line. `ac4e868`
- MCP `gate_run` / `gate_emit` payload schema had no `type`. `7d3f616`

## Capture and notifications

- **Sweep 19 D1: rule monitor screenshots skipped the exclude check for untitled windows (excluded overlay pixels left in); any visible BetterRecall window failed the shot.** Fix: all visible windows checked; own, deny-listed and private-browser windows blacked out; display affinity still refuses. `71bd264`
- **Sweep 19 D3 (plausible race): the worker fallback list could be overwritten by an older reply, and an update was lost when a reply was oversized.** Fix: worker attaches fallbacks in `send_reply` under the write lock and marks them sent only after a successful, not oversized write; agent applies only newer generations per connection. `71bd264`
- **Sweep 19 D4: the capture fallback balloon came back after every pause of 30 min or more.** Cause: `check_fallbacks` cleared `capture-wgc` while paused. Fix: left as is while paused (cleared when capture is off); the 30 min re-notify counts from the clear. `71bd264`
- **Sweep 19 D5: Quiet during full screen also held notifications during Do not disturb / Focus, and the summary said "full screen".** Fix: only busy, full-screen D3D and presentation states hold; summary says "full screen or presentation mode". `71bd264`
- s23 review: panic shortcut feedback never held during full screen; `show_balloon` returns false when the tray can't show it and the held summary keeps its count; `fullscreen_now` probes the foreground window once. `c1ed298`

## UI

- **Sweep 19 C1: the rule save Review showed screenshot, reply, outside and MCP lines without saying what they do (untranslated).** Fix: translated texts for each 0.7.0 kind. `ad79b66`
- **Sweep 19 C2: new screenshot/pipe/write steps had empty placeholders that blocked the mode switch; a new webhook step lacked its required secret; a cleared box kept an empty key.** Fix: valid defaults (`monitor = 1`, `{{ payload }}`, `secret = "webhook-secret"` + "Required." hint); clearing removes the key. `ad79b66`
- **Sweep 19 C3: Enter (including held auto-repeat) could confirm destructive dialogs.** Fix: in danger dialogs Enter = Close, never primary; key repeats ignored in dialogs, buttons, hyperlink buttons and settings cards. `ad79b66`
- s3 review: Settings MCP tools panel refreshes on every arrival, after unlock and on settings reload; search hits for related-only pages use the parent's label and category. `8ad39ba`
- Home: features list gained AI Ask, AI Rule Assist and "Let other programs run rules"; Home switches follow Settings `enabled_when`. `9001d69`
- Home MCP chevron opens the MCP page. `ce4e013`

### Optiplex visual checks of the 0.7.0 dev build

- **Round 1:** dev build failed to start on LTSC (no VC++ redistributable, `VCRUNTIME140.dll` not found); the dev layout now ships the VC++ DLLs app-local like the release. `28e8ba7`
- **Round 1:** the Recall Gate page failed to load the rule list while Recall Gate was off (agent sends `status: null`, UI field not optional). `12d7887`
- **Round 1:** warning dialogs ignored Escape/Enter and left focus on the page behind. `12d7887`
- **Round 1:** the editor action palette ran off screen with no keyboard pick; now capped at 320 px with scroll, Up/Down and Enter. `12d7887`
- **Round 2:** palette focus, Local AI rows, high contrast disabled switch, dialog default focus, toolbar wrap, Settings chevron scrolls to its key, AI Ask input while off, windows fit the work area. `fc5d7c6`
- **Round 3:** right or middle click inside the add-step palette reopened it empty at the cursor. `bc1027f`
- **Round 3:** editor Code-mode toolbar clipped the AI status at 900 px; toolbar wraps. `bc1027f`
- **Round 3:** a new webhook step named a secret but never asked for its value; props show a masked box with Save secret. `bc1027f`
- **Round 3:** the Quiet in full screen description still said Windows Do not disturb holds notifications (left over from before D5). It now says only full screen and presentation hold them, and that Do not disturb and Focus silence notifications on their own. (The round 3 brief asked for the opposite by mistake; `bc1027f` followed it and the release commit corrects it.)
- **Round 3:** the rule editor opened at 1280x820 unclamped; now clamped to the cursor monitor's work area. `bc1027f`
- **Round 3 (minor):** AI settings no-network banner follows the chosen provider (hidden for Local); focus ring on the default button at open; plural rule count ("1 rule"); Recall Gate page reloads 1.5 s after a change and on window activation, so the list no longer stays stale after Accept or an editor save. `c464606`

## Tests and harness

- Conformance harness raced on worker start (`wait_for_worker_warm` returned on device "starting") and on agent exit (UI driver killed with exit 0, next call panicked); now waits for a real device and respawns the driver once. `7fa02cd`
- Fixtures follow the merged Settings and MCP tools. `7d3f616`
- Release prep: workspace clippy with `-D warnings` clean (22 lints in 0.7.0 code, incl. the 2 old br-installer warnings: unused `ControlKind`, needless `mut`).
- `caller_timeout_does_not_cancel_a_slow_worker_start` failed under full-suite load (passed alone); fake slow hello widened 1 s -> 3 s.

## Not done or deferred

- s17: interpreter prompt wording and per-script pinning exist; the separate notification switch for caller prompts is not in the notifications catalog (caller notices go under Recall Gate).
- s20: showing BetterRecall state to Home Assistant as entities (optional in the plan) is not built.
- s23: the catalog has no separate switches for MCP approvals or update available.
- Recall Gate built-in docs (`docs/recall-gate/*.md`) are English only.

## Checked

- Sweep 19 findings confirmed by reading the code; no tester run.
- Setup upgrade mode, Full/Lite switch and downgrade refusal: not hand-tested yet.
- Not checked: (filled in after the hand test).
