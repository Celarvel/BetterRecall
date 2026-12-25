---
title: Updates and About
group: Help
order: 810
summary: How BetterRecall updates itself, and what the About page shows.
pages: about
settings: about
keys: update.auto
related: network, install, developer-mode, whats-new
---
**Install updates automatically** is on by default. BetterRecall then looks at GitHub every 4 hours. It installs an update when you have not used the PC for 10 minutes. It does not install while capture is paused or your history is locked by you.

Each update is signed. BetterRecall checks the signature and the content before it runs the file.

When automatic updates are off, BetterRecall goes to GitHub only when you select "Check for updates". You then also miss the message that a signing key was withdrawn.

On a metered connection the automatic download waits. An update that replaces a withdrawn signing key does not wait, and a notification tells you.

## How you see an update

While a new version is waiting, the main window shows a banner on every page, and the icons in the notification area and on the taskbar have a small yellow dot. Windows shows one notification after each start of BetterRecall. Close the banner to hide it until the next version or the next start.

If BetterRecall is pinned to the taskbar, Windows draws the dot at the bottom right of the icon. The taskbar has a dot only while the window is open.

## Urgent updates

If a version repairs a critical problem, such as a privacy leak or lost data, BetterRecall installs it at once and does not wait until you are away. A notification gives the reason before and after. It waits only for a save, export, backup, restore, delete or model download that is running, and a pause or lock stays on. If your history has a passphrase, you enter it again after the restart. Automatic updates must be on for this.

## New AI models

If a new version has new AI models, BetterRecall downloads them together with the update, before it installs. An automatic update first shows a notification with both sizes. Only changed files of models you have are downloaded. The old models keep working until the new ones replace them.

The update does not wait for the models for long. Without internet, on a metered connection, or when the models take longer than 30 minutes, the new version downloads the rest later. When you cancel, the files that are already here are used at the next try.

## The About page

About shows the version, who signed it, the state of the no-network guarantee, the licences, and a button to report a problem. That button opens a page on GitHub in your browser with only the version of BetterRecall and of Windows filled in.
