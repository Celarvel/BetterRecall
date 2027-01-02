// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Win32 window enumeration for guardrails (`WindowInspector.cs`).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex};

use br_contracts::PrivacySettings;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetForegroundWindow,
    GetWindow, GetWindowDisplayAffinity, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, WDA_NONE, WS_EX_APPWINDOW,
    WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

use crate::guardrails::policy::{BadgeResult, GuardDecision, GuardReason, GuardrailPolicy, WindowInfo};
use crate::privacy::window_text::TitledWindow;
use crate::native::{
    Rect, get_class_name, get_window_text, is_cloaked, tick_count64,
};

#[derive(Debug, Clone)]
pub struct MonitorTop {
    pub monitor: i32,
    pub window: Option<WindowInfo>,
    pub denied_visible: bool,
}

#[derive(Debug, Clone)]
pub struct GuardSnapshot {
    pub taken_at_ms: i64,
    pub foreground: Option<WindowInfo>,
    pub decision: GuardDecision,
    pub badge: BadgeResult,
    pub any_affinity: bool,
    pub mask_rects: Vec<Rect>,
    pub per_monitor: HashMap<i32, MonitorTop>,
    pub site: String,
    pub secrets: Option<Vec<Rect>>,
    pub fg_epoch: i64,
    pub is_closed_sentinel: bool,
    pub probes_off: bool,
}

impl GuardSnapshot {
    pub fn closed() -> Self {
        Self {
            taken_at_ms: 0,
            foreground: None,
            decision: GuardDecision::deny(GuardReason::NoForeground),
            badge: BadgeResult::NotChecked,
            any_affinity: false,
            mask_rects: Vec::new(),
            per_monitor: HashMap::new(),
            site: String::new(),
            secrets: None,
            fg_epoch: 0,
            is_closed_sentinel: true,
            probes_off: false,
        }
    }

    pub fn foreground_moved() -> Self {
        Self {
            decision: GuardDecision::deny(GuardReason::ForegroundChanged),
            ..Self::closed()
        }
    }

