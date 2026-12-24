// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Process hardening (`security.memoryIsolation`, `MemoryIsolation.cs`).

use std::ffi::c_void;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use br_contracts::{InstallLayout, PipeNames};
use windows::Win32::Foundation::{GetLastError, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SetKernelObjectSecurity,
};
use windows::Win32::System::ErrorReporting::WerAddExcludedApplication;
use windows::Win32::System::Memory::{
    SETPROCESSWORKINGSETSIZEEX_FLAGS, SetProcessWorkingSetSizeEx,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, ProcessDynamicCodePolicy, ProcessExtensionPointDisablePolicy,
    ProcessImageLoadPolicy, ProcessStrictHandleCheckPolicy, SetProcessMitigationPolicy,
};
use windows::core::PCWSTR;

use crate::native::to_wide_z;
use crate::util::AgentLog;

static APPLIED: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static SKIPPED: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));

static LOCKED_BYTES: Mutex<LockedBytes> = Mutex::new(LockedBytes {
    held_frames: 0,
    replay: 0,
});

struct LockedBytes {
    held_frames: i64,
    replay: i64,
}

impl LockedBytes {
    fn total(&self) -> i64 {
        self.held_frames + self.replay
    }
}

pub struct MemoryIsolation;

impl MemoryIsolation {
    pub fn applied() -> Vec<String> {
        APPLIED.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn skipped() -> Vec<String> {
        SKIPPED.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn apply_early(_install_dir: &Path) {
        step("process-dacl", set_process_dacl);
        step("wer-exclusion", || {
            // PRIVACY: Exclude BetterRecall executables from Windows Error Reporting so crash dumps with screen memory do not leave the PC.
            for exe in [
                InstallLayout::AGENT_EXE,
                InstallLayout::CLI_EXE,
                InstallLayout::MCP_EXE,
                "BetterRecall.Worker.exe",
                "BetterRecall.UI.exe",
            ] {
                let name = Path::new(exe)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(exe);
                let w = to_wide_z(name);
                // SAFETY: w is a NUL-terminated UTF-16 string alive for the call and Win32 does not retain the pointer.
                if unsafe { WerAddExcludedApplication(PCWSTR(w.as_ptr()), false) }.is_err() {
                    return false;
                }
            }
            true
        });
        step("strict-handles", || {
            let flags: u32 = 0x1 | 0x2;
            // SAFETY: flags is a valid 4-byte PROCESS_MITIGATION_STRICT_HANDLE_CHECK_POLICY value matching the byte size passed.
            unsafe {
                SetProcessMitigationPolicy(
                    ProcessStrictHandleCheckPolicy,
                    (&raw const flags).cast::<c_void>(),
                    std::mem::size_of::<u32>(),
                )
            }
            .is_ok()
        });
        step("image-load", || {
            let flags: u32 = 0x1 | 0x2 | 0x4;
            // SAFETY: flags is a valid 4-byte PROCESS_MITIGATION_IMAGE_LOAD_POLICY value matching the byte size passed.
            unsafe {
                SetProcessMitigationPolicy(
                    ProcessImageLoadPolicy,
                    (&raw const flags).cast::<c_void>(),
                    std::mem::size_of::<u32>(),
                )
            }
            .is_ok()
        });
        step("extension-points", || {
            let flags: u32 = 0x1;
            // SAFETY: flags is a valid 4-byte PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY value matching the byte size passed.
            unsafe {
                SetProcessMitigationPolicy(
                    ProcessExtensionPointDisablePolicy,
                    (&raw const flags).cast::<c_void>(),
                    std::mem::size_of::<u32>(),
                )
            }
            .is_ok()
        });
    }

    pub fn apply_late(dynamic_code: bool) {
        if !dynamic_code {
            SKIPPED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push("dynamic-code (disabled by caller)".to_string());
            return;
        }
        step("dynamic-code", || {
            let flags: u32 = 0x1;
            // SAFETY: flags is a valid 4-byte PROCESS_MITIGATION_DYNAMIC_CODE_POLICY value matching the byte size passed.
            unsafe {
                SetProcessMitigationPolicy(
                    ProcessDynamicCodePolicy,
                    (&raw const flags).cast::<c_void>(),
                    std::mem::size_of::<u32>(),
                )
            }
            .is_ok()
        });
    }

    pub fn reserve_held_frames(bytes: i64) -> bool {
        // LOCK: Held while the size is set so an older sum cannot overwrite a newer one.
        let mut locked = LOCKED_BYTES.lock().unwrap_or_else(|e| e.into_inner());
        locked.held_frames = locked.held_frames.max(bytes);
        apply_working_set(locked.total())
    }

    pub fn release_held_frames() {
        // LOCK: Held while the size is set so an older sum cannot overwrite a newer one.
        let mut locked = LOCKED_BYTES.lock().unwrap_or_else(|e| e.into_inner());
        if locked.held_frames != 0 {
            locked.held_frames = 0;
            apply_working_set(locked.total());
        }
    }

    pub fn reserve_replay(bytes: i64) -> bool {
        // LOCK: Held while the size is set so an older sum cannot overwrite a newer one.
        let mut locked = LOCKED_BYTES.lock().unwrap_or_else(|e| e.into_inner());
        locked.replay = bytes.max(0);
        apply_working_set(locked.total())
    }

    pub const fn floor_sizes(locked_bytes: i64) -> (usize, usize) {
        let locked = if locked_bytes > 0 { locked_bytes } else { 0 };
        let min = locked + 96 * 1024 * 1024;
        (min as usize, (min + 512 * 1024 * 1024) as usize)
    }
}

fn apply_working_set(locked_bytes: i64) -> bool {
    let (want_min, want_max) = MemoryIsolation::floor_sizes(locked_bytes);
    const MIN_DISABLE: u32 = 0x2;
    const MAX_DISABLE: u32 = 0x8;
    // SAFETY: GetCurrentProcess is the current-process pseudo-handle and sizes and flags are valid plain values.
    let ok = unsafe {
        SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            want_min,
            want_max,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(MIN_DISABLE | MAX_DISABLE),
        )
    };
    if ok.is_err() {
        // SAFETY: GetLastError reads the calling thread's last Win32 error code with no preconditions.
        let err = unsafe { GetLastError().0 };
        AgentLog::warn(&format!("SetProcessWorkingSetSizeEx failed ({err})"));
        false
    } else {
        true
    }
}

// PRIVACY: Restrict the agent process DACL to SYSTEM and the current user so other processes cannot read keys or frames from RAM.
fn set_process_dacl() -> bool {
    let Ok(sid) = PipeNames::user_sid() else {
        return false;
    };
    let sddl = format!("D:P(A;;GA;;;SY)(A;;0x121401;;;{sid})(A;;RC;;;OW)");
    let sddl_w = to_wide_z(&sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: sddl_w is NUL-terminated UTF-16 alive for the call and sd is a valid out-pointer freed below via LocalFree.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_w.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .is_err()
    {
        return false;
    }
    // SAFETY: GetCurrentProcess returns the current-process pseudo-handle and sd is a valid security descriptor from the call above.
    let ok = unsafe {
        SetKernelObjectSecurity(GetCurrentProcess(), DACL_SECURITY_INFORMATION, sd).is_ok()
    };
    // SAFETY: sd was allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW and is freed once here.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    ok
}

fn step(name: &str, action: impl FnOnce() -> bool) {
    if action() {
        APPLIED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(name.to_string());
        AgentLog::info(&format!("isolation {name} applied"));
    } else {
        // SAFETY: GetLastError reads the calling thread's last Win32 error code with no preconditions.
        let err = unsafe { GetLastError().0 };
        SKIPPED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("{name} (error {err})"));
        let msg = format!("isolation {name} failed ({err})");
        // PRIVACY: the two steps that drive a user alert log at error so the detail is visible at the default log level; the other mitigations are defence in depth and stay at warn.
        if name == "process-dacl" || name == "wer-exclusion" {
            AgentLog::error(&msg);
        } else {
            AgentLog::warn(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Memory::GetProcessWorkingSetSizeEx;

    fn minimum() -> usize {
        let (mut min, mut max, mut flags) = (0usize, 0usize, 0u32);
        // SAFETY: GetCurrentProcess is the current-process pseudo-handle and the three out-pointers are valid.
        assert!(unsafe { GetProcessWorkingSetSizeEx(GetCurrentProcess(), &mut min, &mut max, &mut flags) }.as_bool());
        min
    }

    #[test]
    fn the_working_set_minimum_falls_when_no_frame_is_held_l17() {
        let _why = br_testwhy::why!("0.8.0 L17 review: the bytes of held frames only grew, so one busy moment kept the working set minimum raised until restart; it is lowered when the hold is empty");
        let before = minimum();
        assert!(MemoryIsolation::reserve_held_frames(200 << 20));
        assert!(minimum() >= 200 << 20);
        MemoryIsolation::release_held_frames();
        assert!(minimum() < 200 << 20, "before {before}, now {}", minimum());
    }
}
