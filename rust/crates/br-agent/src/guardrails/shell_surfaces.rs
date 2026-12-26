// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Windows of the shell that can show pictures of other windows: Alt+Tab, Task View, taskbar previews, Snap Assist.

use br_contracts::PrivacySettings;
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetWindowRgnBox, MONITOR_DEFAULTTONULL, MonitorFromRect, RGN_ERROR};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetLayeredWindowAttributes, GetWindowRect, LAYERED_WINDOW_ATTRIBUTES_FLAGS,
    LWA_ALPHA,
};
use windows::core::{PCWSTR, w};

use crate::guardrails::policy::GuardrailPolicy;
use crate::guardrails::window_inspector::{WindowInspector, WindowState};
use crate::native::{MASK_EVERYTHING, Rect, get_class_name, get_window_text};

const THUMBNAIL_CLASSES: &[PCWSTR] = &[
    w!("XamlExplorerHostIslandWindow"),
    w!("XamlExplorerHostIslandWindow_WASDK"),
    w!("MultitaskingViewFrame"),
    w!("TaskListThumbnailWnd"),
    w!("AltTabThumbnailWnd"),
    w!("TaskSwitcherWnd"),
    w!("LivePreviewWindow"),
    w!("AppThumbnailWindow"),
];

const TAB_CLASS: PCWSTR = w!("Windows.Internal.Shell.TabProxyWindow");

const PLAIN_CLASSES: &[&str] = &[
    "#32768",
    "#32770",
    "ApplicationFrameWindow",
    "CabinetWClass",
    "DummyDWMListenerWindow",
    "EdgeUiInputTopWndClass",
    "EdgeUiInputWndClass",
    "ExploreWClass",
    "NotifyIconOverflowWindow",
    "OperationStatusWindow",
    "Progman",
    "Shell_SecondaryTrayWnd",
    "Shell_TrayWnd",
    "SystemTray_Main",
    "Windows.Internal.Shell.TabProxyWindow",
    "WorkerW",
    "tooltips_class32",
];

pub struct ShellSurfaces {
    others: Vec<isize>,
    on_screen: fn(Rect) -> bool,
}

impl Default for ShellSurfaces {
    fn default() -> Self {
        Self {
            others: Vec::new(),
            on_screen: on_a_monitor,
        }
    }
}

impl ShellSurfaces {
    pub fn is_plain(class: &str) -> bool {
        PLAIN_CLASSES.contains(&class)
    }

    // PRIVACY: the class names of the shell change between Windows versions, so a shell window of an unknown class counts too; EnumWindows leaves these windows out, FindWindowEx does not.
    pub fn find_others(self) -> Self {
        // SAFETY: FindWindowW only reads the static class name.
        let tray = unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) };
        let shell = tray.map_or(0, |h| WindowInspector::window_pid(h.0 as isize));
        let mut others = Vec::new();
        if shell != 0 {
            each_window(PCWSTR::null(), |h| {
                if WindowInspector::window_pid(h) == shell && !Self::is_plain(&get_class_name(h)) {
                    others.push(h);
                }
            });
        }
        Self { others, ..self }
    }

    pub fn fresh(&self) -> Self {
        Self {
            others: Vec::new(),
            on_screen: self.on_screen,
        }
    }

    #[doc(hidden)]
    pub fn counting_off_screen() -> Self {
        Self {
            on_screen: |_| true,
            ..Self::default()
        }
    }

    // PRIVACY: Edge gives each tab a hidden window of its own with the title of the page, and Alt+Tab can show a picture of a tab that is not in front.
    pub fn denied_tab(p: &PrivacySettings) -> bool {
        if p.deny_title_patterns.iter().all(|t| t.trim().is_empty()) {
            return false;
        }
        let mut found = false;
        each_window(TAB_CLASS, |h| {
            found = found || GuardrailPolicy::title_matches(&get_window_text(h), &p.deny_title_patterns);
        });
        found
    }

    // PRIVACY: a known surface covers everything: Task View moves windows over the whole screen, and a taskbar preview shows its window in place, on any screen.
    pub fn visible(&self) -> Vec<Rect> {
        let mut known = false;
        for &class in THUMBNAIL_CLASSES {
            each_window(class, |h| known |= self.shown_rect(h).is_some());
            if known {
                return vec![MASK_EVERYTHING];
            }
        }
        self.others.iter().filter_map(|&h| self.shown_rect(h)).collect()
    }

    // PRIVACY: Explorer can leave a surface behind that counts as shown for good; one that cannot show a picture is ignored, every other one is masked.
    fn shown_rect(&self, hwnd: isize) -> Option<Rect> {
        if WindowInspector::state(hwnd) != WindowState::Shown || is_transparent(hwnd) {
            return None;
        }
        let r = visible_part(hwnd)?;
        (WindowInspector::is_visible_size(r) && (self.on_screen)(r)).then_some(r)
    }
}

fn on_a_monitor(r: Rect) -> bool {
    let rect = RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
    // SAFETY: MonitorFromRect only reads the RECT, which lives on this stack.
    !unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) }.is_invalid()
}

fn is_transparent(hwnd: isize) -> bool {
    let (mut alpha, mut flags) = (255u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
    let mut key = COLORREF(0);
    // SAFETY: the HWND is validated by the call and the out-pointers are valid on this stack.
    unsafe {
        GetLayeredWindowAttributes(HWND(hwnd as *mut _), Some(&mut key), Some(&mut alpha), Some(&mut flags))
    }
    .is_ok()
        && flags.contains(LWA_ALPHA)
        && alpha == 0
}

// PRIVACY: the window of a taskbar preview is as large as the screen; its region is the preview.
fn visible_part(hwnd: isize) -> Option<Rect> {
    let h = HWND(hwnd as *mut _);
    let (mut region, mut win) = (RECT::default(), RECT::default());
    // SAFETY: both RECTs are valid out-pointers on this stack and the calls validate the HWND.
    unsafe {
        if GetWindowRgnBox(h, &mut region) == RGN_ERROR || GetWindowRect(h, &mut win).is_err() {
            return WindowInspector::try_get_bounds(hwnd);
        }
    }
    Some(Rect::new(
        win.left + region.left,
        win.top + region.top,
        win.left + region.right,
        win.top + region.bottom,
    ))
}

fn each_window(class: PCWSTR, mut f: impl FnMut(isize)) {
    let mut prev: Option<HWND> = None;
    for _ in 0..20_000 {
        // SAFETY: FindWindowExW validates `prev` and only reads the static class name.
        match unsafe { FindWindowExW(None, prev, class, PCWSTR::null()) } {
            Ok(h) if !h.0.is_null() => {
                f(h.0 as isize);
                prev = Some(h);
            }
            _ => return,
        }
    }
}
