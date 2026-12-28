// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Runs the speed test and the first compile of the models in a short helper process.
//! The worker may not start programs itself, so it asks through a named event and waits for a
//! second one; the helper ends when it is done and all its memory goes back with it.

use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::process::Child;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use br_contracts::PipeNames;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_EVENT, WAIT_OBJECT_0,
};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects,
};
use windows::core::PCWSTR;

use crate::native::to_wide_z;
use crate::util::AgentLog;

pub const HELPER_LIMIT: Duration = Duration::from_secs(600);
const KILL_WAIT_MS: u32 = 5000;

pub type HelperSpawn = Arc<dyn Fn() -> std::io::Result<Child> + Send + Sync>;

struct NamedEvent(HANDLE);

// SAFETY: an event handle may be used and closed from any thread.
unsafe impl Send for NamedEvent {}

impl NamedEvent {
    fn create(name: &str) -> Option<Self> {
        let wide = to_wide_z(name);
        // SAFETY: wide is NUL-terminated UTF-16 that outlives the call; the returned handle is owned by NamedEvent.
        let handle = unsafe { CreateEventW(None, true, false, PCWSTR(wide.as_ptr())) }.ok()?;
        // SAFETY: GetLastError has no preconditions and is read right after CreateEventW.
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let event = Self(handle);
        (!existed).then_some(event)
    }

    fn set(&self) {
        // SAFETY: self.0 is an open event handle owned by self.
        let _ = unsafe { SetEvent(self.0) };
    }
}

impl Drop for NamedEvent {
    fn drop(&mut self) {
        // SAFETY: self.0 is owned by self and closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub struct PrepareRequest {
    wanted: NamedEvent,
    done: NamedEvent,
}

impl PrepareRequest {
    pub fn create(worker_pipe: &str) -> Option<Self> {
        let (wanted, done) = PipeNames::prepare_events(worker_pipe);
        Some(Self {
            wanted: NamedEvent::create(&wanted)?,
            done: NamedEvent::create(&done)?,
        })
    }

    pub fn watch(self, worker: OwnedHandle, spawn: HelperSpawn) -> Option<JoinHandle<()>> {
        thread::Builder::new()
            .name("BetterRecall.PrepareHelper".to_string())
            .spawn(move || self.serve(&worker, &spawn))
            .map_err(|e| AgentLog::warn(&format!("no prepare helper thread: {}", e.kind())))
            .ok()
    }

    fn serve(self, worker: &OwnedHandle, spawn: &HelperSpawn) {
        let worker = HANDLE(worker.as_raw_handle());
        if wait_any(&[worker, self.wanted.0], INFINITE) != Some(1) {
            return;
        }
        let started = Instant::now();
        AgentLog::info("prepare helper: starting (speed test and first compile)");
        match spawn() {
            Ok(mut child) => {
                let helper = HANDLE(child.as_raw_handle());
                let limit = u32::try_from(HELPER_LIMIT.as_millis()).unwrap_or(INFINITE);
                let ended = wait_any(&[worker, helper], limit);
                if ended == Some(1) {
                    let code = child.wait().ok().and_then(|s| s.code());
                    let line = format!(
                        "prepare helper: ended with {} after {} ms",
                        code.map_or_else(|| "no exit code".to_string(), |c| c.to_string()),
                        started.elapsed().as_millis()
                    );
                    if code == Some(0) {
                        AgentLog::info(&line);
                    } else {
                        AgentLog::warn(&format!("{line}; the worker prepares its models itself"));
                    }
                } else {
                    let why = if ended == Some(0) { "the worker ended" } else { "it took too long" };
                    AgentLog::warn(&format!("prepare helper: stopped, {why}"));
                    let _ = child.kill();
                    let _ = wait_any(&[helper], KILL_WAIT_MS);
                }
            }
            Err(e) => AgentLog::warn(&format!(
                "prepare helper did not start ({}); the worker prepares its models itself",
                e.kind()
            )),
        }
        self.done.set();
    }
}

fn wait_any(handles: &[HANDLE], timeout_ms: u32) -> Option<usize> {
    // SAFETY: every handle in the slice is open for the duration of the call and owned by the caller.
    let WAIT_EVENT(r) = unsafe { WaitForMultipleObjects(handles, false, timeout_ms) };
    let i = r.checked_sub(WAIT_OBJECT_0.0)? as usize;
    (i < handles.len()).then_some(i)
}
