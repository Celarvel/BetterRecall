// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Windows job object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (`KillOnCloseJob.cs`).

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};

pub struct KillOnCloseJob {
    handle: AtomicIsize,
}

impl KillOnCloseJob {
    pub fn try_create() -> Option<Self> {
        Self::try_create_with(JOB_OBJECT_LIMIT(0))
    }

    pub fn try_create_with(extra: JOB_OBJECT_LIMIT) -> Option<Self> {
        // SAFETY: Both optional pointers are None, creating an anonymous owned job object handle.
        let h = unsafe { CreateJobObjectW(None, None) }.ok()?;
        let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | extra,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: h is a valid owned job handle and info is an initialized struct whose exact byte size is passed.
        let ok = unsafe {
            SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast::<c_void>(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok.is_err() {
            // SAFETY: h was just returned by CreateJobObjectW and is closed once on this error path.
            unsafe {
                let _ = CloseHandle(h);
            }
            return None;
        }
        Some(Self {
            handle: AtomicIsize::new(h.0 as isize),
        })
    }

    pub unsafe fn assign(&self, process_handle: HANDLE) -> bool {
        let h = self.handle.load(Ordering::Acquire);
        if h == 0 {
            return false;
        }
        // SAFETY: Caller guarantees process_handle is a valid process handle and self.close() is not racing with assign.
        unsafe { AssignProcessToJobObject(HANDLE(h as *mut c_void), process_handle) }.is_ok()
    }

    pub fn close(&self) {
        let h = self.handle.swap(0, Ordering::AcqRel);
        if h != 0 {
            // SAFETY: Atomic swap guarantees this owned job handle is closed at most once.
            unsafe {
                let _ = CloseHandle(HANDLE(h as *mut c_void));
            }
        }
    }

    pub const fn extended_limit_info_size() -> usize {
        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        self.close();
    }
}
