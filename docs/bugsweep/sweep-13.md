# Bug sweep 13

Bug sweep 13 ran on 2026-12-02 against BetterRecall 0.4.4-beta (branch `v044`, code at `40f4f8ad`) as a cross-crate seam audit by five Claude read-only sweepers covering agent-worker, UI-agent pipe, capture to search and replay, installer/updater/models, and MCP/CLI-agent, followed by a Windows Sandbox tester (build `cc7929ce` and follow-up UI/Setup passes Parts C to G2) and a recheck of open findings from sweeps 2 to 12.

## Result

The seam sweep merged 24 findings (`N1` to `N24`): 2 high (`N1`, `N2`), 12 medium (`N3` to `N14`), and 10 low (`N15` to `N24`), counted from [CHANGELOG-0.4.4-beta.md](../releases/CHANGELOG-0.4.4-beta.md). All 24 were fixed on `v044` and shipped in 0.4.4-beta (released). Follow-up sandbox and GIF recording passes (Parts C, D, E, F, G2, plus tester item 3b) found 16 additional UI, dark Setup, and worker issues that were also fixed for 0.4.4-beta.

| Group | Count | Breakdown |
|---|---|---|
| Merged seam findings (`N1` to `N24`) | 24 | 2 high, 12 medium, 10 low |
| Sandbox tester and Parts C to G2 follow-ups | 16 | Severity not assigned in sources |
| Recheck of open items from sweeps 2 to 12 | 29 | Closed in commits `40399b4f`, `e3ade3c5`, `53f1a8e2`, `971b90d1`, `2cba37b7`, `9524fd33` |

## Findings

