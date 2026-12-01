# BetterRecall 0.4.3-beta: changelog (fixes and problems)

Covers commits `main..v043` (0.4.2-Prerelease.hotfix1 to 0.4.3-beta). Sources: commit log, sweep 10 (merged findings and sandbox retests), sweep 11 (sandbox U-list and Part C), sweep 12 (Claude sweepers Ac, Bc, Cc, Dc, Ec, Fc; Gemini sweepers C, D) and the sweep 12 sandbox pass.

ID key:
- **Sweep 10** `M`/`L` = merged findings; `N1`, `N2`, `R1` = found in the sweep 10 retests; `L(A8)` = source finding A8.
- **Sweep 11** `U`/`B` = sandbox UI and animation problems; `C` = Part C fix checks.
- **Sweep 12** `Ac`..`Fc` = Claude sweepers; `C1`..`C3`, `D1`..`D16` = Gemini sweepers (checked and renumbered by the Claude sweepers).
- **Backlog** = 0.4.3 backlog item with no sweep ID.

Status is "fixed" unless an entry says otherwise. "Sandbox" notes come from the sweep 10, 11 and 12 sandbox passes.

## Agent/capture

- **Sweep 10 M1** (high). Symptom: after Lite to Full (or Setup `/edition=full` over Lite), every capture failed for good. Cause: the edition was saved before the Full models were downloaded, so the worker could not embed images; no free-space check. Fix: Lite to Full screens wait for the image model. Commit `90aa342`.
- **Sweep 10 M2** (high). Symptom: in Lite, a screen with no OCR text was marked failed and vanished, and an upgrade to Full did not bring it back. Fix: textless Lite screens are kept without a vector. Commit `90aa342`.
- **Sweep 10 N2** (medium). Symptom: textless Lite rows were never image-embedded after Lite to Full. Fix: those screens keep their keyframe so Full can re-embed them. Commit `283a808`.
- **Sweep 10 R1** (N2 follow-up). Symptom: N2 still seen on the same-embedder path. Fix: in Full, screens Lite stored without a vector are queued for the image model at store open and after a switch to Full. Commits `453cd67`, `68e8ef3` (log wording). Sandbox: fixed, no queue loop in Lite.
- **Sweep 10 M3** (high). Symptom: panic did not pause capture. Fix: panic pauses capture until unlock. Commit `90aa342`.
- **Sweep 12 Cc3** (medium; Gemini C3). Symptom: with `security.requireUnlock` off, unlocking after panic left capture paused for good. Cause: the early `unlock` return for `!require_unlock` skipped clearing the `panic` pause reason. Fix: unlock without require_unlock clears the panic pause. Commit `34a400d`.
- **Sweep 12 Bc2** (low). Symptom: a lock-only panic could still store one frame taken just after the press. Cause: panic cleared the queues before it set the pause, and never cleared each output's pending keyframe request or staged grab. Fix: the pause is set first and each output's queued request and staged grab are dropped (panic epoch). Commit `f88a64a`.
- **Sweep 12 Bc1** (medium). Symptom: panic, lock, pause and hotkeys could stall up to about 7 s. Cause: the replay-audio WASAPI open/stop ran under the `CaptureService.audio` mutex on the message thread and the capture tick. Fix: replay audio restart runs outside the audio lock. Commit `34a400d`.
- **Sweep 12 Bc3** (medium). Symptom: on Intel AV1 (oneVPL), a replay bitrate above 21,845 kbps gave a far lower target (and a panic in debug builds). Cause: `u16` arithmetic in the target bitrate wrapped. Fix (commit wording): "AV1 keyframe math". Commit `34a400d`. Not tested on hardware.
- **Sweep 12 Bc4** (low). Symptom: the live encoder order and the bench recommender disagreed on "integrated GPU" for adapters reporting 512-1024 MB, so a recommendation could keep the dGPU awake. Cause: two different thresholds. Fix: one rule (<= 1 GB dedicated) for both. Commit `f88a64a`.
- **Backlog** (0.4.2 hotfix follow-up). Symptom: a black 1204x732 box in screen shares. Cause: hiding a GPUI window drops its display affinity to none, and the settings path cleared the exclusion on hidden windows; the settings callback also targeted the wrong window. Fix: hidden windows keep `WDA_EXCLUDEFROMCAPTURE` until right before showing; exclusion re-asserted after an async hide; settings callback applies to its own window; hotfix1's hide/re-show refresh dropped. Commit `cd45ec0`. Sandbox (item 21): fixed with GDI and PrintWindow; WGC not checkable.
- **Sandbox V14** (open). After an agent restart in the sandbox, "duplication on output 0 lost" every 15 s while the UI says Capturing; may be sandbox-only. See V-list.

## Core/storage/crypto

- **Sweep 12 Cc1 / Dc1** (high; Gemini C1, D1). Symptom: a Windows Hello unlock was undone at once with the default `backgroundRelockMin = 0`. Cause: the Hello prompt took the foreground, br-ui reported `presence background` behind the unlock call, and the agent's gate never reopens on `foreground`. Fix: 10 s unlock grace after a Hello unlock. Commit `34a400d`. Sandbox: fixed with a password stand-in; Hello itself not testable.
- **Sweep 12 Ac1** (medium). Symptom: the default instant background relock aborted long UI work: exports failed, a finished replay export was deleted, a streaming chat answer stopped. Fix: relock waits for running UI exports and chat (`ui_busy` hold). Commit `34a400d`. Sandbox: fixed for a short export only.
- **Sweep 12 Ac4** (medium). Symptom: chat questions, cited capture text and screenshots for a "local" AI endpoint could go plain-text to an HTTP proxy while the UI said they stay on this PC. Cause: ureq takes the proxy from environment variables and `build_agent` did not disable it. Fix: loopback local-AI endpoints bypass the system proxy. Commit `34a400d`.
- **Sweep 10 L1** (low). Symptom: `inference.edition` was not guarded while locked; `models download lite` had no lock check. Fix: edition guarded while locked. Commit `3c7ee44`.
- **Sweep 10 L3** (low). Symptom: both Bypass switches in one patch wrote only one audit line. Fix: both audit lines written. Commits `3c7ee44`, `283a808` (test).
- **Sweep 10 L5** (low). Symptom: in-app chat offered `get_transcript` in Lite. Fix: no transcript tool in Lite chat. Commits `3c7ee44`, `283a808` (test).
- **Feature** UI relock timers (`security.foregroundRelockMin`, `security.backgroundRelockMin`), `presence` verb, separate pipe unlock window. Commit `88e8163`.
- **Feature** `password setup` and `password reset` agent verbs (first password with no Hello; Forgot password with Hello or recovery code). Commit `17d36d9`. Sandbox (item 22): fixed.

