# BetterRecall 0.7.1-beta: changelog (fixes and problems)

Covers `v071` after 0.7.0-beta. Contains all of 0.7.0 (`docs\releases\CHANGELOG-0.7.0-beta.md`). Fixes, and changed behavior where the user decided it (D-1 to D-11). Sources: `docs\v0.7.1-plan.md`, the commit log, sweep 21 (code at `d7fcd03`), sweep 22 and sweep 23.

Status is "fixed" unless an entry says otherwise. "Review" marks a correction the second agent asked for. IDs start again in every sweep: D16 of sweep 21 and D16 of sweep 22 are different findings.

## Sweep 21, small, rare or old bugs

What was wrong, file and fix for each ID: `docs\v0.7.1-plan.md` section 1.

### Capture, replay and sound

- **R1** `f455d527`: Sound of a program Windows hides counts as excluded while an exclusion is set.
- **A2, A11** `da04edc2`: Desktop handles are closed; the agent adds a chosen monitor that was unplugged at first.
- **K4** `66beaa8a`: Microphone and loopback close after a 10 s pause or lock and reopen on resume.
- **K4 review** `08c69358`: A source switched off during a pause loses its queued speech.
- **R3** `aedf5649`: Delete everything and uninstall find clips in folders used earlier.
- **R3 review** `b010535e`: Delete everything clears the list of used replay folders.

### Agent, worker and models

- **A18, E4** `5aec7b0a`: Failed start thread no longer hangs calls; stopped connections are freed.
- **A10** `f3f4cf34`: Monitor choice and capture interval changes reach the running worker.
- **A12** `d6471a72`: The tray icon is tried again when Windows refuses it.
- **A7, A13, F6, R15** `5b393bef`: AI client pause in tray and hotkey, quit cancels maintenance, benchmarked embedding precision kept, fixed Recall Gate key for the installed CLI.
- **B15** `7b90b1ba`: A settings.json held by another program at start is read again instead of leaving defaults.
- **F6 review** `bcd8688c`: Each embedding edition uses the precision its own benchmark picked.
- **J1** `dc5adb91`: One integrated graphics rule for Setup, agent and worker.
- **C15** `c2d6bd2b`: SigLIP on the NPU is kept when EmbeddingGemma fails there.
- **C11** `b91c5bcb`: A failed connection later in a download, 408 and 429 are retried.
- **R4** `fb3f7395`: The automatic edition download leaves removed models out.
- **B9 review** `8817e7c7`: Quitting stops a running text index step.
- **R4 review** `5cae2ace`: A removed Lite model no longer keeps the Full-only models on disk.
- **C15 review** `a61ecacf`: An EmbeddingGemma NPU failure counts also when it is over the memory budget.
- **J1 review** `6e0465f4`: RX Vega APUs are integrated and Iris Xe MAX is discrete.

### Store and search

- **B9, F1** `4c7a650d`: Search finds words inside Chinese, Japanese and Thai text and đ typed as d; replay frames no longer offer a re-read.
- **B9 review** `71d36ce9`: Thai, Lao and Khmer marks stay in the index and the query.

### AI, MCP and command line

- **B5** `ddbf1250`: AI Ask dates without an offset are local time, unreadable dates are an error.
- **B11, B16** `42a5615c`: Ollama length limit shows the cut-off notice, Local AI probe has a body timeout.
- **E12** `68cd01c4`: A failed poll keeps the last tool list, a busy pipe is reported, 8 MCP connections are allowed.
- **C16** `086d8ae6`: An empty client config file counts as missing.
- **C13** `26ffc3e1`: Ctrl+C at the purge prompt ends the program.

### Recall Gate

- **R7, R6** `6aae4672`: Invalid editor fields are not dropped, unsaved text goes with Delete everything.
- **R2** `a3b23e01`: Writes to network folders do not hold up quick steps.
- **R10** `0dd33d3a`: Localhost API accepts the same message names as the pipe.
- **R7 review** `4e885579`: An invalid field alone no longer brings old rules back.

### App windows

- **D16, H17** `3f38e80b`: Danger zone dates follow the day and an export survives leaving the page.
- **H20, H26** `d5cc3050`: Model download Cancel and busy states end with the agent.
- **H6, H22** `4d47013c`: Held keys no longer flip switches or end the first-run pages.
- **R5** `486ba442`: The approval window takes long rule changes.
- **R9** `2896ccfc`: Cancel during recording takes the consent back.
- **D31** `f8f016f9`: Release builds refuse mock mode.
- **R14** `ace9091d`: Green text on Catppuccin Latte is readable.
- **D11, D12, D30, D37, H27, R13** `b511115a`: Settings keeps edits made during a save, asks again after a cancelled re-index, sends the password with Enter; one benchmark and queued downloads.
- **R8** `19e4cf33`: A lock closes the password dialogs of Home, consent and the Gate caller prompt.
- **H37, D13, R13** `3a493c3a`: Live switches keep one call in flight and send the last value; Enter and Escape work in the Bypass Permissions dialog.
- **H20 review** `f89fe767`: A cancelled model download keeps the page busy until the agent is done.
- **D11-a review** `b5ceb8bf`: A save loads the current settings of the agent, not the older reply.
- **D37-a and D37-b review** `33db3f39`: Cancel clears queued model downloads, an earlier failure stays visible, a refused download waits for the running one.
- **D22, D23, H35** `564e403b`: Replay player keeps sound at its time, shows the picture after a paused seek, closes without waiting.
- **H2** `79925fd0`: One file dialog at a time for Browse, Gate import/export and Danger zone export.
- **D25, H31** `1b36da4b`: Late chat reply no longer stops the running answer, new answers are followed.
- **D21, D17, H2, D32, D27, D34, H31** `ced91531`: Context menus open at the pointer inside the window; launcher source pane and save guard, Replays Delete key, chat dialogs and errors.
- **D5, D16, D21, H2, H15** `b260f546`: Timeline shows delete errors, follows the day after midnight, opens its menu at the pointer and handles failed tiles.
- **D23 review** `75b99f2b`: A pause right after a seek still shows the picture at the new time.
- **D5 review** `1dc7f864`: A new delete clears the old error bar.
- **H31 and D25 review** `3f64a149`: Scrolling up is not pulled back to the end, answering a share request drops a chat still opening.

### Setup and OS Integrity

