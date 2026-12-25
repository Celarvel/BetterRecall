// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The "update available" dot on the taskbar buttons of BetterRecall's windows: drawn on the window icon, or as Windows' overlay when the app is pinned, because Windows then shows the shortcut's icon.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use br_core::icon_dot::{self, OwnedIcon};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    DefSubclassProc, IShellLinkW, ITaskbarList3, RemoveWindowSubclass, SLGP_RAWPATH, SetWindowSubclass, ShellLink,
    TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, EVENT_OBJECT_SHOW, EnumThreadWindows, GWL_EXSTYLE, GetWindowLongPtrW, HICON, ICON_BIG, ICON_SMALL,
    IMAGE_ICON, IsWindow, IsWindowVisible, LR_DEFAULTCOLOR, LoadImageW, OBJID_WINDOW, RegisterWindowMessageW, SM_CXICON,
    SM_CXSMICON, SYSTEM_METRICS_INDEX, SendMessageW, WINEVENT_OUTOFCONTEXT, WM_DPICHANGED, WM_NCDESTROY, WM_SETICON,
    WS_EX_TOOLWINDOW,
};
use windows::core::{HSTRING, Interface, PCWSTR, w};

const APP_ICON: usize = 1;
const PINNED_DIR: &str = r"%APPDATA%\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar";
const SUBCLASS_ID: usize = 0x4252_5544;

pub const PIN_CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(5 * 60);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shown {
    dpi: u32,
    pinned: bool,
}

struct Icons {
    big: Option<OwnedIcon>,
    small: Option<OwnedIcon>,
    overlay: Option<OwnedIcon>,
}

#[derive(Default)]
struct Dots {
    windows: HashMap<isize, Shown>,
    icons: HashMap<u32, Icons>,
    taskbar: Option<ITaskbarList3>,
    pinned: Option<(Option<SystemTime>, bool)>,
}

thread_local! {
    static DOTS: RefCell<Dots> = RefCell::default();
    static CHANGED: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    static WAKE: RefCell<Option<async_channel::Sender<()>>> = const { RefCell::new(None) };
    static SHOW_HOOK: Cell<Option<HWINEVENTHOOK>> = const { Cell::new(None) };
}

pub fn apply(on: bool, text: &str) {
    let changed = CHANGED.take();
    DOTS.with_borrow_mut(|d| if on { d.show(text, &changed) } else { d.clear() });
}

// LOCK: only on the UI thread. The callbacks below never touch DOTS, because the calls made while it is borrowed can bring them in.
pub fn watch() -> async_channel::Receiver<()> {
    let (tx, rx) = async_channel::bounded(1);
    WAKE.set(Some(tx));
    // SAFETY: an out-of-context hook on this thread and process; the callback is a static function and the hook is taken back in unwatch.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(on_window_shown),
            GetCurrentProcessId(),
            GetCurrentThreadId(),
            WINEVENT_OUTOFCONTEXT,
        )
    };
    unhook(SHOW_HOOK.replace((!hook.is_invalid()).then_some(hook)));
    rx
}

pub fn unwatch() {
    WAKE.set(None);
    unhook(SHOW_HOOK.take());
}

pub fn wake() {
    WAKE.with_borrow(|w| {
        if let Some(tx) = w {
            let _ = tx.try_send(());
        }
    });
}

fn unhook(hook: Option<HWINEVENTHOOK>) {
    if let Some(h) = hook {
        // SAFETY: the hook was set on this thread and is taken back once.
        unsafe {
            let _ = UnhookWinEvent(h);
        }
    }
}

fn window_changed(hwnd: HWND) {
    CHANGED.with_borrow_mut(|c| {
        if !c.contains(&(hwnd.0 as isize)) {
            c.push(hwnd.0 as isize);
        }
    });
    wake();
}

unsafe extern "system" fn on_window_shown(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    if object == OBJID_WINDOW.0 && button_windows().contains(&(hwnd.0 as isize)) {
        window_changed(hwnd);
    }
}

fn button_created() -> u32 {
    thread_local! {
        static MSG: Cell<u32> = const { Cell::new(0) };
    }
    if MSG.get() == 0 {
        // SAFETY: the name is a NUL-terminated literal.
        MSG.set(unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) });
    }
    MSG.get()
}

