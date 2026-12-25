---
about: switches per kind, quiet in full screen
full: 4ae375584032
---
Settings > Appearance & Behavior > Notifications. One switch per kind. Off stops only the Windows notification; banners and Home still show it. Stored: ids of switched-off kinds in `notifications.muted` (default empty).

`notifications.quietFullscreen` "Quiet during full screen": default on. Holds notifications during full-screen game, video, presentation; afterwards one says how many.

## Capture
- `notifications.show.capturePaused`: default on. Drive almost full or storage limit reached.
- `notifications.show.captureStalled`: default on. Windows gives no screen pictures.
- `notifications.show.ocrDropped`: default on. Text recognition keeps failing, new screens not saved.
- `notifications.show.replaySaved`: default on. Replay saved.
- `notifications.show.replayFailed`: default on. Replay not saved.

## Fallbacks
- `notifications.show.fallbackCapture`: default on. Other Windows capture method.
- `notifications.show.fallbackOcr`: default on. Windows text recognition instead of BetterRecall OCR.
- `notifications.show.fallbackWhisper`: default on. Speech model does not load, no speech to text.
- `notifications.show.fallbackDevice`: default on. AI model moved to other device.
- `notifications.show.fallbackOther`: default on. Another part.

## Privacy and security
- `notifications.show.privacy`: default on. Privacy setting changed outside BetterRecall and put back, or protection lowered.
- `notifications.show.panic`: default on. What the panic key did.
- `notifications.show.bypassHint`: default on. Same program approved 5 times in a minute; offers block, or allow for 5 minutes.
- `notifications.show.securityUpdate`: default on. Update replacing a withdrawn signing key downloads on metered connection.
- `notifications.show.modelUpdate`: default on. Automatic update downloads new AI models.
- `notifications.show.updateAvailable`: default on. New version waits; once per start.
- `notifications.show.recallGate`: default on. Messages from rules, rules blocked or restored.