### Seam sweep (`N1` to `N24`)

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| N1 | High | Worker/models | On an Intel NPU PC, Setup downloaded SigLIP 2 after its stage 2 benchmark, and the agent's first post-benchmark prune deleted it. | The prune read the older `device.json` from the benchmark as "SigLIP 2 not chosen". | A benchmark older than the SigLIP 2 install no longer counts against it; a newer benchmark still prunes. | `f2ce158c` |
| N2 | High | MCP | Images still went to an MCP client after a Lock or Panic occurred after approval. | Image tools did not re-check lock state and lock token during image retrieval and before replying. | `get_images`, `get_app_screenshot`, `get_replay_frames`, and `capture_app_now` check the lock token and state for each image and before replying, returning "BetterRecall was locked". | `cd1efcdd` |
| N3 | Medium | Worker/models | Taking a whole component back in (`Selection::include(..., None)`) also fetched the other backend's graphs (up to 1.5 GB a PC never loads). | Whole-component include cleared the backend filter. | Keep the backend filter on whole-component include; only named failover files cross backends. | `7aeff7fb` |
| N4 | Medium | Worker/models | `models-needed.json` survived an edition switch; in Lite the banner offered Full-only models and `models download needed` fetched gigabytes deleted on next start. | The needed-models list and download path did not filter by edition. | Filter `models-needed.json` and its downloads by the active edition. | `7645c1c2` |
| N5 | Medium | Worker/models | A graph left out on this PC reached the agent as "Device failed", so captures failed after five retries and lost keyframes. | Missing per-PC excluded graphs returned a device failure error instead of a missing-model status. | Worker answers `ModelNotInstalled` and the agent waits for the download. | `e3ee5ad6` |
| N6 | Medium | Core/IPC | Leaving BetterRecall during a model download, update check, update download, or full benchmark kept the history unlocked. | The `ui_busy` hold covered downloads, updates, and benchmarks as well as history reads. | Restrict the hold to history reads (exports and chat). | `d9cd1f55` |
| N7 | Medium | Core/IPC | An export longer than `foregroundRelockMin` aborted as locked and deleted its partial file. | The UI hold did not suspend the foreground idle timer. | Idle deadline cannot close the UI side while an export or chat answer runs; idle time restarts when it ends. | `d9cd1f55` |
| N8 | Medium | UI/agent | Home's "Model files needed" banner went stale until restart, reconnect, or opening the Models page. | The banner used a models list read only at startup, reconnect, or Models page load. | Refresh the models list on status pushes, at most once per minute. | `c206087c` |
| N9 | Medium | Agent/capture | A full benchmark took live keyframe grabs, replaced pending real requests, and reset every output's change gate so still monitors received no capture or OCR until they changed. | Benchmark grabs shared the live grab slot and reset output change gates. | Benchmark grabs no longer reset change gates, use retries, or replace pending real requests; real grabs reach the pipeline during bench override. | `73a96e79` |
| N10 | Medium | Agent/capture | An output whose duplication never started was silent (debug-only log, never "stalled") and showed only the replay-text warning. | Repeated startup failures were logged only at debug and did not mark the output stalled. | Treat duplication failing every try for 10 s as stalled, log the first failure at warn, raise `capture-output-stalled` while other screens run, and stop it from raising the replay-text warning alone. | `73a96e79` |
| N11 | Medium | Installer | Setup counted missing components at full catalog size (all backends and SigLIP 2) before `selection.json` existed, asking for about 6.6 GB on an Intel PC that downloads about 3.1 GB. | Radio labels and free-space checks bypassed per-PC selection. | Run Setup size labels and free-space checks through the selection Setup is about to write. | `c844b065` |
| N12 | Medium | Fetch/agent/installer | Setup and the newly started agent could read-modify-write `selection.json` at the same time using one shared temp filename, losing edits or corrupting the file. | No cross-process lock or per-process temp file guarded `selection.json` writes. | Serialize `Selection::update` under `selection.lock` with a per-process temp filename. | `8bce7e8c` |
| N13 | Medium | MCP | Clients launched through `cmd /c <relay>`, `node index.js`, or `python -m x` in any folder shared one "Always allow" grant. | Script-host identity keyed on command text even when the command did not name a single concrete program. | Give no standing grants to those shapes; keep per-key identity for absolute script paths and inline code. | `45948a8b` |
| N14 | Medium | MCP | A renamed copy of the MCP relay (such as `helper.exe`) received a keyed identity with "Always allow". | Relay copy detection checked file name only. | Recognize relay copies by file size and SHA-256 against the installed relay. | `cb787a1a` |
| N15 | Low | Worker | `hold_stopped` gave up after 30 s while a worker start could take minutes, and the discard path closed the pipe without stopping the worker and deadlocked on the start gate. | Start-in-progress was not interrupted by a hold, and discard ran inside the lock without killing the process. | A hold stops a worker start under way; discard runs outside the lock and terminates the process. | `2b1b1d65` |
| N16 | Low | Worker/models | Files fetched by a needed download were pruned again if the agent restarted before the worker loaded them. | Restoring files left the component's stale `models-used.json` entry intact. | Drop the component's old `models-used.json` entry when files are taken back in. | `7e502cdb` |
| N17 | Low | Core/IPC | After a UI crash or kill while unlocked, the next UI opened unlocked. | Closing the last UI status stream was not treated as going to background. | Treat closing the last UI status stream as background for relock. | `809141c8` |
| N18 | Low | UI/core | After a Windows Hello unlock, a queued `presence background` could arrive after a newer `foreground` and relock about 10 s after unlock. | Presence reports were sent concurrently without ordering. | Send presence reports one at a time in order. | `c08e617b` |
| N19 | Low | UI/agent | `models download needed` with nothing left sent no completion line, leaving the Models page spinning until Cancel. | Empty needed-download runs exited without emitting `done`. | Emit `done` when nothing remains to download. | `c206087c` |
| N20 | Low | Agent/capture | After removing a monitor, a stale grab left an untracked index (keeping the warning on) or old redaction boxes in replay masks. | Grabs from removed monitor indices were still processed. | Ignore grabs belonging to removed monitors. | `edf24abb` |
| N21 | Low | Agent/capture | `forget_recent`, panic flush, and a closed store dropped queued grabs without requesting a replacement, leaving still monitors without captures. | Flush and closed-store drops did not re-trigger screen reads. | Request fresh screen reads after a flush or a closed store. | `edf24abb` |
| N22 | Low | MCP | When an MCP client exited during an image call, the agent still built every image, consumed the per-minute budget, and audited them as sent. | Image reply loop did not stop on client disconnect. | Stop building and sending images once the client disconnects. | `971b90d1` |
| N23 | Low | Core/MCP | With `ipc.requireUnlocked` off, `recall_status` reported "locked" while every tool answered. | Status checked the global store lock instead of whether the client kind was unlocked. | Report locked only when the client kind is not unlocked. | `971b90d1` |
| N24 | Low | MCP | Clients on the `2026-07-28` protocol that do not send `initialize` got no `tools/list_changed` notice after a relay restart. | Tool-list change notifications only ran for clients that sent `initialize`. | Send `tools/list_changed` after relay restart for clients without `initialize` as well. | `8fea6998` |