unsafe extern "system" fn on_window_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, _data: usize) -> LRESULT {
    if msg == WM_DPICHANGED || (msg != 0 && msg == button_created()) {
        window_changed(hwnd);
    }
    // SAFETY: Windows calls this on the window's own thread with the values of the message; the subclass ends with the window.
    unsafe {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(on_window_message), id);
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

impl Dots {
    fn show(&mut self, text: &str, changed: &[isize]) {
        if !changed.is_empty() {
            self.taskbar = None;
        }
        let pinned = self.is_pinned();
        let now = button_windows();
        self.windows.retain(|h, _| now.contains(h) && !changed.contains(h));
        for h in now {
            let hwnd = HWND(h as *mut c_void);
            // SAFETY: hwnd is a live window of this thread.
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            let new = Shown { dpi, pinned };
            let old = self.windows.get(&h).copied();
            if old == Some(new) {
                continue;
            }
            if old.is_some_and(|s| s.pinned != pinned) {
                self.take_off(hwnd);
            }
            let icons = self.icons.entry(dpi).or_insert_with(|| Icons {
                big: app_icon_with_dot(SM_CXICON, dpi),
                small: app_icon_with_dot(SM_CXSMICON, dpi),
                overlay: icon_dot::dot_only(metric(SM_CXSMICON, dpi) as usize),
            });
            if pinned {
                let icon = icons.overlay.as_ref().map(OwnedIcon::handle);
                self.set_overlay(hwnd, icon, text);
            } else {
                set_window_icon(hwnd, ICON_BIG, icons.big.as_ref().map(OwnedIcon::handle));
                set_window_icon(hwnd, ICON_SMALL, icons.small.as_ref().map(OwnedIcon::handle));
            }
            // SAFETY: hwnd is a live window of this thread; setting the same subclass again changes nothing.
            unsafe {
                let _ = SetWindowSubclass(hwnd, Some(on_window_message), SUBCLASS_ID, 0);
            }
            self.windows.insert(h, new);
        }
    }

    fn clear(&mut self) {
        let all: Vec<isize> = self.windows.drain().map(|(h, _)| h).chain(button_windows()).collect();
        if self.icons.is_empty() {
            return;
        }
        for h in all {
            self.take_off(HWND(h as *mut c_void));
        }
        self.icons.clear();
        self.taskbar = None;
        self.pinned = None;
    }

    fn take_off(&mut self, hwnd: HWND) {
        // SAFETY: IsWindow takes any handle value.
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return;
        }
        // SAFETY: hwnd is a live window of this thread.
        unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(on_window_message), SUBCLASS_ID);
        }
        set_window_icon(hwnd, ICON_BIG, None);
        set_window_icon(hwnd, ICON_SMALL, None);
        self.set_overlay(hwnd, None, "");
    }

    fn set_overlay(&mut self, hwnd: HWND, icon: Option<HICON>, text: &str) {
        if self.taskbar.is_none() {
            // SAFETY: called on the UI thread, where gpui has started COM.
            self.taskbar = unsafe { CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER) }
                .ok()
                .filter(|t| unsafe { t.HrInit() }.is_ok());
        }
        if let Some(t) = &self.taskbar {
            // SAFETY: hwnd is a live window of this process, the icon lives until clear, and the text is NUL-terminated for the call.
            unsafe {
                let _ = t.SetOverlayIcon(hwnd, icon.unwrap_or_default(), &HSTRING::from(text));
            }
        }
    }

    fn is_pinned(&mut self) -> bool {
        let Some(dir) = std::env::var("APPDATA").ok().map(|d| PathBuf::from(PINNED_DIR.replace("%APPDATA%", &d))) else {
            return false;
        };
        let changed = std::fs::metadata(&dir).and_then(|m| m.modified()).ok();
        if let Some((at, pinned)) = self.pinned
            && at == changed
        {
            return pinned;
        }
        let pinned = std::env::current_exe().is_ok_and(|exe| has_shortcut_to(&dir, &exe));
        self.pinned = Some((changed, pinned));
        pinned
    }
}

fn button_windows() -> Vec<isize> {
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        // SAFETY: hwnd is a live window of this thread and lparam points to the Vec in button_windows for this synchronous call.
        unsafe {
            let is_tool = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW.0 as isize != 0;
            if IsWindowVisible(hwnd).as_bool() && !is_tool {
                (*(lparam.0 as *mut Vec<isize>)).push(hwnd.0 as isize);
            }
        }
        true.into()
    }
    let mut out: Vec<isize> = Vec::new();
    // SAFETY: EnumThreadWindows calls each synchronously on this thread while out is alive.
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(each), LPARAM(&raw mut out as isize));
    }
    out
}

