// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Hidden top-level Win32 message window on the main STA thread: owner HWND for Windows Hello,
//! `RegisterHotKey` target, tray icon and menu, session lock notifications, and foreground WinEvent hook
//! (`MessageWindow.cs`).

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use br_contracts::Hotkey;
use br_core::icon_dot::{self, OwnedIcon};
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_BALLOONHIDE, NIN_BALLOONSHOW, NIN_BALLOONTIMEOUT, NIN_BALLOONUSERCLICK,
    NIN_SELECT,
    NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND, GA_ROOT, GetAncestor, GetCursorPos, GetMessageW,
    GetSystemMetrics, HICON, IDI_APPLICATION, IMAGE_ICON, LR_LOADFROMFILE, LoadIconW, LoadImageW,
    MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_CLOSE, WM_CONTEXTMENU, WM_DISPLAYCHANGE, WM_ENDSESSION, WM_HOTKEY,
    KillTimer, SetTimer, WM_QUERYENDSESSION, WM_SETTINGCHANGE, WM_TIMER, WM_WTSSESSION_CHANGE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WNDCLASSEXW,
};
use windows::core::PCWSTR;

use crate::host::shell::reg_get_dword;
use crate::native::{tick_count64, to_wide_z};
use crate::host::lang::Lang;
use crate::util::AgentLog;

const WM_TRAY: u32 = WM_APP + 1;
const BALLOON_TIMER: usize = 1;
const WM_INVOKE: u32 = WM_APP + 2;
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;
const WM_POWERBROADCAST: u32 = 0x0218;
const PBT_APMPOWERSTATUSCHANGE: usize = 0x000A;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum TrayCommand {
    Search = 1,
    Pause15 = 2,
    Pause60 = 3,
    PauseUntilResume = 4,
    Resume = 5,
    SaveReplay = 6,
    Panic = 7,
    Settings = 8,
    Quit = 9,
    Status = 10,
    ModeThrottled = 11,
    ModeLow = 12,
    ModeNormal = 13,
    ModeHigh = 14,
    ModeHighest = 15,
    ModeFullSteam = 16,
    AskAgain = 17,
    Open = 18,
}

impl TrayCommand {
    fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            1 => Self::Search,
            2 => Self::Pause15,
            3 => Self::Pause60,
            4 => Self::PauseUntilResume,
            5 => Self::Resume,
            6 => Self::SaveReplay,
            7 => Self::Panic,
            8 => Self::Settings,
            9 => Self::Quit,
            10 => Self::Status,
            11 => Self::ModeThrottled,
            12 => Self::ModeLow,
            13 => Self::ModeNormal,
            14 => Self::ModeHigh,
            15 => Self::ModeHighest,
            16 => Self::ModeFullSteam,
            17 => Self::AskAgain,
            18 => Self::Open,
            _ => return None,
        })
    }

    pub const fn perf_mode(self) -> Option<br_contracts::performance::PerfMode> {
        use br_contracts::performance::PerfMode;
        Some(match self {
            Self::ModeThrottled => PerfMode::Throttled,
            Self::ModeLow => PerfMode::Low,
            Self::ModeNormal => PerfMode::Normal,
            Self::ModeHigh => PerfMode::High,
            Self::ModeHighest => PerfMode::Highest,
            Self::ModeFullSteam => PerfMode::FullSteam,
            _ => return None,
        })
    }

    const fn from_perf_mode(m: br_contracts::performance::PerfMode) -> Self {
        use br_contracts::performance::PerfMode;
        match m {
            PerfMode::Throttled => Self::ModeThrottled,
            PerfMode::Low => Self::ModeLow,
            PerfMode::Normal => Self::ModeNormal,
            PerfMode::High => Self::ModeHigh,
            PerfMode::Highest => Self::ModeHighest,
            PerfMode::FullSteam => Self::ModeFullSteam,
        }
    }
}

pub struct MenuStateSnapshot {
    pub lang: Lang,
    pub status: String,
    pub paused: bool,
    pub replay_on: bool,
    pub perf_mode: String,
    pub on_battery: bool,
    pub has_battery: bool,
    pub bypass: Option<String>,
    pub panic: String,
}

pub const PANIC_TEXT: &str = "Panic: lock and pause, history is kept";

type InvokeFn = Box<dyn FnOnce() + Send + 'static>;
pub type HotkeyHandler = Arc<dyn Fn(&str) + Send + Sync>;
pub type CommandHandler = Arc<dyn Fn(TrayCommand) + Send + Sync>;
pub type SessionHandler = Arc<dyn Fn(i32) + Send + Sync>;
pub type SimpleHandler = Arc<dyn Fn() + Send + Sync>;
pub type ClickHandler = Arc<dyn Fn(&str) + Send + Sync>;
pub type MenuStateProvider = Arc<dyn Fn() -> MenuStateSnapshot + Send + Sync>;

pub type WindowHandler = Arc<dyn Fn(isize) + Send + Sync>;

struct WindowCallbacks {
    hotkey: Option<HotkeyHandler>,
    command: Option<CommandHandler>,
    balloon_clicked: Option<ClickHandler>,
    session_changed: Option<SessionHandler>,
    display_changed: Option<SimpleHandler>,
    end_session: Option<SimpleHandler>,
    foreground_changed: Option<SimpleHandler>,
    window_shown: Option<WindowHandler>,
    title_changed: Option<WindowHandler>,
    power_changed: Option<SimpleHandler>,
    menu_state: Option<MenuStateProvider>,
}

struct WindowInner {
    hwnd: AtomicIsize,
    win_event_hooks: [AtomicIsize; 4],
    session_events_on: AtomicBool,
    session_fail_logged: AtomicBool,
    icon_added: AtomicBool,
    taking_back: AtomicBool,
    tray_tried_ms: AtomicI64,
    tray_fail_logged: AtomicBool,
    tray_icon: AtomicIsize,
    tray_light: AtomicBool,
    update_dot: AtomicBool,
    dotted_icon: Mutex<Option<OwnedIcon>>,
    tip: Mutex<String>,
    hotkey_names: Mutex<HashMap<i32, String>>,
    hotkey_repeat: Mutex<HotkeyRepeatFilter>,
    invokes: Mutex<VecDeque<InvokeFn>>,
    click_pages: Mutex<ClickPages>,
    balloons: Mutex<BalloonQueue>,
    // LOCK: Always clone the callback Arc and drop callbacks before invoking so handlers can re-enter MessageWindow.
    callbacks: Mutex<WindowCallbacks>,
}

