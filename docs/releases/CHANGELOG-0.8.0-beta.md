# BetterRecall 0.8.0-beta: changelog (optimizations, fixes and problems)

Covers `v080` after 0.7.1-beta. Contains all of 0.7.1 (`docs\releases\CHANGELOG-0.7.1-beta.md`); fixes that 0.7.1 also has are listed there (here as `85cc0db7` settings after a crash and `3d0f3642` "Delete everything" without Windows Hello). The passphrase without Windows Hello, the recovery code on the locked screen and the fixes of dialogs, lists, text wrap and the search shortcut are there too, and so are the new passphrase that is asked for twice, the pages after a passphrase unlock, the menus and the Timeline filter text. Sources: `docs\v0.8.0-plan.md`, the commit log, the measurements and the reviews of 2026-12-22 and 2026-12-23.

Status is "fixed" unless an entry says otherwise. "Review" marks a correction the second agent asked for. IDs start again in every sweep and batch. Optimization and duplicate IDs are those of `docs\v0.8.0-plan.md` section 3.

## New

- **privacy.requireTextRecognition** `97357a10`: Setting "Save only with text recognition", on by default (decision of the user 2026-12-23). On: without the text recognition model, screens are dropped and replays stay black while a text redaction is on, as in 0.7.1. Off: they are kept without text redaction, and a banner says so. A read that fails for a moment still drops the screen. Turning it off is guarded and asks first.
- **Explicit-content filter** `5dce3b42` `0b7bbb90`: `privacy.nsfwThreshold` is used from 0.3 up (was 0.5). A stored lower value acts as 0.3. One range for slider, check and worker (F14).
- **Setup** `489e7638` `5bf5476f`: When only the data is left on the PC, Setup asks whether to install the app or delete the data. Deleting needs the same tick as in an uninstall, and a PC without any sign of the app.

## Optimizations

What was slow and the fix for each ID: `docs\v0.8.0-plan.md` section 3.

Measured on the development PC at `abfd537f` against 0.7.1 at `454ef67b`, median of 7 runs, sizes once. The fixes that came later are not in these numbers. Store values: a copy of one 0.7.1 store with 100,000 captures. Only results marked as a gain are listed. "Cost" is the price in the same measurement.

### Store

| ID | Commit | Measured | 0.7.1 | 0.8.0 | Cost |
|---|---|---|---|---|---|
| L2 | `13cc93ad` | open | 1,465 ms | 100 ms | first open once 1,469 to 4,415 ms; store one vector 0.286 to 0.406 ms |
| L5 | `13cc93ad` | maintenance after a clean stop | 519 ms | 2.55 ms | close 2.05 to 3.83 ms |
| L4 | `13cc93ad` | app and site lists of the search window | 775 ms | 36.4 ms | database file 711 to 731 MB |
| L3 | `13cc93ad` | find screens without a vector | 1,252 ms | 49.4 ms | |
| L1 | `13cc93ad` | count screens with old text | 369 ms | 0.02 ms | |
| L1 | `13cc93ad` | count old vectors | 1,415 ms | 0.02 ms | |
| L6 | `13cc93ad` | Timeline page of 5,000 | 73.8 ms | 3.51 ms | |
| L12 | `13cc93ad` | purge preview, one app | 361 ms | 0.29 ms | |
| B2 | `13cc93ad` | next jobs, short queue | 369 ms | 0.04 ms | |
| F22 | `13cc93ad` | longest wait of a capture while vectors are shortened | 9,051 ms | 88.5 ms | whole run 9,051 to 10,865 ms |
| F22 | `13cc93ad` | extra memory while vectors are shortened | 309 MB | 0.9 MB | |
| L11 | `13cc93ad` | delete 6 days of captures | 82,970 ms | 9,620 ms | delete 2 hours 1,331 to 1,485 ms |
| L11 | `13cc93ad` | longest wait of a capture during that delete | 82,970 ms | 2,590 ms | |
| B3 | `13cc93ad` | hourly thinning after the first of the day | 319 ms | 0.21 ms | first of the day 4,628 to 5,065 ms |
| L7 | `13cc93ad` | count the store for the status, every 5 s | 1.24 ms | 0.1 ms | store one capture 0.169 to 0.187 ms |

L13 (filter of a text search answered from memory, `13cc93ad`) is no gain: a filtered text search takes 10.2 ms instead of 9.83 ms.

### Worker and models

