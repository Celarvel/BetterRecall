---
about: when pictures are taken, size, format
full: c756a40b9ffb
---
Pictures (keyframes) only when screen changes. Settings > Capture & Search > Screen capture, Keyframes.

## When a picture is taken
- `capture.enabled` "Capture keyframes": default on. Replay has own switch.
- `capture.intervalMs` "Keyframe interval (ms)": default 2000, 500 to 60000.
- `capture.eventTriggers` "Capture on events": default on. App switch, end of scrolling, typing pause.
- `capture.dirtyMinPercent` "Minimum change (%)": default 15, 0 to 100. Changed text counts more.
- `capture.dhashThreshold` "Change threshold": default 6, 0 to 32, 0 = off. Keeps layout changes below minimum change.
- `capture.monitors` "Monitors": numbers; empty (default) = all.
- `capture.pauseOnFullscreen` "Pause in full-screen apps": default on.
- `capture.ignoreWallpaper` "Ignore moving wallpapers": default on. Movement on bare desktop (Wallpaper Engine, Lively) saves no picture; window changes do. New desktop icon alone not noticed; off = desktop counts.

## How it is stored
- `capture.maxWidth` "Keyframe width (px)": default 1280, 640 to 3840. Wider: small text readable and redactable, more space and time. Processor busy: stored at 75 % of that, small colored text can blur; text is read before that, search unaffected.
- `keyframes.enabled` "Keep keyframe images": default on. Off: pictures deleted after reading; results show time, app, title.
- `keyframes.format` "Image format": `avif` (default, smallest), `webp`, `jxl`, `jpeg`. Stored pictures keep theirs.
- `keyframes.quality` "Image quality": default 75, 30 to 95.
- `keyframes.thumbCacheMb` "Preview cache (MB)": default 64, 8 to 1024. Memory only.

## A yellow border
Drawn by some Windows versions. BetterRecall avoids the method causing it when Windows does not allow switching it off.