const HOME_PAGE: &str = "home";
const SHOWN_WITHIN: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct ClickPages {
    sent: VecDeque<(Instant, String)>,
    shown: Option<String>,
    newest: Option<String>,
    free_since: Option<Instant>,
}

impl ClickPages {
    pub fn sent(&mut self, now: Instant, page: &str) {
        self.sent.push_back((now, page.to_string()));
        self.newest = Some(page.to_string());
    }

    pub fn shown(&mut self, now: Instant) {
        if self.shown.is_some() {
            self.free_since = Some(now);
        }
        let free = self.free_since;
        let missed = |at: Instant| now.saturating_duration_since(free.map_or(at, |f| f.max(at))) > SHOWN_WITHIN;
        while self.sent.len() > 1 && self.sent.front().is_some_and(|(at, _)| missed(*at)) {
            self.sent.pop_front();
        }
        self.shown = self.sent.pop_front().map(|(_, page)| page);
    }

    pub fn gone(&mut self, now: Instant) {
        self.shown = None;
        self.free_since = Some(now);
    }

    pub fn clicked(&mut self, now: Instant) -> String {
        let page = match self.shown.take() {
            Some(page) => {
                self.free_since = Some(now);
                if self.newest.as_ref() == Some(&page) {
                    self.newest = None;
                }
                page
            }
            None => self.newest.take().unwrap_or_else(|| HOME_PAGE.to_string()),
        };
        if self.newest.is_none() {
            self.sent.clear();
        }
        page
    }
}

type Balloon = (String, String, String);

#[derive(Default)]
pub struct BalloonQueue {
    waiting: VecDeque<Balloon>,
    current: Option<(Instant, bool)>,
    not_before: Option<Instant>,
}

impl BalloonQueue {
    pub const UNSEEN_FOR: Duration = Duration::from_secs(5);
    pub const SEEN_FOR: Duration = Duration::from_secs(300);
    pub const AFTER_CLEARING: Duration = Duration::from_millis(500);

    pub fn push(&mut self, b: Balloon) {
        self.waiting.push_back(b);
    }

    pub fn shown(&mut self, now: Instant) {
        self.current = Some((now, true));
    }

    pub fn gone(&mut self) {
        if self.current.is_some_and(|(_, seen)| seen) {
            self.current = None;
        }
    }

    pub fn put_first(&mut self, b: Balloon) -> Self {
        let mut waiting = std::mem::take(&mut self.waiting);
        waiting.push_front(b);
        Self { waiting, current: None, not_before: None }
    }

    pub fn add_arrivals(&mut self, from: &mut Self) {
        self.waiting.append(&mut from.waiting);
    }

    pub fn hold(&mut self, now: Instant) {
        self.not_before = Some(now + Self::AFTER_CLEARING);
    }

    pub fn look_again_in(&self, now: Instant) -> Duration {
        let left = self.not_before.map_or(Duration::ZERO, |t| t.saturating_duration_since(now));
        if left.is_zero() { Duration::from_secs(1) } else { left + Duration::from_millis(20) }
    }

    pub fn is_out(&self) -> bool {
        self.current.is_some()
    }

    pub fn next(&mut self, now: Instant) -> Option<Balloon> {
        let busy = self.current.is_some_and(|(at, seen)| {
            now.saturating_duration_since(at) < if seen { Self::SEEN_FOR } else { Self::UNSEEN_FOR }
        });
        if busy || self.not_before.is_some_and(|t| now < t) {
            return None;
        }
        let b = self.waiting.pop_front()?;
        self.current = Some((now, false));
        Some(b)
    }

    pub fn is_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }
}

pub const HOTKEY_REPEAT_MS: u64 = 400;

#[derive(Default)]
pub struct HotkeyRepeatFilter {
    last: HashMap<i32, Instant>,
}

impl HotkeyRepeatFilter {
    pub fn accept(&mut self, id: i32, now: Instant) -> bool {
        let repeat = self
            .last
            .get(&id)
            .is_some_and(|t| now.saturating_duration_since(*t) < Duration::from_millis(HOTKEY_REPEAT_MS));
        if !repeat {
            self.last.insert(id, now);
        }
        !repeat
    }
}

static ACTIVE_WINDOW: Mutex<Option<Arc<WindowInner>>> = Mutex::new(None);
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();
static TASKBAR_MSG_CACHED: AtomicU32 = AtomicU32::new(0);

fn taskbar_created_msg() -> u32 {
    *TASKBAR_CREATED.get_or_init(|| {
        let w = to_wide_z("TaskbarCreated");
        // SAFETY: w is NUL-terminated UTF-16 alive for the call and Win32 does not retain the pointer.
        let msg = unsafe { RegisterWindowMessageW(PCWSTR(w.as_ptr())) };
        TASKBAR_MSG_CACHED.store(msg, Ordering::Release);
        msg
    })
}

pub struct MessageWindow {
    inner: Arc<WindowInner>,
}

