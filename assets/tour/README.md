# Installer feature tour

Shown on the installer's Progress page while models download (plan 0.4.2 item 3).
`Scripts/build_installer.py` copies this folder (without this README) into the payload as `tour/`.

- `tour.json`: version 1, `slideMs` (2000-30000), slides in order. Each slide: `id`, `title` (max 60
  chars), `text` (max 240), `image` (a `.gif` file name in this folder), `alt` (screen-reader text), and
  optional `editions` (`full`, `lite`; without it the slide is for both). Without `image` and `alt` the
  slide shows only its text. A slide must be true for every edition it is shown in: text and GIF.
- GIFs (plan 0.4.4 item 5): recorded in Windows Sandbox from the real app on demo content, with the
  mouse pointer and camera pans or zooms where they help. 5 to 7 s each, full frames (ffmpeg
  `-gifflags -offsetting-transdiff`), 10 fps, about 480 x 270. All assets together stay under 6 MB (the
  build fails above).
- Each GIF plays twice, then the next slide starts; there are no Back and Next buttons. A slide whose GIF
  is missing shows its text only for `slideMs`. Windows "Animation effects" off shows the first frame
  for `slideMs`.
- Only major or most-used features get a slide.
