# BetterRecall patches to gpui_ce_windows 0.3.0

This folder is gpui_ce_windows 0.3.0 from crates.io (commit "chore(vendor): gpui_ce_windows 0.3.0 ..."), wired in with `[patch.crates-io]` in `rust/Cargo.toml`. `git diff` against that commit shows every change. Drop the folder and the patch entry once upstream fixes the issue below.

## 1. The vsync thread rests while no window is on screen (0.8.0)

Files: `src/vsync.rs` (`window_moved`, `wait_for_window`), `src/platform.rs` (`begin_vsync_thread`), `src/events.rs` (`handle_msg`).

Symptom: with every window hidden in the tray, the process woke at the refresh rate of the monitor.

Cause: the vsync thread waits for the compositor and invalidates every window in a loop, also when all of them are hidden or minimized.

Fix: after a round without a window on screen the thread waits for `WM_WINDOWPOSCHANGED` of any window, at most one second, so a lost graphics device and the stop flag are still noticed.
