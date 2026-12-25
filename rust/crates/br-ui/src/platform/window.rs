// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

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
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetCursorPos, GetWindowLongPtrW,
    GetWindowPlacement, GetWindowRect, HWND_NOTOPMOST, HWND_TOPMOST, MB_ICONERROR, MB_OK,
    MessageBoxW, SPI_GETCLIENTAREAANIMATION, SW_SHOWNORMAL, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, IsZoomed, SW_SHOW,
    SW_SHOWMAXIMIZED, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SetWindowPlacement, SetWindowPos, ShowWindow, SystemParametersInfoW, WDA_EXCLUDEFROMCAPTURE,
    WINDOWPLACEMENT, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU,
};

pub fn hwnd_from_window(window: &Window) -> Option<HWND> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(HWND(win32.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

pub fn display_for_cursor(cx: &App) -> Option<DisplayId> {
    let mut pt = POINT::default();
    // SAFETY: pt is a valid stack out-pointer for GetCursorPos.
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return None;
    }

    let displays = cx.displays();
    if displays.is_empty() {
        return None;
    }

    // SAFETY: MonitorFromPoint takes a plain POINT by value and returns an HMONITOR handle.
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    if !hmon.is_invalid() {
        let target_id = hmon.0 as u64;
        if let Some(d) = displays.iter().find(|d| u64::from(d.id()) == target_id) {
            return Some(d.id());
        }
    }

    displays.first().map(|d| d.id())
}

pub fn configure_launcher_hwnd(hwnd: HWND) {
    // SAFETY: hwnd is a live GPUI window handle on the UI thread, and pref has size sizeof(u32) for DwmSetWindowAttribute.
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

pub fn set_launcher_topmost(hwnd: HWND, topmost: bool) {
    // SAFETY: hwnd is a live window handle and SetWindowPos only updates its Z-order flag.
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

pub fn center_launcher_on_cursor_monitor(
    hwnd: HWND,
    client_width_dip: f32,
    client_height_dip: f32,
    scale: f32,
) {
    // SAFETY: hwnd is a live window handle on the UI thread, mi.cbSize matches sizeof(MONITORINFO), and all out-pointers are valid stack locals.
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

        let mut wr = RECT::default();
        let mut cr = RECT::default();
        let client_w_before = if GetClientRect(hwnd, &mut cr).is_ok() {
            cr.right - cr.left
        } else {
            0
        };
        let _ = SetWindowPos(
            hwnd,
            None,
            work.left,
            work.top,
            0,
            0,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
        );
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
        let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
        let s = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() && dpi_x > 0 {
            dpi_x as f32 / 96.0
        } else {
            moved_scale(s, client_w_before, cr.right - cr.left)
        };
        let w = ((client_width_dip * s).round() as i32 + nc_w).min(work_w - 32);
        let h = ((client_height_dip * s).round() as i32 + nc_h).min(work_h - 32);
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

fn moved_scale(scale: f32, client_w_before: i32, client_w_after: i32) -> f32 {
    if client_w_before > 0 && client_w_after > 0 && client_w_before != client_w_after {
        scale * client_w_after as f32 / client_w_before as f32
    } else {
        scale
    }
}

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

// PRIVACY: apply WDA_EXCLUDEFROMCAPTURE when not capturable so BetterRecall windows stay out of screen captures.
fn set_affinity(hwnd: HWND, capturable: bool, tag: &str) {
    let capturable = capturable && !SECRET_SHOWN.load(std::sync::atomic::Ordering::Acquire);
    let affinity = if capturable {
        windows::Win32::UI::WindowsAndMessaging::WINDOW_DISPLAY_AFFINITY(0)
    } else {
        WDA_EXCLUDEFROMCAPTURE
    };
    // SAFETY: hwnd is a live window owned by this process and affinity is a valid WINDOW_DISPLAY_AFFINITY value.
    let r = unsafe { SetWindowDisplayAffinity(hwnd, affinity) };
    if let Ok(path) = std::env::var("BR_UI_AFFINITY_LOG") {
        use std::io::Write;
        // SAFETY: hwnd is a window handle owned by this process; IsWindowVisible safely handles any HWND.
        let vis = unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd).as_bool() };
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{} {tag} hwnd={:?} capturable={capturable} visible={vis} ok={}",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0),
                hwnd.0, r.is_ok());
        }
    }
}

