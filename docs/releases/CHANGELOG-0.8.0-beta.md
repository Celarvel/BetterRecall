# BetterRecall 0.8.0-beta: changelog (optimizations, fixes and problems)

Covers `v080` after 0.7.1-beta. Contains all of 0.7.1 (`docs\releases\CHANGELOG-0.7.1-beta.md`); fixes that 0.7.1 also has are listed there (here as `85cc0db7` settings after a crash and `3d0f3642` "Delete everything" without Windows Hello). The passphrase without Windows Hello, the recovery code on the locked screen and the fixes of dialogs, lists, text wrap and the search shortcut are there too, and so are the new passphrase that is asked for twice, the pages after a passphrase unlock, the menus and the Timeline filter text. Sources: `docs\v0.8.0-plan.md`, the commit log, the measurements and the reviews of 2026-12-22 and 2026-12-23.

Entries that a later round replaced say so. Status is "fixed" unless an entry says otherwise. "Review" marks a correction the second agent asked for. IDs start again in every sweep and batch. Optimization and duplicate IDs are those of `docs\v0.8.0-plan.md` section 3.

## New

- **BetterRecall NER 2.0** replaces NER 1.0 (catalog revision `e188b173`): 41 languages, far fewer harmless words hidden. The processor file is now `model-int8-mixed.onnx`. An update downloads all files first, then changes OCR and NER together; an interrupted download leaves the old models in use.
- **BetterRecall OCR 2.0 and 2.0 Lite**: 41 languages in the full model, own dictionary `dict-2.txt`. Arabic, Persian and Urdu lines are put into reading order (`direction.rs`), redaction uses the edges of each character (`OcrLine.edges`). Search treats the Arabic and Persian yeh and kaf as one letter and ignores zero-width joiners. The benchmark no longer moves from the full model to Lite by itself (`ask_before_lite`); Lite is a suggestion that names the lost languages, and the Models page asks before the same change.
- **privacy.requireTextRecognition** `97357a10`: Setting "Save only with text recognition", on by default (decision of the user 2026-12-23). On: without the text recognition model, screens are dropped and replays stay black while a text redaction is on, as in 0.7.1. Off: they are kept without text redaction, and a banner says so. A read that fails for a moment still drops the screen. Turning it off is guarded and asks first.
- **Explicit-content filter** `5dce3b42` `0b7bbb90`: `privacy.nsfwThreshold` is used from 0.3 up (was 0.5). A stored lower value acts as 0.3. One range for slider, check and worker (F14).
- **Setup** `489e7638` `5bf5476f`: When only the data is left on the PC, Setup asks whether to install the app or delete the data. Deleting needs the same tick as in an uninstall, and a PC without any sign of the app.
- **Scroll line**: one scroll bar for all scroll areas and dropdowns (`fluent/scroll_line.rs`), same sizes as the Celarvel website: 3 px accent line, 14 px knob, 28 px grab area, 24 px head start. Lists that had none have one now, for example "Add step" in the rule editor. Home has none (decision of the user 2026-12-27). Text boxes with several lines keep the bar of the UI library, in the accent color. When the content gets longer or shorter, the line glides to its new place in 0.8 s; scrolling, dragging and a new window size move it at once, and so does everything with reduced motion.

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

## Sweep 23 on 0.8.0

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
- **E5 of sweep 22** `d08e08a8`: A client config changed by another program during the retries is kept.

## Small open problems

Collected in `docs\v0.8.0-plan.md` section 4.

### Privacy and data

- **Image filter on the NPU** `e63a0bf9`: int8 scored about 0 for every picture on the NPU (0 of 7 test pictures blocked, fp16 7 of 7). Only fp16 runs there now, also with a setting or a remembered choice of another version. The clean-up of model files keeps the fp16 file, and a PC with an NPU asks for it when it is missing. The cause of the int8 result is open. Also in 0.5.0 to 0.7.1.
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

## Round 6: updates, user guide, search and Setup (2026-12-25)

Decisions of the user D-51 to D-79. Each part had a review, and the faults it found are fixed unless "Not done or deferred" names them.

### Models with the update

- `04ec7242` (D-52, the port of 0.7.1 `76ca5867` to `94d534e0`, details in `docs\releases\CHANGELOG-0.7.1-beta.md`): The app asks the verified Setup which models it needs, downloads the changed files first, installs, and switches the models in one step. Setup does the same on an upgrade. In 0.8.0 the switch is the one of F8, and the rest of the models loads as a visible download with a Cancel button. `04b0b7c1`: The filter model is planned only where its level uses it.
- **Review** `1fbdcfd6` `6b9f14a0` `24c8e6c3`: Stopping the new models stops the other automatic model downloads too. The 30 minutes count loading time, not clock time (0.7.1 counts clock time), and are saved every minute. A damaged file is not switched in. A dropped update takes its unfinished folder along.
- `73b37703` (D-57): With automatic updates off, the page says that BetterRecall can't tell about security fixes and shows the address of the releases page with a Copy button.
- `b73c1b7e` (D-57): Setup takes model files from a folder `models` beside it, after a check of every file.

### Update notice and emergency updates

- `2f543ad6` (D-52, D-54): Banner on every page, yellow dot on the tray and taskbar icon, and one notification per start while an update waits. `dfe6c99b`: The dot follows window events; whether the program is pinned is looked at every 5 minutes.
- `0079681b` `d8cc03a2` (D-54 to D-56): Emergency updates. `emergency.json` is a signed file beside `update.json`, bound to its SHA-256, with a class (privacy, data-loss, security, other-critical), a reason and `emergencySince`. It counts only inside the same major and minor version and only with automatic updates on. It installs without waiting for an idle PC, also on a metered connection and with notifications muted. A running save, export, backup, restore, delete or model download is not interrupted. Automatic checks run every 4 hours, before every 12. CI and the signing script refuse one without class and reason, with a new major or minor number, or with anything but critical fixes in the changelog.
- **Review** `263e93cc`: A mark carried on from an earlier release needs a valid signature and a typed yes. `480112a8`: The patch number must rise, and the reason holds no web address or hidden character. `533a1bd1`: A known mark stays when it can't be read again. `2b1b005d`: New work is refused until the urgent step has ended. `2a1d4b03`: A Setup that ends without a result counts as a failure (before, the update could start again and again). After 3 failures one notification asks the user to install it, and later tries wait until he is away. After the last review: a Setup that hangs holds up saving and backups for about 10 minutes at most, and an update can be installed by hand even if the state of the update can't be written.
- **Review** `ec7553ce`: A finished model update is checked with every file; if one is missing or damaged, the old model comes back. `7d6a741f`: If Setup hangs during an urgent update, saving, export, backup and delete work again after 10 minutes. `4964d20c`: You can install an update by hand even if the update state can't be written. `be8cc14f`: One failed update no longer counts twice. `94c28b2d`: The release procedure says that an emergency mark can't be withdrawn quickly.