## MCP

- **Sweep 10 M4** (high). Symptom: one MCP tool switch reset all the others. Cause: the settings merge replaced the whole `mcp.tools` map (the mock merged deeper and hid it). Fix: tool switches merge. Commit `099a624`.
- **Sweep 10 M5** (high). Symptom: an MCP call waiting on the approval prompt still ran after Lock or panic; the prompt blocked the server up to 60 s and ran even if the client gave up. Fix: approvals are void across a lock. Commit `099a624`.
- **Sweep 10 M8** (medium). Symptom: the `change_settings` prompt did not say what changes, and allowed stopping capture via monitors, mic on, and thinning 0 to 1 (deletion). Fix: the prompt lists the changes and the tool is limited to more-private changes. Commit `099a624`.
- **Sweep 10 M9** (medium). Symptom: 15-minute image grants survived the panic hotkey, tray Panic, lock hotkey, Win+L and auto-lock. Fix: grants end on every lock. Commit `099a624`.
- **Sweep 12 Cc2 / Ac3** (high; Gemini C2). Symptom: the pipe unlock window (`unlockTimeoutMin`) running out did not end 15-minute image grants or cancel pipe work (M9 regressed by 0.4.3). Cause: status `locked` became the UI side; the status dedup key ignored the pipe state, so no listener ran at pipe expiry. Fix: the pipe timeout acts on the open-to-locked transition. Commit `34a400d`. Sandbox: fixed.
- **Sweep 10 M10** (medium). Symptom: MCP client identity was signer plus file name only, so node/python/cmd/powershell clients shared it; the parent PID can be spoofed. Fix: script hosts get no standing grants (`099a624`); each script under a host (node, python, cmd, powershell and similar) is its own client, identified by the host path plus the script from its command line, with no identity (prompt every time) when the script cannot be read; a parent process counts only when it opens, its program matches and it started before the child (`4d5670f`). Stored "Always" approvals for script-host clients no longer match and are asked again once. Signed apps keep signer + file name so updates into versioned folders keep their approvals.
- **Sweep 10 L2** (low). Symptom: "Allow for 15 minutes" offered to unknown or unverified clients and did nothing. Fix: not offered to them. Commit `099a624`.
- **Sweep 10 L4** (low). Symptom: `mcp-approvals` listed approvals while locked. Fix: approvals list locked. Commit `3c7ee44`.
- **Sweep 10 L18** (low). Symptom: an MCP pause span outlived an agent restart. Fix: stale MCP pause spans ended at start. Commit `658e9f7`.
- **Sweep 10 L20** (low). Symptom: full-size MCP image replies were not capped (16 MiB pipe). Fix: image replies capped. Commits `658e9f7`, `283a808` (test).
- **Sweep 11 C3**. Symptom: Lock while a `change_settings` prompt was open. Fix: the prompt closes itself and the reply says BetterRecall was locked. Commit `a5040fc`. Sandbox: fixed.
- **Sweep 11 C5**. Symptom: tool switched off while its prompt was open. Fix: the prompt closes and the reply says the tool was turned off. Commit `a5040fc`. Sandbox: fixed.
- **Sweep 11 C4 / Sweep 12 Fc3**. Symptom: a client killed while its prompt was open left the prompt up until the 60 s auto-deny and blocked the next client. Cause (sweep 11): the relay noticed client EOF only after its in-flight call returned. Fc3 (low): the first C4 fix exited the server 0.5 s after stdin closed, so a client that sends one request and closes its input got no answer. Fix: the MCP server exits 2 s after its client is gone; pipe `peer_gone`. Commit `34a400d`. Sandbox (item 1): prompt closed 2.1 s after the kill; half-close reply arrived.
- **Sweep 12 Ac2** (medium). Symptom: a queued second `change_settings` call could cut `retention.days` while its prompt showed an increase. Cause: the patch and prompt text were checked against a snapshot taken before the prompt. Fix: `change_settings` re-validated after approval. Commit `34a400d`. Sandbox: fixed.
- **Sweep 12 Fc1** (medium). Symptom: with `ipc.requireUnlocked` off, MCP clients kept reading the history after Lock, panic and the MCP `lock` tool. Cause: `unlocked_for` returned true for non-UI pipes before checking the gate. Fix: MCP refused after Lock even with `requireUnlocked` off. Commit `34a400d`. Sandbox: fixed.
- **Sweep 12 Fc2** (medium). Symptom: any program could get a shared "BetterRecall MCP" identity, and its "Always" or "15 minutes" grants, by starting a copy of `betterrecall-mcp.exe`. Cause: the agent skipped a relay parent only on an exact path match with the installed copy. Fix: a copied relay exe is shown as a copy and not trusted by name. Commit `34a400d`. Sandbox: fixed (Allow once / Deny only).
- **Sweep 12 Fc5** (low). Symptom: an idle MCP session wrote one "connect" audit row every minute. Cause: the 5 s `tools` poll opened a new pipe connection each time. Fix: the idle poll is not audited; connects are audited at the first other verb. Commit `f88a64a`. Sandbox: fixed.
- **Sweep 12 Fc4** (low). Symptom: after a relay restart (for example an update), prompts show the client as "betterrecall-relay" and the tool list stops updating. Fix: after a server restart the relay replays the client's own `initialize` (keeping its name) and asks the client to list tools again. Commit `3ebd3f2`.
- **Sweep 12 Fc6** (low). Symptom: `capture_app_now` sends a fresh capture that never went through the NSFW filter. Fix: with the explicit-image filter on, the capture runs the worker's NSFW check (same thresholds as stored captures) before anything is sent; a hit or a check that cannot run refuses. Commit `5c7ab5e`.

## Worker/models

