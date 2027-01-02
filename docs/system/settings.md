# Settings

This page lists all setting keys of BetterRecall with their default and their purpose.

## What it does

The settings are in `settings.json` in the data folder. Most users change them on the Settings pages. The file can also be edited while BetterRecall does not run. An unknown or wrong value falls back to its default. If the file cannot be read, BetterRecall uses the defaults, deletes no old captures and shows a banner.

## How it works

- Changes in the app work at once. Settings of the models restart the worker.
- The preset under [Performance and Quality Limit](agent-and-worker.md) (before 0.8.0: performance mode) sets 16 keys. They are marked with **M**. The four limits `performance.limit...` belong to it too: 0 takes the value of the preset. A key in `performance.custom` keeps the value of the user.
- Since 0.8.0 the device keys (`inference.device`, `inference.runtime`, `inference.gpuAdapter`, `ocr.engine`, `ocr.device`, `privacy.nsfwDevice`, `privacy.nsfwGpuAdapter`) are set to automatic once, at the first start after the update. `performance.hardwareMoved` marks that this is done, so a later choice stays.
- Since 0.8.0 some rows of the window set more than one key. "New screens are not saved" sets `notifications.show.capturePaused`, `captureStalled` and `ocrDropped`. "Running on a fallback" sets the four `notifications.show.fallback...` keys. If the keys differ, the switch says that it is partly on. Keys that belong together, such as `retention.progressiveAfterDays` and `retention.progressiveOverDays`, share one row.
- The window shows `capture.intervalMs` in seconds and `ipc.maxPauseS` in hours. The file keeps milliseconds and seconds. `capture.monitors` is a check box for each monitor. The boxes show what the agent captures at the moment.
- `capture.consented`, `keyframes.thumbCacheMb` and `audio.maxSegmentS` are not in the window. The last two went back to their defaults once, at the first start of 0.8.0.
- On a PC without a battery, the window does not show `performance.batteryMode`, `governance.pauseOnBattery` and `inference.laptopMode`. The saved values stay.
- Keys marked with **P** are protected. A change that lowers privacy needs Windows Hello or the password. If another program does it in the file, BetterRecall takes the change back. See [privacy and exclusions](privacy-and-exclusions.md).
- The edition can switch functions off without changing the stored value. Lite has no replays, for example.
- While the history is locked, most privacy and security settings cannot be changed.

### Capture

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `capture.consented` | off | The user agreed to capture. Without it nothing is recorded | P | [Capture](capture.md) |
| `capture.enabled` | on | Save screens |  | [Capture](capture.md) |
| `capture.intervalMs` | 2,000 | Time between two looks at the screen, 500 to 60,000 ms | M | [Capture](capture.md) |
| `capture.monitors` | empty | Screens to capture, empty means all |  | [Capture](capture.md) |
| `capture.maxWidth` | 1,280 | Width of saved images, 640 to 3,840 pixels | M | [Capture](capture.md) |
| `capture.dhashThreshold` | 6 | How different an image must be, 0 to 32, 0 turns the test off | M | [Capture](capture.md) |
| `capture.dirtyMinPercent` | 15 | Smallest change in percent for an image by timer, 0 to 100 | M | [Capture](capture.md) |
| `capture.eventTriggers` | on | Also capture after a change of window or typing |  | [Capture](capture.md) |
| `capture.pauseOnFullscreen` | on | Pause images and indexing in full-screen games and presentations |  | [Capture](capture.md) |
| `capture.ignoreWallpaper` | on | New in 0.8.0. Movement on the desktop alone does not save a new picture |  | [Capture](capture.md) |

### Images

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `keyframes.enabled` | on | Keep the images, not only the text |  | [Capture](capture.md) |
| `keyframes.format` | `avif` | `avif`, `webp`, `jxl` or `jpeg`, for new images |  | [Capture](capture.md) |
| `keyframes.quality` | 75 | Image quality, 30 to 95 | M | [Capture](capture.md) |
| `keyframes.thumbCacheMb` | 64 | Memory for small pictures, 8 to 1,024 MB | M | [Capture](capture.md) |