| ID | Commit | Measured | 0.7.1 | 0.8.0 |
|---|---|---|---|---|
| K1 | `b6168685` `cf965cab` | text of a 1080p screen, GPU | 1,779 ms | 1,075 ms |
| K1 | `b6168685` | text of a 1080p screen, CPU | 8,113 ms | 7,637 ms |
| K1 | `b6168685` | peak private memory while reading | 3,787 MB | 3,556 MB |
| K8 | `96730774` | text recognition beside filter and embedder | 16,081 ms | 1,135 ms |
| K8 | `96730774` | longest wait for the engine | 14,910 ms | 0.54 ms |
| K13 | `ef8facd2` | load the tokenizer | 141 ms | 41.2 ms |
| K13 | `ef8facd2` | private memory of the tokenizer | 92.8 MB | 25 MB |
| K2 | `b12f6151` | resize 1440p to 960x544, same bytes | 18.2 ms | 11.2 ms |

### Agent

| ID | Commit | Measured | 0.7.1 | 0.8.0 | Cost |
|---|---|---|---|---|---|
| B19 | `480ef247` | one localhost API request | 109 ms | 1.21 ms | stop 0.16 to 0.6 ms |
| B19 | `480ef247` | wake-ups while idle | 9/s | 0 | |
| K12 | `4ef80e38` | redaction of 1,000 text lines | 42.4 ms | 6.07 ms | |
| L8 | `168d24ed` | 2,000 events, 50 rules with full history | 3,124 ms | 35.8 ms | |
| L9 | `180d2c08` | 100 looks for started and ended programs | 2,257 ms | 6.45 ms | |
| K3 | `b4271e5f` | one round of GPU counter reads | 5.74 ms | 3.28 ms | |
| L17 | `b6cdfd9d` | RAM kept after a busy moment | 196 MB | 146 MB | |
| J8 | `b841c179` | 20,000 log lines, worker | 1,452 ms | 63.4 ms | |
| J8 | `b841c179` | 20,000 log lines, agent and app | 89.4 ms | 64.9 ms | |
| M4 | `299b3f71` | agent prepares a 1440p screenshot | 255 ms | 95.7 ms | picture 0.87 to 1.42 MB |
| M4 | `299b3f71` | window decodes it | 80.2 ms | 18.2 ms | |

### Window

| ID | Commit | Measured | 0.7.1 | 0.8.0 | Cost |
|---|---|---|---|---|---|
| M5 | `eceabf26` `81f95f14` | wake-ups in the tray | 161/s | 11.3/s | |
| M5 | `81f95f14` | processor work in the tray | 6.83 Mcycles/s | 1.13 Mcycles/s | |
| M6 | `f364d888` | graphics memory of the first progress ring | 43 MB | 2 MB | |
| M7 | `3f3df60f` | frame of the Audit page, 500 rows | 19.2 ms | 0.27 ms | |
| D6 | `25d5c637` | one key in the Timeline filter, 5,000 captures | 15.1 ms | 0.04 ms | |
| D8 | `2063bd86` | Copy image, 1440p | 68.9 ms | 29.3 ms | |
| D8 | `2063bd86` | saved PNG | 10.5 MB | 5.33 MB | |
| D24 | `0f5b0748` | timer ticks with a paused clip | 62.5/s | 0 | |
| H33 | `0f5b0748` | wake-ups of the decoder, paused clip | 82.7/s | 0.25/s | |
| D33 | `ea7b75c8` | frame of the details with 8 KB of text | 0.77 ms | 0.71 ms | |
| D36 | `8e1cfd58` | searches for a word of 10 letters | 10 | 1 | search starts 120 ms after the last key |
| M3 | `0a097d17` | size of BetterRecall.UI.exe | 64,898 KB | 58,932 KB | |

D36 is also in 0.7.0 and 0.7.1; the 0.7.1 value was measured before that.

### Setup, start and build

| ID | Commit | Measured | 0.7.1 | 0.8.0 | Cost |
|---|---|---|---|---|---|
| M1 | `3632fef1` | Setup with the same files | 142 MB | 107 MB | Setup program without files 3,932 to 4,308 KB, 9 more crates |
| M1 | `3632fef1` | silent install | 1,742 ms | 1,397 ms | |
| F9 | `4246e056` | start check, warm file cache | 174 ms | 66.1 ms | |
| F9 | `4246e056` | start check, cold, NVMe drive | 405 ms | 229 ms | |
| M2 | `3fca4d75` | files of the install | 1,111 | 68 | |
| M2 | `3fca4d75` | start check, one licence file instead of many | 75.3 ms | 37.9 ms | |
| J15 | `b5a66be5` `a4bf752b` | crates built for four programs | 568 | 536 | |
| M8 | `6d5c3040` | conformance test run | 116 s | 65.2 s | |

F9 on a hard disk with a cold file cache stays the same (9.6 and 9.3 s).

### Built, no gain claimed

- C17 (`ef8facd2`): not counted as a gain of its own.
- A8 (`2dd0011d`) and F13 (`18a6a220`) remove duplicates. A8 is not slower. In F13 the update of the shared model lists is slower.

### Reviews of the optimizations

