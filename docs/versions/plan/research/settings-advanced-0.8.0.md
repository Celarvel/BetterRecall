# Settings redo for 0.8.0: what goes into Advanced

Approved by the user on 2026-12-29, all six recommendations below included. Not built yet. Based on commit 148a3420 and, for Inference & Performance, on design sections 14 and 17.

## Summary

- Counted: **190 settings** = 165 of 165 in the schema (`ALL_SETTINGS`) + 25 that pages draw themselves. All 190 are in the tables.
- Result: 132 stay visible, 40 in Advanced, 15 merged into another row, 3 removed. (Schema only: 110, 37, 15, 3.)
- Of the 40 in Advanced, 15 are already decided in the hardware design. **25 are new here.**
- Advanced appears on 7 pages: Screen capture, Instant replay, IPC and MCP, Notifications, AI Features, the joined text and search page, Performance and hardware.
- Privacy, Redaction, Explicit images, Security, Recall Gate, Integrations and Storage get none: each row there decides what is recorded, hidden, sent, deleted or who may read. They get a better order and headings.

**Decisions (all as recommended)**

1. Join pages: Keyframes into Screen capture, and Search and index with Text recognition? (Recommended: yes. Alone they keep 1 or 2 visible rows.)
2. Notifications: one switch each for "New screens are not saved" (3 today) and "Running on a fallback" (4 today)? (Recommended: yes. They can then no longer be muted one by one.)
3. AI Features: move the two daily limits and the local server API to Advanced, although the approved design says "unchanged"? (Recommended: yes.)
4. Remove the rows Preview cache and Maximum segment, and set changed values back to the default once? (Recommended: yes. Runtime and device was already decided.)
5. Security keeps about 13 visible rows and cards because of your rule. Accept that, or allow Memory isolation in Advanced? (Recommended: accept.)
6. Change threshold and Minimum change also influence which screens are kept, but only as fine tuning set by the preset. Advanced is still right? (Recommended: yes.)

## Tables

"visible, page X" means the row sits on page X today. "Approved design" means design sections 14 and 17; there the row leaves its old page. This is the only place where rows move to another page against "same page", and it was decided before.

### Appearance (6 rows)

No Advanced section: six simple rows, all things a new user looks for.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Language | `ui.language` | visible | visible | First-time choice |
| Theme | `ui.theme` | visible | visible | First-time choice |
| Catppuccin accent | `ui.catppuccinAccent` | visible, greyed out without Catppuccin | visible | Show it only while a Catppuccin theme is chosen; today it is greyed out |
| Animations | `ui.motion` | visible | visible | Accessibility |
| Search window on top | `ui.searchAlwaysOnTop` | visible | visible | Short page, no gain from hiding it |
| Start minimized | `ui.startMinimized` | visible | visible | Looked for under "startup" |

### Keyboard shortcuts (7 rows)

No change. No Advanced section.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Search | `hotkeys.search` | visible | visible | Main shortcut |
| Open timeline | `hotkeys.timeline` | visible | visible | All shortcuts belong in one list |
| Open home | `hotkeys.home` | visible | visible | Same |
| Pause and resume | `hotkeys.pause` | visible | visible | Privacy |
| Save instant replay | `hotkeys.replay` | visible | visible | Main shortcut |
| Lock history | `hotkeys.lock` | visible | visible | Security |
| Panic | `hotkeys.panic` | visible | visible | Security |

### Notifications (20 rows)

