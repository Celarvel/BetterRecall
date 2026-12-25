// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Keeps a Setup that hangs from cutting off the user's work later: while work runs, the agent owns the mutex that Setup needs before it closes BetterRecall.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use br_contracts::PipeNames;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

struct SetupMutex(HANDLE);

// SAFETY: the handle is an owned mutex handle that is never waited on, so it belongs to no thread, and is closed once in Drop.
unsafe impl Send for SetupMutex {}

impl Drop for SetupMutex {
    fn drop(&mut self) {
        // SAFETY: self.0 comes from CreateMutexW and is closed once here.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[derive(Default)]
struct State {
    mutex: Option<SetupMutex>,
    starting: usize,
}

pub struct SetupFence {
    home: PathBuf,
    state: Mutex<State>,
}

pub struct FenceUse(Arc<SetupFence>);

impl Drop for FenceUse {
    fn drop(&mut self) {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).starting -= 1;
    }
}

impl SetupFence {
    pub fn new(home: &Path) -> Arc<Self> {
        Arc::new(Self { home: home.to_path_buf(), state: Mutex::default() })
    }

    // LOCK: Setup takes this mutex before it tells the agent to quit and gives up when it exists, so exactly one of the two gets it. None: Setup was first and closes BetterRecall now, so no work may start.
    pub fn enter(self: &Arc<Self>) -> Option<FenceUse> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.mutex.is_none() {
            st.mutex = Some(create(&self.home)?);
        }
        st.starting += 1;
        Some(FenceUse(self.clone()))
    }

    pub fn leave_if(&self, is_free: impl FnOnce() -> bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.mutex.is_some() && st.starting == 0 && is_free() {
            st.mutex = None;
        }
    }

    pub fn is_setup_closing(&self) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.mutex.is_none() && crate::setup_running(&self.home)
    }
}

fn create(home: &Path) -> Option<SetupMutex> {
    let name: Vec<u16> = PipeNames::setup_mutex_for(home).encode_utf16().chain(Some(0)).collect();
    // SAFETY: the name is NUL-terminated and alive for the call; GetLastError is read right after it on the same thread.
    unsafe {
        let mutex = SetupMutex(CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()?);
        (GetLastError() != ERROR_ALREADY_EXISTS).then_some(mutex)
    }
}
