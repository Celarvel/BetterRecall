// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Per-process resource usage sampler (memory, CPU, GPU and NPU time) for debug diagnostics.

use std::collections::HashMap;
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::sync::OnceLock;
use std::time::Instant;

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, LUID};
use windows::Win32::Graphics::DXCore::{
    DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE, DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS,
    DXCoreCreateAdapterFactory, DriverDescription, IDXCoreAdapter, IDXCoreAdapterFactory,
    IDXCoreAdapterList, InstanceLuid,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhOpenQueryW,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::{GUID, PCWSTR};

/// `DXCORE_ADAPTER_ATTRIBUTE_D3D12_GENERIC_ML` (`{b71b0d41-1088-422f-a27c-0250b7d3a988}`).
const DXCORE_ADAPTER_ATTRIBUTE_D3D12_GENERIC_ML: GUID =
    GUID::from_u128(0xb71b0d41_1088_422f_a27c_0250b7d3a988);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterKind {
    Gpu,
    Npu,
}

#[derive(Debug, Clone, Copy)]
pub struct UsageSample {
    pub at: Instant,
    pub ws_mb: i64,
    pub private_mb: i64,
    pub cpu_ms: f64,
    pub gpu_ms: f64,
    pub npu_ms: f64,
}

/// Formats a periodic per-process usage line, computing deltas against `prev`.
pub fn format_process_usage(
    process: &str,
    cur: &UsageSample,
    prev: Option<&UsageSample>,
) -> String {
    let dcpu = prev.map_or(0.0, |p| (cur.cpu_ms - p.cpu_ms).max(0.0));
    let dgpu = prev.map_or(0.0, |p| (cur.gpu_ms - p.gpu_ms).max(0.0));
    let dnpu = prev.map_or(0.0, |p| (cur.npu_ms - p.npu_ms).max(0.0));
    format!(
        "usage {process}: cpu={:.1} (+{dcpu:.1}) gpu={:.1} (+{dgpu:.1}) npu={:.1} (+{dnpu:.1}) private={} ws={}",
        cur.cpu_ms, cur.gpu_ms, cur.npu_ms, cur.private_mb, cur.ws_mb
    )
}

/// Samples working set, private memory, cumulative CPU time, and cumulative GPU/NPU engine time
/// for `pid`. Any Win32/PDH/DXGI/DXCore failure yields `0` / `0.0` for that field and never panics.
pub fn sample_process(pid: u32) -> UsageSample {
    let (ws_mb, private_mb, cpu_ms) = sample_mem_and_cpu(pid);
    let (gpu_ms, npu_ms) = sample_gpu_npu_ms(pid);
    UsageSample {
        at: Instant::now(),
        ws_mb,
        private_mb,
        cpu_ms,
        gpu_ms,
        npu_ms,
    }
}

/// Parses an adapter LUID (`((hi as u64) << 32) | (lo as u64)`) from a PDH GPU Engine instance
/// name such as `pid_1234_luid_0x00000000_0x0000D1E2_phys_0_eng_3_engtype_Compute`.
pub fn parse_luid(instance: &str) -> Option<u64> {
    let lower = instance.to_ascii_lowercase();
    let idx = lower.find("luid_")?;
    let rest = &instance[idx + "luid_".len()..];
    let mut parts = rest.split('_');
    let hi_str = parts.next()?;
    let lo_str = parts.next()?;
    let hi_hex = hi_str
        .strip_prefix("0x")
        .or_else(|| hi_str.strip_prefix("0X"))?;
    let lo_hex = lo_str
        .strip_prefix("0x")
        .or_else(|| lo_str.strip_prefix("0X"))?;
    let hi = u32::from_str_radix(hi_hex, 16).ok()?;
    let lo = u32::from_str_radix(lo_hex, 16).ok()?;
    Some((u64::from(hi) << 32) | u64::from(lo))
}

/// Classifies an adapter description string as NPU or GPU.
pub fn classify_description(desc: &str) -> AdapterKind {
    let lower = desc.to_ascii_lowercase();
    if lower.contains("npu") || lower.contains("ai boost") {
        AdapterKind::Npu
    } else {
        AdapterKind::Gpu
    }
}

fn luid_to_u64(luid: LUID) -> u64 {
    (u64::from(luid.HighPart as u32) << 32) | u64::from(luid.LowPart)
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct PdhQueryGuard(PDH_HQUERY);

impl Drop for PdhQueryGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = PdhCloseQuery(self.0);
            }
        }
    }
}