impl MessageWindow {
    pub fn new() -> Result<Arc<Self>, String> {
        let _ = taskbar_created_msg();
        let inner = Arc::new(WindowInner {
            hwnd: AtomicIsize::new(0),
            win_event_hooks: [const { AtomicIsize::new(0) }; 4],
            session_events_on: AtomicBool::new(false),
            session_fail_logged: AtomicBool::new(false),
            icon_added: AtomicBool::new(false),
            taking_back: AtomicBool::new(false),
            tray_tried_ms: AtomicI64::new(0),
            tray_fail_logged: AtomicBool::new(false),
            tray_icon: AtomicIsize::new(0),
            tray_light: AtomicBool::new(false),
            update_dot: AtomicBool::new(false),
            dotted_icon: Mutex::new(None),
            tip: Mutex::new("BetterRecall".to_string()),
            hotkey_names: Mutex::new(HashMap::new()),
            hotkey_repeat: Mutex::new(HotkeyRepeatFilter::default()),
            invokes: Mutex::new(VecDeque::new()),
            click_pages: Mutex::new(ClickPages::default()),
            balloons: Mutex::new(BalloonQueue::default()),
            callbacks: Mutex::new(WindowCallbacks {
                hotkey: None,
                command: None,
                balloon_clicked: None,
                session_changed: None,
                display_changed: None,
                end_session: None,
                foreground_changed: None,
                window_shown: None,
                title_changed: None,
                power_changed: None,
                menu_state: None,
            }),
        });

        *ACTIVE_WINDOW.lock().unwrap_or_else(|e| e.into_inner()) = Some(inner.clone());

        let cls_w = to_wide_z("BetterRecall.Agent.Window");
        // SAFETY: Null module name returns the current executable's HMODULE without incrementing a refcount.
        let hinst = unsafe { GetModuleHandleW(PCWSTR::null()) }
            .map(|m| HINSTANCE(m.0))
            .unwrap_or_default();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: PCWSTR(cls_w.as_ptr()),
            ..Default::default()
        };
        // SAFETY: wc has cbSize set, wnd_proc matches the Win32 WNDPROC ABI, and cls_w is NUL-terminated UTF-16 alive for the call.
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            // SAFETY: GetLastError reads the calling thread's last Win32 error code with no preconditions.
            let err = unsafe { GetLastError() };
            if err != ERROR_CLASS_ALREADY_EXISTS {
                *ACTIVE_WINDOW.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return Err(format!("RegisterClassEx failed ({}).", err.0));
            }
        }

        // SAFETY: cls_w is NUL-terminated UTF-16 matching the class registered above and ACTIVE_WINDOW is set before window creation.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(cls_w.as_ptr()),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst),
                None,
            )
        }
        .map_err(|e| {
            *ACTIVE_WINDOW.lock().unwrap_or_else(|e| e.into_inner()) = None;
            format!("CreateWindowEx failed: {e}")
        })?;

        inner.hwnd.store(hwnd.0 as isize, Ordering::Release);
        // SAFETY: hwnd is a valid top-level window on this STA thread, on_win_event matches WINEVENTPROC, and the hook is removed in dispose().
        unsafe {
            let events = [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, EVENT_OBJECT_NAMECHANGE];
            for (slot, event) in inner.win_event_hooks.iter().zip(events) {
                let hook = SetWinEventHook(
                    event,
                    event,
                    None,
                    Some(on_win_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                slot.store(hook.0 as isize, Ordering::Release);
            }
        }

        let win = Arc::new(Self { inner });
        win.register_session_events();
        Ok(win)
    }

    pub fn session_events_on(&self) -> bool {
        self.inner.session_events_on.load(Ordering::Acquire)
    }

    pub fn register_session_events(&self) {
        let hwnd = HWND(self.inner.hwnd.load(Ordering::Acquire) as *mut c_void);
        if hwnd.0.is_null() || self.session_events_on() {
            return;
        }
        // SAFETY: hwnd is a live window owned by this STA thread; dispose() undoes the registration.
        match unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) } {
            Ok(()) => {
                self.inner.session_events_on.store(true, Ordering::Release);
                if self.inner.session_fail_logged.load(Ordering::Acquire) {
                    AgentLog::info("lock and unlock events of Windows are on now");
                }
            }
            Err(e) => {
                if !self.inner.session_fail_logged.swap(true, Ordering::AcqRel) {
                    AgentLog::warn(&format!("no lock and unlock events from Windows, trying again: {e}"));
                }
            }
        }
    }

    pub fn handle(&self) -> isize {
        self.inner.hwnd.load(Ordering::Acquire)
    }

    pub fn set_on_hotkey(&self, cb: HotkeyHandler) {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .hotkey = Some(cb);
    }

    pub fn set_on_command(&self, cb: CommandHandler) {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .command = Some(cb);
    }

    pub fn set_on_balloon_clicked(&self, cb: ClickHandler) {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .balloon_clicked = Some(cb);
    }

    pub fn set_on_session_changed(&self, cb: SessionHandler) {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_changed = Some(cb);
    }

    pub fn set_on_display_changed(&self, cb: SimpleHandler) {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .display_changed = Some(cb);
    }

    pub fn set_on_end_session(&self, cb: SimpleHandler) {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .end_session = Some(cb);
    }

    pub fn set_on_foreground_changed(&self, cb: SimpleHandler) {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .foreground_changed = Some(cb);
    }

    pub fn set_on_window_shown(&self, cb: WindowHandler) {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .window_shown = Some(cb);
    }

    pub fn set_on_title_changed(&self, cb: WindowHandler) {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .title_changed = Some(cb);
    }

    pub fn set_on_power_changed(&self, cb: SimpleHandler) {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .power_changed = Some(cb);
    }

    pub fn set_menu_state(&self, cb: MenuStateProvider) {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .menu_state = Some(cb);
    }

    pub fn run(&self) {
        self.pump();
        self.dispose();
    }

    pub fn pump(&self) {
        let mut msg = MSG::default();
        loop {
            // SAFETY: msg is a valid writable stack MSG struct on the STA message-loop thread.
            let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if ret.0 <= 0 {
                break;
            }
            // SAFETY: msg was populated by GetMessageW above and is dispatched on the owning STA thread.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    pub fn keep_keys_only(&self) {
        let mut c = self.inner.callbacks.lock().unwrap_or_else(|e| e.into_inner());
        c.balloon_clicked = None;
        c.session_changed = None;
        c.display_changed = None;
        c.foreground_changed = None;
        c.power_changed = None;
    }

    pub fn quit(&self) {
        // SAFETY: invoke runs this closure on the STA message-loop thread where PostQuitMessage posts WM_QUIT.
        self.invoke(|| unsafe {
            PostQuitMessage(0);
        });
    }

    pub fn invoke(&self, f: impl FnOnce() + Send + 'static) {
        let hwnd = self.inner.hwnd.load(Ordering::Acquire);
        if hwnd == 0 {
            return;
        }
        self.inner
            .invokes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(Box::new(f));
        // SAFETY: PostMessageW is thread-safe and safely fails if hwnd was destroyed concurrently.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd as *mut c_void)),
                WM_INVOKE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    pub fn register_hotkey(&self, id: i32, name: &str, hk: Hotkey, log: bool) -> bool {
        let hwnd = HWND(self.inner.hwnd.load(Ordering::Acquire) as *mut c_void);
        if hwnd.0.is_null() {
            return false;
        }
        // SAFETY: hwnd is a valid window owned by this STA thread and id is an integer hotkey ID.
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), id);
        }
        let mods = HOT_KEY_MODIFIERS(hk.modifiers) | MOD_NOREPEAT;
        // SAFETY: hwnd is owned by this STA thread and mods/virtual_key are plain Win32 hotkey values.
        let ok = unsafe { RegisterHotKey(Some(hwnd), id, mods, hk.virtual_key) }.is_ok();
        if ok {
            self.inner
                .hotkey_names
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id, name.to_string());
        } else {
            // SAFETY: GetLastError reads the calling thread's last Win32 error code with no preconditions.
            let err = unsafe { GetLastError().0 };
            if log {
                AgentLog::warn(&format!(
                    "hotkey {name} ({hk}) not registered: error {err}"
                ));
            }
        }
        ok
    }

    pub fn unregister_hotkey(&self, id: i32) {
        let hwnd = HWND(self.inner.hwnd.load(Ordering::Acquire) as *mut c_void);
        if !hwnd.0.is_null() {
            // SAFETY: hwnd is a valid window owned by this STA thread and id is a registered hotkey ID.
            unsafe {
                let _ = UnregisterHotKey(Some(hwnd), id);
            }
        }
        self.inner
            .hotkey_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }

    pub fn show_tray(&self, tip: &str) {
        show_tray_inner(&self.inner, tip);
    }

    pub fn update_tip(&self, tip: &str) {
        if !self.inner.icon_added.load(Ordering::Acquire) {
            let tried = self.inner.tray_tried_ms.load(Ordering::Acquire);
            if tray_retry_due(tried, tick_count64())
                && self.inner.hwnd.load(Ordering::Acquire) != 0
            {
                show_tray_inner(&self.inner, tip);
            }
            return;
        }
        {
            let mut cur = self.inner.tip.lock().unwrap_or_else(|e| e.into_inner());
            if *cur == tip {
                return;
            }
            *cur = tip.to_string();
        }
        let mut d = new_notify_data(&self.inner);
        d.uFlags = NIF_TIP | NIF_SHOWTIP;
        set_wide_buf(&mut d.szTip, tip);
        // SAFETY: d is an initialized NOTIFYICONDATAW with cbSize set and NUL-terminated szTip.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }

    pub fn set_update_dot(&self, on: bool) {
        if self.inner.update_dot.swap(on, Ordering::AcqRel) != on && self.inner.icon_added.load(Ordering::Acquire) {
            change_tray_icon(&self.inner);
        }
    }

    pub fn can_notify(&self) -> bool {
        self.inner.hwnd.load(Ordering::Acquire) != 0
            && (self.inner.icon_added.load(Ordering::Acquire) || self.inner.taking_back.load(Ordering::Acquire))
    }

    pub fn notify_raw(&self, title: &str, text: &str, page: &str) {
        if !self.inner.icon_added.load(Ordering::Acquire) {
            return;
        }
        self.inner.balloons.lock().unwrap_or_else(|e| e.into_inner()).push((title.to_string(), text.to_string(), page.to_string()));
        send_next_balloon(&self.inner);
    }

    // PRIVACY: Windows loses a message sent right after the old one was cleared, in 6 of 44 tries, and reports it as shown; after half a second none of 68 was lost. The panic message does not wait behind another notification, and an older one that says "your history is kept" does not stay on the screen after the delete.
    pub fn notify_first(&self, title: &str, text: &str, page: &str) {
        if !self.inner.icon_added.load(Ordering::Acquire) {
            return;
        }
        let (mut queue, is_out) = {
            let mut q = self.inner.balloons.lock().unwrap_or_else(|e| e.into_inner());
            (q.put_first((title.to_string(), text.to_string(), page.to_string())), q.is_out())
        };
        if is_out && !super::tray_toast::clear_own() {
            queue.add_arrivals(&mut self.inner.balloons.lock().unwrap_or_else(|e| e.into_inner()));
            self.take_back_notification();
        }
        if is_out {
            queue.hold(Instant::now());
        }
        {
            let mut q = self.inner.balloons.lock().unwrap_or_else(|e| e.into_inner());
            queue.add_arrivals(&mut q);
            *q = queue;
        }
        send_next_balloon(&self.inner);
    }

    // LOCK: runs on the window's thread and holds it for the wait; other threads ask can_notify meanwhile, which counts the icon as present, and their notification is shown by this thread after the wait. Windows 10 and 11 show the balloon as a toast, which an empty text does not take away; only removing the icon does.
    pub fn take_back_notification(&self) {
        self.inner.taking_back.store(true, Ordering::Release);
        if !self.inner.icon_added.swap(false, Ordering::AcqRel) {
            self.inner.taking_back.store(false, Ordering::Release);
            return;
        }
        let d = new_notify_data(&self.inner);
        // SAFETY: d is an initialized NOTIFYICONDATAW identifying this window's tray icon.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &d);
        }
        *self.inner.click_pages.lock().unwrap_or_else(|e| e.into_inner()) = ClickPages::default();
        *self.inner.balloons.lock().unwrap_or_else(|e| e.into_inner()) = BalloonQueue::default();
        std::thread::sleep(ICON_GONE_FOR);
        let tip = self.inner.tip.lock().unwrap_or_else(|e| e.into_inner()).clone();
        show_tray_inner(&self.inner, &tip);
        self.inner.taking_back.store(false, Ordering::Release);
    }

    pub fn dispose(&self) {
        let hwnd_raw = self.inner.hwnd.swap(0, Ordering::AcqRel);
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        if self.inner.icon_added.swap(false, Ordering::AcqRel) {
            let d = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                ..Default::default()
            };
            // SAFETY: d is an initialized NOTIFYICONDATAW identifying this window's tray icon.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &d);
            }
        }
        let icon = self.inner.tray_icon.swap(0, Ordering::AcqRel);
        if icon != 0 {
            // SAFETY: icon is an owned HICON loaded via LoadImageW and swapped out once here.
            unsafe {
                let _ = DestroyIcon(HICON(icon as *mut c_void));
            }
        }
        *self.inner.dotted_icon.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let ids: Vec<i32> = self
            .inner
            .hotkey_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(k, _)| k)
            .collect();
        for id in ids {
            // SAFETY: hwnd is still alive until DestroyWindow below and id was registered on this window.
            unsafe {
                let _ = UnregisterHotKey(Some(hwnd), id);
            }
        }
        for slot in &self.inner.win_event_hooks {
            let hook = slot.swap(0, Ordering::AcqRel);
            if hook != 0 {
                // SAFETY: hook was returned by SetWinEventHook on this thread and swapped out once here.
                unsafe {
                    let _ = UnhookWinEvent(HWINEVENTHOOK(hook as *mut c_void));
                }
            }
        }
        // SAFETY: hwnd was registered with WTSRegisterSessionNotification and created by this window; atomic swap guarantees single destruction.
        unsafe {
            let _ = WTSUnRegisterSessionNotification(hwnd);
            let _ = DestroyWindow(hwnd);
        }
        let mut active = ACTIVE_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        if active
            .as_ref()
            .is_some_and(|a| Arc::ptr_eq(a, &self.inner))
        {
            *active = None;
        }
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        self.dispose();
    }
}

