# BetterRecall 0.4.4-beta: changelog (fixes and problems)

Covers commits `main..v044` (0.4.3-beta to 0.4.4-beta, 43 commits up to `3b29455`). Sources: commit log, `docs/v0.4.4-plan.md` (items 1-8, 3b, sweep 13, release checks), the user's first run of the signed 0.4.3-beta installer on the main PC, sweep 13 (five Claude sweepers by seam, merged findings N1-N24, one sandbox tester) and the recheck of every finding from sweeps 2-12 against `v044`.

ID key:
- **Item 1-8, 3b** = 0.4.4 plan item (main PC run or sweep 13 tester).
- **Sweep 13** `N1`..`N24` = merged findings (code at `40f4f8a`).
- **Recheck** = a finding from sweeps 2-12 still open on `v044`, under the ID the commit gives it (`O5`, `S3-8`, `F1r1`, `Bc1`, `U10` and so on). Some IDs repeat across sweeps; the commit message names the sweep where it is known.
- **U33, V27** = sweep 11 UI item and 0.4.3 sandbox item that 0.4.3-beta listed as limits.

Status is "fixed" unless an entry says otherwise. "Repro" notes come from the sweep 13 sandbox run on the `cc7929c` build, before most fixes; no sandbox retest after the fixes is recorded. "Not checked on screen" means code and tests only.

## Agent/capture