- **S1 to S4, S6, S7, L5** `61190c64`: Stopped and failed store runs clean up after themselves. A store opens on a full drive, and the one-time update says how much space it needs.
- **R1 to R5, S6** `4abdcb23`: Each purge works through its own rows, and maintenance finishes a stopped one.
- **R2** `e2f67b3b`: A purge in steps waits once for each busy image file. Its rows go also when a trace can't be deleted.
- **L7** `ba47af6e`: A short lock of a reader no longer fails an embedding.
- **D36** `7da5e36f`: An emptied search box, or Ask, forgets the running and the waiting search.
- **M7** `dab59b65`: Refresh on the Audit page keeps the scroll position.
- **M6** `d3d45253` `5f849a1c`: The turning ring shows no pixels of its neighbours.
- **L9** `a2e1c39f`: A skipped process id is tried again once a minute.
- **K3** `31cf88b2`: A GPU average over a long pause is not used.
- **L17** `63c192b3`: The working set minimum falls when no frame is held.
- **J9** `1a9f2627`, **M8** `4ac44773`, **M2** `2945b383`, **F5** `a5952994`, **F19** `d00304f5`: Corrections of the build and test scripts.

## Duplicates and dead code

- **A8** `2dd0011d`: One black-out mapping and one submit check for both replay paths.
- **A14** `f402018b` `4ab510dc` (review): One list of steps after the store opens, run once per opened store.
- **A17, F21** `d4fddfdd` `1eefb4c4` (review) `23fd8ab2`: One runner with a time limit for the approval windows. The agent waits 5 s longer than the countdown shown.
- **B20** `2ee5b272` `8a71eda8`: One Recall Gate subscription for pipe and HTTP. It stays open while the agent sends no events.
- **B21, C20, L15, J7** `b9c9856f` `0733368b`: One time parser, pipe opener and line reader. After a read that timed out, the previous reply is not returned again.
- **B22** `48a14b02`: One lockout rule and one constant-time compare.
- **B24** `8b8ef3de`: One DPAPI secret file for the API key, integration secrets and API token.
- **B25, F18, L16** `2ee5b272` `c0dcdcff` `b9c9856f` `48a14b02`: Small helpers shared, unused ones removed.
- **C14, J6** `281b86ff`: Old dark-mode wizard and dialog templates removed from Setup.
- **D3** `74ec4553`: Hidden notices are saved one at a time, so two closed at once stay closed.
- **D35** `3215850d`: The Settings page checks text settings with the shared rules.
- **D38** `122841fe` `74ec4553`: Save dialogs find Documents, Downloads and Videos through Windows.
- **D40** `9ad20172`: One layout lookup for the conformance tests.
- **F5, F19** `51b38663` `5d99253d`: The model catalog generator makes the shipped catalog again; one helper file for the scripts.
- **F13** `18a6a220` `20013864`: One atomic file writer, and a lock around the shared model lists.
- **F14** `46faaa7c` `abfd537f`: The window uses the settings types of the agent.
- **F15** `7f66465b`: One table of model memory estimates.
- **F17** `c5963490` `d717e472` `abe5d2c5` `70a482cd` `82252d13`: One text for sizes with the decimal mark of the Windows region. Sizes compared with the storage limit stay in its 1,024 units.
- **F20, J5, K15** `d675d081` `79b0ecf7` `743ff760` `5685ca44` `4ae57ea2`: Unused functions removed; release builds leave the mock agent out.
- **H23** `c1edaf68`: One Start BetterRecall action for both windows.
- **H24, F21** `ddf8a471`: One module for copy, save, delete and describe. "Save as" in Timeline checks the lock before it writes. Copying a sound capture without a transcript no longer puts an empty text on the clipboard.
- **J3** `63d90d5d`: One table for the guarded privacy settings.
- **J4** `f5003601`: The window uses the error texts of the agent.
- **J8** `b841c179` `54dd7ee1` `5aa4e1eb`: One log writer. A log file that was deleted while open is opened again.
- **J9** `1e41caa6`: The developer search for libraries is not in release builds.
- **J10** `41a9fe5d`: One shortcut parser and key table.
- **J11** `8a71697e`: Notification names live only in the window.
- **J13** `f2bffab7` `9118525d` (review): The pipe action of Recall Gate uses the shared pipe stream.
- **J14, M10** `9d07df32` `648bf0f0`: One helper for free space and one for the Windows build; one copy of the Win32 helpers in Setup.
- **K7** `96730774` `8c93227a`: One explicit-content gate for both image operations.
- **K9** `c6d982ff`: The text recognition retry that never ran is gone.
- **K11** `2489b59b` `d603b838`: One helper each for thread stop, screen lookup, process list and worker benchmark.
- **L14** `9b094c42`: One signature check for registered DLLs. The LSA check keeps read errors.
- **M11, M12** `f364d888` `079da285`: One trigger for the date and time pickers; one helper per window for events.
- **D-12** `423ca845`: The unused image deferral is gone.
- **F1 to F4 of the check for new duplicates** `5aa4e1eb` `e6798a00` `02248fb1` `c8d00ffa`: Day-old temporary files are deleted at start. Only files that are in use are tried again.

