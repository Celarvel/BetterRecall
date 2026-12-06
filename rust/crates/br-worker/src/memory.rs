// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Process memory reporting for worker lifecycle steps.

use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::hosting::Log;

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
    Log::info(&format!("mem after {step}: private={p} MB ws={w} MB"));
}
