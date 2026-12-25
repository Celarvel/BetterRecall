---
about: nothing saved, no results, black replay, logs
full: a6986b80b214
---
## Nothing is saved
Home and status bar name the reason:
- Paused or panic key used: resume or unlock.
- Excluded app window visible.
- Text recognition not installed while something should be hidden: Models page.
- Drive almost full or storage limit reached.
- Full-screen app in front and `capture.pauseOnFullscreen` on.

## "This history was made by a newer version of BetterRecall"
Older version over newer history. Saves nothing, changes nothing. Update (About), or "Delete everything" (Danger zone, asks first).

## "The version of this history can't be read"
History damaged; update does not help. Saves nothing, changes nothing. "Restore a backup" or "Delete everything".

## "The installed search model does not fit"
Model belongs to another BetterRecall version. New screens saved, shown in Timeline and Search only once the right model is there. "Open Models", download search model; waiting screens then read by itself.

## Search does not find it
- Capture still waiting to be read; on battery until plugged in.
- `privacy.redactEmails` on: addresses not findable.
- Korean, Russian, Thai: `ocr.engine` = `windows`.

## A replay is black
After start until screen read. Excluded app open: until closed or minimized. Text recognition missing while something should be hidden: stays black.

## A shortcut does nothing
Keys taken by another program; shortcuts page shows it.

## The PC is slow
Page performance.

## Logs
`log.level` "Log level": `error` (default), `warn`, `info`, `debug`. Before repeating a problem: Debug; set back after. Settings > Diagnostic & Feedback > Logs and diagnostics: "Export logs" = last 3 days, one file, look into it before sending. "Copy diagnostics": versions, states, no paths or titles.

## Report a problem
About > "Report a problem". Security problems: private security advisory on GitHub.