## Sweep 22 on 0.8.0

- **S1** `dad340ce`: A running export with captures of a purge in steps is cancelled.
- **S2** `1762c1a7`: A damaged image file set aside during a stopped purge goes with the purged captures.
- **R4** `cb8ccfe1`: A purge that stops early tells at once which captures go.
- **M1** `28bdf5c4`: Thinning counts as done only when no day failed.
- **M2, R3** `700a6e4b` `7613672a`: Maintenance goes on when the text index can't be cleaned, and tries that at most twice per run.
- **M5** `d353eacc`: One comment on the purge fence.
- `48bfb8b4`: Retention and the rest of a stopped purge wait once for a busy month file.
- **D1, B2** `20248df7` `2bc9f969`: Temporary files of 0.7 are deleted too, "Delete everything" removes all temporary copies of the rules, and a file replacement that stopped halfway is tried again.
- **U1, U4** `8806c2ed`: A replay shows its picture again when you return to the page. The statistics no longer keep its timer running.
- **U2, U3** `d3385efa`: Start BetterRecall comes back after an agent that is not trusted. No failure message after a good start.
- **AG1, AG2** `8a0864e9`: An unknown GPU load waits for a second read. GPU counters that could not be opened are tried again after 60 s.
- **A1 to A4** `0e8ac749`: GPU counters that stop working are opened again, and a wait for the GPU keeps its time.
- **AG3, AG-O1** `2ebedf7c` `faf5916e` (review G-R4): A program that took over a process id is seen at once.
- **W2, X5** `d24f0b5f`: Only an installed model makes room, and a busy model leaves when its run ends.
- **E5 of sweep 21** `d08e08a8`: A client config changed by another program during the retries is kept.

## Small open problems

Collected in `docs\v0.8.0-plan.md` section 4.

### Privacy and data

- **A5** `3d3b3f82`: A replay is silent until a new sound session is known.
- **A4** `900c6cc9`: The video of an unplugged monitor stays for the replay length.
- **C6** `0ecf12ca`: An export waits for a running delete before it ends. **Review ST-8** `7e2f9399`: It can be cancelled while it waits.
- **C4, R8** `1b2479cf`: Capture goes on with a month file that the key doesn't open. Files set aside count for the storage size and its limit.
- **Review ST-1, ST-2** `c72aa9db`: A file set aside goes with the captures it can hold, so making room no longer deletes newer captures.
- **Review ST-3** `ca2348d5`: The retry of a panic delete sees an unreadable file set aside before it.
- **Review ST-4** `8dfe2d42`: A log moved away goes with a delete of its captures.
- **Review ST-5** `9b95f213`: One notification when a month file is set aside. Bringing such a file back is not built.
- **G5-5** `e067b775`: The shown number of search vectors counts the one deleted with a redacted picture.
- **D-15, restart** `1efb0d47`: When BetterRecall restarts after a redaction was turned on and before every screen was read, the unread screens start black. Before, only the window in front was hidden. With "Save only with text recognition" off and no model, they open after the first try.
- **N4** `81609282`: An unfinished export is remembered with the serial number of its drive. `d18f10bb` drops a comment.
- **N6** `125df0ea`: Wrong tries are kept in a second file while the first one is held. **Review ST-6** `bb988e8d`: A count that can't be read gives no free tries.
- **I rest** `67d3feac`: An earlier replay folder that became a link stays known after "Delete everything".
- **K-R1, K-R3** `01f300f4`: Settings shows the key protection in use after a change that was cut off. A change to Automatic without a TPM raises a notice.
- **Remote connection, B18** `8f467696`: A passed sign-in prompt ends a lock that Windows did not end. Store maintenance has its own thread. **Review ST-7** `33fb10d1`: A lock at the same moment is not undone.
- **W2** `76aaedb6` `8881253a`: Reading the settings waits for a save that is halfway. Old temporary files are deleted only after the settings are read.

### AI, MCP and Recall Gate

- **E7, E14** `0f25791a`: A cancelled request stops. A request that changes something is not sent twice after an update.
- **D13, W2-2** `6933b090`: Timers run on a steady clock, and an answer that came in time beats its time limit (that part is also in 0.7.0). **Review G-R2** `5fd8e976`: A rule that is already due runs when the clock goes back a little.
- **R4** `bdd1e59a`: Another cloud provider, or a cloud model under Local AI, asks before it is used. **Review G-R1** `b9eaf0c8`: A local model that the server runs elsewhere, or a typed one, asks before it is saved.
- **W2-1** `f12a396b`: A delete also stops runs that read a changed variable.
- **W2-3, G1, G2, R7** `6afdfc9d`: Capture rules that read captures wait for the stored capture. `%USERPROFILE%` in a write path (G2) and the marks for rules that never run in Lite (G1) are also in 0.7.1. A switch of the power source counts with the last known battery level.
- **G2, filled-in path** `a343c0aa`: A write path was expanded a second time after its values were filled in, so a value from outside that begins with `%USERPROFILE%` was expanded too. It stays text now, and the step is refused because the path is not absolute.
- `d4e18569`: The last own write of the rules counts per data folder.
- **B11** `1f638ce7`: The note that Recall Gate stays on waits for the tray icon.