Longest page. New: headings (Capture, Replays, Privacy and security, Updates, Recall Gate), 5 switches folded into 2 others, then Advanced. The old switches are stored one by one in `notifications.muted`, so a combined row writes all of its names. If only some of them are off, the row says "Partly on".

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Quiet during full screen | `notifications.quietFullscreen` | visible | visible | The setting most people want here |
| Capture paused | `notifications.show.capturePaused` | visible | visible | Combined row "New screens are not saved" |
| Screen capture stopped | `notifications.show.captureStalled` | visible | merge | Into "New screens are not saved" |
| Replay saved | `notifications.show.replaySaved` | visible | visible | Often turned off |
| Replay not saved | `notifications.show.replayFailed` | visible | visible | Loss of a recording |
| Privacy restored or changed | `notifications.show.privacy` | visible | visible | Privacy |
| New screens dropped | `notifications.show.ocrDropped` | visible | merge | Into "New screens are not saved" |
| Fallback: text recognition | `notifications.show.fallbackOcr` | visible | **Advanced** | Combined row "Running on a fallback"; the banner in the app stays |
| Fallback: speech to text | `notifications.show.fallbackWhisper` | visible | merge | Into "Running on a fallback" |
| Fallback: graphics device | `notifications.show.fallbackDevice` | visible | merge | Into "Running on a fallback" |
| Fallback: other | `notifications.show.fallbackOther` | visible | merge | Into "Running on a fallback" |
| Recall Gate | `notifications.show.recallGate` | visible | visible | Rules use it for their own messages |
| A program asks often | `notifications.show.bypassHint` | visible | **Advanced** | Rare hint |
| Panic | `notifications.show.panic` | visible | visible | Security |
| Developer Mode | `notifications.show.developerMode` | visible | visible | Security |
| Security update | `notifications.show.securityUpdate` | visible | visible | Security |
| New AI models | `notifications.show.modelUpdate` | visible | **Advanced** | Information only |
| Update available | `notifications.show.updateAvailable` | visible | visible | Often turned off |
| Update installed | `notifications.show.updateInstalled` | visible | **Advanced** | Information only; About shows the same |
| Update failed | `notifications.show.updateFailed` | visible | visible | Needs action |

### Privacy (10 rows)

No Advanced section: every row decides what is recorded, kept or deleted.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Never capture these apps | `privacy.denyProcesses` | visible | visible | What is captured |
| Never capture apps in these folders | `privacy.denyPathPrefixes` | visible | visible | What is captured |
| Never capture windows whose title contains | `privacy.denyTitlePatterns` | visible | visible | What is captured |
| Detect private browser windows | `privacy.browserBadgeDetection` | visible | visible | What is captured |
| Respect apps that hide from capture | `privacy.honorDisplayAffinity` | visible | visible | What is captured |
| Pause when the PC is locked | `privacy.pauseOnLock` | visible | visible | What is captured |
| Panic purge (minutes) | `privacy.panicPurgeMinutes` | visible | visible | What is deleted. Move to the end of the page |
| Record the website | `privacy.recordSite` | visible | visible | What is kept |
| Search history | `privacy.searchHistory` | visible | visible | What is kept |
| Searches to keep | `privacy.searchHistoryMax` | visible | merge | Number field in the row "Search history", shown while it is on |

### Redaction (9 rows)

No Advanced section: every row decides what is hidden.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Save only with text recognition | `privacy.requireTextRecognition` | visible | visible | What is hidden |
| Hide passwords | `privacy.redactPasswords` | visible | visible | What is hidden |
| Hide card numbers | `privacy.redactCards` | visible | visible | What is hidden |
| Hide IBANs and ID numbers | `privacy.redactIds` | visible | visible | What is hidden |
| Hide birth dates | `privacy.redactBirthDates` | visible | visible | What is hidden |
| Hide email addresses | `privacy.redactEmails` | visible | visible | What is hidden |
| Hide phone numbers | `privacy.redactPhones` | visible | visible | What is hidden |
| Hide people's names | `privacy.redactNames` | visible | visible | What is hidden |
| Hide street addresses | `privacy.redactAddresses` | visible | visible | What is hidden |

### Explicit images (6 rows in the schema, 2 left)

No Advanced section. One line links to device and precision on the performance page.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Filter explicit images | `privacy.nsfwFilter` | visible | merge | Already one row with the level: the schema shows one or the other |
| Filter explicit images | `privacy.nsfwLevel` | visible | visible | What is hidden |
| Sensitivity of the search-vector check | `privacy.nsfwThreshold` | visible, only with some levels | visible | What is hidden. Only shown when the search model checks images |
| Image filter precision | `privacy.nsfwPrecision` | visible | **Advanced** | To Performance and hardware. Moved by the approved design (section 14). |
| Filter device | `privacy.nsfwDevice` | visible | **Advanced** | To Performance and hardware. Moved by the approved design (section 14). |
| Graphics card for the filter | `privacy.nsfwGpuAdapter` | visible | **Advanced** | To Performance and hardware. Moved by the approved design (section 14). |

### Security (9 rows, plus Bypass permissions and the password, recovery and protection cards)

