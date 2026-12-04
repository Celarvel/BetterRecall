// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.5 GPU yield probe: which other programs run AI work on a graphics card now. PDH's
//! per-process `GPU Process Memory` and `GPU Engine` counters say who holds video memory and
//! who keeps a compute engine busy; a program counts when it also loaded an AI runtime (CUDA,
//! DirectML, OpenVINO, ...: `br_contracts::gpu_yield::AI_RUNTIME_MODULES`). BetterRecall's own
//! processes (anything under the install folder) never count. The rules are in
//! `br_contracts::gpu_yield`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;

use br_contracts::GpuProgram;
use br_contracts::gpu_yield::{
    ai_runtime_of, is_compute_engine, pdh_instance_engtype, pdh_instance_pid, uses_gpu,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_BAD_LENGTH};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhOpenQueryW,
};
use windows::core::PCWSTR;

use crate::native::{get_process_image_path_and_creation, tick_count64, to_wide_z};

/// What one process looked like the last time its modules were read.
struct Known {
    /// Executable file name.
    name: String,
    /// Its AI runtime, `None` when it has none (or its modules could not be read).
    runtime: Option<&'static str>,
    /// Under BetterRecall's install folder.
    own: bool,
    checked_ms: i64,
}

pub struct GpuApps {
    query: PDH_HQUERY,
    engines: PDH_HCOUNTER,
    memory: PDH_HCOUNTER,
    failed: bool,
    /// Lower-case install folder with a trailing `\`.
    own_dir: String,
    known: HashMap<(u32, u64), Known>,
}

unsafe impl Send for GpuApps {}

impl GpuApps {
    /// A process without an AI runtime is read again after this long (it may load one later).
    const RECHECK_MS: i64 = 60_000;

    pub fn new(install_dir: &Path) -> Self {
        let mut own_dir = install_dir.to_string_lossy().to_ascii_lowercase();
        if !own_dir.ends_with('\\') {
            own_dir.push('\\');
        }
        Self {
            query: PDH_HQUERY::default(),
            engines: PDH_HCOUNTER::default(),
            memory: PDH_HCOUNTER::default(),
            failed: false,
            own_dir,
            known: HashMap::new(),
        }
    }

    /// Programs other than BetterRecall that run AI work on a GPU now. Empty on the first call
    /// (the engine counter is a rate and needs two samples) and when PDH is unavailable.
    pub fn scan(&mut self) -> Vec<GpuProgram> {
        if self.failed {
            return Vec::new();
        }
        if self.query.is_invalid() {
            if !self.open() {
                self.failed = true;
            }
            return Vec::new();
        }
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return Vec::new();
        }
        let mut vram: HashMap<u32, u64> = HashMap::new();
        for (name, bytes) in read_array(self.memory) {
            if let Some(pid) = pdh_instance_pid(&name) {
                *vram.entry(pid).or_insert(0) += (bytes.max(0.0) as u64) / 1_048_576;
            }
        }
        // Busiest compute engine per process.
        let mut compute: HashMap<u32, f64> = HashMap::new();
        for (name, pct) in read_array(self.engines) {
            if !pdh_instance_engtype(&name).is_some_and(is_compute_engine) {
                continue;
            }
            if let Some(pid) = pdh_instance_pid(&name) {
                let e = compute.entry(pid).or_insert(0.0);
                *e = e.max(pct);
            }
        }
        let me = std::process::id();
        let now = tick_count64();
        let mut pids: Vec<u32> = vram.keys().chain(compute.keys()).copied().collect();
        pids.sort_unstable();
        pids.dedup();
        let mut out = Vec::new();
        let mut alive = Vec::new();
        for pid in pids {
            let mb = vram.get(&pid).copied().unwrap_or(0);
            let pct = compute.get(&pid).copied().unwrap_or(0.0);
            if pid == me || pid <= 4 || !uses_gpu(mb, pct) {
                continue;
            }
            let Some((path, created)) = get_process_image_path_and_creation(pid) else {
                continue;
            };
            let key = (pid, created.unwrap_or(0));
            alive.push(key);
            let stale = self
                .known
                .get(&key)
                .is_none_or(|k| k.runtime.is_none() && now - k.checked_ms >= Self::RECHECK_MS);
            if stale {
                let own = path.to_ascii_lowercase().starts_with(&self.own_dir);
                let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
                if own {
                    self.known.insert(
                        key,
                        Known {
                            name,
                            runtime: None,
                            own: true,
                            checked_ms: now,
                        },
                    );
                } else {
                    match ai_runtime_of_process(pid) {
                        Ok(runtime) => {
                            self.known.insert(
                                key,
                                Known {
                                    name,
                                    runtime,
                                    own: false,
                                    checked_ms: now,
                                },
                            );
                        }
                        Err(()) => {
                            // Do not cache a failed module snapshot for RECHECK_MS (60 s):
                            // drop any stale entry so the next scan retries.
                            self.known.remove(&key);
                        }
                    }
                }
            }
            if let Some(k) = self.known.get(&key)
                && !k.own
                && let Some(runtime) = k.runtime
            {
                out.push(GpuProgram {
                    pid,
                    name: k.name.clone(),
                    vram_mb: mb,
                    runtime: runtime.to_string(),
                });
            }
        }
        self.known.retain(|k, _| alive.contains(k));
        out
    }

    fn open(&mut self) -> bool {
        let mut q = PDH_HQUERY::default();
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut q) } != 0 {
            return false;
        }
        let add = |path: &str| -> Option<PDH_HCOUNTER> {
            let mut c = PDH_HCOUNTER::default();
            let w = to_wide_z(path);
            (unsafe { PdhAddEnglishCounterW(q, PCWSTR(w.as_ptr()), 0, &mut c) } == 0).then_some(c)
        };
        let (Some(engines), Some(memory)) = (
            add(r"\GPU Engine(*)\Utilization Percentage"),
            add(r"\GPU Process Memory(*)\Dedicated Usage"),
        ) else {
            unsafe {
                let _ = PdhCloseQuery(q);
            }
            return false;
        };
        self.query = q;
        self.engines = engines;
        self.memory = memory;
        unsafe {
            let _ = PdhCollectQueryData(q);
        }
        true
    }
}