### Explicit-image filter and Embedding 1.2

- `70b591a5` `be726be1` (D-58, D-59, D-63): One list with Off, Normal, High and Strictest instead of a switch and a list. New installs start at Normal, which uses the check in the search model and needs no filter model. Existing installs keep their level: fast is Normal, balanced is High, strongest is Strictest. Lite, and a PC that indexes by text or with SigLIP 2, show On and Off.
- `c2afa0ec` `be726be1`: The filter model is downloaded only where the level uses it. High and Strictest ask first and show the size. The old level stays until the model is there and checked.
- **Review** `d207e3e4` `7fba19c3` `8d22d653`: The agent fetches the filter model when the search model can't check images at run time, or when a level is raised outside Settings. The last choice wins, a cancelled download stays cancelled, a failed one is reported. Unreadable settings check at the strongest level.
- `565e17d2` `3c476017` `d5b2a6a7` (D-51): BetterRecall Embedding 1.2 in the catalog, with a new check for explicit images. Its vectors are those of 1.1, so nothing is indexed again. An installed 1.1 fetches only the new check and the manifest, 3 to 6 MB.
- Plain pages: The explicit-image check in BetterRecall Embedding 1.2 no longer drops a plain test page that version 1.1 took for explicit. The filter can still make mistakes.

### Index version

- `44a5c76b` `2d4a6e54` `50cf7f44` (D-52, D-53): The history stores an index version. Embedding 1.0, 1.1 and 1.2 are version 1. A higher version indexes the history again by itself. A BetterRecall with a lower number than the history saves and changes nothing and offers "Update" or "Delete everything". Backups and exports carry the number, and a backup with a higher one is refused.
- **Review** `1f6c487c`: The earlier history is kept longer than 7 days while the restored one doesn't open. `2bce9294`: A damaged or missing number is taken from the labels of the index. `9b202ce4`: A banner says when the installed search model doesn't fit the history, or when the history is damaged.

### User guide

- `87fc0a42` `d2410a89` `4e6ba34f` `9f395e58` (D-60, D-61): 44 pages with a contents tree, headings and links between pages. The contents are in 9 languages, the pages in English.
- `989227a3`: `betterrecall wiki` shows the guide as plain text, also while BetterRecall doesn't run.
- `bf2caa12` `03c5ae29`: The MCP tool `wiki` gives AI apps a short text per page. It asks nothing and reads nothing of the user.
- `b7f9530a` `a1bd232c` (D-66): An icon for each page. The group "Help" is now "Problems and updates". Developer Mode is not in the guide any more.
- **Review** `463b82da` `8d962037` `000d1279` `a97c245a` `4fb70c55`: Guide calls are one audit row a minute. Questions find their page. The AI texts give every default. Help opens at the top, and Down opens the contents in a narrow window.

### Search by meaning, and the order of the settings

- `c68f4c17` `784fb99f` `ebdc7f27` (D-67 to D-69, D-71): The search in Settings and in the guide also finds by meaning. Word matches come at once and are complete; "What you might want" adds up to 5. The vectors of our texts are built in, only the typed words are computed on the PC, and only if the search model is loaded already. Settings in the results show the same state as their card on the settings page.
- `6fb1b9b9` `32fda964` `bc545963` `838afc7f` (D-77, D-79): Settings lists names first, then pages about the word, then descriptions. The guide lists pages with all words, then pages by meaning, then pages with only some of the words. Example questions per page help the search by meaning. After the last review: "export" and "copy" no longer lead to the feedback page.
- **Review** `1143dd10`: Search results show the same state as the settings card, also in Lite and in Developer Mode; Enter in an empty box opens nothing. `d2b791eb`: Everyday words such as "export" no longer put the feedback page first. `0e3c88ac`: A test fails when a text and its vectors do not match, and the search asks again when the model becomes ready. `21ba5682`: Opening a search box does not keep the model process alive. `7959b918`: The guide describes this.
- `6f8b6355` `ed98fdbe` `3bf7af7f` (D-72 to D-76): User guide and About are at the top level of the settings, Benchmark is in Inference & Performance. Logs, diagnostics and "Report a problem" are on the guide page "Diagnostics & feedback", with warnings about private data, a link to GitHub issues and the address br-feedback@celarvel.com. The settings search ends with a card to the guide.
- (D-81, D-83) With the app in English, the searches in Settings and in the guide start at 3 letters. Shorter whole words such as "AI" and "PC" still find names and keywords, and text with accents or non-Latin letters is searched at once. After 5 seconds with a shorter text, a gray hint appears behind it. Other languages search from the first character.
- (D-84 to D-86) Both searches show the 10 best word matches. If there are more, "Show all" with the number opens the full list after a complete word; after an incomplete one, a gray line asks to describe more. Names with the whole word come before names that only contain its letters. In languages written with Latin, Cyrillic or Korean letters, the list follows text that an input method is still composing.
- (D-87) A pause of the sound over 2 s was one sound sample of several seconds in the saved replay (36 s of 120 s in the replay that showed it), so programs that ignore sample durations played the sound too early. The pause is now filled with silent frames. The lost sound itself is fixed in 0.7.0 `37b7f05b`.

### Setup

- `6b0d29da`: Setup and the uninstaller work with a screen reader, follow the text size of Windows and use the button colours of the contrast theme. **Review** `b3fe74c1`: Larger text fits the monitor the window moves to.