- **B10, B18** `036ab1ca`: Definition updates do not count as Windows updates, hosts file with other bytes is read.
- **C8** `c6dcaf21`: Ready page checks model files on a worker thread, once per choice.
- **C9** `ab44a711`: A truncated Setup file is reported as damaged, not opened as Modify.
- **E16** `dd543750`: The window comes back after an update or Modify when it was open.
- **C10** `96ee5a20`: Delete everything clears our model files in a custom folder and names what is left.
- **R11** `425e6db2`: Shortcut COM work runs one thread at a time, installer_tests no longer abort.

## Sweeps 22 and 23, low findings

### Capture and replay

- **A3** `a29e289e`: A screen that could not be stored is tried again after 30 s.
- **A4** `eddd7890`: Plugging in a monitor no longer shortens or empties the replay with one video per monitor.
- **notes 1, 3** `6ec4f5bf`: No sample is kept after a lock, and turning replay off frees its reserved memory.
- **B2-1, B2-2, B2-3** `df4e546d`: An ended video cannot stretch a clip, no old sample after a lock, no damaged pictures after a ring move.

### Updates, lock and agent

- **B3** `3afc8302`: An installer that fails its check is not downloaded again every 15 minutes.
- **B5** `b85fedf2`: A check during a download keeps the download state.
- **B6** `2468b984`: A newer download forgets the older one it deletes.
- **B7** `8b77ddef`: A check or failure stored with a wrong clock no longer stops automatic updates.
- **B8** `595a8aca`: Partial downloads of versions that are not newer are removed at start.
- **B9** `74826605`: The lock state is read directly while Windows sends no lock events.
- **B11** `b0cd06b7`: Alerts wait for the tray icon instead of being lost at sign-in.
- **B12** `905d213f`: An automatic model download that failed or was offline is tried again and stops at shutdown.
- **B13** `2acb4c4c`: A loose charger cable no longer restarts the worker at every flip.
- **B14** `1a9f7155`: A hotkey another program held is tried again each minute.
- **B15** `6e83b8d0`: The tray keeps the hint to press the panic key again.
- **B16** `89172fd3`: A long program path no longer cuts the script warning off the notification.
- **B17** `6f67928f`: Consent turned off again keeps the consent pause.
- **R3** `dd8575b7`: Any failure after the last byte starts the download backoff.
- **R4** `3dfa7c7e`: An installer that stays blocked is reported and downloaded again.
- **R6** `bd8d3b7f`: Without lock events three unlocked readings end the lock pause, not one.
- **R7** `3ad76d09`: Capture being off skips one retry of the filter model instead of ending the retries.

### Store, export and keys

- **C5** `ab5ff25a`: Delete everything retries a recovery code file in use.
- **C7** `3cd14a09`: An unfinished export on an unplugged drive stays listed for deletion.
- **C8** `f31c747b`: The snippet finds words without their accents.
- **C10** `348cc160`: Captures of the same millisecond have an order as neighbors.
- **C11** `0692120e`: The tool text says that times without an offset are UTC.
- **C12** `df86e217`: Wrong unlock passwords are counted while the file is held.
- **C13** `5910f803`: A write error inside the ZIP is passed on as a file error.
- `26292229`: Unfinished exports are cleaned up beside the start, not before it.
- `3747d5ff`: MCP image tools say that a time without an offset is UTC.
- `8bed062d`: A recovery code of an earlier key was accepted. If you then switched Key protection to Automatic, it could overwrite the key file, and the history no longer opened. Such a code is refused now.
- **R5** `0293f5fa`: Putting lost limits back does not overwrite a limit set meanwhile.
- **R6** `8715ff32`: A write-ahead log left of a damaged month file is deleted with its captures.
- **R7** `4db67a87`: A month file cut below one page no longer stops capture.
- `42afdefd`: An export to a full drive says that the drive is full.

### Recall Gate

- **D7** `4ad2da6c`: A step that waits for a worker does not start after the lock.
- **D8** `47406a41`: Runs from other programs and MCP follow max_running and on_busy.
- **D9** `a642c9ca`: Saving rules does not restart interval timers.
- **D14** `a56a6729`: A message over the action limit is answered with the rate limit error.
- **D6** `a5d9030b`: A direct edit does not undo rule changes made meanwhile.
- **D11** `1d2f63e4`: Files that came while a rule was off do not start it.
- **D15** `1fa39042`: A localhost API request has one time limit.
- **D16** `2bf0143d`: The localhost API is started again once its port is free.
- **D17** `4fc90007`: Lock and panic hold the rules at once.
- **review R3** `d577d0fb`: A rule that locks BetterRecall may start its next steps for a second.
- **review R8** `3f0ef9c1`: Failed starts of the localhost API count per port.
- **D3 D8 D17, review R4 R7 R9** `6a1d8719`: Built-in docs describe power levels, busy outside runs, and rules after a lock or panic.

### AI, MCP and command line

- **E9** `b0ad840c`: Changing the local server's API starts a fresh transcript.
- **E10** `a20cbd2c`: A broken or stalled answer counts in the daily budget.
- **E12** `303e88d1`: Null arguments count as not given.
- **E13** `f1c3c830`: The gate_run and gate_emit prompts show the data that goes along.
- **E15** `0328f105`: Tool calls with the same index stay apart.
- **E16** `e3f1db94`: The command line says when the connection is lost.
- **E17** `e2b90ccb`: A failed config write removes the backup it made.
- **E11** `8abd5b1d`: A lock during a read tool holds its result back.

### Models

- **F4** `e624410a`: A model whose weight files are gone no longer counts as installed.
- **F5** `fbf15a7f`: An unreadable selection.json is not replaced by an empty one.
- **F6** `cd677a15`: A model file resumed from an outdated part starts over once.
- **F7** `d7b7ed98`: A wrong 200 answer no longer empties a partial download.
- **F4 review R5 R6** `f059ff47`: An OpenVINO model needs both its files, a bench report is optional.

### App windows

- **G7, G8, G9** `87b3a23d`: Descriptions stay with their capture, end with its removal and are asked once.
- **G6** `e5aaef2e`: Replies that arrive after a lock or a removal are dropped.
- **G17** `0cd06974`: A large removal clears old results and thumbnails in the search window.
- **G18** `217832bc`: Half-typed unlock secrets are wiped when the window is hidden.
- **G4** `8a6bdef1`: A hidden main window loads no history.
- **G11** `5adf61a1`: Replay player reopens its picture after leaving the page.
- **G12** `a75fd57a`: Start BetterRecall button comes back and says when the start failed.
- **G13** `0e937291`: Failed chat open, Bypass switch and Save dialog show their error.
- **G15** `177871cb`: Home turn-on question closes on leave, hide and lock.
- **G19** `6d48a5df`: Try again keeps newly typed text.
- **G20** `f6ac6c16`: Timeline clears old tiles on a day change and keeps loaded detail text while filtering.
- **review 1 2 5** `7d4f433d`: Replay left at its end restarts with one press, Save dialog error is translated, chat errors clear.
- **review 4** `26c66b3c`: Running the same search again keeps selection, Show all and scroll position.

