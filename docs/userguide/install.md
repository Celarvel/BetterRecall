---
title: Install and upgrade
group: Start
order: 10
summary: What Setup asks, what the PC needs, and how an upgrade works.
asks: #what-the-pc-needs will it run on my computer | do I need to be administrator to install it | does it work on Windows 10 | #upgrade do I keep my data when I install the new version
related: editions, first-start, models, updates, uninstall
---
BetterRecall installs for your Windows account only. It needs no administrator rights.

## What the PC needs

- BetterRecall Lite: Windows 10 version 2004 or later.
- The full edition: Windows 11.

For the full edition, Setup also looks at the hardware. It recommends a processor with 6 cores or more, 12 GB of memory or more, and an Intel NPU or a fast graphics card. On a PC below that, Setup says so and selects Lite. You can still install the full edition, but recording and searching can then slow down the PC.

## Install

1. Download `BetterRecall-Setup-<version>.exe` from the releases page on GitHub and run it.
2. Choose the language and accept the licence.
3. Choose the edition: BetterRecall or BetterRecall Lite.
4. Choose the AI models: all of them now, a smaller set, or later. Models come from Hugging Face. A download that stops goes on where it ended.

BetterRecall starts after the install, and again each time you sign in to Windows. You can turn that off in Task Manager > Startup apps. The icon is in the notification area next to the clock.

Setup and the uninstaller work with a screen reader and with the keyboard alone: Tab moves between the controls, the arrow keys choose, Space selects and Enter goes on. They follow the text size and the contrast themes of Windows.

Nothing is recorded until you agree on the first page. See [First start](first-start.md).

## Upgrade

Run a newer Setup over the installed version. It offers three choices: upgrade, run the full setup again, or uninstall. Your history, settings, rules and model choice are kept. Only model files that are missing or changed are downloaded. Setup shows their size first, and BetterRecall keeps running while they download. Without internet, Setup still upgrades; BetterRecall downloads the new models when the PC is online. You can also bring them on a USB drive: see [Updates and About](updates.md).

An older Setup does not install over a newer version. Use the newer Setup, or uninstall first and keep your data.

BetterRecall can also update itself. See [Updates and About](updates.md).

## If data is left from an earlier install

When BetterRecall is not installed but its data is still on the PC, Setup asks whether to install the app and use that data, or to delete the data.
