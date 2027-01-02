---
about: when pictures are taken, size, format
full: 687003d6b220
---
Pictures (keyframes) only when screen changes. Settings > Capture & Search > Screen capture.

## When a picture is taken
- `capture.enabled` "Capture the screen": default on. Replay has own switch.
- `capture.intervalMs` "Time between captures (seconds)": default 2, 0.5 to 60. Stored in ms: 2000, 500 to 60000.
- `capture.eventTriggers` "Capture on events": default on. App switch, end of scrolling, typing pause.
- `capture.dirtyMinPercent` "Minimum change (%)": default 15, 0 to 100. Changed text counts more.
- `capture.dhashThreshold` "Change of the whole layout (0 to 32)": default 6, 0 to 32, 0 = off. Keeps layout changes below minimum change.
- `capture.monitors` "Monitors": check box per monitor. Stored as numbers; empty (default) = all. Unchecked monitor stays out after unplug and return. While one is away, all boxes checked = later monitors not added; reset the setting for that.
- `capture.pauseOnFullscreen` "Pause in full-screen apps": default on.
- `capture.ignoreWallpaper` "Ignore moving wallpapers": default on. Movement on bare desktop (Wallpaper Engine, Lively) saves no picture; window changes do. New desktop icon alone not noticed; off = desktop counts.

## How it is stored
- `capture.maxWidth` "Largest picture width (px)": default 1280, 640 to 3840. Wider: small text readable and redactable, more space and time. Processor busy: stored at 75 % of that, small colored text can blur; text is read before that, search unaffected.
- `keyframes.enabled` "Keep the pictures": default on. Off: pictures deleted after reading; results show time, app, title.
- `keyframes.format` "Picture format": `avif` (default, smallest), `webp`, `jxl`, `jpeg`. Stored pictures keep theirs.
- `keyframes.quality` "Picture quality (30 to 95)": default 75, 30 to 95.

## A yellow border
Drawn by some Windows versions. BetterRecall avoids the method causing it when Windows does not allow switching it off.
