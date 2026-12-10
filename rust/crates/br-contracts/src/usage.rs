// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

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

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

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
    pub mem: GpuMem,
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct GpuMem {
    pub gpu_dedicated_mb: i64,
    pub gpu_shared_mb: i64,
    pub npu_dedicated_mb: i64,
    pub npu_shared_mb: i64,
}

impl GpuMem {
    pub fn npu_mb(&self) -> i64 {
        self.npu_dedicated_mb + self.npu_shared_mb
    }

    pub fn log_tail(&self) -> String {
        format!(
            "gpu={}/{} MB npu={} MB",
            self.gpu_dedicated_mb,
            self.gpu_shared_mb,
            self.npu_mb()
        )
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Default, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProcMem {
    pub ws_mb: i64,
    pub private_mb: i64,
    pub gpu_dedicated_mb: i64,
    pub gpu_shared_mb: i64,
    pub npu_mb: i64,
}

impl ProcMem {
    pub fn sample(pid: u32) -> Self {
        Self::from(&sample_process(pid))
    }

    #[allow(clippy::should_implement_trait)]
    pub fn add(self, o: ProcMem) -> Self {
        Self {
            ws_mb: self.ws_mb + o.ws_mb,
            private_mb: self.private_mb + o.private_mb,
            gpu_dedicated_mb: self.gpu_dedicated_mb + o.gpu_dedicated_mb,
            gpu_shared_mb: self.gpu_shared_mb + o.gpu_shared_mb,
            npu_mb: self.npu_mb + o.npu_mb,
        }
    }

    pub fn short(&self) -> String {
        format!(
            "ws={} private={} gpu={}/{} npu={}",
            self.ws_mb, self.private_mb, self.gpu_dedicated_mb, self.gpu_shared_mb, self.npu_mb
        )
    }
}

impl From<&UsageSample> for ProcMem {
    fn from(s: &UsageSample) -> Self {
        Self {
            ws_mb: s.ws_mb,
            private_mb: s.private_mb,
            gpu_dedicated_mb: s.mem.gpu_dedicated_mb,
            gpu_shared_mb: s.mem.gpu_shared_mb,
            npu_mb: s.mem.npu_mb(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryReport {
    pub agent: ProcMem,
    pub worker: Option<ProcMem>,
    pub ui: Option<ProcMem>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "crate::json::utc_timestamp::opt")]
    pub sampled_utc: Option<DateTime<Utc>>,
}

pub fn format_process_usage(
    process: &str,
    cur: &UsageSample,
    prev: Option<&UsageSample>,
) -> String {
    let dcpu = prev.map_or(0.0, |p| (cur.cpu_ms - p.cpu_ms).max(0.0));
    let dgpu = prev.map_or(0.0, |p| (cur.gpu_ms - p.gpu_ms).max(0.0));
    let dnpu = prev.map_or(0.0, |p| (cur.npu_ms - p.npu_ms).max(0.0));
    format!(
        "usage {process}: cpu={:.1} (+{dcpu:.1}) gpu={:.1} (+{dgpu:.1}) npu={:.1} (+{dnpu:.1}) private={} ws={} gpu_mem={}/{} npu_mem={}",
        cur.cpu_ms,
        cur.gpu_ms,
        cur.npu_ms,
        cur.private_mb,
        cur.ws_mb,
        cur.mem.gpu_dedicated_mb,
        cur.mem.gpu_shared_mb,
        cur.mem.npu_mb()
    )
}

pub fn sample_process(pid: u32) -> UsageSample {
    let (ws_mb, private_mb, cpu_ms) = sample_mem_and_cpu(pid);
    let (gpu_ms, npu_ms) = sample_gpu_npu_ms(pid);
    let mem = if pid == 0 {
        GpuMem::default()
    } else {
        sample_gpu_memory(pid)
    };
    UsageSample {
        at: Instant::now(),
        ws_mb,
        private_mb,
        cpu_ms,
        gpu_ms,
        npu_ms,
        mem,
    }
}

pub fn sample_memory(pid: u32) -> (i64, i64) {
    let (ws_mb, private_mb, _) = sample_mem_and_cpu(pid);
    (ws_mb, private_mb)
}

pub fn sample_gpu_memory(pid: u32) -> GpuMem {
    let mut out = GpuMem::default();
    let pattern = format!("pid_{pid}_*");
    let Some([dedicated, shared]) = pdh_read_two("GPU Process Memory", &pattern) else {
        return out;
    };
    let kinds = adapter_kinds();
    let kind_of = |name: &str| {
        parse_luid(name)
            .and_then(|luid| kinds.get(&luid).copied())
            .unwrap_or(AdapterKind::Gpu)
    };
    for (name, bytes) in dedicated {
        let mb = bytes / 1_048_576;
        match kind_of(&name) {
            AdapterKind::Npu => out.npu_dedicated_mb += mb,
            AdapterKind::Gpu => out.gpu_dedicated_mb += mb,
        }
    }
    for (name, bytes) in shared {
        let mb = bytes / 1_048_576;
        match kind_of(&name) {
            AdapterKind::Npu => out.npu_shared_mb += mb,
            AdapterKind::Gpu => out.gpu_shared_mb += mb,
        }
    }
    out
}

pub fn sample_adapter_memory() -> Vec<(u64, AdapterKind, i64, i64)> {
    let Some([dedicated, shared]) = pdh_read_two("GPU Adapter Memory", "*") else {
        return Vec::new();
    };
    let kinds = adapter_kinds();
    let mut map: std::collections::BTreeMap<u64, (i64, i64)> = std::collections::BTreeMap::new();
    for (name, bytes) in dedicated {
        if let Some(luid) = parse_luid(&name) {
            map.entry(luid).or_default().0 += bytes / 1_048_576;
        }
    }
    for (name, bytes) in shared {
        if let Some(luid) = parse_luid(&name) {
            map.entry(luid).or_default().1 += bytes / 1_048_576;
        }
    }
    map.into_iter()
        .map(|(luid, (d, s))| {
            let kind = kinds.get(&luid).copied().unwrap_or(AdapterKind::Gpu);
            (luid, kind, d, s)
        })
        .collect()
}

fn pdh_read_two(object: &str, instance: &str) -> Option<[Vec<(String, i64)>; 2]> {
    let mut query = PDH_HQUERY::default();
    // SAFETY: query is a valid stack out-pointer; opened query is closed by PdhQueryGuard.
    if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
        return None;
    }
    let _guard = PdhQueryGuard(query);
    let mut counters = [PDH_HCOUNTER::default(); 2];
    for (slot, name) in counters.iter_mut().zip(["Dedicated Usage", "Shared Usage"]) {
        let path = format!(r"\{object}({instance})\{name}");
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        // SAFETY: query is open, wide is NUL-terminated UTF-16, and slot is a valid out-pointer.
        if unsafe { PdhAddEnglishCounterW(query, PCWSTR(wide.as_ptr()), 0, slot) } != 0 {
            return None;
        }
    }
    // SAFETY: query is a live PDH query handle with valid counters attached.
    if unsafe { PdhCollectQueryData(query) } != 0 {
        return None;
    }
    Some([pdh_items(counters[0]), pdh_items(counters[1])])
}

fn pdh_items(counter: PDH_HCOUNTER) -> Vec<(String, i64)> {
    let mut size = 0u32;
    let mut count = 0u32;
    // SAFETY: counter belongs to the live query and passing None queries the required byte size.
    let rc = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_LARGE, &mut size, &mut count, None)
    };
    if rc != PDH_MORE_DATA || size == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: buf is 8-byte aligned for PDH_FMT_COUNTERVALUE_ITEM_W and at least size bytes long.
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
        return Vec::new();
    }
    // SAFETY: PdhGetFormattedCounterArrayW succeeded and initialized count items inside buf.
    let items = unsafe {
        std::slice::from_raw_parts(
            buf.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
            count as usize,
        )
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if item.szName.is_null() || item.FmtValue.CStatus > 1 {
            continue;
        }
        // SAFETY: PDH_FMT_LARGE populates the largeValue union field when CStatus indicates valid data.
        let value = unsafe { item.FmtValue.Anonymous.largeValue };
        if value <= 0 {
            continue;
        }
        // SAFETY: item.szName is non-null and points to a NUL-terminated UTF-16 string stored inside buf.
        let name = unsafe {
            let mut len = 0usize;
            while *item.szName.0.add(len) != 0 {
                len += 1;
            }
            OsString::from_wide(std::slice::from_raw_parts(item.szName.0, len))
                .to_string_lossy()
                .into_owned()
        };
        out.push((name, value));
    }
    out
}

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
            // SAFETY: OwnedHandle exclusively owns this valid Win32 handle and closes it once on drop.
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
            // SAFETY: PdhQueryGuard exclusively owns this open PDH query handle and closes it once on drop.
            unsafe {
                let _ = PdhCloseQuery(self.0);
            }
        }
    }
}

