# BetterRecall on the low-end PC (Optiplex): soak test 1, plan and results

Written 2026-12-05. Plan for the extended test pass that `v0.4.2-plan.md` section 9 and step 1 (L1) of `v0.4.6-plan.md` section 6 ask for. It also covers the "not checked" items of 0.4.5-beta.part2 that need this PC.
Status: the 4-day run (T9) ran from 2026-12-05 19:49 (0.4.5-beta.part2 Full, then part3 and part3.hf2) to 2026-12-09 14:27 (hf2 Lite), 91.6 h, and was ended early at the Main session's request. No BetterRecall crash in the run after B3. Summary in section 5 ("T9 summary"), budget numbers in section 6, new findings F13 to F15 in section 7. Next: the 0.4.6 performance-mode and Lite vs Full memory runs, set up in section 8.

## Contents
1. Machine
2. Access and ground rules
3. Logger
4. Tests
5. Results
6. Comparison with the RAM budget
7. Findings for code fixes
8. Next: 0.4.6 runs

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

Graphs: `Scripts\perf\soak_graph.py` (Python, matplotlib and numpy) reads the CSVs and writes one PNG per run (working set and private bytes per process, CPU %, GPU engine use and GPU/NPU memory, system memory), a `compare.png` across runs, and `summary.md` with median / p95 / peak per process, PID changes and logging gaps. A run is one label + build pair, or a `--window NAME=START..END` time slice (used for T9, whose `build` column says part2 on every row because the logger started before the upgrades). 648k rows take 12 s.

