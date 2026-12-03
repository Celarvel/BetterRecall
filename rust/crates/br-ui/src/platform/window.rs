// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::ffi::c_void;
use std::mem::size_of;

use std::path::PathBuf;

use gpui::{App, DisplayId, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect,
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
        // Sweep 12 V16: the measured non-client size is not the same on every show (21 px more
        // on some), which moved the window by a third of it (7 px). Size first, then place it
        // from the size the window really has.
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            w,
            h,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE,
        );
        let (w, h) = if GetWindowRect(hwnd, &mut wr).is_ok() {
            (wr.right - wr.left, wr.bottom - wr.top)
        } else {
            (w, h)
        };
        let (x, y) = launcher_origin(work.left, work.top, work_w, work_h, w, h);
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
        );
    }
}

/// Launcher top-left on the work area: centred horizontally, a third of the way down.
pub fn launcher_origin(
    work_left: i32,
    work_top: i32,
    work_w: i32,
    work_h: i32,
    w: i32,
    h: i32,
) -> (i32, i32) {
    (work_left + (work_w - w) / 2, work_top + (work_h - h) / 3)
}

/// Wanted capture state per window (`true` = capturable), applied when the window is shown.
static WANTED_CAPTURABLE: std::sync::Mutex<Vec<(isize, bool)>> = std::sync::Mutex::new(Vec::new());

fn set_wanted(hwnd: HWND, capturable: bool) {
    let mut w = WANTED_CAPTURABLE.lock().unwrap_or_else(|e| e.into_inner());
    let key = hwnd.0 as isize;
    match w.iter_mut().find(|(h, _)| *h == key) {
        Some(e) => e.1 = capturable,
        None => w.push((key, capturable)),
    }
}

fn wanted(hwnd: HWND) -> bool {
    let w = WANTED_CAPTURABLE.lock().unwrap_or_else(|e| e.into_inner());
    w.iter().find(|(h, _)| *h == hwnd.0 as isize).is_some_and(|e| e.1)
}

fn set_affinity(hwnd: HWND, capturable: bool, tag: &str) {
    let affinity = if capturable {
        windows::Win32::UI::WindowsAndMessaging::WINDOW_DISPLAY_AFFINITY(0)
    } else {
        WDA_EXCLUDEFROMCAPTURE
    };
    let r = unsafe { SetWindowDisplayAffinity(hwnd, affinity) };
    if let Ok(path) = std::env::var("BR_UI_AFFINITY_LOG") {
        use std::io::Write;
        let vis = unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd).as_bool() };
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{} {tag} hwnd={:?} capturable={capturable} visible={vis} ok={}",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0),
                hwnd.0, r.is_ok());
        }
    }
}

/// Records whether a window may be captured (`security.excludeOwnWindows` off) and applies it.
///
/// A hidden window always stays excluded: GPUI draws through DirectComposition
/// (`WS_EX_NOREDIRECTIONBITMAP`), and a hidden launcher whose exclusion was cleared showed up as a
/// black 1204x732 box in screen shares and screenshots (0.4.2-Prerelease, still in hotfix1). So
/// the exclusion is only cleared on a shown window, or by [`show_hwnd`] right before it shows one.
pub fn apply_display_affinity(hwnd: HWND, capturable: bool) {
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    set_wanted(hwnd, capturable);
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    set_affinity(hwnd, capturable && visible, "apply");
}

/// Show count per window, bumped by every [`show_hwnd`] of that window, so a hide's helper thread
/// stops once that same window is shown again (sweep 10 L9: it must never exclude a window that
/// is visible and capturable). Per window: with one global count, showing the main window for
/// consent right after the launcher's start-up hide stopped the launcher's thread before its
/// `after_hide`, and the hidden launcher sat at affinity none (sweep 12 Dc13).
static SHOW_GENERATION: std::sync::Mutex<Vec<(isize, u64)>> = std::sync::Mutex::new(Vec::new());

fn show_generation(key: isize) -> u64 {
    let g = SHOW_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
    g.iter().find(|(h, _)| *h == key).map_or(0, |e| e.1)
}

fn bump_show_generation(key: isize) {
    let mut g = SHOW_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
    match g.iter_mut().find(|(h, _)| *h == key) {
        Some(e) => e.1 += 1,
        None => g.push((key, 1)),
    }
}