- **Sweep 10 N1** (high). Symptom: an offline Full to Lite switch deleted the Full models. Fix: a switch to Lite deletes nothing until the whole Lite set is in. Commit `283a808`. Sandbox: fixed.
- **Sweep 10 M13** (medium). Symptom: `ocr retry` ignored `ocr.engine` and Lite (asked for NER); the Models page offered out-of-edition models. Fix: OCR retry follows the engine and Lite; Lite refuses out-of-edition model downloads. Commit `2d53fdf`.
- **Sweep 10 L10** (low). Symptom: the edition prune raced a worker restart. Fix: the prune holds the worker stopped and takes the models-folder lock. Commits `283a808`, `a24aa86` (test).
- **Sweep 12 Cc4** (low). Symptom: an edition prune could run with the worker up when a worker start took over 30 s. Cause: the start thread published its connection without checking `holds`. Fix: a start that ends while a prune holds the worker is disposed. Commit `f88a64a`.
- **Sweep 10 L11** (low). Symptom: deleting the models lock file reopened the two-writer race. Fix: lock file kept. Commits `658e9f7`, `283a808` (test).
- **Sweep 10 L12** (low). Symptom: one bad Content-Range turned off Range; model progress overshot. Fix: one bad Content-Range keeps resume; progress never overshoots. Commits `09d4c6e`, `283a808` (test).
- **Sweep 10 L13** (low). Symptom: the Lite embedder was shown as a raw id. Fix: shown by name. Commit `2d53fdf`.
- **Sweep 10 L14** (low). Symptom: slow links reconnected every 30 s and re-hashed the `.part` each time. Fix: lower throughput floor until the link proves fast (`09d4c6e`); the `.part` hash is kept across reconnects (`a5040fc`). Sandbox (sweep 11 C14): fixed; no hash-once test.
- **Sweep 11 C8**. Symptom: the Models list was stale after an edition prune. Fix: "done" is sent after the prune. Commit `a5040fc`. Sandbox: fixed.
- **Sweep 11 C12**. Symptom: an offline or cancelled download left an empty component folder. Fix: no empty folder. Commit `a5040fc`. Sandbox: fixed.
- **Sweep 11 C13** (feature check). Per-model Uninstall: `models remove <id>` deletes one installed or partial component with the worker held and the models folder locked; refused while a download runs. Commit `9a5943c`. Sandbox: fixed.
- **Sweep 11 U10** (medium). Symptom: a model prune or uninstall paused the worker and raised false "Text recognition is failing" and "Replay cannot check screen text" banners. Fix: the OCR health warning is skipped while models are removed. Commit `34a400d`.
- **Backlog**: `ocr retry` pipe verb and Retry on the OCR / replay-text / NER banners. Commit `23b6c48`.
- **0.4.3-beta: per-PC model files** (feature). `models-catalog.json` tags each graph of EmbeddingGemma 2 and SigLIP 2 with its backend (`openvino` or `onnx`), same Hugging Face revision. `<models>\selection.json` says which files belong on this PC; every download follows it. Setup writes it from the stage 1 probe: OpenVINO graphs when it sees an Intel CPU, GPU or NPU, ONNX graphs when it sees none or a GPU from another vendor. Commit `aa6adb8`. Sandbox: selection written (Intel CPU with an AMD GPU: both backends).
- **0.4.3-beta: two-phase NPU fallback** (feature). SigLIP 2 is left out without an Intel NPU. On an NPU PC Setup downloads it only when the stage 2 benchmark (`--bench-once`) rejects EmbeddingGemma 2 on the NPU. Commit `aa6adb8`. Not tested on an NPU (the sandbox has none).
- **0.4.3-beta: post-benchmark pruning** (feature). After a benchmark, and at agent start, the agent removes SigLIP 2 when the benchmark did not choose it, and the NSFW precision and OCR scripts the worker did not load (`cache\models-used.json`). It holds the worker stopped and takes the models lock, as the edition prune does. Commit `aa6adb8`. Unit and agent tests only (no models in the sandbox).
- **0.4.3-beta: models of earlier versions removed** (feature). At agent start, component folders the catalog no longer lists (only those with a `manifest.json`) and files inside listed components that it does not name are deleted; a `.part` of a listed file stays for resume. Commit `aa6adb8`. Sandbox: an old folder and an old graph removed, an unrelated folder kept.
- **0.4.3-beta: files needed on demand** (feature). The worker no longer treats a file left out on this PC as a broken install. When it wants one (another backend after a failover, a pruned precision, an OCR script for a new language, SigLIP 2 after an NPU failure) it records it in `cache\models-needed.json`. Home and Settings > Models then show "Model files needed on this PC" with the size; nothing is downloaded until Download is clicked (`models download needed`). Commits `aa6adb8`, `e9f03b8`. Sandbox: banner on Home and Models; Download offline shows "No internet connection" and keeps the list (the first build dropped it: fixed in `e9f03b8`).

## UI