### Search and models

- **C9** `b38de869`: Parts of Korean words, full-width letters and emoji are found. The text index is rebuilt once.
- **F8** `7f73f484` `bc808d90` (review): An updated model replaces the old one in a single step; a blocked update puts the old files back.
- **H22, B12** `bd8e7de8` `4bd6e7ab`: A download the agent started shows its progress and can be cancelled. The models of a changed edition wait for a running download. **Reviews** `9201a968` `218d1afc` `43ed34a7`: A cancelled edition download stays cancelled until the edition changes, the first sample is no speed, and "Download cancelled" is shown only when the model is missing.
- `2a3d1bbf`: Setup selects the model set fetched in the app.
- **W2** `8ee07d5b` `b9d5b63b` (review): A failed model download for the test is shown on every page.
- **B16** `332c31ac` `e3c3b78e`: The memory line in the log of Lite starts at 1,280 MB. It limits nothing. Measured use: 961 to 1,048 MB on 0.8.0, 1,029 to 1,287 MB on 0.7.1.
- **Uninstall text recognition** (low, privacy) `f4d0b4f2`: With "Save only with text recognition" off, the question said that new screens are not saved. They are saved, with private text readable, and the question says that now.
- **Readable replays** (low, privacy) `52becc14` `7d292033`: With "Save only with text recognition" off and no text recognition, saved replays are readable too, not only pictures. The red banner, the question before BetterRecall OCR is uninstalled and the last page of the guide say so in the full edition. When Windows has no usable language for its text recognition, the banner says that private text stays readable.

### Windows

- **G14, H19** `cdf49c43`: Calendar days, saved chats and audit rows are reachable by keyboard; tiles have a role and a name.
- **H16** `52190393`: OS Integrity texts and update errors with details are shown in the chosen language.
- **Dialogs** `8a30ac56` `996e3291`: Long dialogs scroll by key and show a scroll bar. Leaving ends a Windows Hello prompt. Banners stay below dialogs. **Reviews UI-2, UI-5** `972f46e7` `187b79e2`: Changing the settings page drops a change that waits for a check, and a cancelled check counts as none.
- **Contrast** `7d0ab4f1`: Catppuccin links on dialogs and text on hovered and pressed accent buttons keep 4.5:1.
- **Guide** `da3475fa` `1abbdd2d` (review UI-4): The first password is saved while Windows Hello works.
- **L80, UI-6** `6d7c8c39` `112d8dd7`: The save-replay shortcut says why nothing was saved.
- **L80-16, LV-01, U5** `3c3789e2` `f377dd23`: Filters and result groups name only what Lite has. The Timeline filter offers no Replays. Timeline loads again after a time zone change.
- **OS Integrity and update texts** `f3760446` `250d5792` `3ccef3fc`: The "Not checked" list uses neutral names. "Time limit reached" replaces "time budget". The advice for Winlogon Userinit names the comma as part of the value, and the error for an unexpected update version says what it means.

### Setup

- **I8** `413abe0e` `d9ce22af` (review): New files are written to the drive before they replace the old ones and before the app is closed.
- **I9** `1b72ca31` `d9ce22af` (review): An install folder behind a link is updated in its real place.
- **F3** (sandbox test of Lite) `d0cf76d9`: With only the data left on the PC, the first page is titled "BetterRecall Data Found" instead of "BetterRecall Is Already Installed". F1, F2, F4, F5 and F6 of that test are in 0.7.1 too and listed there.

## Bypass, read approval and conflicting features (2026-12-24 and 25)

Decisions of the user (D-24 to D-34), and a check of features that contradict each other. Each part had a separate review, and the faults it found are fixed.

### New

- **Pause below 100 MB** `2d62a8d1` `9efb43a5` (D-24): A fixed floor pauses capture and says so, also with `storage.minFreeGb = 0`.
- **Bypass permissions** (D-27, D-29, D-34) `3692b5fa` `f505c788` `dadca55f` `5c37a1df`: One switch per kind of question (programs, MCP, MCP pictures, Recall Gate, AI, AI pictures) and a master switch, off by default. 5, 10, 30, 60 minutes, 5 hours, 12 hours, 1 day or "Until I turn it off". Turning on needs a fresh identity check, 5 hours or more a second confirmation. State is signed. A lock doesn't end it, the panic key does. Replaces the two old switches (`fc8c157b`).
- **Offer after 5 approvals in a minute** (D-33): counted per program, approvals only. Block, or allow only this program for 5 minutes.
- **Approval before other programs read** (D-26) `f505c788` `86420c9d`: pipe, localhost API, command line and MCP. One list of allowed, temporary, denied and blocked programs. `ipc.allowClients` only lets a program connect (`2726b7c6`).