pub fn apply_display_affinity(hwnd: HWND, capturable: bool) {
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    set_wanted(hwnd, capturable);
    // SAFETY: hwnd is a live window handle owned by this process.
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    set_affinity(hwnd, capturable && visible, "apply");
}

static SECRET_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// PRIVACY: while a password can be read in a window it stays out of every recording, also where the user lets BetterRecall record its own windows.
pub fn hold_out_of_capture(hwnd: HWND, on: bool) {
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    SECRET_SHOWN.store(on, std::sync::atomic::Ordering::Release);
    // SAFETY: hwnd is a live window handle owned by this process.
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    set_affinity(hwnd, wanted(hwnd) && visible, "secret");
}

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

// PRIVACY: exclude the window from capture before and after hiding so a hidden window never becomes capturable.
pub fn exclude_before_hide(hwnd: HWND) {
    set_affinity(hwnd, false, "before_hide");
    let raw = hwnd.0 as isize;
    // LOCK: per-window show generation cancels this hide watcher if the window is shown again before it hides.
    let generation = show_generation(raw);
    std::thread::spawn(move || {
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        let hwnd = HWND(raw as *mut c_void);
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if show_generation(raw) != generation {
                return;
            }
            // SAFETY: IsWindowVisible is safe on any HWND and returns false if the window is hidden or destroyed.
            if !unsafe { IsWindowVisible(hwnd).as_bool() } {
                set_affinity(hwnd, false, "after_hide");
                return;
            }
        }
    });
}

pub fn current_exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn show_error_box(body: &str) {
    let title: Vec<u16> = "BetterRecall".encode_utf16().chain(Some(0)).collect();
    let body: Vec<u16> = body.encode_utf16().chain(Some(0)).collect();
    // SAFETY: body and title are NUL-terminated UTF-16 strings that outlive the modal MessageBoxW call.
    unsafe {
        let _ = MessageBoxW(
            None,
            windows::core::PCWSTR(body.as_ptr()),
            windows::core::PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

pub fn show_hwnd(hwnd: HWND) {
    show_hwnd_as(hwnd, false);
}

pub fn clamp_rect_to_work(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    work: RECT,
    margin: i32,
) -> Option<(i32, i32, i32, i32)> {
    let max_w = (work.right - work.left - 2 * margin).max(200);
    let max_h = (work.bottom - work.top - 2 * margin).max(200);
    let new_w = w.min(max_w);
    let new_h = h.min(max_h);
    let min_x = work.left + margin;
    let max_x = (work.right - margin - new_w).max(min_x);
    let min_y = work.top + margin;
    let max_y = (work.bottom - margin - new_h).max(min_y);
    let new_x = x.clamp(min_x, max_x);
    let new_y = y.clamp(min_y, max_y);
    if new_x == x && new_y == y && new_w == w && new_h == h {
        None
    } else {
        Some((new_x, new_y, new_w, new_h))
    }
}

pub fn clamp_initial_size_on_cursor_monitor(
    w: f32,
    h: f32,
    min_w: f32,
    min_h: f32,
) -> (f32, f32) {
    // SAFETY: pt and mi are valid stack out-structs; hmon comes from MonitorFromPoint and is checked before use.
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return (w, h);
        }
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if hmon.is_invalid() {
            return (w, h);
        }
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return (w, h);
        }
        let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
        let scale = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x > 0
        {
            dpi_x as f32 / 96.0
        } else {
            1.0
        };
        let work_w = (mi.rcWork.right - mi.rcWork.left) as f32 / scale;
        let work_h = (mi.rcWork.bottom - mi.rcWork.top) as f32 / scale;
        let max_w = (work_w - 24.0).max(min_w);
        let max_h = (work_h - 24.0).max(min_h);
        (w.min(max_w), h.min(max_h))
    }
}