No Advanced section by your rule. The length is solved by order and headings: Unlock, Lock again, Protection.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Hide BetterRecall windows from capture | `security.excludeOwnWindows` | visible | visible | Security. Move down, under Protection |
| Require unlock to view history | `security.requireUnlock` | visible | visible | Security. First row |
| Relock while open after | `security.foregroundRelockMin` | visible | visible | Security |
| Relock after closing or minimizing | `security.backgroundRelockMin` | visible | visible | Security |
| MCP and command line stay unlocked for (minutes) | `security.unlockTimeoutMin` | visible, greyed out by default | merge | Into "Keep scripts ... working" on IPC and MCP; see "Wrong page" |
| Lock when the PC is locked | `security.lockOnSessionLock` | visible | visible | Security |
| Memory isolation | `security.memoryIsolation` | visible | visible | Security |
| Key protection | `security.keyProtection` | visible | visible | Security |
| Unlock method | `security.unlockMethod` | visible | visible | Security. Second row, with the password card right below |
| Bypass permissions | `security.bypass` | visible | visible | Permissions of AI and programs |

### OS Integrity (1 row)

No change.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Check Windows for backdoors | `security.osIntegrity` | visible | visible | Security |

### IPC and MCP (14 rows, plus the access list)

Advanced: the technical limits of the connection. Nothing in it decides who may read.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Allow scripts (IPC) | `ipc.enabled` | visible | visible | Permission |
| Allow AI assistants (MCP) | `mcp.enabled` | visible | visible | Permission |
| Pipe name | `ipc.pipeName` | visible | **Advanced** | Only for script authors; sits in third place today |
| Allowed programs | `ipc.allowClients` | visible | visible | Who may connect |
| Allow control | `ipc.allowControl` | visible | visible | Permission |
| Allow deleting | `ipc.allowPurge` | visible | visible | Permission to delete |
| Longest pause (seconds) | `ipc.maxPauseS` | visible | **Advanced** | Limit, default one day |
| Allow previews | `ipc.allowThumbnails` | visible | visible | What is sent |
| Keep scripts, MCP and Recall Gate working while BetterRecall locks itself | `ipc.workWhileLocked` | visible | visible | Who may read while locked. Takes in "MCP and command line stay unlocked for" |
| Maximum results | `ipc.maxResults` | visible | **Advanced** | Row "Results per search" with two fields: usual and most |
| Default results | `ipc.defaultResults` | visible | merge | Into "Results per search" |
| Maximum response size (bytes) | `ipc.maxResponseBytes` | visible | **Advanced** | Technical limit |
| Searches per minute | `ipc.maxSearchPerMinute` | visible | **Advanced** | Technical limit |
| Idle timeout (seconds) | `ipc.idleTimeoutS` | visible | **Advanced** | Technical limit |
| Programs that may read your history: allowed | `ipc.readClients` | visible | visible | Who may read |
| Programs that may read your history: blocked | `ipc.readBlocked` | visible | visible | Who may read |

### MCP tools and approvals (2 rows, plus Approvals)

No Advanced section. The closed sections Tools and Approvals already keep the page short.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Full-size images | `mcp.fullImages` | visible | visible | What is sent. Move below Tools |
| Tools (27 switches in one closed section) | `mcp.tools` | closed section | visible | Permission. The header already says how many are on |

### Recall Gate (8 rows, plus Outside access)

No Advanced section: every row is a permission. The rules and their editor (`gate_page.rs`) are a page of the main window and hold no settings, except one switch per rule: "Run while BetterRecall is locked".

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Recall Gate | `gate.enabled` | visible | visible | Main switch |
| Block system changes | `gate.protectSystem` | visible | visible | Protection |
| Let other programs run rules | `gate.allowOutsideTrigger` | visible | visible | Who may start rules. Place it directly above Outside access |
| Folders rules can write to | `gate.writeFolders` | visible | visible | Permission |
| Folders rules can watch | `gate.watchFolders` | visible | visible | Permission |
| Websites rules can call | `gate.allowHosts` | visible | visible | Where data goes. See "Wrong page" |
| Let rules send screenshots | `gate.screenshotsOut` | visible | visible | What is sent |
| Ask before each screenshot is sent | `gate.screenshotsOutConfirm` | visible | visible | Consent |
| Outside access: Allowed programs | `gate.outsideClients` | visible | visible | Who may start rules |
| Outside access: Blocked programs | `gate.outsideBlocked` | visible | visible | Who may start rules |

### Integrations (6 rows, plus the token cards)

No Advanced section. After the two merges: four switches, each with its own details below it.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| HTTP to other hosts | `integrations.http` | visible | visible | What is sent |
| Webhooks | `integrations.webhooks` | visible | visible | What is sent |
| Home Assistant | `integrations.homeAssistant` | visible | visible | What is sent |
| Home Assistant URL | `integrations.homeAssistantUrl` | visible | merge | Under Home Assistant, together with its access token; only while it is on |
| Localhost API | `integrations.localApi` | visible | visible | Who may read |
| Localhost API port | `integrations.localApiPort` | visible | merge | Into the card of the localhost API, next to its token |