- **Sweep 10 M6** (high). Symptom: the recovery code's Copy button went to clipboard history and the cloud clipboard. Fix: kept out of clipboard history. Commit `2d53fdf`.
- **Sweep 10 M11** (medium). Symptom: the UI settings cache missed agent-side changes (Bypass after a panic, mic changed via MCP/CLI). Fix: the UI refetches settings after lock/unlock. Commit `2d53fdf`.
- **Sweep 12 Dc8** (medium; Gemini D10). Symptom: settings changed by MCP or the CLI while the UI was unlocked never reached the UI cache (M11 covered lock changes only). Fix: settings re-fetch. Commit `86e9aac`. Sandbox: fixed (refresh on the next return to the window).
- **Sweep 10 M12** (medium). Symptom: in Lite, the Home switches (replay, audio, explicit filter) were not gated. Fix: Home gates Lite features. Commit `2d53fdf`.
- **Sweep 10 L6** (low). Symptom: McpView and OsIntegrityView made pipe calls on the GPUI thread at startup; UI start waited about 7 s with the agent stopped. Fix: no pipe calls in page constructors (`da5549b`); after one full connect wait finds no agent, connects try once for 3 s (`283a808`). Sandbox: fixed.
- **Sweep 10 L7** (low). Symptom: the Bypass dialog was a dead end with no Hello and no password. Fix: the dialog explains the missing password. Commit `da5549b`.
- **Sweep 10 L8** (low). Symptom: the Update page `checking` state was never set (parallel checks). Fix: one update check at a time. Commit `da5549b`.
- **Sweep 10 L9** (low). Symptom: the hide-exclusion thread could race a re-show and gave up after 1 s. Fix: the hide exclusion stops on re-show. Commit `da5549b`.
- **Sweep 12 Dc2** (medium). Symptom: any save dialog br-ui opened counted as leaving BetterRecall; with instant background relock the history locked while the user picked a file and the save was dropped (replays could not be played). Fix: an in-process dialog in front does not count as leaving. Commit `86e9aac`. Sandbox: fixed.
- **Sweep 12 Dc3** (medium; Gemini D2). Symptom: Danger zone "Delete everything" escape hatch rejected the usual no-Hello errors. Cause: `purge_all` fell through only for 2 of the 4 no-unlock-method errors. Fix: falls through on all four. Commit `86e9aac`. Sandbox: blocked (precondition unreachable); code fix present.
- **Sweep 12 Dc4** (low). Symptom: launcher search results arriving after a lock were kept in memory. Cause: `drop_data` did not bump `search_seq`. Fix: lock/hide discards late searches. Commit `86e9aac`.
- **Sweep 12 Dc5** (medium; Gemini D4). Symptom: Settings "Browse" wrote a made-up `C:\Users\you\...` path in the real app. Fix: a real folder picker. Commit `86e9aac`. Sandbox: fixed.
- **Sweep 12 Dc6 / Sweep 11 U8** (medium; Gemini D6). Symptom: the locked launcher still showed the last search text, also after panic. Fix: cleared on lock and panic. Commit `86e9aac`. Sandbox: fixed.
- **Sweep 12 Dc7** (medium; Gemini D8). Symptom: the status bar Resume stayed enabled during the panic pause and sent `pause` (sweep 11 C9 fixed Home only). Fix: Resume greyed during the panic pause. Commit `86e9aac`. Sandbox: fixed.
- **Sweep 12 Dc9** (medium; Gemini D9). Symptom: password Save and the Settings view constructor made blocking pipe calls on the GPUI thread; the GPU list was never refreshed after a benchmark. Fix: off-thread password save. Commit `86e9aac`. Sandbox: blocked (needs a full benchmark and a long export).
- **Sweep 12 Dc10** (medium; Gemini D11). Symptom: About > Copy diagnostics copied fixed mock text; Support opened a placeholder URL. Fix: real diagnostics; Support button removed. Commit `86e9aac`. Sandbox: fixed, but the Warnings line can be wrong (V12).
- **Sweep 12 Dc11** (medium; Gemini D12). Symptom: the Timeline delete dialog reused the 30-second purge token, so a slow confirm failed. Fix: fresh token at confirm. Commit `86e9aac`. Sandbox: fixed (delete after 63 s).
- **Sweep 12 Dc12** (low; Gemini D3). Symptom: a stale agent PID was re-watched after an agent restart and fired a false `AgentExited`. Fix in `86e9aac` (Dc3-Dc17 range). Sandbox: blocked (unit-level).
- **Sweep 12 Dc13** (low; Gemini D5). Symptom: the capture-exclusion helper thread of the hidden launcher was cancelled by the main window's show on `ConsentNeeded`, so the hidden launcher lost its exclusion. Cause: one global `SHOW_GENERATION` counter. Fix in `86e9aac`. Sandbox: partly fixed; on a fresh install's first start the hidden launcher sat at `WDA_NONE` for 28 s. Cause of the rest: the helper stopped when any window was shown. Fix: a show counter per window, the helper waits up to 10 s, and the launcher is excluded at creation (before settings load the default is excluded). Commit `48bf630`.
- **Sweep 12 Dc14** (low; Gemini D7). Symptom: the Bypass dialog matched raw wire errors against friendly text, so the password fallback never showed. Fix in `86e9aac`. Sandbox: blocked (unit-level); visible effect covered by U14.
- **Sweep 12 Dc15** (low; Gemini D13). Symptom: Lite gating gaps: onboarding Names/Addresses clickable, launcher Replays link shown. Fix: Lite gating. Commit `86e9aac`. Sandbox: fixed (mock).
- **Sweep 12 Dc16** (low; Gemini D15). Symptom: toggle knob and nav pill animations jumped to the end on frame 2. Fix in `86e9aac`. Sandbox: not run.
- **Sweep 12 Dc17** (low; Gemini D16). Symptom: two 16 ms player loops ran for the whole UI lifetime. Fix: idle player tick. Commit `86e9aac`. Sandbox: fixed (16 ms CPU over 60 s idle).
- **Sweep 12 D14** (Gemini). Streams not linked to shutdown: checked by Dc and dropped (no user effect).
- **Sweep 11 C1**. Symptom: Ctrl+S did not save Settings. Fix: Ctrl+S saves. Commit `a5040fc`. Sandbox: fixed.
- **Sweep 11 C2**. Symptom: toggle switch focus ring covered the label. Fix: ring drawn inside its row. Commit `a5040fc`. Sandbox: fixed (ring tight on the track, U32).
- **Sweep 11 C6**. Symptom: the edition card's locked-store error stayed after unlock. Fix: clears on unlock. Commit `a5040fc`. Sandbox: fixed.
- **Sweep 11 C7**. Symptom: Home showed a Replays tile in Lite. Fix: removed in Lite. Commit `a5040fc`. Sandbox: fixed.
- **Sweep 11 C9**. Symptom: the Home Pause button stayed active during the panic pause. Fix: reads Resume, disabled. Commit `a5040fc`. Sandbox: fixed.
- **Sweep 11 C10**. Symptom: the Bypass dialog showed a Hello line when neither Hello nor a password could confirm. Fix: no Hello line in that case. Commit `a5040fc`. Sandbox: fixed after the first Turn on (U14 for first open).
- **Sweep 11 C11**. Symptom: the MCP page kept cached approvals after lock. Fix: dropped on lock. Commit `a5040fc`. Sandbox: fixed.
- **Sweep 11 U1** (high). Symptom: dark theme on a light-Windows PC rendered a washed-out grey backdrop with unreadable nav labels and title bar. Fix: window frame and Mica follow the app theme. Commit `86e9aac`. Sandbox: fixed.
- **Sweep 11 U2** (high). Symptom: MCP, About and Help unreachable from the nav; the Home MCP chevron opened Settings > IPC. Fix: added to the nav (`86e9aac`); Benchmark, Help and About later moved into Settings (`c3a2202`). Sandbox: fixed (items 3, 23).
- **Sweep 11 U3 / B5** (medium). Symptom: row and hamburger hover flashed solid black. Cause: hover transition from a transparent brush. Fix: no black flash. Commit `86e9aac`. Sandbox: fixed for nav; Replays rows not burst-tested.
- **Sweep 11 U5** (medium). Symptom: the approvals list was empty when MCP was the start page. Commit `86e9aac`. Sandbox: fixed.
- **Sweep 11 U6** (medium). Symptom: the dialog grey-out did not cover the status bar; Pause worked behind a dialog. Commit `86e9aac`. Sandbox: fixed (nav pane still undimmed, V5).
- **Sweep 11 U7** (medium). Symptom: dialogs did not focus their text box; typing right after open was lost. Commit `86e9aac`. Sandbox: fixed.
- **Sweep 11 U9** (medium). Symptom: the launcher spinner kept spinning after results; "Type what you remember" shown during a search. Commit `86e9aac`. Sandbox: fixed.
- **Sweep 11 U11** (medium). Symptom: dismissed banners came back on every page change. Commit `86e9aac` (with `23b6c48` closable banners). Sandbox: fixed.
- **Sweep 11 U12 / U21** (medium / low). Symptom: Close button stayed red after hide/show; hover stuck after the mouse left the window. Fix: stale hover and red Close cleared. Commit `86e9aac`. Sandbox: fixed.
- **Sweep 11 U14** (low). Symptom: the Bypass dialog showed "Windows Hello confirms it is you." on first open on a no-Hello PC. Commit `86e9aac`. Sandbox: fixed (stale text right after Remove password, V11).
- **Sweep 11 U15** (low). Symptom: the Unlock method dropdown offered Windows Hello while Hello was unavailable. Commit `86e9aac`. Sandbox: fixed (offered only while it is the current value).
- **Sweep 11 U16** (low). Symptom: garbled recovery text "A recovery code can: keep it somewhere safe". Listed in `86e9aac` (U14-U19 range); sandbox: still there (V21).
- **Sweep 11 U17** (low). Symptom: password dialogs said "switch back to Windows Hello" on a PC with no Hello. Fix: dialogs (`86e9aac`); lock-screen "less secure" caption only when Hello exists (`17d36d9`). Sandbox: partly fixed; Settings warning and Remove password still name Hello (V2). Fix: no Hello wording anywhere on a PC without Hello, and the password can be removed there (`8f057d5`, `159fd02`); the Consent page names the real unlock method (`9b2dcaa`).
- **Sweep 11 U18** (low). Symptom: "Set the password below before choosing it" stayed after the password was set. Commit `86e9aac`. Sandbox: fixed.
- **Sweep 11 U19** (low). Symptom: "Settings saved." stayed while a new unsaved change existed. Commit `86e9aac`. Sandbox: fixed.
- **Sweep 11 U23** (low). Symptom: `--page settings:osIntegrity` opened Appearance (id case). Commit `86e9aac`. Sandbox: fixed.
- **Sweep 11 U24** (low). Symptom: OS Integrity "Last check" showed raw ISO UTC time with ms; switch row layout differed. Fix: local time (`86e9aac`). Sandbox: time fixed; layout still differs (V19).
- **Sweep 11 U28 / U31** (low / cosmetic). Symptom: consent content in a narrow column; "More in Settings" placed at a different x per card. Fix: `c595833` (consent width, left-aligned link). Sandbox: link fixed; onboarding card width still differs (V34).
- **Sweep 11 U20, U22, U26, U30, U33, B1**. Dropdown popup ~140 px below its control (now V7); launcher Tab stops with no visible focus; Ask query stays in the top box; nav pane fades instead of sliding; dialog close has no fade; dialog rise distance and page change from a blank frame. Fixes: U20 with V7 (`fa45a3a`); U22 focus rings and U26 Ask takes the query (`528a78e`); U30 overlay pane slides in, U33 dialog smoke fades out on close, B1 visible 16 px dialog rise and pages enter from 40% opacity, never a blank frame (`60b299c`). Limits: the dialog box itself still closes without a fade, and a page change is not a true crossfade.
- **Sweep 11 U13, U25, U27, U29, U32**. "Found settings" card text for an unrelated query; OCR detail one token per line with tofu glyphs (now V22); two stacked banners push Home down; minimum width 656 px; focus ring tight on the switch track. Fixes: U13 old results dim while a new query searches (`528a78e`); U25 with V22 (`78601f7`) and one status line (`528a78e`); U27 with V6, banner stack capped (`6af2ddf`); U29 minimum width 500 px, settings rows stack their control below 641 px (`6f1de45`); U32 with V18 (`9547ee3`).
- **Sweep 11 U34** (low). Symptom: installer Finish not exposed to UI Automation as a button. Fix: Finish labelled, enabled and the default tab stop on end pages; the dead Back arrow is hidden (`84fe146`). Sandbox recheck: Finish is labelled, enabled and focusable, but UI Automation still reports every wizard control as a pane without Invoke.
- **Backlog**: closable banners (error ones too), compact 32 px saved bar, `--mock-ocr`. Commit `23b6c48`.
- **Backlog**: animations (`motion.rs`, WinUI timings, reduced motion). Commit `cfdd8c9`. Sandbox (sweep 11 Part B): pass with the gaps listed under U3, U30, U33, B1; window show/hide animation and 120 Hz pacing not observable.
- **Backlog**: filler lines removed from UI copy; onboarding, What's new and consent buttons at the window edges. Commits `23592aa`, `c595833`.

