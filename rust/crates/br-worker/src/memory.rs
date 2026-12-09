// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Process memory reporting for worker lifecycle steps.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::{
    GetCurrentProcess, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW, MEMORY_PRIORITY_NORMAL,
    ProcessMemoryPriority, SetProcessInformation,
};

use crate::hosting::Log;

/// True unless `BR_MEM_NO_LEAN=1` is set (measurement A/B switch for lean ORT/OpenVINO settings).
pub fn lean_memory() -> bool {
    static LEAN: OnceLock<bool> = OnceLock::new();
    *LEAN.get_or_init(|| {
        std::env::var("BR_MEM_NO_LEAN")
            .map(|v| v.trim() != "1")
            .unwrap_or(true)
    })
}

/// 0.4.6 M7: sets this process's Windows memory priority (`MEMORY_PRIORITY_LOW` when `low` is
/// true, `MEMORY_PRIORITY_NORMAL` otherwise). Best effort: logs a warning on failure.
pub fn set_memory_priority(low: bool) {
    let prio = if low {
        MEMORY_PRIORITY_LOW
    } else {
        MEMORY_PRIORITY_NORMAL
    };
    let info = MEMORY_PRIORITY_INFORMATION {
        MemoryPriority: prio,
    };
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

/// Lowers this process's memory priority so Windows trims the worker's pages before user apps.
pub fn set_low_memory_priority() {
    set_memory_priority(true);
}

/// Empties the worker's working set (`K32EmptyWorkingSet`) so untouched mapped weight pages
/// return to standby, and logs the before/after working set and private memory.
pub fn trim_working_set(reason: &str) {
    let (before_ws, _) = process_memory_mb();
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

/// Working set and private memory of the current process in MiB.
pub fn process_memory_mb() -> (i64, i64) {
    br_contracts::usage::sample_memory(std::process::id())
}

/// Logs one info line with current process private and working-set memory after `step`.
pub fn log_step(step: &str) {
    let (w, p) = process_memory_mb();
    let dev = device_memory_tail();
    Log::info(&format!("mem after {step}: private={p} MB ws={w} MB {dev}"));
}

/// `gpu=<dedicated>/<shared> MB npu=<n> MB` for this process (0.4.6 N2: NPU and GPU memory sit
/// outside the private and working-set numbers).
fn device_memory_tail() -> String {
    br_contracts::usage::sample_gpu_memory(std::process::id()).log_tail()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::GetProcessInformation;

    #[test]
    fn memory_priority_can_set_normal_and_read_back() {
        set_memory_priority(false);
        let mut info = MEMORY_PRIORITY_INFORMATION::default();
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
}
