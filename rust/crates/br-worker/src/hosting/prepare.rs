// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Asks the agent to run the speed test and the first compile in a helper process, and waits.
//! The worker then loads the saved result, so it never holds the memory of that work.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use br_contracts::PipeNames;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForSingleObject,
};
use windows::core::PCWSTR;

use crate::hosting::Log;

const WAIT_LIMIT: Duration = Duration::from_secs(620);

static AGENT_PIPE: Mutex<Option<String>> = Mutex::new(None);

struct Event(HANDLE);

impl Event {
    fn open(name: &str, access: windows::Win32::System::Threading::SYNCHRONIZATION_ACCESS_RIGHTS) -> Option<Self> {
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: wide is NUL-terminated UTF-16 that outlives the call; the returned handle is owned by Event.
        unsafe { OpenEventW(access, false, PCWSTR(wide.as_ptr())) }.ok().map(Self)
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: self.0 is owned by self and closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub fn allow_helper(pipe: &str) {
    *AGENT_PIPE.lock().unwrap_or_else(|e| e.into_inner()) = Some(pipe.to_string());
}

pub fn run_in_helper() -> bool {
    let Some(pipe) = AGENT_PIPE.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return false;
    };
    let (wanted, done) = PipeNames::prepare_events(&pipe);
    let (Some(wanted), Some(done)) = (
        Event::open(&wanted, EVENT_MODIFY_STATE),
        Event::open(&done, SYNCHRONIZATION_SYNCHRONIZE),
    ) else {
        Log::info("prepare helper not offered by the agent; preparing the models here");
        return false;
    };
    let started = Instant::now();
    Log::info("no saved choice for these models: a helper process tests and compiles them");
    // SAFETY: wanted.0 is an open event handle with EVENT_MODIFY_STATE access.
    if unsafe { SetEvent(wanted.0) }.is_err() {
        return false;
    }
    let limit = u32::try_from(WAIT_LIMIT.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: done.0 is an open event handle with SYNCHRONIZE access for the whole wait.
    let ended = unsafe { WaitForSingleObject(done.0, limit) } == WAIT_OBJECT_0;
    Log::info(&format!(
        "prepare helper {} after {} ms",
        if ended { "finished" } else { "did not answer" },
        started.elapsed().as_millis()
    ));
    ended
}
