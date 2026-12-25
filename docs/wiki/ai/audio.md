---
about: speech to text, microphone, model
full: 75fd6b90722c
---
Default off. On this PC. Not in Lite. Needs speech models. Settings > Capture & Search > Audio.
- `audio.system` "Transcribe system audio": what the PC plays. Default off.
- `audio.mic` "Transcribe microphone": default off.
- `audio.language` "Language": `auto` (default) or code such as `en`, `vi`, `ja`. Fix it when detection is wrong.
- `audio.maxSegmentS` "Maximum segment (seconds)": default 30, 5 to 30.
- `audio.whisperModel` "Speech model": `auto` (default, benchmark), `large-v3-turbo` (822 MB), `small` (about 250 MB), `base` (about 80 MB). Larger: fewer mistakes, slower.

Other people in calls are recorded as text too: ask them, law may require it. Excluded apps' sound left out. Paused or locked 10 seconds: microphone closed. PC too slow: sound dropped, settings say so; use smaller model.