fn sample_mem_and_cpu(pid: u32) -> (i64, i64, f64) {
    let (handle, _owned) = if pid == std::process::id() {
        (unsafe { GetCurrentProcess() }, None)
    } else {
        if pid == 0 {
            return (0, 0, 0.0);
        }
        let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
            return (0, 0, 0.0);
        };
        (h, Some(OwnedHandle(h)))
    };

    let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let (ws_mb, private_mb) = if unsafe {
        GetProcessMemoryInfo(
            handle,
            (&raw mut pmc).cast(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    }
    .is_ok()
    {
        (
            (pmc.WorkingSetSize / 1_048_576) as i64,
            (pmc.PrivateUsage / 1_048_576) as i64,
        )
    } else {
        (0, 0)
    };

    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let cpu_ms = if unsafe {
        GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
    }
    .is_ok()
    {
        (filetime_to_u64(kernel) + filetime_to_u64(user)) as f64 / 10_000.0
    } else {
        0.0
    };

    (ws_mb, private_mb, cpu_ms)
}

fn adapter_kinds() -> &'static HashMap<u64, AdapterKind> {
    static MAP: OnceLock<HashMap<u64, AdapterKind>> = OnceLock::new();
    MAP.get_or_init(build_adapter_kind_map)
}

fn build_adapter_kind_map() -> HashMap<u64, AdapterKind> {
    let mut map = HashMap::new();
    collect_dxcore_adapters(&mut map);
    collect_dxgi_adapters(&mut map);
    map
}

fn collect_dxcore_adapters(map: &mut HashMap<u64, AdapterKind>) {
    let Ok(factory) = (unsafe { DXCoreCreateAdapterFactory::<IDXCoreAdapterFactory>() }) else {
        return;
    };
    for filter in [
        DXCORE_ADAPTER_ATTRIBUTE_D3D12_GENERIC_ML,
        DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE,
        DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS,
    ] {
        let Ok(list) = (unsafe { factory.CreateAdapterList::<IDXCoreAdapterList>(&[filter]) })
        else {
            continue;
        };
        let count = unsafe { list.GetAdapterCount() };
        for i in 0..count {
            let Ok(adapter) = (unsafe { list.GetAdapter::<IDXCoreAdapter>(i) }) else {
                continue;
            };
            let mut luid = LUID::default();
            if unsafe {
                adapter.GetProperty(
                    InstanceLuid,
                    std::mem::size_of::<LUID>(),
                    (&raw mut luid).cast::<c_void>(),
                )
            }
            .is_err()
            {
                continue;
            }
            let desc = dxcore_description(&adapter).unwrap_or_default();
            let has_graphics =
                unsafe { adapter.IsAttributeSupported(&DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS) };
            let has_ml =
                unsafe { adapter.IsAttributeSupported(&DXCORE_ADAPTER_ATTRIBUTE_D3D12_GENERIC_ML) };
            let has_compute = unsafe {
                adapter.IsAttributeSupported(&DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE)
            };
            let kind = if classify_description(&desc) == AdapterKind::Npu
                || (!has_graphics && (has_ml || has_compute))
            {
                AdapterKind::Npu
            } else {
                AdapterKind::Gpu
            };
            let key = luid_to_u64(luid);
            match map.get(&key).copied() {
                Some(AdapterKind::Npu) => {}
                _ => {
                    map.insert(key, kind);
                }
            }
        }
    }
}