### Settings pages

- **H4, H5** `aa4463f8`: The protection list names only what is on.
- **H6, H7, H17, H18** `a778c910`: Rule editor keeps invalid values, text and secrets where they belong.
- **H20, H21** `b1c8c92b`: Late delete counts open no dialog, a running export keeps its Cancel.
- **H14, H15** `7b673ab3`: OS Integrity follows a running check, shortcut hint names the unusable key.
- **H8, H9, H10, H11, H12, H13, H16, H18, H19, H22** `7437a78a`: Settings keep typed entries and drop unsaved keys, model and keyboard fixes.
- **H23** `e3458971`: Messages name the settings by their present names, in every language.
- **review R5** `1bfd06f3`: An invalid rule field opens Properties, its red line goes when it is corrected.
- **review R6** `a46ca11f`: Save adds typed list text of the open page only.
- **review R7** `5855a95a`: Leaving or locking also cancels a model change that waits for Windows Hello.
- **review R8** `f0111cff`: The loaded rules text is dropped on lock and when Edit rules closes.
- **review R9** `6f68afbb`: A typed webhook secret is cleared when the secret name changes in place.
- **review R10** `d0232db8`: The German name of speech detection is corrected.

### Setup, integrity and build

- **I4** `add22849`: Trust files of the data folder and the install folder make one chain.
- **I6** `914e77f6`: Uninstall also removes old and staging folders of earlier Setups.
- **I10** `7b3122b6`: Setup removes its staging folder also when it stops early.
- **I7** `d1e7022a`: An install lost between the two renames of an upgrade is put back.
- **I11** `7690ad80`: An unsigned build never replaces the signed Setup.
- **R6** `b829a9fd`: Every stuck old folder gets its own clean-up after a restart.
- **R7** `e1d0b372`: An interrupted upgrade outside the default folder is put back too.

### Sweep 23 (pass after sweep 22)

- **D1** `aa4ffe29`: Delete everything also removes the temp copy a crash left of the rules.
- **W1** `5d97121e`: A waiting image job gets the device after at most one more OCR or Whisper turn.
- **B1** `e5721169`: Delete everything waits for a running rule save, so the rules do not come back.
- **R2** `2ff15d18`: Thinning waits once per run for a busy image file.

## After sweeps 22 and 23 (to `19b325eb`)

IDs: `D-` = decision of the user on 2026-12-23; `F` = sandbox test of Lite; `B` = first Optiplex pass; other IDs are findings of the reviews. The fixes of 0.7.0 after sweep 22 are included and listed in its changelog.

### Decisions

- **D-1** `8940be13` `f3daf55a`: A delete by the user (all or some captures) and a panic delete clear the saved Recall Gate variables, on disk and in memory. A run that started before the delete changes no variable. Retention and a panic lock without a delete leave them.
- **D-2** `9ebb0be4` `4f854512`: A chat says that earlier content is still sent after its share level was lowered. The transcript stays. The notice follows the model, endpoint and edition in use.
- **D-3** `a1291763` `4d29cbfa`: `security.unlockMethod`, `security.osIntegrity`, `ai.localVision`, `ai.rulePlaceholders` and `update.auto` are in the privacy guard. The unlock method asks in both directions and has its own neutral notice.
- **D-5** `b91a80d6` `b2b0d6cb` `2444dffa`: A crashed window starts again once, hidden and locked; capture goes on. A second crash within 10 minutes, or no connection within 60 s, ends both. Quit, End Task, Setup, updates and sign-out are no crash. A lock during a Windows Hello prompt holds.
- **D-6** `93e28947` `011967fc` `38a67e1b` `a6fc84cf`: The window tries the next graphics adapter, then software drawing (WARP). `gpui_ce_windows` is in `rust/vendor` for this and in the licence list.
- **D-7** `9c38745e` `b2b0d6cb`: Automatic update and model downloads wait on a metered connection. Checks, downloads started by the user and the files of a chosen model or edition run. A failed automatic model download is tried again after 1, 5, 15, 60, then every 360 minutes. Exception: D-18.
- **D-8** `33152d68` `6d0b7412`: The theme picked in Setup is used by a new install only.
- **D-9** `20ac3a41`: Leaving the passphrase asks once, for the passphrase. It confirms one change to one value, once, within 60 s and until a lock.
- **D-10** `14a36a9a` `7895183a`: "Next" without a password in the guide asks once; "Set a password" is the default button. Not asked while Windows Hello works.
- **D-11** `d8a73eda` `1343671e` `1ce759e4` `4a507be4`: Values filled into PowerShell `args` count as plain text. They may not name a BetterRecall folder or registry key, or `reg.exe`. Scripts that can run a value, and interpreters, keep the full scan. A user's own helper script called by its bare name is not recognised as one.
- **D-11b** `edfad3a5`: An unknown battery reading keeps the last level.
- **D-18** `f573512a` `e1a50d2a` `787ea8b8`: An automatic update that replaces a withdrawn signing key downloads on a metered connection too, with one notification per version (`securityUpdate`, can be turned off). With automatic updates off it does not. The Version card gives the reason while it downloads. After two downloads of a version that loaded data for nothing, also across restarts, it waits like the others. A download that breaks off and resumes does not count, nor does an attempt that loaded nothing. A notification that full screen held back comes later.

### Sandbox test of Lite

- **F9** `aa68b4e2` `c4bcfa10`: Ten duplications in a row lost before a frame switch to Windows.Graphics.Capture, only where it works without a border. Duplication is tried again after 10 minutes, then at growing intervals.
- **F10, F13, F14, F15** `09200d44` `e773652f`: Lite shows no replay, speech model or filter level it does not have, also in the notification settings. "Encrypt saved replays" is the exception, see below.
- **F11** `a7ad1725`: In a search by text and meaning, a page is a text match only when its words carry at least 20 % of the query, by how rare and how long they are. No word list. Text search alone is unchanged.
- **F12** `d9c14a4b` `e773652f`: The layout follows a window that was shrunk to fit the screen.
- **F16, F17** `94182350`: MCP and Recall Gate texts stay inside a small window.
- **F18** `8d62efba`: German texts use "Sie" everywhere.

