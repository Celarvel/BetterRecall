// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.6 A5 (F8): is there an audio device to record from?

use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};
use std::thread;
use std::time::Duration;

use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};

use crate::native::tick_count64;

const POLL_MS: u64 = 5_000;
const IDLE_EXIT_MS: i64 = 30_000;
pub const NOT_POLLED: i64 = -2;
pub const UNAVAILABLE: i64 = -1;

static COUNT: AtomicI64 = AtomicI64::new(NOT_POLLED);
static LAST_QUERY: AtomicI64 = AtomicI64::new(0);
static RUNNING: Mutex<bool> = Mutex::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderDevices {
    Unknown,
    Unavailable,
    Count(u32),
}

impl RenderDevices {
    pub fn from_raw(raw: i64) -> Self {
        match raw {
            UNAVAILABLE => Self::Unavailable,
            n if n >= 0 => Self::Count(u32::try_from(n).unwrap_or(u32::MAX)),
            _ => Self::Unknown,
        }
    }

    pub fn count(self) -> Option<u32> {
        match self {
            Self::Count(n) => Some(n),
            _ => None,
        }
    }
}

pub fn render_devices() -> RenderDevices {
    LAST_QUERY.store(tick_count64(), Ordering::Relaxed);
    ensure_thread();
    RenderDevices::from_raw(COUNT.load(Ordering::Acquire))
}

fn ensure_thread() {
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if *running {
        return;
    }
    if thread::Builder::new()
        .name("BetterRecall.AudioDevices".to_string())
        .spawn(poll_loop)
        .is_ok()
    {
        *running = true;
    }
}

fn poll_loop() {
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let mut enumerator: Option<IMMDeviceEnumerator> = None;
    loop {
        let n = poll_once(&mut enumerator);
        COUNT.store(n, Ordering::Release);
        thread::sleep(Duration::from_millis(POLL_MS));
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if tick_count64().saturating_sub(LAST_QUERY.load(Ordering::Relaxed)) > IDLE_EXIT_MS {
            *running = false;
            COUNT.store(NOT_POLLED, Ordering::Release);
            break;
        }
    }
    drop(enumerator);
    if com_ok {
        unsafe { CoUninitialize() };
    }
}

fn poll_once(enumerator: &mut Option<IMMDeviceEnumerator>) -> i64 {
    if enumerator.is_none() {
        let created: windows::core::Result<IMMDeviceEnumerator> =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
        *enumerator = created.ok();
    }
    let Some(en) = enumerator.as_ref() else {
        return UNAVAILABLE;
    };
    match unsafe { en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }
        .and_then(|c| unsafe { c.GetCount() })
    {
        Ok(n) => i64::from(n),
        Err(_) => UNAVAILABLE,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceSource {
    System,
    Mic,
}

pub fn device_log_due(source: DeviceSource, prev: bool, now: bool) -> Option<&'static str> {
    match (source, prev, now) {
        (DeviceSource::Mic, false, true) => {
            Some("microphone: no recording device; transcription waits for one")
        }
        (DeviceSource::Mic, true, false) => Some("microphone: recording device back"),
        (DeviceSource::System, false, true) => {
            Some("system audio: no active output device, nothing to record")
        }
        (DeviceSource::System, true, false) => Some("system audio: output device back"),
        _ => None,
    }
}

pub const DEVICE_LIST_UNAVAILABLE: &str = "system audio: device list unavailable on this PC";
