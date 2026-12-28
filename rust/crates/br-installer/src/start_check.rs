// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! After a silent update Setup stays until the new version runs. If it cannot start, the old version is put back, and
//! Setup shows the notification unless the old version does it.

use std::path::Path;
use std::time::{Duration, Instant};

use br_contracts::DataPaths;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_TIP, NIIF_RESPECT_QUIET_TIME, NIIF_WARNING, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, HICON, IMAGE_ICON, LR_SHARED, LoadImageW, MSG, PM_REMOVE, PeekMessageW,
    WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::{PCWSTR, w};

use crate::lang;
use crate::log::log_line;
use crate::rollback::{Kept, app_tells_it};
use crate::running::agent_running;
use crate::strings;
use crate::wizard::ids::IDI_APP_ICON;
use crate::Ctx;

const STEADY_FOR: Duration = Duration::from_secs(10);
const START_WITHIN: Duration = Duration::from_secs(45);
const POLL: Duration = Duration::from_millis(250);
const SHOWN_FOR: Duration = Duration::from_secs(30);
const NOTICE_ID: &str = "updateFailed";

pub fn runs_steadily(is_running: &dyn Fn() -> bool, steady: Duration, limit: Duration, poll: Duration) -> bool {
    let started = Instant::now();
    let mut since = None;
    while started.elapsed() < limit {
        if is_running() {
            if since.get_or_insert_with(Instant::now).elapsed() >= steady {
                return true;
            }
        } else {
            since = None;
        }
        std::thread::sleep(poll);
    }
    false
}

pub fn version_starts(ctx: &Ctx, version: &str, start_again: &dyn Fn() -> bool) -> bool {
    let runs = || runs_steadily(&|| agent_running(ctx), STEADY_FOR, START_WITHIN, POLL);
    if runs() {
        return true;
    }
    log_line(&ctx.home, &format!("{version}: BetterRecall does not keep running; starting it once more"));
    if start_again() && runs() {
        return true;
    }
    log_line(&ctx.home, &format!("{version}: BetterRecall does not start"));
    false
}

fn is_recording_off(home: &Path) -> bool {
    std::fs::read_to_string(DataPaths::settings_file(home))
        .ok()
        .and_then(|s| br_contracts::parse_jsonc_object(&s).ok())
        .is_some_and(|s| s.get("capture").and_then(|c| c.get("enabled")).and_then(|e| e.as_bool()) == Some(false))
}

pub fn tell_put_back(ctx: &Ctx, kept: &Kept, is_running: bool) {
    if is_running && app_tells_it(&ctx.home, &kept.new) {
        log_line(&ctx.home, &format!("{} runs again and tells the user itself", kept.old));
        return;
    }
    tell(ctx, || match is_running {
        true if is_recording_off(&ctx.home) => strings::update_put_back_off(&kept.new, &kept.old),
        true => strings::update_put_back(&kept.new, &kept.old),
        false => strings::update_put_back_not_running(&kept.new, &kept.old),
    });
}

pub fn is_muted(settings: &str) -> bool {
    br_contracts::parse_jsonc_object(settings)
        .ok()
        .and_then(|s| s.get("notifications")?.get("muted")?.as_array().map(|m| m.iter().any(|id| id.as_str() == Some(NOTICE_ID))))
        .unwrap_or(false)
}

pub fn tell_not_started(ctx: &Ctx, version: &str) {
    tell(ctx, || strings::update_not_started(version));
}

fn tell(ctx: &Ctx, text: impl FnOnce() -> String) {
    if std::fs::read_to_string(DataPaths::settings_file(&ctx.home)).is_ok_and(|s| is_muted(&s)) {
        log_line(&ctx.home, "the notification about it is turned off");
        return;
    }
    lang::set_current(lang::index_of(lang::initial_code(&ctx.home)));
    let text = text();
    log_line(&ctx.home, &format!("telling the user: {text}"));
    if !show_notice(strings::update_failed_title(), &text) {
        log_line(&ctx.home, "the notification about it could not be shown");
    }
}

fn copy_to(dst: &mut [u16], text: &str) {
    let room = dst.len() - 1;
    let mut at = 0;
    for c in text.chars() {
        let mut buf = [0u16; 2];
        let units = c.encode_utf16(&mut buf);
        if at + units.len() > room {
            break;
        }
        dst[at..at + units.len()].copy_from_slice(units);
        at += units.len();
    }
    dst[at] = 0;
}

fn show_notice(title: &str, body: &str) -> bool {
    // SAFETY: plain Win32 calls on this thread; the window and the tray icon made here are removed before the return, and
    // `data` outlives every call that reads it.
    unsafe {
        let module = GetModuleHandleW(None).map(|m| HINSTANCE(m.0)).ok();
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("BetterRecall Setup"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None::<HWND>,
            None,
            module,
            None,
        ) else {
            return false;
        };
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_INFO | NIF_TIP,
            dwInfoFlags: NIIF_WARNING | NIIF_RESPECT_QUIET_TIME,
            ..Default::default()
        };
        if let Ok(icon) = LoadImageW(module, PCWSTR(IDI_APP_ICON as usize as *const u16), IMAGE_ICON, 0, 0, LR_SHARED) {
            data.hIcon = HICON(icon.0);
            data.uFlags |= NIF_ICON;
        }
        copy_to(&mut data.szTip, "BetterRecall");
        copy_to(&mut data.szInfoTitle, title);
        copy_to(&mut data.szInfo, body);
        let shown = Shell_NotifyIconW(NIM_ADD, &data).as_bool();
        let started = Instant::now();
        while shown && started.elapsed() < SHOWN_FOR {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if shown {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
        let _ = DestroyWindow(hwnd);
        shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_version_that_starts_and_ends_again_does_not_count_as_started() {
        let _why = br_testwhy::why!("0.8.0 update result, verified 2026-12-28: a new version that crashes at start cannot report it, so Setup checks that it keeps running and tells the user, unless that notification is off");
        let ms = Duration::from_millis;
        assert!(runs_steadily(&|| true, ms(40), ms(2000), ms(5)));
        let calls = Cell::new(0);
        let crashes = || {
            calls.set(calls.get() + 1);
            calls.get() % 3 != 0
        };
        assert!(!runs_steadily(&crashes, ms(200), ms(600), ms(5)));
        assert!(!runs_steadily(&|| false, ms(40), ms(100), ms(5)));
        assert!(is_muted("{ // c\n \"notifications\": { \"muted\": [\"panic\", \"updateFailed\"] } }"));
        assert!(!is_muted("{ \"notifications\": { \"muted\": [\"updateInstalled\"] } }") && !is_muted("{") && !is_muted("{}"));
    }
}