impl Drop for GpuApps {
    fn drop(&mut self) {
        if !self.query.is_invalid() {
            unsafe {
                let _ = PdhCloseQuery(self.query);
            }
        }
    }
}

/// `(instance name, value)` of every valid item of a wildcard counter.
fn read_array(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
    let mut size = 0u32;
    let mut count = 0u32;
    let rc = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, None)
    };
    if rc != PDH_MORE_DATA || size == 0 {
        return Vec::new();
    }
    // u64 storage keeps the item array (pointers) aligned.
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let rc = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut size,
            &mut count,
            Some(buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>()),
        )
    };
    if rc != 0 {
        return Vec::new();
    }
    let items = unsafe {
        std::slice::from_raw_parts(
            buf.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
            count as usize,
        )
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        // Only valid or new data (PDH_CSTATUS_VALID_DATA = 0, PDH_CSTATUS_NEW_DATA = 1).
        if item.szName.is_null() || item.FmtValue.CStatus > 1 {
            continue;
        }
        let val = unsafe { item.FmtValue.Anonymous.doubleValue };
        if !val.is_finite() {
            continue;
        }
        let name = unsafe {
            let mut len = 0usize;
            while *item.szName.0.add(len) != 0 {
                len += 1;
            }
            OsString::from_wide(std::slice::from_raw_parts(item.szName.0, len))
                .to_string_lossy()
                .into_owned()
        };
        out.push((name, val));
    }
    out
}

/// Retries a Toolhelp snapshot call on `ERROR_BAD_LENGTH` (Win32 returns it transiently while
/// the target process is loading DLLs).
pub fn retry_on_bad_length<T, E>(
    max_attempts: usize,
    is_bad_length: impl Fn(&E) -> bool,
    mut f: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let attempts = max_attempts.max(1);
    let mut attempt = 0;
    loop {
        attempt += 1;
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if attempt < attempts && is_bad_length(&e) => continue,
            Err(e) => return Err(e),
        }
    }
}

const TOOLHELP_BAD_LENGTH_TRIES: usize = 5;

/// The AI runtime a process loaded, from its module list (`Ok(None)` when it has none; `Err(())`
/// when its modules could not be read, e.g. elevated process or persistent `ERROR_BAD_LENGTH`).
fn ai_runtime_of_process(pid: u32) -> Result<Option<&'static str>, ()> {
    let bad_len = windows::core::HRESULT::from_win32(ERROR_BAD_LENGTH.0);
    let snap = retry_on_bad_length(
        TOOLHELP_BAD_LENGTH_TRIES,
        |e: &windows::core::Error| e.code() == bad_len,
        || unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) },
    )
    .map_err(|_| ())?;
    let mut names = Vec::new();
    let mut entry = MODULEENTRY32W {
        dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Module32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let len = entry
                .szModule
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szModule.len());
            names.push(
                OsString::from_wide(&entry.szModule[..len])
                    .to_string_lossy()
                    .into_owned(),
            );
            if unsafe { Module32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    Ok(ai_runtime_of(names.iter().map(String::as_str)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_on_bad_length_retries_transient_errors_and_stops_on_other_errors() {
        let mut calls = 0usize;
        let ok = retry_on_bad_length(5, |&e: &u32| e == ERROR_BAD_LENGTH.0, || {
            calls += 1;
            if calls < 3 {
                Err(ERROR_BAD_LENGTH.0)
            } else {
                Ok("ok")
            }
        });
        assert_eq!(Ok("ok"), ok);
        assert_eq!(3, calls);

        // Non-BAD_LENGTH error stops immediately without retrying.
        let mut calls = 0usize;
        let denied: Result<(), u32> =
            retry_on_bad_length(5, |&e: &u32| e == ERROR_BAD_LENGTH.0, || {
                calls += 1;
                Err(5)
            });
        assert_eq!(Err(5), denied);
        assert_eq!(1, calls);

        // Exhausting all attempts returns the last ERROR_BAD_LENGTH.
        let mut calls = 0usize;
        let exhausted: Result<(), u32> =
            retry_on_bad_length(4, |&e: &u32| e == ERROR_BAD_LENGTH.0, || {
                calls += 1;
                Err(ERROR_BAD_LENGTH.0)
            });
        assert_eq!(Err(ERROR_BAD_LENGTH.0), exhausted);
        assert_eq!(4, calls);
    }
}
