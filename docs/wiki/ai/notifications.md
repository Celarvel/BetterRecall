---
about: switches per kind, quiet in full screen
full: 80da8972db3b
---
Settings > Appearance & Behavior > Notifications. One switch per kind, all on by default. Off stops only the Windows notification; banners and Home still show it. Stored: ids of switched-off kinds in `notifications.muted`.

`notifications.quietFullscreen` "Quiet during full screen": default on. Holds notifications during full-screen game, video, presentation; afterwards one says how many.

Switches (`notifications.show.<name>`):

## Capture
- `capturePaused`: drive almost full or storage limit reached.
- `captureStalled`: Windows gives no screen pictures.
- `ocrDropped`: text recognition keeps failing, new screens not saved.
- `replaySaved`, `replayFailed`: result of saving a replay.

## Fallbacks
- `fallbackCapture`: other Windows capture method.
- `fallbackOcr`: Windows text recognition instead of BetterRecall OCR.
- `fallbackWhisper`: speech model does not load, no speech to text.
- `fallbackDevice`: AI model moved to other device.
- `fallbackOther`: another part.

## Privacy and security
- `privacy`: privacy setting changed outside BetterRecall and put back, or protection lowered.
- `panic`: what the panic key did.
- `bypassHint`: same program approved 5 times in a minute; offers block, or allow for 5 minutes.
- `developerMode`: turned on or off.
- `securityUpdate`: update replacing a withdrawn signing key downloads on metered connection.
- `recallGate`: messages from rules, rules blocked or restored.
