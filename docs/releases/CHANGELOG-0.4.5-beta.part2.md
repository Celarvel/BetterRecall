# BetterRecall 0.4.5-beta.part2: changelog

Covers `v045` after 0.4.5-beta.part1 (`ee1f9f2`). Part 2 also brings the fine-tuned BetterRecall OCR (Vietnamese) and BetterRecall Embedding models.

Status is "fixed" unless an entry says otherwise.

## Privacy

- **Brave private windows recorded (user report 2026-12-04, Brave Nightly)**. Symptom: a Brave Nightly private window that was not in front showed up in Timeline captures. Causes, both new in 0.4.5-beta.part1:
  - The private-window check walks the browser's own controls through UI Automation's control view, which leaves out much of Brave's toolbar, the profile button among them ("You're Private" in a private window). Measured on the reporter's PC: the walk saw 92 of 321 elements of a normal window and never reached the button, so a private window was found only in layouts where the button happened to be reachable. The walk now uses the raw view (all 321 elements, 80-135 ms a window instead of about 40) and skips each tab's insides, so many tabs do not use up the 600-element cap.
  - While screens and replay were both paused the checks were skipped and no browser window was masked; a grab right after the pause ended (or after a restart) could use that snapshot, up to 2 s old. Every browser window now counts as not checked (masked) while the checks are paused.
  - Browser pop-ups (Translate, permission and download bubbles) are top-level windows of their own with no profile button, so they read as not private; one that reaches past the private window's mask showed. A pop-up now takes its owner window's answer when that window is private. Checked live: Chrome's Translate pop-up over an incognito window reads Private.
  - Also: a Brave window whose toolbar is built but whose profile button is not yet (a new window) counts as not checked (hidden) and is checked again after 1 s, instead of "not private" for up to 10 s. A Brave web-app window (no profile button) keeps counting as not private.
- Checked: unit tests for the rules, and a live run of the agent's detector against the reporter's open Brave Nightly windows: the private window reads Private, three normal windows and a web-app window read not private.

## Update

- **"An update download is already running" after the download finished (user report 2026-12-04)**. Symptom: Download and install fetched 0.4.5-beta.part1, then showed that error instead of installing; pressing the button again installed it. Cause: the agent sent the final "done" progress line while the download still counted as running (the flag cleared only when the download call returned), and the app sends `update apply` the moment it reads "done", so apply refused. Fix: the download counts as finished before "done" goes out. Checked: the update test now applies at "done" time.

## Timeline

- **Timeline lag on a big day (user report 2026-12-04, about 15,800 captures in the store)**. Cause: the grid built a tile element for every capture of the day (up to 5,000, each with its handlers) and laid them all out on every frame, including each scroll step and each thumbnail that arrived; the app and website filter lists counted every capture on every frame too. Fix:
  - Only the rows near the viewport are built; the rest of the grid is two spacers of the right height, so the scroll bar and positions stay the same.
  - Thumbnails load ahead in the direction you scroll, further the faster you scroll (about 0.6 s of scrolling, up to 30 rows ahead), nearest first, at most 12 at once. Rows left behind are released (6 rows kept when scrolling slowly, 2 when fast) and load again when you scroll back.
  - The filter lists and the "x of y" count are worked out when the day's captures change, not on every frame.
  - Arrow keys, Home and End scroll the selected tile into view; changing the day goes back to the top.
- **Busy days were cut at 5,000 captures**. The Timeline asked for the newest 5,000 captures of a day, so on a busy day the morning was missing from the grid and from the hour bars ("the first 5,000 of the day"). The day now loads page by page, newest first, each page shown as it arrives, up to 50,000 captures ("the newest 50,000 of the day" beyond that).
- Checked: unit tests for the windows (still, slow, fast up and down, caps, ends of the grid), the speed estimate, scroll-into-view, page joining at a shared timestamp, thumbnail release; br-ui 178 tests and clippy clean. Not checked yet: a real scroll test in the app (sandbox).