## Installer/update

- **Backlog** (download stalls). Symptom: installer download hung on a stalled GitHub asset (a user saw 0 Mbps). Fix: `br-fetch` StallPolicy; reconnect with Range from the `.part` after 20 s idle or < 128 KiB/s over 30 s, backoff 1-30 s; `.part.json` ties the part to the signed `update.json`; progress never goes back; 7 new tests. Commit `aebd9e8`. Sandbox: not tested (no network).
- **Backlog** (Update button stuck after Cancel). Symptom: after Cancel, a stale "downloading" kept Download and install disabled. Cause: the page reloaded status once, before the agent reported idle. Fix: the page polls while the agent reports work. Commit `5687434`.
- **Sweep 10 M17** (medium). Symptom: reinstall after "keep my data" picked the edition again and the agent then deleted the Full models. Fix: reinstall over kept data keeps its edition. Commit `2dd8e86`. Sandbox: fixed.
- **Sweep 10 L(A8)** (low). Symptom: `SetupEdition` was deleted before it was applied; an unreadable `settings.json` lost the Setup edition choice. Fix: cleared only after it was applied. Commit `2dd8e86`.
- **Sweep 10 M18** (medium). Symptom: one bad file in `cache\updates\trust` dropped the stored chain; check and apply used different trust. Fix: stored trust keeps its verified prefix. Commit `5a91b12`. Sandbox: fixed (unit); live blocked (unsigned build).
- **Sweep 10 M19** (medium, second half). Symptom: an update that did not raise the version was reinstalled in a loop. Fix: the updater backs off when an install did not change the version. Commit `5a91b12`.
- **Sweep 10 L16** (low). Symptom: `/dev-windows-build=` worked in release builds. Fix: needs `--dev-root`. Commit `da5549b`. Sandbox: fixed.
- **Sweep 10 L17** (low). Symptom: the trust walk adopted an already-expired trust file; the docs named the wrong path. Fix: expired next trust not adopted; docs path fixed. Commits `658e9f7`, `283a808` (test).
- **Sweep 12 Cc5** (low). Symptom: `update download` during an apply overwrote the `applying` state, so a second apply or a model download could start. Fix: download refuses while applying and apply refuses while a download runs. Commit `f88a64a`. Sandbox: blocked (needs network / signed feed).
- **Sweep 12 Ec2** (medium). Symptom: "Delete my data" kept the MCP "Always allow" grants and OS Integrity state; a reinstall honoured the grants silently. Cause: uninstall deleted a fixed file list. Fix: Delete my data removes `mcp-approvals.json` and `os-integrity`. Commit `34a400d`. Sandbox: fixed.
- **Sweep 11 U4** (medium). Symptom: installer feature tour area blank when no download ran, with orphan tour Back/Next next to the wizard Next. Cause: RC LTEXT/PUSHBUTTON controls visible by default while the tour loads only in the DownloadingModels step. Fix: the tour starts hidden and shows only while models download. Commit `86e9aac`. Sandbox: fixed offline; download half blocked.
- **Backlog** (uninstall cleanup). Three choices (keep data and models, delete data keep models, delete everything), `/keepmodels`; removes the whole `HKCU\Software\BetterRecall` key, StartupApproved flag, MuiCache / Compatibility Assistant / FeatureUsage / tray icon entries for BetterRecall files; Delete data deletes the TPM wrapping key. Commit `094986a`. Sandbox (item 24): fixed; registry key lingered about 3 s after Finish in the keep-models run; TPM not testable.