    pub fn secret_rects(&self) -> &[Rect] {
        self.secrets.as_deref().unwrap_or(&[])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowState {
    Shown,
    Minimized,
    Cloaked,
    Hidden,
    Gone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnshownWindow {
    pub hwnd: isize,
    pub state: WindowState,
    pub certain: bool,
}

pub struct ScanResult {
    pub any_affinity: bool,
    pub denied: Vec<(isize, Rect)>,
    pub allowed: Vec<isize>,
    pub unshown: Vec<UnshownWindow>,
    pub per_monitor: HashMap<i32, MonitorTop>,
}

type PathCache = HashMap<(u32, u64), (String, i64)>;
static PATH_CACHE: LazyLock<Mutex<PathCache>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static LISTED_NAMES: LazyLock<Mutex<(i64, HashMap<u32, String>)>> =
    LazyLock::new(|| Mutex::new((i64::MIN / 2, HashMap::new())));

const DESKTOP_CLASSES: [&str; 2] = ["Progman", "WorkerW"];

pub(crate) const SHELL_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Windows.UI.Core.CoreWindow",
    "NotifyIconOverflowWindow",
];

pub struct WindowInspector;

impl WindowInspector {
    pub fn describe(hwnd: isize) -> Option<WindowInfo> {
        if hwnd == 0 {
            return None;
        }
        let h = HWND(hwnd as *mut c_void);
        // SAFETY: GetAncestor validates the HWND internally and returns null for invalid handles.
        let root = unsafe { GetAncestor(h, GA_ROOT) };
        let eff = if root.0.is_null() { hwnd } else { root.0 as isize };
        let class_name = get_class_name(eff);
        let pid = Self::app_pid(eff, &class_name);
        Some(WindowInfo {
            hwnd: eff,
            pid,
            exe_path: Self::process_path(pid),
            title: get_window_text(eff),
            class_name,
        })
    }

    pub const STORE_FRAME_CLASS: &'static str = "ApplicationFrameWindow";

    pub fn app_pid(hwnd: isize, class_name: &str) -> u32 {
        Self::app_pid_with(class_name, Self::window_pid(hwnd), || {
            // SAFETY: FindWindowExW validates the parent HWND and the class name is a static NUL-terminated string.
            let core = unsafe {
                FindWindowExW(
                    Some(HWND(hwnd as *mut c_void)),
                    None,
                    w!("Windows.UI.Core.CoreWindow"),
                    PCWSTR::null(),
                )
            };
            core.map_or_else(|_| Self::detached_core_pid(hwnd), |c| Self::window_pid(c.0 as isize))
        })
    }

    // PRIVACY: while a Store app is minimized or suspended its core window is a top-level window of its own with the title of the frame.
    fn detached_core_pid(frame: isize) -> u32 {
        let title = get_window_text(frame);
        if title.is_empty() {
            return 0;
        }
        // SAFETY: the class name is a static NUL-terminated string and the title is a live HSTRING.
        let core = unsafe {
            FindWindowExW(None, None, w!("Windows.UI.Core.CoreWindow"), &HSTRING::from(title.as_str()))
        };
        core.map_or(0, |c| Self::window_pid(c.0 as isize))
    }

    // PRIVACY: a Store app's window belongs to ApplicationFrameHost, so exclusions must look at the app that owns the core window inside it.
    pub fn app_pid_with(class_name: &str, frame_pid: u32, core_pid: impl FnOnce() -> u32) -> u32 {
        if class_name != Self::STORE_FRAME_CLASS {
            return frame_pid;
        }
        match core_pid() {
            0 => frame_pid,
            pid => pid,
        }
    }

    pub fn foreground() -> Option<WindowInfo> {
        // SAFETY: GetForegroundWindow has no pointer preconditions.
        let hwnd = unsafe { GetForegroundWindow() };
        Self::describe(hwnd.0 as isize)
    }

    pub fn foreground_root() -> isize {
        // SAFETY: GetForegroundWindow has no pointer preconditions.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            return 0;
        }
        // SAFETY: GetAncestor validates `hwnd` internally.
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        if root.0.is_null() {
            hwnd.0 as isize
        } else {
            root.0 as isize
        }
    }

    pub fn process_path(pid: u32) -> String {
        let path = Self::process_path_with(
            pid,
            crate::native::get_process_creation_time,
            crate::native::get_process_image_path,
        );
        if path.is_empty() && pid != 0 {
            Self::listed_name(pid)
        } else {
            path
        }
    }

    // PRIVACY: Windows can refuse the path of another account's program; its file name from the process list still lets app exclusions and the private window check work.
    fn listed_name(pid: u32) -> String {
        let now = tick_count64();
        let mut cache = LISTED_NAMES.lock().unwrap_or_else(|e| e.into_inner());
        let age = now - cache.0;
        if age >= 2_000 || (age >= 250 && !cache.1.contains_key(&pid)) {
            *cache = (now, crate::native::list_processes().into_iter().collect());
        }
        cache.1.get(&pid).cloned().unwrap_or_default()
    }

    pub fn process_path_with<C, P>(pid: u32, creation_of: C, path_of: P) -> String
    where
        C: Fn(u32) -> Option<u64>,
        P: Fn(u32) -> Option<String>,
    {
        if pid == 0 {
            return String::new();
        }
        let Some(creation) = creation_of(pid) else {
            return path_of(pid).unwrap_or_default();
        };
        let now = tick_count64();
        {
            let cache = PATH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((cached_path, at)) = cache.get(&(pid, creation))
                && now.saturating_sub(*at) < 30_000
            {
                return cached_path.clone();
            }
        }
        let path = path_of(pid).unwrap_or_default();
        if path.is_empty() {
            return path;
        }
        let mut cache = PATH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() > 512 {
            cache.clear();
        }
        cache.insert((pid, creation), (path.clone(), now));
        path
    }

    #[doc(hidden)]
    pub fn clear_path_cache() {
        PATH_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn top_level_windows() -> Vec<isize> {
        let mut list: Vec<isize> = Vec::with_capacity(256);
        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: EnumWindows invokes `enum_proc` synchronously on this thread with `lparam` pointing to the stack `list` Vec.
            let vec = unsafe { &mut *(lparam.0 as *mut Vec<isize>) };
            vec.push(hwnd.0 as isize);
            BOOL(1)
        }
        // SAFETY: `list` stays live and exclusively borrowed by `enum_proc` for the synchronous duration of EnumWindows.
        unsafe {
            let _ = EnumWindows(Some(enum_proc), LPARAM((&raw mut list) as isize));
        }
        list
    }

    pub fn windows_over_desktop() -> Option<Vec<Rect>> {
        let (over, desktop) = Self::shown_over_desktop();
        desktop.then(|| over.into_iter().map(|w| w.1).collect())
    }

    pub fn titled_over_desktop() -> Vec<TitledWindow> {
        let rule_wants_app = crate::host::gate_signals::wants(crate::host::gate_signals::WANT_BLOCKED);
        let app = |hwnd| {
            if rule_wants_app {
                super::service::app_name(&Self::process_path(Self::app_pid(hwnd, &get_class_name(hwnd))))
            } else {
                String::new()
            }
        };
        Self::shown_over_desktop()
            .0
            .into_iter()
            .map(|(hwnd, area)| TitledWindow { hwnd, area, title: get_window_text(hwnd), app: app(hwnd) })
            .collect()
    }

    fn shown_over_desktop() -> (Vec<(isize, Rect)>, bool) {
        let mut over = Vec::new();
        for hwnd in Self::top_level_windows() {
            if Self::state(hwnd) != WindowState::Shown {
                continue;
            }
            let Some(r) = Self::try_get_bounds(hwnd) else {
                continue;
            };
            let class = get_class_name(hwnd);
            if DESKTOP_CLASSES.contains(&class.as_str()) && r.width() >= 640 && r.height() >= 480 {
                return (over, true);
            }
            // SAFETY: GetWindowLongPtrW validates the HWND internally.
            let style = unsafe { GetWindowLongPtrW(HWND(hwnd as *mut c_void), GWL_EXSTYLE) } as u32;
            let clicks_go_through = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
            if style & clicks_go_through != clicks_go_through {
                over.push((hwnd, r));
            }
        }
        (over, false)
    }

    pub fn state(hwnd: isize) -> WindowState {
        let h = HWND(hwnd as *mut c_void);
        // SAFETY: IsWindowVisible, IsWindow and IsIconic validate `h` internally.
        unsafe {
            if !IsWindowVisible(h).as_bool() {
                return if IsWindow(Some(h)).as_bool() { WindowState::Hidden } else { WindowState::Gone };
            }
            if IsIconic(h).as_bool() {
                return WindowState::Minimized;
            }
        }
        if is_cloaked(hwnd) { WindowState::Cloaked } else { WindowState::Shown }
    }

    pub const MIN_VISIBLE_PX: i32 = 16;

    pub fn is_visible_size(r: Rect) -> bool {
        r.width() >= Self::MIN_VISIBLE_PX && r.height() >= Self::MIN_VISIBLE_PX
    }

    // PRIVACY: menus, tooltips and dialogs come and go inside their window; only main windows are animated by the shell.
    pub fn is_main_window(hwnd: isize) -> bool {
        let h = HWND(hwnd as *mut c_void);
        // SAFETY: GetWindowLongPtrW and GetWindow validate `h` internally.
        let (style, owner) = unsafe { (GetWindowLongPtrW(h, GWL_EXSTYLE) as u32, GetWindow(h, GW_OWNER)) };
        style & WS_EX_APPWINDOW.0 != 0
            || (style & WS_EX_TOOLWINDOW.0 == 0 && owner.map_or(true, |o| o.0.is_null()))
    }

    // PRIVACY: Some(true) is excluded or private, Some(false) cannot be judged while it is not shown: a browser window is only probed while it is shown, and a Store app without a core window has no program to look at.
    pub fn judge_unshown(
        w: &WindowInfo,
        p: &PrivacySettings,
        own: bool,
        private_check: bool,
    ) -> Option<bool> {
        if SHELL_CLASSES.contains(&w.class_name.as_str()) {
            return None;
        }
        if GuardrailPolicy::match_deny_lists(w, p) != GuardReason::None
            || (!own && private_check && GuardrailPolicy::is_private_firefox(w))
        {
            return Some(true);
        }
        let browser = private_check
            && !w.title.is_empty()
            && GuardrailPolicy::is_chromium_browser(w.process_name());
        let store = w.class_name == Self::STORE_FRAME_CLASS
            && w.process_name().eq_ignore_ascii_case("ApplicationFrameHost.exe");
        (!own && (browser || store)).then_some(false)
    }

    // PRIVACY: suspended Store apps keep cloaked frames all the time; nobody sees those before they are shown and checked.
    pub fn counts_unchecked(state: WindowState, class: &str) -> bool {
        state == WindowState::Minimized
            || (state == WindowState::Cloaked && class != Self::STORE_FRAME_CLASS)
    }

    pub fn titled_owner(hwnd: isize) -> Option<(isize, String)> {
        let mut cur = hwnd;
        for _ in 0..8 {
            // SAFETY: GetWindow validates the HWND internally and returns an error for invalid handles.
            let owner = unsafe { GetWindow(HWND(cur as *mut c_void), GW_OWNER) }.ok()?.0 as isize;
            if owner == 0 || owner == cur {
                return None;
            }
            let title = get_window_text(owner);
            if !title.is_empty() {
                return Some((owner, title));
            }
            cur = owner;
        }
        None
    }

    pub fn sibling_windows(hwnd: isize) -> Vec<isize> {
        let pid = Self::window_pid(hwnd);
        if pid == 0 {
            return Vec::new();
        }
        Self::top_level_windows()
            .into_iter()
            .filter(|&h| {
                h != hwnd
                    && Self::window_pid(h) == pid
                    // SAFETY: IsWindowVisible validates the HWND internally.
                    && unsafe { IsWindowVisible(HWND(h as *mut c_void)) }.as_bool()
                    && !get_window_text(h).is_empty()
            })
            .collect()
    }

    pub(crate) fn window_pid(hwnd: isize) -> u32 {
        let mut pid = 0u32;
        // SAFETY: GetWindowThreadProcessId validates the HWND and `pid` is a valid stack out-pointer.
        unsafe {
            let _ = GetWindowThreadProcessId(HWND(hwnd as *mut c_void), Some(&mut pid));
        }
        pid
    }

    pub fn try_get_bounds(hwnd: isize) -> Option<Rect> {
        let h = HWND(hwnd as *mut c_void);
        let mut rect = RECT::default();
        // SAFETY: `rect` is a valid stack `RECT` matching `size_of::<RECT>()` for both DwmGetWindowAttribute and GetWindowRect.
        let ok = unsafe {
            DwmGetWindowAttribute(
                h,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut rect).cast::<c_void>(),
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok()
                || GetWindowRect(h, &mut rect).is_ok()
        };
        if ok {
            let r = Rect::from_win32(rect);
            if r.width() > 0 && r.height() > 0 {
                return Some(r);
            }
        }
        None
    }

    pub fn scan<F>(
        p: &PrivacySettings,
        install_dir: &str,
        own_pid: u32,
        monitors: &[(i32, Rect)],
        mut is_private: Option<F>,
    ) -> ScanResult
    where
        F: FnMut(&WindowInfo) -> bool,
    {
        let mut any_affinity = false;
        let mut denied_windows = Vec::new();
        let mut allowed = Vec::new();
        let mut unshown = Vec::new();
        let is_own = |pid: u32, exe: &str| {
            pid == own_pid
                || (!install_dir.is_empty()
                    && exe.len() >= install_dir.len()
                    && exe.is_char_boundary(install_dir.len())
                    && exe[..install_dir.len()].eq_ignore_ascii_case(install_dir))
        };
        let mut tops: HashMap<i32, WindowInfo> = HashMap::new();
        let mut denied: HashMap<i32, bool> = HashMap::new();

        for hwnd in Self::top_level_windows() {
            let h = HWND(hwnd as *mut c_void);
            let state = Self::state(hwnd);
            if state == WindowState::Hidden {
                if Self::is_main_window(hwnd) {
                    unshown.push(UnshownWindow { hwnd, state, certain: false });
                }
                continue;
            }
            if state != WindowState::Shown {
                if (state == WindowState::Minimized || Self::is_main_window(hwnd))
                    && let Some(w) = Self::describe(hwnd)
                    && let Some(certain) =
                        Self::judge_unshown(&w, p, is_own(w.pid, &w.exe_path), is_private.is_some())
                    && (certain || Self::counts_unchecked(state, &w.class_name))
                {
                    unshown.push(UnshownWindow { hwnd, state, certain });
                }
                continue;
            }
            let Some(r) = Self::try_get_bounds(hwnd) else {
                continue;
            };
            let cls = get_class_name(hwnd);
            let pid = Self::app_pid(hwnd, &cls);
            let exe = Self::process_path(pid);
            let own = is_own(pid, &exe);
            let mut aff = 0u32;
            // PRIVACY: detect non-WDA_NONE display affinity on other apps so capture pauses when DRM or anti-capture windows are visible.
            if !own
                // SAFETY: GetWindowDisplayAffinity validates `h` and `aff` is a valid stack out-pointer.
                && unsafe { GetWindowDisplayAffinity(h, &mut aff) }.is_ok()
                && aff != WDA_NONE.0
            {
                any_affinity = true;
            }
            if SHELL_CLASSES.contains(&cls.as_str()) {
                continue;
            }
            let title = get_window_text(hwnd);
            let info = WindowInfo {
                hwnd,
                pid,
                exe_path: exe,
                title: title.clone(),
                class_name: cls,
            };
            let deny = GuardrailPolicy::match_deny_lists(&info, p) != GuardReason::None
                || (!own && is_private.as_mut().is_some_and(|f| f(&info)));
            // PRIVACY: mask every visible denied or private window in replay and mark intersecting monitors as denied_visible.
            if deny {
                denied_windows.push((hwnd, r));
            } else {
                allowed.push(hwnd);
            }
            // SAFETY: GetWindowLongPtrW validates `h` internally.
            let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
            let tool = (ex_style & WS_EX_TOOLWINDOW.0) != 0;
            for &(index, mb) in monitors {
                if !intersects(r, mb) {
                    continue;
                }
                if deny {
                    denied.insert(index, true);
                }
                if !tops.contains_key(&index)
                    && !tool
                    && !own
                    && !title.is_empty()
                    && covers(r, mb)
                {
                    tops.insert(index, info.clone());
                }
            }
        }

        let mut per_monitor = HashMap::new();
        for &(index, _) in monitors {
            per_monitor.insert(
                index,
                MonitorTop {
                    monitor: index,
                    window: tops.remove(&index),
                    denied_visible: denied.get(&index).copied().unwrap_or(false),
                },
            );
        }
        ScanResult {
            any_affinity,
            denied: denied_windows,
            allowed,
            unshown,
            per_monitor,
        }
    }
}

pub(crate) fn intersects(a: Rect, b: Rect) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn covers(w: Rect, m: Rect) -> bool {
    let cx = (m.left + m.right) / 2;
    let cy = (m.top + m.bottom) / 2;
    w.left <= cx && cx < w.right && w.top <= cy && cy < w.bottom
}
