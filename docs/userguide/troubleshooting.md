---
title: Something does not work
group: Problems and updates
order: 810
summary: Common problems and what to do.
asks: it does not work | #this-history-was-made-by-a-newer-version-of-betterrecall it says my history is from a newer version | #the-version-of-this-history-cant-be-read BetterRecall can't open my history file any more | #the-installed-search-model-does-not-fit it says the installed search model does not fit | #a-replay-is-black my replay shows only black at the start
related: redaction, performance, recovery, models, backup, feedback
---
## Nothing is saved

Look at Home and the status bar at the bottom. They name the reason:

- Capture is paused, or the panic key was used. Resume, or unlock.
- A window of an excluded app is visible.
- Text recognition is not installed while something should be hidden. Download it on the Models page.
- The drive is almost full or the storage limit is reached.
- A full-screen app is in front and "Pause in full-screen apps" is on.

## "This history was made by a newer version of BetterRecall"

An older version is installed over a history that a newer one has used. BetterRecall then saves nothing and changes nothing. You have two choices:

- **Update** opens the About page. After the update your history is there again.
- **Delete everything** opens **Delete and export**, where you can start over with an empty history. It asks before it deletes.

## "The version of this history can't be read"

The history is damaged, and an update does not help. BetterRecall saves nothing and changes nothing. Select **Restore a backup** to go back to a saved history, or **Delete everything** to start over. See [Backup](backup.md).

## "The installed search model does not fit"

The search model on this PC belongs to another version of BetterRecall. New screens are saved, but they show in Timeline and Search only when the right model is there. Select **Open Models** and download the search model. BetterRecall then reads the waiting screens by itself.

## Search does not find it

- The capture may still be waiting to be read. On battery, this can wait until the PC is plugged in.
- With "Hide email addresses" on, addresses can't be found.
- For Korean, Russian or Thai text choose "Windows" as the engine of text recognition.

## A replay is black

After a start it is black until the screen has been read. An excluded app that is open on the screen delays this until you close or minimize it. While Alt+Tab, Task View or a taskbar preview is open and an excluded app has a window, a replay is black too. It also stays black while text recognition is missing and something should be hidden.

## A shortcut does nothing

Another program may use the same keys. The page for shortcuts shows it.

## The PC is slow

See [Speed and power](performance.md).

## Logs

The log level, "Export logs" and "Copy diagnostics" are on the page [Diagnostics & feedback](feedback.md#logs-and-diagnostics).

## Report a problem

[Diagnostics & feedback](feedback.md) has the addresses and says what to leave out. Report security problems privately, with a security advisory on GitHub.
