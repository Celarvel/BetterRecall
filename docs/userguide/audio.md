---
title: Speech and sound
group: Capture and search
order: 420
summary: Turn what is said into text you can search.
asks: write down what they say in my video calls | the transcript is full of wrong words | it understands the wrong language when I talk | record only my voice, not the PC sound | is it legal to record a call
settings: audio
keys: audio.system, audio.mic, audio.language, audio.maxSegmentS, audio.whisperModel
related: privacy, search, models
---
Both kinds are off until you turn them on. Speech is turned into text on this PC. Audio is not part of BetterRecall Lite and needs the speech models.

- **Transcribe system audio**: what the PC plays, for example calls and videos.
- **Transcribe microphone**: what you say.
- **Language**: "auto", or a code such as en, vi or ja. A fixed language helps when automatic detection is wrong.
- **Maximum segment (seconds)**: how long a piece of speech can be before it is turned into text.
- **Speech model**: larger models make fewer mistakes and need more time. Automatic uses the large model, and a smaller one with the preset Throttled. You choose it under Settings > Inference & Performance > Models.

Other people in a call are recorded as text too. Ask them first. In many places the law asks for that.

The sound of excluded apps is left out. When BetterRecall is paused or locked for 10 seconds, it closes the microphone, so Windows no longer shows it as in use.

If the PC is too slow, parts of the sound are dropped, and the settings say so. Use a smaller speech model then.
