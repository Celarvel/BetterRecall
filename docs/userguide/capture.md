---
title: Screen capture
group: Capture and search
order: 410
summary: When BetterRecall takes a picture of the screen, and how it is stored.
asks: it takes too many pictures | my animated wallpaper fills the history | the pictures are blurry and I can't read them | #a-yellow-border why is there a coloured line around my monitor | record only one of my two monitors | it should not record while I play a game | does it film my screen all day
settings: capture
keys: capture.enabled, capture.intervalMs, capture.monitors, capture.maxWidth, capture.dhashThreshold, capture.dirtyMinPercent, capture.eventTriggers, capture.pauseOnFullscreen, capture.ignoreWallpaper, keyframes.enabled, keyframes.format, keyframes.quality
related: privacy, storage, performance, text-recognition
---
BetterRecall does not film all day. It takes single pictures when something on the screen changes. A still screen is not saved again and again.

## When a picture is taken

- **Capture the screen**: turns this on or off. Instant replay has its own switch.
- **Time between captures (seconds)**: how often a picture is taken while the screen changes. The default is 2. Half seconds work too.
- **Capture on events**: also takes a picture when you switch the app, stop scrolling or pause typing.
- **Minimum change (%)** (under Advanced): at each interval, a picture is kept only when at least this much of the screen changed. Changed text counts five times. Pictures from **Capture on events** do not need it.
- **Change of the whole layout (0 to 32)** (under Advanced): also keeps a picture when the layout changed this much, even below the minimum change. 0 turns this off.
- **Monitors**: a check box for each monitor. Pictures are taken of the checked ones. With all of them checked, a monitor you connect later is captured too. A monitor you uncheck stays out, also after it was unplugged and connected again. While an unchecked monitor is away, a new monitor is not captured until you check it.
- **Pause in full-screen apps**: takes no pictures while a game or presentation fills the screen. A picture taken just before that is still read and saved.
- **Ignore moving wallpapers** (under Advanced): with a moving wallpaper, movement on the desktop alone does not save a new picture. Changes in a window still do. The saved picture shows the wallpaper as it was. A new icon on the desktop alone is not noticed either; turn this off if that matters to you.

## How it is stored

- **Largest picture width (px)** (under Advanced): pictures are made smaller to this width. The default is 1280. Wider pictures make small text easier to read and to hide, but they need more space and more time. When the processor is busy, pictures are saved at 75 % of that size to save power, and small colored text can then be blurred. The text itself is read from the full picture, so search still finds it.
- **Keep the pictures**: when off, pictures are deleted after they were read. Older results then show only time, app and title.
- **Picture format** (under Advanced): AVIF is the smallest. Pictures already stored keep their format.
- **Picture quality (30 to 95)** (under Advanced): 75 by default. Higher needs more space.

## A yellow border

Some Windows versions draw a yellow border around a screen that is being captured. BetterRecall avoids the method that causes it when Windows does not allow it to switch the border off.
