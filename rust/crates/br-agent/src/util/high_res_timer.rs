// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Sub-millisecond sleeps without raising the global timer resolution (`HighResTimer.cs`).

use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    WaitForSingleObject,
};

const TIMER_ALL_ACCESS: u32 = 0x001F_0003;

pub struct HighResTimer {
    handle: HANDLE,
}

// SAFETY: HANDLE is an owned Win32 waitable timer handle not bound to a thread, and HighResTimer is !Sync so only one thread uses or drops it.
unsafe impl Send for HighResTimer {}

impl Default for HighResTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl HighResTimer {
    pub fn new() -> Self {
        // SAFETY: All pointer arguments are None and the timer flags and access mask are valid Win32 constants.
        let h = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        }
        // SAFETY: Fallback creates a standard anonymous waitable timer with valid flags and no borrowed pointers.
        .or_else(|_| unsafe { CreateWaitableTimerExW(None, None, 0, TIMER_ALL_ACCESS) })
        .unwrap_or(HANDLE::default());
        Self { handle: h }
    }

    pub fn sleep(&self, hundred_ns: i64) {
        if hundred_ns <= 0 {
            return;
        }
        if self.handle.is_invalid() || self.handle.0.is_null() {
            thread::sleep(Duration::from_millis((hundred_ns / 10_000).max(1) as u64));
            return;
        }
        let due = -hundred_ns;
        // SAFETY: self.handle is a valid owned timer handle checked above, due is a valid stack i64, and no completion routine is supplied.
        let ok = unsafe { SetWaitableTimer(self.handle, &due, 0, None, None, false) };
        if ok.is_err() {
            thread::sleep(Duration::from_millis((hundred_ns / 10_000).max(1) as u64));
            return;
        }
        // SAFETY: self.handle is a valid owned waitable timer handle alive for the entire wait.
        unsafe {
            let _ = WaitForSingleObject(self.handle, INFINITE);
        }
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        if !self.handle.is_invalid() && !self.handle.0.is_null() {
            // SAFETY: self.handle is owned by self, verified valid and non-null, and cleared immediately after closing.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
            self.handle = HANDLE::default();
        }
    }
}