### First Optiplex pass

- **B2** `e773652f`: Long messages wrap instead of running under the close button.
- **B4b** `bcebf0e3`: A cancelled test or a model load counted as a benchmark, so model versions were deleted, and a new install offered to read captures again.
- **B7, B8** `c1838a93`: The Recall Gate page asks again after an unlock and says that rules are hidden while locked.
- **B9** `c5214f0f` `b6f2c921`: One added speech model made an upgrade download all Full models. Full is preselected only when it was chosen, or when every Full-only model that is not for speech is on disk.
- **B10** `e4420488`: The old program folder stayed after an upgrade over the running app. Setup waits for each ended process and tries for 5 s; the rest goes at the next sign-in.
- **B13, B15** `957e137a`: Play uses the own player when Windows has no app for MP4 files. A clip left at its end shows its last picture.
- `35b9f543`: Honest duration of the test (5 to 30 minutes), Cancel in the download question, download progress on every page.
- `59c1f3bc`: Home and the status bar say when a visible excluded window keeps screens out of the history. No app name is sent.

### Review of the 0.7.0 fixes, and later finds

- **V1** (medium, B13) `aa437dfa`: A failed question to Windows about MP4 files counted as "there is a video app", so Play opened nothing. No program for the type now means the own player.
- **V2** (low, B17) `9a40dec8`: With text recognition off, the Redaction page and the guide say what redaction still covers (window titles, password boxes, speech in Full).
- **V3** (low, B17) `619f731c`: The banner about missing text recognition can't be closed while it lasts.
- **V4** (low, B17) `1017a096`: Windows text recognition without a usable language has its own warning, `ocr-windows-language`, with a button to the setting. As with a missing model, screens are dropped and replays stay black while a text redaction is on (decision of the user 2026-12-23). It no longer counts as ready in the protections list.
- **Review of these fixes** `d8b9b352` `43048b77` `adc8799f` `ca017bc1` `23be4cce`: A repeated search no longer closes a result you opened, and a failed repeat is tried again. The redaction note names only what is really hidden. Work that pauses the worker waits for workers stopped earlier. Windows text recognition without a language follows the rule for a missing model from the first second. The status bar and Home say "Not saving: text recognition is not working" instead of "Capturing" while screens are dropped.
- **V5** (low, B15) `3457d4db`: When the pictures end before the clip does, the player looks once more 5 s earlier instead of staying black.
- **B18** (medium, from 0.7.0) `87f5f878`: Uninstalling a model waits for the worker and tries again while files are open.
- **B19** (low to medium) `00805d60`: The search window repeats a search whose meaning part timed out after 4, 8 and 16 s, as long as the same text stands there. Selection and scroll position stay. While the viewer is open it waits.

### After the B20 review and the second test round

- **B20-N1** (low) `acb6420e`: The first read of a worker counts as starting, so "Replay cannot check screen text" no longer shows while text recognition loads. The replay stays black.
- **B20-N2** (low) `020592d2`: Only finished reads of a loaded model count for the timing of reads.
- **B20-N3** (low) `d1bc2a5d`: While text recognition loads, a screen is grabbed again instead of stored without text, with redaction off too.
- **B20-N4, P2, P3** (low, privacy) `0a3a2e43` `5f89f018` `14b35685`: After a change of the text recognition engine, device or language, or of laptop mode, every screen is read again. A read by a worker with old settings is dropped.
- **B20-N5** (low, privacy) `f296c5f8`: After a redaction was turned on, search frames of a replay from before the change stay out of the history. The video itself: D-15.
- **B21** (high, privacy, also in 0.7.0) `a340123f`: After a start, a replay could show one picture with private text before its black boxes. Boxes and the checked state of a screen change in one step now.
- **B22** (medium, privacy, also in 0.7.0) `988e5a41`: While a window that forbids screenshots was open, screens were not read for the boxes of replays any more.
- **D-14** (privacy) `a0f30a7b`: "Update older captures" also blacks out private text in pictures of screens that were saved without any text.
- **D-15** (privacy) `73d9d8c5` `96a17776` `00975730` `77eb0b73` `59aee6ad`: Turning on a redaction makes the video already in the replay buffer black. Replays that are being saved start again. Each screen stays black until its text was read after the change, however long that takes. When "Redact passwords" is turned on, no screen is saved until the password boxes were looked for. A screen that shows an excluded or private window is not read and stays black until that window is gone. NVIDIA, AMD and Intel encoders checked with real video.
- **Banner texts** `77fdb3ad`: Three replay banners say that whole screens stay black until they were read, after a start and after a redaction was turned on (final texts: `8efdabc4`).
- **Player** (low) `f972e02d`: When the clip file was deleted while the player was open, a raw Windows error appeared. The player says that the file was not found.
- **Details of a capture** (low) `74587008`: A title or link without spaces wraps instead of running off the edge. The card of the search model names version 1.1 before it is installed; it said 1.0.
- **Search frame of a replay** (low, since 2026-11-22) `31cfc7c8` `bba73249`: The frame for 0:00 could show an older picture although the screen had changed before the clip began. An older picture is used only while the screen stays the same.
- **Windows text recognition** (low) `3ebc0e04`: The setting says that it can miss lines, such as some card numbers, and that what it misses is not hidden.
- **B20-P1** (low to medium) `eb78f111`: Text recognition that loads for more than 5 minutes counts as failing, so the banner and the notification appear.
- **B17, Lite** (low) `8cb4a760`: The banner about missing text recognition does not mention replays in Lite.
- **B17** (low) `dca630c8`: The status bar says that nothing is saved while text recognition is missing.
- **G5** (medium, privacy, since 0.5.0) `acd38a58` `3427bdb2`: Screens saved while text recognition was missing or failed were never offered for another read, and "Update older captures" read only the text, not the picture. They are offered now; the picture is redacted, replaced and its old bytes are overwritten.
- **W2-4** (low) `3c5881c9`: "Delete everything" works without Windows Hello and without an unlock password.
- **W2 L1** (medium) `163d5df8`: A save of the settings cut off by a crash is used at the next start. Before, the default settings came back, without excluded apps and retention.
- **Setting names** (low) `d2037612`: Notifications about lowered privacy or restored settings name a setting as the Settings page does, not by its key.
- **Player** (low) `4ddcf9b9` `7f86a6ec`: A clip whose picture does not change plays to its end, sound included. Before, it stopped when the last picture was read.
- **G4** (low) `fd9043cd`: The question before uninstalling text recognition says that new screens are not saved without it.