### Audit log (0 rows)

A list, no settings. No change.

### Screen capture (9 rows, plus 4 from Keyframes)

The page Keyframes goes into this one: alone it would be one visible row and technical ones. Advanced: picture size and format, change detection.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Consent given | `capture.consented` | visible, read-only | merge | Line in the row "Capture keyframes": "You agreed to capture on the first-run page." Stays visible |
| Capture keyframes | `capture.enabled` | visible | visible | What is captured |
| Keyframe interval (ms) | `capture.intervalMs` | visible | visible | What is captured. Also under Quality |
| Monitors | `capture.monitors` | visible | visible | What is captured |
| Keyframe width (px) | `capture.maxWidth` | visible | **Advanced** | Set by the preset. Also under Quality |
| Change threshold | `capture.dhashThreshold` | visible | **Advanced** | Set by the preset. Fine tuning |
| Minimum change (%) | `capture.dirtyMinPercent` | visible | **Advanced** | Set by the preset. Fine tuning |
| Capture on events | `capture.eventTriggers` | visible | visible | What is captured |
| Pause in full-screen apps | `capture.pauseOnFullscreen` | visible | visible | What is captured |
| Keep keyframe images | `keyframes.enabled` | visible | visible | What is kept |
| Image format | `keyframes.format` | visible | **Advanced** | AVIF is right for nearly everyone |
| Image quality | `keyframes.quality` | visible | **Advanced** | Set by the preset. Also under Quality |
| Preview cache (MB) | `keyframes.thumbCacheMb` | visible | remove | The preset sets it (64 MB in Normal). No visible effect for the user |

### Instant replay (15 rows)

Advanced: how the video is made. What is recorded and how it is stored stays visible.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Instant replay | `replay.enabled` | visible | visible | What is captured |
| Length (seconds) | `replay.seconds` | visible | visible | What is kept |
| Frame rate | `replay.fps` | visible | **Advanced** | Set by the preset. Also under Quality |
| Layout | `replay.layout` | visible | **Advanced** | Rarely changed |
| Resolution | `replay.resolution` | visible | **Advanced** | Rarely changed |
| Scale (%) | `replay.scalePercent` | visible, greyed out unless Scale by percent | merge | Percent field in the row Resolution; also under Quality |
| Encoder | `replay.encoder` | visible | **Advanced** | To Performance and hardware. Moved by the approved design (section 14). |
| Encoder graphics adapter | `replay.encoderAdapter` | visible | **Advanced** | To Performance and hardware. Moved by the approved design (section 14). |
| Bitrate per encoded video (kbps) | `replay.bitrateKbps` | visible | **Advanced** | Set by the preset |
| Include desktop audio | `replay.audio` | visible | visible | What is captured |
| Keep recording in full-screen apps | `replay.duringFullscreen` | visible | visible | What is captured |
| Encrypt saved replays | `replay.encryptExports` | visible | visible | Security |
| Folder for unencrypted replays | `replay.exportDir` | visible, always active | visible | Where files go. Show it only while encryption is off |
| Search saved replays | `replay.searchable` | visible | visible | What is searchable |
| Seconds between replay frames | `replay.sampleSeconds` | visible | **Advanced** | Set by the preset |

### Audio (5 rows, 3 left)

No Advanced section.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Transcribe system audio | `audio.system` | visible | visible | What is captured |
| Transcribe microphone | `audio.mic` | visible | visible | What is captured |
| Language | `audio.language` | visible | visible | Looked for by new users. Make it a list instead of a text field |
| Maximum segment (seconds) | `audio.maxSegmentS` | visible | remove | The speech model works in windows of 30 seconds and 30 is the default and the most; a smaller value only cuts speech up |
| Speech model | `audio.whisperModel` | visible | visible | To Models. Moved by the approved design (section 14). |

### Storage and retention (6 rows)

No Advanced section: every row decides what is kept or deleted.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Keep free on the data drive (GB) | `storage.minFreeGb` | visible | visible | Storage limit |
| Maximum size (GB) | `storage.maxGb` | visible | visible | Storage limit. First row |
| Overwrite oldest | `storage.overwrite` | visible | visible | What is deleted |
| Keep captures for (days) | `retention.days` | visible | visible | What is deleted |
| Start thinning after (days) | `retention.progressiveAfterDays` | visible | visible | What is deleted |
| Thin over (days) | `retention.progressiveOverDays` | visible | merge | One row "Thin out old captures": from day X, over Y days |