pub fn clamp_hwnd_to_work_area(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    // SAFETY: hwnd is a live window handle owned by this UI thread; mi, wp and wr are valid stack structs.
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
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
        let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
        let scale = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x > 0
        {
            dpi_x as f32 / 96.0
        } else {
            1.0
        };
        let margin = (12.0 * scale).round() as i32;
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            let mut wp = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if GetWindowPlacement(hwnd, &mut wp).is_err() {
                return;
            }
            let dx = mi.rcWork.left - mi.rcMonitor.left;
            let dy = mi.rcWork.top - mi.rcMonitor.top;
            let rc = wp.rcNormalPosition;
            let sx = rc.left + dx;
            let sy = rc.top + dy;
            let sw = rc.right - rc.left;
            let sh = rc.bottom - rc.top;
            if let Some((nx, ny, nw, nh)) = clamp_rect_to_work(sx, sy, sw, sh, mi.rcWork, margin) {
                wp.rcNormalPosition = RECT {
                    left: nx - dx,
                    top: ny - dy,
                    right: nx - dx + nw,
                    bottom: ny - dy + nh,
                };
                let _ = SetWindowPlacement(hwnd, &wp);
            }
            return;
        }
        let mut wr = RECT::default();
        if GetWindowRect(hwnd, &mut wr).is_err() {
            return;
        }
        let w = wr.right - wr.left;
        let h = wr.bottom - wr.top;
        if let Some((nx, ny, nw, nh)) =
            clamp_rect_to_work(wr.left, wr.top, w, h, mi.rcWork, margin)
        {
            let _ = SetWindowPos(
                hwnd,
                None,
                nx,
                ny,
                nw,
                nh,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

pub fn sync_layout_size(window: &gpui::Window, cx: &mut gpui::App) {
    window.defer(cx, |window, cx| window.bounds_changed(cx));
}

pub fn show_main_hwnd(hwnd: HWND) {
    clamp_hwnd_to_work_area(hwnd);
    show_hwnd_as(hwnd, main_maximized_saved());
}

fn show_hwnd_as(hwnd: HWND, maximize: bool) {
    bump_show_generation(hwnd.0 as isize);
    if wanted(hwnd) {
        set_affinity(hwnd, true, "show");
    }
    // SAFETY: hwnd is a live window handle owned by this UI thread.
    unsafe {
        let cmd = if maximize {
            SW_SHOWMAXIMIZED
        } else if IsZoomed(hwnd).as_bool() {
            SW_SHOW
        } else {
            SW_SHOWNORMAL
        };
        let _ = ShowWindow(hwnd, cmd);
        let _ = SetForegroundWindow(hwnd);
    }
}

const UI_KEY: windows::core::PCWSTR = windows::core::w!("Software\\BetterRecall\\UI");
const TEST_UI_KEY: windows::core::PCWSTR = windows::core::w!("Software\\BetterRecallTests\\UI");
const MAIN_MAXIMIZED: windows::core::PCWSTR = windows::core::w!("MainMaximized");
const EDITOR_MAXIMIZED: windows::core::PCWSTR = windows::core::w!("EditorMaximized");
static MAIN_MAXIMIZED_LAST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
static EDITOR_MAXIMIZED_LAST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);

fn ui_key(home: &std::path::Path) -> windows::core::PCWSTR {
    if br_contracts::DataPaths::is_default_home(home) { UI_KEY } else { TEST_UI_KEY }
}

fn main_maximized_saved() -> bool {
    maximized_saved(MAIN_MAXIMIZED, &MAIN_MAXIMIZED_LAST)
}

pub fn editor_maximized_saved() -> bool {
    maximized_saved(EDITOR_MAXIMIZED, &EDITOR_MAXIMIZED_LAST)
}

fn maximized_saved(name: windows::core::PCWSTR, last: &std::sync::atomic::AtomicU8) -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut v: u32 = 0;
    let mut n = size_of::<u32>() as u32;
    // SAFETY: key and value names are static UTF-16 literals and v holds n writable bytes for a DWORD.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            ui_key(&br_contracts::DataPaths::home()),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut c_void),
            Some(&mut n),
        )
    };
    let on = r.is_ok() && v != 0;
    last.store(on as u8, std::sync::atomic::Ordering::Relaxed);
    on
}

pub fn note_main_maximized(hwnd: HWND) {
    note_maximized(hwnd, MAIN_MAXIMIZED, &MAIN_MAXIMIZED_LAST);
}

pub fn note_editor_maximized(hwnd: HWND) {
    note_maximized(hwnd, EDITOR_MAXIMIZED, &EDITOR_MAXIMIZED_LAST);
}

