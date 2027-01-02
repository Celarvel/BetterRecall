// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! UI Automation client with time limits, shared by the checks of the guardrail thread.

use std::time::Instant;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2,
};
use windows::Win32::UI::WindowsAndMessaging::IsHungAppWindow;
use windows::core::Interface;

use crate::util::AgentLog;

pub const CONNECT_MS: u32 = 1_000;
pub const ANSWER_MS: u32 = 3_000;
pub const SLOW_MS: u128 = 1_000;
const UIA_E_TIMEOUT: u32 = 0x8013_1505;

pub fn client() -> Result<IUIAutomation, String> {
    // SAFETY: COM is initialized as MTA on the guardrail thread; both CLSIDs are standard in-proc classes.
    let uia: IUIAutomation = unsafe {
        CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
            .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
    }
    .map_err(|e| format!("CoCreateInstance CUIAutomation: {e}"))?;
    let limited = uia.cast::<IUIAutomation2>().and_then(|u| {
        // SAFETY: `u` is a live IUIAutomation2 on this MTA thread; both calls take plain numbers.
        unsafe {
            u.SetConnectionTimeout(CONNECT_MS)?;
            u.SetTransactionTimeout(ANSWER_MS)
        }
    });
    if let Err(e) = limited {
        AgentLog::warn_err("UI Automation runs without its own time limits", &e.to_string());
    }
    Ok(uia)
}

pub fn is_hung(hwnd: isize) -> bool {
    // SAFETY: IsHungAppWindow accepts any window handle and returns FALSE for invalid ones.
    unsafe { IsHungAppWindow(HWND(hwnd as *mut std::ffi::c_void)) }.as_bool()
}

pub fn no_answer(ms: u128, error: Option<u32>) -> bool {
    match error {
        Some(code) => code == UIA_E_TIMEOUT || ms >= u128::from(CONNECT_MS),
        None => ms >= u128::from(ANSWER_MS),
    }
}

pub fn timed<T>(check: &str, step: &str, call: impl FnOnce() -> windows::core::Result<T>) -> (windows::core::Result<T>, bool) {
    let t0 = Instant::now();
    let r = call();
    let ms = t0.elapsed().as_millis();
    let silent = no_answer(ms, r.as_ref().err().map(|e| e.code().0 as u32));
    if ms >= SLOW_MS {
        AgentLog::info(&format!(
            "slow window check: {check}, {step} took {ms} ms{}",
            if silent { ", no usable answer" } else { "" }
        ));
    }
    (r, silent)
}