```powershell
python Scripts\perf\soak_graph.py J:\Agent\projects\optiplex-perf\soak-4day --out graphs --window "lite-hf2=2026-12-07 20:06:02.."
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
| 2026-12-09 14:27 | 0.4.5-beta.part3.hf2 | Lite | T9 | Soak ended (Main session request): BR-Soak stopped and disabled after 91.6 h, 648k rows at 500 ms; no BR crash in the run. hf2 medians, Full vs Lite: worker private 7.7 GB vs 4.1 GB, agent private 403 MB vs 146 MB, worker CPU 21 % vs 34.5 % of all cores (Lite OCR on CPU, flat all day), agent GPU 3D 29 % vs 0.5 %. Lite still loads the vision model. Summary and graphs: J:\Agent\projects\optiplex-perf\soak-4day (SOAK-SUMMARY.md, graphs\), made with Scripts\perf\soak_graph.py |
| 2026-12-09 04:06 | 0.4.5-beta.part3.hf2 | Lite | T9 | Desktop duplication lost access once ("access lost after 115198719 ms, 499706 frames", 0x80070005) and was back 1 s later on the same 1920x1080 iGPU output, with no agent restart. Cause: the main PC was installing updates and rebooting (03:59 to 04:34), so its SSH sessions to the Optiplex dropped and the headless virtual display lost access briefly. The Optiplex has no physical display and did not reboot. The 04:43 check-in was missed for the same reason. Also checked 05:37: worker still PID 5364 (up since 12-07 22:38), BR 4.33 GB private, PC 6.9 GB free, no crash. Agent CPU went over its 25 % diag limit for 1 min at 12-08 15:14 (103 %) and 23:29 (38 %), back under each time. Test rig: from 12-08 20:43 the hidden PowerShell tasks showed Windows Terminal windows over YouTube; fixed 20:45 by setting the default terminal to conhost |
| 2026-12-07 22:38 | 0.4.5-beta.part3.hf2 | Lite | T9 | Worker restarted by the agent, not a crash: "worker restart: models changed" at 22:38:34, then "worker up pid=5364 … in 9421 ms" and the embedder back on the GPU at 22:39:16. No download, prune or install line was logged since 20:10, so what changed in the models is unknown. No crash event and no ERR/WRN. Memory the same before and after (worker about 4.1 GB private). Checked through 2026-12-08 02:43: PID 5364 stable, 0 ERR/WRN, 8.3 GB free |
| 2026-12-07 20:04 | 0.4.5-beta.part3.hf2 | Full → Lite | T2, T9 | **Full phase end** (worker PID 4052, 12-06 23:10 → 12-07 20:03, no restart, no crash, no ERR): worker private min/avg/max 3 / 7,756 / 8,754 MB, working set avg 5,486 MB, CPU avg 22 %; agent private avg 409 MB; system available min 3,465 MB. Logs since 23:09: 177 WRN (126 audio drops, F9; 49 replay-text unchecked), 33,582 audio segments dropped in total. Stats in `K:\scratch\optiplex\results\full-phase-stats.txt`. **Switch** (UI locked, so through the file): quit event 20:03:54, agent stopped in 4.3 s; `inference.edition` full → lite in settings.json (backup `C:\perf\settings-full-20261207.json`; `ocr.engine` onnx and `log.level` debug kept); agent started 20:05:54 (first start at 20:04 failed on my side, quoting). **The edition took:** `diag config inference … edition=lite`; history kept (vector index 2,705 rows loaded; reindex queued 7,964 embeds). **Lite OCR:** at start the agent deleted `ocr/rec-br.onnx` ("removed what this PC does not use"), so OCR was unavailable 20:06:05–20:07:39 ("keyframes stored without text; text redaction off", F10); it then downloaded `rec-br-lite.int8.onnx` on its own (6.3 MB, 20:07:35–38). Lite OCR runs on CPU only (no iGPU file), 4.1–5.5 s per frame, and 9 keyframes were dropped by the CPU budget in the first 2 min (F12). **Not as planned:** the worker still compiled the image model (`embeddinggemma-2/vision.fp16.onnx`) and sits at 4.1 GB private, and no Full-only model was deleted: whisper 784 MB, nsfw 339 MB and the vision model stay on disk (F11). Capture continues (1 output, 1920x1080); audio transcription stopped; `kernel.errors.txt` not rewritten (still 12-06 22:32) |
| 2026-12-07 13:20 | 0.4.5-beta.part3.hf2 | Full | T9 | Display held at **1920x1080** on request: the user unplugged the DELL E1715S (1080p not offered with it, even in raw driver modes), and Windows went to 1920x1080 at about 13:19. New task BR-Res1080 (desktop session, at logon + every 2 min, `C:\perf\res-hold.ps1`) sets 1920x1080 back if anything changes it and logs only on change to `C:\perf\res.log`; tested by dropping to 1280x1024, restored by the next 2-min run (13:20:27). BR took both size changes with no restart (worker PID 4052) and no ERR; only the usual replay-text WRN. Screen now visible only over RDP and screenshots |
| 2026-12-07 06:43 | 0.4.5-beta.part3.hf2 | Full | T9 | Check-in: all running, console, 1 display, YouTube playing, CSV 5 s old, no crash events, no ERR, C: 158.7 GB free. Worker PID 4052 unchanged since 23:10, 7,528 MB private (8.26 GB at 00:43, 7.98 at 02:43, 7.73 at 04:43: slowly down); system 5.9 GB available. Screen is **1280x1024**, not 1920x1080, since the 23:06 boot: a DELL E1715S is now connected (5:4, 1280x1024 maximum; 1920x1080 not offered), so the 22:34 change can't be repeated. Capture has been 1280x1024 since 23:10. Jobs moved to this session on 12-07 (check-in 9a7378db, Lite switch 6cd4905a); ping watch re-armed 05:43 |
| 2026-12-06 23:14 | 0.4.5-beta.part3.hf2 | Full | T9 | Cause of the 21:48 and 22:41 power cuts (user): improperly seated RAM, made worse by the move; the user reseated the RAM. Session moved RDP → console with BR-Tscon at 23:13 (1920x1080 again). New 1-minute reachability watch on the main PC (`K:\scratch\optiplex\pingwatch.sh`, a background task in the Claude session; log `results\pingwatch.log`): 3 pings to 192.168.1.3 every 60 s; when all fail it prints a notice telling Claude to page the user with the unattended-notification skill, then logs the outage here and re-arms the watch once the PC answers |
| 2026-12-06 23:10 | 0.4.5-beta.part3.hf2 | Full | T9 | Second power cut: last agent line 22:41:04, PC unreachable at the 22:43 check-in, boot 23:05:58 (Kernel-Power 41, no clean shutdown). Recording gap about 22:41–23:09. User signed in over RDP from the main PC at 23:09:44, so the session is on RDP (1280x1024 RDP screen). Agent PID 8324 (23:09) and worker PID 4052 (23:10) started fresh; worker 384 MB, reindex starting. Logger and watchdog running, CSV 3 s old, YouTube playing, 1 Gbps, no crash events, no ERR. BetterRecall came back cleanly after two hard power cuts in one hour |
| 2026-12-06 22:40 | 0.4.5-beta.part3.hf2 | Full | T9 | Network test after the move: link 1 Gbps full duplex on both PCs. 1 GiB over scp: pull 11.1 s (92 MB/s, 737 Mbit/s), push 10.3 s (99 MB/s, 795 Mbit/s), about 8x the 11 MB/s before. e1dexpress link events only at the three boots (22:15, 22:18, 22:29), none since |
| 2026-12-06 22:34 | 0.4.5-beta.part3.hf2 | Full | T9 | Display set back to 1920x1080@60 on the user's request (`res.ps1`: ChangeDisplaySettings, saved to the registry; Windows sees a "Generic Monitor" and offers modes up to 5120x2880). BetterRecall followed within 0.2 s: "duplication up on output 0 (1920x1080)", replay rebuilt, HEVC 1920x1080@30. Screenshot shows YouTube at full size. Same test resolution as before the move |
| 2026-12-06 22:31 | 0.4.5-beta.part3.hf2 | Full | T9 | Back after the move. Power cut at 21:48:11 (Kernel-Power 41 / 6008, no clean shutdown), two short boots cut again at 22:15 and 22:18, last boot 22:29:35. Recording gap 21:48–22:30. Ethernet now 1 Gbps, still 192.168.1.3. Session 2 came back Disconnected with 0 displays; moved to the console with BR-Tscon at 22:31. Agent PID 7832 (22:30:13) and worker PID 12160 (22:30:34) started by themselves; UI not running (tray-started on demand). No ERR after the power cuts and no database recovery or corruption lines; "reindex resumed from previous session: 8983 ocr, 8570 embed". Capture came back at 22:31:31 ("replay rebuild: outputs changed"), but at **1024x768**, not 1920x1080: the screen at the new location differs or no monitor is connected. Replay encoder HEVC on the Intel MFT: the expected fallback, since the HD 630 (Kaby Lake) has no AV1 encoder (the AV1/VPL query fails at any size). Audio device still muted. Worker 6,395 MB private 1 min after start |
| 2026-12-06 21:58 | 0.4.5-beta.part3.hf2 | Full | T9 | Pause of about 30 min: the user moves the PC to another location with 1 Gbps networking (the 100 Mbps link, 12:48 row). Expect a gap in the CSV and in recording, and a reboot. Up to here: 21.6 h uptime, worker PID 12088 since 14:50 at 7.9 GB, no crash |
| 2026-12-06 18:43 | 0.4.5-beta.part3.hf2 | Full | T9 | Check-in: all running, console, 1 display, YouTube playing, CSV 4 s old, no crash events, no ERR, C: 160.8 GB free. Worker PID 12088 unchanged, 7,242 MB private, flat since 16:43; system 5.6 GB available. Since 16:43: 107 audio segments transcribed, 3,326 dropped (4,098 in total), about 3 % coverage (F9); 316 OCR ok, 5 OCR timeouts (34 s). Fixed check.ps1: it picked BR logs by LastWriteTime, which lags on files BR keeps open, so the 18:43 run missed the agent log and earlier runs counted whole files, not 2 h. It now picks logs by the date in the name and filters lines by timestamp |
| 2026-12-06 16:43 | 0.4.5-beta.part3.hf2 | Full | T9 | Check-in: all running, console, 1 display, YouTube playing, CSV 3 s old, no crash events, C: 160.7 GB free. Worker PID 12088 unchanged, 7,601 MB private / 2,932 MB working set; system 5.5 GB available, CPU 78 %. Audio (F9): the agent's queue is capped at 8 segments and drops the oldest; 772 segments dropped by 16:39:58 (15 at 16:09), against 31 transcribed since 16:10, so about 4 % of the audio gets a transcript. Memory stays bounded by the cap. 55 keyframes dropped by the CPU budget in 2 h |
| 2026-12-06 16:12 | 0.4.5-beta.part3.hf2 | Full | T9 | System audio test (user OK: one device, muted). 16:09:38 enabled the Realtek audio device (was PnP-disabled, problem 22); "Speakers / Headphones (Realtek)" active, other endpoints stay off. 16:11:04 muted it with the mute key (tray icon shows muted; the MMDeviceEnumerator COM class is not registered on this IoT LTSC image, so the endpoint-volume API failed, but BetterRecall's capture works). Transcription ok while muted: id=465 (16:10:35) and id=470 (16:12:08). First segment id=463 failed "Model loading" while Whisper loaded (18.7 s). Whisper large-v3-turbo runs on CPU: 22.5–26.6 s per 3–3.4 s segment, about 7–8x slower than real time (F9); load added 836 MB. Worker restarted 14:50:10 "models changed" (PID 11652 → 12088, normal after the downloads); 7,869 MB private at 16:13. No crash events |
| 2026-12-06 14:43 | 0.4.5-beta.part3.hf2 | Full | T6, T9 | Check-in: all running, console, 1 display, YouTube playing, no crash events, no new ERR (WRN lines are the known silero-vad, Developer Mode and CPU-budget ones). Worker PID 11652 (since 14:26) 6,292 MB private / 3,946 MB working set 16 min after start; system 6.8 GB available. The BetterRecall window (opened for the model download) covered YouTube from about 14:28 to 14:43; minimized at the check-in. Status bar now "Device: GPU · 3,989 waiting" (was "Not loaded" at 14:29) |
| 2026-12-06 14:34 | 0.4.5-beta.part3.hf2 | Full | T9 | Audio models added in Settings > Models (user request): Silero VAD 2.3 MB at 14:31 (3 files, 2 s), Whisper large-v3-turbo 822 MB at 14:32–14:33 (17 files, 87 s). The download dialog shows source, revision, size, destination, free space and the SHA-256 note. Worker restarted at 14:26:55 for "developer.mode changed" (PID 980 → 11652, up in 4.2 s). No transcription since 14:24:53: all audio devices on this PC are disabled (since 2026-12-05 19:16), and the 14:22–14:24 audio came from the RDP remote-audio device. BetterRecall logs nothing when system audio has no device to record (F8). Settings status bar shows "Device: Not loaded · ~4,020 waiting" |
| 2026-12-06 14:23 | 0.4.5-beta.part3.hf2 | Full | T7, T9 | Over RDP the user turned on Developer Mode (14:21:42), the unlock password went away with Developer Mode (user report; settings.json still shows `security.requireUnlock` true / `unlockMethod` password, so Developer Mode overrides it at run time) and turned on system audio transcription (14:22:14). Session moved back to the console at 14:23: capture recovered in 2 s (B4 not reproduced). Developer Mode no longer means fake inference (F6 fixed). Audio transcription fails: no silero-vad with Minimal models (F7). Worker 6,504 MB private |
| 2026-12-06 14:18 | 0.4.5-beta.part3.hf2 | Full | T1, T6, T9 | Upgrade part3 → hf2 mid-run, app running. Installer SHA-256 `7d504040…48f78aa` matches the release, NotSigned. Edition kept Full, Minimal models; Choose Models 2.1 GB vs Ready 2.4 GB (F2 still there). F3 (white header box during the bench and on Installation Complete) still there. Setup estimate: GPU 42 % busy. Installed 14:09; agent and worker restarted from the new install, no crash, no new ERR. Settings kept (`ocr.engine` onnx, `developer.mode` false). **Worker already 6,507 MB private 9 min after start**, while the release notes say a peak of 4.7 GB on a test PC: watch at the next check-in. Session handed to the user over RDP to turn on Developer Mode |
| 2026-12-06 13:01 | 0.4.5-beta.part3 | Full | T6, T9 | The 12:31 worker dump is unusable: its stream directory is all zeros, because the agent killed the worker before MiniDumpWriteDump finished. A PSS snapshot dump failed (`PssCaptureSnapshot` 1450, no resources: commit 14.2 of 18.7 GB used, clone needs about 8.7 GB). New dump with the agent suspended (NtSuspendProcess, SYSTEM task, resumed in `finally`): worker PID 3996, 8,668 MB private, dump 12,839 MB in 227 s, worker kept running. Capture paused 13:01:24–13:05:10 (test action). Network fixed by the user before this |
| 2026-12-06 12:48 | 0.4.5-beta.part3 | Full | T9 | **Network incident (not a BetterRecall fault):** the Optiplex Ethernet link (Intel I219-LM) dropped twice, at 12:48:46 and 12:49:30 (System log e1dexpress 27/33), and runs at only 100 Mbps. The dump copy to the main PC broke at 9.9 GB and was resumed with sftp `reget`. App, logger and watchdog not affected. Suspect the cable or switch port (possibly from the 2026-12-05 22:33 physical bump) |
| 2026-12-06 12:43 | 0.4.5-beta.part3 | Full | T6, T9 | Check-in: all running, console, 1 display, YouTube playing, no crash events, no new ERR (the "output gone" and "developer mode" WRN lines are from 10:01–10:07). Worker restarted at 12:32 (PID 3996, see 12:31) is already back to 7,490 MB private / 6,282 MB working set within 10 min: the high memory comes back right after models load and the reindex resumes, it is not a slow leak alone. System 4.2 GB available, sys_cpu 63 % |
| 2026-12-06 12:31 | 0.4.5-beta.part3 | Full | T6, T9 | Worker memory still growing: 10,348 MB private / 7,858 MB working set (8,336 MB at 10:43), system 3,990 MB available. Full memory dumps for the user (`comsvcs MiniDump full`): agent 690 MB in 10 s, worker 12,273 MB in 95 s, plus all logs, in `C:\perf\BR-Debug-20261206-1231` (copied to the main PC at `C:\BR-Debug`). The dump froze the worker; system memory hit 98 % and at 12:32:39 the agent restarted it ("worker not answering (ocr for 94 s, 2 waiting)"), new PID 3996, up in 6.5 s, OCR ready in 17 s. Restart caused by the test, not a product fault; it reset worker memory to 476 MB |
| 2026-12-06 10:43 | 0.4.5-beta.part3 | Full | T4, T6, T9 | Check-in: all running, console, 1 display, YouTube playing, no crashes, no ERR. Worker (PID 4308, since 10:11) still 8,336 MB private / 6,239 MB working set; system 5.4 GB available. BetterRecall OCR on the HD 630 is slow: 10.3 s average per capture over the last 10 min (max 14.1 s), about 6 per minute. Image embeds 4 s each, and only 33 since 10:11, the last at 10:20, so the 9,380-capture reindex is barely moving. 56 keyframes dropped by the CPU budget in 2 h. Leftovers from before: "dev mode: guard not enforced" and "developer mode is on" WRN (09:55–10:11 only) |
| 2026-12-06 10:11 | 0.4.5-beta.part3 | Full | T4, T9 | `ocr.engine` windows → onnx (user request, 10:07), then `developer.mode` → false (10:11; user request) because Developer Mode had put the worker on fake inference since 09:55:32 (finding F6). App quit cleanly in 1 s both times. Real inference back at 10:11:17. **B2 fixed:** `rec-br.onnx` loads on the iGPU (OpenVINO GPU, 10.2 s), no dictionary errors, first OCR calls 0.3–30.6 s while the GPU kernels compile. Agent: "embedding model changed, space updated; old-space rows await reindex", reindex 9,479 OCR / 9,380 embed queued, so the fake vectors get replaced. **Memory:** worker 8,200 MB private / 7,462 MB working set at 10:14:45 during that reindex, system 3,313 MB available, commit 13.5 GB (part2: worker 4,010 MB). Watch whether it falls after the reindex |
| 2026-12-06 09:56 | 0.4.5-beta.part3 | Full | T9 | User turned on Developer Mode over RDP (09:54–09:55: unlock password set, worker restart "developer.mode changed"); session moved back to console 09:55:49. **Fail:** capture stuck on "output gone" from 09:55:51 (finding B4); quit event ignored (B5). Agent dumped, BetterRecall force-killed and restarted 10:01:35, capture up on 1920x1080 at 10:01:36. Recording gap about 09:55:51–10:01:36 |
| 2026-12-06 09:36 | 0.4.5-beta.part3 | Full | T1, T9 | Upgrade part2 → part3 mid-run, installer from the GitHub release (SHA-256 `6d2a9e38…3d36e4e98` checked; Authenticode: not signed), app left running. B1 ACL workaround removed first. Edition kept (Full), Minimal models: 2.1 GB on Choose Models, 2.4 GB on Ready to Install (F2 smaller but still there), 1.27 GB downloaded at about 4.5 MB/s. F1 header shift and F3 white header box still there. Setup estimate: GPU about 43 % busy (target 20 %). Complete 09:50. **B1 fixed:** no `kernel.errors.txt` anywhere in the install folder, no new integrity.log entry. New agent 09:45:50, worker 09:47:31 ("worker restart: models changed"); worker 4,495 MB private (part2 4,010 MB). No crash events; only WRN "keyframe dropped by the CPU budget" and one OCR download refused while Setup downloaded. Still on `ocr.engine=windows` (B2 workaround), so the part3 OCR fix is not tested yet. Session handed to the user over RDP to turn on Developer Mode |
| 2026-12-05 22:33 | 0.4.5-beta.part2 | Full | T9 | **Physical incident (not a BetterRecall fault, user report):** the PC froze after a physical bump at 22:33:26 (logger's last row 22:33:25.769; TV clock frozen at 10:33 PM), hard reset ~23:07, Kernel-Power 41 at 23:08. Just before: agent 415 MB / worker 4,006 MB private, system CPU 22 %, 7.9 GB available, so no memory or CPU run-up. Data gap 22:33:26 until the next sign-in. Only other logger gap that evening: 16 s at 22:13. Recovery: user signed in over RDP 23:10, session moved to console, store opened in 1,424 ms (TPM) without errors, duplication up at 1920x1080, no kernel.errors.txt. The "host unreachable" seen from the main PC during the outage was the freeze itself; as a precaution 23:13 the PC got a fixed local address (DHCP off) |
| 2026-12-05 20:43 | 0.4.5-beta.part2 | Full | T9 | Check-in 1: all running, YouTube playing, console, 1 display, 178 GB free. Worker restarted once at 19:49:44 ("worker restart: models changed", planned). Since run start only 5 "keyframe dropped by the CPU budget" warnings. Agent 244 WS / 386 private MB, worker 2,233 WS / 4,004 private MB (working set trimmed, private flat). A worker crash before the run start was found in the event log: B3 |
| 2026-12-05 19:49 | 0.4.5-beta.part2 | Full | T9 | Run start. Deviations from a plain install, all logged in `C:\perf\phases.txt`: ACL deny create-file on `install\worker` (B1), `ocr.engine=windows` (B2), `log.level=debug`, no unlock password, audio devices off, Windows update reboot pending |

### T9 summary (2026-12-09)

Logger 2026-12-05 18:52 to 2026-12-09 14:27: 91.6 h, 648,257 rows at 500 ms, stopped with `Stop-ScheduledTask` (at most the last 10 s of buffered rows lost). Raw CSVs and `phases.txt`: `C:\perf\soak` on the Optiplex and `J:\Agent\projects\optiplex-perf\soak-4day`; graphs and full tables in `graphs\` there (`all.png`, one PNG per phase, `compare.png`, `summary.md`).

| Phase | Window | Hours |
|---|---|---|
| Full part2 | 12-05 19:49 to 12-06 09:37 | 13.8 |
| Full part3 | 12-06 10:15 to 14:02 | 3.8 |
| Full hf2 | 12-06 14:19 to 12-07 20:04 | 29.8 |
| Lite hf2 | 12-07 20:06 to 12-09 14:27 | 42.4 |

hf2, Full vs Lite (MB; CPU in % of all four cores; GPU in % of one engine):

| | Full median | Full peak | Lite median | Lite peak |
|---|---|---|---|---|
| Agent working set | 375 | 460 | 107 | 172 |
| Agent private bytes | 403 | 473 | 146 | 183 |
| Worker working set | 5,456 | 7,555 | 2,591 | 4,129 |
| Worker private bytes | 7,728 | 8,754 | 4,110 | 4,394 |
| Agent CPU, mean / p95 | 4.5 / 14.0 | 46.9 | 3.5 / 18.4 | 47.8 |
| Worker CPU, mean / p95 | 21.0 / 48.8 | 407.5 (bench) | 34.5 / 43.6 | 70.0 |
| System CPU, mean | 44.2 | | 57.9 | |
| PC available memory | 5,606 | min 3,465 | 7,360 | min 6,472 |
| Agent GPU 3D, mean | 29.4 | 67.8 | 0.5 | 0.8 |
| Worker GPU 3D, mean | 37.5 | 91.5 | 8.9 | 87.7 |

- Lite: worker PID 5364 for 39.8 h (one restart at 12-07 22:38, F15). Worker private bytes flat at 4.1 to 4.2 GB, agent private 146 to 152 MB: no leak in either. The worker working set rose in steps (1.2, 1.7, 2.3, 2.7 GB) over the first 16 h with private bytes flat: pages coming back, not new allocations.
- Full part2 (Windows OCR, B2 workaround): worker 3.6 GB working set / 4.0 GB private, CPU 1.7 %. Full part3: worker up to 10.4 GB private after the reindex started; the 12-06 12:30 to 13:05 peak (PC commit 25 GB, 127 MB available) is from the full memory dumps, not BR.
- Agent CPU went over the 25 % diag limit for about 1 min at 12-08 15:14 (103 % of one core) and 23:29 (38 %), and once on 12-09 between 04:43 and 06:43; back under each time.
- Logging gaps of 35, 20, 10 and 25 min: the physical-bump freeze (12-05 22:33), the move (12-06 21:58) and the RAM reseat (12-06 22:19 to 23:10). Not BR. The PID changes on 12-05 and 12-06 are installs, setting changes and Developer Mode toggles.
- Check-ins every 2 h from 12-07 to 12-09 14:27 (`K:\scratch\optiplex\results\checkins.log`, a screenshot each): all passed, YouTube playing, 1 display, console session, no crash event. One missed (12-09 04:43) while the main PC installed updates.

**Captures per minute.** The agent does not log each capture, so the count comes from the worker log: every capture gets one `op=ocr` request, plus `op=embed_image` (Full) or `op=embed_text` (Lite). Counted per hour from `worker-*.log` (12-06 to 12-09; the 12-05 part2 logs were already rotated out), file `J:\Agent\projects\optiplex-perf\soak-4day\ops-hourly.txt`, script `K:\scratch\optiplex\opshourly.ps1`. Same YouTube load in every phase.

| Phase | Hours | Captures OCR'd per min | Per hour min / median / max | OCR time each | OCR busy | Embeds per min | Audio segments per min |
|---|---|---|---|---|---|---|---|
| Full part3 (reindex, 12-06 11 to 13 h) | 3 | 5.1 | 275 / 313 / 324 | 11.1 s | 94 % | 0.5 image | – |
| Full hf2 (12-06 15 h to 12-07 19 h) | 29 | 2.8 | 30 / 171 / 228 | 13.2 s | 61 % | 1.45 image (3.7 s each) | 0.8 (Whisper on CPU, 19.1 s each) |
| Lite hf2 (12-07 21 h to 12-09 13 h) | 41 | 8.7 | 406 / 523 / 582 | 6.2 s | 90 % | 9.0 text (0.7 s each) | – |

Lite stored and processed about 3x as many captures per minute as Full on the same screen, so the per-minute numbers above are not like for like. Per capture (hf2, from the mean CPU and GPU above):

| Per capture | Full | Lite |
|---|---|---|
| Worker CPU time | 18.1 s (includes Whisper, about 0.8 segments/min) | 9.6 s |
| Agent CPU time | 3.9 s | 1.0 s |
| Worker GPU 3D engine time | 8.1 s | 0.6 s |

So Lite is cheaper per capture on every count; its higher CPU per minute (F13) comes from taking 3x the captures, with OCR busy 90 % of each hour, so the OCR queue is close to full all day. Full's 30-capture hour (12-06 22 h) is the move and RAM reseat. Whether captures were dropped before the worker (agent-side drop counters) is not in these logs; the 0.4.6 runs read the diagnostics counters for that.

## 6. Comparison with the RAM budget

Budget from `v0.4.6-plan.md` section 5 (steady capture, UI closed):

| Part | Target | Optiplex Lite | Optiplex Full (Minimal) |
|---|---|---|---|
| Agent | ≤ 250 MB working set | 107 / 146 MB | 375 / 403 MB |
| Worker | ≤ 600 MB | **2,591 / 4,110 MB** | **5,456 / 7,728 MB** |
| UI | 0 closed / ~90 open | 0 (closed) | 0 closed; 20 / 98 MB open |
| Total | < 1 GB | **2,698 / 4,256 MB** | **5,831 / 8,131 MB** |

Filled from T9 on 0.4.5-beta.part3.hf2: medians, working set / private bytes. Lite is 4.3x the budget, Full (Minimal) 8.1x, both from the worker. Both working set and private bytes are given, since the metric is still open (`v0.4.6-plan.md` section 7).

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
- **B4 (high, capture loss, part3, reported 2026-12-06 10:03):** after an RDP session goes back to the console (`tscon 2 /dest:console`), screen capture stops and never comes back on its own. Agent log: going to RDP at 09:54:24 "duplication on output 0 lost" → "output gone" → 09:54:27 "replay rebuild: outputs changed" → "duplication up on output 0 (1280x1024)", so that direction recovers in 3 s. Going back at 09:55:49: "lost" → "up on output 0 (1280x1024, again after access lost #1)" → 09:55:51 "failed: output gone; trying again every second", then only "output gone" once a second for 5 min, with no "outputs changed" rebuild. The PC showed the 1920x1080 desktop the whole time. Nothing was recorded until the restart, and the log shows no user-facing notice. Restart at 10:01: "duplication up on output 0 (1920x1080)" at once. Suspected area: `br-agent/src/capture/output_capture.rs:841-847` matches the output by `device_name` captured at build time, and the outputs-changed rebuild did not fire for the RDP → console change (WM_DISPLAYCHANGE / `WTS_CONSOLE_CONNECT` handling in `host/agent_host.rs:2145`, `host/message_window.rs:790`). A persistent "output gone" could itself trigger an output rescan.
- **B5 (medium, part3, reported 2026-12-06 10:03):** the agent ignored the quit event while B4 was going on: "quit event set" logged at 09:59:16, all three processes still running at 10:00:52; force-killed at 10:01. Full dump `C:\perf\dumps\agent-quit-hang-1000.dmp` (618 MB, 36 threads) on the Optiplex. Suspected area: shutdown waits on the capture thread stuck in the B4 retry loop. Unknown whether a tray Quit hangs the same way. A normal quit (no stuck capture) took 1 s twice at 10:07 and 10:11.
- **F6 (medium, part3, by design but surprising):** turning on Developer Mode silently switches the worker to fake inference (`effective_fake_inference` in `br-contracts/src/developer.rs:221`: in release builds fake follows `developer.mode`). From 09:55:32 the worker logged `fake=True` / `ep=fake`, OCR calls returned in 0.0 ms with no text, image embeds took about 9 ms, worker private memory was 2 MB, and the background re-embed for the new search model ran about 2,379 captures through the fake embedder. Not checked: whether the Developer Mode warning says AI results become fake. Recovery works: after Developer Mode off the agent logged "embedding model changed, space updated; old-space rows await reindex" and queued 9,380 embeds. Also, the agent's `diag config inference` line keeps printing `fake=false` while the worker runs fake. Suggest: say on the Developer Mode prompt that AI results become fake, show a banner while it is on, and print the effective value in diag.
- **F7 (medium, hf2):** system audio transcription can be turned on with Minimal models, which have no audio models. At 14:22:14 (`audio.system` false → true, set by the user in the UI) the agent started sending audio: 14:22:36 "transcribe system: the worker is behind, 8 segments wait and the oldest was dropped", then 14:23:11 worker `op=transcribe failed: Model not installed: silero-vad`. Audio is dropped with only log lines; not checked whether the UI warned or offered the download. Suggest: block the switch, or offer the model download, when the audio models are missing.
- **F8 (low, hf2):** with `audio.system` on and no enabled audio output device (all endpoints disabled; the RDP remote-audio device gone after the move to the console), the agent records nothing and logs nothing from 14:24:53 on: no warning, no notice that system audio has no source. Suggest: a log line and a status-bar or Home notice when system audio has no device.
- **F9 (medium, hf2):** on the i5-7500 Whisper large-v3-turbo runs on CPU only ("whisper on CPU"), 22.5–26.6 s wall per 3–3.4 s segment, about 7–8x slower than real time, with continuous system audio (a news stream). The agent caps the queue at 8 segments and drops the oldest, so memory stays bounded, but by 16:39 it had dropped 772 segments against 31 transcribed: about 4 % of the audio gets a transcript. Transcription also competes with OCR for the CPU budget. Evidence: worker log 16:10:35 and 16:12:08 (`run whisper … wall=22519.7 cpu=42265.6`). Suspected area: Whisper device choice (no iGPU/OpenVINO path) and no smaller model or back-pressure for weak PCs. Suggest: pick a smaller Whisper on Lite or weak hardware, and tell the user in the UI when most audio is being dropped.
- **F10 (high, privacy, hotfix candidate, hf2):** switching Full → Lite leaves the PC without OCR, and so without text redaction, until the Lite recogniser arrives. At the first Lite start the agent deleted `ocr/rec-br.onnx` (20:06:05.336, "models: removed what this PC does not use") before any Lite recogniser was on disk. It then logged "ocr unavailable (Model not installed: ocr.): keyframes stored without text; text redaction off until it is installed" (20:06:09) and only fetched `rec-br-lite.int8.onnx` at 20:07:35, so there was no OCR for 94 s. Here 1 OCR call failed and the screen showed only a news stream, so nothing sensitive was stored. On a PC with no network, or a slow one, the gap has no end. Same class as sweep 10 M1 (Lite → Full). The user guide says the replaced model "is removed once it is in". While OCR was missing the worker also logged "mem after load_ocr" every 2 s (48 lines in 90 s). Suspected area: the start-time prune in `br-agent/src/host/agent_host.rs:3938` runs before the edition's OCR download. Suggest: download the Lite recogniser first and prune after it loads, and hold or skip keyframes while redaction is off rather than storing them.
- **F11 (medium, hf2):** Lite still loads the image half of the model and keeps the Full-only models. After the switch the worker compiled `embeddinggemma-2/vision.fp16.onnx` on the iGPU (20:06:21) and held 4.1 GB private at 20:09 (Full average 7.76 GB). Whisper (784 MB), the NSFW models (339 MB) and the vision model all stayed in `models` after the start-time prune. The 0.4.2 plan section 9 says Lite is text-embedding only and that Full → Lite deletes the full models. The Settings switch (UI locked here, not tested) may do the delete. The settings.json path, and probably Setup `/edition=lite` over Full, does not. Suspected area: the worker model set and the prune list do not follow `inference.edition` for the embedder's vision part or the audio/NSFW components.
- **F12 (low, hf2):** on this PC Lite OCR is slower than Full OCR. `ocr: lite int8 has no file for iGPU; next device` → OCR on CPU, 4.1–5.5 s per 1920x1080 frame, while Full `rec-br.onnx` ran on the iGPU. With the CPU budget, 9 keyframes were dropped ("queue full") in the first 2 minutes of Lite. Suggest: ship an fp16 Lite recogniser for the iGPU, or let Lite on an iGPU PC pick the fp16 file. Update 2026-12-09 (soak, per-hour worker log counts): over the long run Full OCR averaged 13.2 s per capture (shared iGPU with the image embedder and Whisper on the CPU) and Lite OCR 6.2 s on the CPU, so Lite OCR was not slower in the steady state; the 4.1 to 5.5 s at the first Lite start stands.
- **Status on hf2 (2026-12-06 14:23):** F6 fixed: with Developer Mode on (14:21:42) the worker keeps real inference (image embeds about 3.5 s on the GPU, as before). B4 not reproduced: RDP → console at 14:23:03 logged "access lost" → 14:23:05 "replay rebuild: outputs changed" → "duplication up on output 0 (1920x1080)", capture back in 2 s.
- **F13 (medium, hf2, Lite):** the Lite worker uses more CPU than Full: 34.5 % of all four cores on average (about 1.4 cores), flat for 42 h with no idle dips, against 21 % in Full on the same YouTube load; system CPU 58 % vs 44 %. Lite OCR runs on the CPU (F12), but a flat line that long looks like constant work, not bursts per capture. Evidence: T9 summary, `graphs\lite-hf2.png`. Suspected area: the Lite OCR/index queue never drains (check the queue lag and captures kept per minute in the 0.4.6 runs), or CPU OCR re-runs on frames that changed little. Update 2026-12-09: explained by the capture rate. Lite OCR'd 8.7 captures per minute against 2.8 in Full, with OCR busy 90 % of each hour; per capture Lite used 9.6 s of worker CPU against 18.1 s in Full (T9 summary, "Captures per minute"). Open question left: why Lite takes 3x the captures of Full on the same screen (capture scheduler or change threshold per edition), and that the OCR queue runs near full all day.
- **F14 (low, hf2, Lite, to check):** in Lite the agent's GPU use almost stops: 3D engine 29 % to 0.5 %, video engine 7 % to 0.1 %, on the same capture load and display. Either capture preprocessing (scaling, keyframe compare) moves to the CPU in Lite, or far fewer frames are captured. Evidence: `graphs\all.png`, GPU panel at 12-07 20:06. Suspected area: the agent's capture path per edition; check captures kept per minute. Update 2026-12-09: not fewer frames; Lite captured 3x more. So the agent's capture-side GPU work (scaling, keyframe compare or encode) moves off the GPU in Lite, or the Full GPU use came from something Lite drops.
- **F15 (low, hf2, Lite):** the worker restarted at 12-07 22:38:34 with "worker restart: models changed" ("worker up pid=5364 ... in 9421 ms", embedder back on the GPU at 22:39:16), 2.5 h into Lite, with no download, prune or install line logged since 20:10. Suspected area: the models-changed watcher (a late file write from the 20:06 Lite model switch, or a timestamp-only change).
- **F3 (low, installer):** on "Measuring how fast this PC runs the AI models…" and "Installation Complete" the header shows a white box where the title should be. Evidence: `results\T1-bench-glitch.png`. Suspected area: wizard header repaint during the long bench step.
- **F4 (low, onboarding):** with Hello unavailable, the Security step shows the greyed "Windows Hello" radio as selected and "Password" unselected. Evidence: `results\onboard-4-security.png`. Suspected area: onboarding unlock-method default when `unlockMethod` = hello is unavailable.
- **F5 (info, Setup log):** `setup.log` ends with `wizard: Finish button found=false`. Purpose unknown; noted only.

- **F1 (nit, installer):** the "BetterRecall Setup" header (icon and title) sits about 38 px further right on System Check, Choose Models and Ready to Install than on Licence Agreement and Installing. Evidence: screenshots 2026-12-05 19:18–19:22 (icon at x 625 vs 662 on a 1920 px screen). Suspected area: `br-installer` wizard page header layout.
- **F2 (low, installer copy):** Minimal is "about 2.3 GB" on Choose Models but "about 3.6 GB" on Ready to Install; the real download was 2.33 GB. Evidence: `results\T1-ready.png`. Suspected area: the Ready page size sum in `br-installer` (perhaps it adds an unpacked or Full-only component).

## 8. Next: 0.4.6 runs

Asked by the Main session on 2026-12-09; start when the 0.4.6 build with performance modes (F1 to F5) is on the Optiplex (update through About > Version). Same load as T9: YouTube live in Chrome, console session, 1 display, UI closed.

- **Per run:** `sh K:\scratch\optiplex\perfrun.sh LABEL BUILD MINUTES` registers and starts task `BR-PerfRun` (same principal as `BR-Soak`): `C:\perf\br_soak.ps1` (the repo version, with GPU compute and GPU/NPU memory columns, copied 2026-12-09) at 500 ms for the given minutes into `C:\perf\runs`, and a line in `phases.txt`. Copy the CSVs to `J:\Agent\projects\optiplex-perf\runs` and graph them with `soak_graph.py`. Smoke-tested 2026-12-09 14:41.
- **P1. Performance modes:** throttled, low, normal, high, highest, fullSteam, 20 min each (`br settings set {"performance":{"mode":"<mode>"}}` or Settings > Inference & Performance). Per mode: the `diag perf:` lines at the start, memory and CPU graphs, captures kept per minute, OCR/index queue lag, dropped/unchecked counters from diagnostics, the storage estimate line in Settings.
- **P2. Memory, Lite vs Full:** 20 min each edition, soak graphs; agent and worker dumps after warm-up and at the end (`dumpbr.ps1` / `dumppss.ps1`, kept on the Optiplex or `J:\Agent\scratch`); private bytes, working set and commit per process; the model residency (worker memory line in diagnostics) and whether idle unload / trim happen; compared with the T9 numbers in section 6.