/// Call before a window is hidden: excludes it from capture while it is still shown, so the
/// hidden window can never appear in a capture.
pub fn exclude_before_hide(hwnd: HWND) {
    set_affinity(hwnd, false, "before_hide");
    let raw = hwnd.0 as isize;
    let generation = show_generation(raw);
    // GPUI hides with ShowWindowAsync(SW_HIDE) on a task, and the hide drops the window's
    // affinity back to none (sandbox trace, 2026-11-30). Set the exclusion again once it is hidden.
    std::thread::spawn(move || {
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        let hwnd = HWND(raw as *mut c_void);
        // Up to 10 s: a slow PC at start-up can take seconds to run GPUI's hide task.
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if show_generation(raw) != generation {
                return;
            }
            if !unsafe { IsWindowVisible(hwnd).as_bool() } {
                set_affinity(hwnd, false, "after_hide");
                return;
            }
        }
    });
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
/// display affinity must be applied before this call so the first frame is excluded too; a
/// window recorded as capturable has its exclusion cleared here, just before it shows.
pub fn show_hwnd(hwnd: HWND) {
    bump_show_generation(hwnd.0 as isize);
    if wanted(hwnd) {
        set_affinity(hwnd, true, "show");
    }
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

/// 0.4.3: turn Windows' own window open/close/show/hide animations on or off for `hwnd`
/// (`DWMWA_TRANSITIONS_FORCEDISABLED`). Windows still skips them when its Animation effects are off.
pub fn set_window_transitions(hwnd: HWND, enabled: bool) {
    let disabled: i32 = if enabled { 0 } else { 1 };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&disabled as *const i32) as *const c_void,
            size_of::<i32>() as u32,
        );
    }
}

/// Sweep 11 U1: dark or light window frame and Mica for `hwnd` (`DWMWA_USE_IMMERSIVE_DARK_MODE`).
/// GPUI sets it from the Windows app mode, so a Dark app theme on a light-mode PC got a light Mica
/// backdrop under light text. WinUI's backdrop follows the app's `RequestedTheme`.
pub fn set_dark_frame(hwnd: HWND, dark: bool) {
    let value: i32 = i32::from(dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&value as *const i32) as *const c_void,
            size_of::<i32>() as u32,
        );
    }
}

/// `set_dark_frame` on every top-level window of the UI thread (main window and search window, shown or
/// hidden). Runs from the theme code, which can be inside a window update where GPUI cannot reach that window.
pub fn set_dark_frame_all(dark: bool) {
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        set_dark_frame(hwnd, lparam.0 != 0);
        true.into()
    }
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(each), LPARAM(isize::from(dark)));
    }
}

/// 0.4.4: whether a BetterRecall window is still on screen: shown, not minimized, not cloaked,
/// larger than a helper window. Leaving BetterRecall (for the background relock) means closing
/// it to the tray or minimizing it, not switching to another program. Call on the UI thread: it
/// looks at this thread's top-level windows.
pub fn own_window_shown() -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        if shown_on_screen(hwnd) {
            // SAFETY: lparam points at `found` in `own_window_shown` for the whole enumeration.
            unsafe { *(lparam.0 as *mut bool) = true };
            return false.into();
        }
        true.into()
    }
    fn shown_on_screen(hwnd: HWND) -> bool {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return false;
            }
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast(),
                size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0
            {
                return false;
            }
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r).is_ok() && r.right - r.left > 64 && r.bottom - r.top > 64
        }
    }
    let mut found = false;
    unsafe {
        let _ = EnumThreadWindows(
            GetCurrentThreadId(),
            Some(each),
            LPARAM(&mut found as *mut bool as isize),
        );
    }
    found
}

/// Sweep 12 Dc2: whether the foreground window belongs to this process (a common file dialog
/// BetterRecall opened is in-process; it must not count as leaving BetterRecall).
/// 0.4.4: the foreground window when it is one of ours, as a raw handle.
/// 0.4.4 hotfix2: this process's always-on-top windows, lowered to normal while a Windows Hello
/// prompt is up and raised again when the guard drops. The prompt is an ordinary window of another
/// process, so the search window ("Search always on top") stayed above it whatever owned it
/// (main PC: the prompt opened behind BetterRecall).
pub struct TopmostLowered(Vec<isize>);

