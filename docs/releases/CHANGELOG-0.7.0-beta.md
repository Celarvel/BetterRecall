# BetterRecall 0.7.0-beta: changelog (fixes and problems)

Covers `v070` after 0.6.1-beta (tag `v0.6.1-beta`, `a458659`). 0.6.2 was merged into this release (plan sections 10-17). Sources: `docs\v0.7.0-plan.md`, the commit log, the Optiplex visual checks of the 0.7.0 dev build (rounds 1-3, low-end i5-7500, HD 630, LTSC) and sweep 20 (limited, 4 read-only sweepers on `7d3f616`: A gate runtime, B core IPC/MCP, C UI, D installer/notify/capture/seams; 24 findings, 1 high, 8 medium; confirmed by reading, D3 plausible; no tester run).

Status is "fixed" unless an entry says otherwise. Plan section numbers are shown as s1..s23; `s20`, `s21` and `s22` inside commit subjects mean the sweep.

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

- **Sweep 20 B1 (high): upgrade from 0.6.x turned Recall Gate and internet HTTP off at the first unlock, with a "privacy restored" notice.** Cause: the 0.7.0 migrations set `gate.enabled` / `integrations.http` on, but the 0.6.1 settings guard lacked both keys, so their baseline defaults counted as weakened and were restored. Fix: `check_and_reconcile` trusts the file value for keys absent from the guard (`restore_weakened_keys_trusting`): `gate.enabled` only if a rules file exists, `integrations.http` only if `gate.allowHosts` is non-empty. `ac4e868`
- **UI settings save could drop pinned outside callers.** The br-ui settings shape lacked `ai.localApi`, `gate.outsideClients`, `gate.outsideBlocked`. Found before release. `2327ede`
- Pinning an outside caller goes through the settings-guard and privacy-log path. `fc10c78`
- `notifications.muted` is guarded for the `privacy`, `developerMode` and `recallGate` ids. `c1ed298`

## Recall Gate runtime

- **Sweep 20 A1: outside data saved in `state.x` passed the path/host guard after an engine restart.** Cause: taint marks lived in RAM only. Fix: saved vars carry a `{__br_gate_vars:1, vars, tainted}` envelope (old plain maps still load); an untainted `set` clears the mark. `af943ab`
- **Sweep 20 A2: a pipe step whose server never replied blocked an action worker forever (2 workers); a stuck screenshot was kept past lock.** Cause: blocking file write/read with no timeout. Fix: overlapped pipe I/O bounded by the step deadline; cancel, shutdown, lock and the shot epoch stop it. `af943ab`
- **Sweep 20 A3 + A7: outside and MCP runs started disabled rules, and a held copy fired later with an old payload; saving rules dropped all queued triggers (held runs never ran, a `call` parent hung to its timeout).** Fix: non-UI runs of a disabled rule are refused (`rule disabled`) and its queue dropped; queues are kept by rule name for enabled rules (`manual:outside` dropped when `outside` is off); dropped `call` children fail the parent at once. `af943ab`
- **Sweep 20 A4: a screenshot could reach an internet host after HTTP was turned off or the host removed during the 60 s confirm.** Cause: config snapshot taken before the confirm. Fix: `deliver_shot` re-applies the live integration switches and `gate.allowHosts` before and after the confirm; removing a host cancels in-flight remote requests. `af943ab`
- **Sweep 20 A5 + A6 + A8: a cancelled outside run with a reply step left the caller waiting 90 s and subscribers got no end event; one reply slot leaked per outside run without a reply step; the reply's base64 copy was not zeroized.** Fix: cancel goes through `ReplyBox::cancel` and sends a finished/failed public event (`{"runId","cancelled":true}`); slot only when the rule has a reply step; reply built without a `json!` copy, base64 zeroized. `af943ab`
- **Sweep 20 D2: webhook and Home Assistant failure banners stayed after Recall Gate stopped or the rule was deleted.** Fix: alerts cleared on gate off/stop and for integrations no longer used after load/save; the Home Assistant link alert clears when the link stops. `af943ab`
- **Post-sweep 20: `program = cmd.exe` (or another shell) with outside data in its arguments or stdin got through when `gate.protectSystem` was off.** Fix: `is_shell_program` plus tainted args/stdin refuses the step, always. `ac862a2`
- s19 review: gate signal mask and queue cleared when Recall Gate stops or turns off, the store closes, on panic or purge; behind-queue drops no longer also send `duplicate`; reasons `secret` and `static` removed (no producer); `capture.entity` maps NER labels like entity events; NSFW flagged/blocked only for fresh frames, from the agent scheduler with 5 s quieting. `223c912`
- s20 review: turning webhooks or Home Assistant off fails waiting steps and drops queued results at once; webhook secret required; each call logged (kind, host, status class); `integrations.homeAssistantUrl` validated in core. `b1d8df7`
- s17 review: caller identity bound to connect-time PID creation time and image; Python and Node script parsing follows real argv order; public results are classes only; pinned callers get status/list/history while locked; caller prompts capped and throttled. `fc10c78`

## Core IPC, MCP and localhost API

- **Sweep 20 B2 + B4: localhost `GET /gate/subscribe` always returned 501 (audited as ok); an open subscribe kept running after its caller was blocked or unpinned.** Fix: HTTP gets an SSE stream (ack first, disconnect watch, ends on gate/outside off, block/unpin, API off, new token); pipe and HTTP subscribe check `gate.outsideBlocked` and the pin. `ac4e868`
- **Sweep 20 B5 + B3: any web page could lock the localhost API for every caller; `/status` and refusals were not audited.** Cause: lockout checked before the token, Origin/Host refusals counted. Fix: lockout counts bad tokens only, after the token check; Origin/Host refusals not counted and audited with throttling; `/status` and search/gate refusals audited; the API stays its own switch (not `ipc.enabled`), lock rules match the public pipe. `ac4e868`
- **Sweep 20 B6: MCP `gate_set` with a 60 KB comment-only rule allocated about 3.6 GB in `gate_diff` before the approval prompt.** Cause: full (n+1)x(m+1) LCS table. Fix: common prefix/suffix trimmed, flat table, caps `GATE_DIFF_MAX_LINES` 4000 per side and `GATE_DIFF_MAX_CELLS` 1M. `ac4e868`
- **Post-sweep 20: a diff over the cap showed only "Too many changes to show." and the user approved blind.** Fix: `gate_diff` returns None over the cap; MCP `gate_set` / `gate_delete` refuse with `ERR_GATE_DIFF`, AI Rule Assist review refuses too. `ac862a2`
- **Sweep 20 B7: panic kept outside-caller Allow-once grants and pending prompts.** Fix: `GateCallers::clear` on the `panic` verb, the agent panic hook and pipe lock. `ac4e868`
- **Sweep 20 B8: inline-code callers (`python -c`, `powershell -Command`, cmd) could never be pinned and no reason was shown.** Stays Allow once only (no script file to hash, fails safe); the toast and the UI banner now say the caller runs code typed on its command line. `ac4e868`
- MCP `gate_run` / `gate_emit` payload schema had no `type`. `7d3f616`

