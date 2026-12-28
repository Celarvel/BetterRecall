// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Windows job object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (`KillOnCloseJob.cs`).

use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::IO::{CreateIoCompletionPort, GetQueuedCompletionStatus};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JOBOBJECT_BASIC_LIMIT_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectAssociateCompletionPortInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};

const JOB_OBJECT_MSG_JOB_MEMORY_LIMIT: u32 = 10;

pub struct KillOnCloseJob {
    handle: AtomicIsize,
}

impl KillOnCloseJob {
    pub fn try_create() -> Option<Self> {
        Self::try_create_with(JOB_OBJECT_LIMIT(0))
    }

    pub fn try_create_with(extra: JOB_OBJECT_LIMIT) -> Option<Self> {
        Self::create(extra, 0)
    }

    fn create(extra: JOB_OBJECT_LIMIT, memory_limit: usize) -> Option<Self> {
        // SAFETY: Both optional pointers are None, creating an anonymous owned job object handle.
        let h = unsafe { CreateJobObjectW(None, None) }.ok()?;
        let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | extra,
                ..Default::default()
            },
            JobMemoryLimit: memory_limit,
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

    fn raw(&self) -> HANDLE {
        HANDLE(self.handle.load(Ordering::Acquire) as *mut c_void)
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

pub struct MemoryLimitedJob {
    job: KillOnCloseJob,
    port: OwnedHandle,
}

impl MemoryLimitedJob {
    pub fn create(limit_mb: u32) -> Option<Self> {
        let job = KillOnCloseJob::create(JOB_OBJECT_LIMIT_JOB_MEMORY, limit_mb as usize * 1024 * 1024)?;
        // SAFETY: INVALID_HANDLE_VALUE asks for a new port; the returned handle is owned by OwnedHandle.
        let port = unsafe {
            OwnedHandle::from_raw_handle(CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, 1).ok()?.0)
        };
        let link = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
            CompletionKey: std::ptr::null_mut(),
            CompletionPort: HANDLE(port.as_raw_handle()),
        };
        // SAFETY: job and port are open and link is an initialized struct whose exact byte size is passed.
        unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectAssociateCompletionPortInformation,
                (&raw const link).cast::<c_void>(),
                std::mem::size_of::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>() as u32,
            )
        }
        .ok()?;
        Some(Self { job, port })
    }

    pub unsafe fn assign(&self, process_handle: HANDLE) -> bool {
        // SAFETY: Caller guarantees process_handle is a valid process handle; the job closes only with self.
        unsafe { self.job.assign(process_handle) }
    }

    pub fn end(&self) {
        // SAFETY: the job is open for as long as self lives.
        let _ = unsafe { TerminateJobObject(self.job.raw(), 1) };
    }

    pub fn hit_the_limit(&self) -> bool {
        let mut hit = false;
        loop {
            let (mut message, mut key, mut about) = (0u32, 0usize, std::ptr::null_mut());
            // SAFETY: port is open and the out-pointers are valid stack slots; a timeout of 0 never waits.
            let got = unsafe {
                GetQueuedCompletionStatus(HANDLE(self.port.as_raw_handle()), &mut message, &mut key, &mut about, 0)
            };
            if got.is_err() {
                return hit;
            }
            hit |= message == JOB_OBJECT_MSG_JOB_MEMORY_LIMIT;
        }
    }

    pub fn peak_mb(&self) -> u32 {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: the job is open and info is a writable struct whose exact byte size is passed.
        let ok = unsafe {
            QueryInformationJobObject(
                Some(self.job.raw()),
                JobObjectExtendedLimitInformation,
                (&raw mut info).cast::<c_void>(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                None,
            )
        };
        if ok.is_ok() { (info.PeakJobMemoryUsed / (1024 * 1024)) as u32 } else { 0 }
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        self.close();
    }
}