### Replays

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `replay.enabled` | on | Keep the last seconds in memory |  | [Replays and audio](replays-and-audio.md) |
| `replay.seconds` | 120 | Length of a replay, 15 to 600 seconds |  | [Replays and audio](replays-and-audio.md) |
| `replay.fps` | 30 | Pictures per second: 10, 15, 24, 25, 30, 48, 50, 60, 72, 75, 90, 100, 120, 144, 165 or 240, not above the screen's own rate | M | [Replays and audio](replays-and-audio.md) |
| `replay.bitrateKbps` | 6,000 | Data rate per video, 500 to 50,000 kbit/s | M | [Replays and audio](replays-and-audio.md) |
| `replay.audio` | on | Sound in the replay |  | [Replays and audio](replays-and-audio.md) |
| `replay.encoder` | `auto` | `auto`, `av1`, `hevc` or `h264` |  | [Replays and audio](replays-and-audio.md) |
| `replay.encoderAdapter` | `auto` | Graphics card for encoding: `auto` or a part of its name |  | [Replays and audio](replays-and-audio.md) |
| `replay.layout` | `composited` | All screens in one video (`composited`) or one video each (`perMonitor`) |  | [Replays and audio](replays-and-audio.md) |
| `replay.resolution` | `native` | `native`, `2160p` down to `540p`, or `scale` |  | [Replays and audio](replays-and-audio.md) |
| `replay.scalePercent` | 100 | Size with `scale`, 25 to 100 percent | M | [Replays and audio](replays-and-audio.md) |
| `replay.duringFullscreen` | on | Keep the replay running in full screen |  | [Replays and audio](replays-and-audio.md) |
| `replay.encryptExports` | on | Encrypt saved replays | P | [Replays and audio](replays-and-audio.md) |
| `replay.exportDir` | empty | Folder for saved replays that are not encrypted |  | [Replays and audio](replays-and-audio.md) |
| `replay.notify` | on | Notification after a save |  | [Replays and audio](replays-and-audio.md) |
| `replay.searchable` | on | Find text in saved replays |  | [Replays and audio](replays-and-audio.md) |
| `replay.sampleSeconds` | 5 | Time between two text checks of the replay, 2 to 60 seconds | M | [Replays and audio](replays-and-audio.md) |

### Search index

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `index.dim` | 768 | Length of the search vectors: 768, 512 or 256 |  | [Search and timeline](search-and-timeline.md) |
| `index.weakMatchBelow` | 0.65 | Hits below this similarity are marked as weak, 0 turns it off |  | [Search and timeline](search-and-timeline.md) |

### Retention

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `retention.days` | 30 | Delete captures after this many days, 1 to 3,650 |  | [Storage and encryption](storage-and-encryption.md) |
| `retention.progressiveAfterDays` | 7 | Start thinning after this many days, 0 turns it off |  | [Storage and encryption](storage-and-encryption.md) |
| `retention.progressiveOverDays` | 30 | Thin over this many days until only window switches are left |  | [Storage and encryption](storage-and-encryption.md) |

### Storage

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `storage.minFreeGb` | 25 | Free space to keep, 0 turns the check off |  | [Storage and encryption](storage-and-encryption.md) |
| `storage.maxGb` | 20 | Largest size of the history, 1 to 20,000 GB |  | [Storage and encryption](storage-and-encryption.md) |
| `storage.overwrite` | off | At a limit delete the oldest captures instead of pausing |  | [Storage and encryption](storage-and-encryption.md) |

### Sound and speech

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `audio.system` | off | Transcribe the sound of the PC | P | [Replays and audio](replays-and-audio.md) |
| `audio.mic` | off | Transcribe the microphone | P | [Replays and audio](replays-and-audio.md) |
| `audio.language` | `auto` | Language of the speech, `auto` or a code |  | [Replays and audio](replays-and-audio.md) |
| `audio.maxSegmentS` | 30 | Longest piece of speech for the model, 5 to 30 seconds |  | [Replays and audio](replays-and-audio.md) |
| `audio.whisperModel` | `auto` | `auto`, `large-v3-turbo`, `small` or `base` |  | [Text recognition and models](text-recognition-and-models.md) |

