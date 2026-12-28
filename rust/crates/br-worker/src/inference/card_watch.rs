// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! In automatic mode: keeps AMD cards closed until the agent allows them, marks what a graphics card
//! is doing in the memory shared with the agent, and collects the errors of graphics cards.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use br_contracts::{CrashTrace, DeviceId, DeviceTrouble, Trouble};

use crate::hosting::Log;
use crate::inference::{DeviceInfo, DeviceKind, onnx::OnnxBackend};

pub const VENDOR_AMD: u32 = 0x1002;
const KEPT: usize = 20;
const REMOVED: [&str; 4] = ["887a0005", "887a0006", "887a0007", "887a0020"];
const NO_CARD_MEMORY: &str = "8007000e";

static WATCHING: AtomicBool = AtomicBool::new(false);
static AMD_CLOSED: AtomicBool = AtomicBool::new(false);
static RESET: AtomicBool = AtomicBool::new(false);
static TRACE: OnceLock<CrashTrace> = OnceLock::new();
static NUMBER: AtomicU64 = AtomicU64::new(0);
static TROUBLES: Mutex<Vec<DeviceTrouble>> = Mutex::new(Vec::new());

thread_local! {
    static NOW: Cell<(&'static str, bool)> = const { Cell::new(("", false)) };
}

pub fn start() {
    WATCHING.store(true, Ordering::Release);
    AMD_CLOSED.store(true, Ordering::Release);
}

pub fn share_with(worker_pipe: &str) {
    if let Some(t) = br_contracts::placement::auto_placement_on().then(|| CrashTrace::open(worker_pipe)).flatten() {
        let _ = TRACE.set(t);
    }
}

pub fn allow_amd(allowed: bool) -> bool {
    WATCHING.load(Ordering::Acquire) && AMD_CLOSED.swap(!allowed, Ordering::AcqRel) == allowed
}

pub fn amd_closed() -> bool {
    AMD_CLOSED.load(Ordering::Acquire)
}

pub struct Working((&'static str, bool));

pub fn working(model: &'static str, loading: bool) -> Working {
    Working(NOW.replace((model, loading)))
}

impl Drop for Working {
    fn drop(&mut self) {
        NOW.set(self.0);
    }
}

#[derive(Debug, Clone)]
pub struct Card {
    id: DeviceId,
    amd: bool,
}

impl Card {
    pub fn of(device: &DeviceInfo) -> Option<Self> {
        if !WATCHING.load(Ordering::Acquire) || device.kind == DeviceKind::Cpu {
            return None;
        }
        if device.kind == DeviceKind::Npu {
            return Some(Self { id: DeviceId::npu(), amd: device.is_experimental() });
        }
        let cards = br_contracts::graphics_cards();
        let index = OnnxBackend::dml_device_id(&device.id);
        let model: Option<u32> = device.id.rsplit(':').next().and_then(|n| n.parse().ok());
        let found = cards.into_iter().find(|c| {
            if device.is_experimental() {
                c.vendor_id == VENDOR_AMD && Some(c.device_id) == model
            } else {
                c.dxgi_index == index
            }
        })?;
        Some(Self { id: found.id, amd: found.vendor_id == VENDOR_AMD })
    }

    pub fn is_closed(&self) -> bool {
        self.amd && amd_closed()
    }

    pub fn begin(&self) -> Active {
        let (model, loading) = NOW.get();
        self.mark(model, loading)
    }

    pub fn begin_load(&self) -> Active {
        self.mark(NOW.get().0, true)
    }

    fn mark(&self, model: &'static str, loading: bool) -> Active {
        if let Some(t) = TRACE.get() {
            t.begin(model, loading, &self.id, chrono::Utc::now().timestamp().max(0) as u64);
        }
        Active { model, loading }
    }

    pub fn failed(&self, message: &str) {
        let low = message.to_ascii_lowercase();
        let (_, loading) = NOW.get();
        let what = if REMOVED.iter().any(|c| low.contains(c)) {
            RESET.store(true, Ordering::Release);
            Trouble::DeviceReset
        } else if low.contains(NO_CARD_MEMORY) {
            Trouble::CardMemory
        } else if loading {
            Trouble::DoesNotLoad
        } else {
            return;
        };
        self.note(what, message);
    }

    pub fn note(&self, what: Trouble, message: &str) {
        note(NOW.get().0, &self.id, what, message);
    }
}

pub struct Active {
    model: &'static str,
    loading: bool,
}

impl Drop for Active {
    fn drop(&mut self) {
        if let Some(t) = TRACE.get() {
            t.end(self.model, self.loading);
        }
    }
}

pub fn note(model: &str, device: &DeviceId, what: Trouble, message: &str) {
    let detail: String = message.lines().next().unwrap_or("").chars().take(200).collect();
    Log::warn(&format!("{model} on {device}: {what:?}"));
    let trouble = DeviceTrouble {
        number: NUMBER.fetch_add(1, Ordering::AcqRel) + 1,
        model: model.to_string(),
        device: device.clone(),
        what,
        detail,
    };
    let mut list = TROUBLES.lock().unwrap_or_else(|e| e.into_inner());
    list.push(trouble);
    if list.len() > KEPT {
        list.remove(0);
    }
}

pub fn troubles() -> Vec<DeviceTrouble> {
    TROUBLES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn take_reset() -> bool {
    RESET.swap(false, Ordering::AcqRel)
}

pub fn count() -> u64 {
    NUMBER.load(Ordering::Acquire)
}

#[cfg(debug_assertions)]
pub fn faked_error() -> Option<&'static str> {
    let wanted = std::env::var("BR_FAKE_FAULT").ok()?;
    let (what, model) = wanted.split_once(':')?;
    let (now, loading) = NOW.get();
    if model != now {
        return None;
    }
    let in_check = crate::inference::proof::watching();
    match what {
        "crash" if !loading && !in_check => std::process::abort(),
        "checkcrash" if in_check => std::process::abort(),
        "reset" if !loading && !in_check => Some("faked reset 887A0005"),
        "load" if loading => Some("faked load error"),
        "run" if !loading && !in_check => Some("faked run error"),
        _ => None,
    }
}

#[cfg(not(debug_assertions))]
pub fn faked_error() -> Option<&'static str> {
    None
}
