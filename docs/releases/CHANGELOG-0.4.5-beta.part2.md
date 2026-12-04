# BetterRecall 0.4.5-beta.part2: changelog

Covers `v045` after 0.4.5-beta.part1 (`ee1f9f2`). Part 2 also brings the fine-tuned BetterRecall OCR (Vietnamese) and BetterRecall Embedding models.

Status is "fixed" unless an entry says otherwise.

## Privacy

- **Brave private windows recorded (user report 2026-12-04, Brave Nightly)**. Symptom: a Brave Nightly private window that was not in front showed up in Timeline captures. Causes, both new in 0.4.5-beta.part1:
  - The private-window check walks the browser's own controls through UI Automation's control view, which leaves out much of Brave's toolbar, the profile button among them ("You're Private" in a private window). Measured on the reporter's PC: the walk saw 92 of 321 elements of a normal window and never reached the button, so a private window was found only in layouts where the button happened to be reachable. The walk now uses the raw view (all 321 elements, 80-135 ms a window instead of about 40) and skips each tab's insides, so many tabs do not use up the 600-element cap.
  - While screens and replay were both paused the checks were skipped and no browser window was masked; a grab right after the pause ended (or after a restart) could use that snapshot, up to 2 s old. Every browser window now counts as not checked (masked) while the checks are paused.
  - Also: a Brave window whose toolbar is built but whose profile button is not yet (a new window) counts as not checked (hidden) and is checked again after 1 s, instead of "not private" for up to 10 s. A Brave web-app window (no profile button) keeps counting as not private.
- Checked: unit tests for the rules, and a live run of the agent's detector against the reporter's open Brave Nightly windows: the private window reads Private, three normal windows and a web-app window read not private.

## Update

- **"An update download is already running" after the download finished (user report 2026-12-04)**. Symptom: Download and install fetched 0.4.5-beta.part1, then showed that error instead of installing; pressing the button again installed it. Cause: the agent sent the final "done" progress line while the download still counted as running (the flag cleared only when the download call returned), and the app sends `update apply` the moment it reads "done", so apply refused. Fix: the download counts as finished before "done" goes out. Checked: the update test now applies at "done" time.