fn new_notify_data(inner: &WindowInner) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: HWND(inner.hwnd.load(Ordering::Acquire) as *mut c_void),
        uID: 1,
        ..Default::default()
    }
}

fn set_wide_buf(dst: &mut [u16], s: &str) {
    let max = dst.len().saturating_sub(1);
    let mut i = 0;
    for ch in s.encode_utf16().take(max) {
        dst[i] = ch;
        i += 1;
    }
    if i < dst.len() {
        dst[i] = 0;
    }
}

fn taskbar_is_light() -> bool {
    reg_get_dword(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "SystemUsesLightTheme",
    )
    .is_some_and(|v| v != 0)
}

fn tray_icon(inner: &WindowInner) -> HICON {
    let light = taskbar_is_light();
    let cur = inner.tray_icon.load(Ordering::Acquire);
    if cur != 0 && inner.tray_light.load(Ordering::Acquire) == light {
        return HICON(cur as *mut c_void);
    }
    // SAFETY: GetSystemMetrics takes a plain metric constant with no pointer preconditions.
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
    let base_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_default();
    let path = base_dir
        .join("icons")
        .join(if light { "tray-light.ico" } else { "tray-dark.ico" });
    let loaded = if path.is_file() {
        let w = to_wide_z(&path.to_string_lossy());
        // SAFETY: w is NUL-terminated UTF-16 alive for the call; the returned HICON is stored in inner.tray_icon and destroyed on replace or dispose.
        unsafe {
            LoadImageW(
                None,
                PCWSTR(w.as_ptr()),
                IMAGE_ICON,
                size,
                size,
                LR_LOADFROMFILE,
            )
        }
        .ok()
        .map(|h| HICON(h.0))
    } else {
        None
    };
    let Some(icon) = loaded else {
        // SAFETY: Passing None with standard IDI_APPLICATION loads a shared system icon that must not be destroyed.
        return unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default();
    };
    let old = inner.tray_icon.swap(icon.0 as isize, Ordering::AcqRel);
    if old != 0 {
        // SAFETY: old was an owned HICON from LoadImageW swapped out once here.
        unsafe {
            let _ = DestroyIcon(HICON(old as *mut c_void));
        }
    }
    inner.tray_light.store(light, Ordering::Release);
    icon
}