### Small windows, texts and key protection

IDs: F15 and F16 continue the sandbox test. G1, G2, G6 to G8, T1, T2 and U2 to U5 are from the last look at small windows and texts, and are not the IDs of sweep 22.

- **G6** (medium, security) `21f5aff5` `5d96c5f4` `c5f0578d`: On a PC without Windows Hello a key passphrase could not be set; Save only said to unlock with Windows Hello first. Save opens a dialog for the new passphrase now. Setting it needs a check that it is you, with Windows Hello or the unlock password. A passphrase that exists is not replaced without the old one, and leaving Settings cancels the change. The new key file is read back before it replaces the old one and the TPM key is deleted. Only a key the TPM is losing can be saved without the check. Limit: see "Not done or deferred".
- **Forgotten passphrase** (since 0.4.2) `7acbc674` `2eee5710` `a86c23dc`: With a key passphrase, the locked screen offered no recovery code, only wiping all data. Now it offers the code in the main window, the search window and the Recall Gate Editor, or says that none is set. The locked page scrolls in a small window, and typed codes and passphrases are cleared when the window hides or another window unlocks.
- **After the recovery code** `8ff2b2e2` `e53c6df0`: A kept copy of an earlier key file is also removed when the history opens, once the key protection was changed after the copy. A key file that cannot be written has its own message. "Wrong recovery code." is shown in the language of the app.
- **Recovery code checks** (security) `77575ae2` `a86c23dc`: A code is checked against the history before anything changes, also when it resets the unlock password. A correct code of an earlier key says "This code belongs to an earlier history." When a file of the history cannot be read, the message is "A file of your history is in use. Try again." "Delete everything" removes the recovery file before a new key is written, and tries again when the file is in use.
- **Missing store** `77575ae2` `044a76ee`: If `store.db` is missing, a recovery code cannot be checked. The key file is then kept as `keys\datakey.bin.kept-<time>` before a new one replaces it; if it cannot be copied, it is not replaced. The kept file is deleted by "Delete everything", and by a change of Key protection when the store is there and the present key opens it.
- **Key file in use** `044a76ee`: A key file in use is no longer called a wrong passphrase. Read-only key files can be deleted.
- **Unknown recovery status** (low) `a86c23dc` `4940f65a`: Settings, the lost key banner and the password reset no longer take "no answer" for "no code". Settings reads the status again every 5 seconds until it is known. A reconnect keeps a code you are typing.
- **Lost TPM key** (security) `00ef1dc0` `d37b41bd` `92e97c05`: Protecting the key after the TPM lost it asks for Windows Hello first, and for the unlock password when Hello fails. The loss is also known after an unlock with a recovery code. A check answered after you left Settings saves nothing.
- **Passphrase and password dialogs** (low) `0d860bbf` `f95b5f4c` `a71fcc1a`: Enter goes to the next box and then confirms. The boxes and questions for a new passphrase name the passphrase, not a password. When new passwords are refused, the boxes are emptied and the first one has the focus.
- **Remove recovery code** (low) `05567a43`: With passphrase protection, the question says that only the passphrase opens the history then, and that the history is lost if you forget it.
- **Open lists** (low) `d6143f30` `ba6aec5b`: Lists, the settings search, the category menu and the Timeline calendar are drawn above the banners. They close on a click elsewhere or on their own box, when the page scrolls and when a dialog opens.
- **Search shortcut** (low) `604678b5`: The first press after a start with BetterRecall locked opened the search window and closed it at once. It stays open now and shows the unlock page.
- **Text wrap** (low) `b7355205` `971445b8`: Descriptions in Settings sometimes ran out of their card on one line. The UI library (gpui-ce) lays such text out again at the width of its box.
- **OS Integrity** (low) `30e55ca9`: Long registry and file paths in findings wrap in narrow windows.
- **Restored settings** (low) `d7e75f7f`: The banner about restored privacy settings uses the names shown in Settings.
- **V2, guide** (low) `10adbe56`: The last page of the guide says why redaction is missing when text recognition is not installed or Windows has no language for it.
- **New passphrase** (security) `23b1531e` `b1bd6347`: After "Delete everything", or on a new install, with a key passphrase, one box took any text as the new passphrase without saying so. Now BetterRecall asks for a new passphrase, twice. A key is created only when it is certain that there is no key file and no data, and never while the data folder is missing.
- **Key file comes back** `b1bd6347`: A key file that is put back while BetterRecall runs is read without a restart, and no new key replaces it.
- **Empty pages after a passphrase** `84ac4a70` `2c8b2f89`: After a passphrase unlock at start, Timeline, Replays and AI Ask could stay empty although the history was open. The unlock now opens the history before it answers, and a page that asked too early loads again. A lock that comes while the history opens is no longer undone.
- **Search window, unlock** (low) `1ebd6ff8`: The password box has the focus when the search window opens locked. Before, typed text went nowhere.
- **Recall Gate Editor** (low) `07447baf`: With Developer Mode on and a key passphrase not yet typed, the editor showed "Try again" without Unlock. The rules count as locked now.
- **Menus and lists** (low) `87d841dc` `f42a66d4` `ed8572a0` `31dec848` `95b6529d`: Right-click menus close on scrolling and when a dialog opens. Lists and menus also close for the questions of the whole window. The search window closes the menu of a capture that was removed.
- **Timeline filter** (low) `be4f2f68`: The box says "Filter by title, app or website". It promised text, which the filter never searched.
- **Current password** (low) `dd810f45`: Enter goes to the next box.
- **Log** (low) `dce325f3` `2db93596`: In Lite, a dropped image is logged with the filter level that applied, and no replay sample interval is logged while replay is off.
- **From 0.7.0** (medium, privacy): long lines read in parts `f71a0b01` `6908973b`, black bar over the first and last character `ec117ba3` `1530f3d9`, long dashes in card numbers and IDs `b37bb6a4` `6370eaec`, card numbers that lost one digit when read `c94b5209` `e1968ce5`, replay cover of unread screens `4e7c2ae6` `1b8e023c`, also after a start `8efdabc4`. Described in the changelog of 0.7.0 (O-WIDE, O-BAR, O-DASH, O-LOST, O-COVER, O-LATE).
- **Two banners and a dialog** (low) `90893cd8` `b3880de4` `5b99ee1e`: At the smallest window size with two banners, change password showed only its buttons. In a low window the banners fold while a question is open, but not while a picture or a replay is open. The dialog scrolls to an error and to the box with the focus.
- **Texts** (low) `2f24ae52`: With "Read text in screenshots" off, the notes also name saved replays. The guide in Lite no longer names replays, and the benchmark page in Lite no longer names a change of the search model. A past day without captures says so instead of naming waiting captures.
- **First page** (low, since the Rust port or earlier) `6e5fdf58` `e87460f3`: When a new window opened straight on Models, the list stayed empty until Refresh. The window never loaded the page it started with. Other Settings sections had the same fault, for example OS Integrity with a grey switch. The first page is loaded now, and the shown section again after a lost connection comes back. "Store is locked." on Integrations goes away after an unlock.
- **Dialogs in low windows** (low) `9004669a` `01e0007e` `5828e5e7` `a0c82a9e` `504d1327`: At the smallest window size the title and buttons of Bypass Permissions, screenshots without asking, change password and the new passphrase could be outside the window. The text scrolls now, with a scroll bar and by key, and the buttons stay. The note about blacked-out text stands above the picture before an image is sent. Long page titles and the status text end with dots `d4d18ea2`.
- **Import of rules** (low) `9213eff1` `18a95941` `736cd170`: The question also lists the new rules. Control and hidden characters in rule names are shown as such, and long names are cut, so a name cannot look like another row. The note about rules that never run in Lite looks at the imported rules.
- **Recall Gate** (low) `e7dab0ea` `47653a01` `64ff4c30`: An answer that ran into the time limit could be reported as broken off. The editor says when a trigger never runs in Lite. The log says when a write path is not absolute, without the path.
- **PC test** (low) `26521f56` `c3a22102` `5a2eb4e4` `dfcc7f18` `f506541c`: The banner no longer promises new settings. In Lite the test skips the replay encoders and names text reading, not an image. After a change to the full edition Home offers the test once more.
- **Download size** (low) `4e0195eb`: The question before a change of edition said "Download: 0.0 MB", and then 547 MB were downloaded. A model with one of its two versions on disk counted as complete, and the size used the old choice of files. The size and the free space check now count every file that the change downloads. Before a benchmark, the button can say "Download Full (547 MB)" although search already works.
- **Texts on AI tools** (low) `be79b933` `0956f7f6`: Bypass Permissions for MCP said that BetterRecall stops asking before it shares your history. Tools that only read text never ask; the switch acts only on saving a replay. The texts say so.
- **Missing search models** (low) `be79b933`: The banner said that Timeline and search stay empty. New screens wait, older captures are still found by their words. In Lite the search window no longer speaks of visual search.
- **Saved replays in Lite** (low) `a02e11b1` `a0336ceb` `4f459d8d`: The question before a change to Lite says that saved replays stay on the PC. In Lite, the notice about kept replays after a delete no longer sends you to the Replays page, which Lite does not have.
- **Recall Gate docs** `31db5837`: `%USERPROFILE%` is filled in only when it stands in the path itself, not when a value brings it.
- **G2** (low) `db5c3737`: `%USERPROFILE%` at the start of a write or append path is filled in when the rule is read, before the review, the protection and the write folder checks. Only text you wrote is filled in, not a value from a step or an event.
- **G1** (low) `94d1098d`: The Recall Gate page marks rules that never run in Lite: rules on speech, and rules only on kinds that the name and address detector finds. After a save or an import, the message says so if such a rule is on. The rules are still saved.
- **G8** (low) `af2252ab` `15b73f20`: "Delete everything" and the removal in Setup name what they delete, also AI chats and Recall Gate rules. "Delete everything" also says what stays: settings, downloaded models, the unlock password and saved keys for AI and integrations.
- **U5** (low) `1b7b4685`: "Delete everything" shows its error and result inside its own box.
- **U2, T2** (low) `1ba2cc59` `ce554e29`: The unlock page scrolls, shows a scroll bar and gives up its empty space when the window is small or a banner takes room.
- **U3** (low) `04679c05`: A banner fits into a small window; a longer one shows a scroll bar.
- **F16** (low) `ba62fbaf` `423bd0ee`: The relay path on the MCP page and the path of the models folder wrap, also in the questions before a download, a test and an uninstall.
- **N** (low) `746ac186`: The Capture tile on Home wraps a long state, so the lock state stays readable.
- **U4** (low) `56927952`: A small estimate of the capture storage says "less than 0.1 GB a day" instead of 0.0. Sizes and measured times use the decimal mark of the Windows region.
- **T1** (low) `4051b309`: So do the numbers in the reasons on the test page.
- **G7** (low) `29759e0a`: In Lite, or when image speed was not measured, the test page no longer says that a device embeds an image in 0 ms.
- **F15** (low) `f81c60a8`: In Lite, "Encrypt saved replays" shows its saved value, greyed, and no warning about plain MP4 files.

