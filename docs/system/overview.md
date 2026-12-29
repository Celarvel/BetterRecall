# System overview

This page explains which programs BetterRecall consists of, how they work together and where their code is.

BetterRecall takes pictures of the screen, reads the text on them and lets the user search the past. Everything stays on the PC unless the user turns on a function that sends data. It runs on Windows only and is written in Rust.

The pages in this folder describe version 0.8.0, which is in development and not released. The released version is 0.7.1-beta. A page says so when something is new in 0.7.0, 0.7.1 or 0.8.0. File paths are paths on the branch `v080`.

## The programs

| Program | Crate | When it runs | What it does |
|---|---|---|---|
| `BetterRecall.Agent.exe` | `br-agent`, with `br-core` inside | All the time, once per data folder | Captures, redacts, stores, searches, runs rules and updates. The only program that has the data key and opens the database |
| `worker\BetterRecall.Worker.exe` | `br-worker` | When a model is needed. Ends after `inference.idleExitS` seconds without work | Runs the AI models: text recognition, search vectors, explicit-image filter, names, speech |
| `ui\BetterRecall.UI.exe` | `br-ui` | While the agent runs | Search window, main window, settings, approval windows |
| `betterrecall.exe` | `br-cli`, `br-mcp-clients` | One call | Command line |
| `betterrecall-mcp.exe` | `br-mcp` | While an AI client is connected | MCP server for AI clients. A copy in the data folder is the relay that AI clients start |
| `BetterRecall-Setup.exe` | `br-installer`, `br-fetch` | Install, change, uninstall, update | Setup without administrator rights |

`br-sign` is a tool for making releases. It is not part of the installed program.

```mermaid
flowchart LR
  UI["Window program"] -->|"UI pipe"| AG["Agent"]
  CLI["Command line, scripts"] -->|"public pipe"| AG
  HTTP["Local programs"] -->|"HTTP on 127.0.0.1"| AG
  AIC["AI client"] -->|"MCP"| RL["Relay"]
  RL --> MCP["MCP server"]
  MCP -->|"MCP pipe"| AG
  AG -->|"worker pipe"| WK["Worker with the AI models"]
  AG --> DB[("Encrypted data folder")]
  WK --> M[("Models")]
  AG -.->|"only if turned on"| CL["Cloud AI, webhooks, Home Assistant"]
  AG -->|"update check"| GH["GitHub Releases"]
  AG -->|"model download"| HF["Hugging Face"]
  SE["Setup"] --> AG
```

## The way of a capture

1. The agent copies the screen after a timer, a change of window or typing. It skips the copy when an excluded window is visible or nothing changed. See [capture](capture.md).
2. The worker reads the text. The agent covers private values in the image and removes them from the text. See [privacy and exclusions](privacy-and-exclusions.md).
3. The agent encodes the image and stores image and text encrypted. See [storage and encryption](storage-and-encryption.md).
4. The scheduler sends the capture to the worker again for the search vector and the explicit-image filter. Until then the capture is hidden. See [text recognition and models](text-recognition-and-models.md).
5. The capture appears in search and in the timeline. See [search and timeline](search-and-timeline.md).

At the same time the last minutes of the screen are kept as video in memory. See [replays and audio](replays-and-audio.md).

## Rules that hold everywhere

- Only the agent has the data key. All other programs ask it through a pipe and get answers only while the history is unlocked.
- If a privacy check cannot run, BetterRecall does not save or send the picture. The exceptions are settings that the user turned off.
- When a part fails and a fallback takes over, the user sees it. See [notifications and alerts](notifications-and-alerts.md).
- BetterRecall opens no port and sends no captured data to another PC while AI Features, Recall Gate integrations, scripts and MCP are off, as they are after the installation. Update checks and model downloads are the only requests.

## Folders on the user's PC

