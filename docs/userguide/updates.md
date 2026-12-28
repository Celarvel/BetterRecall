---
title: Updates and About
group: Problems and updates
order: 820
summary: How BetterRecall updates itself, and what the About page shows.
asks: how do I get the newest version | don't update by itself | the update does not install | #the-about-page which version do I have | is the update real or a virus
pages: about
settings: about
keys: update.auto
related: network, install, whats-new, feedback, gate-code
---
**Install updates automatically** is on by default. BetterRecall then looks at GitHub every 4 hours. It installs an update when you have not used the PC for 10 minutes. It does not install while capture is paused or your history is locked by you.

Each update is signed. BetterRecall checks the signature and the content before it runs the file.

When automatic updates are off, BetterRecall goes to GitHub only when you select "Check for updates". It can't tell you about security fixes then, even critical ones, or that a signing key was withdrawn. The switch shows the address of the releases page, https://github.com/Celarvel/BetterRecall/releases. With a GitHub account you can get an email for each new version: on that page, select Watch > Custom > Releases.

On a metered connection the automatic download waits. An update that replaces a withdrawn signing key does not wait, and a notification tells you.

## How you see an update

While a new version is waiting, the main window shows a banner on every page, and the icons in the notification area and on the taskbar have a small yellow dot. Windows shows one notification after each start of BetterRecall. Close the banner to hide it until the next version or the next start.

If BetterRecall is pinned to the taskbar, Windows draws the dot at the bottom right of the icon. The taskbar has a dot only while the window is open.

## After an update

An automatic update does not open the window. A notification tells you the result:

- **Update installed**: the new version runs and has saved a screen again. If capture was off or paused, it says so.
- **Update failed**: it names the version that failed and the one you still have. You see it once for each version, also when BetterRecall tries again. If the new version is installed but saves no new screens, you get a notification too.
- **The new version does not start**: BetterRecall puts the previous version back and starts it. The notification says whether it is recording again. This version is not installed by itself again. You can still install it on the About page, and a newer version comes as usual. If you run Setup yourself, the previous version is not kept.

You can turn off both in Settings > Notifications. The About page always shows the last result and the reason of a failure.

"What's new" opens the first time you open the window yourself. If several updates were installed in the meantime, it shows all of them. A rule in [Recall Gate](gate-code.md) can react to the result and send the short changelog with its picture.

## Urgent updates

If a version repairs a critical problem, such as a privacy leak or lost data, BetterRecall installs it at once and does not wait until you are away. A notification gives the reason before and after. It waits only for a save, export, backup, restore, delete or model download that is running, and a pause or lock stays on. If your history has a passphrase, you enter it again after the restart. Automatic updates must be on for this. If it can't be installed after three tries, a notification asks you to install it yourself, and BetterRecall then tries again only while you are away.

## New AI models

If a new version has new AI models, BetterRecall downloads them together with the update, before it installs. An automatic update first shows a notification with both sizes. Only changed files of models you have are downloaded. The old models keep working until the new ones replace them.

The update does not wait for the models for long. Without internet, on a metered connection, or when the models take longer than 30 minutes, the new version downloads the rest later. When you cancel, the files that are already here are used at the next try.

## Update a PC without internet

1. On a PC with internet, download `BetterRecall-Setup-<version>.exe` from the releases page and copy it to a USB drive.
2. Run it on the PC without internet and choose the upgrade.

The upgrade does not need internet. If the new version has new AI models, the old ones keep working, and BetterRecall downloads the new ones when the PC is online.

To bring the models too, put a folder named `models` next to Setup on the USB drive. It has one folder for each model, as in the models folder of a PC that already has the new version. Setup checks every file, uses the ones that match and ignores the rest.

## The About page

About shows the version, who signed it, the state of the no-network guarantee and the licences. To report a problem, see [Diagnostics & feedback](feedback.md).