### Sandbox test of 0.8.0 in Lite, faults that 0.7.1 had too

- **F5** (medium) `918e0375`: The window comes back after an update when it was open before. Setup and the agent both asked for Home, and the second request hid it again. Clicking a notification no longer hides it either.
- **F2** (low) `a1251dd3` `bd4a5669` (review): Changing the edition in Setup with "Install models later" downloads nothing by itself; the app offers the missing models until they are installed or the edition changes. This also holds for a silent Setup with `/edition` and for text recognition files. A change with a model download, or in the app, fetches as before.
- **F4** (low) `f7071d30`: With only the data left on the PC, Setup lets you choose the edition, and the Ready page lists only the models that are missing.
- **F6** (low) `4064c5e4` `642dcdad`: `betterrecall ipc resume` and the MCP tool `resume_capture` report an error while the pause after the panic key lasts, exit code 1. A Recall Gate step that resumes fails then, too.
- **F1** (low) `b1467da2`: The language setting no longer says that Setup stays in English.
- `39fb863e`: The replay page of Lite has no benchmark link.

### Last Optiplex round (2026-12-24)

- (low, privacy) `9421efb2`: The text recognition time no longer counts time asleep. One read that was running when the PC went to sleep raised the average, and replays were checked for private text only every 60 s instead of every 5 s for some minutes.
- (low, privacy) `5a18c640` `09cd1c31` (review): When the search for password boxes fails, the boxes found before stay covered for the same window, title and place, at most 60 s of time awake, and the search is repeated after 1 s, three times, then every 5 s. Without known boxes nothing is covered, as before.
- (low) `ec7ec228`: The free space check measures the data folder itself, so a folder that is a link to another drive is checked on that drive.

