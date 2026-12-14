// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Process memory reporting for worker lifecycle steps.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI64, Ordering};

use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::{
    GetCurrentProcess, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW, MEMORY_PRIORITY_NORMAL,
    ProcessMemoryPriority, SetProcessInformation,
};

use crate::hosting::Log;

pub fn lean_memory() -> bool {
    static LEAN: OnceLock<bool> = OnceLock::new();
    *LEAN.get_or_init(|| {
        std::env::var("BR_MEM_NO_LEAN")
            .map(|v| v.trim() != "1")
            .unwrap_or(true)
    })
}

pub fn set_memory_priority(low: bool) {
    let prio = if low {
        MEMORY_PRIORITY_LOW
    } else {
        MEMORY_PRIORITY_NORMAL
    };
    let info = MEMORY_PRIORITY_INFORMATION {
        MemoryPriority: prio,
    };
    // SAFETY: GetCurrentProcess returns a valid pseudo-handle and info is a valid stack MEMORY_PRIORITY_INFORMATION matching the byte size.
    let res = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessMemoryPriority,
            (&raw const info).cast::<c_void>(),
            std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
        )
    };
    let label = if low { "low" } else { "normal" };
    match res {
        Ok(()) => Log::info(&format!("memory priority: {label}")),
        Err(e) => Log::warn(&format!("memory priority {label} failed: {}", e.code().0)),
    }
}

pub fn set_low_memory_priority() {
    set_memory_priority(true);
}

pub fn trim_working_set(reason: &str) {
    let (before_ws, _) = process_memory_mb();
    // SAFETY: GetCurrentProcess returns a valid pseudo-handle with no extra preconditions for K32EmptyWorkingSet.
    let ok = unsafe { K32EmptyWorkingSet(GetCurrentProcess()) }.as_bool();
    let (after_ws, priv_mb) = process_memory_mb();
    let dev = device_memory_tail();
    if ok {
        Log::info(&format!(
            "trim {reason}: ws {before_ws} -> {after_ws} MB, private {priv_mb} MB, {dev}"
        ));
    } else {
        Log::warn(&format!(
            "trim {reason} failed: ws {before_ws} -> {after_ws} MB, private {priv_mb} MB, {dev}"
        ));
    }
}

pub fn system_memory_mb() -> (f64, f64) {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut st = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: st is a valid stack MEMORYSTATUSEX with dwLength initialized to its exact size.
    if unsafe { GlobalMemoryStatusEx(&mut st) }.is_err() {
        return (0.0, 0.0);
    }
    let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
    (mb(st.ullAvailPhys), mb(st.ullTotalPhys))
}

pub fn headroom_ok_now() -> bool {
    let (avail, total) = system_memory_mb();
    br_contracts::model_pick::headroom_ok(avail, total)
}

pub fn process_memory_mb() -> (i64, i64) {
    br_contracts::usage::sample_memory(std::process::id())
}

pub fn log_step(step: &str) {
    let (w, p) = process_memory_mb();
    let dev = device_memory_tail();
    Log::info(&format!("mem after {step}: private={p} MB ws={w} MB {dev}"));
}

static OTHER_OPS_NET_MB: AtomicI64 = AtomicI64::new(0);
static OPS_RUNNING: AtomicI64 = AtomicI64::new(0);
static OPS_OVERLAPS: AtomicI64 = AtomicI64::new(0);

pub fn op_scope<T>(f: impl FnOnce() -> T) -> T {
    let running = OPS_RUNNING.fetch_add(1, Ordering::AcqRel) + 1;
    if running > 1 {
        OPS_OVERLAPS.fetch_add(1, Ordering::AcqRel);
    }
    let overlaps = OPS_OVERLAPS.load(Ordering::Acquire);
    let before = process_memory_mb().1;
    let out = f();
    let after = process_memory_mb().1;
    let alone = running == 1 && OPS_OVERLAPS.load(Ordering::Acquire) == overlaps;
    OPS_RUNNING.fetch_sub(1, Ordering::AcqRel);
    if alone && before > 0 && after > 0 {
        OTHER_OPS_NET_MB.fetch_add(after - before, Ordering::AcqRel);
    }
    out
}