### Backup (5 rows, none in the schema)

No change, all visible: Back up now, Backup folder, Automatic backup, Password for automatic backups, Restore a backup. Folder, schedule and password are real choices, but they have no key in `settings.json`, so they are not in the count.

### Text recognition (4 rows, 2 left) and Search and index (4 rows, 2 left)

After the approved moves each page has two rows. Proposal: one page "Text recognition and search": Read text, Languages, the card for reading the history again, then Advanced with the two index rows.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Read text in screenshots | `ocr.enabled` | visible | visible | What is kept and hidden |
| Engine | `ocr.engine` | visible | visible | To Models. Moved by the approved design (section 14). |
| Languages | `ocr.languages` | visible | visible | Looked for by new users. Make it a list instead of a text field |
| Device | `ocr.device` | visible | **Advanced** | To Performance and hardware. Moved by the approved design (section 14). |
| Search model | `inference.embeddingModel` | visible | visible | To Models. Moved by the approved design (section 14). |
| Runtime and device | `inference.runtime` | visible | remove | Always automatic. Decided in the approved design |
| Vector size | `index.dim` | visible | **Advanced** | Rarely changed, has a warning |
| Label results below this score as weak matches (0 turns it off) | `index.weakMatchBelow` | visible | **Advanced** | Fine tuning |

### Performance and hardware (new page, design sections 14 and 17)

Takes in Performance mode, Processor and graphics, Power and load. The five Quality rows (interval, width, picture quality, replay frame rate, replay size) are the same settings as on Screen capture and Instant replay and are counted there. New rows without a place in the old schema: order of the hardware, `performance.limitNpu`, `limitGraphics`, `limitCpu`, `limitMemoryMb` (last closed section, "Auto-rebalancing Advanced Settings"), and `inference.amdMode` with `inference.amdPackages` in place of `inference.amdExperimental`.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Preset, plugged in (six tiles) | `performance.mode` | visible | visible | Main choice of the page |
| Preset, on battery (same tiles) | `performance.batteryMode` | visible, only with a battery | visible | Same tiles, other side of the switch; only with a battery |
| Wait while CPU load is above (%) | `governance.deferCpuPercent` | visible, page Power and load | visible | Limits. Approved design |
| Wait while GPU load is above (%) | `governance.deferGpuPercent` | visible, page Power and load | visible | Limits. Approved design |
| When another program uses the GPU for AI or a game | `governance.gpuYield` | visible, page Power and load | visible | Limits. Approved design |
| Efficiency mode | `governance.ecoQos` | visible, page Power and load | visible | Limits. Approved design |
| Pause indexing on battery | `governance.pauseOnBattery` | visible, page Power and load, only with a battery | visible | Limits. Only with a battery |
| Laptop without a graphics card | `inference.laptopMode` | visible, page Processor and graphics, only with a battery | visible | Limits. Only with a battery |
| Device | `inference.device` | visible, page Processor and graphics | **Advanced** | Approved design |
| Graphics card | `inference.gpuAdapter` | visible, page Processor and graphics | **Advanced** | Approved design |
| Precision (search model) | `inference.embeddingPrecision` | closed section, page Models | **Advanced** | Approved design, from Models |
| Quantization (text recognition) | `ocr.precision` | closed section, page Models | **Advanced** | Approved design, from Models |
| Build to run (name detector) | `inference.nerPrecision` | closed section, page Models | **Advanced** | Approved design, from Models |
| AMD NPU and GPU (Experimental) | `inference.amdExperimental` | visible, page Processor and graphics | **Advanced** | Approved design; becomes `inference.amdMode` and `amdPackages` |
| Image detail | `inference.imageTokens` | visible, page Processor and graphics | **Advanced** | Approved design; warns before a change |
| CPU threads for background AI | `inference.cpuThreads` | visible, page Processor and graphics | **Advanced** | Approved design |
| Stop the model process after idle (seconds) | `inference.idleExitS` | visible, page Processor and graphics | **Advanced** | Approved design |

### Models (design section 14)

Also receives Engine, Search model and Speech model, counted on their old pages above. No Advanced section: precision left the page.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Edition (Switch to Full / Lite) | `inference.edition` | visible | visible | Large effect: turns features on and off |
| Model (text recognition) | `ocr.model` | closed section, page Models | visible | Approved design |
| Model folder | `inference.modelDir` | visible, page Processor and graphics | visible | Approved design. Last row of the page |

