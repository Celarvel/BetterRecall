# Replays and audio

A replay is the video of the last minutes, and transcripts make speech searchable.

## What it does

BetterRecall keeps the last 2 minutes of the screens and the PC sound in memory. A shortcut (Ctrl+Alt+R) saves them as an encrypted clip. Until then nothing of the video is on the disk. Saved clips play in the app and can be exported as MP4. Speech from the PC or the microphone can be turned into searchable text. Both kinds of speech recording are off by default. Replays and speech are part of Full only.

## How it works

**Video.** The screens are put together and encoded on the graphics card. Before the encoding, black boxes cover excluded windows, password boxes, private text and every screen that was not read yet. The encoded video goes into a ring in locked memory. When it is full, the oldest part is dropped. In the modes up to Normal the rings use at most 256 MB.

**Text checks.** Every 5 seconds (`replay.sampleSeconds`) a picture is read to refresh the boxes. Slow PCs get longer steps. With `replay.searchable` the text is stored with a saved clip.

**Saving.** The video is written as MP4 without encoding it again and encrypted in blocks. A lock or a delete stops the save.

**Sound.** One recording of the PC sound serves replay and transcripts. BetterRecall's own sound is left out. The replay is silent while an excluded app is in front or can be heard.

**Transcripts.**

1. Speech is split at 2 seconds of silence or after 30 seconds.
2. Silent parts are dropped. A small model checks for speech.
3. Whisper turns speech into text. Repeated phrases without sense are removed.
4. Private values are removed and the text is stored with the app that made the sound. The sound itself is not stored.

Speech that was heard before a pause or a lock is still transcribed and saved. Only a panic and a deletion clear it.

## Features

### Replay

| Feature | Code entry point | Notes |
|---|---|---|
| Instant replay engine | `rust/crates/br-agent/src/replay/replay_engine.rs`, `ReplayEngine::start` | Keeps the last `replay.seconds` seconds per screen in memory only. Panic and deletes clear it. |
| Replay encoding pipeline | `rust/crates/br-agent/src/replay/replay_pipeline.rs`, `ReplayPipeline::create` | Draws and encodes on the graphics card of the screen. Every encoder starts with a black picture. Since 0.8.0 the video of an unplugged screen stays for the replay length. |
| Monitor-GPU D3D11 compositor | `rust/crates/br-agent/src/replay/gpu_composite.rs`, `GpuComposite::new` | Puts the screens, the black boxes and the mouse pointer into one picture on the graphics card. |
| Cursor overlay | `rust/crates/br-agent/src/replay/cursor_overlay.rs`, `CursorPainter::draw` | Draws the mouse pointer, also for pointers that invert colours. |
| Replay encoder factory | `rust/crates/br-agent/src/replay/video_encoders.rs`, `EncoderFactory::create` | `replay.encoder`: AV1, HEVC or H.264 with hardware encoders first. `auto` prefers a format that Windows can play. |
| Intel oneVPL AV1 encoder | `rust/crates/br-agent/src/replay/vpl_av1_encoder.rs`, `VplAv1Encoder::create` | AV1 on Intel graphics through `libvpl.dll`. |
| Media Foundation video encoder | `rust/crates/br-agent/src/replay/mf_video_encoder.rs`, `MfVideoEncoder::create` | HEVC and H.264 through Windows Media Foundation. |
| Encoder stall watchdog | `rust/crates/br-agent/src/replay/encoder_watchdog.rs`, `EncoderWatchdog::check` | Rebuilds an encoder that stops sending data, with growing waits. |
| Memory-locked packet ring | `rust/crates/br-agent/src/replay/packet_ring.rs`, `PacketRing::write` | Memory for the encoded video and sound. It is locked so that Windows does not write it to disk. |
| Fragmented MP4 writer | `rust/crates/br-agent/src/replay/fmp4_writer.rs`, `Fmp4Writer::write` | Writes the video and sound as MP4 without encoding them again. |
| Encrypted replay library & export | `rust/crates/br-agent/src/replay/replay_library.rs`, `ReplayLibrary::write_clip` | Saved replays are encrypted. An export writes a normal MP4 through a `.partial` file. |
| Replay text-mask sampler | `rust/crates/br-agent/src/replay/replay_sampler.rs`, `ReplaySampler::add` | Reads the screen text in regular steps to refresh the black boxes and to make replays searchable (`replay.searchable`, `replay.sampleSeconds`). |