### Promises that were not kept in full (2026-12-24)

Found by a check of features that contradict each other. Older versions have all four; 0.7.0 has the same fixes.

- **H3** (high, privacy, wording) `2105cdc5` `5e148d6d` `45b5ea50`: The lock texts said that the history locks when BetterRecall closes, but AI apps and scripts keep reading after an automatic lock while "Keep scripts, MCP and Recall Gate working while BetterRecall locks itself" is on, which is the default. The lock line, the relock settings and the user guide now say so. Lock and the panic key stop them, as before.
- **H1** (medium, privacy) `a80f0ca6`: The no-network guarantee said "On" while AI assistants (MCP) or scripts (IPC) could read the history. Both now end it and are listed as a reason with a button to their setting. A banner that was closed does not come back because of this.
- **M7** (medium, privacy) `ef14b8c8` `ca6acc19`: With text recognition switched off, no page said that card numbers and other private text are saved readable. A banner says it now. It can be closed, and stays closed through a pause.
- **H4** (medium, security) `4124fbf3`: `gate_get` gives an AI client the whole rule, with passwords and tokens in it. The row of the tool says so, and each read is in the audit log with the client and the rule name.
- (low, accessibility) `b40026f8`: A greyed-out switch is reported as disabled to accessibility tools.

### Keys while BetterRecall quits (2026-12-25)

- (low, privacy) `40fd29a2`: The panic, lock and pause keys and the tray work until everything else has stopped, and what they did counts at the next start. Before, a key pressed while BetterRecall was quitting did nothing. A window that hangs at the very end is ended after 10 seconds.
- (low, privacy) `3972adf3`: The minutes of a panic delete during quitting are noted before the delete starts. If the process ends in the middle, the next start finishes it.

### Image filter and screens you can already see (2026-12-25)

- **D-48** (medium, data) `6f8a963b` `873e1430`: From 0.7.0: the explicit-content filter only checks screens that are still hidden, and a stricter setting counts for each of them at once.
- (low, privacy) `3f7ad55e`: After a change of the filter's strength the worker restarts first, so no check starts with the old strength.

### Models with the update (2026-12-25)

User decision D-52, added after the freeze.

- `76ca5867`: The app asks the verified Setup which models it needs, downloads the changed files to `.staged-update` in the models folder, installs, and switches them in one step. Setup does the same on an upgrade by hand. A new notification, "New AI models".
- Review, first pass (3 high, 1 medium, 6 low): `4d5595dc` a model removed while the update waits stays removed; `c3ea1347` a withdrawn signing key is not held back by a notice or a download, and the models get 30 minutes at most; `2996aff1` Cancel or a closed window keeps the loaded files; `003bb4d1` Setup is asked through the same protected start as the install; `f86e28c4` free space, lock order and a changed models folder.
- Review, second pass: `e22aded4` the 30 minutes count from the first try per version; `358c50f4` 10 s for a server answer; `c3a3ab38` a switch cut half way; `94d534e0` old staging folders go after 14 days.

### Guides

- (low) `aa490708`: The "What's new" guide could open for a moment after the consent page of a fresh install, before the first guide. It stays away until the first guide is done.

### Window

- (D-94) A prompt darkens the whole window. The Settings menu, the page heading and the title bar stayed bright, because each part of the window drew its own dark strip and new parts were forgotten. Now one sheet covers the window, painted last, right under the prompt. A picture test opens a prompt on every page it can reach and checks each edge of the window; with the old code it failed on every page that had a prompt.

### What's new window (2026-12-27)

- (D-106) The "What's new" window of 0.7.0 also shows the changes of this version. The release notes start with a short list; the full text is folded below it. The page of a release starts with a banner (from 0.7.0 on, in a dark and a light version) and Highlights, and every section has an icon. "View on GitHub" opens the release on GitHub. Links in the texts work. The list shows the version first and the full date below it.
- The pictures in the window are made smaller with smoothing first. Before, thin lines of the banner, such as the edge of a box, disappeared in a small window.
- The window also opens while BetterRecall is locked or a benchmark runs. Before, it waited for both without a word, so it seemed to be missing after an update.

## Tests and texts

- `8d28b5bf`: The capture interval test follows the worker setting; the desktop handle test runs without an input desktop (A10, A2 of sweep 21).
- `4cdb6acf` `868ac61d` `09a66173`: MCP and Recall Gate tests follow the fixes above.
- `d68a913e` `df4ecf7b` `9e3338d5`: New texts in all languages.
- Tests that failed once under full load and passed alone: `delete_files_leaves_nothing_to_flag_at_start`, `attaching_to_the_input_desktop_keeps_one_handle`, `a_response_that_breaks_off_is_an_error`, `lite_keeps_captures_through_a_locked_store`.

## Not done or deferred

- Hand-check builds (`docs\v0.7.1-plan.md` section 2): built, not yet checked on a test machine.
- R11 of sweep 21, second test (`a_crash_with_both_lanes_busy_blames_the_first_op_of_each_lane`): 1500 runs without a failure, cause not found, nothing changed.
- H8 of sweep 21 was already fixed in 0.7.0. E6 and F9 of sweep 22 were refuted.
- B16: the worker in Lite uses 1029 to 1287 MB where its limit is 1024 MB. Open. It does not grow: 1031 MB after 1 minute, 1035 MB after 30 minutes of work (`735c5c33`, Optiplex).
- Windows text recognition, when chosen, leaves out lines made mostly of ones. Open; BetterRecall OCR reads them.
- G5, downgrade: 0.5.0 to 0.6.1 mark a screen that could not be read as read, and it is not offered again after the next upgrade.
- G6, limit: on a PC with neither Windows Hello nor an unlock password nothing can check who sets a passphrase. Anyone at the unlocked PC can set one and shut the owner out. An unlock password prevents it; a recovery code still opens the history.
- Limit: if you put an old `keys\recovery.bin` back after "Delete everything", Settings says "A recovery code is set.", but that code does not open the new history.
- Low, open: "Set a password" in the question of D-10 leaves the focus on Next, not in the password box.
- G3: a window process ended by another program with an error code counts as a crash and comes back once. Stays as it is.
- Findings moved to 0.8.x with the reason: `docs\v0.7.1-plan.md` section 3 and `docs\v0.8.0-plan.md` section 4.

## Checked