fn shown_icon(inner: &WindowInner) -> HICON {
    let plain = tray_icon(inner);
    let dotted = if inner.update_dot.load(Ordering::Acquire) { icon_dot::with_dot(plain) } else { None };
    let mut slot = inner.dotted_icon.lock().unwrap_or_else(|e| e.into_inner());
    *slot = dotted;
    slot.as_ref().map_or(plain, OwnedIcon::handle)
}

const TRAY_RETRY_MS: i64 = 10_000;
const ICON_GONE_FOR: std::time::Duration = std::time::Duration::from_millis(200);

fn tray_retry_due(tried_ms: i64, now_ms: i64) -> bool {
    tried_ms != 0 && now_ms - tried_ms >= TRAY_RETRY_MS
}

fn show_tray_inner(inner: &WindowInner, tip: &str) {
    *inner.tip.lock().unwrap_or_else(|e| e.into_inner()) = tip.to_string();
    let mut d = new_notify_data(inner);
    d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = shown_icon(inner);
    set_wide_buf(&mut d.szTip, tip);
    if !inner.icon_added.load(Ordering::Acquire) {
        let again = inner.tray_tried_ms.load(Ordering::Acquire) != 0;
        // SAFETY: d is an initialized NOTIFYICONDATAW with valid hWnd, hIcon, and NUL-terminated szTip; after a failed try the icon may exist already, so it is modified before it is added.
        let (added, err) = unsafe {
            let ok = (again && Shell_NotifyIconW(NIM_MODIFY, &d).as_bool())
                || Shell_NotifyIconW(NIM_ADD, &d).as_bool();
            (ok, GetLastError().0)
        };
        inner.tray_tried_ms.store(tick_count64().max(1), Ordering::Release);
        inner.icon_added.store(added, Ordering::Release);
        if !added {
            if !inner.tray_fail_logged.swap(true, Ordering::AcqRel) {
                AgentLog::warn(&format!("tray icon not added (error {err}); trying again"));
            }
            return;
        }
        if inner.tray_fail_logged.swap(false, Ordering::AcqRel) {
            AgentLog::info("tray icon added");
        }
        d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // SAFETY: d is an initialized NOTIFYICONDATAW configuring version 4 for the added icon.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
        }
    } else {
        // SAFETY: d is an initialized NOTIFYICONDATAW updating the existing tray icon.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }
}

fn refresh_tray_icon(inner: &WindowInner) {
    if !inner.icon_added.load(Ordering::Acquire)
        || taskbar_is_light() == inner.tray_light.load(Ordering::Acquire)
    {
        return;
    }
    change_tray_icon(inner);
}

