// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Process memory reporting for worker lifecycle steps.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, K32EmptyWorkingSet, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW, ProcessMemoryPriority,
    SetProcessInformation,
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

/// Lowers this process's memory priority so Windows trims the worker's pages before user apps.
/// Best effort: logs a warning on failure, never errors.
pub fn set_low_memory_priority() {
    let info = MEMORY_PRIORITY_INFORMATION {
        MemoryPriority: MEMORY_PRIORITY_LOW,
    };
    let res = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessMemoryPriority,
            (&raw const info).cast::<c_void>(),
            std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
        )
    };
    match res {
        Ok(()) => Log::info("memory priority: low"),
        Err(e) => Log::warn(&format!("memory priority low failed: {}", e.code().0)),
    }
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
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut pmc).cast(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    };
    if ok.is_ok() {
        (
            (pmc.WorkingSetSize / 1_048_576) as i64,
            (pmc.PrivateUsage / 1_048_576) as i64,
        )
    } else {
        (0, 0)
    }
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
