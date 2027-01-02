---
title: What BetterRecall never captures
group: Privacy and security
order: 210
summary: Pause, excluded apps, private browser windows and the panic key.
asks: #excluded-apps don't record my password manager | #private-browser-windows does it see my incognito tabs | hide my online banking | #panic somebody walks in, hide everything at once | #websites-and-searches forget what I searched for
settings: privacy
keys: privacy.denyProcesses, privacy.denyPathPrefixes, privacy.denyTitlePatterns, privacy.browserBadgeDetection, privacy.honorDisplayAffinity, privacy.pauseOnLock, privacy.panicPurgeMinutes, privacy.recordSite, privacy.searchHistory, privacy.searchHistoryMax
related: redaction, explicit-images, delete, shortcuts, capture, troubleshooting
---
These settings decide what is left out. Pausing is still the surest way: pause BetterRecall before you do something that must not be saved.

## Excluded apps

- **Never capture these apps**: names of programs, such as KeePass.exe. Several password managers, Remote Desktop and the Windows password prompts are on the list from the start.
- **Never capture apps in these folders**: every program that starts from the folder.
- **Never capture windows whose title contains**: a piece of text, such as InPrivate.

While a window of an excluded app is visible on a screen, that screen is not saved. When one is in front, or visible on every captured screen, nothing is saved, and Home says so. Speech is not captured while an excluded app is in front. For excluded programs and folders, their sound is also left out of transcripts and muted in replays when they are in the background. For window titles this is not so: background sound can still be captured.

When you exclude an app, captures and replay video from before still show it. Delete them if you need to.

## Private browser windows

**Detect private browser windows** looks for the sign of a private window in Chrome, Edge and Brave. When the check fails, the picture is dropped.

While the window in front does not respond, BetterRecall cannot check it, so no screens are saved until it answers again.

BetterRecall also knows the private windows of these browsers:

- Vivaldi, Opera, Arc, Chromium, Thorium, Yandex Browser, Cốc Cốc, Whale, Comet, Iridium, Slimjet, Maxthon, 360, QQ, Sogou, Ulaa, and the browsers of Avast, AVG and CCleaner
- Firefox, LibreWolf, Waterfox, Floorp, Zen, Pale Moon, Basilisk, SeaMonkey and IceCat

Tor Browser and Mullvad Browser are always private, so they are never captured. In a browser that BetterRecall does not know, a private window is skipped only when its title says so. Add such a browser to the excluded apps.

## Apps that hide themselves

**Respect apps that hide from capture**: some apps ask Windows not to show them in screenshots. While such a window is visible, the screen is not saved.

## When Windows is locked

**Pause capture while Windows is locked** stops capture on the Windows lock screen.

## Panic

The [panic key](shortcuts.md#the-panic-key) locks your history and pauses capture at once. Your saved history and your saved AI Ask chats are not deleted.

**Delete on second Panic press (minutes)** sets how many minutes a second press within 10 seconds deletes. An AI Ask chat with a message from these minutes is deleted as a whole. In the tray menu you have 30 seconds. With 0, the default, the second press deletes nothing.

## Websites and searches

- **Record the website**: stores the name of the site, such as github.com, but not the full address. It works with Chromium browsers.
- **Search history**: keeps your searches encrypted and shows them as recent searches. Turning it off deletes them.
- **Searches to keep**: older searches are forgotten.