### Notifications and panic key

- `c0730744` `8e30c599`: Notifications and the question about an unfinished restore use the language of the app (9 languages).
- `dc6a1389` `fb7de4db` (B16): A click on the notification on the screen opens its own page.
- `e1724dac` (D-70): The panic key texts say that the saved history is not deleted, and explain the two presses.

### Privacy, data and models

- `11959f0a` `35b7092f` `c4ed1100` (ST-5, D-65): Images of a month that was set aside come back when the file can be read again. Images that were never read stay hidden until they are. The review found one high fault in the first version, where images could be lost; it never shipped.
- `43fbc72a`: Card numbers are found when Windows text recognition reads digits as letters or drops some from a run of equal digits.
- `bf0bad4a`: On integrated graphics, text recognition reads the widest lines one at a time. Eight at once took 1.3 GB and kept it, one takes 0.25 GB, with the same text and no loss of speed.
- `dc0248d9`: A restart after a restore also happens when the window hangs at the end. **Review** `5650f887` `af511660`: The new agent opens the history only after the old one has ended.
- `53ac6f66`: A network folder that stops answering no longer holds up another export or backup.

### AI clients

- `ebe3d856` `9b750773` (E7): Up to 3 requests that only read the history run side by side. A read waits for a change that was sent before it.

### Window

- "Performance mode" is now "Performance and Quality Limit": presets as tiles, one grid for plugged in and battery, quality values on the page, "Preset: Custom" with a reset per row, no battery settings on a PC without a battery.
- `40b4b16e`: Page Up, Page Down, Home and End scroll the settings pages, and Tab brings the focused control into view.
- `5bbc8d0a`: The open Backup page loads again when a restore notice goes away.
- `bf5eb79e`: Screen readers get the text of the backup dialogs.
- `098d1eec`: The first-start guide links to backups.

### Home

- Home feature list 19 -> 9 switches (user decision 2026-12-26): capture, text recognition, replay, system audio, microphone, image filter, AI Features, Recall Gate, MCP. Removed there, still in Settings: `keyframes.enabled`, `ai.askEnabled`, `ai.ruleAssist`, `gate.allowOutsideTrigger`, `integrations.http`, `integrations.webhooks`, `integrations.homeAssistant`, `integrations.localApi`, `ipc.enabled`, `notifications.quietFullscreen`.

### Build and release

- `f0b05739` `2f8a5df7` `dcf065ed`: Release pack attests `build-info.json`, Setup is packed from its signed copy, and the public trust pins are in the repository.

## Search in the docs of the rule editor (2026-12-26)

- The docs in the Recall Gate Editor are also searched by meaning, with the parts of the search in Settings and guide. The index has 152 more texts (sections and table rows, 825 before, `meaning.vec` 508 KB). 40 test questions as people ask them, in English, German and Vietnamese: the word search finds none of them, with the search by meaning 17 have the right place first and 26 have it in the first 5. 15 questions about other things find nothing. Settings and guide give the same results as before for 362 texts.

## About page (2026-12-26)

- (D-95) One version card. The version stood there twice, once as "Version" and once as "Installed version". Now the name and version are the title, with the update state, the last check and both buttons beside it. Publisher, licence, signer and trust list are at the bottom. "Installed version" only shows while the installed version differs from the running one.
- (D-96) The no-network guarantee says "Not available" with the reason, for example "Not available: cloud AI is on", in place of "Off".

## AI text with formatting (2026-12-26)

- (D-98) Answers in AI Ask and the result of Describe show bold, lists, tables, headings and code, and their text can be selected. Before, the raw signs (`**`, `*`) were visible. Links, pictures and HTML an AI writes stay plain text: nothing is opened or loaded.
- (D-99) A source number in an AI Ask answer, such as [S1], can be clicked and opens that capture. Before, only the source buttons below the answer did that.
- (D-100) Well-known apps show under the name people know: "Microsoft Teams" instead of `ms-teams`, "Microsoft Word" instead of `winword`. This applies to the search window, Timeline, details, filters and AI Ask. Other programs keep their program name. Stored history, rules and exclusions do not change.

## Replays play from memory (2026-12-26)

- (D-102) "Play" on the Replays page and "Play from" on a replay match open the built-in player at once. New verb `replay read <id> <offset>` (window only) returns up to 1 MiB of the decrypted clip; the read lock is checked for every piece. The player keeps at most 12 pieces and wipes them when it closes, stops or locks. No unencrypted file is written.
- (D-102) "Export video" is a button of its own on each replay, in its menu and in the player. It keeps the warning and the choice of the place. The finished export has an "Open" button and no longer opens by itself.
- (D-102) A video that Windows cannot decode shows which extension is missing, with "Export video" in the message.

## Small faults from the 0.7.0 hand check (2026-12-26)

- (D-104) The last page of Uninstall names the folders that still hold exported replay videos (`export-folders.json`, `br_contracts::export_folders`). Setup still counts as successful. Also in 0.7.0 and 0.7.1.
- (D-104) The Models page and the outside programs of Recall Gate load after an unlock while their Settings page is open.
- (D-104) A webhook or Home Assistant call that is answered with HTTP 400 or higher stands as "error: answered HTTP ..." in the steps of the run. The run itself goes on as before.
- (D-104) A script that was edited replaces the question about its older version in "Waiting for your answer".
- (D-104) The reasons why Describe sends no image are translated.
- (D-104) Rule Assist accepts an answer that starts with the `version` line of a rules file.
- (D-104) The text of "Search model" says that only a change to or from SigLIP 2 indexes the history again.
- (D-106) The "What's new" window is now also in 0.7.0 and 0.7.1. It shows only the short list at the start of the release notes; the full text is folded below it. The page of a release starts with a banner (from 0.7.0 on, in a dark and a light version) and Highlights, and every section has an icon. "View on GitHub" opens the release on GitHub. Links in the texts work. The list shows the version first and the full date below it.
- (D-105) A new answer in AI Ask gets its full height. It could be drawn over its own source buttons, without a way to scroll, until the chat was opened again (patch 10 in `rust/vendor/gpui-ce/PATCHES.md`).
- (D-105) The share question of AI Ask keeps its buttons in view in a small window, and the notice at the top is no longer cut off in a narrow chat.
- (D-105) An error from Describe uses the full width of the details pane.
- (D-105) In Lite, the text of "Save only with text recognition" no longer names replays.
- (D-105) "Local AI" is translated where the AI provider is named.
- (D-105) The history of a Recall Gate rule says "some steps failed" next to "ok" when the run went on after a failed step.

