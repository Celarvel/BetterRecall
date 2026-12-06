# BetterRecall on the low-end PC (Optiplex): test plan and results

Written 2026-12-05. Plan for the extended test pass that `v0.4.2-plan.md` section 9 and step 1 (L1) of `v0.4.6-plan.md` section 6 ask for. It also covers the "not checked" items of 0.4.5-beta.part2 that need this PC.
Status: the 4-day run (T9) started 2026-12-05 19:49 on 0.4.5-beta.part2 Full with two workarounds for bugs found during install (B1, B2 in section 7). Lite from 2026-12-07 20:00; check-up 2026-12-09.

## Contents
1. Machine
2. Access and ground rules
3. Logger
4. Tests
5. Results
6. Comparison with the RAM budget
7. Findings for code fixes

## 1. Machine

Read over SSH on 2026-12-05.

| Item | Value |
|---|---|
| Host | Dell Optiplex on the local network |
| OS | Windows 11 IoT Enterprise LTSC (24H2), build 26100, x64. This is the "Windows 11 Lite" of the brief: an LTSC build, not a stripped ISO |
| CPU | Intel Core i5-7500, 4 cores / 4 threads, Kaby Lake, no NPU |
| RAM | 16 GB DDR4 (15.9 GB visible) |
| GPU | Intel HD Graphics 630 only, driver 31.0.101.2114. No dGPU |
| Disk | 256 GB SATA SSD (TRM S100), 192 GB free on C: |
| TPM | Present and ready |
| PowerShell | 5.1.26100 |

Baseline quirks seen on the first look (BetterRecall not installed):
- Windows Update servicing (`TiWorker`, `MoUsoCoreWorker`) took about 40 % of all four cores. No baseline until it has finished.
- Nonpaged pool was 1.1 GB, which is high for an idle PC. It may be a driver. It counts against free RAM in every run, so it is recorded in each baseline.
- Only about 8 GB was "available" with nothing of ours running (8.3 GB standby).
- Cumulative update KB5127690 (26100.9974) finished staging at 19:07 and **waits for a reboot for the whole run**: the PC has no auto-logon and nobody is at it, so a reboot would end the run. Automatic restart is blocked (policy `NoAutoRebootWithLoggedOnUsers`, active hours 0–23, UpdateOrchestrator schedule tasks disabled). Reboot after 2026-12-09.
- Audio output is off for the run (user request): Realtek device disabled, the TV's Intel Display Audio endpoint disabled. So no system audio reaches BetterRecall and transcription (T10 Whisper) is not tested in this run.

## 2. Access and ground rules

- **Access:** remote shell from the main PC only, plus two scheduled tasks that run in the logged-on desktop session: `BR-Shot` (screenshot to `C:\perf\shot.png`) and `BR-Run` (runs `C:\perf\run.ps1`, used to start GUI programs such as the installer). Set up 2026-12-05.
- **Console, not RDP:** capture in a Remote Desktop session goes through the Microsoft Remote Display Adapter, not the HD 630, so capture, replay and GPU numbers from RDP are worthless. Every measured run is done with the session on the physical console and a monitor attached. RDP is used only for setup, then the session is moved back with `tscon <id> /dest:console`.
- **Quiet PC:** Windows Update finished and paused for the run, no other user programs except the planned workload, the power plan on Balanced (the default), AC power.
- **Privacy:** the logger reads performance counters only and never opens an app file. The Optiplex is a scratch PC with nothing of the user's on it; the user allowed full read and write there (2026-12-05), so the debug logs under `%LOCALAPPDATA%\BetterRecall\logs` are read directly. On the main PC nothing under `%LOCALAPPDATA%\BetterRecall` is opened.
- **Builds:** 0.4.5-beta.part2 (installer SHA-256 `0e2dc0af…4879348`, checked on the Optiplex) first. Part3 once it is built. Every result names its build.
- **Read-only on product code.** Anything that needs a fix goes to section 7. A data-loss, crash or privacy bug goes to the user at once as a hotfix candidate.

## 3. Logger

`Scripts\perf\br_soak.ps1` (copied to `C:\perf\br_soak.ps1`). Windows PowerShell 5.1 and the .NET Framework C# compiler (`Add-Type`), both part of Windows.