fn change_tray_icon(inner: &WindowInner) {
    let mut d = new_notify_data(inner);
    d.uFlags = NIF_ICON;
    d.hIcon = shown_icon(inner);
    // SAFETY: d is an initialized NOTIFYICONDATAW updating the existing tray icon handle.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
    }
}

fn show_menu(inner: &WindowInner) {
    let state = {
        let provider = inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .menu_state
            .clone();
        provider
            .map(|f| f())
            .unwrap_or(MenuStateSnapshot {
                lang: Lang::of("en"),
                status: "BetterRecall".to_string(),
                paused: false,
                replay_on: false,
                perf_mode: "normal".to_string(),
                on_battery: false,
                has_battery: false,
                bypass: None,
                panic: PANIC_TEXT.to_string(),
            })
    };
    let lang = state.lang;
    // SAFETY: CreatePopupMenu takes no arguments and returns an owned HMENU destroyed below.
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let append = |flags, id: usize, text: Option<&str>| {
        let wide = text.map(|t| to_wide_z(&lang.say(t)));
        let ptr = wide.as_ref().map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr()));
        // SAFETY: menu is a valid owned HMENU and ptr is either null or NUL-terminated UTF-16 alive for the call.
        unsafe {
            let _ = AppendMenuW(menu, flags, id, ptr);
        }
    };
    append(MF_STRING, TrayCommand::Open as usize, Some("Open BetterRecall"));
    append(MF_STRING | MF_GRAYED, TrayCommand::Status as usize, Some(&state.status));
    if let Some(line) = &state.bypass {
        append(MF_STRING | MF_GRAYED, TrayCommand::Status as usize, Some(line));
        append(MF_STRING, TrayCommand::AskAgain as usize, Some("Ask again now"));
    }
    append(MF_SEPARATOR, 0, None);
    append(MF_STRING, TrayCommand::Search as usize, Some("Search"));
    if state.paused {
        append(MF_STRING, TrayCommand::Resume as usize, Some("Resume capture"));
    }
    append(MF_STRING, TrayCommand::Pause15 as usize, Some("Pause for 15 minutes"));
    append(MF_STRING, TrayCommand::Pause60 as usize, Some("Pause for 1 hour"));
    append(MF_STRING, TrayCommand::PauseUntilResume as usize, Some("Pause until resumed"));
    let replay_flags = if state.replay_on {
        MF_STRING
    } else {
        MF_STRING | MF_GRAYED
    };
    append(replay_flags, TrayCommand::SaveReplay as usize, Some("Save replay"));
    append(MF_STRING, TrayCommand::Panic as usize, Some(&state.panic));
    // SAFETY: CreatePopupMenu returns an owned submenu HMENU whose ownership transfers to menu via MF_POPUP below.
    if let Ok(sub) = unsafe { CreatePopupMenu() } {
        let active_mode = br_contracts::performance::PerfMode::parse(&state.perf_mode);
        for mode in br_contracts::performance::PerfMode::ALL {
            let flags = if mode == active_mode {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING | MF_UNCHECKED
            };
            let wide = to_wide_z(&lang.say(mode.label()));
            // SAFETY: sub is a valid HMENU and wide is NUL-terminated UTF-16 alive for the call.
            unsafe {
                let _ = AppendMenuW(
                    sub,
                    flags,
                    TrayCommand::from_perf_mode(mode) as usize,
                    PCWSTR(wide.as_ptr()),
                );
            }
        }
        let sub_title = if state.has_battery && state.on_battery {
            "Performance and Quality Limit (on battery)"
        } else {
            "Performance and Quality Limit"
        };
        let wide_title = to_wide_z(&lang.say(sub_title));
        // SAFETY: menu and sub are valid HMENUs, wide_title is NUL-terminated UTF-16, and MF_POPUP transfers sub ownership to menu.
        unsafe {
            let _ = AppendMenuW(
                menu,
                MF_POPUP | MF_STRING,
                sub.0 as usize,
                PCWSTR(wide_title.as_ptr()),
            );
        }
    }
    append(MF_SEPARATOR, 0, None);
    append(MF_STRING, TrayCommand::Settings as usize, Some("Settings"));
    append(MF_STRING, TrayCommand::Quit as usize, Some("Quit BetterRecall"));

    let mut pt = POINT::default();
    let hwnd = HWND(inner.hwnd.load(Ordering::Acquire) as *mut c_void);
    // SAFETY: pt is a valid stack POINT, hwnd is this STA thread's live message window, and menu is a valid owned HMENU.
    let cmd = unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        TrackPopupMenuEx(
            menu,
            (TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        )
    };
    // SAFETY: menu was created by CreatePopupMenu above and is destroyed once here (along with its attached submenu).
    unsafe {
        let _ = DestroyMenu(menu);
    }
    if cmd.0 > 0
        && let Some(tc) = TrayCommand::from_u32(cmd.0 as u32)
    {
        let cb = inner
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .command
            .clone();
        if let Some(cb) = cb {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(tc)));
        }
    }
}

unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != 0 {
        return;
    }
    let shown = event != EVENT_SYSTEM_FOREGROUND;
    // SAFETY: GetAncestor validates the HWND internally.
    if shown && unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
        return;
    }
    let inner = ACTIVE_WINDOW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(w) = inner {
        let (foreground, window) = {
            let cbs = w.callbacks.lock().unwrap_or_else(|e| e.into_inner());
            (cbs.foreground_changed.clone(), if event == EVENT_OBJECT_NAMECHANGE { cbs.title_changed.clone() } else { cbs.window_shown.clone() })
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if shown {
                if let Some(cb) = window {
                    cb(hwnd.0 as isize);
                }
            } else if let Some(cb) = foreground {
                cb();
            }
        }));
    }
}