### AI Features (16 rows, plus the key and connection cards)

The approved design says "unchanged". With your new wish three rows would go to Advanced; that is your decision.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| AI Features | `ai.enabled` | visible | visible | What is sent |
| AI Ask | `ai.askEnabled` | visible | visible | What is sent |
| AI Rule Assist | `ai.ruleAssist` | visible | visible | What is sent |
| Provider | `ai.provider` | visible | visible | Where data goes |
| Model | `ai.model` | visible | visible | Needed for set-up |
| Endpoint | `ai.endpoint` | visible | visible | Where data goes |
| Local server API | `ai.localApi` | visible, only with Local AI | **Advanced** | Check connection sets it by itself. Only with Local AI |
| Local model can read images | `ai.localVision` | visible, only with Local AI | visible | What is sent. Only with Local AI |
| Hide secrets in rules sent to Local AI | `ai.rulePlaceholders` | visible, only with Local AI | visible | What is sent. Only with Local AI |
| Capture details to share | `ai.share` | visible | visible | What is sent |
| Maximum captures per search | `ai.chatMaxHits` | visible | visible | How much is sent. Row "Captures and images per search" with two fields |
| Maximum images per search | `ai.chatMaxImages` | visible | merge | Into "Captures and images per search" |
| Daily request limit | `ai.dailyRequests` | visible | **Advanced** | Cost limit with a safe default (200) |
| Daily token limit | `ai.dailyTokens` | visible | **Advanced** | Cost limit with a safe default (500,000) |
| Save chat history | `ai.chatHistory` | visible | visible | What is kept |
| Full-size images | `ai.fullImages` | visible | visible | What is sent |

### Benchmark

The page goes (approved design). No settings.

### User guide, Logs and diagnostics (1 row)

The row sits inside the guide page "Logs and diagnostics" (`LogLevelRow`). No change.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Log level | `log.level` | visible | visible | What is written down |

### About (3 rows)

No change.

| Setting | Key | Now | Proposal | Reason |
|---|---|---|---|---|
| Install updates automatically | `update.auto` | visible | visible | Security |
| Developer Mode | `developer.mode` | visible | visible | Security |
| Fake inference | `inference.fake` | only in Developer Mode | visible | Shown only in Developer Mode |

## Wrong page

| Setting or page | Today | Better | Why |
|---|---|---|---|
| MCP and command line stay unlocked for | Security | IPC and MCP, under "Keep scripts ... working" | It works only for AI apps and scripts and is greyed out unless that switch is off. Two pages must be read to understand one behaviour |
| Websites rules can call | Recall Gate | Integrations, under "HTTP to other hosts" and "Webhooks" | The switch and the list only work together. If it stays, both rows need a link to each other |
| Keyframes (page) | Own page | Screen capture | Decision 1 |
| Search and index (page) | Own page | With Text recognition | Decision 1 |
| Danger zone (delete) | Page of the main window | Stays | Add it to "Related settings" of Storage and Privacy; today nothing on those pages leads to it |

## Could go, because the app decides

| Setting | Reason |
|---|---|
| Preview cache (MB) | The preset sets 16 to 512 MB. The user cannot see the effect |
| Maximum segment (seconds) | Default and maximum are both 30, the window of the speech model |
| Runtime and device | Decided in the approved design |
| Later, not now: Change threshold, Idle timeout, Maximum response size | Safe defaults, hardly ever useful. First keep them in Advanced |

## Duplicates

- Five values exist twice with different names: on their own page and under Quality on the performance page. Both write the same key. Keep both places, use one name (see texts).
- "Allowed programs" is the name of two different lists (IPC and Recall Gate), and "Programs that may read your history" is a third one on the IPC page.
- "Full-size images" exists for AI Features and for MCP. In the search the names look the same.
- "Pause when the PC is locked" (stops recording) and "Lock when the PC is locked" (locks the history) are easy to mix up.

## Two settings in one row