## Release/signing

- **Backlog** (faster signing). Symptom: 0.4.2-Prerelease.hotfix1 lost a full build to a passphrase typo. Fix: `br-sign key-check` before the build, asks again on a typo; `build-stamp.json` lets `release_keys.py sign` re-sign an unchanged layout (`--skip-build`); `--rebuild` / `--resign`. Commit `0c88253`.
- **Sweep 10 M16** (medium). Symptom: `br-sign` ignored the key's channels and trust expiry. Fix: refuses expired trust and wrong-channel keys. Commit `5a91b12`. Sandbox: fixed.
- **Sweep 10 M19** (medium, first half). Symptom: `--resign` / `--skip-build` could ship a stale layout. Fix: `--skip-build` refuses a layout built for another version. Commit `5a91b12`. Sandbox: fixed.
- **Sweep 10 L15** (low). Symptom: `hotfix10` sorted below `hotfix9`. Fix: prerelease numbers must sort (`hotfix.10`). Commit `da5549b`. Sandbox: fixed.
- **Sweep 12 Ec1** (medium). Symptom: the release-key passphrase was in the environment of the whole compile, readable by every third-party build script and proc macro. Fix: passphrase kept out of the build environment. Commit `34a400d`.
- **Sweep 12 Ec3** (medium). Symptom: a release could ship without the Whisper (OpenVINO GenAI) runtime and nothing stopped it; the runtime that ships is checked only against a hash from the same server. Fix: a signed build needs the GenAI runtime DLLs. Commit `34a400d`. The hash-source half is not addressed in the commit.
- **Test harness**. Symptom: the real-model conformance run deadlocked. Cause: the fake agent took the first worker keepalive as the hello reply. Fix: `WorkerServer::send` skips id-0 keepalive frames (test harness only). Commit `f88a64a`.
- **Build**: all C#/.NET code removed; `br-conformance` crate ports the agent and worker conformance tests to Rust; `native_deps.py`; builds without .NET. Commit `f708f1d`. Sandbox (sweep 11 Part D): `cargo test --workspace` 1362 passed, 0 failed; clippy clean.
- **Docs**: user guide and release procedure for 0.4.3 (`dd693a4`); Scripts.md and release procedure match the code, OS Integrity banner wording (`a3cfbef`). Version bump `d8c717b`; `ea1da14` drops a needless `mut`.

## OS Integrity

- **Sweep 10 M7** (high). Symptom: the elevated `os-fix` ran from the user-writable install folder (exe swap or DLL plant gives admin). Fix: Fix and Undo removed; detection only. Commit `f4e2338`. Sandbox: fixed.
- **Sweep 10 M14** (medium). Symptom: the elevated helper wrote through a junction under `<home>\os-integrity`. Fix: elevated helper removed. Commit `f4e2338`.
- **Sweep 10 M15** (medium). Symptom: on a standard-user PC the helper re-checked as admin, so user-folder fixes were skipped. Fix: elevated helper removed. Commit `f4e2338`.
- **Sweep 10 L19** (low). Symptom: an OS Integrity read error was hidden by an Info finding, and prunes ignored entries. Fix: read errors not hidden by Info findings. Commit `658e9f7`. Sandbox: fixed ("not checked ... error 5").
- **Sweep 12 Ec4** (low). Symptom: "Microsoft-signed" was decided by a substring of the signer's display name. Fix: requires a Microsoft product root (chain policy `MICROSOFT_ROOT`). Commit `f88a64a`.

## Problems found in sandbox testing

### Sweep 12 sandbox verdicts (0.4.3-Prerelease, builds at `d8c717b`, `c3a2202`, `094986a`)

