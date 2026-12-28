// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! A small block of memory shared by the agent and one worker: which model is loading or running on
//! which device right now. After a crash the agent reads what was going on. Never on disk, no content.

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, PAGE_READWRITE,
    UnmapViewOfFile,
};
use windows::core::PCWSTR;

use crate::DeviceId;
use crate::layout::PipeNames;
use crate::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR, KIND_WHISPER};

const MODELS: [&str; 5] = [KIND_OCR, KIND_NER, KIND_EMBEDDER, KIND_NSFW, KIND_WHISPER];

#[repr(C)]
struct Mark {
    since: AtomicU64,
    device: AtomicU64,
}

#[repr(C)]
struct Marks {
    loading: [Mark; MODELS.len()],
    running: [Mark; MODELS.len()],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Active {
    pub model: String,
    pub loading: bool,
    pub since: u64,
    device: u64,
}

impl Active {
    pub fn is_on(&self, device: &DeviceId) -> bool {
        self.device == device_code(device)
    }
}

pub struct CrashTrace {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    mapping: HANDLE,
}

// SAFETY: the view holds only atomics, and both handles are used from any thread and closed once in drop.
unsafe impl Send for CrashTrace {}
// SAFETY: as above.
unsafe impl Sync for CrashTrace {}

fn device_code(device: &DeviceId) -> u64 {
    let text = device.as_str().split_once(':').map_or(device.as_str(), |d| d.1);
    let hash = |h: u64, b: u8| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    text.bytes().fold(0xcbf2_9ce4_8422_2325, hash).max(1)
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(Some(0)).collect()
}

impl CrashTrace {
    pub fn create(worker_pipe: &str) -> Option<Self> {
        let name = wide(&PipeNames::crash_trace(worker_pipe));
        let size = size_of::<Marks>() as u32;
        // SAFETY: name is NUL-terminated UTF-16 that outlives the call; the returned handle is owned by Self.
        let mapping =
            unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size, PCWSTR(name.as_ptr())) }.ok()?;
        // SAFETY: GetLastError has no preconditions and is read right after CreateFileMappingW.
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        Self::map(mapping).filter(|_| !existed)
    }

    pub fn open(worker_pipe: &str) -> Option<Self> {
        let name = wide(&PipeNames::crash_trace(worker_pipe));
        // SAFETY: name is NUL-terminated UTF-16 that outlives the call; the returned handle is owned by Self.
        let mapping = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(name.as_ptr())) }.ok()?;
        Self::map(mapping)
    }

    fn map(mapping: HANDLE) -> Option<Self> {
        // SAFETY: mapping is an open section with at least size_of::<Marks>() bytes.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<Marks>()) };
        let trace = Self { view, mapping };
        (!trace.view.Value.is_null()).then_some(trace)
    }

    fn marks(&self) -> &Marks {
        // SAFETY: the view is page-aligned, large enough, lives as long as self, and any bytes are valid atomics.
        unsafe { &*self.view.Value.cast::<Marks>() }
    }

    fn mark(&self, model: &str, loading: bool) -> Option<&Mark> {
        let i = MODELS.iter().position(|m| *m == model)?;
        Some(if loading { &self.marks().loading[i] } else { &self.marks().running[i] })
    }

    pub fn begin(&self, model: &str, loading: bool, device: &DeviceId, now: u64) {
        if let Some(m) = self.mark(model, loading) {
            m.device.store(device_code(device), Ordering::Relaxed);
            m.since.store(now.max(1), Ordering::Release);
        }
    }

    pub fn end(&self, model: &str, loading: bool) {
        if let Some(m) = self.mark(model, loading) {
            m.since.store(0, Ordering::Release);
        }
    }

    pub fn active(&self) -> Vec<Active> {
        let read = |loading: bool| {
            MODELS.iter().filter_map(move |model| {
                let m = self.mark(model, loading)?;
                let since = m.since.load(Ordering::Acquire);
                let device = m.device.load(Ordering::Relaxed);
                (since != 0).then(|| Active { model: (*model).to_string(), loading, since, device })
            })
        };
        read(false).chain(read(true)).collect()
    }
}

impl Drop for CrashTrace {
    fn drop(&mut self) {
        // SAFETY: view and mapping are owned by self and released once here; a null view is refused by Windows.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.mapping);
        }
    }
}
