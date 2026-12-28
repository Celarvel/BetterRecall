# How BetterRecall works

Every part of the program as it works in 0.8.0, which is in development. Pages mark what is newer than the released version 0.7.1. Start with the [overview](overview.md); all setting keys are in [settings](settings.md).

| Page | What is in it |
|---|---|
| [BetterRecall add-ons](addons.md) | An add-on is a separate program that talks to the BetterRecall agent over its public named pipe. |
| [Agent and worker](agent-and-worker.md) | The agent is the background program that does all the work, and the worker is its helper process for the AI models. |
| [AI Features](ai-features.md) | AI Features are optional functions that send chosen captures to an AI provider or to a model on the PC. |
| [Backup and restore](backup-and-restore.md) | A backup is one encrypted file with the whole history that can be restored on the same or another PC. |
| [The .brarchive format, version 1](brarchive-format.md) | A `.brarchive` file is one BetterRecall backup: the whole history and the key that opens it, encrypted with the backup password. |
| [Build and tests](build-and-tests.md) | This page describes how to build BetterRecall, how to test it and which scripts exist. |
| [Capture](capture.md) | Capture turns what is on the screens into stored images with text. |
| [Developer Mode](developer-mode.md) | Developer Mode turns protections off for people who test BetterRecall. |
| [Diagnostics and logs](diagnostics-and-logs.md) | This page describes the logs, the audit log and the functions that help to find a fault. |
| [Glossary](glossary.md) | This page explains the words that the pages in this folder use. |
| [Installer and updates](installer-and-updates.md) | Setup installs BetterRecall for one Windows user, and the agent keeps it up to date. |
| [Integrity and signing](integrity-and-signing.md) | This page describes how BetterRecall notices changed program files, how releases are signed and what the OS Integrity checks do. |
| [Release key trust](key-trust.md) | This page describes how BetterRecall decides which signatures it trusts, and how signing keys are replaced or withdrawn. |
| [Lock and keys](lock-and-keys.md) | This page describes how the data key is protected, how the history is unlocked and what the panic key does. |
| [MCP, scripts and the command line](mcp-ipc-cli.md) | This page describes how other programs talk to BetterRecall and what they are allowed to do. |
| [Notifications and alerts](notifications-and-alerts.md) | This page describes how BetterRecall tells the user what happened and what does not work. |
| [System overview](overview.md) | This page explains which programs BetterRecall consists of, how they work together and where their code is. |
| [Privacy and exclusions](privacy-and-exclusions.md) | This page describes what BetterRecall never saves, how it hides private values and how these protections are guarded. |
| [Recall Gate](recall-gate.md) | Recall Gate runs rules that the user writes: when something happens, do something. |
| [Replays and audio](replays-and-audio.md) | A replay is the video of the last minutes, and transcripts make speech searchable. |
| [Search and timeline](search-and-timeline.md) | Search finds captures by words and by meaning, and the timeline shows them by time. |
| [Settings](settings.md) | This page lists all setting keys of BetterRecall with their default and their purpose. |
| [Storage and encryption](storage-and-encryption.md) | This page describes how BetterRecall stores the history, how it limits its size and how it deletes. |
| [Text recognition and models](text-recognition-and-models.md) | This page describes the AI models that run on the PC, which device runs them and how they are downloaded. |
| [User interface](user-interface.md) | The window program shows the search window, the main window and the small windows that ask for approval. |

The help text of Recall Gate inside the app is in [recall-gate](recall-gate/): [code](recall-gate/code.md), [code, short form for AI tools](recall-gate/code.mcp.md), [visual editor](recall-gate/visual.md) and [localhost API](recall-gate/localhost-api.md).