fn metric(index: SYSTEM_METRICS_INDEX, dpi: u32) -> i32 {
    // SAFETY: plain values, no pointers.
    unsafe { GetSystemMetricsForDpi(index, dpi) }.clamp(16, 256)
}

fn app_icon_with_dot(index: SYSTEM_METRICS_INDEX, dpi: u32) -> Option<OwnedIcon> {
    let side = metric(index, dpi);
    // SAFETY: the icon is loaded from this module's own resources, is not shared, and is destroyed after its pixels were copied.
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let icon = LoadImageW(
            Some(module.into()),
            PCWSTR(APP_ICON as *const u16),
            IMAGE_ICON,
            side,
            side,
            LR_DEFAULTCOLOR,
        )
        .ok()?;
        let icon = HICON(icon.0);
        let dotted = icon_dot::with_dot(icon);
        let _ = DestroyIcon(icon);
        dotted
    }
}

fn set_window_icon(hwnd: HWND, which: u32, icon: Option<HICON>) {
    // SAFETY: hwnd is a live window of this thread; a null icon gives the window its class icon back.
    unsafe {
        SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(which as usize)),
            Some(LPARAM(icon.unwrap_or_default().0 as isize)),
        );
    }
}

fn has_shortcut_to(dir: &Path, exe: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .filter_map(|p| shortcut_target(&p))
        .any(|t| t.as_os_str().eq_ignore_ascii_case(exe.as_os_str()))
}

fn shortcut_target(lnk: &Path) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: called on the UI thread with COM started; the path is NUL-terminated and buf is a valid buffer for the call.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
    }
    let len = buf.iter().position(|&c| c == 0)?;
    (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

    #[test]
    fn a_pinned_shortcut_is_found_by_the_program_it_starts() {
        let _why = br_testwhy::why!("U3 verified 2026-12-25: the dot becomes Windows' overlay only when a pinned shortcut starts this program");
        let dir = std::env::var_os("BR_TEST_TMP")
            .map_or_else(std::env::temp_dir, PathBuf::from)
            .join(format!("update-dot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (own, other) = (dir.join("BetterRecall.exe"), dir.join("Other.exe"));
        // SAFETY: the test thread starts COM once and every string is alive for its call.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap();
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.SetPath(&HSTRING::from(own.as_os_str())).unwrap();
            link.cast::<IPersistFile>().unwrap().Save(&HSTRING::from(dir.join("Pinned.lnk").as_os_str()), true).unwrap();
        }
        std::fs::write(dir.join("broken.lnk"), b"x").unwrap();
        assert!(has_shortcut_to(&dir, &own));
        assert!(has_shortcut_to(&dir, &dir.join("betterrecall.EXE")));
        assert!(!has_shortcut_to(&dir, &other));
        assert!(!has_shortcut_to(&dir.join("missing"), &own));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_dot_is_checked_when_windows_says_that_a_button_or_the_scale_changed() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WM_NULL, WS_POPUP};
        let _why = br_testwhy::why!("U3 review 12: while an update was offered the window looked for changes every 3 seconds; now a new taskbar button (also after Explorer restarted), another scale and a new status wake it, and nothing else does");
        let changes = watch();
        let woken = || changes.try_recv().is_ok();
        // SAFETY: a hidden window of a system class on this thread, destroyed below; every message is sent on its own thread.
        unsafe {
            let hwnd = CreateWindowExW(Default::default(), w!("STATIC"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, None, None).unwrap();
            assert!(SetWindowSubclass(hwnd, Some(on_window_message), SUBCLASS_ID, 0).as_bool());
            SendMessageW(hwnd, WM_NULL, None, None);
            assert!(!woken());
            for msg in [button_created(), WM_DPICHANGED] {
                SendMessageW(hwnd, msg, None, None);
                assert!(woken(), "message {msg:#x}");
                assert_eq!(CHANGED.take(), [hwnd.0 as isize]);
            }
            DestroyWindow(hwnd).unwrap();
        }
        wake();
        wake();
        assert!(woken() && !woken(), "several changes are one look");
        unwatch();
        wake();
        assert!(!woken());
    }
}