| Row | Contains |
|---|---|
| Thin out old captures: from day [7], over [30] days | `retention.progressiveAfterDays`, `progressiveOverDays` |
| Search history, with "Keep the last [100]" | `privacy.searchHistory`, `searchHistoryMax` |
| Results per search: usual [10], most [50] | `ipc.defaultResults`, `ipc.maxResults` |
| Captures and images per search: [8] and [3] | `ai.chatMaxHits`, `ai.chatMaxImages` |
| Resolution, with a percent field for "Scale by percent" | `replay.resolution`, `replay.scalePercent` |
| Home Assistant: switch, address, access token | `integrations.homeAssistant`, `homeAssistantUrl`, token card |
| Localhost API: switch, port, token | `integrations.localApi`, `localApiPort`, token card |
| Keep scripts ... working, with "Otherwise lock them after [15] minutes" | `ipc.workWhileLocked`, `security.unlockTimeoutMin` |
| New screens are not saved; Running on a fallback | 3 and 4 notification switches |
| Capture keyframes, with the consent line | `capture.enabled`, `capture.consented` |

## Better names and descriptions

Wrong or misleading today:

| Now | Better | Why |
|---|---|---|
| Monitors: "Monitor numbers to capture, separated by commas. Empty captures all." | A list with one check box per monitor. If the field stays: "Numbers start at 0 and can differ from the numbers in Windows. Empty captures all." | The code counts from 0 in the order of the graphics cards (`gpu_devices.rs::dedupe_outputs`). Someone who types 1 for the first monitor records another one |
| Searches per minute: "Per connection." | "All scripts together, and all AI apps together." | `reading.rs::rate_limited` uses one counter for all scripts and one for all AI apps. The user guide has the same mistake |
| Minimum change (%): "... Window switches, typing pauses and scroll stops are always captured." | "At the interval, a screen is kept when at least this much of it changed. Changed text counts five times. Screens from Capture on events do not need it." | "Always" is wrong when Capture on events is off |
| HTTP to other hosts, Webhooks: "allowed hosts list" | "the list Websites rules can call" | No setting has the name "allowed hosts list" |
| IPC limits under "Allow scripts" | Heading "Limits for scripts and AI apps" | They also apply to AI apps, not only to scripts |

Unclear:

| Now | Better |
|---|---|
| Capture keyframes | Capture the screen. "Takes pictures of the screen when something changes. Instant replay has its own switch." |
| Keep keyframe images | Keep the pictures |
| Keyframe interval (ms) / Time between captures (ms) | Time between captures (seconds), in both places, with half seconds |
| Keyframe width (px) / Largest capture width (px) | Largest picture width (px), in both places |
| Image quality / Picture quality (of 100) | Picture quality (30 to 95), in both places |
| Frame rate / Replay frame rate; Scale (%) / Replay size (%) | Replay frame rate; Replay size (%), in both places |
| Change threshold | Change of the whole layout (0 to 32). "Also keeps a screen whose layout changed this much. 0 turns this off." |
| Length (seconds) | Replay length (seconds) |
| Include desktop audio (no description) | Record sound in replays. "The sound this PC plays, muted for excluded apps." |
| Label results below this score as weak matches (0 turns it off) | Weak match limit. "Results found by meaning with a lower score are marked as weak. 0 turns this off." |
| Vector size | Search index detail. "Smaller uses less disk and searches faster, with lower accuracy." |
| Sensitivity of the search-vector check | Limit for explicit images (0.8). "A lower value blocks more pictures, also harmless ones." |
| Pause when the PC is locked | Pause capture while Windows is locked |
| Lock when the PC is locked | Lock the history when Windows is locked |
| Panic purge (minutes) | Delete on second Panic press (minutes) |
| Allowed programs (IPC) | Programs that may connect |
| Allowed programs (Outside access) | Programs that may start rules |
| Allow deleting: "Needs Allow control." | "Scripts may delete captures. Needs Allow control." |
| Allow previews | Allow scripts to get screenshots. "Up to 1280 pixels wide." |
| Pipe name | Connection name (pipe) |
| Longest pause (seconds) | Longest pause by a script (hours) |
| Full-size images (AI / MCP) | Larger images for the AI provider / Larger images for AI apps |
| Languages: "auto" or codes; Language (Audio): "auto" or a code | A list of languages with "Same as Windows" / "Automatic" |

## Order on the pages

