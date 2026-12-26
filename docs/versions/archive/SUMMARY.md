# Version archive

One page per version: new features, changes, fixes with their commits, and known limits. Newest first.

| Version | What it was about |
|---|---|
| [0.8.0](0.8.0.md) | BetterRecall 0.8.0-beta is **not released** (in development on branch `v080` as of 2026-12-26, unreleased until at least 2027-01-08); it adds per-program history read approvals, timed Bypass permissions, encrypted `.brarchive` backup and restore, an in-app 44-page User guide with search by meaning,  |
| [0.7.1](0.7.1.md) | BetterRecall 0.7.1-beta is **not released** (frozen on branch `v071` in hand checks as of 2026-12-26); it builds on 0.7.0-beta with more than 100 fixes from sweeps 20 through 22 and slow-PC checks, adds CJK/Thai full-text search, bundles model updates with app updates, respects metered connections,  |
| [0.7.0](0.7.0.md) | BetterRecall 0.7.0-beta is **not released** (frozen on branch `v070` in hand checks as of 2026-12-26); it absorbs the planned 0.6.2 work, connects Recall Gate to external programs and integrations, adds Local AI and AI Rule Assist, adds fallback alerts and per-notification switches, redesigns Setup  |
| [0.6.1](0.6.1.md) | BetterRecall 0.6.1-beta was released on 2026-12-20 and adds the Recall Gate Editor window, five opt-in MCP tools for managing rules, a standalone Recall Gate navigation page, and fixes for bugs reported right after 0.6.0-beta. |
| [0.6.0](0.6.0.md) | BetterRecall 0.6.0-beta was released on 2026-12-20 and introduces Recall Gate rule automation, turns on automatic updates for new installs, improves speech transcription windowing, and fixes issues from sweep 18 and a pre-release UI sweep. |
| [0.5.3](0.5.3.md) | BetterRecall 0.5.3-beta was released on 2026-12-15 to close audio and log privacy gaps found in sweep 17, fix non-ASCII crashes, cut agent CPU use on large stores, and stop screenshot drops under tight CPU budgets. |
| [0.5.2](0.5.2.md) | BetterRecall 0.5.2-beta was released on 2026-12-11 to fix an unlock crash on non-ASCII app names, run OCR, image embedding, and speech transcription in parallel worker lanes, and add redacted module-offset crash reports. |
| [0.5.1](0.5.1.md) | BetterRecall 0.5.1-beta was released on 2026-12-10 to fix device selection and worker restarts introduced in 0.5.0-beta and to add an undo button for applied benchmark recommendations. |
| [0.5.0](0.5.0.md) | BetterRecall 0.5.0-beta was released on 2026-12-10 and combines the planned 0.4.6, 0.4.7, and 0.4.8 work into one release featuring performance modes, benchmark-driven hardware balancing, a memory budget, redesigned Settings and Setup, Celarvel NSFW Filter 1.0, Embedding 1.1 heads, experimental AMD  |
| [0.4.5](0.4.5.md) | BetterRecall 0.4.5-beta shipped in three parts and two hotfixes from 2026-12-04 to 2026-12-06, adding custom BetterRecall OCR, Embedding 1.0, and NER 1.0 models, 10 UI languages, TPM-sealed data keys, hybrid post-quantum release signatures, GPU sharing with other AI apps, privacy hardening, and Deve |
| [0.4.4](0.4.4.md) | BetterRecall 0.4.4 (`0.4.4-beta`, released 2026-12-02, with `hotfix1` and `hotfix2` released 2026-12-03) fixed focus-loss relock and multi-monitor OCR warnings from the first real-PC beta run, added Timeline filters, dark Setup with GIF tour slides, diagnostic log export, Fluent MCP approval windows |
| [0.4.3](0.4.3.md) | BetterRecall 0.4.3 (`0.4.3-beta`, released 2026-12-02) hardened the 0.4.2 pre-release through bug sweeps 10 to 12, added UI relock timers, per-PC model selection, per-model uninstall, UI animations, three-choice full-cleanup uninstall, and removed all remaining C#/.NET code and OS Integrity auto-fix |
| [0.4.2](0.4.2.md) | BetterRecall 0.4.2 (`0.4.2-Prerelease`, 2026-11-30, followed the same day by `0.4.2-Prerelease.hotfix1`) was the first signed GitHub pre-release, adding BetterRecall Lite, the release-key trust chain, OS Integrity checks, Windows Hello and TPM recovery, expanded MCP tools with verified client approv |
| [0.4.1](0.4.1.md) | BetterRecall 0.4.1 (`0.4.1-dev`, 2026-11-29, not released) added Catppuccin themes, the two-stage installer hardware check, the Celarvel rebrand, and cross-module seam fixes from bug sweep 9; its features first shipped in `0.4.2-Prerelease`. |
| [0.4.0](0.4.0.md) | BetterRecall 0.4.0 (`0.4.0-dev`, 2026-11-27 to 2026-11-29, not released) moved the whole project to AGPL-3.0-only, rewrote the UI from WinUI 3 to Rust on GPUI-CE, added MCP client setup and structured MCP output, and prepared release signing and VirusTotal checks. |
| [0.3.0](0.3.0.md) | BetterRecall 0.3.0 (`0.3.0-dev`, 2026-11-21 to 2026-11-24, not released) ported the entire backend, CLI, and MCP server from C#/.NET to Rust and added the offline per-user installer, verified Hugging Face model downloads, signed auto-updates, and startup integrity checks. |
| [0.2.0](0.2.0.md) | BetterRecall 0.2.0 covers the first public source release (`0.2.0-dev`, 2026-11-11) through the follow-up development milestones `0.2.1-dev` to `0.2.4-dev` (2026-11-19), none of which shipped as a tagged binary installer. |
| [0.1.0](0.1.0.md) | One file that unpacked and started the program, built on 2026-11-11, 38 minutes before the first commit. Never published, no copy is left |

The working notes of the first days are in [Early diary](Early-diary.md). Versions that never shipped alone (0.4.6 to 0.4.8, 0.6.2) are on the page of the version that contained them.

The text shown to users is in the [release notes and changelogs](../../releases/).