### Sandbox tester, GIF run, and Parts C to G2 findings

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| Item 3b | Unknown | UI | Settings > Models showed "Download Full (0.0 MB)" when only a small `manifest.json` (a few KB) was missing. | `format_decimal_size` rounded positive sizes under 0.1 MB down to `0.0 MB`. | Show positive sizes under 0.1 MB in KB (for example "Download Full (3 KB)"); 0 still reads installed. | `646928ff` |
| GIF-1 | Unknown | UI | Ask aborted on send with "cannot read ChatView while it is already being updated". | `ChatView` ran `on_turn_done` synchronously during its own update while Ask's callback read `ChatView`. | Defer `on_turn_done` with `window.defer` in both mock and live paths. | `2d7583e1` |
| GIF-3 | Unknown | UI | In a short window, the in-app replay player drew its buttons over the status bar. | Player dialog sized the video from window width only. | Shrink the video to fit window height too (`inapp_player_size`). | `2d7583e1` |
| GIF-Dark | Unknown | Installer | Only the page rectangle turned dark in Setup; the Aero wizard frame stayed light. | With `PSH_AEROWIZARD`, a page's parent is a `CtrlNotifySink` host rather than the wizard root. | Theme the root window in `page_init` (dark DWM title bar, darkened `DirectUIHWND`, dark button hosts). | `f72fbc6e` |
| Part C | Unknown | Installer | Dark Setup had a white glass header band hiding the caption, light push buttons, mauve/teal ClearType title fringes, dim progress track, and small tour GIFs (about 55% size). | Blank glass rows inverted to white, button hosts did not owner-draw, low-chroma fringes kept hue, and picture area was 150x88 DLU. | Keep blank glass dark, draw dark rounded push buttons, treat low-chroma fringes as grey, add visible progress track, enlarge tour picture to 212x119 DLU. | `4a0870a9` |
| Part D-1 | Unknown | Installer | Dark Setup caption had jagged, bright edges and sat low in one tall black band. | Premultiplied glass pixels were flipped without un-premultiplying, and title bar plus header merged into one black band. | Un-premultiply before flipping; blend caption centered in opaque page-colored header row while keeping caption-button strip black. | `675d1b5d` |
| Part D-2 | Unknown | Installer | Dark Setup frame buttons lacked hover and Tab focus visuals; title still kept ClearType fringes. | Button draw ignored `BM_GETSTATE`/`UISF_HIDEFOCUS`; hue preservation kept non-blue fringes. | Read button state for hover/focus; keep hue only for blue-dominant title pixels. | `c82a6381` |
| Part D-3 | Unknown | UI | Escape did not close Danger zone dialogs. | Page did not hold focus while a dialog was open. | Take focus while open and close Danger zone dialogs on Escape. | `c82a6381` |
| Part D-4 | Unknown | UI | Timeline count/status line cut off ("Nothing indexed in this period yet. 1 capt..."). | Single-line truncation; two-line wrap still cut off at 1000 px in Part E. | Wrap to two lines (`c82a6381`), then three lines (`05c69815`). | `c82a6381`, `05c69815` |
| Part D-5 | Unknown | UI | Long descriptions on the MCP page ran underneath their toggles. | Setting toggles were allowed to shrink in the flex row. | Prevent toggles from shrinking. | `c82a6381` |
| Part D-6 | Unknown | Logging | `diag system` reported "Windows 10" on Windows 11. | `ProductName` in the registry still reads Windows 10 on Windows 11. | Report Windows 11 for build 22000 and later. | `c82a6381` |
| Part D-7 | Unknown | Worker | OpenVINO CPU compiles were never cached. | Worker only passed properties listed by the device, and the CPU plugin does not list `CACHE_DIR`. | Pass `CACHE_DIR` for CPU compiles (checked: 222 ms to 69 ms). | `c82a6381` |
| Part E/F-1 | Unknown | Installer | Dark Setup Back arrow vanished and showed a light hover square. | Back button is its own child window clipped out of frame darkening (alpha-0 fix in `05c69815` did not reach it). | Draw the Back button in Setup with header background, light arrow, rounded hover/press face, and focus rectangle. | `05c69815`, `4342d58e` |
| Part E/F-2 | Unknown | UI | Tab walked the page behind an open Danger zone dialog and could reach the red Delete button; in Part F every third Tab parked on the dialog box. | Focus was not trapped inside dialog buttons and started outside Cancel. | Move focus into Cancel and cycle Tab/Shift+Tab only between the two buttons (`05c69815`, `4342d58e`); superseded by `trap_tab` in `469713e0`. | `05c69815`, `4342d58e`, `469713e0` |
| Part F-3 | Unknown | UI | Laptop mode dropdown in Settings > Inference was wider than Device's and wrapped its description to four lines. | Long option labels and description text. | Shorten laptop mode labels and description. | `4342d58e` |
| Part G2 | Unknown | UI | On the donation prompt and Danger zone dialogs, Tab walked behind the dialog, Escape failed once focus left, Space/Enter fired controls twice (ticking and unticking checkboxes), and mouse wheel scrolled the page behind dialogs. | `gpui-component` Root handled `root::Tab`/`root::TabPrev` before key-down listeners; GPUI synthesized click on Enter/Space release on top of Fluent key-down handlers; dialog layer did not consume scroll. | Catch Root's Tab actions via `trap_tab`, return focus to Close while open, skip keyboard-synthesized clicks in Fluent controls, and block wheel scrolling behind dialogs. | `469713e0` |

