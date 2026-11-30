// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::ffi::c_void;
use std::mem::size_of;

use std::path::PathBuf;

use gpui::{App, DisplayId, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect,
    HWND_NOTOPMOST, HWND_TOPMOST, SPI_GETCLIENTAREAANIMATION, SW_SHOWNORMAL, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, WDA_EXCLUDEFROMCAPTURE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU,
};

/// Extract the Win32 `HWND` from a GPUI `Window` via `HasWindowHandle`.
pub fn hwnd_from_window(window: &Window) -> Option<HWND> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(HWND(win32.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

/// Find the GPUI `DisplayId` of the monitor currently under the mouse cursor.
pub fn display_for_cursor(cx: &App) -> Option<DisplayId> {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return None;
    }

    let displays = cx.displays();
    if displays.is_empty() {
        return None;
    }

    // Match by Win32 HMONITOR handle directly (GPUI WindowsDisplay encodes HMONITOR as DisplayId),
    // avoiding physical-vs-logical coordinate mixing on mixed-DPI setups.
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    if !hmon.is_invalid() {
        let target_id = hmon.0 as u64;
        if let Some(d) = displays.iter().find(|d| u64::from(d.id()) == target_id) {
            return Some(d.id());
        }
    }

    displays.first().map(|d| d.id())
}

/// Hide the launcher window from Alt-Tab and the taskbar by setting `WS_EX_TOOLWINDOW`
/// and clearing `WS_EX_APPWINDOW`, strip `WS_SYSMENU`/`WS_MAXIMIZEBOX`/`WS_MINIMIZEBOX`
/// so Windows DWM does not paint a ToolWindow red `[x]` caption button on top of Mica,
/// and apply Windows 11 rounded corners (`DWMWCP_ROUND`).
pub fn configure_launcher_hwnd(hwnd: HWND) {
    unsafe {
        let mut frame_changed = false;

        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip_mask = (WS_SYSMENU.0 | WS_MAXIMIZEBOX.0 | WS_MINIMIZEBOX.0) as isize;
        let new_style = style & !strip_mask;
        if new_style != style {
            SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);
            frame_changed = true;
        }

        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_ex_style =
            (ex_style | (WS_EX_TOOLWINDOW.0 as isize)) & !(WS_EX_APPWINDOW.0 as isize);
        if new_ex_style != ex_style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex_style);
            frame_changed = true;
        }

        if frame_changed {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const _) as *const c_void,
            size_of::<u32>() as u32,
        );
    }
}

/// Set `HWND_TOPMOST` or `HWND_NOTOPMOST` on the launcher without showing it prematurely.
pub fn set_launcher_topmost(hwnd: HWND, topmost: bool) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST }),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Size the launcher to `client_width_dip × client_height_dip` (client DIPs) and position it
/// on the monitor under the mouse cursor: centered horizontally, 1/3 down vertically
/// (matches `WindowHelpers.CenterOnCursorMonitor`).
pub fn center_launcher_on_cursor_monitor(
    hwnd: HWND,
    client_width_dip: f32,
    client_height_dip: f32,
    scale: f32,
) {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return;
        }
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if hmon.is_invalid() {
            return;
        }
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return;
        }
        let work = mi.rcWork;
        let work_w = (work.right - work.left).max(100);
        let work_h = (work.bottom - work.top).max(100);

        // Account for any non-client border so client canvas matches WinUI (1204×732 DIPs).
        let mut wr = RECT::default();
        let mut cr = RECT::default();
        let (nc_w, nc_h) = if GetWindowRect(hwnd, &mut wr).is_ok()
            && GetClientRect(hwnd, &mut cr).is_ok()
        {
            (
                ((wr.right - wr.left) - (cr.right - cr.left)).max(0),
                ((wr.bottom - wr.top) - (cr.bottom - cr.top)).max(0),
            )
        } else {
            (0, 0)
        };

        let s = if scale > 0.0 { scale } else { 1.0 };
        let w = ((client_width_dip * s).round() as i32 + nc_w).min(work_w - 32);
        let h = ((client_height_dip * s).round() as i32 + nc_h).min(work_h - 32);
        let x = work.left + (work_w - w) / 2;
        let y = work.top + (work_h - h) / 3;
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Apply `WDA_EXCLUDEFROMCAPTURE` unless `capturable` is true (clears exclusion when `capturable`).
/// Called before the window's first show so no frame can be captured, and when
/// `security.exclude_own_windows` changes at runtime.
pub fn apply_display_affinity(hwnd: HWND, capturable: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowDisplayAffinity, IsWindowVisible};
    let affinity = if capturable {
        windows::Win32::UI::WindowsAndMessaging::WINDOW_DISPLAY_AFFINITY(0)
    } else {
        WDA_EXCLUDEFROMCAPTURE
    };
    unsafe {
        let mut old = 0u32;
        let had = GetWindowDisplayAffinity(hwnd, &mut old).is_ok();
        let _ = SetWindowDisplayAffinity(hwnd, affinity);
        // GPUI draws through DirectComposition (WS_EX_NOREDIRECTIONBITMAP). Clearing
        // WDA_EXCLUDEFROMCAPTURE on a shown window leaves it black in screen captures until DWM
        // rebuilds its visual, so rebuild it now (hotfix1).
        if capturable && had && old != 0 && IsWindowVisible(hwnd).as_bool() {
            refresh_capture_visual(hwnd);
        }
    }
}

