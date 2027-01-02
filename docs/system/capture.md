# Capture

Capture turns what is on the screens into stored images with text.

## What it does

BetterRecall looks at the screens every 2 seconds and after a change of window or typing. It keeps a picture only if something changed. Pictures are saved small, 1,280 pixels wide by default. Capture pauses by itself on battery, in full-screen games, when Windows is locked and when the disk is nearly full. The user can pause it from the tray for 15 minutes, for an hour or until further notice.

## How it works

1. A timer (`capture.intervalMs`) and events ask for a picture. A change of the window counts after 600 ms, typing after a short break.
2. The picture is compared with the last one in tiles. Changes in text count five times as much as other changes. Timer pictures need a change of 15 percent (`capture.dirtyMinPercent`), event pictures almost none.
3. The window in front and all visible windows are checked. The check is repeated right before the copy.
4. Per screen only the newest picture waits. An older one that was not processed yet is replaced.
5. The worker reads the text. If that takes too long, the picture waits in memory for at most 3 minutes and is tried again.
6. Private values are covered, then the image is encoded. In the mode Normal, encoding may use about 1 percent of the processor over 10 seconds.
7. Image and text are stored, and the copy in memory is overwritten.

The screens are copied with DXGI Desktop Duplication. If that fails on a PC, Windows Graphics Capture takes over, but only when Windows allows it without the yellow border. BetterRecall never captures with that border.

### Pauses

Several causes can pause capture at the same time. Each ends on its own.

| Cause | Pauses |
|---|---|
| No consent yet, key locked or lost, database error | Everything |
| Lock, panic | Capture, replay and sound |
| User, script, AI client | Capture, replay and sound, until the time is over or someone resumes |
| Full screen | Images and indexing |
| Storage, battery | Images |

## Features

### Agent process

| Feature | Code entry point | Notes |
|---|---|---|
| Pauses side by side | `rust/crates/br-agent/src/host/agent_state.rs`, `PauseController::new` | One place decides who paused what: user, scripts, AI client, timer, panic, storage, full screen, battery. |

### Capture

| Feature | Code entry point | Notes |
|---|---|---|
| Capture service | `rust/crates/br-agent/src/capture/capture_service.rs`, `CaptureService::start` | One loop per screen. Rebuilds after display, session and driver changes and reports stalls. |
| DXGI Desktop Duplication | `rust/crates/br-agent/src/capture/output_capture.rs`, `OutputCapture::start` | DXGI Desktop Duplication on the graphics card that drives the screen, with typed error recovery. |
| Borderless WGC fallback | `rust/crates/br-agent/src/capture/wgc_capture.rs`, `WgcCapture::start` | Windows Graphics Capture is the fallback when Desktop Duplication fails, for example on PCs with two graphics chips. It never runs with the yellow border. Desktop Duplication is tried again after 10 minutes, later up to every 160 minutes. The app shows nothing about it (up to 0.7.1: a banner and a notification); the log names the reason once per start. |
| WGC borderless consent | `rust/crates/br-agent/src/capture/wgc_borderless.rs`, `BorderlessGate::evaluate` | Reads the Windows privacy setting for borderless screenshots before the fallback may start. |
| Excluded window holds capture hint | `rust/crates/br-agent/src/capture/capture_service.rs`, `CaptureService::exclusion_holds_all` | Tells the user that an excluded window keeps captures from being saved. The message has no app name. |
| Monitor selection & IDs | `rust/crates/br-agent/src/capture/monitor_selection.rs`, `MonitorSelection::resolve` | `capture.monitors` stays with the same screens after they are unplugged and connected again. Unchecked screens are kept by identity too (lines starting with `excluded` in `capture-monitors.txt`), so a returning one is not captured. The status field `monitorChoice` reports the setting, what is captured and whether an unchecked screen is away. |
| GPU device cache | `rust/crates/br-agent/src/capture/gpu_devices.rs`, `GpuDevices::adapter_candidates` | Orders the graphics cards and drops a card that Windows removed. |
| HDR-to-SDR & rotated scaler | `rust/crates/br-agent/src/capture/video_scaler.rs`, `VideoScaler::run` | Turns HDR and rotated screens into normal upright images on the graphics card. |
| Tile change score | `rust/crates/br-agent/src/capture/change_map.rs`, `ChangeMap::compute` | Compares the screen in tiles. Changes in text count 5 times. |
| Moving wallpapers | `rust/crates/br-agent/src/capture/desktop.rs`, `DesktopCells::new` | `capture.ignoreWallpaper`: parts of the screen that no window covers are left out of the change score, the picture hash and the check before a picture is taken. Windows are listed from the top until the desktop (`WindowInspector::windows_over_desktop`); if the desktop is not found, everything counts. A part counts again as soon as a window opens, moves or closes there. Text checks for the replay are not affected. |
| Smart capture policy | `rust/crates/br-agent/src/capture/change_map.rs`, `CapturePolicy::decide` | Keeps window switches and large changes. Skips screens that did not change enough (`capture.dhashThreshold`, `capture.dirtyMinPercent`). |
| Behind-queue duplicate drop | `rust/crates/br-agent/src/capture/change_map.rs`, `CapturePolicy::drop_while_behind` | Drops captures with little change while indexing is behind. |
| Perceptual dHash dedup | `rust/crates/br-agent/src/capture/dhash.rs`, `DedupFilter::decide` | Skips nearly identical images of the same window. |
| Keyframe OCR & redaction | `rust/crates/br-agent/src/capture/keyframe_pipeline.rs`, `KeyframePipeline::post` | The path of one capture: text recognition, redaction, encoding, encrypted store. A failed store or encode is asked again after 30 seconds. |
| CPU-budgeted encode governor | `rust/crates/br-agent/src/capture/encode_governor.rs`, `EncodeGovernor::next_job` | Limits the processor time for images over 10 seconds and 60 seconds. Under load it encodes faster, makes images wait or drops them. |
| Keyframe encoder | `rust/crates/br-agent/src/capture/keyframe_encoder.rs`, `KeyframeEncoder::encode` | Encodes the redacted image as AVIF, JPEG XL, WebP or JPEG (`keyframes.format`, `keyframes.quality`). |
| Native image codec bridge | `rust/crates/br-agent/src/capture/image_codec.rs`, `ImageCodec::encode_bgra` | Loads the image libraries that are part of the install folder. |
| Thumbnail RAM LRU cache | `rust/crates/br-agent/src/thumbs/mod.rs`, `AgentThumbnailer::new` | Small pictures stay in memory only (`keyframes.thumbCacheMb`) and are erased on lock and after 10 idle minutes. |

### Scheduling and link to the worker

| Feature | Code entry point | Notes |
|---|---|---|
| Full-screen game pause | `rust/crates/br-agent/src/scheduling/governance.rs`, `SystemProbe::notification` | `capture.pauseOnFullscreen`: no images and no indexing in full-screen games and presentations. The replay goes on if `replay.duringFullscreen` is on. |
| Borderless full-screen detector | `rust/crates/br-agent/src/scheduling/fullscreen.rs`, `foreground_fullscreen_pid` | Recognises a window without a title bar that covers the whole screen. |

## Settings

See `capture.*` and `keyframes.*` in [settings](settings.md).

## Known limits

- Small text can be lost in a picture that is 1,280 pixels wide. A larger `capture.maxWidth` helps and costs more processor time and space.
- While an excluded window is visible on every screen, nothing is saved. Home and the status bar say so.
- Without permission for borderless screenshots, PCs on which Desktop Duplication fails cannot capture. A banner leads to the Windows setting.