## Donation note (2026-12-27)

- Emoji, such as the smiley and the heart in the donation note, are shown in colour everywhere in the app. They were drawn in the text colour.
- (Optiplex round 3b) After an update the donation note sometimes appeared while BetterRecall was still locked, because the settings arrived before the lock state. It waits for the lock state now.

## Recall Gate (2026-12-27)

- (Optiplex round 3b) Save and Discard in the Recall Gate Editor are on as soon as you type in a field. Before, they stayed grey until the field was left, so the first click on Save did nothing.
- (D-111) The list of what a powerful rule may do is always shown before the rule is saved or turned on with changes. Within 60 seconds of an unlock or a confirmation only Windows Hello is skipped; before, the list was skipped too.

## AI Ask and Timeline (2026-12-27)

- (D-107) AI Ask shows the current step and a timer while it works. The steps (searches with the number of results, looks at apps, sound and screenshots) stay above the answer and can be opened; they are saved encrypted with the chat. Answers have no message box any more, only questions have one. A long question wraps in a narrow window instead of running off the edge.
- (D-108) "Bypass permissions in this chat", a small switch below Send. Off for each new chat, saved with the chat, and only for the AI server it was turned on for. Turning it on needs Windows Hello or the password of the last 60 seconds. The panic key and "Turn off" of all bypasses end it; a restored backup never brings it back.
- (D-109) The "Long index queue" banner has a close button. It stays closed until the queue was short once.
- (D-110) A search box in the top row of Timeline searches the whole history. The number of captures moved to the row of filters. Esc goes back to the day.
- (D-106) The pictures in the "What's new" window are made smaller with smoothing first; thin lines of the banner disappeared before. The window also opens while BetterRecall is locked or a benchmark runs.

## Tests and texts

- `50cc8af8` `fa95d31f` `cd321d03` `f4d87e76` `10fb80b9` `9915b2b7` `d2a8f43b` `97d92812` `f80c0c18`: Tests no longer depend on the load of the PC.
- `6d2f90c1` `cf82a9a0` `b948694c` `be30a573` `3a4b7b8b` `a8727a2f` `b313f71b`: Tests for the fixes above, or changed with them.
- `17b8c459` `94227720` `ed79aa9d` `c94bed94` `f8f3a402`: New texts in all languages, unused ones removed.

- (D-112) 890 texts of the window, Setup and the notifications are written again in clear, neutral English and translated again into all 9 languages. The new English text is in `locales/en.json` of each part; the old one stays the key.
- (D-112) Dropdowns in Settings are at most 300 pixels wide. In Russian and German a long choice left almost no room for the description next to it. A long choice is shortened on the closed dropdown and wraps in the open list. The Results column of the audit log is wider.
- (D-112) In Vietnamese, "Inference & Performance" is now "AI & hiệu năng". The old name read as "reasoning".

## Not done or deferred

- Backup: time asleep counts for its limits.
- K5, K6 and M9 of section 3: not built.
- The tray menu, its tooltip and the fallback approval dialog of the MCP server are in English only. Translation of the user guide pages and the other texts is planned for later in 0.8.0 (D-64). The hidden example questions of the guide are English only.
- **D-80** (open): Opening the search from the tray icon can bring an open main window to the front along with it. Reported on 0.6.1. Not reproduced yet.
- The window doesn't say when a delete left images behind; only a notification does.
- B16 rest: a click on an older notification in the notification centre opens the page of the newest one. Windows doesn't say which one was clicked.
- E7 rest: MCP requests that change something, ask at every call or read rules still run one after another.
- Limits that 0.7.1 has too: on a PC with neither Windows Hello nor an unlock password, anyone at the unlocked PC can set a passphrase and shut the owner out; a recovery code can't be checked while `store.db` is missing (`docs\releases\CHANGELOG-0.7.1-beta.md`, "Missing store").
- Limit that 0.7.1 has too: if you put an old `keys\recovery.bin` back after "Delete everything", Settings says "A recovery code is set.", but that code does not open the new history.

## Checked

- Full run at `fc9f7e14`: 3578 passed, 0 failed, 27 ignored, conformance included.
- Full run at `e696a6b4` (before search by meaning, the feedback page and emergency updates): 3495 passed, 0 failed, 26 ignored; clippy clean; conformance 45 passed, 0 failed.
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

## After the release of 0.7.0 (2026-12-27)

- **What's new window: "Full changelog"** opens the page of the release on celarvel.com (`/BetterRecall/Changelogs/<version>`) instead of the release on GitHub, for every release in the list. The dates come from the exact time of each release and follow the time zone of the PC; they were fixed days before.
- **Sweep 24 D1 (medium): Setup announced a smaller model download than it made** (1.1 GB shown, 1.62 GB loaded, seen on a real upgrade). Cause: a model with one version on disk counted as complete, although the new choice also wanted versions that had been left out. Fix: `remaining_model_bytes` counts every file with the new choice.
- **Sweep 24 D2 (medium): Home asked for files of the image filter (46.1 MB) although the filter worked.** Cause: the comparison with fp32 noted the missing file in `models-needed.json`, and nothing took the note back. Fix: a comparison notes nothing, and the note goes once a filter has loaded on Automatic.
- **Tests:** the runner no longer reports an error when only `br-ui` is tested (it has no documentation tests).

## Sweep 24 (2026-12-27)

Report: `docs\bugsweep\sweep-24.md`. The setup and image filter faults D1 and D2 are listed further up.

