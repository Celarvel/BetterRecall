---
title: Notifications
group: Every day
order: 180
summary: Choose which Windows notifications BetterRecall may send.
asks: too many messages in the corner of the screen | don't disturb me while I watch a film | #capture it told me that new screens were dropped | #fallbacks what does this fallback message mean | turn off only one kind of message
settings: notifications
keys: notifications.muted, notifications.quietFullscreen, notifications.show.capturePaused, notifications.show.captureStalled, notifications.show.replaySaved, notifications.show.replayFailed, notifications.show.privacy, notifications.show.ocrDropped, notifications.show.fallbackOcr, notifications.show.fallbackWhisper, notifications.show.fallbackDevice, notifications.show.fallbackOther, notifications.show.hardware, notifications.show.recallGate, notifications.show.bypassHint, notifications.show.panic, notifications.show.securityUpdate, notifications.show.modelUpdate, notifications.show.updateAvailable, notifications.show.updateInstalled, notifications.show.updateFailed
related: troubleshooting, bypass, home
---
Each kind of notification has its own switch. Turning one off stops only the Windows notification. Banners in the window and the state on Home still show the event.

**Quiet during full screen** holds notifications while a game, video or presentation fills the screen. Afterwards one notification says how many were held.

## Capture

- **Capture paused**: the drive is almost full or the storage limit is reached.
- **Screen capture stopped**: Windows gives BetterRecall no pictures of the screen.
- **New screens dropped**: text recognition keeps failing, so new screens are not saved.
- **Replay saved** and **Replay not saved**: the result when you save an instant replay.

## Fallbacks

These tell you that something keeps failing and a second way is in use.

- **Fallback: text recognition**: Windows reads the text instead of BetterRecall OCR.
- **Fallback: speech to text**: the speech model does not load, so sound is not turned into text.
- **Fallback: graphics device**: an AI model moved to another device.
- **Fallback: other**: another part runs on a fallback.
- **AI models and hardware**: the AI models need more than this PC may give them, or an update set your device choices to Automatic.

## Privacy and security

- **Privacy restored or changed**: a privacy setting was changed outside BetterRecall and put back, or protection was lowered.
- **Panic**: what the panic key did.
- **A program asks often**: you approved the same program 5 times in a minute. The notification offers to block it, or to allow it for 5 minutes.
- **Security update**: an update that replaces a withdrawn signing key is downloading on a metered connection.
- **New AI models**: an automatic update downloads new AI models.
- **Update available**: there is a new version. It appears once after each start of BetterRecall.
- **Update installed**: a new version was installed and is recording again.
- **Update failed**: a new version could not be installed, or it does not record. It appears once for each version. The About page always shows the last result.
- **Recall Gate**: messages from your rules, and rules that were blocked or restored.
