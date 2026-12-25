---
title: Something does not work
group: Problems and updates
order: 810
summary: Common problems, logs, and how to report a problem.
settings: log
keys: log.level
related: redaction, performance, recovery, models, backup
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
- **Delete everything** opens the Danger zone, where you can start over with an empty history. It asks before it deletes.

## "The version of this history can't be read"

The history is damaged, and an update does not help. BetterRecall saves nothing and changes nothing. Select **Restore a backup** to go back to a saved history, or **Delete everything** to start over. See [Backup](backup.md).

## "The installed search model does not fit"

The search model on this PC belongs to another version of BetterRecall. New screens are saved, but they show in Timeline and Search only when the right model is there. Select **Open Models** and download the search model. BetterRecall then reads the waiting screens by itself.

## Search does not find it

- The capture may still be waiting to be read. On battery, this can wait until the PC is plugged in.
- With "Hide email addresses" on, addresses can't be found.
- For Korean, Russian or Thai text choose "Windows" as the engine of text recognition.

## A replay is black

After a start it is black until the screen has been read. An excluded app that is open on the screen delays this until you close or minimize it. It also stays black while text recognition is missing and something should be hidden.

## A shortcut does nothing

Another program may use the same keys. The page for shortcuts shows it.

## The PC is slow

See [Speed and power](performance.md).

## Logs

**Log level** is "Errors" by default. Before you try to repeat a problem, set it to Debug. Set it back afterwards.

"Export logs" in Settings > Diagnostic & Feedback > Logs and diagnostics saves the logs of the last 3 days in one file. Look into it before you send it to someone. "Copy diagnostics" copies versions and states, without paths and titles.

## Report a problem

Use "Report a problem" on the About page. Report security problems privately, with a security advisory on GitHub.