- **User report (one screen, 0.4.3-beta)**: "Replay cannot check screen text right now" with text recognition working. The OCR worker stops after 120 s idle; its restart marks the screen unchecked, and loading the model took longer than the 5 s warning delay. While the worker starts, the warning now waits up to 90 s, and the 5 s count starts again once it is ready. Together with the forced samples for unchecked screens (item 2) this covers one-screen PCs too. Not confirmed with that user's logs.
- **Item 2** (main PC). Symptom: Home and Settings showed "Replay cannot check screen text right now" and stayed red after Retry, although OCR loaded on every worker start. Cause (from the main PC's 0.4.3-beta logs): output 1, a still 1280x1024 screen, delivered 79 frames in 57 minutes while output 2 delivered 94,338. A screen is marked unchecked at start and each time the OCR worker restarts (it stops after 120 s idle). Only an OCR read of a grab from that screen clears it, and the "nothing changed" gate skipped every sample of the still screen; Retry only restarted the worker. Fix: samples for an unchecked output are forced (also mask refreshes while the foreground is denied); Retry samples every output again (`retry_all`); when the warning turns on, the agent logs each monitor's mask state and each output's frames, grabs and skips once. Commits `cc7929c`, `327821c` (decision pinned as `CaptureService::sample_forced` with a test). Not confirmed on the main PC, which still runs 0.4.3-beta; the sandbox has one monitor.
- **Sweep 13 N9** (medium). Symptom: a full benchmark took live keyframe grabs, replaced pending real requests and reset every output's change gate, so still monitors got no keyframe or OCR read until they changed. Fix: benchmark grabs no longer reset the change gates, use a retry or replace a pending real request; real grabs reach the pipeline while the bench override is set. Commit `73a96e7`. Repro: blocked (needs the full benchmark, not run).
- **Sweep 13 N10** (medium). Symptom: an output whose duplication never came up was silent (debug-only log, never "stalled"); only the replay-text banner showed. Fix: a duplication that fails every try for 10 s counts as stalled, the first failure is logged at warn, a new `capture-output-stalled` warning names the case while other screens run, and such an output no longer raises the replay-text warning by itself. Commit `73a96e7`.
- **Sweep 13 N20** (low). Symptom: after a monitor was removed, a stale grab left an untracked index (warning stuck) or old redaction boxes in replay masks. Fix: grabs of removed monitors are ignored. Commit `edf24ab`.
- **Sweep 13 N21** (low). Symptom: `forget_recent`, the panic flush and a closed store dropped queued grabs without asking for a new one, so a still monitor could stay without a capture. Fix: screens are read again after a flush or a closed store. Commit `edf24ab`.
- **Recheck Bc1**. Symptom: a replay-audio sync waited for one already running (panic's settings apply waited up to 7 s). Fix: the running sync runs again instead. Commit `e3ade3c`.
- **Recheck U10**. Symptom: a false replay-text warning while models are removed (worker held). Fix: no warning while the worker is held for a removal. Commit `e3ade3c`.
- **Recheck S1-9**. A failed Media Foundation encoder start is disposed (thread, `ICodecAPI`). Commit `e3ade3c`.
- **Recheck S1-10**. Repeated stream changes no longer spin `drain_output` forever. Commit `e3ade3c`.
- **Recheck S1-13**. Moved content (scroll, drag) counts as a screen change. Commit `e3ade3c`.
- **Recheck S1-17**. No false encoder stall right after a replay pause. Commit `e3ade3c`.
- **Recheck S2-3 / S5-1**. Redaction boxes map UTF-16 cuts to char cuts. Commit `971b90d`.

## Core/IPC/security

- **Item 1** (main PC). Symptom: the history locked right after switching to another program while BetterRecall was still on screen. Cause: `presence.rs` reported `background` when no BetterRecall window was active, 400 ms after deactivation; with `security.backgroundRelockMin` 0 the agent relocked after the 10 s grace. Decision (user): "background" means closed to the tray or minimized. Fix: `platform::own_window_shown()`; a shown but inactive window is checked again every second; only hidden or minimized reports `background`; while shown but not in front the foreground rule (`security.foregroundRelockMin`, default 30) applies. Settings > Security and onboarding text changed. Commit `cc7929c`. Unit tests pass; sandbox check pending.
- **Item 8** (main PC). Symptom: Unlock from the search window or the main window opened the Windows Hello prompt behind that window. Cause: the agent owned the prompt with its hidden message window; the search window is `HWND_TOPMOST`. Fix: before a Hello prompt (unlock, Delete everything, password reset) br-ui sends `hello-owner <hwnd>` (UI pipe only) with its foreground window; the agent keeps it only while it belongs to the UI client's process and is shown, and passes it to `RequestVerificationForWindowAsync`. Otherwise the agent's own window owns the prompt as before. Commit `f86b074`. Not checked on screen (no Hello in the sandbox).
- **Sweep 13 N6** (medium). Symptom: the sweep 12 Ac1 `ui_busy` hold also covered model downloads, update downloads and checks, and full benchmarks, so leaving BetterRecall during one kept the history unlocked. Fix: the hold covers only history reads (exports, chat). Commit `d9cd1f5`. Repro: confirmed (unlocked 2.4 s after minimize during a download; locked without one).
- **Sweep 13 N7** (medium). Symptom: the hold did not stop the foreground idle timer, so an export longer than `foregroundRelockMin` was aborted as locked and its partial file deleted. Fix: the idle deadline cannot close the UI side while an export or chat answer runs; idle time starts again when it ends. Commit `d9cd1f5`.
- **Sweep 13 N17** (low). Symptom: after a br-ui crash or kill while unlocked, the next br-ui opened unlocked. Fix: the last br-ui status stream closing counts as background. Commit `809141c`. Repro: confirmed.
- **Sweep 13 N18** (low). Symptom: after a Hello unlock, a queued `presence background` could reach the agent after the newer `foreground` and relock about 10 s after a good unlock (not verified). Fix: presence reports go out one at a time, in order. Commits `c08e617`, `adc5957` (plan). Repro: not run (needs Hello).
- **Sweep 13 N23** (low). Symptom: with `ipc.requireUnlocked` off, `recall_status` said "locked" while every tool answered. Fix: status reports locked only when the client kind is not unlocked. Commit `971b90d`. Repro: confirmed.
- **Recheck F1r1** (sweep 9). Symptom: a pipe client whose program was renamed away from its start path (and replaced) passed the UI and MCP path and hash checks. Fix: the running image and the file at the path are compared by volume and file id. Commit `2cba37b`.
- **Recheck C3** (sweep 5). Symptom: after a clock step the agent's start time could not be compared with the connect time and the client rejected the agent. Fix: the client accepts it while its pipe stays open with the process held. Commit `2cba37b`.
- **Recheck O5**. Pipe replies with preview bytes are wiped after writing. Commit `971b90d`.
- **Recheck S3-8**. Purge all sets its flag first, and the reopen thread stops on shutdown. Commit `971b90d`.
- **Recheck S3-9**. A failed rebuild puts the old WAL and SHM back. Commit `971b90d`.
- **Recheck S3-11** (both parts). A stream cancels its request when the client write fails (`971b90d`); a pipelined line no longer ends the disconnect watch for a client that hangs up during a long request (`9524fd3`).
- **Recheck F1r2**. Install integrity stamps include the file USN. Commit `971b90d`.
- **Recheck S3-3**. Symptom: the export journal suffix check panicked on a non-ASCII path end, stopping the agent's start. Fix: the check compares bytes. Commit `40399b4`.
- **Recheck M18**. Trust that cannot be stored is not used. Commit `e3ade3c`.
- **Recheck S2-7**. Symptom: a cancel race left an abandoned id and a healthy worker was killed as hung. Commit `e3ade3c`.
- **Recheck S2-13**. PDH items with a bad status are skipped; aligned buffer. Commit `e3ade3c`.
- **Recheck B7**. Symptom: `is_agent_dead` held the state read lock across the exit callback (deadlock when the agent dies). Commit `e3ade3c`.
- **Recheck S5-9 / S5-10 / S5-12**. Aligned `TOKEN_USER` buffer, f64 vector scaling, no panic when OpenVINO lists no CPU. Commit `40399b4`.

## MCP

- **V27** (0.4.3 sandbox item; prompts were Win32 task dialogs). Fix: the agent asks through `BetterRecall.UI.exe --approval-prompt`, a WinUI ContentDialog-style window, started only while the exe matches the signed manifest. The request goes in as JSON on stdin; one answer id comes back on stdout, and only an offered answer counts. "Don't allow" is the default button with keyboard focus; Escape, closing, 60 s or an abandoned call deny, and the agent kills the process on its own timeout. The window is topmost and excluded from capture. The task dialog stays as the fallback. Commit `920d008`. Not checked on screen.
- **Sweep 13 N2** (high). Symptom: images still went to the MCP client after a Lock or Panic that came after the approval. Fix: `get_images`, `get_app_screenshot`, `get_replay_frames` and `capture_app_now` check the lock token and state for each image and before replying, and answer "BetterRecall was locked". Commit `cd1efcd`. Repro: confirmed (7 images sent 34 s after an MCP `lock`).
- **Sweep 13 N13** (medium). Symptom: the sweep 10 M10 fix keyed a script host by its command text, so clients started through `cmd /c <relay>`, and `node index.js` or `python -m x` in any folder, shared one "Always allow". Fix: those shapes get no standing grants; absolute script paths and inline code keep their own keys. Commit `45948a8`. Repro: confirmed.
- **Sweep 13 N14** (medium). Symptom: the sweep 12 Fc2 fix recognised a relay copy by file name only; a renamed copy (`helper.exe`) got a keyed identity with "Always allow". Fix: copies are recognised by size and SHA-256 against the installed relay. Commit `cb787a1`. Repro: confirmed.
- **Sweep 13 N22** (low). Symptom: when the MCP client was killed during an image call, the agent still built every image, spent the per-minute budget and audited them as sent. Fix: the image reply stops when the client hung up. Commit `971b90d`. Repro: confirmed.
- **Sweep 13 N24** (low). Symptom: the sweep 12 Fc4 fix covered only clients that send `initialize`; clients on the `2026-07-28` protocol got no `tools/list_changed` after a relay restart. Fix: the relay announces a tool list change for them too. Commit `8fea699`. Repro: confirmed.
- **Recheck S6-4**. The MCP relay waits again when a start fails during a Setup swap. Commit `53f1a8e`.

## Worker/models

- **Text recognition never started on a PC with a slow iGPU** (real user, 0.4.3-beta, Intel UHD 770 + RTX 4060, no NPU). The worker loaded the embedding model (5-6.5 min per start on the iGPU), the NSFW gate and PaddleOCR before answering the agent's `hello`; after 600 s the agent cancelled, killed the worker and started again, so OCR was never ready and the replay text warning stayed on. Fixes:
  - `hello` answers at once; PaddleOCR, then the embedder, then the NSFW gate load in the background, off the engine lock (`0130716`). Embed requests answer "Model loading" and the agent requeues them without counting them as failures (`f3d6acb`).
  - While PaddleOCR loads, Windows OCR reads the screen (when its language pack is installed), so redaction masks and text search work from the start (`0130716`).
  - A graph's first compile runs at full speed (EcoQoS and background mode lifted for its duration); each compile logs whether the cache was reused, and warns when a cached graph still compiles slowly (`d169825`).
  - The compiled-cache prune matched by name prefix (`nsfw-` also matched `nsfw-detector-`); it matches `<model>-<16 hex>` only (`589a139`).
  - Why that PC recompiled on every start is not proven: on the test PC the same calls reuse the cache. The new compile log line shows it on the next run.

- **Power-limited laptops** (feature, user request). On a laptop with a battery and no graphics card (no adapter over 1 GB of dedicated memory), the iGPU shares the CPU's power budget, so running models there slows everything else. New setting `inference.laptopMode` (Settings > Inference, "Laptop without a graphics card"): `npuElseCpu` (default: background models on the NPU, else the CPU, never the iGPU), `igpuOnAcOnly` (iGPU on AC, NPU or CPU on battery; the worker restarts on each plug change when a device is `auto`), `npuElseWindowsOcr` (Windows OCR for text; image embedding and the NSFW gate only with an NPU, screens embedded by their text otherwise). On battery in every mode: Windows OCR reads instead of PaddleOCR, image embedding waits for AC or 60 s idle, and the keyframe interval doubles. An explicit device setting still wins; other PCs are unchanged. Agent and worker log one `power:` line per change. Commits `ca9babc`, `235a653`, `e402bbb`, `76186c6`. Unit and agent tests pass; not run on a real iGPU-only laptop.
- **No hybrid CPU assumed** (user request). CPU sessions always asked OpenVINO for efficiency cores only (`ECORE_ONLY`) with 2-4 threads; AMD and older Intel CPUs have no efficiency cores. A CPU topology probe (`GetSystemCpuSetInformation` efficiency classes) now decides: `ECORE_ONLY` only on a hybrid CPU; threads a quarter of the logical processors (hybrid 2-4 and no more than the efficiency cores, uniform at least 2); never pinned. Whisper on the CPU had no thread setting and used every core; it gets the same count. The worker logs `cpu: hybrid|uniform, N logical, M efficiency` at start. Commit `49264ac`. Not run on an AMD or older Intel CPU.
- **OpenVINO CPU compiles were never cached**: the worker passed only properties the device lists, and the CPU plugin does not list `CACHE_DIR` (the core caches with it anyway: 222 ms -> 69 ms). Commit `c82a638`.

- **Item 3** (main PC). Symptom: both set buttons in Settings > Models read "Download ... (0.0 MB)" after the models were downloaded. Cause: 0.4.3 counts only the files this PC keeps; the agent had removed SigLIP 2 and excluded it, so every set came out 0. Fix: set buttons read "<Set> installed" when nothing is left (`set_button_label`); a model left out by `selection.json` is state `not-needed` ("Not needed on this PC") with its catalog size. Commit `cc7929c`. Agent test `left_out_model_is_not_needed_and_installed_sets_have_nothing_left` and a UI test pass.
- **Item 3b** (sweep 13 tester). Symptom: "Download Full (0.0 MB)" with only a component's `manifest.json` (a few KB) missing. Fix: positive sizes under 0.1 MB show in KB ("Download Full (3 KB)"); 0 still reads "<Set> installed". Commit `646928f`. Tested.
- **Sweep 13 N1** (high). Symptom: on an Intel NPU PC, Setup downloaded SigLIP 2 after its stage 2 benchmark, and the agent's first post-benchmark prune read that older `device.json` as "SigLIP 2 not chosen" and deleted it. Fix: a benchmark older than the SigLIP 2 install no longer counts against it; a newer one still prunes. Commit `f2ce158`. Repro: confirmed. Not checked on an NPU PC.
- **Sweep 13 N3** (medium). Symptom: taking a whole component back in (`Selection::include(.., None)`) also fetched the other backend's graphs, up to 1.5 GB a PC never loads. Fix: a whole-component include keeps the backend filter; only named files (a failover) cross backends. Commit `7aeff7f`. Repro: confirmed (sandbox part).
- **Sweep 13 N4** (medium). Symptom: `models-needed.json` outlived an edition switch; in Lite the banner asked for Full-only models and `models download needed` skipped the sweep 10 M13 guard, fetching gigabytes the next start deleted. Fix: the list is filtered by edition. Commit `7645c1c`. Repro: confirmed.
- **Sweep 13 N5** (medium). Symptom: since 0.4.3 a graph left out on this PC reached the agent as "Device failed", so captures failed after five tries and lost their keyframes. Fix: the worker answers ModelNotInstalled and the agent waits for the download. Commit `e3ee5ad`.
- **Sweep 13 N8** (medium). Symptom: Home's "Model files needed" banner used a models list read only at UI start, reconnect or on the Models page. Fix: it refreshes with the status push, at most once a minute. Commit `c206087`. Repro: confirmed.
- **Sweep 13 N12** (medium). Symptom: Setup and the agent it had just started read-modify-wrote `selection.json` at the same moment with one temp name; a change could be lost or the file broken. Fix: `Selection::update` works under `selection.lock`, and the temp name is per process. Commit `8bce7e8`.
- **Sweep 13 N15** (low). Symptom: `hold_stopped` gave up after 30 s while a worker start can take minutes, and the Cc4 discard closed the pipe without stopping the worker (and deadlocked on the start gate in the new test). Fix: a hold stops a worker start under way; the discard runs outside the lock and stops the process. Commit `2b1b1d6`.
- **Sweep 13 N16** (low). Symptom: files fetched by a needed download were pruned again if the agent restarted before the worker loaded them. Fix: taking files back in drops the component's old `models-used.json` entry. Commit `7e502cd`. Repro: confirmed.
- **Sweep 13 N19** (low). Symptom: `models download needed` with nothing left sent no line, and the Models page spun until Cancel. Fix: it ends with `done`. Commit `c206087`. Repro: confirmed.
- **Recheck E5**. Symptom: renaming a model over a file the worker holds failed. Fix: `FileOpen` is reported; Setup closes the app, finishes the same download and starts it again. Commit `9524fd3`.
- **Recheck S5-6 / S5-8 / S5-11**. NSFW letterbox, OpenVINO slices, embedding table size from the handle. Commit `971b90d`.
- **Recheck F3** (worker part). The bench applies process hardening. Commit `971b90d`.
- **Recheck S7-6**. Redirects check cancel on each hop. Commit `971b90d`.

## AI/chat

- **Recheck S4-7**. Gemini thought parts are left out of Describe text. Commit `40399b4`.
- **Recheck S4-16**. OpenAI-compatible streams take a later non-empty tool id and join split tool names. Commit `40399b4`.
- **Recheck S8-7**. A refused chat delete or Delete all shows an error bar. Commit `9524fd3`.

## UI

- **Donation prompt** (feature, user request). A note from Celarvel with Donate (opens `https://celarvel.com/BetterRecall/donations` in the browser) and Close, and a "Don't show this again" box. It opens by itself once after onboarding or "What's new" and once on the first start of each new version, unless hidden; new settings `ui.donateShown` (the version that last showed it) and `ui.donateHidden`. The Donate button in Settings > About (new "Support BetterRecall" row) and the app icon on Home always open it. Focus starts on Close, Tab cycles the box and both buttons, Escape closes. The unused 14-day Home card rule and the Buy Me A Coffee placeholder are removed; the README links the donations page. Commit `b633225`.
- **GIF run bug 1** (found while recording the tour): Ask aborted on send with "cannot read ChatView while it is already being updated". `ChatView` ran its turn-done callback during its own update, and the Ask page's callback reads `ChatView`. The callback now runs deferred. Commit `2d7583e`.
- **GIF run bug 3**: in a short window the in-app replay player's "Open in default player" and "Close" drew over the status bar. The video now also shrinks to fit the window height (`inapp_player_size`). Commit `2d7583e`.
- **Dark Setup frame**: only the page rectangle went dark; the Aero wizard frame (title bar, header, margins, button bar, buttons) stayed light. The root window is themed now. Commit `f72fbc6`. The Part C recheck still found the glass header band white (caption hidden), light push buttons and mauve/teal ClearType edges on the title; fixed in `4a0870a` (blank glass stays, buttons drawn dark, fringes grey, progress bar track).
- **Dark Setup header row** (user, Part D): the caption had jagged, too-bright edges (glass pixels are premultiplied and were flipped without un-premultiplying) and sat low in one tall black band. The header row is now page grey with the caption centred and blended; the strip with the close button stays black. Commit `675d1b5`.
- **Dark Setup buttons and title** (Part D): frame buttons showed no hover or Tab focus; the page title kept red/teal ClearType fringes. Hover and focus come from the button state now, and only blue-dominant title pixels keep their hue. Commit `c82a638`.
- **Danger zone Escape** (Part D, U33 follow-up): Escape did not close Danger zone dialogs. It does now, and the page takes focus while a dialog is open. Commit `c82a638`. Checked in Part E.
- **Efficiency mode text**: Settings said "Run on efficiency cores", which is wrong on CPUs without them; it reads "Run at low priority in Windows efficiency mode." Commit `49264ac`.
- **Timeline status line** (Part D): "Nothing indexed in this period yet. 1 capt..." was cut off; the line wraps to two lines (`c82a638`), and to three since the Part E recheck still cut it at 1000 px (`05c6981`).
- **Dark Setup back arrow** (Part E): after `675d1b5` the back arrow vanished and its hover showed a light square; coloured glass pixels with alpha 0 were kept as blank. Button hover is a clearer step lighter (`05c6981`, checked in Part F). The arrow fix did not work (Part F): the Back button is its own child window, which the frame darkening clips out, so it kept the light theme (dark arrow on the dark header, light hover square). It is now drawn by Setup: header background, a light arrow, a rounded face on hover and press, a focus rectangle. Commit `4342d58`.
- **Danger zone Tab** (Part E): with a dialog open, Tab walked the page behind it and could reach the red Delete. Focus moves into the dialog and Tab / Shift+Tab stay inside it (`05c6981`). Part F: focus never left the dialog, but every third Tab parked on the dialog box with no visible focus, Shift+Tab stuck there, and the first Tab landed on the red Delete. Focus now starts on Cancel and Tab / Shift+Tab switch between the two buttons. Commit `4342d58`.
- **Laptop setting width** (Part F): its dropdown was wider than Device's, so the description wrapped to four lines. Shorter choice names ("NPU, else CPU", "iGPU on AC only", "NPU, Windows OCR") and description. Commit `4342d58`.
- **Donation prompt keyboard** (Part G2): Tab and Shift+Tab walked the page behind the prompt. gpui-component's Root binds Tab as an action, and actions run before any key handler, so the dialog's own Tab handling never ran; the Danger zone dialogs (`4342d58`) had the same dead handler. Both now catch Root's Tab actions (`trap_tab`). Escape did nothing once focus had left the prompt; focus goes back to Close while it is open. The mouse wheel over any dialog scrolled the page behind it. Commit `469713e`.
- **Uneven dimming behind the donation prompt**: the prompt had its own window-wide smoke, and the nav pane, status bar and banners got their usual modal smoke on top, so they were dimmed twice. The prompt now sits over the page like a page's own dialog. Commit `b8b1dc1`.
- **Enter/Space fired twice** (Part G2): GPUI turns Enter or Space pressed and released on a focused element into a click, and the Fluent controls also act on key down, so a keyboard press ran twice: a checkbox ticked and unticked again, so Space seemed to do nothing. Click handlers now skip keyboard clicks (button, hyperlink, toggle, combo box, calendar, checkbox, nav items). Commit `469713e`.
- **MCP page** (Part D): long descriptions ran under their toggle; toggles no longer shrink. Commit `c82a638`.
- **Tour picture size**: the GIFs showed at about 55% of their size and their text could not be read. The picture is now 212 x 119 DLU (about 78%). Commit `4a0870a`.
- **Tour GIFs**: 11 GIFs recorded in the sandbox from the mock UI (5.05 MiB). Commit `08a5fef`.
- **U33** (0.4.3-beta limit: the dialog box closed without a fade). Fix: a ContentDialog button fades the whole dialog (smoke and box) over `motion::FAST`, then runs its handler; the shell skips its own smoke fade once. Dialogs whose primary can keep them open act at once and fade on Close. Reduced motion and Escape stay instant. Commit `8eb13ed`. Not checked on screen.
- **Item 6** (feature). Timeline filters (`views\timeline_filter.rs`): type, app and website ComboBoxes with counts from the loaded day, a text box matching every word in the title, app, website or text snippet, and Clear filters. They apply before the hour filter, so the histogram, grid and count line follow them, and they stay set across days. Commit `23aab95`. Unit tests pass; not checked on screen.
- **Item 7** (feature, UI part). About > Diagnostics: "Export logs" beside "Copy diagnostics", through a save dialog (see Logging). Commit `9eb95ac`.
- **Recheck C6**. The search window drops late side-data and detail replies after a hide. Commit `e3ade3c`.
- **Recheck D31**. Home feature switches are off while the agent is unreachable. Commit `e3ade3c`.
- **Recheck S8-2**. Search window Copy and Save as write nothing after a lock. Commit `53f1a8e`.
- **Recheck S8-3**. A new replay export stops the previous one. Commit `53f1a8e`.

## Logging and diagnostics

- **diag system said "Windows 10" on Windows 11** (Part D): `ProductName` still says 10; build 22000 and later is named Windows 11. Commit `c82a638`.

- **Item 7: pruning** (feature). `logfiles::prune_log_dir` runs with the agent's and worker's rotation: every `*.log` in the logs folder (agent, worker, setup) last written more than 3 days ago is removed, then the oldest beyond 50 MiB in total; the file being written stays. Rotation tests keep their files inside the 3 days so the 14-file rule is still covered. Commit `d14a842`.
- **Item 7: diagnostic lines** (feature, `host\diag_log.rs`). 10 s after start one `diag system` line and one `diag config <section>` line per settings section; `diag config changed: key old -> new` on each change; every minute the agent's private memory (1 GB), CPU (25% of a core), system memory load (90%) and data-drive free space (`storage.minFreeGb`) are checked, and going over, staying over (every 15 min) and coming back under are logged. Lists as counts; paths, endpoints and pipe names only as set or empty. Commit `2939880`.
- **Item 7: export** (feature). `logs-export {"path","ui"}` (UI pipe only) writes a gzip-compressed tar (own ustar writer, flate2) with `README.md`, `system.md`, `ui.md`, `agent.md`, `worker.md`, `setup.md` and `other.md`, at most 50 MiB of log text, written through a `.part` file. Commit `9eb95ac`. Tests pass; not tried in the app.

## Installer/update

- **Item 5: tour** (feature). An animated slide moves on after two plays (`PLAYS_PER_SLIDE`); still or missing GIFs keep `slideMs`. Back and Next are gone. Deck: search, timeline, replay, audio, ask, privacy, security, OS Integrity, local AI, MCP, scripts (IPC). Commit `f08ce29`. Pending: the GIFs are still being recorded.
- **Item 5: dark Setup** (feature). Setup follows `AppsUseLightTheme` (no high contrast, Windows 1903 and later); pages, controls and the progress bar turn dark; not switchable. Commit `f08ce29`. Follow-up: with `PSH_AEROWIZARD` a page's parent is a `CtrlNotifySink` host, so the dark title bar, frame darkening and button theming never reached the frame (only the page rectangle was dark in the sweep 13 GIF run). Fix: `page_init` uses the root window: dark DWM title bar, `DirectUIHWND` darkened after each paint (update region only, children clipped), button hosts answer `WM_CTLCOLOR*` dark; lightness inverted with hue kept, so the blue page title turns light blue. Commit `f72fbc6`. Not checked on screen.
- **Sweep 13 N11** (medium). Symptom: Setup counted a missing component at its catalog size (every backend, SigLIP 2 included) before `selection.json` existed, so Full asked for about 6.6 GB where an Intel PC downloads about 3.1 GB. Fix: the radio labels and the free-space check go through the selection Setup is about to write. Commit `c844b06`. Repro: confirmed for the labels; the free-space refusal was not exercised.
- **Recheck S7-1**. Setup posts a progress message only when the bar moves. Commit `53f1a8e`.
- **Recheck S7-3**. Uninstall commits before removing files (no false Cancelling). Commit `53f1a8e`.
- **Recheck S7-18**. A step after a Cancel press keeps Cancelling and Cancel off. Commit `53f1a8e`.
- **Recheck F3** (installer part). Setup links with `/DEPENDENTLOAD:0x800`; the speed check worker runs from its own folder. Commit `53f1a8e`.

## CLI

- **Recheck S6-5**. `ipc subscribe` stops when its output is closed. Commit `40399b4`.
- **Recheck S6-8**. The Claude Code snippet trims a trailing backslash in the home path. Commit `40399b4`.

## OS Integrity

- **Recheck L19**. A read error next to Warning or Critical findings shows as an Info finding and keeps that check's ignore entries. Commit `40399b4`.

## Release/signing

- **VirusTotal key** (feature). `virustotal_check.py --store-key` asks for the key without echo, checks it with one hash lookup and saves it in Credential Manager as `BetterRecall/VirusTotal`; `--key-status`, `--forget-key`; `VT_API_KEY` still wins. Release procedure and `Scripts.md` updated. Commit `c2c25e1`. Release check added to the plan (`c6d3b01`): upload the final installer and put the link at the bottom of this file.
- **Recheck Ec1**. `signtool` and the signing DLLs never get the key passphrase. Commit `40399b4`.
- **Recheck Ec3**. The GenAI runtime archive hash is pinned and the stage folder is emptied first. Commit `40399b4`.
- **Version** 0.4.4-beta (`3b29455`).
- **Docs**: 0.4.4 plan (`40f4f8a`, `23d5334`, `adc5957`, `c6d3b01`); status for items 6-8, the 0.0 MB label and the rust-port log entry (`c1a5b64`).

## Problems found and still open

### Sweep 13 sandbox repro (build `cc7929c`, before most fixes)

| ID | Repro verdict | Fixed in |
|---|---|---|
| N1 | Confirmed | `f2ce158` |
| N2 | Confirmed | `cd1efcd` |
| N3 | Confirmed (sandbox part); unit part not run | `7aeff7f` |
| N4 | Confirmed | `7645c1c` |
| N5, N7, N10, N12, N15, N20, N21 | Not run (unit-level) | `e3ee5ad`, `d9cd1f5`, `73a96e7`, `8bce7e8`, `2b1b1d6`, `edf24ab` |
| N6 | Confirmed | `d9cd1f5` |
| N8 | Confirmed | `c206087` |
| N9 | Blocked (needs the full benchmark) | `73a96e7` |
| N11 | Confirmed for the labels; free-space refusal not exercised | `c844b06` |
| N13 | Confirmed | `45948a8` |
| N14 | Confirmed | `cb787a1` |
| N16 | Confirmed | `7e502cd` |
| N17 | Confirmed | `809141c` |
| N18 | Not run (needs Hello) | `c08e617` |
| N19 | Confirmed | `c206087` |
| N22 | Confirmed | `971b90d` |
| N23 | Confirmed | `971b90d` |
| N24 | Confirmed | `8fea699` |

No retest of these fixes in the sandbox is recorded.

### Not checked on screen yet

- Item 1 relock (sandbox: click away 2 minutes, minimize, close to the tray).
- Item 2 on the main PC (the banner should clear within one sample interval after start and after Retry).
- Item 8 Hello owner (needs Hello on a real PC).
- Laptop mode and CPU topology on real hardware (battery laptop without a graphics card; AMD or older Intel CPU).
- Checked in the sandbox (Parts D to G2): U33, V27, timeline filters, Export logs, dark Setup, tour GIFs, the laptop setting, the donation prompt and About row. The G2 keyboard fixes (`469713e`) were partly rechecked in Part G3 before it was stopped; the dimming fix (`b8b1dc1`) was not checked on screen.

### Still open (need the sandbox or real hardware)

From the plan: IME, D13 at 150%, U34 (installer UI Automation), B3, B4 at 120 Hz, D-cs, V14, N1 (listed with the hardware items), m9, B7 gap (MCP server's 1 s wait for the agent pipe during an upgrade).

### Seen on the main PC, not bugs

- The post-benchmark prune ran at agent start before the worker's own device check, using the existing `cache\device.json`; it removed SigLIP 2 correctly.
- The NVIDIA Media Foundation encoders do not activate (`Catastrophic failure 0x8000FFFF`); replay uses Intel oneVPL AV1 instead, as designed.

## VirusTotal

Signed installer `BetterRecall-Setup-0.4.4-beta.exe` (release key `b1bb9014`, 141,971,970 bytes, SHA-256 `5e6255cf2fcec1d1b65f1e4b88a06c92e7040959afe5c393e30e484fa649e874`), uploaded 2026-12-02 with `Scripts/virustotal_check.py --upload`: https://www.virustotal.com/gui/file/5e6255cf2fcec1d1b65f1e4b88a06c92e7040959afe5c393e30e484fa649e874

- Result: 2 of 72 engines flag it, 0 suspicious, 64 undetected (1 timeout, 1 failure, 5 type-unsupported).
- Flagged by Antiy-AVL (`Trojan/Win32.Etset`) and Gridinsoft (`Trojan.Heur!.02016023`), both generic heuristic names. VirusTotal's bundled-files list puts both detections on `jxl_threads.dll` (2 of 69, SHA-256 `287821924042cf45922a1cffb0c4798bc84de2ed8ccc01dcf9ceb99fed8714d6`): libjxl 0.12.0's thread runner, built with vcpkg on 2026-11-12 (`native/codecs.LICENSE.txt`), 136,704 bytes and not Authenticode-signed. The same file (git blob `08cc28bc`) has shipped since 0.4.2-Prerelease (`a7031c5`); the other bundled files are clean. No major engine (Microsoft, Kaspersky, BitDefender, ESET, Avast/AVG, Sophos, Symantec, Trend Micro, McAfee, CrowdStrike, SentinelOne, Malwarebytes, Google) flags it, so the release rule in `docs/release-procedure.md` allows the release once both detections are reported to the vendors as false positives.
- False-positive reports to Antiy and Gridinsoft: sent by the user (2026-12-03).
  - Gridinsoft replied on 2026-12-03: a false alarm, already corrected; the fix reaches VirusTotal within a few of their updates (hours to days).
  - Antiy-AVL: could not be contacted; the detection stays reported here.
