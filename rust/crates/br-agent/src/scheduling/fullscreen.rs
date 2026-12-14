// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Foreground full-screen window, exclusive or borderless: no title bar and covers its whole monitor.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, WS_CAPTION,
};

const SHELL_CLASSES: [&str; 4] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];

pub fn covers(window: RECT, monitor: RECT) -> bool {
    window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}

pub fn is_fullscreen(class: &str, style: u32, covers_monitor: bool) -> bool {
    covers_monitor
        && style & WS_CAPTION.0 != WS_CAPTION.0
        && !SHELL_CLASSES.iter().any(|c| c.eq_ignore_ascii_case(class))
}

pub fn foreground_fullscreen_pid() -> Option<u32> {
    // SAFETY: GetForegroundWindow has no pointer preconditions.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    // SAFETY: IsWindowVisible and IsIconic validate hwnd and return false for a closed window.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
        return None;
    }
    let mut window = RECT::default();
    // SAFETY: window is a valid writable RECT for the call.
    unsafe { GetWindowRect(hwnd, &mut window) }.ok()?;
    // SAFETY: MonitorFromWindow takes a window handle and flags with no pointer preconditions.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: monitor is a valid monitor handle and info has cbSize set for MONITORINFO.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return None;
    }
    // SAFETY: GetWindowLongW reads a style value of hwnd with no pointer preconditions.
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    let mut buf = [0u16; 128];
    // SAFETY: buf is a valid writable UTF-16 buffer whose length is passed by the slice.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    let class = String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0)]);
    if !is_fullscreen(&class, style, covers(window, info.rcMonitor)) {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: pid is a valid writable u32 for the call.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    (pid != 0 && pid != std::process::id()).then_some(pid)
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::{WS_MAXIMIZE, WS_POPUP, WS_VISIBLE};

    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn borderless_window_covering_the_monitor_is_full_screen() {
        let _why = br_testwhy::why!("documented: borderless no-caption foreground window covering the monitor triggers fullscreen pause (959103c, agents.md 3.2)");
        let mon = r(1920, 0, 3840, 1080);
        let popup = (WS_POPUP | WS_VISIBLE).0;
        assert!(is_fullscreen("UnrealWindow", popup, covers(r(1920, 0, 3840, 1080), mon)));
        assert!(is_fullscreen("Chrome_WidgetWin_1", popup, covers(r(1912, -8, 3848, 1088), mon)));
    }

    #[test]
    fn captioned_partial_and_shell_windows_are_not_full_screen() {
        let _why = br_testwhy::why!("documented: captioned, partial, and shell desktop windows must not trigger borderless fullscreen pause (959103c, agents.md 3.2)");
        let mon = r(0, 0, 1920, 1080);
        let maximized = (WS_CAPTION | WS_MAXIMIZE | WS_VISIBLE).0;
        assert!(!is_fullscreen("Notepad", maximized, covers(r(-8, -8, 1928, 1088), mon)));
        let popup = (WS_POPUP | WS_VISIBLE).0;
        assert!(!is_fullscreen("UnrealWindow", popup, covers(r(0, 0, 1920, 1040), mon)));
        assert!(!is_fullscreen("WorkerW", popup, covers(r(0, 0, 1920, 1080), mon)));
        assert!(!is_fullscreen("progman", popup, covers(r(0, 0, 1920, 1080), mon)));
    }
}