## Capture and notifications

- **Sweep 20 D1: rule monitor screenshots skipped the exclude check for untitled windows (excluded overlay pixels left in); any visible BetterRecall window failed the shot.** Fix: all visible windows checked; own, deny-listed and private-browser windows blacked out; display affinity still refuses. `71bd264`
- **Sweep 20 D3 (plausible race): the worker fallback list could be overwritten by an older reply, and an update was lost when a reply was oversized.** Fix: worker attaches fallbacks in `send_reply` under the write lock and marks them sent only after a successful, not oversized write; agent applies only newer generations per connection. `71bd264`
- **Sweep 20 D4: the capture fallback balloon came back after every pause of 30 min or more.** Cause: `check_fallbacks` cleared `capture-wgc` while paused. Fix: left as is while paused (cleared when capture is off); the 30 min re-notify counts from the clear. `71bd264`
- **Sweep 20 D5: Quiet during full screen also held notifications during Do not disturb / Focus, and the summary said "full screen".** Fix: only busy, full-screen D3D and presentation states hold; summary says "full screen or presentation mode". `71bd264`
- s23 review: panic shortcut feedback never held during full screen; `show_balloon` returns false when the tray can't show it and the held summary keeps its count; `fullscreen_now` probes the foreground window once. `c1ed298`

## UI

- **Sweep 20 C1: the rule save Review showed screenshot, reply, outside and MCP lines without saying what they do (untranslated).** Fix: translated texts for each 0.7.0 kind. `ad79b66`
- **Sweep 20 C2: new screenshot/pipe/write steps had empty placeholders that blocked the mode switch; a new webhook step lacked its required secret; a cleared box kept an empty key.** Fix: valid defaults (`monitor = 1`, `{{ payload }}`, `secret = "webhook-secret"` + "Required." hint); clearing removes the key. `ad79b66`
- **Sweep 20 C3: Enter (including held auto-repeat) could confirm destructive dialogs.** Fix: in danger dialogs Enter = Close, never primary; key repeats ignored in dialogs, buttons, hyperlink buttons and settings cards. `ad79b66`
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

## Sweep 21 (full code base, `d7fcd03`)

171 findings, 2nd check by other agents. Data loss, privacy, security, crash and new Gate bugs fixed here; small, rare or old ones in `docs\v0.7.1-plan.md`; optimizations and duplicates in `docs\v0.8.0-plan.md`. Release pipeline fixes (C1-C7 C18 D39) are on `ci/pipeline`. Each group had an independent review with repairs. No live check yet unless the hand-test list says so.

### Capture guard, redaction, AI text

- **A1** `d0e6a3a`: A queued screenshot carries the guard approval (foreground epoch, window, monitor, time).
- **A9** `b618327`: Denied and private windows are tracked by handle. Their position is read again at every replay tick and before a grab, and every place seen in the last 500 ms stays masked.
- **G11** `b618327, 5390064e`: The last place of a denied window stays masked for 500 ms after it closes, minimizes or is cloaked, and keyframes touching that area are dropped.
- **G3** `ef90ccf`: More Chromium exe names (Yandex and Coc Coc browser.exe, Whale, Comet, Iridium, Slimjet, Maxthon, 360, QQ, Sogou, Ulaa, Avast, AVG, CCleaner) and localized private words matched on the last part of Firefox-family titles.
- **G4** `5506ea3`: Untitled popups are judged by the titled window that owns them.
- **G5** `b03f457`: ApplicationFrameWindow is resolved to the process of its CoreWindow child, with the old behaviour when there is none.
- **G17** `0a63af1`: When Windows refuses a program path, the file name from the process list is used.
- **G8** `dedff63`: Window titles also go through the label detectors and lose every value of 3 or more characters that was removed from the text.
- **G10** `ca2bee6`: Cards starting 9704 and 9792 are accepted. Neighbouring digit-only OCR lines are joined before the card check, only in known card groupings.
- **F16** `1ff7c67`: Pattern redaction moved to br-core/src/text_redaction.rs and is used by both the capture redactor and BasicTextRedactor.
- **F3** `e7b3b06`: Everything the text check finds in values, comments, rule name and request becomes a numbered placeholder that restore puts back, written to fit the TOML string it lands in.
- **B8** `e7b3b06`: The user folder is matched part by part, ignoring case for all letters and accepting any slash style, so names with accents are hidden.
- **F4** `e7b3b06`: restore puts the real user folder back with the right backslashes for the string type.

### Recall Gate engine and callers

- **G12** `4e25c602`: Outside data is now marked per field (capture, app_switch and transcript text and title, app_open/app_exit path, Home Assistant from/to, results of ipc verbs that read captures).
- **A5** `4e25c602`: A trigger waiting in its debounce time survives a rules reload.
- **E5** `850622ed`: gate emit from outside releases the runtime lock before it waits for the engine, so a rule held by the lock no longer causes a 5 s stall.
- **E8** `850622ed`: Folder listing for file triggers moved from the 1 s status timer to the existing RecallGateWatch thread.
- **A6** `850622ed`: All files are compared, subfolders are not counted, and the limit is 20,000 files.
- **G9** `850622ed`: app_switch sends an empty title unless the guard allowed exactly this window.
- **E10** `850622ed`: The Home Assistant link key includes the change time of the stored token, so replacing or clearing the token restarts the link.
- **A15** `40dd6e55`: Schedules run at the first valid time after a skipped hour, and cron rules keep running through a repeated hour.
- **A16** `7fbc3019`: The http step fails when the response breaks off, instead of succeeding with a partial body.
- **E11** `96fb6543`: A step's timeout starts when a worker takes the job. notify, ipc and write steps have their own worker, so long programs do not hold them up.
- **B6** `fe938aad`: Allow once is tied to the caller key plus the program file, not the process that asked.
- **E14** `97e5ac2c`: One rule-name rule in br-contracts (gate_names.rs): any text without control or line-break characters, up to 128 bytes.
- **B14** `97e5ac2c, d8dda706`: gate run accepts names with spaces, and a JSON string when the name could be mistaken for a payload.
- **C12** `97e5ac2c`: Lines that start with gate or tool may be 128 KB on the public and MCP pipes.
- **B1** `97e5ac2c`: Only a purge by the user closes gate subscribe streams. Retention, storage limit, dropped images and deleted replays no longer do.
- **E3** `d8dda706`: betterrecall ipc gate subscribe keeps printing events instead of exiting after the first line.

### Agent state, store, purge, settings guard