| Folder | Content |
|---|---|
| `%LOCALAPPDATA%\Programs\BetterRecall` | The program, the signed list of its files (`integrity.json`) and licences |
| `%LOCALAPPDATA%\BetterRecall` | The data folder. Another one can be set with the environment variable `BETTERRECALL_HOME` |
| `store.db`, `keyframes\YYYY-MM.db` | Captures and images, encrypted |
| `replays\` | Saved replays, encrypted |
| `keys\` | The protected data key, the check value of the unlock password, stored secrets |
| `models\` | AI models |
| `cache\` | Compiled models (at most 3 GB, Lite 1 GB; one used in the last week stays), checked devices and precisions, downloaded updates |
| `gate\` | Recall Gate rules |
| `restore\` | A restore in progress and the earlier history, new in 0.8.0 |
| `app\bin\` | MCP relay and `betterrecall.cmd` |
| `logs\` | Logs without captured content |

## Folders in the repository

| Folder | Content |
|---|---|
| `rust/crates/br-agent` | Agent: capture, replay, audio, redaction, scheduler, Recall Gate, updates |
| `rust/crates/br-core` | Database, keys, pipes, all commands, cloud and local AI, backup |
| `rust/crates/br-worker` | Worker and models |
| `rust/crates/br-contracts` | Types, settings, names and limits that several programs share |
| `rust/crates/br-ui` | Window program |
| `rust/crates/br-cli`, `rust/crates/br-mcp`, `rust/crates/br-mcp-clients` | Command line, MCP server and relay, settings files of AI clients |
| `rust/crates/br-wiki` | The user guide built into the program (0.8.0) |
| `rust/crates/br-installer`, `rust/crates/br-fetch` | Setup, model downloads |
| `rust/crates/br-integrity`, `rust/crates/br-trust`, `rust/crates/br-sign` | Signed file list, signing keys, signing tool |
| `rust/crates/br-osintegrity` | OS Integrity checks |
| `rust/crates/br-conformance`, `rust/crates/br-testwhy` | Tests of the built programs, helper for test messages |
| `rust/vendor/gpui-ce` | User interface library with fixes |
| `Scripts` | Build, release, tests, models. See [build and tests](build-and-tests.md) |
| `native` | Image and video libraries |
| `docs/system/recall-gate` | Help that is built into the app |

## Pages

| Page | Content |
|---|---|
| [Agent and worker](agent-and-worker.md) | Start, stop, threads, worker, presets for performance and quality, automatic balancing |
| [Capture](capture.md) | From the screen to a stored image |
| [Text recognition and models](text-recognition-and-models.md) | Models, devices, downloads |
| [Privacy and exclusions](privacy-and-exclusions.md) | What is never saved, redaction, protected settings |
| [Storage and encryption](storage-and-encryption.md) | Database, limits, delete, export |
| [Backup and restore](backup-and-restore.md) | New in 0.8.0. File format: [.brarchive](brarchive-format.md) |
| [Search and timeline](search-and-timeline.md) | Index, search, timeline |
| [Replays and audio](replays-and-audio.md) | Video of the last minutes, transcripts |
| [Lock and keys](lock-and-keys.md) | Data key, unlock, panic |
| [AI Features](ai-features.md) | Describe, AI Ask, AI Rule Assist, local AI |
| [Recall Gate](recall-gate.md) | Rules |
| [MCP, scripts and the command line](mcp-ipc-cli.md) | Pipes, commands, approvals, HTTP server. For authors: [add-ons](addons.md) |
| [Installer and updates](installer-and-updates.md) | Setup, updates, uninstall |
| [Integrity and signing](integrity-and-signing.md) | Signed files, OS Integrity. Details: [key trust](key-trust.md) |
| [User interface](user-interface.md) | Windows, pages, languages |
| [Notifications and alerts](notifications-and-alerts.md) | Notifications, banners, fallbacks |
| [Settings](settings.md) | All setting keys |
| [Diagnostics and logs](diagnostics-and-logs.md) | Logs, audit log, crash lines |
| [Build and tests](build-and-tests.md) | How to build and test. See also [Developer Mode](developer-mode.md) |
| [Glossary](glossary.md) | Words used in these pages |
