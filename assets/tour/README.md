# Installer feature tour

Shown on the installer's Progress page while models download (plan 0.4.2 item 3).
`Scripts/build_installer.py` copies this folder (without this README) into the payload as `tour/`.

- `tour.json`: version 1, `slideMs` (2000-30000), slides in order. Each slide: `id`, `title` (max 60
  chars), `text` (max 240), `image` (a `.gif` file name in this folder), `alt` (screen-reader text).
- GIFs: recorded from the mock UI on demo content, full frames (ffmpeg `-gifflags -offsetting-transdiff`),
  10 fps, at most 12 s, about 480 x 270. All assets together stay under 6 MB (the build fails above).
- A slide whose GIF is missing shows its text only. Windows "Animation effects" off shows the first frame.
