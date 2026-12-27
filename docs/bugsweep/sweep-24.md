# Bug sweep 24

Bug sweep 24 ran on 2026-12-27 against 0.8.0 (`v080` at `06745926`). It was a limited, read-only sweep of the commits since sweep 23 (from `54dd7ee1`): the fixes themselves, what they broke, and their links to other parts of the app, followed with the code graph. Four Claude reviewers (Opus 5.6) read areas A to D and two Gemini reviewers areas E and F.

## Result

29 findings: 0 high, 11 medium, 18 low. Each was read again in the code by the coordinating session; none was reproduced in the running app. Gemini had rated E1, E2, E3 and F1 as high and most others as medium; they were rated again. All are fixed in 0.8.0, and the 14 that 0.7.1 has too are fixed there. New tests guard A1, B1 to B3, C1 to C6, D3, D4, F1 and F3; the changes in the window pages are checked by the existing tests only, not by hand yet.

| Area | High | Medium | Low |
|---|---|---|---|
| Privacy, lock and panic key (`A`) | 0 | 1 (`A1`) | 1 (`A2`) |
| AI, MCP and Recall Gate (`B`) | 0 | 2 (`B1`, `B2`) | 1 (`B3`) |
| Backup and restore (`C`) | 0 | 4 (`C1`, `C2`, `C3`, `C4`) | 2 (`C5`, `C6`) |
| Models, updates and Setup (`D`) | 0 | 2 (`D1`, `D2`) | 2 (`D3`, `D4`) |
| Pages of the window (`E`) | 0 | 2 (`E1`, `E2`) | 6 (`E3`, `E4`, `E5`, `E6`, `E7`, `E8`) |
| Links between window, agent and worker (`F`) | 0 | 0 | 6 (`F1`, `F2`, `F3`, `F4`, `F5`, `F6`) |

"All" means 0.7.0, 0.7.1 and 0.8.0. 0.7.0 is already released.

## Findings

### Privacy, lock and panic key (`A`)

| Id | Severity | Versions | Symptom | Cause | Fix |
|---|---|---|---|---|---|
| A1 | Medium (privacy) | all | Pressing the panic key at the moment an unlock finishes locks BetterRecall, but the pause of the panic key is lost and recording goes on. | The panic key sets its pause before it moves the lock counter; the unlock compares only the counter and clears the pause as an old one. | The lock comes first, and an unlock ends only a panic from before it. `62a54c09` (0.8.0), `9f648153` (0.7.1) |
| A2 | Low (privacy) | all | The delete of the panic key is not repeated after a restart when the process ends while it runs. | The delete is written down only when it fails or when BetterRecall is quitting. | The delete is written down before it starts. `62a54c09` (0.8.0), `9f648153` (0.7.1) |

### AI, MCP and Recall Gate (`B`)

| Id | Severity | Versions | Symptom | Cause | Fix |
|---|---|---|---|---|---|
| B1 | Medium (security) | 0.8.0 | The question about a rule change made by an AI app does not name everything the rule can start. | The check follows the links to other rules only for some kinds of steps. | A started rule counts with every powerful step. `62a54c09` (0.8.0) |
| B2 | Medium (security) | all | A lasting approval of a signed program is not exact enough about which program it covers. | The stored name of the program is built from too few of its properties. | The name from the signed version data is part of the approval when it differs from the file name. `62a54c09` (0.8.0), `9f648153` (0.7.1) |
| B3 | Low | 0.8.0 | A rule started by a message of a capture rule can look for the capture before it is stored. | `steps_read_stored` follows `call`, but not `emit`. | `emit` is followed like `call`. `62a54c09` (0.8.0) |

### Backup and restore (`C`)

| Id | Severity | Versions | Symptom | Cause | Fix |
|---|---|---|---|---|---|
| C1 | Medium (data loss) | 0.8.0 | After a restore, BetterRecall can delete the oldest restored screens to free space. | The restore checks the space for the backup, but not the minimum of free space from Settings. | The restore counts `storage.minFreeGb`. `62a54c09` (0.8.0) |
| C2 | Medium (privacy) | 0.8.0 | Screens deleted after a restore stay in the earlier history, which is kept for 7 days, and "Go back" shows them again. | A delete works only on the current history. Only "Delete everything" also removes the earlier one. | Each delete is written down (encrypted) and repeated in the earlier history, at the latest before going back. `62a54c09` (0.8.0) |
| C3 | Medium (privacy) | 0.8.0 | After a restore, "Delete everything" can leave saved clips in an older replay folder. | The restore moves `replay-folders.json` away and nothing brings the list back. | `replay-folders.json` stays in place. `62a54c09` (0.8.0) |
| C4 | Medium | 0.8.0 | A restore on the same PC removes the AI key, the secrets of the integrations and the token of the local API without saying so. | The whole `keys` folder is swapped and only the unlock password is copied back. | These files of this PC are copied into the new folder. `62a54c09` (0.8.0) |
| C5 | Low | 0.8.0 | No alert about failed automatic backups after a manual one failed, and none after a restart. | Both kinds of failure share one field; the banner is not set again at the start. | The alert follows the stored failure of the automatic backup. `62a54c09` (0.8.0) |
| C6 | Low | 0.8.0 | A backup does not say that the images of a damaged month, which was set aside, are missing. | Only months that fail to open during the backup are counted. | Months set aside are counted. `62a54c09` (0.8.0) |