- **G6** `d2dd612`: holds.json in the data folder keeps user, CLI and MCP pauses (with end time and the MCP client's name), the panic pause and the user lock.
- **A3** `f1c931b`: Panic says the last minutes are not deleted yet when the purge fails or the store is closed.
- **G15** `f1c931b`: The Danger zone text does not promise to delete saved replays for range or app deletes, so the clips stay and the user is told: a count for time range and panic, a general line for app and site.
- **G7** `4528979`: ocr.enabled, inference.edition (Full to Lite), capture.consented and privacy.panicPurgeMinutes are guarded keys.
- **E9** `4528979, 0a315ea`: One settings-store listener in CoreHost refreshes the guard baseline for every accepted write, including MCP and panic.
- **E17** `4528979`: The power tick and the OCR refresh go through the settings store's ordered notifier (renotify) instead of passing their own older copy.
- **F2** `4528979`: One retrying atomic writer (br-core atomic_file) for settings, both guards and holds.json.
- **G14** `e27d75b`: retention_clock stores the last trusted time in the store's meta table.
- **G13** `c94b41e`: Delete everything and uninstall with data removal delete files in the custom replay folder whose names match the replay id format.
- **F10** `c94b41e`: Delete everything removes gate\rejected, gate\edit and gate\run.
- **B4** `97ea0b9`: The log clean-up never deletes privacy.log or integrity.log. integrity.log moves to integrity.1.log at 2 MB.
- **A4** `657b817`: The text update sets a screenshot aside after 3 worker crashes or 5 worker errors blamed on that request.
- **F11** `657b817`: replace_capture_text and mark_ocr_rev check rid and id, so a reused row number is never written to.
- **G1** `5342ef7`: Agent part: update checks and model downloads wait for consent and the first-run pages, or for 24 hours of use after consent.
- **B7** `7aeb3dc`: The request body is sent through a reader that ends once the request is cancelled, and the token is checked again before connect.
- **G16** `43602a9`: Presence, recent unlock, purge tokens and describe tokens age by the monotonic clock.
- **B17** `cb9dbdc`: Deleting a chat cancels its running answer, and a save that already happened is deleted again.
- **B13** `0215cb4`: App delete compares the front app of audio rows in Rust, so names with non-ASCII capitals match.

### Recall Gate editor and prompts

- **H21** `d3c0b041`: The properties panel writes a field only when its text differs from what the box held after loading.
- **E6** `14ffc8ff`: `gate set` takes an optional hash of the rules the edit started from.
- **E15** `cd260fa7`: Cancel in AI Rule Assist (or closing the dialog in any way) cancels the running request.
- **D2** `65cebe10`: Run while BetterRecall is locked shows the effective value (rule key, or ipc.workWhileLocked).
- **H3** `dc603864`: Discard, Insert and other whole-text replacements in the Code view keep the undo history, so Ctrl+Z brings the text back.
- **H9** `3c8a7f72`: Closing and fade state of dialogs is kept per window and forgotten with the window, so a dialog can no longer stay invisible and block its window.
- **H13** `3c8a7f72`: Focus goes back to the control that opened the dialog in the gate editor, and to the results or search box in the search window.
- **H34** `3c8a7f72`: A dialog with an empty close label no longer draws a second, empty button (History, Changed rules file).
- **H29** `b55a1496`: A canvas drag ends when a move arrives without the button that started it, or when that button is released outside the canvas.
- **H10** `7b088d5c`: An open gate editor gets the new hide-from-capture state on every settings load, not only from the Settings page.
- **E13** `d614e2d7`: The gate editor has its own presence slot, so it counts as BetterRecall in front.
- **D19** `22f704ac`: A visual edit updates the TOML in place: only the changed value differs.
- **D4** `b35c0d6b`: The MCP approval prompt, the screenshot prompt and the 'Send screenshots without asking?' dialog use the app language.
- **H39** `b35c0d6b`: Allow and Send are inactive until the prompt window has been active for 500 ms, for mouse, Enter and Space.

### Other UI and Setup

- **C19** `2240ee0`: Setup: WizardModel::choose_uninstall clears the 'I understand' tick when another uninstall option is picked.
- **F7** `e8c997d`: One check, AiDefaults::local_model_leaves_pc in br-contracts, is used by br-core leaves_pc, Settings, Rule Assist and AI Ask.
- **F8** `e8c997d`: AI Ask no longer says questions and captures stay on this PC.
- **D29** `2bf4367`: notices.rs data_exits() is the single list of ways captures can leave (cloud AI, Recall Gate hosts, integrations, localhost API, screenshots).
- **G1** `2bf4367, bd2f679`: UI texts and docs/v1-design.md only; README.md, docs/user-guide.md and the agent side are done by W3 in 5342ef7.
- **H7** `dc3a09f`: Each view with a presence prompt has a shared DialogEpoch, and each check takes a DialogTicket from presence.rs.
- **H4** `dc3a09f`: Escape and Cancel in every Settings dialog run the same cancel_dialog, which clears all four secret fields.
- **D20** `d8bb232`: New br-contracts local_time.rs: a skipped local time moves to the first valid minute, From takes the earlier and To the later side of a repeated hour, and nothing falls back to now.
- **H36** `0667602`: 'Delete this capture?' in Timeline, viewer and launcher names title, app and time.
- **D7** `0667602`: The Timeline card menu holds the capture itself instead of its position in the list.

### Found by batch 2 and the reviews

- **L10** `d9083e5e`: a locked or non-text `settings-guard.json` ended the privacy check; the database copy is used now, and the file is read again for up to 250 ms.
- **K14** `b975c335`: a held screenshot dropped by age sends the `no_ocr` signal.
- **K16** `b7620ef7`: turning `security.memoryIsolation` on applies the process protections, the working set floor and locked replay memory at once.
- **G6 review** `9fb378fb`: a pause stays saved after Delete everything.
- **H7** Gate page: a late password answer after Cancel no longer opens the dialog again. A new API token is not shown after a lock.

### Found by the sandbox check of the sweep 21 build

- **H7** `318cb9d8`: Escape did nothing in the password dialogs of setup consent, MCP, Home and the Gate caller prompt. The shared dialog (`presence.rs::escape_cancels`) now runs the same cancel as the button; on the consent page Escape during the check stops the setup.
- `318cb9d8`: The AI Ask info bars use their measured width, so the text about the local AI server wraps instead of being cut.
- `318cb9d8`: The History, Edit rules and Changed rules file dialogs fit inside the dialog; the run time is no longer cut.
- `318cb9d8`: Catppuccin Latte warning text ("Powerful") is darker: 2.3:1 before, at least 4.5:1 now.
- `318cb9d8`: "Rules saved." goes away after undo or redo in the rule editor.
- `9e0174e4`: Leaving the page or locking while a password check runs cancels it. Before, Bypass Permissions was turned on although the dialog was gone (MCP pages, Settings).
- `9e0174e4`: Escape works in every dialog of the Recall Gate page (it was bound to the scroll area beside the dialog). Escape in the "Rules keep running while BetterRecall is locked" notice changes nothing, and the notice comes back later.
- `9e0174e4`: "Review rule actions" fits inside the dialog, and the Recall Gate dialogs get shorter in a low window.

### No-network guarantee status

- Home no longer has the "No-network guarantee" button (asked for in hand test round 1). Settings > About has a card with the state, every reason it is off, and a button to the matching settings (`notices.rs::guarantee_status`).
- **R12**: Local AI with a model known to run in the cloud (for example `gpt-oss:120b-cloud`) turns the guarantee off: banner in Settings > AI Features (id letter `m`) and the About card. A model on this PC keeps the guarantee.

### Hand test round 1 notes that were still open

- **Webhook without a secret.** The `secret` of a webhook step is optional: without one the message is sent unsigned, and a new step no longer names a secret. The value box in the editor stays after saving, so the value can be replaced.
- **False "locked" on Run.** Run in Recall Gate said "Rule does not run while BetterRecall is locked" while the window was unlocked: the engine only looked at the separate unlock time of scripts and AI tools. An unlocked window now counts too (`agent_state.rs::is_open_for_rules`).
- **Setup: language page.** First page, header "BetterRecall Setup": preselects the app's language, else the Windows language, with a list of 10 languages. Setup is translated; a changed language is handed to the app (`SetupLanguage`).
- **Setup: only light and dark.** Setup follows Windows; a button at the bottom left of the first page switches it. The app's Catppuccin theme and accent no longer apply to Setup. High contrast stays.
- **Setup: choice page.** When BetterRecall is installed: Upgrade (only with a newer Setup), Full setup or Uninstall.
- **Setup: install in another folder.** Setup looked only in the default folder, so an install elsewhere got a second copy. The registered folder is used when it holds BetterRecall and nothing else (`ctx.rs::use_registered_dir`).
- Setup's last page drew its tick dark on the blue circle; it is white now.

## Sweep 22 (full code base, 2026-12-23)

Read-only pass over the whole app in 9 areas (A to I); every finding checked by a second agent, every fix reviewed by a third. High and medium findings are fixed here, low ones in 0.7.1 (`docs\v0.7.1-plan.md` section 3). Table by severity: `docs\v0.7.0-plan.md` section 24. `R1 (sweep 23)` comes from the pass after it.

### Capture, replay and sound

- **A1** (high, privacy) `ced47a0b`: A hidden window that closed during a capture outage showed up in the replay. Fix: a hidden window that closes while screen capture is down stays black until a new picture arrives.
- **A2** (medium) `063bbd19`: A still screen was stored again and again with text recognition off. Fix: a still screen is no longer stored again and again while text recognition is off.
- **A5** (medium, privacy) `f468ec6d`: Sound of an excluded app was blocked up to 2 s late. Fix: sound of an excluded app is blocked from its start, not from the next session listing. Left: the first 2 s of a brand-new sound can still reach a replay.

### Indexing and images

- **A7, F1** (high, data loss) `b354bed6` `0dddcfb2` `6ebb2c7e` `ea8b47c9`: A store error or a failing model hid a capture for good. Fix: failed embedding writes keep the job, undeleted images go with the next sweep, one bad keyframe file no longer stops indexing; a temporary store error no longer fails a capture, a transcript, a replay frame or a reindex; a capture whose AI step is given up no longer vanishes; old captures no longer crash the worker one by one.
- **P4** (medium, privacy) `78b0072a`: A screen settled without a vector kept its image although images are not kept. Fix: a screen settled without a vector no longer keeps its image when images are not kept.

### Updates and lock

- **B1** (medium) `51d6b16a` `563858c9`: A missing or damaged download blocked updates until the next version. Fix: a downloaded update that is gone or damaged is reported and downloaded again; a clock far ahead no longer deletes a good download or blocks updates.
- **B2** (medium) `70657fa3`: An update started although the user had paused, locked or come back. Fix: no silent install when the user paused, locked or came back during the download.
- **B10** (medium, privacy) `722921fe` `b317ab25`: A remote connection to a locked PC ended the lock pause. Fix: a remote or console connection to a locked PC no longer ends the lock pause; an unknown lock state or a burst of checks after a connection is no unlock.

### Store, search and delete

- **C1** (high, data loss) `49c688e5` `4726e2e7`: A lost or damaged `settings.json` cut the history to 30 days. Fix: a lost or damaged settings.json no longer shortens the history; a lost thinning value without a remembered copy turns thinning off.
- **C2** (medium) `9da60a5b`: Filtered searches missed words that appear in more than 4,000 captures. Fix: filters are part of the text query and equal ranks are newest first.
- **C3** (medium, privacy) `4a0e91f5`: Sound that runs into the deleted time stayed. Fix: deleting a time window takes sound that runs into it.
- **C4** (medium) `bbfe9dfd` `6dce8700` `8736a055`: A damaged month file stopped capture. Fix: a damaged month file no longer stops capture; a damaged file set aside goes with the last capture of its month; a purge is not reported as done while a damaged file it covers is still there.
- **R1 (sweep 23)** (medium, privacy) `87e4871f`: Deleting captures of a damaged month left their images on disk. Fix: a purge on a damaged image file takes the file with it.
- **C-R1** (high, data loss) `42be33c4` `4ba42305`: Making room deleted captures without freeing space. Fix: one storage check no longer deletes a month whose images cannot be deleted; making room never deletes captures whose images cannot be deleted.

### Recall Gate

- **A6** (low to medium, privacy) `a73c84fe`: A monitor screenshot missed windows that opened while it was taken. Fix: a monitor screenshot also hides windows that appeared while it was taken.
- **D1** (medium, privacy) `12e270f4` `9148ca98`: Waiting rule runs kept screen text after a panic or a delete. Fix: panic and purge drop every waiting rule run that carries captured data; a purge leaves runs without data alone, a harmless edit needs no prompt.
- **D2** (medium, security) `2a84bdb2`: A rules file could change between review and save. Fix: only the reviewed text of an edited or rejected rules file is saved.
- **D3** (medium) `870e67d7`: Battery level rules never ran. Fix: battery level rules get the level and fire when it is crossed.
- **D4** (medium) `bed64e62`: One blocked rule stopped changes to all rules. Fix: a rule that protection blocks no longer refuses changes to other rules.
- **D5, D12** (medium) `f14c3aa9`: False "changed outside" notice, lost changes. Fix: saving rules and checking the rules file share one mutex.

### AI Ask, MCP and models

- **E1** (medium to high, privacy) `a1eaed59` `1542fafd`: Ask sent more of a capture than the approval card showed. Fix: Ask sends only what an approval card showed of each capture; approvals cover the image masks and the header; a search leaves unapproved images out.
- **E2** (medium) `66961d01`: The last model call asked for an approval that had no effect. Fix: the last model call of a question runs no search and asks for no approval.
- **E3** (medium) `a3b95603`: Source numbers started again at every search. Fix: source numbers run through the whole chat and show on the source buttons.
- **E note** (rare, privacy) `d18c7aeb`: A delete during a running answer left a chat that quotes deleted text. Fix: a purge while an answer is being saved leaves no chat behind.
- **E4** (medium) `179fb61b`: The Claude Code command failed with another data folder. Fix: the Claude Code command names the server before -e.
- **F2** (medium, rare) `7c6ef4da`: A model switch kept the old text revision. Fix: a model switch inside one worker run no longer keeps the old text revision.
- **F3** (medium) `4da54ab3`: A download gave up after 4 dropped connections. Fix: a model download that makes progress gets its retries back.

### Windows and themes

- **G1, G16** (high) `5e9df7b6` `9cd6bea8`: Delete, Copy and Save acted on another capture. Fix: search window keeps the selected capture when others are removed; after Ask is turned off the search window shows the selected result again.
- **G2, G3, G4, G5** (medium to low) `04a51ed4` `48349e9d` `b572928c`: New recovery code not known; viewer on a wrong capture; removed captures loaded again. Fix: search window knows a recovery code created after it was opened; new search results no longer leave the open viewer on another or no capture; removed captures are not loaded again into the image cache or the hidden search window.
- **G10** (medium, privacy) `e95952f7`: No "not checked for private text" note in Timeline and Ask. Fix: describe in Timeline and Ask says whether the image was checked for private text.
- **G14, part** (medium) `94a17a3a`: Arrow keys did not keep the result in view. Fix: search window scrolls the selected result into view, keyboard menu opens beside it.
- **H1, H2** (medium, privacy text) `86a7453d` `35b7444d` `3b20db8c`: Cloud AI warning incomplete, or missing after Local AI. Fix: cloud AI warning names Describe, AI Ask and AI Rule Assist, and also asks when Local AI is switched to a cloud provider; turn-on dialogs scroll their text and always show their buttons; AI Rule Assist shows the exact message before the first cloud send and when the user folder was hidden.
- **H3** (medium) `8bdd36c8`: Unreadable text in some Catppuccin flavors and with some accents. Fix: text on accents, accent text, success and error text read in every Catppuccin flavor; Dark picks readable text for the Windows accent.

### Setup, uninstall and keys

- **I1, I2, I5** (medium, privacy) `f55f9a83` `b6b5b1b2` `9c003a8d` `33a84fe3`: Delete everything stopped at an open file, or left data without saying so. Fix: Delete everything goes on after an open file and names what is left; Delete everything names linked folders it cannot look into and never the user's own files; Delete everything reports a TPM key it could not delete; a shortcut or registry error no longer hides the data that is left.
- **I3** (medium) `0dd17f90`: An app opened during the model download made the install fail. Fix: an app opened during the model download is closed and restarted.
- (medium, security) `2c230407`: Setup could load `dwmapi.dll` and others from its own folder. Fix: Setup loads its DLLs from System32 only, the linker option had a wrong name.
- **G1 (guard review)** (medium, security) `f24ea59e` `44fc55b2`: Editing `settings.json` could weaken the key protection. Fix: a settings.json edit alone no longer weakens the data key protection; Automatic replaces a passphrase wrap again, no false notice after the upgrade.

### Found by the reviews of these fixes

- `ee4a2e6a`: Captures of an unreadable keyframe month no longer starve older months or an endless reindex.
- `c827be92`: The orphan image sweep goes in batches and keeps a sweep request made while it runs.
- `18bd6c81`: A dropped capture whose image delete failed counts as dropped, the sweep removes the image.
- `b36fad21`: Search frames are stored after the save lock is released.
- `819e915b`: A filtered capture signals rules once, after it is dropped.
- `98c0afd6`: A purge or retention run that cannot delete an image finishes every other step and says what is left.
- `bd7350ee`: A few damaged images no longer block their whole month.
- `0101c2cd`: A purge waits once for a busy image file, not every 500 rows.
- `0e6a6af3`: A panic delete whose rows are gone retries only the images, with growing waits.
- `c36eeecd`: A capture whose image is missing is not queued for ever.
- `a2a03d6e`: A stray wake-up no longer ends a scheduler wait.
- `ec8e333a`: A stray wake-up no longer ends the worker start wait.

## After sweep 22 (`bda8cd46`..`a528c62d`)

Sources: sweep 23, sandbox test of Lite (F1 to F18), first pass on the Optiplex (B1 to B18, i5-7500, HD 630, Windows LTSC without video decoders), decisions of the user (D-4).

### Privacy and Recall Gate

- **B17** (high, privacy) `c8bbfb97` `4ef7d521` `a33eb034`: Without the text recognition model, screens were saved unredacted and no page said so. Fix: red banner on every page while a text redaction is on, with a button to the Models page. Seen working on the Optiplex. Decision of the user 2026-12-23 (replaces the one of 2026-12-07): fail closed. While the model is missing and a text redaction is on, screens are dropped, replays are fully black (`MASK_EVERYTHING`), and banner, status text and tray notification say so. With every text redaction off, screens are stored without text as before. Pictures saved by earlier versions stay unredacted.
- **B20** (privacy, since 0.4.4) `4ff3baf4`: While BetterRecall OCR loaded after a start, Windows OCR read the screen. It leaves out some lines without an error (rows of ones such as 4111 1111 1111 1111; ordinary card numbers were read). That read counted as checked, and a still screen was not read again. Fix: reads wait up to 20 s for BetterRecall OCR; after that screens are dropped until it is loaded. Windows OCR by choice, or through the laptop setting "NPU, Windows OCR" without a working NPU (also on mains power), keeps this limit.
- **B21** (high, privacy, since the Rust port of 2026-11-21) `a528c62d`: After a start, a replay could show one picture with password and card number in clear when the black cover lifted (Optiplex: 5 of 8 starts, 0.03 to 0.23 s). Cause: a screen counted as checked right after its text was read, but its black boxes were set a moment later, and the replay read boxes and state one after the other. Fix: boxes and state change in one step and are read in one step. Saved pictures were not affected.
- **B22** (medium, privacy) `dbf7cf01`: While a window that forbids screenshots was open anywhere (a password manager, a protected video), no screen was read for the replay any more. Private text that came up later in another window stayed readable in the replay, without a banner. Fix: screens are read for the boxes; nothing of such a read is stored.
- **O-WIDE** (medium, privacy, also in 0.6.1) `4be12fd8` `7db2c5e4`: Passwords, card numbers and other private text in a line of text that runs over nearly the whole width of a large screen (2560 pixels and more) could stay readable without any black bar. Such a line was squeezed to 3,200 x 48 pixels before it was read, and could no longer be recognised. Long lines are read in overlapping parts now. In rendered test screens the share of covered secrets on strongly affected lines rose from 0 to 37 % to 97 to 100 % (default model). Lines that fit give the same results as before (1,079 of 1,079). Normal screens take the same time; screens full of very long lines take about 50 % longer.
- **O-BAR** (low to medium, privacy, older versions too) `57b26496` `cf223a74`: The black bar could leave part of the first character readable, because text recognition reports characters a little late and the bar had a fixed margin of 2 pixels. The margin follows the text height now. In 1,549 test reads part of the first character was visible in 72 % before and in none after. With Windows text recognition a small rest remains.
- **O-DASH** (low to medium, privacy, older versions too) `aa8ff77c` `fe151cd5`: A card number, social security number, ID or birth date written with hyphens got no bar when a hyphen was read as a longer dash. Longer dashes between digits count as hyphens now; ranges of years and times stay readable.
- **O-LOST** (medium, privacy, older versions too) `7f059248` `60153820`: A card number with several equal digits in a row could lose one of them in text recognition, had 15 digits then, and got no bar. Four groups of four with one digit missing now count as a card when repeating a digit of the short group gives a valid number. Only adds hits. Test pictures with 14 to 17 px text, cards covered before and after: split long lines 94 to 97 % (Lite) and 97 to 99 % (Medium), long lines read in one piece 42 to 52 % and 50 to 59 %, short lines 98 to 99 % and 99 to 99.7 %. No new hits in 1.8 GB of real text files.
- **O-COVER** (medium, privacy, since the Rust port of 2026-11-21) `198f73e6` `40d151b0`: While a screen could not be read, the replay hid only the window in front. When a small window came to the front, the page beside it was shown without bars (Optiplex: 0.6 to 4 s, for as long as the window was in front). Now the whole screen is hidden after a read that failed or took too long, until it was read. Found with a page whose read takes 45 to 60 s.
- **O-COVER, start** (medium, privacy, decided 2026-12-24) `b5cd8f71`: After a start, a display change or a restart of text recognition, the replay hid only the window in front until the first read, so private text in windows behind or beside it was readable. Now every unread screen is hidden as a whole. Simulated, black after a start: 13 s with 3 s reads, 26 s with 10 s reads, up to 3.5 min with 47 s reads.
- **O-LATE** (medium, privacy, older versions too) `a4d1a463`: When a picture held for a second try was read at last, the black was lifted although a newer page was waiting to be read. The screen stays hidden now until the newer picture was read.
- **F1** (medium, security, older versions too) `b58ac5fc` `4b9bf7eb` `e9c59499` `135bc95d`: When a step that protects BetterRecall's memory failed (access rules, exclusion from Windows crash reports, keeping the replay buffer out of the page file), only the log said so, and at the default level not even that. Now there is a notification and a banner on every page. The banner goes when the step works again, or when replays or memory isolation are turned off.
- **F2** (medium, security, older versions too) `a00b4f01`: Any program of the same Windows user could load its code into the recorder. System-wide hooks, AppInit DLLs, network add-ons and old input methods are refused now, in the recorder and the worker. This does not stop every way in; the rest needs a larger change, see the known issues.
- **B4** (medium, since 0.6.1) `f2ffadee` `6b8a54ab`: Capture rules with `text_contains` or `text_matches` never ran, `payload.text` was empty. Cause: the text was read from the store before the capture was visible there. Fix: the text goes along with the event. With the explicit-content filter on, rules that use the text wait until the image check has let the capture through; other rules run at once.
- `c2ee4ffb`: A step that ended in time could be recorded as timed out, and a retry ran it again. Cause: timers were read before results already waiting. Found through the test `long_steps`.
- **B5** (low to medium) `60d1f4b0` `87c26dac`: Import replaced all rules without a question. Fix: the dialog names changed and removed rules, variables and limits; newer rules are never overwritten.
- **B12** (low to medium) `d3d4a601`: Run times in milliseconds were read as seconds: always "just now", year 58946 in the history.
- **Key passphrase** (medium, security) `b0362714` `8cc7b1bb` `8e9ea5cc`: A key passphrase could not be set on a PC without Windows Hello, or with the unlock method Password; Save only said to unlock with Windows Hello first. Fix: Save opens a dialog for the new passphrase and checks that it is you, with Windows Hello or the unlock password. Only a key that the TPM itself refuses to give back can be saved without that check. The dialog sets the first passphrase only and never replaces one. The new key file is read back before it replaces the old one. Leaving Settings cancels the change. Limit: see "Not done or deferred".
- **Forgotten passphrase** (since 0.4.2) `d04e79e1` `4434f972`: With a key passphrase, the locked screen offered no recovery code, only wiping all data. Now it offers the code in the main window, the search window and the Recall Gate Editor, or says that none is set. The locked page scrolls in a small window, and typed codes and passphrases are cleared when the window hides or another window unlocks.
- **Old recovery code** (security) `899910e4`: A recovery code of an earlier key was accepted. If you then switched Key protection to Automatic, it could overwrite the key file, and the history no longer opened. Such a code is refused now.
- **New passphrase** (security) `d8be2bd7` `2cc52692`: After "Delete everything", or on a new install, with a key passphrase, one box took any text as the new passphrase without saying so. Now BetterRecall asks for a new passphrase, twice. A key is created only when it is certain that there is no key file and no data.
- **Empty pages after a passphrase** `e5da21c3`: After a passphrase unlock at start, Timeline, Replays and AI Ask could stay empty although the history was open. The unlock now opens the history before it answers, and a page that asked too early loads again.

### Search, replay and windows

- **B11** (high, usability; D36) `aa96cc3c` `8bd1c6fb`: The search window started a search on every key and then showed "BetterRecall is busy". Fix: a typing pause of 120 ms and one search at a time. Taken back from 0.8.0.
- **B14** (medium to high) `02c2e94d` `6f0a40e3`: Automatic recorded HEVC on a Windows that has no HEVC decoder. Fix: formats this Windows can decode come first (AV1 and HEVC before H.264 only then), and the player names the missing extension.
- **B1, B3** (medium) `8080b50a`: "Run the test" in the guide waited for a question on a hidden page; Escape in that question started the benchmark. Fix: the question is drawn over every page, and Escape backs out.
- **B6** (medium, text) `c96eb857`: The panic key card promised a delete that is off by default.
- **D-87** (high, usability, since the Rust port of 2026-11-21; found by the 0.7.0 hand check): A quarter of the PC's sound was lost, in replays and in speech recognition. Windows keeps about 30 ms of loopback sound and the capture looked every 40 ms. Fix: Windows wakes the capture for every packet, and the capture thread runs at audio priority. Lost packets: 25 % before, 0 % after, measured on two PCs (Windows 11 26100 and 29728), also under full CPU load.
- **D-92** (high, usability, found by the 0.7.0 hand check 2026-12-26): In a replay with a long quiet part, the sound track had a hole there. Players that follow the sound jumped over the whole part or stood still when you moved into it: a replay whose sound began at 1:45 started at 1:45. The file writer now puts silent sound into every quiet part, so the sound lasts as long as the picture. About 1 KB per second. Replays saved before keep the fault. File: `br-agent/src/replay/fmp4_writer.rs`.
- **D-88** (high, usability; found by the 0.7.0 hand check): AI Ask, Rule Assist and image descriptions said "Provider unreachable" for Gemini, OpenAI, Claude, OpenRouter, Groq, xAI and Mistral although the internet worked. The app checked certificates against a root list built into it, and the path Windows builds for certificates of Google Trust Services ends outside that list. Fix: the AI connection, webhooks and downloads trust the certificates that Windows trusts, as browsers do. Checked with 14 servers: 8 failed before, 0 after; self-signed, expired and wrong-name certificates are still refused.
- **D-89** (high, privacy; found by the 0.7.0 hand check): Excluded and private windows showed in the replay outside their black box while they were minimized or restored (3 to 5 frames), without any box for about 0.3 s after a second Win+D, and as a readable picture in Alt+Tab for as long as it was open. By the code, a saved screen or a monitor screenshot taken during Alt+Tab, Task View, Snap Assist or a taskbar preview could hold that picture too. Windows draws the moving window outside the bounds it reports, and the guard looked neither at windows that are not shown nor at the switcher. Fix: these windows are watched at every frame; when one changes between shown and minimized, cloaked or hidden, all screens are black for 0.5 s; while one exists on a desktop or in the taskbar, all screens are black as long as such a shell window is open and 0.5 s longer; saved screens of that time are dropped and monitor screenshots are black. A browser or Store app window that was never seen open since BetterRecall started counts as private while it is minimized. Cost per look with one such window: 8 microseconds instead of 1; without one nothing changes. Also: a window of an excluded program that opens without taking the focus gets its box when Windows reports it, not up to 0.5 s later; an excluded title in an Edge background tab counts for Alt+Tab; turning private window detection on or changing the exclusions makes minimized browser windows count as unchecked again; monitor screenshots are also black during Alt+Tab when private window detection is off; leftovers of Explorer that cannot show anything are ignored, and a shell window open for over 30 s is logged and shown in a banner that clears itself.
- **Hand check r2 1** (medium, usability): While BetterRecall was locked, the Recall Gate page said that there are no rules. Fix: it shows the unlock page like Timeline and loads the rules after the unlock; the number of rules shows only after the list has arrived.
- **Hand check r2 2** (low, text): The editor said that saving a powerful step asks for Windows Hello, also for a rule that is off. Fix: for a rule that is off it says that turning the rule on asks; the docs say the same.
- **Hand check r2 3** (low, text): Setup in Vietnamese used the wrong word for light and dark mode. Fix: "Chế độ sáng" and "Chế độ tối".
- **Hand check r2 4** (medium, usability): In the Docs panel of the editor, the horizontal scroll bar of a table taller than the panel was out of view, and Shift+wheel on the bar did nothing. Fix: the bar stays at the bottom of the panel, and the wheel works on it.

### Lite

- **F3, L7** `f3a2dd99` `762cc46c`: Setup's tour shows only what the chosen edition has.
- **F4, L3** `a8a2db1b` `7c0fefeb`: The consent page names what the installed edition keeps, the website of browser captures and the audit log.
- **F5, L4** `01a54a26` `94055147`: The protections page says when no unlock password is set and names the passphrase.
- **F6, L2** `947f5c5e` `bb39d356`: Unlock opens the set-password form when the agent says that nothing can unlock yet.
- **L1** `5fd5762e`: Switching to Full says that instant replay starts.
- **L5** `0fc950ce`: The benchmark proposes only settings that the edition has.
- **L6** `f1216321` `51c2a00e`: Search, AI Ask, What's new and the settings texts claim no sound or image tools in Lite.

### Store, models, Setup and build

- **B18** (medium) `87f5f878`: Uninstalling a model in use always failed on the Optiplex ("used by another process"). Cause: the ended worker needed 0.2 s more, and the folder was removed in one try. Fix: wait up to 5 s for the worker to end and try again for up to 5 s while files are open. Also used when old models are removed.
- `5c970410`: A purge keeps a good month file that has the log of another file next to it (review of R1).
- `1beb364a`: Setup could crash (0xc0000409) while it created a shortcut, because another thread closed COM. COM stays open now.
- **F2, F8** `899858d7` `c9eb7643`: The memory check compares the value it shows; numbers use the decimal mark of the language.
- **D-4** `966c960b` `e429e036`: Program files name no account or folder of the build PC, and the build stops when one still does. Crash addresses still resolve to function names. The public GitHub owner name stays in the trust file.
- `6dd72d63`: The licence list includes the crates in `rust/vendor` (the user interface library was missing).

### Promises that were not kept in full (2026-12-24)

Found by a check of features that contradict each other. Older versions have all four.

- **H3** (high, privacy, wording) `4ba24b2d` `b3536d7c` `274b2b9d`: The lock texts said that the history locks when BetterRecall closes, but AI apps and scripts keep reading after an automatic lock while "Keep scripts, MCP and Recall Gate working while BetterRecall locks itself" is on, which is the default. The lock line, the relock settings and the user guide now say so. Lock and the panic key stop them, as before.
- **H1** (medium, privacy) `53a05b1a`: The no-network guarantee said "On" while AI assistants (MCP) or scripts (IPC) could read the history. Both now end it and are listed as a reason with a button to their setting. A banner that was closed does not come back because of this.
- **M7** (medium, privacy) `117d2c20` `e9881df4`: With text recognition switched off, no page said that card numbers and other private text are saved readable. A banner says it now. It can be closed, and stays closed through a pause.
- **H4** (medium, security) `432ad613`: `gate_get` gives an AI client the whole rule, with passwords and tokens in it. The row of the tool says so, and each read is in the audit log with the client and the rule name.
- (low, accessibility) `0e8e6bda`: A greyed-out switch is reported as disabled to accessibility tools.

### Image filter and screens you can already see (2026-12-25)

- **D-48** (medium, data) `6f8a963b`: The explicit-content filter deleted screens that were already visible, without a word, after a change from Lite to Full, after a change of a search or image model, and when a visible screen had to be prepared for search again. Now it only checks screens that are still hidden. User decision; it replaces X-Q10 of 0.4.6.
- (low, privacy) `873e1430`: A filter that is turned on or made stricter while screens are processed counts for each screen that is not visible yet.

### What's new window (2026-12-27)

- (D-106) "What's new" on Home and in Settings > About opens a window with the last 11 releases and their most important changes, instead of the full release notes. It opens once after an update (`ui.whatsNewSeen`). Taken over from 0.8.0. The release notes start with a short list; the full text is folded below it. The page of a release starts with a banner (from 0.7.0 on, in a dark and a light version) and Highlights, and every section has an icon. "View on GitHub" opens the release on GitHub. Links in the texts work. The list shows the version first and the full date below it.
- The pictures in the window are made smaller with smoothing first. Before, thin lines of the banner, such as the edge of a box, disappeared in a small window.
- The window also opens while BetterRecall is locked or a benchmark runs. Before, it waited for both without a word, so it seemed to be missing after an update.

### Hand check, round 3 (2026-12-27)

- **D-3** (security): Changing the unlock method between Windows Hello and password needs Windows Hello or the password now, and an edit of `security.unlockMethod` in `settings.json` is undone. Taken over from 0.7.1 (`a1291763`, `4d29cbfa`); the other four settings of D-3 stay in 0.7.1.
- (low) Settings > Models names BetterRecall Embedding 1.1 before it is installed too. It said 1.0.

## Tests and harness

- Hand-check builds (`build_installer.py --handcheck`): own key, "Evaluation Build Only" in the name, no updates. Ported from 0.7.1. A release does not accept that key.
- Crashed test programs are reported as crashed `7ae167a3`; race fixes in tests: `931d7219` `fda6c9a8` `fbb9bbff`.
- Conformance harness raced on worker start (`wait_for_worker_warm` returned on device "starting") and on agent exit (UI driver killed with exit 0, next call panicked); now waits for a real device and respawns the driver once. `7fa02cd`
- Fixtures follow the merged Settings and MCP tools. `7d3f616`
- Release prep: workspace clippy with `-D warnings` clean (22 lints in 0.7.0 code, incl. the 2 old br-installer warnings: unused `ControlKind`, needless `mut`).
- `caller_timeout_does_not_cancel_a_slow_worker_start` failed under full-suite load (passed alone); fake slow hello widened 1 s -> 3 s.

## Not done or deferred

- s17: interpreter prompt wording and per-script pinning exist; the separate notification switch for caller prompts is not in the notifications catalog (caller notices go under Recall Gate).
- s20: showing BetterRecall state to Home Assistant as entities (optional in the plan) is not built.
- s23: the catalog has no separate switches for MCP approvals or update available.
- Low findings of sweep 22, the rule text in a temp file after a crash and a rule save during Delete everything: fixed in 0.7.1 (`docs\v0.7.1-plan.md` section 3).
- Left for 0.7.1: B2, B7 to B10, B13, B15, F1, F9 to F18.
- B16 (the worker in Lite uses more than its own limit of 1 GB): open.
- **B19** (low to medium): with a backlog on a slow PC, the query of a search by meaning times out behind other work. The search window says "try again in a few seconds" but does not repeat the search. Fix planned for 0.7.1.
- Recall Gate built-in docs (`docs/recall-gate/*.md`) are English only.
- Key passphrase, limit: on a PC with neither Windows Hello nor an unlock password nothing can check who sets a passphrase. Anyone at the unlocked PC can set one and shut the owner out. An unlock password prevents it; a recovery code still opens the history.

## Checked

- Sweep 20 findings confirmed by reading the code; no tester run.
- Final code commit: `873e1430`. It adds the two filter changes above to `b340d745`, which added the promise texts, the no-network guarantee (H1, H3, M7, H4) and hand-check builds to `135bc95d`, which added the memory protection alerts and the block of foreign extensions (F1, F2) to `bf665617`, which added card numbers that lost a digit and the cover of unread screens (O-LOST, O-COVER, O-LATE, also after a start) to `8a275fa1`, which added long lines, the black bar and long dashes (O-WIDE, O-BAR, O-DASH) to `f5307419`, which added the new passphrase that is asked twice and the pages that load after a passphrase unlock to `f52ac161`, which added the recovery code on the locked screen and the refused code of an earlier key to `8e9ea5cc`, which added the key passphrase without Windows Hello to `a528c62d`, which added B21 and B22 to `4ff3baf4`. After it only docs changed.
- Full run at `873e1430`: 2760 passed, 0 failed, 23 ignored; clippy clean; conformance 44 passed, 0 failed.
- Before, at `b340d745`: 2758 passed, 0 failed, 23 ignored; clippy clean; conformance 44 passed, 0 failed.
- Before, at `135bc95d`: 2745 passed, 0 failed, 23 ignored; clippy clean; conformance 44 passed, 0 failed. Before, at `f5307419`: 2731 passed, 0 failed. No user name found in the programs built at `f5307419`.
- Optiplex, first pass with `1beb364a`: install, onboarding, capture, private windows and exclusions in replays, pause across a restart, outside callers, webhook alerts, screenshots out, panic key, MCP, themes and AI Ask with a local server passed. Second pass with `616e44de`: B1, B3, B4, B5, B6, B11, B12, B14 and B17 passed; that a rule waits for the image check (B4) was not shown separately. B18 was not run again with its fix. B19 was found in this pass.
- Optiplex, `a528c62d`: B21 passed in 13 of 13 starts with the page in front (5 of 8 failed before). B22 passed with both kinds of protected window; no screen was saved while one was visible. Captures, Timeline, search, saving, exporting and playing a replay passed. Agent CPU as before. Not checked: B22 with a second monitor, and Lite with this build.
- Optiplex, `c76f1539` (code of `f52ac161`): update with 546 captures kept, passphrase, recovery code in the main window, search window and Recall Gate Editor (also at the smallest size, English and German), an old code refused, 5 of 5 starts without a readable replay picture, replay saved and exported, search, Timeline, CPU as before, fresh install and uninstall passed. Not checked: leaving Settings while Windows Hello is open (no Windows Hello on that PC), the German search window at its smallest size.
- Optiplex, `f5307419`: update from `c76f1539` with captures and settings kept; after a passphrase unlock Timeline, Replays, AI Ask and the search window show their content at once; Delete everything three times and a folder without a key ask for the new passphrase twice in all three windows, short or different texts are refused and make no key file; recovery code after a restart; 5 of 5 starts without a readable replay picture; capture, search and one saved replay passed.
- Optiplex, `8a275fa1` to `b5cd8f71` (code of `bf665617`): updates with all captures and settings kept; long lines, light and dark: 14 and 17 px text covered in the saved picture and the replay, 12 px partly, 9 and 10 px mostly not; leak starts 10 of 10 without readable text, 5 of them with a secrets page behind the front window; replay black for 15.6 to 17.0 s after a start; a window in front of an unread page leaves the whole screen black (3 of 3); a late read of an older page does not show the newer one; an excluded app open at the start keeps the screen black until 3.8 s after it is closed. Not proven: a second window right after the first. A page whose read takes 55 s stayed black for up to 126 s.
- Optiplex, `135bc95d`: update with 398 captures and settings kept, 30 minutes without a new banner or log error, hotkeys, tray, notification click, typing with a Korean input method in the app and in a program started by Recall Gate, private Chrome window and password boxes hidden, replay with Intel encoder and system sound, screen black after a start (13.9 s). A page opened during the first read after a start was readable for about 4 s in 2 of 3 runs, see the known issues. Not tested: Vietnamese Telex, microphone, Windows Hello.
- Not tested by hand: the checks in `docs\v0.7.0-plan.md` section 25.
- Setup upgrade mode, Full/Lite switch and downgrade refusal: not hand-tested yet. The new Setup pages: hand test round 2.
- Not checked: see "Not checked by hand" in the release notes. The installer built on GitHub was installed fresh, upgraded from 0.6.1 and uninstalled on a second PC, without errors.