Note: An additional UI defect found during the same pass (`b8b1dc1e`) fixed uneven double-dimming behind the donation prompt by placing it over the page area like a page dialog. A separate recheck pass (`R1` to `R5`) closed 29 still-open findings from sweeps 2 to 12 in `40399b4f`, `e3ade3c5`, `53f1a8e2`, `971b90d1`, `2cba37b7`, and `9524fd33`.

## False alarms and rejected findings

None recorded for sweep 13. The main-PC 0.4.3-beta run noted two non-bug behaviors recorded alongside the sweep in [v0.4.4-plan.md](../versions/plan/v0.4.4-plan.md): the agent correctly pruned SigLIP 2 at startup using the existing `device.json`, and NVIDIA Media Foundation encoders failed to activate (`0x8000FFFF`) so replay fell back to Intel oneVPL AV1 as designed.

## Left open or moved

- **Sandbox retest of sweep 13 `N1` to `N24`**: the sandbox tester confirmed most items on `cc7929ce` before the fixes landed, and no post-fix sandbox retest was recorded. Carried as open into [v0.4.6-plan.md](../versions/plan/v0.4.6-plan.md).
- **Hardware and sandbox-only checks**: `N1` (Intel NPU PC check), `N18` (needs Windows Hello), `N9` (needs full benchmark), plus carried items from earlier sweeps (IME, D13 at 150%, U34 installer UI Automation, B3, B4 at 120 Hz, D-cs, V14, m9, and the B7 gap where the MCP server waits 1 s for the agent pipe during an upgrade). Listed in [CHANGELOG-0.4.4-beta.md](../releases/CHANGELOG-0.4.4-beta.md) and [v0.4.6-plan.md](../versions/plan/v0.4.6-plan.md).
- **Part G2/dimming visual recheck**: Part G2 keyboard fixes (`469713e0`) were only partly rechecked in Part G3 before stopping, and the dimming fix (`b8b1dc1e`) was not checked on screen.

## Lessons

- Cross-crate seams (such as Setup writing `selection.json` while the newly launched agent reads it, or MCP lock checks after async approval) fail even when each crate passes unit tests in isolation.
- In `gpui-component`, action bindings (`root::Tab`, `root::TabPrev`) run before element key-down handlers, so dialog focus traps must intercept the Root actions rather than raw key events.
- Dark theming `PSH_AEROWIZARD` requires theming the root wizard window and owner-drawing child button hosts rather than subclassing individual property pages.

## Sources

- [v0.4.4-plan.md](../versions/plan/v0.4.4-plan.md) (items 3b, 4, 5)
- [CHANGELOG-0.4.4-beta.md](../releases/CHANGELOG-0.4.4-beta.md) (full `N1` to `N24` list, sandbox repro table, Parts C to G2, recheck list)
- [v0.4.6-plan.md](../versions/plan/v0.4.6-plan.md) (still-open items from 0.4.4-beta)
- Git commits on `v044` / `main`: `f2ce158c`, `cd1efcdd`, `7aeff7fb`, `7645c1c2`, `e3ee5ad6`, `d9cd1f55`, `c206087c`, `73a96e79`, `c844b065`, `8bce7e8c`, `45948a8b`, `cb787a1a`, `2b1b1d65`, `7e502cdb`, `809141c8`, `c08e617b`, `edf24abb`, `971b90d1`, `8fea6998`, `646928ff`, `2d7583e1`, `f72fbc6e`, `4a0870a9`, `675d1b5d`, `c82a6381`, `05c69815`, `4342d58e`, `469713e0`, `b8b1dc1e`.