- Code: `aa490708`; after that only docs changed.
- Tests of the window at `aa490708`: 428 passed, 0 failed. Full run at `c7aff737`, before that last change of three lines: 3091 passed, 0 failed, 23 ignored, clippy clean, conformance 44 passed, 0 failed.
- Optiplex, `e6f05685`: updates, F1 to F6, D-18 without a real metered line, pause after the panic key and the black cover after a start passed; nothing failed. The three fixes of the last round passed there with `3a595284`.
- Windows Sandbox, `e6f05685`: real update 0.7.0 to 0.7.1, silent, in the Setup window and with the window closed before: the window came back each time.
- Earlier full run at `a9824a3d`: 2917 passed, 0 failed; clippy clean; conformance 44 passed, 0 failed.
- Optiplex, first pass with `1f5335df`: update from 0.7.0, refused downgrade, pause by an AI client, menus, export, long rule prompt, text recognition in five languages, Lite install, guide, search, MCP tools and greyed settings passed.
- Optiplex, `79742fc1`: update over a running agent with settings, history and keys kept, and hand checks 116 to 126 passed. The replay start test (5 of 5 clean) ran on `e53c6df0`. Not checked: the reset question over an open Settings list. Known: when an old key file is put back while the page asks for a new passphrase, the two boxes can stay for up to about 40 s; a text typed there is refused and the file stays.
- Not tested by hand: the fixes after the first pass and the checks in `docs\v0.7.1-plan.md`, after those of 0.7.0.

## After the release of 0.7.0 (2026-12-27)

- **What's new window: "Full changelog"** opens the page of the release on celarvel.com (`/BetterRecall/Changelogs/<version>`) instead of the release on GitHub, for every release in the list. The dates come from the exact time of each release and follow the time zone of the PC; they were fixed days before.
- **Sweep 24 D1 (medium): Setup announced a smaller model download than it made** (1.1 GB shown, 1.62 GB loaded, seen on a real upgrade). Cause: a model with one version on disk counted as complete, although the new choice also wanted versions that had been left out. Fix: `remaining_model_bytes` counts every file with the new choice.
- **Sweep 24 D2 (medium): Home asked for files of the image filter (46.1 MB) although the filter worked.** Cause: the comparison with fp32 noted the missing file in `models-needed.json`, and nothing took the note back. Fix: a comparison notes nothing, and the note goes once a filter has loaded on Automatic.
- **Tests:** the runner no longer reports an error when only `br-ui` is tested (it has no documentation tests).

## Sweep 24 (2026-12-27)

Report: `docs\bugsweep\sweep-24.md` on `main`. The setup and image filter faults D1 and D2 are listed further up.

| ID | Severity | What was wrong | Fix |
|---|---|---|---|
| A1 | medium (privacy) | Pressing the panic key at the moment an unlock finishes locks BetterRecall, but the pause of the panic key is lost and recording goes on. | The lock comes first, and an unlock ends only a panic from before it. |
| A2 | low (privacy) | The delete of the panic key is not repeated after a restart when the process ends while it runs. | The delete is written down before it starts. |
| B2 | medium (security) | A lasting approval of a signed program is not exact enough about which program it covers. | The name from the signed version data is part of the approval when it differs from the file name. |
| D3 | low | An update that is fully loaded waits for Wi-Fi when only its models are unfinished. | Only the models wait. |
| D4 | low | Cancelling Setup throws away models that BetterRecall had already loaded for the update. | Setup keeps the folder when it held a plan before. |
| E1 | medium | On the Recall Gate page, an identity check that is still open after leaving the page can confirm another rule that is waiting. | A check belongs to one question and ends with it. |
| E2 | medium (privacy) | The Developer Mode dialogs on About stay open after a lock, with the part of the password that was typed. | Lock and leaving the page close it. |
| E3 | low | Windows Hello stays open after leaving Settings or the first-start pages. Its answer changes nothing. | The check ends with the page. |
| E5 | low | On a slow PC, an identity check can open after its page was left or BetterRecall was locked. | An answer after leaving opens nothing. |
| E7 | low (privacy) | The words and filters typed in Timeline stay in memory while BetterRecall is locked, and the filters are still set after the unlock. | The lock clears both boxes and the filters. |
| F4 | low | With a passphrase, pages in Settings can go on showing an error after the history has opened. | The open page loads again. |
| F5 | low (privacy) | Settings > Integrations goes on showing the names of saved secrets after a lock. The secrets are not shown. | Cleared on lock. |

## Hand check on the second test PC (2026-12-27)

| ID | Severity | What was wrong | Fix |
|---|---|---|---|
| x-editor-relock | high (privacy) | After the Recall Gate editor was closed, the history no longer relocked when BetterRecall was minimized or closed, until the app was restarted. The closed editor still counted as a window in front. 0.7.0 has this fault too. | Closing the editor clears that mark. |
| Local AI pictures | medium (privacy) | With Local AI, AI Ask sent redacted pictures of captures to the local server although "Local model can read images" was off. After the first answer the chat also said that earlier content had more details than you share now. | The chat uses the level that may really be sent: text only for a model without images. Pictures from earlier in the same chat stay on this PC too while the switch is off. |

## Emergency updates (2026-12-27)

Taken over from 0.8.0 (D-54 to D-56).

- `978f2842`: `emergency.json` is a signed file beside `update.json`, bound to its SHA-256, with a class (privacy, data-loss, security, other-critical), a reason and `emergencySince`. It counts only inside the same major and minor version, with a higher patch number. Format and signature are those of 0.8.0.
- `b4c1b87f`: With automatic updates on, a marked update installs without waiting for an idle PC, also on a metered connection and with notifications muted. A running save, export, delete or model download is not interrupted, and new work is refused until the step has ended. A missing, damaged or wrongly signed mark leaves a normal update. Automatic checks run every 4 hours (before: 12).
- `b4c1b87f`: A Setup that ends without a result counts as a failure. After 3 failures of an emergency update one notification asks the user to install it, and later tries wait until the user is away. A Setup that hangs holds up saving, export and delete for about 10 minutes at most.
- `89c86cae`: The release scripts and CI make and sign the mark. They refuse it without class and reason, with a new major or minor number, or with anything but critical fixes in the changelog. A published mark can't be withdrawn quickly, only a newer release helps.
- It helps only from 0.7.1 on: 0.7.0 does not know the file and takes such a release as a normal update.
- Not taken over: the update banner on every page, the yellow dot and the notification once per start (0.8.0). The reason shows in the notifications, and an error on the update page.
- Needs testing: checked by automated tests only, not in the running app.
