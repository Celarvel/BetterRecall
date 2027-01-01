---
title: Screen capture
group: Capture and search
order: 410
summary: When BetterRecall takes a picture of the screen, and how it is stored.
asks: it takes too many pictures | my animated wallpaper fills the history | the pictures are blurry and I can't read them | #a-yellow-border why is there a coloured line around my monitor | record only one of my two monitors | it should not record while I play a game | does it film my screen all day
settings: capture, keyframes
keys: capture.enabled, capture.intervalMs, capture.monitors, capture.maxWidth, capture.dhashThreshold, capture.dirtyMinPercent, capture.eventTriggers, capture.pauseOnFullscreen, capture.ignoreWallpaper, keyframes.enabled, keyframes.format, keyframes.quality, keyframes.thumbCacheMb
related: privacy, storage, performance, text-recognition
---
BetterRecall does not film all day. It takes single pictures, called keyframes, when something on the screen changes. A still screen is not saved again and again.

## When a picture is taken

- **Capture keyframes**: turns this on or off. Instant replay has its own switch.
- **Keyframe interval (ms)**: the time between pictures while the screen changes. The default is 2000, which is 2 seconds.
- **Capture on events**: also takes a picture when you switch the app, stop scrolling or pause typing.
- **Minimum change (%)**: a picture at the interval is kept only when at least this much of the screen changed. Changed text counts more.
- **Change threshold**: keeps a picture when the layout as a whole changed, even below the minimum change. 0 turns this off.
- **Monitors**: the numbers of the monitors to capture. Empty means all.
- **Pause in full-screen apps**: takes no pictures while a game or presentation fills the screen. A picture taken just before that is still read and saved.
- **Ignore moving wallpapers**: with a moving wallpaper, movement on the desktop alone does not save a new picture. Changes in a window still do. The saved picture shows the wallpaper as it was. A new icon on the desktop alone is not noticed either; turn this off if that matters to you.

## How it is stored

- **Keyframe width (px)**: pictures are made smaller to this width. The default is 1280. Wider pictures make small text easier to read and to hide, but they need more space and more time. When the processor is busy, pictures are saved at 75 % of that size to save power, and small colored text can then be blurred. The text itself is read from the full picture, so search still finds it.
- **Keep keyframe images**: when off, pictures are deleted after they were read. Older results then show only time, app and title.
- **Image format**: AVIF is the smallest. Pictures already stored keep their format.
- **Image quality**: 75 by default. Higher needs more space.
- **Preview cache (MB)**: memory for small previews. It is never written to the drive.

## A yellow border

Some Windows versions draw a yellow border around a screen that is being captured. BetterRecall avoids the method that causes it when Windows does not allow it to switch the border off.