### Found by the reviews of these parts

- An ended bypass came back after a restart when `settings.json` could not be written `df1a6e28`; an end recorded in the future ended every later one `339353b7`.
- `node -r other.js app.js`, `cmd /c name`, `python -i`, `powershell -NoExit` and a replaced script host passed as an approved script `f0c2a6f5` `1c676058`.
- A denied program could open one question after another. 3 denials in a row stop new questions for 10 minutes; the page can end that `86340c1a` `2149b648`.

### Seen in the sandbox (2026-12-25)

- (low) `32bbb7aa`: A wrong password at "Always allow" went back to the first question without a word. It now says so and asks again.
- (low) `fa44ad1c`: A long program path ran under the buttons of the program list.
- (low) `e77eb97e`: The Security page kept an empty strip after a bypass ended by itself.
- (low) `3820b5e4`: The notice about the old bypass switch stayed on screen while a new bypass was on. Not cured in the sandbox check; still open, see the plan.
- (low, 0.7.x too) `05db9add`: The audit log cut off long requests. The selected row is shown in full below the list.

### Features that contradicted each other

- **H1** `9008865b` `601516c7` `618b4ec9`: One list of ways out for the no-network guarantee: MCP, IPC, localhost API, programs in rules, network folders.
- **H2** `ac808eee` `7b6424b5` `3d13404c` `5a195aea` `cab97e6e` `60256113`: A Local AI model counts as local only with proof from the server. "Not checked" and "Not confirmed" are shown until then, and rule secrets go out as placeholders.
- **H3** `a07137dc` `0c075db7`: Texts say who can go on reading after a lock.
- **H4** `8678d39d` `1bdc60ac` `d29633e1`: AI clients get placeholders for secrets in rules and can't move, copy or read them. Rules with web requests, public events or control steps are saved in the editor only (`721c552b`).
- **M1** `83b4c8ad` `579798f2`: Picture prompts say when redaction is off or partly on. A change of redaction ends "Allow for 15 minutes".
- **M3** (D-30) `c0204bbe` `93271285`: MCP text answers hide private values as AI Ask does.
- **M5, M6, M14, M15** `fee0a692` `a8299072` `db39e09a`: Own rules may pause, resume, save a replay and free the graphics card. `thumb` and `timeline` steps are refused.
- **M7** `b0bab844` `eb48dd9a`: Banner while text recognition is off.
- **M9** `153f4ea4` `00fb4944` `c3cf6848`: Panic key, tray and button delete the last minutes only on a second press within 10 seconds, and every press locks.
- **M11, L1 to L9** `3c00ed7b` `20f39653` `a66567fa` `e9d07134` `219a416b` `73eda7e4` `1c66c654`: true texts for replays, Describe, devices, notifications, protections and exclusions.

## Round 5: new features and small faults (2026-12-25)

### New

- `8d842178`: The banner about readable names can be ignored (D-36).
- `975e0abc`: "What's new in BetterRecall" window.
- `dc410d0e`: What's new window layout: limited release column, banner, Settings.
- `b6522b22`: Stage and name Celarvel NSFW Filter 1.1.
- `917618a3`: Celarvel NSFW Filter 1.1 in the catalog.
- `fe39d2ac`: Capture-amount rings in the Timeline date picker.
- `6a3ec873`: Prompts and dialogs centred on the whole window.
- `f2ed164a`: User guide in the app with search and Learn more links (0.8.0 F3).

### Fixes