### Models, updates and Setup (`D`)

| Id | Severity | Versions | Symptom | Cause | Fix |
|---|---|---|---|---|---|
| D1 | Medium | all | Setup shows a download size for the models that is too low. | Files that a later step replaces were counted as present. | `0eb7ec39` (0.8.0), `4f7581a9` (0.7.1) |
| D2 | Medium | all | Home asks for files of the image filter that this PC does not need. | The check on the CPU asked for the large file even where it is not used. | `0eb7ec39` (0.8.0), `4f7581a9` (0.7.1) |
| D3 | Low | 0.7.1, 0.8.0 | An update that is fully loaded waits for Wi-Fi when only its models are unfinished. | A stop of the model download counts as a stop of the whole download. | Only the models wait. `62a54c09` (0.8.0), `9f648153` (0.7.1) |
| D4 | Low | 0.7.1, 0.8.0 | Cancelling Setup throws away models that BetterRecall had already loaded for the update. | Setup takes over the folder and empties it when it ends early. | Setup keeps the folder when it held a plan before. `62a54c09` (0.8.0), `9f648153` (0.7.1) |

### Pages of the window (`E`)

| Id | Severity | Versions | Symptom | Cause | Fix |
|---|---|---|---|---|---|
| E1 | Medium | all | On the Recall Gate page, an identity check that is still open after leaving the page can confirm another rule that is waiting. | The page does not tie a check to the question it was opened for, and leaving or locking does not end it. | A check belongs to one question and ends with it. `62a54c09` (0.8.0), `9f648153` (0.7.1) |
| E2 | Medium (privacy) | all | The Developer Mode dialogs on About stay open after a lock, with the part of the password that was typed. | `drop_prompts` of About closes only the update dialogs. | Lock and leaving the page close it. `62a54c09` (0.8.0), `9f648153` (0.7.1) |
| E3 | Low | all | Windows Hello stays open after leaving Settings or the first-start pages. Its answer changes nothing. | These two places still use the call that cannot be ended. | The check ends with the page. `62a54c09` (0.8.0), `9f648153` (0.7.1) |
| E4 | Low | 0.8.0 | In AI Ask, the question about bypass stays open after switching to another chat, and the switch there is off limits until it is answered. Only the first chat is changed. | Loading a saved chat does not close the question. | Opening another chat closes the question. `62a54c09` (0.8.0) |
| E5 | Low | 0.7.1, 0.8.0 | On a slow PC, an identity check can open after its page was left or BetterRecall was locked. | A request that is on its way to the agent does not count as waiting. | An answer after leaving opens nothing. `62a54c09` (0.8.0), `9f648153` (0.7.1) |
| E6 | Low | 0.8.0 | The password dialog of a restore can open over the locked window after a file was chosen. | The file dialog is not tied to the page or the lock. | A choice after a lock or after leaving the page is dropped. `62a54c09` (0.8.0) |
| E7 | Low (privacy) | all | The words and filters typed in Timeline stay in memory while BetterRecall is locked, and the filters are still set after the unlock. | The lock clears the search, but not the boxes and the filters. | The lock clears both boxes and the filters. `62a54c09` (0.8.0), `9f648153` (0.7.1) |
| E8 | Low | 0.8.0 | MCP tools shows "No approvals" next to "BetterRecall is locked". | The list is emptied by the lock and then counts as empty. | Only the locked line is shown. `62a54c09` (0.8.0) |

### Links between window, agent and worker (`F`)

| Id | Severity | Versions | Symptom | Cause | Fix |
|---|---|---|---|---|---|
| F1 | Low (privacy) | 0.8.0 | The question about a program that asks very often still answers while BetterRecall is locked. Allowing needs an identity check, blocking does not. | `program-ask` has no check of the lock. | Refused while locked. `62a54c09` (0.8.0) |
| F2 | Low (privacy) | 0.8.0 | Settings > Backup goes on showing the backup folder and the last failure after a lock, and can stay without them after the unlock. | The agent hides both while locked, but the page does not load again on lock or unlock. | Cleared on lock, loaded again after it. `62a54c09` (0.8.0) |
| F3 | Low | 0.8.0 | While an urgent update is being installed, the Backup page shows an error and Cancel does not work. | Asking for the status and cancelling count as work. | Status and Cancel no longer count as work. `62a54c09` (0.8.0) |
| F4 | Low | all | With a passphrase, pages in Settings can go on showing an error after the history has opened. | The second load after the opening covers only the MCP tools. | The open page loads again. `62a54c09` (0.8.0), `9f648153` (0.7.1) |
| F5 | Low (privacy) | all | Settings > Integrations goes on showing the names of saved secrets after a lock. The secrets are not shown. | The lock does not clear the list. | Cleared on lock. `62a54c09` (0.8.0), `9f648153` (0.7.1) |
| F6 | Low | 0.8.0 | When the worker is busy for long, the search in Settings and Help takes the model for ready and asks again and again. | A timeout is returned as an empty answer. | A timeout counts as not ready. `62a54c09` (0.8.0) |
