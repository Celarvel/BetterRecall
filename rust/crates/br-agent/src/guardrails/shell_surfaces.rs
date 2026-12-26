// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Windows of the shell that can show pictures of other windows: Alt+Tab, Task View, taskbar previews, Snap Assist.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, FindWindowW};
use windows::core::{PCWSTR, w};

use crate::guardrails::window_inspector::{WindowInspector, WindowState};
use crate::native::{MASK_EVERYTHING, Rect, get_class_name};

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

#[derive(Default)]
pub struct ShellSurfaces {
    others: Vec<isize>,
}

impl ShellSurfaces {
    pub fn is_plain(class: &str) -> bool {
        PLAIN_CLASSES.contains(&class)
    }

    // PRIVACY: the class names of the shell change between Windows versions, so a shell window of an unknown class counts too; EnumWindows leaves these windows out, FindWindowEx does not.
    pub fn find_others() -> Self {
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
        Self { others }
    }

    // PRIVACY: a known surface covers everything: Task View moves windows over the whole screen, and a taskbar preview shows its window in place, on any screen.
    pub fn visible(&self) -> Vec<Rect> {
        let mut known = false;
        for &class in THUMBNAIL_CLASSES {
            each_window(class, |h| known |= shown_rect(h).is_some());
            if known {
                return vec![MASK_EVERYTHING];
            }
        }
        self.others.iter().filter_map(|&h| shown_rect(h)).collect()
    }
}

fn shown_rect(hwnd: isize) -> Option<Rect> {
    (WindowInspector::state(hwnd) == WindowState::Shown)
        .then(|| WindowInspector::try_get_bounds(hwnd))
        .flatten()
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