| ID | Severity | What was wrong | Fix |
|---|---|---|---|
| A1 | medium (privacy) | Pressing the panic key at the moment an unlock finishes locks BetterRecall, but the pause of the panic key is lost and recording goes on. | The lock comes first, and an unlock ends only a panic from before it. |
| A2 | low (privacy) | The delete of the panic key is not repeated after a restart when the process ends while it runs. | The delete is written down before it starts. |
| B1 | medium (security) | The question about a rule change made by an AI app does not name everything the rule can start. | A started rule counts with every powerful step. |
| B2 | medium (security) | A lasting approval of a signed program is not exact enough about which program it covers. | The name from the signed version data is part of the approval when it differs from the file name. |
| B3 | low | A rule started by a message of a capture rule can look for the capture before it is stored. | `emit` is followed like `call`. |
| C1 | medium (data loss) | After a restore, BetterRecall can delete the oldest restored screens to free space. | The restore counts `storage.minFreeGb`. |
| C2 | medium (privacy) | Screens deleted after a restore stay in the earlier history, which is kept for 7 days, and "Go back" shows them again. | Each delete is written down (encrypted) and repeated in the earlier history, at the latest before going back. |
| C3 | medium (privacy) | After a restore, "Delete everything" can leave saved clips in an older replay folder. | `replay-folders.json` stays in place. |
| C4 | medium | A restore on the same PC removes the AI key, the secrets of the integrations and the token of the local API without saying so. | These files of this PC are copied into the new folder. |
| C5 | low | No alert about failed automatic backups after a manual one failed, and none after a restart. | The alert follows the stored failure of the automatic backup. |
| C6 | low | A backup does not say that the images of a damaged month, which was set aside, are missing. | Months set aside are counted. |
| D3 | low | An update that is fully loaded waits for Wi-Fi when only its models are unfinished. | Only the models wait. |
| D4 | low | Cancelling Setup throws away models that BetterRecall had already loaded for the update. | Setup keeps the folder when it held a plan before. |
| E1 | medium | On the Recall Gate page, an identity check that is still open after leaving the page can confirm another rule that is waiting. | A check belongs to one question and ends with it. |
| E2 | medium (privacy) | The Developer Mode dialogs on About stay open after a lock, with the part of the password that was typed. | Lock and leaving the page close it. |
| E3 | low | Windows Hello stays open after leaving Settings or the first-start pages. Its answer changes nothing. | The check ends with the page. |
| E4 | low | In AI Ask, the question about bypass stays open after switching to another chat, and the switch there is off limits until it is answered. Only the first chat is changed. | Opening another chat closes the question. |
| E5 | low | On a slow PC, an identity check can open after its page was left or BetterRecall was locked. | An answer after leaving opens nothing. |
| E6 | low | The password dialog of a restore can open over the locked window after a file was chosen. | A choice after a lock or after leaving the page is dropped. |
| E7 | low (privacy) | The words and filters typed in Timeline stay in memory while BetterRecall is locked, and the filters are still set after the unlock. | The lock clears both boxes and the filters. |
| E8 | low | MCP tools shows "No approvals" next to "BetterRecall is locked". | Only the locked line is shown. |
| F1 | low (privacy) | The question about a program that asks very often still answers while BetterRecall is locked. Allowing needs an identity check, blocking does not. | Refused while locked. |
| F2 | low (privacy) | Settings > Backup goes on showing the backup folder and the last failure after a lock, and can stay without them after the unlock. | Cleared on lock, loaded again after it. |
| F3 | low | While an urgent update is being installed, the Backup page shows an error and Cancel does not work. | Status and Cancel no longer count as work. |
| F4 | low | With a passphrase, pages in Settings can go on showing an error after the history has opened. | The open page loads again. |
| F5 | low (privacy) | Settings > Integrations goes on showing the names of saved secrets after a lock. The secrets are not shown. | Cleared on lock. |
| F6 | low | When the worker is busy for long, the search in Settings and Help takes the model for ready and asks again and again. | A timeout counts as not ready. |

## Hand check on the second test PC (2026-12-27)

| ID | Severity | What was wrong | Fix |
|---|---|---|---|
| x-editor-relock | high (privacy) | After the Recall Gate editor was closed, the history no longer relocked when BetterRecall was minimized or closed, until the app was restarted. The closed editor still counted as a window in front. 0.7.0 has this fault too. | Closing the editor clears that mark. |
| Local AI pictures | medium (privacy) | With Local AI, AI Ask sent redacted pictures of captures to the local server although "Local model can read images" was off. After the first answer the chat also said that earlier content had more details than you share now. | The chat uses the level that may really be sent: text only for a model without images. Pictures from earlier in the same chat stay on this PC too while the switch is off. |
| p-80 | low (privacy) | Once in two tries, a replay that began while an excluded window was open got a search result at 0:00 with the picture of the page from before it. The video itself was black. How the change was missed is not known. | A screen that becomes hidden by an exclusion now always counts as changed, so no older picture is used for the start of the replay. |
| p-29 | low (privacy) | A key, token or secret that was typed but not saved was still in its box (as dots) after the window was closed while BetterRecall stayed unlocked, or when it was typed before the unlock. | Closing the window empties these boxes in every case. |
| p-120 | low | The key file came back while the locked page was open. The page went on asking for a new passphrase in two boxes, also after "That passphrase is not correct." | While the page asks for a new passphrase it checks every 3 seconds, and after a refusal, whether the old one is needed, and then shows one box. |
| x-capture-app | low | A Recall Gate rule with `capture = { app = "notepad.exe" }` never started; only the name without `.exe` matched. | `capture`, `app_switch` and `blocked` match an app with and without `.exe`. |
| p-92 | low | In the smallest window, the paths of the AI clients on the MCP page were cut off. | Long paths wrap. |

## Sweep 25 (2026-12-28)

Commits since sweep 24, structure of the code, tests and docs. Full report: [sweep-25.md](../bugsweep/sweep-25.md).