fn note_maximized(hwnd: HWND, name: windows::core::PCWSTR, last: &std::sync::atomic::AtomicU8) {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, RegSetKeyValueW};
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    // SAFETY: hwnd is a live window handle owned by this UI thread.
    let (iconic, visible, zoomed) = unsafe {
        (IsIconic(hwnd).as_bool(), IsWindowVisible(hwnd).as_bool(), IsZoomed(hwnd).as_bool())
    };
    if iconic || !visible {
        return;
    }
    let v = zoomed as u8;
    if last.swap(v, std::sync::atomic::Ordering::Relaxed) == v {
        return;
    }
    let data = (v as u32).to_le_bytes();
    // SAFETY: key and value names are static UTF-16 literals and data holds 4 readable bytes for the DWORD.
    let _ = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            ui_key(&br_contracts::DataPaths::home()),
            name,
            REG_DWORD.0,
            Some(data.as_ptr() as *const c_void),
            data.len() as u32,
        )
    };
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
    // SAFETY: id is a valid KNOWNFOLDERID GUID; SHGetKnownFolderPath returns a NUL-terminated UTF-16 buffer freed via CoTaskMemFree below.
    unsafe {
        let pwstr = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let path = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const c_void));
        path.map(PathBuf::from).filter(|p| p.is_dir())
    }
}

pub fn pictures_dir() -> Option<PathBuf> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_Pictures)
}

pub fn downloads_dir() -> Option<PathBuf> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_Downloads)
}

pub fn documents_dir() -> Option<PathBuf> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_Documents)
}

pub fn videos_dir() -> Option<PathBuf> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_Videos)
}

pub fn save_dialog_dir(preferred: Option<PathBuf>) -> PathBuf {
    let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    first_existing_dir([preferred, pictures_dir(), downloads_dir(), profile]).unwrap_or_else(|| {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
        PathBuf::from(format!("{drive}\\"))
    })
}

pub(crate) fn first_existing_dir<I>(candidates: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = Option<PathBuf>>,
{
    candidates
        .into_iter()
        .flatten()
        .find(|p| !p.as_os_str().is_empty() && p.is_dir())
}

pub fn set_window_transitions(hwnd: HWND, enabled: bool) {
    let disabled: i32 = if enabled { 0 } else { 1 };
    // SAFETY: hwnd is a live window handle and disabled has size sizeof(i32) matching DWMWA_TRANSITIONS_FORCEDISABLED.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&disabled as *const i32) as *const c_void,
            size_of::<i32>() as u32,
        );
    }
}

pub fn set_dark_frame(hwnd: HWND, dark: bool) {
    let value: i32 = i32::from(dark);
    // SAFETY: hwnd is a live window handle and value has size sizeof(i32) matching DWMWA_USE_IMMERSIVE_DARK_MODE.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&value as *const i32) as *const c_void,
            size_of::<i32>() as u32,
        );
    }
}

pub fn set_dark_frame_all(dark: bool) {
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        set_dark_frame(hwnd, lparam.0 != 0);
        true.into()
    }
    // SAFETY: EnumThreadWindows invokes each synchronously on this UI thread with a plain bool in lparam.
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(each), LPARAM(isize::from(dark)));
    }
}

pub fn own_window_shown() -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        if shown_on_screen(hwnd) {
            // SAFETY: lparam points to the live stack-allocated `found` bool in own_window_shown for this synchronous call.
            unsafe { *(lparam.0 as *mut bool) = true };
            return false.into();
        }
        true.into()
    }
    fn shown_on_screen(hwnd: HWND) -> bool {
        // SAFETY: hwnd is a live thread window from EnumThreadWindows; cloaked and r are valid stack out-pointers.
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
    // SAFETY: EnumThreadWindows invokes each synchronously on this thread while found remains alive on the stack.
    unsafe {
        let _ = EnumThreadWindows(
            GetCurrentThreadId(),
            Some(each),
            LPARAM(&mut found as *mut bool as isize),
        );
    }
    found
}

#[derive(Clone, Copy)]
struct HelloSaved {
    hwnd: isize,
    topmost: bool,
    rect: RECT,
}

pub struct TopmostLowered {
    saved: Vec<HelloSaved>,
    foreground: Option<isize>,
}