/// Makes DWM rebuild a shown window's composition visual after its display affinity changed:
/// hide and show it again, keeping it in front if it was.
fn refresh_capture_visual(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, SW_HIDE, SW_SHOW, SW_SHOWNA,
    };
    unsafe {
        let was_foreground = GetForegroundWindow() == hwnd;
        let _ = ShowWindow(hwnd, SW_HIDE);
        let _ = ShowWindow(hwnd, if was_foreground { SW_SHOW } else { SW_SHOWNA });
        if was_foreground {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// Directory containing the current `br-ui` executable (`AppContext.BaseDirectory` parity).
pub fn current_exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Show a window that GPUI created hidden (`show: false`) and bring it to the foreground.
///
/// GPUI keeps the placement of a hidden-created window and `Window::set_visible(true)` only
/// re-applies that placement, which leaves the window hidden (checkpoint 5b sandbox run). The
/// display affinity must be applied before this call so the first frame is excluded too.
pub fn show_hwnd(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// A shell known folder (follows a moved or OneDrive-redirected folder); `None` when the shell
/// has no such folder or it does not exist.
fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
    unsafe {
        let pwstr = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let path = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const c_void));
        path.map(PathBuf::from).filter(|p| p.is_dir())
    }
}

/// The user's Pictures folder from the shell (`FOLDERID_Pictures`); `None` when missing.
pub fn pictures_dir() -> Option<PathBuf> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_Pictures)
}

/// The user's Downloads folder from the shell (`FOLDERID_Downloads`); `None` when missing.
pub fn downloads_dir() -> Option<PathBuf> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_Downloads)
}

/// Start folder of the Timeline "Save as" dialog: Pictures, else Downloads (A5), else the profile
/// folder, else the system drive root. Never an empty path (sweep 9 review 8: an empty folder can
/// make the save dialog fail to open). The dialog only starts there; nothing is written silently.
pub fn save_dialog_dir() -> PathBuf {
    let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    first_existing_dir([pictures_dir(), downloads_dir(), profile]).unwrap_or_else(|| {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
        PathBuf::from(format!("{drive}\\"))
    })
}

/// First candidate that is a non-empty path to an existing directory.
pub(crate) fn first_existing_dir<I>(candidates: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = Option<PathBuf>>,
{
    candidates
        .into_iter()
        .flatten()
        .find(|p| !p.as_os_str().is_empty() && p.is_dir())
}

/// Query Windows "Animation effects" (`SPI_GETCLIENTAREAANIMATION`).
pub fn client_area_animation_enabled() -> bool {
    let mut enabled: i32 = 1;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut i32 as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    if ok { enabled != 0 } else { true }
}

/// Return current process working set in MiB via `GetProcessMemoryInfo`.
pub fn working_set_mb() -> f64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    }
    .is_ok();
    if ok {
        pmc.WorkingSetSize as f64 / (1024.0 * 1024.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_existing_dir_skips_missing_and_empty() {
        let real = std::env::temp_dir();
        let missing = real.join("br-sweep9-no-such-folder-g4");
        assert_eq!(
            Some(real.clone()),
            first_existing_dir([None, Some(PathBuf::new()), Some(missing.clone()), Some(real.clone())])
        );
        assert_eq!(None, first_existing_dir([None, Some(missing)]));
    }

    #[test]
    fn save_dialog_dir_is_never_empty() {
        assert!(!save_dialog_dir().as_os_str().is_empty());
    }
}