pub fn reset_other_ops() {
    OTHER_OPS_NET_MB.store(0, Ordering::Release);
}

pub fn own_private_mb() -> i64 {
    let p = process_memory_mb().1;
    if p <= 0 {
        return p;
    }
    p - OTHER_OPS_NET_MB.load(Ordering::Acquire)
}

thread_local! {
    static BENCH_FLOOR_MB: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

pub struct BenchFloor(i64);

impl Drop for BenchFloor {
    fn drop(&mut self) {
        BENCH_FLOOR_MB.with(|f| f.set(self.0));
    }
}

pub fn bench_floor() -> BenchFloor {
    let now = own_private_mb();
    BenchFloor(BENCH_FLOOR_MB.with(|f| f.replace(now.max(0))))
}

pub fn bench_before(now: i64) -> i64 {
    let floor = BENCH_FLOOR_MB.with(std::cell::Cell::get);
    if floor > 0 && now > 0 { floor.min(now) } else { now }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemCost {
    pub ram_mb: f64,
    pub vram_mb: f64,
}

pub struct MemProbe {
    private0: i64,
    others0: i64,
    dedicated0: i64,
    peak: Option<MemCost>,
}

impl MemProbe {
    pub fn start() -> Self {
        Self {
            private0: process_memory_mb().1,
            others0: OTHER_OPS_NET_MB.load(Ordering::Acquire),
            dedicated0: dedicated_mb(),
            peak: None,
        }
    }

    pub fn sample(&mut self) -> Option<MemCost> {
        let now = process_memory_mb().1;
        if self.private0 <= 0 || now <= 0 {
            return self.peak;
        }
        let others = OTHER_OPS_NET_MB.load(Ordering::Acquire) - self.others0;
        let cost = MemCost {
            ram_mb: (now - self.private0 - others).max(0) as f64,
            vram_mb: (dedicated_mb() - self.dedicated0).max(0) as f64,
        };
        self.peak = Some(match self.peak {
            Some(p) => MemCost {
                ram_mb: p.ram_mb.max(cost.ram_mb),
                vram_mb: p.vram_mb.max(cost.vram_mb),
            },
            None => cost,
        });
        self.peak
    }

    pub fn total_mb(&mut self) -> Option<f64> {
        self.sample().map(|c| c.ram_mb + c.vram_mb)
    }
}

fn dedicated_mb() -> i64 {
    let g = br_contracts::usage::sample_gpu_memory(std::process::id());
    g.gpu_dedicated_mb + g.npu_dedicated_mb
}

fn device_memory_tail() -> String {
    br_contracts::usage::sample_gpu_memory(std::process::id()).log_tail()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::GetProcessInformation;

    #[test]
    fn memory_priority_can_set_normal_and_read_back() {
        let _why = br_testwhy::why!("documented: workerMemoryLow toggles Windows ProcessMemoryPriority via SetProcessInformation (f946fce, agents.md 2.3, 3.3)");
        set_memory_priority(false);
        let mut info = MEMORY_PRIORITY_INFORMATION::default();
        // SAFETY: GetCurrentProcess returns a valid pseudo-handle and info is a valid stack MEMORY_PRIORITY_INFORMATION matching the byte size.
        let res = unsafe {
            GetProcessInformation(
                GetCurrentProcess(),
                ProcessMemoryPriority,
                (&raw mut info).cast::<c_void>(),
                std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
            )
        };
        assert!(res.is_ok(), "GetProcessInformation failed: {res:?}");
        assert_eq!(MEMORY_PRIORITY_NORMAL, info.MemoryPriority);
        set_memory_priority(true);
    }

    #[test]
    fn bench_rows_measure_from_the_kind_start_until_the_floor_drops() {
        let _why = br_testwhy::why!("d0599c3: bench rows measured against already-inflated RSS; bench_floor records baseline from kind start until dropped");
        let high = 1_000_000_000;
        assert_eq!(high, bench_before(high), "no floor outside a bench kind");
        let floor = bench_floor();
        let at_start = bench_before(high);
        assert!(at_start > 0 && at_start < high, "a later row is measured from the kind start");
        assert_eq!(1, bench_before(1), "a lower reading than the floor is kept");
        drop(floor);
        assert_eq!(high, bench_before(high));
    }
}