/// Lowers every visible always-on-top top-level window of this process; see [`TopmostLowered`].
pub fn lower_own_topmost() -> TopmostLowered {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, WS_EX_TOPMOST,
    };
    use windows::core::BOOL;

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lparam.0 as *mut (u32, Vec<isize>)) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == out.0 && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
            if ex & WS_EX_TOPMOST.0 != 0 {
                out.1.push(hwnd.0 as isize);
            }
        }
        BOOL(1)
    }

    let mut acc: (u32, Vec<isize>) = (unsafe { GetCurrentProcessId() }, Vec::new());
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut acc as *mut _ as isize));
    }
    for &h in &acc.1 {
        set_launcher_topmost(HWND(h as *mut c_void), false);
    }
    TopmostLowered(acc.1)
}

impl Drop for TopmostLowered {
    fn drop(&mut self) {
        for &h in &self.0 {
            set_launcher_topmost(HWND(h as *mut c_void), true);
        }
    }
}

pub fn own_foreground_window() -> Option<isize> {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        (pid != 0 && pid == GetCurrentProcessId()).then_some(fg.0 as isize)
    }
}

pub fn foreground_is_own_process() -> bool {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        pid != 0 && pid == GetCurrentProcessId()
    }
}

/// True when the pointer is over `hwnd` (or one of its children) and nothing covers it there.
fn pointer_over(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, IsWindowVisible, WindowFromPoint};
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return true;
        }
        let under = WindowFromPoint(pt);
        !under.is_invalid() && (under == hwnd || GetAncestor(under, GA_ROOT) == hwnd)
    }
}

/// Whether GPUI's last pointer position lies inside the window (its hover state is live).
pub(crate) fn hover_is_stale(pointer_inside: bool, pointer_over_window: bool, dragging: bool) -> bool {
    pointer_inside && !pointer_over_window && !dragging
}

/// Sweep 11 U21/U12: Windows sends GPUI no pointer-exit event, so after the pointer left the window
/// (or the window was hidden under it) GPUI kept the last position and the hover colours stayed on.
/// Move GPUI's pointer off the window once when the real pointer is no longer over it.
pub fn clear_stale_hover(window: &mut Window, cx: &mut App) {
    let pos = window.mouse_position();
    let size = window.viewport_size();
    let inside = pos.x >= gpui::px(0.0)
        && pos.y >= gpui::px(0.0)
        && pos.x < size.width
        && pos.y < size.height;
    if !inside {
        return;
    }
    let Some(hwnd) = hwnd_from_window(window) else {
        return;
    };
    if !hover_is_stale(inside, pointer_over(hwnd), cx.has_active_drag()) {
        return;
    }
    let modifiers = window.modifiers();
    window.dispatch_event(
        gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
            position: gpui::point(gpui::px(-10_000.0), gpui::px(-10_000.0)),
            pressed_button: None,
            modifiers,
        }),
        cx,
    );
    window.refresh();
}

/// `clear_stale_hover` after the current update (safe from render and event handlers).
pub fn schedule_hover_check(window: &Window, cx: &mut App) {
    window.defer(cx, clear_stale_hover);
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
    fn show_generation_is_per_window() {
        // Fake keys, never real windows.
        let (launcher, main) = (0x7fff_0001_isize, 0x7fff_0002_isize);
        let launcher_gen = show_generation(launcher);
        bump_show_generation(main);
        assert_eq!(
            launcher_gen,
            show_generation(launcher),
            "showing another window must not stop the launcher's hide thread"
        );
        bump_show_generation(launcher);
        assert_ne!(launcher_gen, show_generation(launcher));
    }

    #[test]
    fn save_dialog_dir_is_never_empty() {
        assert!(!save_dialog_dir().as_os_str().is_empty());
    }
}

#[cfg(test)]
mod hover_tests {
    use super::hover_is_stale;

    #[test]
    fn stale_hover_only_when_pointer_left_and_no_drag() {
        assert!(hover_is_stale(true, false, false));
        assert!(!hover_is_stale(true, true, false));
        assert!(!hover_is_stale(true, false, true));
        assert!(!hover_is_stale(false, false, false));
    }
}