| ID | Severity | What was wrong | Fix |
|---|---|---|---|
| A1 | high (privacy) | A card number with hyphens in an Arabic, Persian or Urdu line with brackets was stored backwards and not hidden. | The check of the reading order knows mirrored brackets. |
| A2 | high (privacy) | Something deleted between "Go back" and the restart came back with the earlier history when that history could not be opened at the start. | The restored history stays, and the delete is kept until you go back again. |
| O1 | medium (privacy) | Private numbers in Arabic, Persian or Indic digits were not hidden. | Digits of all scripts count as 0 to 9. |
| O2 | medium (privacy) | One refused delete after a restore kept all later deletes from the earlier history. | It is dropped from the list. |
| A3, A4 | medium | The benchmark counted the speed of OCR Lite where the full model would run, and "Automatic" could switch to Lite without a question. | Only the model that will run counts; every way to Lite asks. |
| A7 | medium | Without the dictionary of OCR 2.0 no screen was read, although OCR Lite was complete. | Lite is used until the file is there. |
| A5, A6, A8, A9 | low | Older captures in the word index of test builds, a cancelled Setup and models that were already loaded, the balance between models after the benchmark, and the size of the OCR download. | See the report. |

The seven longest source files are split into smaller ones, without a change of the code in them.

## After sweep 25 (2026-12-28)

- **No notice about the capture method.** Report of a tester with 0.7.1: on a laptop with two graphics chips Windows refuses desktop duplication (`0x887A0004`) at every start, Windows screen capture takes over after about 3 seconds, and every start showed a banner and a notification that called it a failure. The entry `capture-wgc` is gone from the fallback list, from the warnings in `status` and from Diagnostics, with its texts and the switch `notifications.show.fallbackCapture`. The log names the reason once per start and screen. Capture that really stops still shows its own warning. A Recall Gate trigger `model` with `kind = "capture"` still loads, but never fires.
- **Result of an update.** Automatic updates are silent (`/S /AUTO`), and a notification reports the result once per version: `updateInstalled` after the first saved screen, `updateFailed` with the tried and the running version. If a new version does not start after a silent update, Setup puts the old one back (exit code 13), and that version is not installed by itself again; exit code 12 means that this failed too. The last result is in the update status and on the About page. New Recall Gate trigger `update` with `result` and `changelog`; the short changelog and the picture come from the installed files `RELEASE-NOTES.md` and `WHATS-NEW.png`.
- **"What's new" shows every version since the last look**, not only the newest.

## Auto hardware: settings pages and switched on (2026-12-29)

- **On by default.** The agent decides where each model runs. `BR_AUTO_PLACEMENT=0` turns it off in debug builds only.
- **Pages.** "Inference & Performance" has three pages: Performance and hardware, Models, AI Features. Moved settings keep their keys, and the old places keep a line that links to the new one. The benchmark page is out of the navigation.
- **New keys.** `performance.limitNpu`, `limitGraphics`, `limitCpu`, `limitMemoryMb`, `deviceOrder`, `devicesOff`. They work without a restart.
- **Migration.** Old device choices are set to automatic once (`performance.hardwareMoved`), with a banner and one notification only if something changed. `inference.amdExperimental` = on becomes `inference.amdMode` = `on` with `inference.amdPackages`.
- **Shortage.** 24 hours of use too slow, or 30 minutes over the memory limit, give a banner and one notification. No quality value or model is changed.
- **First start.** Without a saved place, the first move of a model comes right after its check, without the waiting times.
- **Fix: storage estimate** used the figures of the preset, not the user's own quality values.
- **Fix: sliders** took no keyboard focus after a click, so the arrow keys did nothing.
- **Fix: `inference.laptopMode`** had no effect on the automatic choice.

## The benchmark is removed (2026-12-29)

