# BetterRecall 0.4.4-beta.hotfix2: changelog (fixes and problems)

Covers `v044-hf2` on top of 0.4.4-beta.hotfix1 (`440f06c`). Source: the user's run of hotfix1 on the main PC (screenshot of the Home page, agent and worker logs of 2026-12-03).

Status is "fixed" unless an entry says otherwise. Like hotfix1, this hotfix skips the sandbox recheck and the VirusTotal check. The checks it did get are listed under "Checked".

## Worker/audio and capture

- **"Replay cannot check screen text right now" still on (main PC, hotfix1)**. Symptom: the banner stayed on although hotfix1 loaded Whisper in the background and the worker logged no OCR error. The agent logged `replay text unchecked` with screens 0 and 2 unchecked and newer "unchecked since" stamps each time. Three causes, all in how the agent waited for screen reads:
  - **Screen reads waited behind Whisper.** The worker answers one request at a time, and system audio sends a transcription every few seconds, so each screen read waited for a Whisper run first. Fix (user rule: screen reads first, then Whisper): the agent holds a new transcription while a screen read is waiting or running, for at most 30 s, so speech on a busy screen is still transcribed.
  - **A full keyframe queue refused the newest grab.** When reads ran slow the 6-grab queue filled, and every refused grab raised its screen's "unchecked since" stamp past the grabs still queued. Their reads then never counted, so the screen stayed unchecked as long as reads were slow. Fix: a full queue drops its oldest grab and keeps the newest.
  - **The warning timed "some screen unchecked".** With three screens read in turn one of them was nearly always waiting, so the 5 s delay ran out while every screen was read every few seconds. Fix: the warning times each screen from when it became unchecked and goes by the longest wait.
- **Warning delay while reads work**. While a screen read succeeded in the last minute, a screen whose read waits behind other work is slow, not broken: the warning now waits 30 s for it (was 5 s). With no successful read the delay stays 5 s, and 90 s while the worker starts.

## Privacy/private windows

- **Private browser windows recorded (main PC, Brave Nightly)**. Symptom: the user saw private windows captured several times. Cause: a Brave Nightly private window keeps the plain title "... - Brave", and its private badge is the profile button named "You're Private". Detection looked only for a tag at the end of the title and for exact badge names ("Private", "Incognito", ...) in the first toolbar, so the window counted as normal. Chrome with two incognito windows names the button "Incognito (2)", which the exact match also missed. Fix:
  - The profile button (`AvatarToolbarButton`, `BraveAvatarToolbarButton`) marks a private window when its name contains a private word in any position, in more languages (Vietnamese "Ẩn danh" among them).
  - Badge names are searched in the whole window, not only its first toolbar; matches inside web page content are ignored.
  - Titles also count with the tag between the page and the browser name ("... - [InPrivate] - Microsoft Edge"), with Firefox's "Private Browsing", and with Edge's zero-width character.
  - A "not private" answer for a window is checked again as soon as its title changes, and kept 10 s instead of 30 s.

## Checked

- `br-agent` tests (3 new, 2 updated to the new queue and warning rules) and clippy (`-D warnings`): pass.
- Main PC, unsigned test build of the agent and worker over the hotfix1 install (2026-12-03, 3 minutes of synthetic speech through the speakers, three screens): 36 screen reads (average 1.4 s, at most 2.6 s) and 87 transcriptions (average 1.4 s) went through, and no `replay text unchecked` line was logged. With hotfix1 the warning came on within two minutes of the same test.
- Private windows, main PC: a live run of the detector on every visible Chromium-based window found a Brave Nightly private window (opened for the test, closed after) private in 51 ms, and the normal Brave window and five Electron apps not private (20 to 66 ms each). Guardrail tests: 3 new.
- Main PC, signed hotfix installer (2026-12-03, silent install over the test build): installed agent and worker match the signed layout, both started (install check passed). 3 minutes of synthetic speech, then 10 more minutes with the three screens running: 425 screen reads (average 0.9 s, at most 4.4 s), 66 transcriptions (average 1.4 s), and no `replay text unchecked` line. Speech that arrived while Whisper loaded filled the 8-segment queue once, as before.
- Not checked with the signed build: private-window detection (the signed agent does not log guard decisions; the same detector code passed the live check above).