| Item | Verdict | Note |
|---|---|---|
| 1 C4 + Fc3 | FIXED | Prompt closed 2.1 s after the client was killed; next prompt at 2.2 s; half-close reply arrived |
| 2 U1 | FIXED | Dark on light Windows and light on dark Windows both readable |
| 3 U2 | FIXED | MCP, Help, About in the nav (later moved into Settings, item 23) |
| 4 U3/B5 | FIXED | No black flash on nav hover/press; Replays rows not burst-tested |
| 5 U21/U12 | FIXED | Hover clears after leaving; Close not red after hide/show |
| 6 U5 | FIXED | Approvals listed with MCP as start page |
| 6 U6 | FIXED | Status bar greyed and inert behind a dialog |
| 6 U7 | FIXED | Typing right after open fills the text box |
| 6 U8/Dc6 | FIXED | Launcher box empty after lock and panic |
| 6 U9 | FIXED | Spinner stops on results; no hint during search |
| 6 U11 | FIXED | Closed banner stays closed across pages |
| 7 U4 | FIXED offline | Tour controls hidden through Install; download half blocked (no network) |
| 8 U14 | FIXED | Stale password prompt until UI restart (V11) |
| 8 U15 | FIXED | Hello offered only while it is the current value |
| 8 U17 | PARTLY FIXED | Lock caption fixed; Settings warning and Remove password still name Hello |
| 8 U18 | FIXED | Warning text correct after password set |
| 8 U19 | FIXED | New edit shows "1 unsaved change" |
| 8 U23 | FIXED | `--page settings:osIntegrity` opens OS Integrity |
| 8 U24 | FIXED (time) | Local time shown; switch layout still differs (V19) |
| 9 Cc1/Dc1 | FIXED (password stand-in) | 10 s grace seen; Hello blocked (no Hello in sandbox) |
| 10 Cc2/Ac3 | FIXED | Image grant did not survive the pipe timeout |
| 11 Cc3 | FIXED | Unlock with requireUnlock off resumes capture |
| 12 Ac1 | FIXED (short export only) | Export file kept; long export/chat not exercised |
| 13 Dc2 | FIXED | Save As dialog 6 s in front, history stayed unlocked, file written |
| 14 Fc1 | FIXED | MCP reads refused after Lock with requireUnlocked off |
| 15 Fc2 | FIXED | Copied relay gets Allow once / Deny only, no stored approval |
| 16 Ac2 | FIXED | Changed-while-waiting request refused |
| 17 Ec2 | FIXED | Delete my data removed approvals and os-integrity |
| 18 Fc5 | FIXED | No connect rows from an idle 5.5 min session |
| 19 Cc5 | BLOCKED | Needs network / signed feed |
| 20 Dc3 | BLOCKED | Precondition unreachable; code fix present |
| 20 Dc4 | BLOCKED | Unit-level |
| 20 Dc5 | FIXED | Real folder picker |
| 20 Dc7 | FIXED | Status bar Resume greyed during panic pause |
| 20 Dc8 | FIXED | Theme from MCP applied on return to the window |
| 20 Dc9 | BLOCKED | Needs full benchmark / long export |
| 20 Dc10 | FIXED | Real diagnostics; Warnings line wrong (V12) |
| 20 Dc11 | FIXED | Delete after 63 s works |
| 20 Dc12, Dc14 | BLOCKED | Unit-level |
| 20 Dc13 | PARTLY FIXED | Hidden launcher at `WDA_NONE` for 28 s after start on a fresh install |
| 20 Dc15 | FIXED (mock) | Lite greys Names/Addresses; no Replays link |
| 20 Dc16 | NOT RUN | Home switches were behind the lock |
| 20 Dc17 | FIXED | 16 ms CPU over 60 s idle |
| 21 exclude-from-capture off, black box | FIXED | GDI + PrintWindow; WGC not checkable in sandbox |
| 22 no Hello, no password | FIXED | First password, Forgot password with and without recovery code |
| 23 navigation | FIXED | Benchmark/Help/About in Settings; Benchmark width differs (V33) |
| 24 uninstall cleanup | FIXED | All three choices clean; registry key lingered ~3 s in one run; no TPM in sandbox |

### Found in the sandbox pass of the 0.4.3 builds (fixed for 0.4.3-beta)