// LOCK: runs on the window's thread, which owns the timer; the queue is not held while Windows is called.
fn send_next_balloon(w: &Arc<WindowInner>) {
    let hwnd = HWND(w.hwnd.load(Ordering::Acquire) as *mut c_void);
    if hwnd.0.is_null() || !w.icon_added.load(Ordering::Acquire) {
        return;
    }
    let (next, more, wait) = {
        let mut q = w.balloons.lock().unwrap_or_else(|e| e.into_inner());
        (q.next(Instant::now()), q.is_waiting(), q.look_again_in(Instant::now()))
    };
    // SAFETY: hwnd is the live window of this thread and the timer posts WM_TIMER to it without a callback.
    unsafe {
        if more {
            let _ = SetTimer(Some(hwnd), BALLOON_TIMER, wait.as_millis() as u32, None);
        } else {
            let _ = KillTimer(Some(hwnd), BALLOON_TIMER);
        }
    }
    let Some((title, text, page)) = next else { return };
    let mut d = new_notify_data(w);
    d.uFlags = NIF_INFO;
    d.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
    set_wide_buf(&mut d.szInfoTitle, &title);
    set_wide_buf(&mut d.szInfo, &text);
    w.click_pages.lock().unwrap_or_else(|e| e.into_inner()).sent(Instant::now(), &page);
    // SAFETY: d is an initialized NOTIFYICONDATAW with cbSize set and NUL-terminated szInfoTitle and szInfo.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let inner = ACTIVE_WINDOW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(w) = inner else {
        // SAFETY: Forwards unhandled Win32 window message parameters verbatim to DefWindowProcW.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    if hwnd.0 as isize != w.hwnd.load(Ordering::Acquire) {
        // SAFETY: Forwards message parameters for non-matching HWND verbatim to DefWindowProcW.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    match msg {
        WM_HOTKEY => {
            if !w
                .hotkey_repeat
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .accept(wparam.0 as i32, Instant::now())
            {
                return LRESULT(0);
            }
            let name = w
                .hotkey_names
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(wparam.0 as i32))
                .cloned();
            if let Some(name) = name {
                let cb = w
                    .callbacks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .hotkey
                    .clone();
                if let Some(cb) = cb {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(&name)));
                }
            }
            return LRESULT(0);
        }
        WM_TRAY => {
            let ev = (lparam.0 as u32) & 0xFFFF;
            if ev == WM_CONTEXTMENU {
                show_menu(&w);
            } else if ev == NIN_SELECT || ev == NIN_KEYSELECT {
                let cb = w
                    .callbacks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .command
                    .clone();
                if let Some(cb) = cb {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        cb(TrayCommand::Search)
                    }));
                }
            } else if ev == NIN_BALLOONSHOW {
                w.click_pages.lock().unwrap_or_else(|e| e.into_inner()).shown(Instant::now());
                w.balloons.lock().unwrap_or_else(|e| e.into_inner()).shown(Instant::now());
            } else if ev == NIN_BALLOONHIDE || ev == NIN_BALLOONTIMEOUT {
                w.click_pages.lock().unwrap_or_else(|e| e.into_inner()).gone(Instant::now());
                w.balloons.lock().unwrap_or_else(|e| e.into_inner()).gone();
                send_next_balloon(&w);
            } else if ev == NIN_BALLOONUSERCLICK {
                let page = w.click_pages.lock().unwrap_or_else(|e| e.into_inner()).clicked(Instant::now());
                let cb = w
                    .callbacks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .balloon_clicked
                    .clone();
                if let Some(cb) = cb {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(&page)));
                }
                w.balloons.lock().unwrap_or_else(|e| e.into_inner()).gone();
                send_next_balloon(&w);
            }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == BALLOON_TIMER => {
            send_next_balloon(&w);
            return LRESULT(0);
        }
        WM_INVOKE => {
            loop {
                let next = w
                    .invokes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pop_front();
                let Some(f) = next else { break };
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            }
            return LRESULT(0);
        }
        WM_WTSSESSION_CHANGE => {
            let cb = w
                .callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .session_changed
                .clone();
            if let Some(cb) = cb {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    cb(wparam.0 as i32)
                }));
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            // SAFETY: PostQuitMessage runs on the STA message-loop thread in response to WM_CLOSE.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE => {
            let cb = w
                .callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .display_changed
                .clone();
            if let Some(cb) = cb {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
            }
            return LRESULT(0);
        }
        WM_QUERYENDSESSION => {
            return LRESULT(1);
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                let cb = w
                    .callbacks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .end_session
                    .clone();
                if let Some(cb) = cb {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
                }
            }
            return LRESULT(0);
        }
        WM_SETTINGCHANGE => {
            refresh_tray_icon(&w);
        }
        WM_POWERBROADCAST if wparam.0 == PBT_APMPOWERSTATUSCHANGE => {
            let cb = w
                .callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .power_changed
                .clone();
            if let Some(cb) = cb {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
            }
        }
        _ => {}
    }

    let tb = TASKBAR_MSG_CACHED.load(Ordering::Acquire);
    if tb != 0 && msg == tb {
        w.icon_added.store(false, Ordering::Release);
        let tip = w.tip.lock().unwrap_or_else(|e| e.into_inner()).clone();
        show_tray_inner(&w, &tip);
        return LRESULT(0);
    }

    // SAFETY: Forwards unhandled Win32 window message parameters verbatim to DefWindowProcW.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod click_page_tests {
    use super::*;

    #[test]
    fn a_click_opens_the_page_of_the_notification_on_the_screen() {
        let _why = br_testwhy::why!("B16 rest: all notifications shared one click target, so a click on the one on the screen opened the page of a newer one that was still waiting; Windows says when one is shown, and they are shown in order");
        let t0 = Instant::now();
        let mut p = ClickPages::default();
        p.sent(t0, "settings:storage");
        p.shown(t0);
        p.sent(t0, "replays");
        assert_eq!("settings:storage", p.clicked(t0));
        p.shown(t0 + Duration::from_secs(5));
        assert_eq!("replays", p.clicked(t0));
        assert_eq!("home", p.clicked(t0), "an older one in the list of Windows");

        p.sent(t0, "gate");
        assert_eq!("gate", p.clicked(t0), "without word from Windows the newest one counts");

        p.sent(t0, "gate");
        p.sent(t0 + Duration::from_secs(300), "replays");
        p.shown(t0 + Duration::from_secs(300));
        assert_eq!("replays", p.clicked(t0), "the first one was never on the screen");

        p.sent(t0, "gate");
        p.shown(t0);
        p.gone(t0);
        p.sent(t0, "replays");
        assert_eq!("replays", p.clicked(t0));

        let mut p = ClickPages::default();
        p.sent(t0, "gate");
        p.sent(t0 + Duration::from_secs(20), "replays");
        p.shown(t0 + Duration::from_secs(20));
        assert_eq!("replays", p.clicked(t0), "review of dc6a1389: one held back 20 s ago gave its page to the next");

        let mut p = ClickPages::default();
        p.sent(t0, "gate");
        p.shown(t0);
        p.sent(t0 + Duration::from_secs(1), "replays");
        p.sent(t0 + Duration::from_secs(2), "home");
        p.gone(t0 + Duration::from_secs(25));
        p.shown(t0 + Duration::from_secs(26));
        assert_eq!("replays", p.clicked(t0), "one that waits behind another keeps its page");
    }
}