### Privacy

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `privacy.denyProcesses` | 9 password managers, 4 remote desktop programs, 3 Windows sign-in programs | Programs that are never recorded | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.denyPathPrefixes` | empty | Folders whose programs are never recorded | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.denyTitlePatterns` | `InPrivate`, `Incognito`, `Private Browsing`, `Private browsing` | Windows with these words in the title are never recorded | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.honorDisplayAffinity` | on | Respect windows that forbid screenshots | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.pauseOnLock` | on | Pause while Windows is locked | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.browserBadgeDetection` | on | Find private browser windows by their badge | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.nsfwFilter` | on | Do not save explicit images | P | [Text recognition and models](text-recognition-and-models.md) |
| `privacy.nsfwLevel` | `balanced` (0.7.1: `strongest`) | `fast`, `balanced` or `strongest`. In the app: Fast, Normal, Strict. Fast and Strict show the note "Could filter out harmless pages." | P | [Text recognition and models](text-recognition-and-models.md) |
| `privacy.nsfwThreshold` | 0.8 | Score at which the search model blocks an image | P | [Text recognition and models](text-recognition-and-models.md) |
| `privacy.nsfwText` | on | Cover windows with explicit text. Only while `privacy.nsfwFilter` is on | P | [Text recognition and models](text-recognition-and-models.md) |
| `privacy.nsfwPrecision` | `auto` | `auto`, `fp32`, `fp16` or `int8`. On an NPU the filter always uses `fp16` | P | [Text recognition and models](text-recognition-and-models.md) |
| `privacy.nsfwDevice` | `auto` | `auto`, `npu`, `igpu`, `gpu` or `cpu` |  | [Text recognition and models](text-recognition-and-models.md) |
| `privacy.nsfwGpuAdapter` | `auto` | Graphics card for the filter |  | [Text recognition and models](text-recognition-and-models.md) |
| `privacy.panicPurgeMinutes` | 0 | Minutes that the second panic press deletes, 0 to 1,440 | P | [Lock and keys](lock-and-keys.md) |
| `privacy.recordSite` | on | Save the site name of browser windows | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.searchHistory` | on | Save what was searched. Off deletes it | P | [Search and timeline](search-and-timeline.md) |
| `privacy.searchHistoryMax` | 100 | Entries in the search history, 10 to 1,000 |  | [Search and timeline](search-and-timeline.md) |
| `privacy.redactPasswords` | on | Hide password boxes and labelled passwords | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.redactCards` | on | Hide card numbers | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.redactIds` | on | Hide IBAN, identity numbers and tokens | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.redactBirthDates` | on | Hide birth dates | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.redactEmails` | off | Hide mail addresses | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.redactPhones` | off | Hide phone numbers | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.redactNames` | off | Hide names of people, needs the name model | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.redactAddresses` | off | Hide street addresses, needs the name model | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `privacy.requireTextRecognition` | on | New in 0.8.0. Save screens only when their text can be checked | P | [Privacy and exclusions](privacy-and-exclusions.md) |

### Models and devices

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `inference.device` | `auto` | Device of the search model: `auto`, `npu`, `gpu` or `cpu` |  | [Text recognition and models](text-recognition-and-models.md) |
| `inference.runtime` | `auto` | `auto`, `openvino`, `ort` or `directml`. Not shown in the window since 0.8.0 |  | [Text recognition and models](text-recognition-and-models.md) |
| `inference.gpuAdapter` | `auto` | Graphics card for models |  | [Text recognition and models](text-recognition-and-models.md) |
| `inference.modelDir` | empty | Another folder for the models |  | [Text recognition and models](text-recognition-and-models.md) |
| `inference.imageTokens` | 0 | Image detail of the search model: 0 (automatic, 140 since 0.8.0), 70, 140 or 280 |  | [Text recognition and models](text-recognition-and-models.md) |
| `inference.idleExitS` | 120 | Seconds without work until the worker ends, 10 to 3,600 | M | [Agent and worker](agent-and-worker.md) |
| `inference.fake` | off | Test results instead of real ones, only with Developer Mode |  | [Build and tests](build-and-tests.md) |
| `inference.edition` | `full` | `full` or `lite` | P | [Agent and worker](agent-and-worker.md) |
| `inference.laptopMode` | `npuElseCpu` | Text recognition on battery: `npuElseCpu`, `igpuOnAcOnly` or `npuElseWindowsOcr` |  | [Text recognition and models](text-recognition-and-models.md) |
| `inference.cpuThreads` | 0 | Processor threads for models, 0 is automatic | M | [Agent and worker](agent-and-worker.md) |
| `inference.embeddingPrecision` | `auto` | `auto`, `fp16` or `int8` |  | [Text recognition and models](text-recognition-and-models.md) |
| `inference.embeddingModel` | `auto` | `auto`, `betterrecall`, `siglip2` or `text` |  | [Text recognition and models](text-recognition-and-models.md) |
| `inference.nerPrecision` | `auto` | Name model: `auto`, `full` or `int8` |  | [Text recognition and models](text-recognition-and-models.md) |
| `inference.residencyEnabled` | off | Unload models that were not used for long |  | [Agent and worker](agent-and-worker.md) |
| `inference.amdMode` | auto | AMD graphics: `auto`, `on` or `off` |  | [Agent and worker](agent-and-worker.md) |
| `inference.amdPackages` | off | Allow the AMD packages of Windows ML and their download, together with `inference.amdMode` = `on` |  | [Agent and worker](agent-and-worker.md) |
| `inference.amdExperimental` | off | Before 0.8.0: try AMD devices. Now read only once, see `inference.amdMode` |  | [Text recognition and models](text-recognition-and-models.md) |