- **Gone.** The benchmark in worker and agent, its page, the offers in the first-start guide and on the start page, the suggestions with "Undo", the speed test of Setup (`BR_SETUP_BENCH`) and `--bench-once`, `--dev-bench`, `--selftest-bench`. The command `bench` and the old switches answer that it was removed.
- **Files.** `bench.json`, `balance.json`, `ocr.json`, `whisper.json`, `ner.json`, `cpu-threads.json`, `amd-checked.json` and `hwcheck.json` in `cache\` are deleted at the next start, by exact name.
- **Instead.** The checks and the plan of the agent choose the devices. Image detail is 140 when automatic, text recognition is the full model, processor threads are the efficiency cores or half of the processor.
- **Model versions.** They are no longer deleted after a benchmark. Versions that were left out before stay out, also after an update with Setup, and are downloaded when a device needs them.
- **Replay settings.** The list of graphics cards came from the last benchmark. It is read from Windows now, so it is there on every PC.

## Message when the data key cannot be opened (2026-12-29)

- **Fix.** The status line, the pause reason and the banner told people to delete everything. They now say that the history cannot be opened with this Windows account and point to the recovery code. Without a recovery code on the PC, the banner offers "Restore a backup" instead of "Open Danger zone".

## Visual check, small faults (2026-12-29)

Faults F2 to F16 of the visual check. The larger redesign is separate.

- **F2 Settings warnings.** The yellow bars above the cards are gone. The text stands in the card of its switch: grey while the switch is safe, yellow while it is risky. "Old captures are deleted automatically" no longer shows while "Overwrite oldest" is off (`setting_risky`).
- **F3 Replays.** In a narrow window the buttons of a replay go below its text.
- **F4 Timeline hours.** The slider stops at the middle of each bar, with labels at 00, 06, 12, 18 and 24. "Whole day" moved to the line with the number of captures.
- **F5 Home.** While the storage limit, a fullscreen app or the battery holds capture, the blue button opens the matching settings page. "Pause" stays beside it.
- **F6 Search.** Results by picture say "Looks like", results by meaning in Lite say "Similar to". When no text was found, a line above the results says so.
- **F7 Timeline cards.** Known app name and time. The date shows only in a search over all days.
- **F8 Audit log.** Program name with the full path as a tooltip, process number in the last column.
- **F9 Keyboard focus.** The focus frame of the navigation and of the page path is inside the item, so it is no longer cut.
- **F10 Page titles.** A long title first drops its parent pages, then gets smaller.
- **F11 Recall Gate off.** The message about a changed rules file, with its buttons, stands above the cover.
- **F12 Program question.** A line below "Close" says what it does. The window is 28 px higher.
- **F13 Timeline search box.** Shows "Search" when the longer hint does not fit.
- **F14 User guide.** The second title is gone.
- **F15 OS Integrity.** The banner does not show on its own page.
- **F16 Tray.** Menu and tip are in the language of the app and follow a change without a restart. New first item "Open BetterRecall".

### Second look (2027-01-02)

- **F1 Status.** The status line, Home and the tray name only the reason: "the history cannot be opened" or "the history belongs to another Windows account". The banner says what to do.
- **F5 Home.** In a narrow History card the three buttons go below the title. "Storage settings" covered it.
- **Replay player (check 76).** In a small window the player is wide enough for its buttons. The full window button was cut off.
- **Recall Gate message (check 25).** "Rules keep running while BetterRecall is locked" is no longer wider than its dialog in the smallest window.

## Hand-check round 1 (2026-12-29)

- **Auto hardware used only the processor.** OpenVINO names a single Intel card `GPU` in its list and `GPU.0` when it runs a model, and the check took them for two devices. The stored answers of text recognition, search and the filter were of the 0.7.1 models. Now checked on an Intel card (all four models) and an NPU (all but the name model).
- A wrong answer of the processor no longer blocks the processor.
- **Card numbers in Arabic and Persian digits** are hidden by their length and groups, without the check digit. Text recognition misreads some of these digits. Numbers with many ones can still be missed.
- The notification of the panic key says that older history is kept.
- `betterrecall ipc bench` says that the benchmark was removed.
- **Search goes back to the processor** when the graphics are needed for something else. Before, the processor asked for a build of the model that was not installed, and the move failed.
- An interrupted check of a model on its own device is asked for again, so the model can still move.
- After a game or another program, the models go back to the graphics card when it is free again. Before, this could take two hours.
- The Performance page names the real reason of the last move: switched off, another program, a wrong answer, or room for other models.
- No false warning about processor use when two measurements are only a moment apart.
- A 5 or 1 that text recognition reads as an Arabic letter no longer leaves a card number readable.
- A full-screen game in a browser counts as a game, so the models leave the graphics card. A full-screen video does not.
- Screens that were being read while the AI process stopped for new model files are kept and read again. Before, they were lost.
- An export or replay that stops because something was deleted no longer says that the whole history was deleted.
- Rules edited in another editor: Apply no longer asks for the password within a minute after an unlock. The list of changes is still shown.
- Models no longer move to a device when the AI process would go over its memory limit. If it is over the limit anyway, a model moves back, also when that is slower.
- The check of a model on the processor is no longer stopped too early and repeated, which slowed down text recognition in the first hour.

## Search shortcut (2027-01-01)

- (D-113) The saved text follows blocks and columns instead of the height on the screen, with an empty line between blocks. Redaction still reads all lines in the old order. The places of the letters are saved in the new column `places`, encrypted and after redaction, about 0.3 to 1 KB per capture. Only the window gets them.
- (D-114) The large viewer selects text on the picture. Ctrl+C copies the selection, or the picture without one. New `reindex one <id>` reads an older capture again so its text can be selected.
- (D-115) Signs made up from icons are left out of the saved text when the model was unsure. A word keeps to one script, and lost spaces between words are put back.
- (D-116) New `capture.ignoreWallpaper` (default on): cells of 8 pixels that no window covers are left out of the change score, the dHash and the gate before a grab. Window list from the top down to `Progman` or `WorkerW`; windows that let clicks through do not count as windows. Replay text checks are unchanged.
- (D-117) The default of `hotkeys.search` is Win+Shift+J, was Ctrl+Shift+Space, which gets in the way of game controls. It applies to new installs and after a reset. A saved shortcut stays.
- (D-119) The search shortcut starts the unlock when the history is locked: Windows Hello opens by itself, with a password the box has the focus. It starts once per press and only when the search window is active. After the unlock the search window comes to the front with the focus in the search box.

## Settings pages (2027-01-02)

- (U-A) Each settings page ends with a closed "Advanced" section. It shows how many values in it were changed and resets them. Search and links open it and frame the row.
- (U-A) Pages joined: Keyframes into Screen capture, Search and index into Text recognition. "Websites rules can call" moved to Integrations, the unlock time of scripts to IPC and MCP. Delete and export is linked from Privacy and Storage.
- (U-A) Joined rows: thinning start and length, search history and its size, both result limits, both limits of AI Ask, replay resolution and size, Home Assistant and its address, Localhost API and its port. "New screens are not saved" sets three notification keys and "Running on a fallback" four. Setting keys did not change.
- (U-A) `capture.intervalMs` is shown in seconds and `ipc.maxPauseS` in hours. The stored units are the same. `capture.monitors` is a check box for each monitor, in the order the capture uses.
- (U-A) `keyframes.thumbCacheMb`, `audio.maxSegmentS` and `capture.consented` have no row any more. The first two go back to their defaults once, at the first start, together with the change to automatic devices.
- (U-A, fixed) "Searches per minute" said "per connection". The limit is for all scripts together and for all AI apps together.

## New layout of five pages (2027-01-02)

- (U-C) Home: search box with the last searches, one card for the state with Pause, Lock and Panic, features and shortcuts side by side. The version moved below the shortcuts. New setting `ui.homeLatest` (off) shows the newest captures.
- (U-C) Delete and export: buttons for the last 15 minutes, the last hour and today. Apps and websites come from a list with the number of captures, with a filter box. The export has a list of apps instead of a text box. Only "Delete everything" is red.
- (U-C) Timeline: day picker beside the title, one search box, filters in a window with a chip for each, bars that also select hours, pauses as a hatched part, pictures over the full width until one is selected.
- (U-C) AI assistants (MCP): main switch on the page, found programs with their state, three permission groups, allowed and blocked programs, details closed.
- (U-C) The guide of the first start ends with the shortcuts and a button that opens the search. The protections are a closed list there. It is open when there is no way to unlock or something is not hidden.
- (U-C) The request for support comes at the earliest 7 days after the oldest capture, no longer right after the first guide.
- (U-C) Navigation: Search opens the search window, the button in the status bar is gone, Delete and export stands below a line.
- (Fixed, tests only) The test that presses every control on every page used the real settings of AI programs on the PC. It could add or remove the BetterRecall entry there. The page now gets the mock flag.

## Long pages and the panic message (2027-01-02)

- (Fixed, check 114) On a slow PC a page with very long lines was still not saved: no screen in 12 minutes. A text read that ran out of time kept running in the worker, and each new read waited behind it until its own time was up. The next read now waits until the worker is free, and its time starts then. After the first late read the limit follows the time that read really took.
- The replay is black while a read waits for a late one.
- (Fixed, check 131) The panic message no longer waits behind the notification on the screen. BetterRecall takes its own notifications off the screen and out of the notification centre first (`tray_toast.rs`). When Windows refuses, it removes the tray icon for a moment as before. Not yet checked on a real screen.
- (Fixed) The folder of the explicit text model (`models\adult-text`), which is placed by hand for now, is no longer deleted at each start.
- (D-118, log only) The explicit text check uses Celarvel-Text-NSFW-Filter 1.0 Lite and scores each text block on its own instead of the whole window.
- (D-118, log only) The log also has two other ways to combine the parts of a text block, to compare them on real screens. They decide nothing.

## Image check levels and explicit text (2027-01-02)

- (Changed) The levels of "Filter explicit images" are Off, Fast, Normal and Strict. Fast is the check in the search model alone. At Normal the image filter model takes a second look before a screen is dropped. Strict checks every screen with the image filter model too. Stored values stay: `fast`, `balanced`, `strongest`.
- (Changed) New installs start at Normal (`balanced`) and download the image filter model.
- (Fixed) Harmless pages with much text were dropped as explicit images. Of 324 test pages the search model dropped 10, 36 and 66 at 70, 140 and 280 image tokens; with the second look none.
- (New, D-118) Windows with sexually explicit text are covered in saved screens and replays, without their text and title. Setting `privacy.nsfwText`, on by default, only while the image filter is on.
- (D-118) The two other ways to combine the parts of a text block are gone, the current rule stays.
- (Fixed, check 131) The panic message was sometimes still not shown when it replaced another notification. Windows loses a message that is sent right after the old one is cleared (11 of 68 tries) and reports it as shown. From 60 ms on none of 188 was lost. BetterRecall now waits half a second in between.
- (Fixed, tests only) The test of the backup log failed on dates where its captures were 60 days old.
- (Fixed) Without the model for explicit text, Settings showed "Hide windows with explicit text" as On although no window was covered. A note below the switch now says that the model is not installed.
- (New, D-118) Celarvel Text NSFW Filter 1.0 Lite (4.4 MB) is part of the model download in Full, Minimal and Lite. Existing installs fetch it in the background while the switch is on, unless it was removed on the Models page.
- (New, D-118) Recall Gate: the trigger `blocked` has the reason `explicit_text`. It fires when a window is covered for explicit text, with the app of that window, also when the rest of the screen is saved. `nsfw` stays the reason of the image filter.
- (Changed) Settings shows a note below "Filter explicit images" when Fast or Strict is chosen: "Could filter out harmless pages."

## Sweep 26 (2027-01-02)

Full code sweep at `a12a6a43`: 66 findings, all fixed. Full report: [sweep-26.md](../bugsweep/sweep-26.md). New behavior:

- (Fixed, A1, H2, H6) A searchable replay keeps the title and website of a window covered for explicit text out of its samples, also when a sample reuses the masks of the last read or the title changes meanwhile.
- (Fixed, A2, A3, A4) Excluded titles are checked when the title changes, a picture taken during an automatic pause is not saved, and program names are compared without upper and lower case.
- (New, H3) Live pictures for AI apps (`capture_app_now`) and Recall Gate rules (`screenshot` with the source `now`) get the check for explicit text. An explicit app window is not sent, in a picture of a monitor the window is black, and a picture that could not be checked is not sent.
- (Fixed, H5) One failed load of the explicit text model no longer turns the check off.
- (Fixed, H8) Unchecked monitors are kept by identity. New status field `monitorChoice`.
- (Changed, B2) The commands for the recovery code need a fresh identity check.
- (Changed, B5, B6) Unknown keys in a rule step and an empty `days` are errors when saving. Saved rules with them still load.
- (Fixed, C1) Deletes after a restore also apply to the history kept aside.
- (Fixed, C2, G7) Passwords, IDs, phone and account numbers in other digits are covered.
- (Fixed, D1) The image filter is compared with fp32 on every device before its result counts.
- (Fixed, G1, G2, G3, G4) A model set by hand to the built-in graphics stays there. Models that are not loaded yet stay off the graphics card during a game. A model returns after the game also when its move away was still running. A device check is tried three times.
- (Fixed, H4) "Select text" on a screen without text says so at once.

## Towards a Windows signature (2027-01-02)

- (New) `betterrecall.exe` and `betterrecall-mcp.exe` have version information (product name, version, publisher).
- (Changed, build) The signing list for SignPath holds only our five programs. The codec libraries come from other projects and stay unsigned.
- (New, docs) Drafts of the [privacy policy](../../PRIVACY.md) and the [code signing policy](../../CODE_SIGNING.md).

## Windows that do not respond (2027-01-03)

- (Fixed) A program that stopped responding could hold up the check for private windows and password fields, and capture with it. Both checks now have time limits (1 second to connect, 3 seconds for an answer) and skip a window that Windows reports as hung. Measured with a silent test window: one search gives up after 1.0 s instead of 2.0 s, and after under 1 ms once Windows reports the window as hung.
- (Privacy) Nothing is saved while the password fields of the window in front are unknown because it does not answer. Before, a failed search let the screen through without the black boxes.
- (Fixed, performance-critical) Programs with long lists froze for seconds while in front, because the search for password fields read every row. Process Lasso: one search takes 40 ms instead of 7,339 ms (median). [Report](../bugsweep/freeze-ui-automation.md)
- (New) Window checks over 1 second are written to the log with the step and the time.
- Not tried with a real browser that hangs. Whether these checks can make a browser hang is not known.