- **Screen capture:** Capture the screen, Keep the pictures, Time between captures, Capture on events, Monitors, Pause in full-screen apps, Advanced. Today the read-only consent row is first and technical rows stand between the simple ones.
- **Instant replay:** switch, length, sound, full-screen apps, Search saved replays, Encrypt saved replays, folder, Advanced. Today frame rate to bitrate stand before sound and encryption.
- **Security:** *Unlock:* Require unlock, Unlock method, password card, Recovery. *Lock again:* the two times, Lock with Windows. *Protection:* Key protection, Memory isolation, Hide windows. Then Bypass permissions and "What protects your moments". Today the unlock method is the last row and "Require unlock" the second.
- **IPC and MCP:** Allow scripts, Programs that may connect, Allow control, Allow deleting, Allow screenshots; Allow AI assistants; Keep working while locked; the access list; Advanced. Today the MCP switch stands between the script rows.
- **Storage:** Maximum size, Keep free, Overwrite oldest, Keep captures for, Thin out.
- **Privacy:** the three lists, private windows, apps that hide, Windows locked, website, search history, Panic.
- **AI Features:** provider, API key, model and endpoint together (the key card is at the bottom today), then what may be sent, then history, Advanced.
- **Integrations:** each token card directly below its switch.
- **Notifications:** headings by subject; today updates, privacy and capture are mixed.

## Technical part

**What exists**

The other agent has already built the pattern for the performance page. It is not committed yet, so names can still change.

| Need | Existing helper | Missing |
|---|---|---|
| Closed section | `views/settings/hardware.rs::render_hardware_items` ("perf-advanced"): `FluentSettingsCard` (`fluent/controls.rs`) with a chevron and `motion.rs::Reveal` | Tied to one page. Take it out as `render_advanced(group, rows)` and call it from `pages.rs::render_settings_group` |
| Which rows | `settings_schema.rs::ADVANCED_ROWS` (one list) | A list per page: `advanced_rows(group)` |
| Changed value seen from outside | `settings_schema.rs::is_own_choice`; the card says "2 settings are set by you" and each row has a Reset button (`cards.rs::render_setting_card`, `hardware.rs::reset_to_default`) | `raw_value` does not handle decimal numbers and lists, so a changed Weak match limit would not be counted. Rows of a preset count only if they are in `performance.custom`, which is right |
| Unsaved change inside | `settings_schema.rs::SettingsEditor::changed_keys`; the footer counts it | Say it on the closed card too: "1 change not saved" |
| Search and links open it | All go through `settings.rs::set_route`, which calls `HardwarePage::open_for(key)`; scrolling waits for the opening movement (`pages.rs::scroll_to_setting`, `settled`); the row gets a frame (`highlight`) | `open_for` for every page. The search path should read "Instant replay > Advanced" (`settings_schema.rs::search_path`) |
| Wrong value inside on Save | `saving.rs`: "Fix the highlighted settings." | Nothing opens the section. Open it when `editor.errors` has one of its keys, and scroll there |

**To build**

1. General Advanced section with one open state per page; closed again on each visit, not remembered. The unused key `ui.settingsCollapsed` could keep the state, but closed is easier to understand. `hardware.rs` then uses the same function.
2. `raw_value` for decimals and lists; the general `reset_to_default`. Today it saves at once, while other rows on these pages wait for Save. On schema pages it should wait for Save as well.
3. Rows with two fields: one extra function in `cards.rs`. Search must find both keys and lead to the one row (`settings_schema.rs::shown_row` does this today for the image filter).
4. Combined notification switches, with "Partly on".
5. Headings inside schema pages (`body_strong`, as "Related settings" has).
6. Joined pages: old names keep working through `renamed_group` and the `OLD_...` lists in `parse_page_route`, as for the old performance pages. Update `SUB_CATEGORIES`, `PAGE_SEARCH`, `PAGE_KEYS`; removed rows go into `HIDDEN_KEYS`, else the test `every_settings_key_is_placed_or_hidden` fails.
7. Check boxes for monitors and lists for languages: separate step, the largest part per row.
8. About 40 new or changed texts in English and 9 languages; guide pages capture, replays, audio, storage, privacy, security, programs, text-recognition, search-index, notifications, ai-features, integrations and their `ai/` copies; `docs/system/settings.md`, `user-interface.md`; release notes; search vectors `meaning.vec` rebuilt.

**Rough size:** steps 1 and 2 about 200 lines, 3 to 5 about 300, 6 about 100, 7 about 250, mostly in `views/settings/` and `settings_schema.rs`. No setting key changes and no agent change is needed, except the one-time return to the default for the two removed rows (`settings_store.rs`).

**Order:** wait until the performance page is committed, then 1 and 2, then page by page. Steps 1 and 2 with the row lists already give most of the effect.

**Hidden keys, not part of the count:** 14 internal keys in `HIDDEN_KEYS`, for example closed notices. `notifications.muted` stands behind the 19 notification switches, `performance.custom` behind "Set by you".