#[derive(Default)]
struct HelloScan {
    pid: u32,
    covered: bool,
    saved: Vec<HelloSaved>,
}

fn window_cloaked(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    let mut cloaked = 0u32;
    // SAFETY: hwnd is a window handle from EnumWindows and cloaked is a valid u32 stack out-pointer.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

fn own_live_window(hwnd: HWND, pid: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};
    let mut owner = 0u32;
    // SAFETY: IsWindow and GetWindowThreadProcessId accept any HWND value; owner is a valid stack out-pointer.
    unsafe {
        IsWindow(Some(hwnd)).as_bool() && {
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            owner == pid
        }
    }
}

pub fn lower_own_topmost() -> TopmostLowered {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsIconic, IsWindowVisible, WS_EX_TOPMOST,
    };
    use windows::core::BOOL;

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam points to the stack-allocated HelloScan in lower_own_topmost, live for this synchronous EnumWindows call.
        let out = unsafe { &mut *(lparam.0 as *mut HelloScan) };
        // SAFETY: hwnd is a window handle from EnumWindows; IsWindowVisible and IsIconic accept any HWND.
        let shown = unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
        if !shown || window_cloaked(hwnd) {
            return BOOL(1);
        }
        let mut pid = 0u32;
        // SAFETY: hwnd is a window handle from EnumWindows and pid is a valid stack out-pointer.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        // SAFETY: hwnd is a visible window from EnumWindows; GWL_EXSTYLE reads its extended style bits.
        let topmost = (unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0) != 0;
        if pid != out.pid {
            if !topmost {
                out.covered = true;
            }
            return BOOL(1);
        }
        if topmost || !out.covered {
            let mut rect = RECT::default();
            // SAFETY: hwnd is a visible window owned by this process and rect is a valid stack out-pointer.
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
                out.saved.push(HelloSaved {
                    hwnd: hwnd.0 as isize,
                    topmost,
                    rect,
                });
            }
        }
        BOOL(1)
    }

    let mut scan = HelloScan {
        // SAFETY: GetCurrentProcessId takes no arguments and returns this process's ID.
        pid: unsafe { GetCurrentProcessId() },
        ..Default::default()
    };
    // SAFETY: EnumWindows invokes collect synchronously on this thread while scan remains alive on the stack.
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut scan as *mut HelloScan as isize));
    }
    for s in scan.saved.iter().filter(|s| s.topmost) {
        set_launcher_topmost(HWND(s.hwnd as *mut c_void), false);
    }
    TopmostLowered {
        saved: scan.saved,
        foreground: own_foreground_window(),
    }
}