### Background work

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `governance.ecoQos` | on | Run background work in the efficiency mode of Windows | M | [Agent and worker](agent-and-worker.md) |
| `governance.deferCpuPercent` | 70 | Indexing waits above this processor load, 10 to 100 | M | [Agent and worker](agent-and-worker.md) |
| `governance.deferGpuPercent` | 60 | Indexing waits above this graphics load, 10 to 100 | M | [Agent and worker](agent-and-worker.md) |
| `governance.pauseOnBattery` | on | Pause images and indexing on battery |  | [Agent and worker](agent-and-worker.md) |
| `governance.gpuYield` | `cpu` | When another AI program uses the graphics card: `cpu` moves the models, `pause` also pauses indexing, `off` |  | [Agent and worker](agent-and-worker.md) |

### Security

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `security.excludeOwnWindows` | on | BetterRecall windows cannot be captured | P | [Privacy and exclusions](privacy-and-exclusions.md) |
| `security.requireUnlock` | on | Reading the history needs an unlock | P | [Lock and keys](lock-and-keys.md) |
| `security.unlockTimeoutMin` | 15 | Unlock time for scripts and AI clients, 1 to 1,440 minutes | P | [Lock and keys](lock-and-keys.md) |
| `security.foregroundRelockMin` | 30 | Lock the window after minutes without input: 15, 30 or 60 | P | [Lock and keys](lock-and-keys.md) |
| `security.backgroundRelockMin` | 0 | Lock after the window was closed or minimised: 0, 5, 10, 15, 30 or 60 minutes | P | [Lock and keys](lock-and-keys.md) |
| `security.memoryIsolation` | on | Protect the memory of the agent | P | [Lock and keys](lock-and-keys.md) |
| `security.lockOnSessionLock` | on | Lock together with Windows | P | [Lock and keys](lock-and-keys.md) |
| `security.keyProtection` | `auto` | `auto`, `tpm`, `passphrase` or `dpapi` | P | [Lock and keys](lock-and-keys.md) |
| `security.unlockMethod` | `hello` | `hello` or `password` | P | [Lock and keys](lock-and-keys.md) |
| `security.osIntegrity` | off | Run the OS Integrity checks | P | [Integrity and signing](integrity-and-signing.md) |
| `security.bypass` | empty | New in 0.8.0. Active bypass permissions with their times. Not changeable with `settings set` | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |

### Shortcuts

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `hotkeys.search` | `Win+Shift+J` | Open or hide the search window |  | [User interface](user-interface.md) |
| `hotkeys.pause` | `Ctrl+Alt+P` | Pause or resume |  | [User interface](user-interface.md) |
| `hotkeys.replay` | `Ctrl+Alt+R` | Save a replay |  | [User interface](user-interface.md) |
| `hotkeys.panic` | `Ctrl+Alt+Shift+X` | Panic |  | [Lock and keys](lock-and-keys.md) |
| `hotkeys.timeline` | empty | Open the timeline |  | [User interface](user-interface.md) |
| `hotkeys.home` | empty | Open Home |  | [User interface](user-interface.md) |
| `hotkeys.lock` | empty | Lock |  | [Lock and keys](lock-and-keys.md) |