- `2355c31a`: The notice that bypass is off goes away when bypass is turned on (0.8.0 r5 1).
- `7a23dc15`: A program blocked in the question is listed with path and script (0.8.0 r5 2).
- `44117a25`: Closing a small window started by hand does not end BetterRecall (0.8.0 r5 3).
- `06712466`: Setup does not count a small window as the main one (0.8.0 r5 4).
- `6525c938`: The panic notification says when the end of a bypass is not saved (0.8.0 r5 5).
- `1e1ca5c9`: Screen readers say the question of the small windows and dialogs (0.8.0 r5 6).
- `336322f4`: The hint in the unlock password box follows the language (0.8.0 r5 7).
- `b3b7852a`: Dialogs close with their page, and the API token fits its box (0.8.0 r5 8).
- `518b1eed`: The second Panic in the tray may come within 30 seconds (0.8.0 r5 9).
- `85606f2b`: A clock set forward does not end the wait after wrong passwords (0.8.0 r5 10).
- `83057241`: Find the password box behind a popup of the same window (R5-1).
- `026cf600`: Hide an IBAN that lost one digit in text recognition (R5-2).
- `b5db9861`: Pause on a nearly full drive with the check on, stop transcripts too (R5-4).
- `68bb9189`: Do not log replay text as checked while it is not (R5-6).
- `c1219749`: Tell that the search model in use is missing when another is installed (R5-5).
- `91c2f95f`: One needless reference in the API token box (0.8.0 r5 8).
- `b69a7b36`: A graphics driver restart does not end the window process (0.8.0 round 5).
- `a6afeabe`: Say in every language why a change was not saved, and name a full drive.
- `08b5a9e2`: A replay that does not fit on the drive says so.
- `4b25aeaa`: Models put off in Setup show and load only the files for this PC.
- `d02d132d`: The uninstall warning names a models folder elsewhere.
- `793201bc`: No "You can still install BetterRecall" on a Windows that is refused.
- `d9ccbc8f`: A test install keeps its own window state.
- `d8ef3b68`: Count failed protections on their own and show those of the worker.
- `b4e1290e`: Keep the "Recall Gate stays on" note until it was shown (B11).
- `bfb547ec`: A dialog that closes does not take the focus back (guide, "Set a password").
- `a3b89550`: Hide login data in the text of a rule step from AI clients (r5 1).
- `5b8c28cf`: An emit counts only for the rules that hear it (r5 2).
- `ab52d658`: A rule that is off counts for the guarantee once the user ran it (r5 3).
- `f244769d`: Resume_capture says when another pause stays on (r5 6).
- `d5379edd`: An Ollama model typed without its tag is found (r5 4).
- `181ffb92`: Remove script approvals that have no effect (r5 5).
- `0a0780cc`: A missing index model has no bar with a bare code (0.8.0 r5 review 1).
- `fa003bc9`: Saving a replay has a connection of its own (r5 8).
- `e6f5a25d`: The What's new window does not open on a first install (0.8.0 r5 review 2).
- `aa18b68f`: Retry in the readable names banner when the model is installed (0.8.0 r5 review 3).
- `56717dfb`: A notification is kept while the tray icon is taken away (0.8.0 r5 review 4).
- `9796d86e`: A full drive does not ask to turn on Overwrite oldest when it is on (0.8.0 r5 review 5).
- `e0f25406`: The uninstall page reads the model folder setting once (0.8.0 r5 review 2, S1).
- `931c61c4`: Put-off and needed models together have their own reason (0.8.0 r5 review 2, S2).
- `97e8ee00`: A dialog card is whole over the open navigation pane, month counts are quick.
- `7c68a98e`: Hide a login value whole when it has separators in it (r5 1, M2).
- `19ec56b2`: A started program counts for the guarantee until the agent ends (r5 3, M1).

### Tests, texts and documents

- `a638da17`: Texts of the storage round in all languages.
- `0a819dde`: Release notes: 30 seconds for the second Panic in the tray (0.8.0 r5 review 6).
- `295fd210`: User guide as pages for every setting and page, with a check (0.8.0 F3).
- `8e025448`: A variable after a key name that only the new rule covers (r5 1).
- `030e95f6`: Exact words on black replays in the user guide (0.8.0 F3).
- `bd0444d0`: Exact limits of rules, the settings tool and first connections in the user guide (0.8.0 r5 review 2, W1-W8).
- `6b8c59a9`: Line endings of models_tests.rs.
- `27f4b6e1`: The reason for a missing picture filter names the filter (0.8.0 r5 review 1).

## Backup and restore (2026-12-25)

- `d94c7854`: Backup and restore of the whole history in one encrypted .brarchive file (F4).
- `69efd06f`: Databases of a backup are checked against our own schema, and nothing waits for the backup folder (review B1 to B5).
- `a12b3648`: No value of a restored database becomes a path, a name or a size unchecked (review N1 to N6).
- `3e520da5`: The agent finishes a restore at start, runs automatic backups and restarts after a restore (F4).
- `1ac822ad`: The unlock password of a backup is not taken over, and the user is told (F4).
- `8c813b55`: Lock, pauses and switched-off recording of now survive a restore and going back (review A1 to A3).
- `dc20dd1d`: A swap in either direction never weakens a protection (review C1 to C3).
- `73c9abad`: Settings section "Backup" in all languages.
- `68aec287`: Go back and delete exclude each other, passphrase, unreadable state (review D1).
- `8ce2f934`: File with a made-up history for the restore test on a second PC.
- `0a6fa166`: Release builds know the names of the made-up backup states (F4).
- `b762c285`: Say what a restore changes, recovery code included (review E1, E2).
- `c26babc8`: A request keeps its own answer behind the unlock password (F4 gate).
- `a9633728`: The image filter never deletes restored screens that were visible, and the panic key, lock and pause work until the old agent has ended and from the start of the new one (review after the gate).
- `430ce92f`: A panic key pressed during startup only locks and pauses. It never counts as the first press for the delete.
- `95ba130e`: The minutes of a panic delete during quitting are noted before the delete starts. If the process ends in the middle, the next start finishes it.
- `c214090b`: Faults from the last test round: a backup that was cut off leaves no unfinished file once its drive is back, the open Backup page shows why an automatic backup failed, and two texts were wrong (banner said the same twice, "0 screens").
- **D-48** `6f8a963b` `873e1430` `862cfb0a`: From 0.7.0: the explicit-content filter never deletes screens that are already visible. The mark for restored screens is gone, because the general rule covers them.
- `3f7ad55e` `c214090b`: After a change of the filter's strength the worker restarts first, so no check starts with the old strength.
- `aa490708`: From 0.7.1: the "What's new" guide stays away until the first guide is done.
- `eeab29ff`: The Backup page scrolls (medium: its lower part could not be reached in a small window or at 150 %). The card after a restore says "Nothing is recorded" and "Automatic backup is off" only while it is true.

