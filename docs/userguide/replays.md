---
title: Instant replay
group: Every day
order: 150
summary: Keep the last minutes of the screen in memory and save them when you need them.
asks: save what just happened on my screen | #settings-for-recording the replay is too short | #watch-and-export send a replay to a friend | the replay has no sound | #private-text-in-replays the replay is black at the beginning | #settings-for-saved-replays where are my replay files
pages: replays, player
settings: replay
keys: replay.enabled, replay.seconds, replay.fps, replay.layout, replay.resolution, replay.scalePercent, replay.encoder, replay.encoderAdapter, replay.bitrateKbps, replay.audio, replay.duringFullscreen, replay.encryptExports, replay.exportDir, replay.searchable, replay.sampleSeconds
related: shortcuts, redaction, storage, troubleshooting
---
While instant replay is on, the last minutes of your screen and the sound of the PC are kept in memory. Nothing is written to the drive until you save. Press Ctrl+Alt+R, or select "Save replay now" on the Replays page. Instant replay is not part of BetterRecall Lite.

## Watch and export

Saved replays are on the Replays page. "Play" opens them in BetterRecall and writes no file: the video is decrypted in memory only. Locking BetterRecall stops it. In the player, Space starts and stops, the arrow keys jump 5 seconds, M mutes and F fills the window.

"Export video" writes an MP4 file that is not encrypted to a place you choose. Anyone who can open that folder can watch it. Delete the copy when you are done.

If the player says that Windows has no decoder, install the HEVC or AV1 video extension from the Microsoft Store, or export the replay and open it in another video app.

Before version 0.8.0, playing a replay also wrote such an unencrypted copy. Look for files named `BetterRecall-` with a date in the folder you picked then, usually Videos, and delete the ones you don't need.

## Private text in replays

Look through a replay before you share it. BetterRecall blacks out private text in a replay after it has read the screen. Text that has just appeared stays readable until then. This takes a few seconds, on a slow PC up to a minute.

After a start, or when a monitor is connected, the replay stays black until the screen has been read. If an excluded app is open on that screen, it stays black until you close or minimize the app. At other times only the windows of excluded apps are black. The whole picture is also black for half a second when one of them is minimized or comes back, and as long as Alt+Tab, Task View or a taskbar preview is open.

## Settings for recording

- **Instant replay**: turns it on or off. It is on by default in the full edition.
- **Replay length (seconds)**: 15 to 600 seconds. The default is 120. Longer needs more memory.
- **Replay frame rate** (under Advanced): 30 frames per second by default. More makes smoother video and needs more memory and graphics power.
- **Layout**: all monitors in one video (default, needs the least), or one video per monitor at full quality.
- **Resolution**: the height of the video. A video is never made larger than the screen.
- **Replay size (%)**: used when Resolution is "Scale by percent".
- **Encoder**: the video format. Automatic tries AV1, then HEVC, then H.264.
- **Encoder graphics adapter**: which graphics card makes the video. Automatic uses the one your monitors are connected to.
- **Bitrate per encoded video (kbps)**: higher looks better and needs more memory. The default is 6000.
- **Record sound in replays**: records what the PC plays. The sound of excluded apps is muted.
- **Keep recording in full-screen apps**: on by default, so games are recorded.

## Settings for saved replays

- **Encrypt saved replays**: on by default. When off, replays are written as normal MP4 files that anyone with access to the folder can watch.
- **Folder for unencrypted replays**: used only when encryption is off.
- **Search saved replays**: adds a frame every few seconds to the search, so a result can open the replay at that moment.
- **Seconds between replay frames**: smaller finds more moments and uses more space.

Saved replays don't count toward the storage limit and stay until you delete them.
