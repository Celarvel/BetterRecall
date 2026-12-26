# BetterRecall patches to gpui_ce_windows 0.3.0

This folder is gpui_ce_windows 0.3.0 from crates.io (commit "chore(vendor): gpui_ce_windows 0.3.0 ..."), wired in with `[patch.crates-io]` in `rust/Cargo.toml`. `git diff` against that commit shows every change. Drop the folder and the patch entry once upstream fixes the issues below.

## 1. No window when the first graphics adapter fails (0.7.1)

Files: `src/directx_devices.rs` (`first_usable`, `create`, `recreate`, `retry_after_removal`, `next_after`), `src/platform.rs` (`open_window`, `change_adapter`, `attach_gpu`, `handle_gpu_device_lost`), `src/window.rs` (`RendererCreationError`, `params` by reference).

Symptom: "BetterRecall could not start its window because the graphics driver failed", although the PC has a second adapter or could draw in software.

Cause: the device was created on the first adapter that accepts `D3D11CreateDevice`. When the swap chain, the pipelines or DirectComposition then failed on it, the window was given up. An error while listing the adapters ended the start as well.

Fix: when the renderer of the first window cannot be created, the adapter is marked as unusable (by LUID, until the process ends; the list travels with the devices) and the window is opened again on the next adapter, at the end on WARP (`EnumWarpAdapter`). The vsync thread is started again, because it watches the device it was started with for a device loss. The list of adapters is only read further when one fails, so a working first adapter costs nothing extra. If the device was removed meanwhile (a driver restart), the same adapter gets one more try after 350 ms before it is marked. After a device loss the devices are created in five attempts, unusable adapters and software drawing skipped (Windows lists "Microsoft Basic Render Driver" as its last adapter), then once more with software drawing allowed; before, software could already be taken at the first attempt.

Not covered: failures after the renderer of the first window exists (resize, first `Present`), windows opened later, and a window whose renderer cannot be made again after a device loss, which still panics.

The module logs one line per created device ("using <adapter> (Direct3D <level>)") and one per failed adapter, target `gpui_ce_windows::directx_devices`; br-ui writes them to its log.

Tests: `directx_devices::tests`. The tests of the published crate need `gpui-ce-fonts` and the `test-support` feature, which are not here, so `cargo test -p gpui_ce_windows` does not compile; to run these three, switch the other `#[cfg(test)]` modules off in a scratch copy.

## 2. The vsync thread rests while no window is on screen (0.8.0)

Files: `src/vsync.rs` (`window_moved`, `wait_for_window`), `src/platform.rs` (`begin_vsync_thread`), `src/events.rs` (`handle_msg`).

Symptom: with every window hidden in the tray, the process woke at the refresh rate of the monitor.

Cause: the vsync thread waits for the compositor and invalidates every window in a loop, also when all of them are hidden or minimized.

Fix: after a round without a window on screen the thread waits for `WM_WINDOWPOSCHANGED` of any window, at most one second, so a lost graphics device and the stop flag are still noticed. The messages are counted and each vsync thread remembers the last count it saw: patch 1 starts a new thread when it changes the adapter, and the old one, which may still be waiting, must not use up the signal meant for the new one.

## 3. A driver restart does not end the process (0.8.0)

Files: `src/platform.rs` (`connect_initially`, `begin_vsync_thread`, `handle_gpu_device_lost`), `src/events.rs` (`handle_device_lost`), `src/directx_renderer.rs` (`disable_direct_composition`), `src/directx_devices.rs` (`DEVICE_LOST_FAILED`).

Symptom: opening the window during the seconds of a graphics driver restart ended the process without a message.

Cause: three panics. The start panicked when no device could be created, the vsync thread when the devices could not be created again, and a window when its renderer failed five times within half a second. A failed try also forgot that the window uses DirectComposition, so the next try used the wrong kind of swap chain.

Fix: the start tries for about five seconds and then goes on without devices, so `open_window` returns an error and the app shows its message. A failed recovery is tried again every second until it works. The renderer keeps whether it uses DirectComposition.

## 4. Pictures of a window that is never shown (tests only, 0.7.1)

Files: `src/headless.rs`, one `mod` line in `src/gpui_windows.rs`, both behind the feature `test-support`.

`renderer` and `text_system` give gpui's `HeadlessAppContext` the real Direct3D renderer and DirectWrite text, so a test can compare pictures of the window. Release builds do not have the feature.