### Scripts (IPC)

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `ipc.enabled` | off | Allow scripts: the public pipe | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.pipeName` | `BetterRecall` | Name of the public pipe |  | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.allowControl` | off | Scripts may pause, resume, save replays and use the `gpu` command | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.allowPurge` | off | Scripts may delete captures, needs `ipc.allowControl` too | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.allowThumbnails` | off | Scripts may read small pictures | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.allowClients` | empty | Programs that may connect, empty means any | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.readClients` | empty | New in 0.8.0. Programs that may always read | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.readBlocked` | empty | New in 0.8.0. Blocked programs | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.workWhileLocked` | on | Scripts, AI clients and rules go on after a lock by timer. A lock by the user stops them always | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.maxResults` | 50 | Most hits per search, 1 to 200 |  | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.defaultResults` | 10 | Hits when the program names no number |  | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.maxResponseBytes` | 262,144 | Largest answer, 4,096 to 1,048,576 bytes |  | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.maxSearchPerMinute` | 60 | Searches per minute, 1 to 600 |  | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.maxPauseS` | 86,400 | Longest pause by a script, 60 to 604,800 seconds |  | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `ipc.idleTimeoutS` | 300 | Close a connection without requests after 10 to 3,600 seconds |  | [MCP, scripts and the command line](mcp-ipc-cli.md) |

### MCP

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `mcp.enabled` | off | Allow AI clients | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `mcp.fullImages` | off | Larger images for AI clients, up to 2,048 pixels instead of 768 | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `mcp.tools` | empty | Switch per tool. Missing entries use the default of the tool | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |

### Log

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `log.level` | `error` | `debug`, `info`, `warn` or `error` | P | [Diagnostics and logs](diagnostics-and-logs.md) |

### User interface

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `ui.theme` | `system` | `system`, `light`, `dark`, `high-contrast` or a Catppuccin theme |  | [User interface](user-interface.md) |
| `ui.catppuccinAccent` | `mauve` | Accent colour of the Catppuccin themes |  | [User interface](user-interface.md) |
| `ui.language` | `auto` | `auto` or one of 10 languages |  | [User interface](user-interface.md) |
| `ui.searchAlwaysOnTop` | on | Search window above other windows |  | [User interface](user-interface.md) |
| `ui.homeLatest` | off | Newest captures on Home while the history is unlocked |  | [User interface](user-interface.md) |
| `ui.startMinimized` | on | Do not open Home when the agent starts |  | [User interface](user-interface.md) |
| `ui.motion` | `system` | Animations: `system`, `full` or `reduced` |  | [User interface](user-interface.md) |
| `ui.hardwareNotice` | empty | Internal: `new` until the user was told that device choices are automatic, then `told` |  | [User interface](user-interface.md) |
| `ui.onboarded` | empty | Internal: version whose first start was finished |  | [User interface](user-interface.md) |
| `ui.donateShown` | empty | Internal: version that last showed the request for support |  | [User interface](user-interface.md) |
| `ui.whatsNewSeen` | empty | Internal, new in 0.7.0: version whose changes were shown |  | [User interface](user-interface.md) |
| `ui.donateHidden` | off | Do not show the request for support again |  | [User interface](user-interface.md) |
| `ui.settingsCollapsed` | empty | Internal: folded sections |  | [User interface](user-interface.md) |
| `ui.noticesHidden` | empty | Internal: notices closed for good |  | [Notifications and alerts](notifications-and-alerts.md) |
| `ui.noticesSnoozed` | empty | Internal: banners hidden for 30 days |  | [Notifications and alerts](notifications-and-alerts.md) |
| `ui.bypassNotice` | off | Internal, new in 0.8.0: notice that an old bypass switch was removed |  | [MCP, scripts and the command line](mcp-ipc-cli.md) |

### Text recognition

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `ocr.enabled` | on | Read the text on the screen | P | [Text recognition and models](text-recognition-and-models.md) |
| `ocr.engine` | `onnx` | `onnx` (BetterRecall OCR) or `windows` |  | [Text recognition and models](text-recognition-and-models.md) |
| `ocr.languages` | `auto` | `auto` or a list of language codes |  | [Text recognition and models](text-recognition-and-models.md) |
| `ocr.device` | `auto` | `auto`, `npu`, `igpu`, `gpu` or `cpu` |  | [Text recognition and models](text-recognition-and-models.md) |
| `ocr.model` | `auto` | `auto`, `medium` or `lite`. `auto` is Lite only with the preset Throttled |  | [Text recognition and models](text-recognition-and-models.md) |
| `ocr.precision` | `auto` | `auto`, `fp32`, `fp16` or `int8` | M | [Text recognition and models](text-recognition-and-models.md) |

### AI Features

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `ai.enabled` | off | AI Features | P | [AI Features](ai-features.md) |
| `ai.provider` | `gemini` | `gemini`, `openai-compatible`, `claude` or `local` | P | [AI Features](ai-features.md) |
| `ai.endpoint` | empty | Another address of the provider | P | [AI Features](ai-features.md) |
| `ai.model` | empty | Name of the model, empty means the default of the provider |  | [AI Features](ai-features.md) |
| `ai.share` | `textImages` | What may be sent: `metadata`, `text` or `textImages` | P | [AI Features](ai-features.md) |
| `ai.chatMaxHits` | 8 | Captures per answer, 1 to 20 |  | [AI Features](ai-features.md) |
| `ai.chatMaxImages` | 3 | Images per answer, 0 to 8 |  | [AI Features](ai-features.md) |
| `ai.dailyRequests` | 200 | Requests per day, 0 means no limit |  | [AI Features](ai-features.md) |
| `ai.dailyTokens` | 500,000 | Tokens per day, 0 means no limit |  | [AI Features](ai-features.md) |
| `ai.chatHistory` | on | Save chats encrypted. Off deletes them |  | [AI Features](ai-features.md) |
| `ai.fullImages` | off | Send larger images | P | [AI Features](ai-features.md) |
| `ai.askEnabled` | on | AI Ask |  | [AI Features](ai-features.md) |
| `ai.ruleAssist` | on | AI Rule Assist |  | [AI Features](ai-features.md) |
| `ai.localVision` | off | The local model can read images | P | [AI Features](ai-features.md) |
| `ai.rulePlaceholders` | on | Replace secrets in rules. Only a local model may turn it off | P | [AI Features](ai-features.md) |
| `ai.localApi` | `openai` | `openai` or `ollama` |  | [AI Features](ai-features.md) |
| `ai.localCloudModel` | empty | Internal, new in 0.8.0: local model that runs elsewhere | P | [AI Features](ai-features.md) |
| `ai.localCheckedModel` | empty | Internal, new in 0.8.0: result of the check where the model runs | P | [AI Features](ai-features.md) |

### Updates

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `update.auto` | on | Check for updates and install them | P | [Installer and updates](installer-and-updates.md) |

### Developer Mode

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `developer.mode` | off | Developer Mode, needs an administrator prompt | P | [Build and tests](build-and-tests.md) |

### Performance

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `performance.mode` | `normal` | Preset on mains power |  | [Agent and worker](agent-and-worker.md) |
| `performance.batteryMode` | `low` | Preset on battery |  | [Agent and worker](agent-and-worker.md) |
| `performance.custom` | empty | Keys that keep the user's value in every preset; choosing a preset empties it |  | [Agent and worker](agent-and-worker.md) |
| `performance.limitNpu` | 0 | Highest use of the NPU by BetterRecall in percent, 10 to 100; 0 takes the preset | M | [Agent and worker](agent-and-worker.md) |
| `performance.limitGraphics` | 0 | The same for each graphics device | M | [Agent and worker](agent-and-worker.md) |
| `performance.limitCpu` | 0 | The same for the processor | M | [Agent and worker](agent-and-worker.md) |
| `performance.limitMemoryMb` | 0 | Memory for the models in MB, at least 600; 0 takes the preset | M | [Agent and worker](agent-and-worker.md) |
| `performance.deviceOrder` | empty | The user's own order of the devices; empty is NPU, Intel graphics, graphics cards, processor |  | [Agent and worker](agent-and-worker.md) |
| `performance.devicesOff` | empty | Devices the user switched off. The processor cannot be switched off |  | [Agent and worker](agent-and-worker.md) |
| `performance.hardwareMoved` | off | Internal: the old device choices were set to automatic |  | [Agent and worker](agent-and-worker.md) |

### Recall Gate

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `gate.enabled` | off | Recall Gate | P | [Recall Gate](recall-gate.md) |
| `gate.allowOutsideTrigger` | off | Other programs may start rules | P | [Recall Gate](recall-gate.md) |
| `gate.writeFolders` | `%USERPROFILE%\Documents\BetterRecall Gate` | Folders that rules may write to | P | [Recall Gate](recall-gate.md) |
| `gate.allowHosts` | empty | Hosts outside this PC that rules may reach | P | [Recall Gate](recall-gate.md) |
| `gate.protectSystem` | on | Scan and limit scripts and programs of rules | P | [Recall Gate](recall-gate.md) |
| `gate.outsideClients` | empty | Programs that may start rules without a question | P | [Recall Gate](recall-gate.md) |
| `gate.outsideBlocked` | empty | Programs that may never start rules |  | [Recall Gate](recall-gate.md) |
| `gate.watchFolders` | empty | More folders that rules may watch, at most 20 | P | [Recall Gate](recall-gate.md) |
| `gate.screenshotsOut` | off | Rules may send screenshots | P | [Recall Gate](recall-gate.md) |
| `gate.screenshotsOutConfirm` | on | Ask before each screenshot of a rule | P | [Recall Gate](recall-gate.md) |

### Integrations

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `integrations.http` | off | Rules may send HTTP requests to other PCs | P | [Recall Gate](recall-gate.md) |
| `integrations.webhooks` | off | Webhook step | P | [Recall Gate](recall-gate.md) |
| `integrations.homeAssistant` | off | Home Assistant | P | [Recall Gate](recall-gate.md) |
| `integrations.homeAssistantUrl` | empty | Address of Home Assistant | P | [Recall Gate](recall-gate.md) |
| `integrations.localApi` | off | HTTP server on 127.0.0.1 | P | [MCP, scripts and the command line](mcp-ipc-cli.md) |
| `integrations.localApiPort` | 0 | Its port, 0 picks one, else 1,024 to 65,535 |  | [MCP, scripts and the command line](mcp-ipc-cli.md) |

### Notifications

| Key | Default | What it does | Marks | Page |
|---|---|---|---|---|
| `notifications.muted` | empty | Notifications that are turned off | P | [Notifications and alerts](notifications-and-alerts.md) |
| `notifications.quietFullscreen` | on | Hold notifications in full screen and presentations |  | [Notifications and alerts](notifications-and-alerts.md) |

Removed keys: `ipc.requireUnlocked` (0.6.0, now `ipc.workWhileLocked`), `privacy.nsfwGrid`, `privacy.nsfwDetector`, `privacy.nsfwDetectorThreshold` and `keyframes.maxGb` in earlier versions, and `ai.bypassPermissions` and `mcp.bypassPermissions` (0.8.0, now `security.bypass`).

## Features

| Feature | Code entry point | Notes |
|---|---|---|
| Validated settings store | `rust/crates/br-core/src/settings_store.rs`, `SettingsStore::load` | `settings.json` with 24 sections. A wrong value falls back to its default, an unreadable file is kept. Since 0.8.0 a read waits for a save that is half done. |
| WorkWhileLocked migration | `rust/crates/br-core/src/settings_store.rs`, `SettingsStore::migrate_ipc_work_while_locked_060` | Replaces the old key `ipc.requireUnlocked` (0.6.0). |
| Gate.enabled migration | `rust/crates/br-core/src/settings_store.rs`, `SettingsStore::migrate_gate_enabled_070` | Turns Recall Gate on after an upgrade if rules exist (0.7.0). |
| Old bypass switches migration | `rust/crates/br-core/src/settings_store.rs`, `SettingsStore::migrate_bypass_080` | New in 0.8.0. The two old bypass switches are removed and count as off. |

## Known limits

- Limits that depend on each other are checked together. A change that would be invalid is refused as a whole.
- A file that was edited while the agent runs is read at the next start.
