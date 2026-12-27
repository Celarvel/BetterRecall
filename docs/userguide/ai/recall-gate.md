---
about: automation rules, permissions, limits
full: 29a88dec16db
---
Rule = trigger + steps. Triggers: capture, screen text, app opens, file, time, battery and others. Steps: message, pause, program, file, web address and others.

`gate.enabled` "Recall Gate": default off. Turning on needs Windows Hello or password. Off: nothing runs, rules kept. Settings > Privacy & Security > Recall Gate.

## Make a rule
Recall Gate page > "Open editor". Visual view (page gate-visual) or code (page gate-code). Powerful steps (programs, files, web requests) or running while locked: list of what the rule may do, then Windows Hello or password (list only if confirmed in the last minute), when saved on or turned on. AI Rule Assist drafts; you save.

## Rules are not instant
Screen text and speech triggers fire after reading: seconds, minutes when behind. Marked "Delayed".

## Limits for rules
- `gate.protectSystem` "Block system changes": default on. No registry, Windows or BetterRecall settings; programs with low rights.
- `gate.writeFolders` "Folders rules can write to": default `Documents\BetterRecall Gate`. `gate.watchFolders` "Folders rules can watch": default empty.
- `gate.allowHosts` "Websites rules can call": default empty. This PC always works; others also need `integrations.http`.

Lists bind only those steps. PowerShell or program steps can reach any website, and with protection off write any folder of yours.

## Screenshots
`gate.screenshotsOut` "Let rules send screenshots": default off. `gate.screenshotsOutConfirm` "Ask before each screenshot is sent": default on, no answer in 60 seconds = not sent. Excluded apps, private windows, explicit images never sent.

## Other programs
`gate.allowOutsideTrigger` "Let other programs run rules": default off. Only rules that allow it. First time asks, pins program; changed script asks again. Lists: `gate.outsideClients` allowed (default empty), `gate.outsideBlocked` blocked (default empty).

## Rules from others
Import shows what each rule can do. Rules file changed outside BetterRecall: not loaded until reviewed.
