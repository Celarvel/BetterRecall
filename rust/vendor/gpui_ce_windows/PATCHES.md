# BetterRecall patches to gpui_ce_windows 0.3.0

This folder is gpui_ce_windows 0.3.0 from crates.io (commit "chore(vendor): gpui_ce_windows 0.3.0 ..."), wired in with `[patch.crates-io]` in `rust/Cargo.toml`. `git diff` against that commit shows every change. Drop the folder and the patch entry once upstream fixes the issue below.

## 1. No window when the first graphics adapter fails (0.7.1)

Files: `src/directx_devices.rs` (`first_usable`, `create`, `recreate`, `retry_after_removal`, `next_after`), `src/platform.rs` (`open_window`, `change_adapter`, `attach_gpu`, `handle_gpu_device_lost`), `src/window.rs` (`RendererCreationError`, `params` by reference).

Symptom: "BetterRecall could not start its window because the graphics driver failed", although the PC has a second adapter or could draw in software.

Cause: the device was created on the first adapter that accepts `D3D11CreateDevice`. When the swap chain, the pipelines or DirectComposition then failed on it, the window was given up. An error while listing the adapters ended the start as well.

Fix: when the renderer of the first window cannot be created, the adapter is marked as unusable (by LUID, until the process ends; the list travels with the devices) and the window is opened again on the next adapter, at the end on WARP (`EnumWarpAdapter`). The vsync thread is started again, because it watches the device it was started with for a device loss. The list of adapters is only read further when one fails, so a working first adapter costs nothing extra. If the device was removed meanwhile (a driver restart), the same adapter gets one more try after 350 ms before it is marked. After a device loss the devices are created in five attempts, unusable adapters and software drawing skipped (Windows lists "Microsoft Basic Render Driver" as its last adapter), then once more with software drawing allowed; before, software could already be taken at the first attempt.

Not covered: failures after the renderer of the first window exists (resize, first `Present`), windows opened later, and a window whose renderer cannot be made again after a device loss, which still panics.

The module logs one line per created device ("using <adapter> (Direct3D <level>)") and one per failed adapter, target `gpui_ce_windows::directx_devices`; br-ui writes them to its log.

Tests: `directx_devices::tests`. The tests of the published crate need `gpui-ce-fonts` and the `test-support` feature, which are not here, so `cargo test -p gpui_ce_windows` does not compile; to run these three, switch the other `#[cfg(test)]` modules off in a scratch copy.

## 2. Pictures of a window that is never shown (tests only, 0.7.1)

Files: `src/headless.rs`, one `mod` line in `src/gpui_windows.rs`, both behind the feature `test-support`.

`renderer` and `text_system` give gpui's `HeadlessAppContext` the real Direct3D renderer and DirectWrite text, so a test can compare pictures of the window. Release builds do not have the feature.
