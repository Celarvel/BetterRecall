---
about: last minutes in memory, save, watch, settings
full: ab0c88bc33e8
---
Last minutes of screen and PC sound kept in memory; nothing on drive until saved. Save: Ctrl+Alt+R, or "Save replay now" on Replays page. Not in Lite. Settings > Capture & Search > Instant replay.

## Watch and export
Player: Space play/pause, arrows 5 seconds, M mute, F fill. Decrypted in memory only, no file; locking stops it. "Export video" writes unencrypted MP4 where you choose: anyone with folder access can watch, delete it after. "No decoder" message: install HEVC or AV1 extension from Microsoft Store, or export. Before 0.8.0 playing left unencrypted `BetterRecall-<date>.mp4` in the chosen folder: delete.

## Private text in replays
- Text blacked out only after the screen was read. New text readable until then: a few seconds, on slow PC up to a minute. Check before sharing.
- After start or new monitor: black until screen read. Excluded app open there: black until closed or minimized. Otherwise only its windows are black. Whole picture black: half a second when one is minimized or comes back, and while Alt+Tab, Task View or a taskbar preview is open.

## Settings for recording
- `replay.enabled` "Instant replay": default on (full).
- `replay.seconds` "Replay length (seconds)": default 120, 15 to 600. Longer: more memory.
- `replay.fps` "Replay frame rate": default 30, 10 to 240. More: memory, graphics load.
- `replay.layout` "Layout": `composited` (default, one video, least load), `perMonitor`.
- `replay.resolution` "Resolution": `native` (default), `2160p` to `540p`, `scale`. Never enlarged.
- `replay.scalePercent` "Replay size (%)": default 100, 25 to 100. Only with `scale`.
- `replay.encoder` "Encoder": `auto` (default: AV1, then HEVC, then H.264), `av1`, `hevc`, `h264`.
- `replay.encoderAdapter` "Encoder graphics adapter": default `auto` = card with the monitors.
- `replay.bitrateKbps` "Bitrate per encoded video (kbps)": default 6000, 500 to 50000.
- `replay.audio` "Record sound in replays": default on. Excluded apps muted.
- `replay.duringFullscreen` "Keep recording in full-screen apps": default on.

## Settings for saved replays
- `replay.encryptExports` "Encrypt saved replays": default on. Off: plain MP4.
- `replay.exportDir` "Folder for unencrypted replays": default empty, only with encryption off.
- `replay.searchable` "Search saved replays": default on. Frames added to search.
- `replay.sampleSeconds` "Seconds between replay frames": default 5, 2 to 60. Smaller: more moments, more space.

Saved replays: outside storage limit, stay until deleted.