| ID | Page | Problem | Severity | Status |
|---|---|---|---|---|
| V1 | Dialogs, dark theme (Timeline Delete, Remove password, Bypass Turn on, Danger zone) | White label on #FF99A4 destructive button = 2.03:1 contrast; looks disabled | High | fixed in c0585d6 (sandbox recheck: fixed) |
| V2 | Settings > Security (no Hello) | Remove password asks to switch to Windows Hello, but the dropdown offers only Password: password can never be removed in the UI | Medium | fixed in 8f057d5, 159fd02 (sandbox recheck: fixed) |
| V3 | MCP agent prompts | "Only the program above is verified." right after "(... not signed)"; copy-relay prompt contradicts itself | Medium | fixed in 97d0742 (sandbox recheck: fixed) |
| V4 | Onboarding AI step | "Cloud describe and chat" text starts "Off..." while the value reads "On" | Medium | fixed in 9b2dcaa (sandbox recheck: fixed) |
| V5 | All pages with dialogs | Dialog smoke does not dim the main nav pane / rail | Medium | fixed in c0585d6 (sandbox recheck: fixed) |
| V6 | Home, Settings, MCP | App-wide error banner inserted above the title shifts the page mid-interaction (moved a dropdown under the pointer) | Medium | fixed in 4f4015c, 6af2ddf (sandbox recheck: fixed) |
| V7 | Settings dropdowns | Popup opens at a fixed x, detached from its control (U20 leftover) | Medium | fixed in fa45a3a (not rechecked in the sandbox) |
| V8 | Settings, MCP, About, Home | Content width differs per page (right edge 1114 / 1297 / 1335) | Medium | fixed in 0d7ac6e (sandbox recheck: fixed) |
| V9 | Main window nav | No status bar on Home, so the nav Settings item jumps 41 px on page change | Medium | fixed in e3feca7 (sandbox recheck: fixed) |
| V10 | Timeline menu, Replays row | Delete actions look like plain items; Replays Delete sits next to Play | Medium | fixed in 2b8a7df (not rechecked in the sandbox) |
| V11 | MCP > Bypass Permissions | Right after Remove password the dialog still asks for the password; after restart "Turn on" stays enabled though nothing can confirm | Medium | fixed in 8f057d5 (sandbox recheck: fixed) |
| V12 | About > Copy diagnostics | "Warnings: none" while a warning was active and its banner shown | Medium | fixed in d0538e8 (not rechecked in the sandbox) |
| V13 | Settings save bar | "The store is locked." with no Unlock action | Medium | fixed in 9f532a5 (not rechecked in the sandbox) |
| V14 | Agent capture | After an agent restart, "duplication on output 0 lost" every 15 s while UI says Capturing; count stuck (may be sandbox-only) | Medium | fixed in 7206a67 (sandbox recheck: capture failure now shows a banner and "Not capturing"; root cause on real hardware unproven) |
| V15 | Lock page | Lock panel at three heights on different pages; body line restates the title | Low | fixed in 214cdbb (sandbox recheck: fixed) |
| V16 | Search window | Window top moves 7 px between states; "60 results in 2345 ms" developer timing shown | Low | fixed in 78601f7 (not rechecked in the sandbox) |
| V17 | Settings > Appearance | Theme combo width follows its value, description reflows | Low | fixed in fa45a3a (not rechecked in the sandbox) |
| V18 | Settings rows | Toggle focus ring cuts through its "On" label | Low | fixed in 9547ee3 (not rechecked in the sandbox) |
| V19 | Settings > OS Integrity | Switch below the text on the left; "Recommended" styled differently | Low | fixed in 9547ee3 (not rechecked in the sandbox) |
| V20 | Settings rows | Title-to-description gap 25 px on three rows vs 20 px elsewhere | Low | fixed in 8f057d5 (not rechecked in the sandbox) |
| V21 | Settings > Security | Garbled "A recovery code can: keep it somewhere safe..." (U16 still there) | Low | fixed in 8f057d5 (not rechecked in the sandbox) |
| V22 | Timeline detail, search detail | On-screen text one OCR token per line incl. tofu glyphs (U25 leftover) | Low | fixed in 78601f7 (not rechecked in the sandbox) |
| V23 | Timeline | Header "113 captures" vs status bar "115 captures" | Low | fixed in 2b8a7df (not rechecked in the sandbox) |
| V24 | Onboarding (mock Lite) | Filler lines, three filled accent buttons on Security step, value placement differs (partly addressed after that build) | Low | fixed in 9b2dcaa (sandbox recheck: fixed) |
| V25 | Home (mock Lite) | Hero stats wrap 5+1; Shortcuts lists Save instant replay in Lite | Low | fixed in 7048818 (not rechecked in the sandbox) |
| V26 | Search window | "All websites" filter greyed with no reason; Clear history misaligned | Low | fixed in 78601f7 (not rechecked in the sandbox) |
| V27 | MCP prompts, toasts | Win32 TaskDialogs beside Fluent dialogs; toast source "BetterRecall.Agent" | Low | fixed in 4a30d72 (sandbox recheck: partly; prompts are still Win32 TaskDialogs, with the app's button words) |
| V28 | Installer | "Add them later from the Models page" (it is Settings > Models); disabled Back arrow drawn on Installing / Complete | Low | fixed in 84fe146 (sandbox recheck: fixed) |
| V29 | Remove password dialog | Enter does not submit | Low | fixed in 29a4b7a (sandbox recheck: fixed) |
| V30 | Lock page (hand-edited settings only) | `keyProtection: passphrase` with a non-passphrase key asks for a passphrase that never existed; Wipe all data loops on "Unlock again" | Low | fixed in 214cdbb, 159fd02, 66f6326, 0a9408f (not rechecked in the sandbox) |
| V31 | Consent page | Narrow column (fixed after build); "The limit" card names Windows Hello on a no-Hello PC | Low | fixed in 9b2dcaa (not rechecked in the sandbox) |
| V32 | Danger zone | Time boxes "0" and "00" (hour not padded) | Low | fixed in 214cdbb (sandbox recheck: fixed) |
| V33 | Settings > Benchmark | Content right edge 1258 vs 1325 / 1335 in the same Settings frame | Medium | fixed in 0d7ac6e (sandbox recheck: fixed) |
| V34 | Onboarding, What's new | Cards end 48 px short of the button row; value placement differs per card; Back shown disabled on the 1-step What's new | Medium | fixed in 9b2dcaa (sandbox recheck: fixed) |
| V35 | Lock page, Forgot password | Focus on "New password", not "Recovery code"; error appears under Back to unlock; panel jumps 32 px | Low | fixed in 214cdbb (not rechecked: the sandbox had no recovery code) |
| V36 | Main rail on Settings pages | Rail gear has no selected pill while a Settings page is open | Low | fixed in e3feca7 (sandbox recheck: fixed) |
| V37 | MCP clients | Every detected client gets a filled accent "Add" | Low | fixed in 7048818 (not rechecked in the sandbox) |
| V38 | Uninstall wizard | "Delete my data, keep models" warning sits under the third radio; "keep" Finish does not say where the data stayed | Low | fixed in 84fe146 (sandbox recheck: fixed) |
| V39 | Fresh install | "Captures 0 / Waiting to index 30" while Capturing with no models; no banner says why | Low | fixed in 12c6607, 6af2ddf (sandbox recheck: fixed) |

### Found in the 0.4.3-beta sandbox recheck

Recheck of `efb5253` (setup4), `02367f0` (setup5), `d821e57` (setup6) and `aa6adb8` (setup7) in Windows Sandbox: installer wizard, onboarding with a password, every page and Settings group at 1200 and 560 px, dark theme, lock page, Remove password, Bypass, MCP prompts for a program and a PowerShell script, killing a client during its prompt, uninstall wizard.

| ID | Page | Problem | Severity | Status |
|---|---|---|---|---|
| W1 | Onboarding > Security | "Unlock with" showed neither option selected, also after the password was set: the UI kept its settings from before the agent switched the method | Medium | fixed in 02367f0 (password setup, reset and clear refresh the settings), rechecked |
| W2 | Onboarding summary, Lite | "Instant replay On" and "Save replay Ctrl+Alt+R" while step 2 says Not in BetterRecall Lite | Low | fixed in 02367f0, rechecked |
| W9 | Settings > Security, no Hello | After Remove password the Unlock method box read "Windows Hello" | Medium | fixed in 02367f0 (Hello never offered without Hello; the box reads Password), rechecked |
| W3 | Onboarding > AI, Lite | "Finds captures by their text and by what they look like" though Lite searches text only | Low | fixed in d821e57 (card text follows the edition), rechecked |
| W4 | Onboarding > Security, no Hello | "Unlock again with Hello or your password." | Low | fixed in d821e57 ("Unlock again with your password."), rechecked |
| W5 | Installer > Choose Models, Lite | Empty gap where the full-edition option sits | Low | fixed in d821e57 (Later moves up into the hidden option's place), rechecked |
| W6 | Settings sub-navigation | The list does not scroll to the open group; Storage and below, Benchmark, Help and About are off screen at 740 px | Low | fixed in d821e57, 951962f (scrolls the open group into view, again when a banner shortens the list), rechecked |
| W7 | Home at 560 px | Status line cut ("Not capturing · Unl") without an ellipsis | Low | fixed in d821e57 (wraps when narrow, ellipsis when wide), rechecked |
| W8 | Home at 740 px height | Two banners cover about a third of the page | Low | fixed in d821e57 (banner stack capped at a quarter of the page and scrolls), rechecked |
| W10 | Settings while locked | Settings stay usable while the history is locked (Remove password still asks for the current password) | Low | fixed in d821e57 (Change and Remove password and the recovery code are disabled while locked, with "Unlock BetterRecall to change this."), rechecked |