fn restore_after_hello(saved: &[HelloSaved], foreground: Option<isize>) {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindowVisible, SW_SHOWNOACTIVATE,
    };
    use windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONULL;
    // SAFETY: GetCurrentProcessId takes no arguments and returns this process's ID.
    let pid = unsafe { GetCurrentProcessId() };
    for s in saved.iter().rev() {
        let hwnd = HWND(s.hwnd as *mut c_void);
        // SAFETY: own_live_window confirmed hwnd is a live window of this process; the calls below only read or move it.
        unsafe {
            if !own_live_window(hwnd, pid) || !IsWindowVisible(hwnd).as_bool() {
                continue;
            }
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            if !IsZoomed(hwnd).as_bool()
                && MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_invalid()
            {
                let r = s.rect;
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                clamp_hwnd_to_work_area(hwnd);
            }
            set_launcher_topmost(hwnd, true);
            if !s.topmost {
                set_launcher_topmost(hwnd, false);
            }
        }
    }
    if let Some(fg) = foreground {
        let hwnd = HWND(fg as *mut c_void);
        // SAFETY: own_live_window confirmed hwnd is a live window of this process; SetForegroundWindow takes it by value.
        unsafe {
            if own_live_window(hwnd, pid) && IsWindowVisible(hwnd).as_bool() {
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

impl Drop for TopmostLowered {
    fn drop(&mut self) {
        let saved = std::mem::take(&mut self.saved);
        let foreground = self.foreground;
        restore_after_hello(&saved, foreground);
        if saved.is_empty() && foreground.is_none() {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("br-ui-hello-restore".into())
            .spawn(move || {
                let mut restores = 0;
                for _ in 0..10 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    if restores < 3 && !foreground_is_own_process() {
                        restore_after_hello(&saved, foreground);
                        restores += 1;
                    }
                }
            });
    }
}

pub fn own_foreground_window() -> Option<isize> {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: GetForegroundWindow and GetCurrentProcessId take no pointers and pid is a valid stack out-pointer.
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
    // SAFETY: GetForegroundWindow and GetCurrentProcessId take no pointers and pid is a valid stack out-pointer.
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

fn pointer_over(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, IsWindowVisible, WindowFromPoint};
    // SAFETY: hwnd is a live window handle and pt is a valid stack out-pointer for GetCursorPos.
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

pub(crate) fn hover_is_stale(pointer_inside: bool, pointer_over_window: bool, dragging: bool) -> bool {
    pointer_inside && !pointer_over_window && !dragging
}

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

pub fn schedule_hover_check(window: &Window, cx: &mut App) {
    window.defer(cx, clear_stale_hover);
}

pub fn client_area_animation_enabled() -> bool {
    let mut enabled: i32 = 1;
    // SAFETY: enabled is a valid stack i32 out-pointer matching SPI_GETCLIENTAREAANIMATION.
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

pub fn working_set_mb() -> f64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: GetCurrentProcess returns the valid pseudo-handle and pmc.cb matches sizeof(PROCESS_MEMORY_COUNTERS).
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
    fn a_test_install_keeps_its_own_window_state() {
        let _why = br_testwhy::why!("0.8.0 round 5: a test install read and wrote MainMaximized of the real installation; every other data folder uses the key of the tests");
        let real = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("BetterRecall");
        // SAFETY: ui_key returns static NUL-terminated UTF-16 literals.
        let key = |home: &std::path::Path| unsafe { ui_key(home).to_string().unwrap() };
        assert_eq!(r"Software\BetterRecall\UI", key(&real));
        assert_eq!(r"Software\BetterRecallTests\UI", key(&std::env::temp_dir().join("br-test-install")));
    }

    #[test]
    fn first_existing_dir_skips_missing_and_empty() {
        let _why = br_testwhy::why!("A5 (8d46ade): Timeline Save as dialog must fall back through Pictures, Downloads, profile, and system root, skipping missing dirs (agents.md 3.12)");
        let real = std::env::temp_dir();
        let missing = real.join("br-sweep9-no-such-folder-g4");
        assert_eq!(
            Some(real.clone()),
            first_existing_dir([None, Some(PathBuf::new()), Some(missing.clone()), Some(real.clone())])
        );
        assert_eq!(None, first_existing_dir([None, Some(missing)]));
    }

    #[test]
    fn moved_scale_follows_the_target_monitor_dpi() {
        let _why = br_testwhy::why!("S19-B-01: launcher sized with the old monitor's scale after moving to another DPI monitor; scale is rescaled by the client width change the DPI move applied");
        assert_eq!(moved_scale(1.0, 1204, 1204), 1.0);
        assert_eq!(moved_scale(1.0, 1204, 1806), 1.5);
        assert_eq!(moved_scale(1.5, 1806, 1204), 1.0);
        assert_eq!(moved_scale(1.25, 0, 900), 1.25);
    }

    #[test]
    fn show_generation_is_per_window() {
        let _why = br_testwhy::why!("Dc13 (48bf630): shared show counter let main-window consent show cancel the hidden launcher's capture-exclusion thread; counter must be per HWND");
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
        let _why = br_testwhy::why!("A5 (8d46ade): Save as dialog initial directory must always fall back to a non-empty path (agents.md 3.12)");
        assert!(!save_dialog_dir(None).as_os_str().is_empty());
    }
}

#[cfg(test)]
mod hover_tests {
    use super::hover_is_stale;

    #[test]
    fn stale_hover_only_when_pointer_left_and_no_drag() {
        let _why = br_testwhy::why!("U12/U21 (86e9aac): button hover stayed stuck after pointer left window; stale hover clears only when pointer left and not dragging (agents.md 5)");
        assert!(hover_is_stale(true, false, false));
        assert!(!hover_is_stale(true, true, false));
        assert!(!hover_is_stale(true, false, true));
        assert!(!hover_is_stale(false, false, false));
    }
}