#[cfg(test)]
mod balloon_queue_tests {
    use super::*;

    #[test]
    fn a_notification_is_sent_when_the_one_before_it_is_gone() {
        let _why = br_testwhy::why!("hand check 131: a click on a notification opened nothing while a newer one waited behind it; the newer one is now sent when the first is gone, and at the latest after five minutes");
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let b = |t: &str| (t.to_string(), String::new(), String::new());
        let title = |b: Option<Balloon>| b.map(|b| b.0);
        let mut q = BalloonQueue::default();
        q.push(b("first"));
        assert_eq!(Some("first"), title(q.next(t0)).as_deref(), "the first is sent at once");
        q.shown(t0);
        q.push(b("second"));
        q.push(b("third"));
        assert_eq!(None, q.next(at(3)), "the first is on the screen");
        assert_eq!(None, q.next(at(200)), "Windows keeps it on the screen while nobody uses the PC");
        q.gone();
        assert_eq!(Some("second"), title(q.next(at(201))).as_deref());
        assert!(q.is_waiting());
        assert_eq!(None, q.next(at(202)));
        assert_eq!(Some("third"), title(q.next(at(206))).as_deref(), "Windows never showed the second");
        q.shown(at(210));
        q.push(b("fourth"));
        assert_eq!(None, q.next(at(509)));
        assert_eq!(Some("fourth"), title(q.next(at(510))).as_deref(), "no word that the third is gone");
        assert!(!q.is_waiting());
    }

    #[test]
    fn the_panic_message_goes_first() {
        let _why = br_testwhy::why!("re-check of hand check 131: the panic message waited behind an older notification, and after the delete the screen still said that the history is kept; it now replaces the one on the screen and goes before the waiting ones");
        let t0 = Instant::now();
        let b = |t: &str| (t.to_string(), String::new(), String::new());
        let title = |b: Option<Balloon>| b.map(|b| b.0);
        let mut q = BalloonQueue::default();
        q.push(b("first"));
        q.next(t0);
        q.shown(t0);
        q.push(b("second"));
        let mut after = q.put_first(b("panic"));
        assert!(q.is_out(), "the first is on the screen and has to be taken back");
        assert_eq!(Some("panic"), title(after.next(t0)).as_deref());
        after.gone();
        assert_eq!(None, after.next(t0), "a late word that the first is gone does not count for the panic message");
        after.shown(t0);
        after.gone();
        assert_eq!(Some("second"), title(after.next(t0)).as_deref());
    }

    #[test]
    fn a_notification_that_arrives_during_the_panic_message_is_kept_sweep26_h7() {
        let _why = br_testwhy::why!("sweep 26 H7: a notification that arrived while the panic message took back the old one was lost; the arrivals go behind the waiting ones of the new queue");
        let t0 = Instant::now();
        let b = |t: &str| (t.to_string(), String::new(), String::new());
        let mut shared = BalloonQueue::default();
        shared.push(b("waiting"));
        let mut queue = shared.put_first(b("panic"));
        shared.push(b("arrived"));
        queue.add_arrivals(&mut shared);
        assert!(!shared.is_waiting(), "it must not be there twice");
        for want in ["panic", "waiting", "arrived"] {
            assert_eq!(Some(want), queue.next(t0).map(|b| b.0).as_deref());
            queue.shown(t0);
            queue.gone();
        }
        let source = include_str!("message_window.rs").split("#[cfg(test)]").next().unwrap();
        let body = source.split("pub fn notify_first").nth(1).unwrap().split("pub fn take_back_notification").next().unwrap();
        assert_eq!(2, body.matches("queue.add_arrivals(").count(), "before the old one is taken back and before the queue is put back");
    }

    #[test]
    fn the_panic_message_waits_until_the_cleared_one_is_gone() {
        let _why = br_testwhy::why!("round 2, check 131 and the measurement of 2027-01-02: Windows lost the panic message in 6 of 44 tries when it was sent right after the old one was cleared, and in 0 of 68 after half a second");
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut q = BalloonQueue::default().put_first(("panic".to_string(), String::new(), String::new()));
        q.hold(t0);
        assert_eq!(None, q.next(at(499)));
        assert!(q.is_waiting() && q.look_again_in(t0) < Duration::from_millis(600));
        assert!(q.next(at(500)).is_some());
        assert_eq!(Duration::from_secs(1), q.look_again_in(at(500)));
    }
}

#[cfg(test)]
mod hotkey_repeat_tests {
    use super::*;

    #[test]
    fn a_second_press_within_the_repeat_window_is_dropped() {
        let _why = br_testwhy::why!("MDang 2026-12-19 logs: each search hotkey press arrived as two WM_HOTKEY 5-270 ms apart; with 0.6.0 press-again-to-close the window opened then closed; HotkeyRepeatFilter drops a repeat of the same id within HOTKEY_REPEAT_MS");
        let mut f = HotkeyRepeatFilter::default();
        let t0 = Instant::now();
        assert!(f.accept(1, t0));
        assert!(!f.accept(1, t0 + Duration::from_millis(10)));
        assert!(!f.accept(1, t0 + Duration::from_millis(270)));
        assert!(f.accept(2, t0 + Duration::from_millis(20)));
        assert!(f.accept(1, t0 + Duration::from_millis(HOTKEY_REPEAT_MS + 1)));
    }
}