- Every `-IntervalMs` (default 500 ms) it writes one wide CSV row: per role (agent, worker, UI, MCP relay) the process count, PID, CPU % of all cores, working set, private working set, private bytes (commit), handles and threads; GPU 3D and video-engine % per role every `-GpuEveryMs` (default 5 s); totals for agent + worker + UI; system CPU %, available MB, commit and commit limit.
- Processes: `BetterRecall.Agent`, `BetterRecall.Worker`, `BetterRecall.UI`, `betterrecall-mcp` (shipped names), and the cargo names `br-agent`, `br-worker`, `br-ui` of dev builds. The brief's `br-agent.exe` / `br-ui.exe` are only the dev names.
- Source: one `NtQuerySystemInformation` call per sample, `GetSystemTimes`, `GlobalMemoryStatusEx`, and the "GPU Engine" counters. No process handle is opened, so the agent's memory isolation does not get in the way.
- A new file each day: `<OutDir>\br-soak-<host>-<label>-<yyyyMMdd>.csv`, about 50 MB a day at 500 ms. Flushed every 10 s.
- Own cost on the Optiplex at 500 ms: 0.35 % of one core (0.09 % of all four), 85 MB working set. The first version (WMI, one sample a minute) needed about 1 s per sample and could not go below a few seconds.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File C:\perf\br_soak.ps1 -IntervalMs 500 -Label 4day -Build 0.4.5-beta.part2 -OutDir C:\perf\soak
```

### Run setup on the Optiplex (2026-12-05)

| Task | Runs as | Trigger | Does |
|---|---|---|---|
| `BR-Soak` | SYSTEM | At startup, restarts after a failure | The logger above, 500 ms, into `C:\perf\soak` |
| `BR-YtWatchdog` | Administrator, desktop session | At logon | `C:\perf\yt_watchdog.ps1`: every 60 s reads the Windows media sessions and sends Play when Chrome's is paused (YouTube's "Continue watching?" pause). Log `C:\perf\yt-watchdog.log` |
| `BR-Shot`, `BR-Run` | Administrator, desktop session | On demand | Screenshot; run `C:\perf\run.ps1` in the session |

- Events (install, edition switch, reboots) go to `C:\perf\phases.txt` with times, to mark the graph.
- Windows Update paused until 2026-12-10 (user decision); sleep and display timeouts are already off.
- Chrome's page content is not visible to UI Automation here, so the watchdog uses the media session (`GlobalSystemMediaTransportControlsSessionManager`) instead. Checked 2026-12-05: paused by the test, resumed by the watchdog.

## 4. Tests

Each test lists what to do, what to record and what passes. "Diag" means the text from Diagnostics > Copy diagnostics, saved to `C:\perf\diag-<test>.txt`.

### T0. Baseline without BetterRecall
- Console session, PC quiet as in section 2. Logger 30 min, label `baseline`.
- Record: system CPU %, available MB, committed MB, nonpaged pool.
- Use: every later run is read against this.

### T1. Install and hardware check (part2)
- Run `BetterRecall-Setup-0.4.5-beta.part2.exe` interactively. Screenshot the System check page.
- Expected from `v0.4.2-plan.md` section 9: a warning (4 cores is under 6; no NPU; HD 630 is far under 3.2 TFLOPS), so **Lite is preselected**. Windows build 26100 allows both editions. TPM present, so no "no security guarantee" text.
- Record: the page's text, the edition preselected, the install time, the model download size and time.
- Pass: the warning names the right reasons, Lite is preselected, Full can still be picked.

### T2. Lite, then Full (Minimal models)
- Lite first: onboarding, first-run benchmark, then T3–T5 and T8 on Lite.
- Then switch to Full on Settings > Models (Minimal models set). Record the warning text, the download, and that history and keys stay (search still finds Lite-era captures).
- Pass: switch works both ways and keeps the history; Full to Lite warns and deletes the full models.

### T3. Device picks
- After each first-run benchmark: diag text and screenshots of Settings > Inference and the Models page.
- Record per model (embedding text and vision, OCR, NER, NSFW): the chosen device (CPU or GPU = HD 630 through OpenVINO) and the bench times.
- Questions: does OpenVINO GPU on HD 630 win for the vision embedder? Does the benchmark keep the iGPU's duty under the 20 % limit? Does the GPU pick slow the desktop (dwm stutter)?

### T4. OCR speed per model and quantization
- Engine and model combinations (Settings > Text recognition; Settings > Models):

| Engine / model | int8 | fp16 | fp32 |
|---|---|---|---|
| BetterRecall OCR (Medium) | CPU | CPU (reads fp32 file) | CPU, GPU |
| BetterRecall OCR Lite | CPU | CPU | CPU, GPU |
| PaddleOCR (original) | – | – | CPU, GPU |
| Windows OCR | – | – | system |

- Method: for each row, restart the agent (counters reset), capture the same scripted workload for 10 min (section 4 T9 workload, first 10 min), then diag. OCR ms per capture = `ocr {total} ms` ÷ `ocr read N` from the `keyframes:` line. Also record the worker's CPU % from the logger and `budget 10s/60s` from the same line.
- Pass: Lite int8 on CPU keeps the keyframe budget without drops (`dropped` stays 0) at the default capture rate.

### T5. Embedding speed and Automatic image detail (part3)
- Part2 has text embedding only on Lite; image embedding on Full. Record diag `scheduler:` line (processed, queued) after 10 min and after 1 h.
- Part3: Settings > Inference > Image detail = Automatic. Record what the benchmark picked (diag shows `Automatic (N)`) and the queue at 70, 140 and 280 forced by hand.
- Pass: on Automatic the queue does not grow without bound during the 8-hour day.

### T6. Replay without AV1 hardware encode
- Kaby Lake (Gen 9.5) Quick Sync has H.264 and HEVC 8-bit encode, no AV1. Full only.
- Record: the encoder the benchmark picked (diag `encoder '…'` on the capture line), replay CPU % (agent) and GPU video-engine % (logger), whether a 120 s replay saves and plays.
- Pass: replay picks HEVC or H.264, saves, plays; or the benchmark turns replay off with a clear reason.

### T7. Windows components on the LTSC build
- Windows Hello: is a PIN or face/fingerprint set up? Lock and unlock the history with Hello; record what the app shows without Hello.
- OCR language packs: `Get-WindowsCapability -Online -Name Language.OCR*` over SSH; Windows OCR engine in T4 with only the installed packs.
- Media Foundation: present on LTSC? Check `mfplat.dll` and the encoders in the replay benchmark.
- Record any red "not supported on this Windows" banner and whether it is right.

### T8. Timeline on a big day
- After the 8-hour day (T9), open Timeline on that day. Record: captures that day, time to show the first rows, scroll top to bottom with the scroll bar and with the wheel (screenshots, UI CPU % and working set from a 5 s logger), stutter seen by eye.
- Pass: no freeze over 1 s; UI memory falls back after leaving the page.

### T9. The 4-day run (replaces the 8-hour day; user plan 2026-12-05)
- BetterRecall runs the whole time with `log.level` = debug. Logger at 500 ms from before the install to the end, for a usage graph.
- Phases: **Full** from the install (2026-12-05 evening) to 2026-12-07 20:00, then **Lite** to 2026-12-09 20:00. Check-up with the debug logs on 2026-12-09.
- Workload: YouTube 24/7 in Chrome (FRANCE 24 English live from 19:16; NHK World-Japan before), kept playing by `BR-YtWatchdog`, sound off. Console session, monitor on, UI closed (tray only) except for checks.
- Record: per process min / avg / max / last of working set and private bytes, average CPU per phase, the slope of private bytes per hour (leak check, `v0.4.6-plan.md` L9), the scheduler queue, keyframes dropped, worker restarts (PID changes), and the debug logs' errors and warnings.
- The edition switch at 2026-12-07 20:00 doubles as the T2 check (history kept, warning shown, full models deleted).

### T10. Short spot checks
- UI open on Home, Search and Timeline: UI working set and private bytes (5 min each, 5 s samples).
- Player open on a 120 s replay, and after closing it (L8).
- Whisper on Full: CPU time for 1 min of speech, worker private bytes before and after.

## 5. Results

None yet. Each result gets: date, build, edition, test id, numbers, and a link to the CSV or diag file kept in `K:\scratch\optiplex\results\`.

| Date | Build | Edition | Test | Result |
|---|---|---|---|---|
| 2026-12-05 19:21 | 0.4.5-beta.part2 | – | T1 | System Check page preselects **Lite**. Reasons listed: "No Intel NPU and no dedicated graphics card. The AI would run on the CPU or the built-in graphics." and "4 CPU cores. 6 or more are recommended." No RAM line (16 GB). Full stays selectable. Pass. Screenshot `results\T1-system-check.png` |
| 2026-12-05 19:21 | 0.4.5-beta.part2 | Full | T1 | Choose Models preselects Minimal ("about 2.3 GB"); Ready to Install says "Minimal (about 3.6 GB)"; the download shows 2.33 GB. See finding F2 |
| 2026-12-05 19:22 | 0.4.5-beta.part2 | Full | T1 | Model download 2.33 GB at about 3.1 MB/s (19:22:23–19:26:38) |
| 2026-12-05 19:29 | 0.4.5-beta.part2 | Full | T3 | Setup stage 2 (`setup.log`): `device=GPU model=embeddinggemma-2 imageMs=2805.8 share=42% weak=true`. OpenVINO GPU on HD 630 is picked for the image embedder |
| 2026-12-05 19:30 | 0.4.5-beta.part2 | Full | T1 | **Fail:** right after Setup the app says its files are damaged (`worker\kernel.errors.txt`). See finding B1 (hotfix candidate) |
| 2026-12-05 19:40 | 0.4.5-beta.part2 | Full | T7 | Windows Hello not set up on this LTSC install: onboarding greys Hello and asks for an unlock password; Next works without one, then every window opens on "BetterRecall is locked … Set an unlock password". Windows OCR: only `Language.OCR~~~en-US` installed |
| 2026-12-05 19:41 | 0.4.5-beta.part2 | Full | T4 | **Fail:** BetterRecall OCR (default) fails on every capture: `ocr br: dictionary gives 18799 classes, manifest 18798`; fallback `rec-main.onnx` not installed. See finding B2 |
| 2026-12-05 19:47 | 0.4.5-beta.part2 | Full | T4 | Windows OCR (workaround engine): 124–278 ms per 1280×720 keyframe, all ok |
| 2026-12-05 19:48 | 0.4.5-beta.part2 | Full | T5 | Image embedding on HD 630 (OpenVINO GPU, 140 tokens) while YouTube plays: 4.08–4.31 s per keyframe (Setup measured 2.8 s on an idle iGPU). Agent logs "keyframe dropped by the CPU budget (queue full)" every few seconds |
| 2026-12-05 22:33 | 0.4.5-beta.part2 | Full | T9 | **Physical incident (not a BetterRecall fault, user report):** the PC froze after a physical bump at 22:33:26 (logger's last row 22:33:25.769; TV clock frozen at 10:33 PM), hard reset ~23:07, Kernel-Power 41 at 23:08. Just before: agent 415 MB / worker 4,006 MB private, system CPU 22 %, 7.9 GB available, so no memory or CPU run-up. Data gap 22:33:26 until the next sign-in. Only other logger gap that evening: 16 s at 22:13. Recovery: user signed in over RDP 23:10, session moved to console, store opened in 1,424 ms (TPM) without errors, duplication up at 1920x1080, no kernel.errors.txt. The "host unreachable" seen from the main PC during the outage was the freeze itself; as a precaution 23:13 the PC got a fixed local address (DHCP off) |
| 2026-12-05 20:43 | 0.4.5-beta.part2 | Full | T9 | Check-in 1: all running, YouTube playing, console, 1 display, 178 GB free. Worker restarted once at 19:49:44 ("worker restart: models changed", planned). Since run start only 5 "keyframe dropped by the CPU budget" warnings. Agent 244 WS / 386 private MB, worker 2,233 WS / 4,004 private MB (working set trimmed, private flat). A worker crash before the run start was found in the event log: B3 |
| 2026-12-05 19:49 | 0.4.5-beta.part2 | Full | T9 | Run start. Deviations from a plain install, all logged in `C:\perf\phases.txt`: ACL deny create-file on `install\worker` (B1), `ocr.engine=windows` (B2), `log.level=debug`, no unlock password, audio devices off, Windows update reboot pending |

## 6. Comparison with the RAM budget

Budget from `v0.4.6-plan.md` section 5 (steady capture, UI closed):

| Part | Target | Optiplex Lite | Optiplex Full (Minimal) |
|---|---|---|---|
| Agent | ≤ 250 MB working set | – | – |
| Worker | ≤ 600 MB | – | – |
| UI | 0 closed / ~90 open | – | – |
| Total | < 1 GB | – | – |

Filled from T9. Both working set and private bytes are given, since the metric is still open (`v0.4.6-plan.md` section 7).

First reading, 2026-12-05 19:49 (0.4.5-beta.part2 Full, Minimal models, Windows OCR, image embedder on OpenVINO GPU, UI closed, 3 min after the worker started):

| Part | Target | Optiplex Full, working set / private |
|---|---|---|
| Agent | ≤ 250 MB | 358 / 367 MB |
| Worker | ≤ 600 MB | **3,978 / 4,000 MB** |
| Total | < 1 GB | **4,336 / 4,368 MB** |

The worker is about 6.7× its budget. On an iGPU, OpenVINO GPU buffers sit in system RAM and count as the worker's private bytes, so the `v0.4.6-plan.md` estimate (700–1000 MB on the OpenVINO path) does not hold for Intel iGPUs. Suspects: the GPU plugin's compiled model copies plus kernel cache, several static text lengths compiled separately (L5), and no `ENABLE_MMAP`. Steady-state numbers follow from the 4-day CSV.

Side observation, main PC (265K, user's own install, a 10 s logger smoke run, 2026-12-05 18:40, counters only): agent 272 MB working set / 439 MB private; **worker 6,021 MB working set / 1,609 MB private** (1,269 MB private working set); UI 54 MB / 100 MB. The worker's working set is almost 4× its private bytes, which fits mapped model files (OpenVINO or the mmapped token table) counted in the working set. Task Manager's default "Memory" column shows the private working set, not the 6 GB. This bears on the metric decision: a working-set limit would be dominated by shared, reclaimable file pages.

## 7. Findings for code fixes

Format: symptom, evidence, suspected area.

- **B1 (high, hotfix candidate, reported 2026-12-05 19:32):** a fresh 0.4.5-beta.part2 install refuses to run: "BetterRecall's files were changed or are damaged (worker\kernel.errors.txt). Reinstall BetterRecall." It comes back on every worker start. Evidence: `install\worker\kernel.errors.txt` (801 B, Intel Graphics Compiler vISA dump "KERNEL HEADER ERRORS FOUND … CISA routine"), written 19:27:16 during Setup's model benchmark and again 19:33:33 by the running worker; `logs\integrity.log` "unlisted file: worker\kernel.errors.txt"; screenshot `results\BUG-integrity-dialog.png`. Suspected area: the worker and Setup's bench run with cwd = `install\worker` (`br-agent/src/worker/worker_supervisor.rs:166`, `br-installer/src/install.rs:1310/1326`), the Intel GPU compiler drops its dump into the cwd, and `br-integrity` `check_unlisted` rejects any unlisted file (exit 86). Likely every Gen9-class Intel iGPU on the legacy driver (here 31.0.101.2114). Full note: side-session notes `HOTFIX-kernel-errors-integrity.md`.
- **B2 (high, shipped in part2):** BetterRecall OCR fails on every capture: `ocr br: dictionary gives 18799 classes, manifest 18798`, then `model files wanted but not installed: ocr [rec-main.onnx, dict-main.txt]`, so no text at all ("Text recognition is failing" and "Replay cannot check screen text" banners). No `rec-br*` file is in `models\ocr` after the Minimal download. Suspected area: dictionary trailing newline (fixed on `v045` by `385daaa`, not in part2), plus the Minimal selection not keeping a working recogniser. Check that part3's installer downloads a recogniser on a fresh Full + Minimal install.
- **B3 (high, crash, auto-recovered):** the worker crashed 2 s after capture was first consented. Evidence: Application event 1000 at 2026-12-05 19:37:53, `BetterRecall.Worker.exe` (PID 12192) faulting module `BetterRecall.Worker.exe`, exception `0xc0000005`, offset `0x2972ac`, WER report `94403fff-9d7e-4e00-ab78-d19f370ec63a` (no dump: the worker excludes itself from WER). Agent log: `capture.consented false -> true` at 19:37:52.069, `worker pipe closed` at 19:37:54.807, new worker up at 19:38:01. The worker log has no line from that PID after 19:37:14 (nsfw gate loaded on iGPU), so the first burst of capture requests (OCR whose preload had failed with "Internal error", NSFW, embedding) hit a worker that then died. Not seen again in the following hour. Suspected area: the worker's request path when the OCR preload failed (B2) while GPU models were just loaded; map the offset with the part2 worker PDB.
- **F3 (low, installer):** on "Measuring how fast this PC runs the AI models…" and "Installation Complete" the header shows a white box where the title should be. Evidence: `results\T1-bench-glitch.png`. Suspected area: wizard header repaint during the long bench step.
- **F4 (low, onboarding):** with Hello unavailable, the Security step shows the greyed "Windows Hello" radio as selected and "Password" unselected. Evidence: `results\onboard-4-security.png`. Suspected area: onboarding unlock-method default when `unlockMethod` = hello is unavailable.
- **F5 (info, Setup log):** `setup.log` ends with `wizard: Finish button found=false`. Purpose unknown; noted only.

- **F1 (nit, installer):** the "BetterRecall Setup" header (icon and title) sits about 38 px further right on System Check, Choose Models and Ready to Install than on Licence Agreement and Installing. Evidence: screenshots 2026-12-05 19:18–19:22 (icon at x 625 vs 662 on a 1920 px screen). Suspected area: `br-installer` wizard page header layout.
- **F2 (low, installer copy):** Minimal is "about 2.3 GB" on Choose Models but "about 3.6 GB" on Ready to Install; the real download was 2.33 GB. Evidence: `results\T1-ready.png`. Suspected area: the Ready page size sum in `br-installer` (perhaps it adds an unpacked or Full-only component).
