---
about: needs, Setup choices, upgrade, leftover data
full: 6ef07f913331
---
Per Windows account. No administrator rights.

## What the PC needs
- Lite: Windows 10 version 2004 or later.
- Full: Windows 11. Recommended: 6 cores, 12 GB memory, Intel NPU or fast graphics card. Below that Setup selects Lite; full still possible, can slow PC.

## Install
1. Run `BetterRecall-Setup-<version>.exe` from GitHub releases.
2. Language, licence.
3. Edition: BetterRecall or BetterRecall Lite.
4. AI models: all, smaller set, or later. Source Hugging Face. Stopped download resumes.

Starts after install and at each sign-in; off: Task Manager > Startup apps. Icon in notification area. Setup and uninstaller: keyboard and screen reader work. Nothing recorded before consent (page first-start).

## Upgrade
- Run newer Setup: upgrade, full setup again, or uninstall. Keeps history, settings, rules, model choice. Downloads only missing or changed model files; shows size first, app runs on meanwhile. Works offline, models follow later or from a `models` folder next to Setup (page updates).
- Older Setup over newer version: refused. Use newer Setup, or uninstall and keep data.
- Self-update: page updates.

## If data is left from an earlier install
Setup asks: install and use that data, or delete it.