fn dxcore_description(adapter: &IDXCoreAdapter) -> Option<String> {
    let size = unsafe { adapter.GetPropertySize(DriverDescription) }.ok()?;
    if size == 0 || size > 4096 {
        return None;
    }
    let mut buf = vec![0u8; size];
    unsafe {
        adapter
            .GetProperty(
                DriverDescription,
                buf.len(),
                buf.as_mut_ptr().cast::<c_void>(),
            )
            .ok()?;
    }
    while buf.last() == Some(&0) {
        buf.pop();
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn collect_dxgi_adapters(map: &mut HashMap<u64, AdapterKind>) {
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return;
    };
    let mut i = 0u32;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
        i += 1;
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        let key = luid_to_u64(desc.AdapterLuid);
        map.entry(key)
            .or_insert_with(|| classify_description(&name));
    }
}

fn sample_gpu_npu_ms(pid: u32) -> (f64, f64) {
    let mut query = PDH_HQUERY::default();
    if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
        return (0.0, 0.0);
    }
    let _guard = PdhQueryGuard(query);

    let path = format!(r"\GPU Engine(pid_{pid}_*)\Running Time");
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let mut counter = PDH_HCOUNTER::default();
    if unsafe { PdhAddEnglishCounterW(query, PCWSTR(wide.as_ptr()), 0, &mut counter) } != 0 {
        return (0.0, 0.0);
    }
    if unsafe { PdhCollectQueryData(query) } != 0 {
        return (0.0, 0.0);
    }

    let mut size = 0u32;
    let mut count = 0u32;
    let rc = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_LARGE, &mut size, &mut count, None)
    };
    if rc != PDH_MORE_DATA || size == 0 {
        return (0.0, 0.0);
    }

    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let rc = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_LARGE,
            &mut size,
            &mut count,
            Some(buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>()),
        )
    };
    if rc != 0 {
        return (0.0, 0.0);
    }

    let items = unsafe {
        std::slice::from_raw_parts(
            buf.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
            count as usize,
        )
    };
    let kinds = adapter_kinds();
    let mut gpu_ms = 0.0f64;
    let mut npu_ms = 0.0f64;

    for item in items {
        if item.szName.is_null() || item.FmtValue.CStatus > 1 {
            continue;
        }
        let ticks = unsafe { item.FmtValue.Anonymous.largeValue };
        if ticks <= 0 {
            continue;
        }
        let ms = (ticks as f64) / 10_000.0;
        let name = unsafe {
            let mut len = 0usize;
            while *item.szName.0.add(len) != 0 {
                len += 1;
            }
            OsString::from_wide(std::slice::from_raw_parts(item.szName.0, len))
                .to_string_lossy()
                .into_owned()
        };
        let kind = parse_luid(&name)
            .and_then(|luid| kinds.get(&luid).copied())
            .unwrap_or(AdapterKind::Gpu);
        match kind {
            AdapterKind::Npu => npu_ms += ms,
            AdapterKind::Gpu => gpu_ms += ms,
        }
    }

    (gpu_ms, npu_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_current_process_reports_memory_and_cpu() {
        let s = sample_process(std::process::id());
        assert!(s.private_mb > 0, "expected private_mb > 0, got {}", s.private_mb);
        assert!(s.cpu_ms >= 0.0, "expected cpu_ms >= 0.0, got {}", s.cpu_ms);
    }

    #[test]
    fn parse_luid_extracts_hi_and_lo() {
        let inst = "pid_1234_luid_0x00000000_0x0000D1E2_phys_0_eng_3_engtype_Compute";
        assert_eq!(Some(0x0000_0000_0000_D1E2), parse_luid(inst));

        let inst_hi = "pid_99_luid_0x00000001_0x00ABCDEF_phys_0_eng_0_engtype_3D";
        assert_eq!(Some(0x0000_0001_00AB_CDEF), parse_luid(inst_hi));

        assert_eq!(None, parse_luid("pid_1234_phys_0_eng_0"));
    }

    #[test]
    fn classify_description_detects_npu_and_gpu() {
        assert_eq!(AdapterKind::Npu, classify_description("Intel(R) AI Boost"));
        assert_eq!(AdapterKind::Npu, classify_description("Qualcomm Hexagon NPU"));
        assert_eq!(AdapterKind::Gpu, classify_description("Intel(R) Arc(TM) Graphics"));
    }
}