### Sound

| Feature | Code entry point | Notes |
|---|---|---|
| WASAPI loopback & mic capture | `rust/crates/br-agent/src/audio/wasapi.rs`, `WasapiCapture::start` | Records what the PC plays, without BetterRecall's own sound, and the microphone. Recovers when a device is removed. |
| System loopback hub | `rust/crates/br-agent/src/audio/audio_services.rs`, `LoopbackHub::subscribe` | One recording of the PC sound serves replay and transcripts. It closes 10 seconds after a pause or lock. |
| Per-app audio session meter | `rust/crates/br-agent/src/audio/session_meter.rs`, `SessionMeter::start` | Finds out which app makes sound. Excluded apps are neither transcribed nor recorded, also in the background. |
| Replay AAC encoder | `rust/crates/br-agent/src/audio/aac_encoder.rs`, `AacEncoder::push` | Encodes the replay sound as AAC and skips long silence. |
| Silence in the replay file | `rust/crates/br-agent/src/replay/fmp4_writer.rs`, `fill_silence` | Fills quiet parts with silent sound, so that players do not jump over them. |
| Speech segmenter & resampler | `rust/crates/br-agent/src/audio/speech_segmenter.rs`, `SpeechSegmenter::push` | Splits speech after 2 seconds of silence or after `audio.maxSegmentS` seconds. |
| Guard-split speech transcriber | `rust/crates/br-agent/src/audio/audio_services.rs`, `Transcriber::run` | Leaves out the time of excluded and private windows, lets the worker transcribe, redacts the text and stores it. Silent parts are not sent to the model. |
| Filter for repeated speech text | `rust/crates/br-agent/src/audio/audio_services.rs`, `Transcriber::collapse_loops` | Removes text that the speech model repeats without reason. |
| Audio loss tracker | `rust/crates/br-agent/src/audio/audio_services.rs`, `AudioLossWindow::dropping_next` | Counts lost sound and raises the warning `audio-dropping`. |

### Window program: start and platform

| Feature | Code entry point | Notes |
|---|---|---|
| Hardware NV12 replay player | `rust/crates/br-ui/src/platform/video.rs`, `MediaPlayer::open` | Plays replays in the app with the video hardware. Names the missing extension when Windows has no decoder. |
| Playback from memory | `rust/crates/br-ui/src/platform/clip.rs`, `Parts` | Since 0.8.0. The player asks the agent for the parts it needs (`replay read`, up to 1 MiB each). It keeps at most 12 and wipes them when it closes, stops or locks. No unencrypted file is written. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Replays browser & player | `rust/crates/br-ui/src/views/replays.rs`, `ReplaysView::new` | List, "Play" in the app, "Export video", delete. |

## Settings

See `replay.*` and `audio.*` in [settings](settings.md).

## Known limits

- New private text can be visible in the replay until the next text check has read it. This takes a few seconds, on a slow PC up to a minute. After several slow reads in a row it can take up to 2 minutes. While a read needs longer than that, or waits for an older one that is late, the replay is black.
- The whole picture is black while Alt+Tab, Task View, Snap Assist or a taskbar preview is open and an excluded window exists.
- Some older programs have a main window that belongs to a hidden window. When such an excluded window is hidden, the picture does not go fully black for half a second. The window itself stays masked.
- While an excluded app is visible, that screen is not read, so its replay stays black until the app is closed or minimised.
- An app that has just started to play sound is checked first. The replay is silent for that moment.