fn sample_mem_and_cpu(pid: u32) -> (i64, i64, f64) {
    let (handle, _owned) = if pid == std::process::id() {
        // SAFETY: GetCurrentProcess returns a constant pseudo-handle that does not need closing.
        (unsafe { GetCurrentProcess() }, None)
    } else {
        if pid == 0 {
            return (0, 0, 0.0);
        }
        // SAFETY: OpenProcess opens a limited-query handle immediately wrapped in OwnedHandle.
        let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
            return (0, 0, 0.0);
        };
        (h, Some(OwnedHandle(h)))
    };

    let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: handle is live and pmc is a valid PROCESS_MEMORY_COUNTERS_EX with cb matching its size.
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
    // SAFETY: handle is live and all four FILETIME pointers reference valid stack variables.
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
    // SAFETY: DXCoreCreateAdapterFactory creates a reference-counted COM factory managed by windows-rs.
    let Ok(factory) = (unsafe { DXCoreCreateAdapterFactory::<IDXCoreAdapterFactory>() }) else {
        return;
    };
    for filter in [
        DXCORE_ADAPTER_ATTRIBUTE_D3D12_GENERIC_ML,
        DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE,
        DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS,
    ] {
        // SAFETY: factory is a valid COM interface and &[filter] is a valid 1-element GUID slice.
        let Ok(list) = (unsafe { factory.CreateAdapterList::<IDXCoreAdapterList>(&[filter]) })
        else {
            continue;
        };
        // SAFETY: list is a valid IDXCoreAdapterList COM interface.
        let count = unsafe { list.GetAdapterCount() };
        for i in 0..count {
            // SAFETY: i is strictly less than GetAdapterCount() on this valid adapter list.
            let Ok(adapter) = (unsafe { list.GetAdapter::<IDXCoreAdapter>(i) }) else {
                continue;
            };
            let mut luid = LUID::default();
            // SAFETY: adapter is valid and luid buffer size matches InstanceLuid (size_of::<LUID>()).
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
            // SAFETY: adapter is valid and the attribute GUID is a static constant.
            let has_graphics =
                unsafe { adapter.IsAttributeSupported(&DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS) };
            // SAFETY: adapter is valid and the attribute GUID is a static constant.
            let has_ml =
                unsafe { adapter.IsAttributeSupported(&DXCORE_ADAPTER_ATTRIBUTE_D3D12_GENERIC_ML) };
            // SAFETY: adapter is valid and the attribute GUID is a static constant.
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
    // SAFETY: adapter is a valid IDXCoreAdapter COM interface.
    let size = unsafe { adapter.GetPropertySize(DriverDescription) }.ok()?;
    if size == 0 || size > 4096 {
        return None;
    }
    let mut buf = vec![0u8; size];
    // SAFETY: buf is writable and sized to the exact byte length returned by GetPropertySize.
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
    // SAFETY: CreateDXGIFactory1 creates a reference-counted COM factory managed by windows-rs.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return;
    };
    let mut i = 0u32;
    // SAFETY: factory is a valid IDXGIFactory1 COM interface; EnumAdapters1 returns Err past the last adapter.
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
        i += 1;
        // SAFETY: adapter is a valid IDXGIAdapter1 returned by EnumAdapters1.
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
    // SAFETY: query is a valid stack out-pointer; opened query is closed by PdhQueryGuard.
    if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
        return (0.0, 0.0);
    }
    let _guard = PdhQueryGuard(query);

    let path = format!(r"\GPU Engine(pid_{pid}_*)\Running Time");
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let mut counter = PDH_HCOUNTER::default();
    // SAFETY: query is open, wide is NUL-terminated UTF-16, and counter is a valid stack out-pointer.
    if unsafe { PdhAddEnglishCounterW(query, PCWSTR(wide.as_ptr()), 0, &mut counter) } != 0 {
        return (0.0, 0.0);
    }
    // SAFETY: query is a live PDH query handle with the counter attached.
    if unsafe { PdhCollectQueryData(query) } != 0 {
        return (0.0, 0.0);
    }

    let mut size = 0u32;
    let mut count = 0u32;
    // SAFETY: counter belongs to the live query and passing None queries the required byte size.
    let rc = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_LARGE, &mut size, &mut count, None)
    };
    if rc != PDH_MORE_DATA || size == 0 {
        return (0.0, 0.0);
    }

    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: buf is 8-byte aligned for PDH_FMT_COUNTERVALUE_ITEM_W and at least size bytes long.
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

    // SAFETY: PdhGetFormattedCounterArrayW succeeded and initialized count items inside buf.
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
        // SAFETY: PDH_FMT_LARGE populates the largeValue union field when CStatus indicates valid data.
        let ticks = unsafe { item.FmtValue.Anonymous.largeValue };
        if ticks <= 0 {
            continue;
        }
        let ms = (ticks as f64) / 10_000.0;
        // SAFETY: item.szName is non-null and points to a NUL-terminated UTF-16 string stored inside buf.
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
    fn gpu_memory_of_current_process_is_non_negative() {
        let m = sample_gpu_memory(std::process::id());
        assert!(m.gpu_dedicated_mb >= 0 && m.gpu_shared_mb >= 0, "{m:?}");
        assert!(m.npu_dedicated_mb >= 0 && m.npu_shared_mb >= 0, "{m:?}");
        for (_, _, d, s) in sample_adapter_memory() {
            assert!(d >= 0 && s >= 0);
        }
    }

    #[test]
    fn format_process_usage_includes_gpu_and_npu_memory() {
        let s = UsageSample {
            at: Instant::now(),
            ws_mb: 100,
            private_mb: 200,
            cpu_ms: 1.0,
            gpu_ms: 0.0,
            npu_ms: 0.0,
            mem: GpuMem {
                gpu_dedicated_mb: 12,
                gpu_shared_mb: 34,
                npu_dedicated_mb: 5,
                npu_shared_mb: 700,
            },
        };
        let line = format_process_usage("worker", &s, None);
        assert!(line.ends_with("gpu_mem=12/34 npu_mem=705"), "{line}");
        assert_eq!("gpu=12/34 MB npu=705 MB", s.mem.log_tail());
        let p = ProcMem::from(&s);
        assert_eq!(705, p.npu_mb);
        assert_eq!("ws=100 private=200 gpu=12/34 npu=705", p.short());
        assert_eq!(400, p.add(p).private_mb);
    }

    #[test]
    fn memory_report_serde_camel_case_round_trip() {
        let r = MemoryReport {
            agent: ProcMem {
                ws_mb: 1,
                private_mb: 2,
                ..Default::default()
            },
            worker: None,
            ui: Some(ProcMem::default()),
            sampled_utc: None,
        };
        let j = serde_json::to_string(&r).unwrap();
        assert!(j.contains("\"privateMb\":2"), "{j}");
        assert!(j.contains("\"npuMb\":0"), "{j}");
        let back: MemoryReport = serde_json::from_str(&j).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn classify_description_detects_npu_and_gpu() {
        assert_eq!(AdapterKind::Npu, classify_description("Intel(R) AI Boost"));
        assert_eq!(AdapterKind::Npu, classify_description("Qualcomm Hexagon NPU"));
        assert_eq!(AdapterKind::Gpu, classify_description("Intel(R) Arc(TM) Graphics"));
    }
}
