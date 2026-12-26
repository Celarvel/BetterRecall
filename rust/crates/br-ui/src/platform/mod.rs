// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

#[cfg(windows)]
pub mod audio;
#[cfg(windows)]
pub mod clip;
#[cfg(windows)]
pub mod clipboard;
pub mod dev_mode;
#[cfg(windows)]
pub mod events;
pub mod file_dialog;
pub mod hotkey_probe;
#[cfg(windows)]
pub mod shell;
#[cfg(windows)]
pub mod update_dot;
#[cfg(windows)]
pub mod video;
#[cfg(windows)]
pub mod window;

pub use file_dialog::claim_file_dialog;
#[cfg(windows)]
pub use window::{
    apply_display_affinity, exclude_before_hide, center_launcher_on_cursor_monitor, clamp_hwnd_to_work_area, clamp_initial_size_on_cursor_monitor, client_area_animation_enabled, set_window_transitions,
    configure_launcher_hwnd, current_exe_dir, display_for_cursor, foreground_is_own_process, hwnd_from_window, own_window_shown,
    own_foreground_window, lower_own_topmost, TopmostLowered, documents_dir, downloads_dir, save_dialog_dir, videos_dir, schedule_hover_check, set_dark_frame, set_dark_frame_all, set_launcher_topmost, show_error_box, show_hwnd, show_main_hwnd, sync_layout_size, note_main_maximized, editor_maximized_saved, note_editor_maximized, working_set_mb,
};