## Tests and texts

- `50cc8af8` `fa95d31f` `cd321d03` `f4d87e76` `10fb80b9` `9915b2b7` `d2a8f43b` `97d92812` `f80c0c18`: Tests no longer depend on the load of the PC.
- `6d2f90c1` `cf82a9a0` `b948694c` `be30a573` `3a4b7b8b` `a8727a2f` `b313f71b`: Tests for the fixes above, or changed with them.
- `17b8c459` `94227720` `ed79aa9d` `c94bed94` `f8f3a402`: New texts in all languages, unused ones removed.

## Not done or deferred

- Backup: Setup's first-start guide has no entry for it; time asleep counts for its limits; message box and notifications are in English.
- K5, K6 and M9 of section 3: not built.
- Windows notifications are in English only, also those about images that are not deleted yet.
- The window doesn't say when a delete left images behind; only a notification does.
- An image file that was set aside is not tried again.
- B16 rest: all Windows notifications share one click target.
- E7 rest: the MCP server handles one request at a time.
- Limits that 0.7.1 has too: on a PC with neither Windows Hello nor an unlock password, anyone at the unlocked PC can set a passphrase and shut the owner out; a recovery code can't be checked while `store.db` is missing (`docs\releases\CHANGELOG-0.7.1-beta.md`, "Missing store").
- Limit that 0.7.1 has too: if you put an old `keys\recovery.bin` back after "Delete everything", Settings says "A recovery code is set.", but that code does not open the new history.

## Checked

- Full run at `62e64165`: 3410 passed, 0 failed, 25 ignored, before the last changes in the window, whose tests passed at `eeab29ff` (483); clippy clean; conformance 45 passed, 0 failed.
- Optiplex, `afc9d97b`: a backup made on another PC restored with the TPM of the Optiplex, 60 screens, replay and rules; going back on the first try, stricter settings kept. `084b8409`: update from 0.7.1, Filter 1.1 fetched once, all three ways to uninstall.
- Code: `eeab29ff`; later commits change docs only.
- Full run at `d559608c`: 3305 passed, 0 failed, 23 ignored; clippy clean; conformance 45 passed, 0 failed.
- Full run at `de1475fb` (code `99d99c30`): 3303 passed, 0 failed, 23 ignored; clippy clean; conformance 45 passed, 0 failed.
- Full run at `1760db32`: 3295 passed, 5 failed, 23 ignored; clippy clean. The 5 are conformance tests that read from outside and now need an approval; adapted in `daf7a9eb`, conformance 45 passed, 0 failed.
- Full run at `86001547` (before bypass and read approval): 3208 passed, 0 failed, 23 ignored; clippy clean; conformance 45 passed, 0 failed. `ocr_slower_than_the_timeout_gets_a_longer_wait_and_keyframes_are_kept` failed once under full load and passed alone.
- The three fixes of the last Optiplex round of 0.7.1 are in: `3d60931e` (time asleep is not reading time), `3cb26835` `9aa3b2c1` (known password boxes stay after a failed search), `88b6403a` (free space of the data folder). Not checked on a PC yet.
- Optiplex, `c49f5f25`: update from 0.7.1 with 586 captures and all settings kept, F1, F3, F6, black cover after a start, 150 % and 200 % scaling, no network, sleep, hibernate, clock and time zone changes, nearly full drive. No high or medium fault.
- Windows Sandbox, `c49f5f25`, Lite: real update 0.7.1 to 0.8.0, silent, in the Setup window and with the window closed before: the window came back each time. Lite to Full with "Install models later" downloaded nothing. Panic key, then unlock with the password: 10 of 10.
- Not tested by hand: the checks in `docs\v0.8.0-plan.md` section 5.
