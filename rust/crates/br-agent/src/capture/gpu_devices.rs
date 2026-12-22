// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! DXGI adapter/output enumeration and shared D3D11 device cache.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use br_contracts::ReplaySettings;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
    QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11VideoContext,
    ID3D11VideoDevice,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_MINIMUM_POWER,
    IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6, IDXGIOutput,
};
use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
use windows::core::{Interface, PCWSTR};

use crate::native::to_wide_z;
use crate::util::AgentLog;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputInfo {
    pub index: i32,
    pub device_name: String,
    pub adapter_luid: i64,
    pub vendor_id: u32,
    pub adapter_name: String,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub monitor: isize,
    pub refresh_hz: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    pub luid: i64,
    pub vendor_id: u32,
    pub name: String,
    pub software: bool,
    pub integrated: bool,
    pub vram_mb: i64,
    pub device_id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterCandidate {
    pub luid: i64,
    pub name: String,
    pub vendor_id: u32,
    pub software: bool,
    pub integrated: bool,
    pub lists_output: bool,
    pub drives_output: bool,
}

pub fn candidate_adapters(
    _output: &OutputInfo,
    adapters: &[AdapterCandidate],
    tried: &[i64],
) -> Vec<i64> {
    let mut out = Vec::new();
    for pass in [true, false] {
        for a in adapters {
            if a.software || tried.contains(&a.luid) || out.contains(&a.luid) {
                continue;
            }
            if if pass { a.drives_output } else { a.lists_output } {
                out.push(a.luid);
            }
        }
    }
    out
}

pub fn dedupe_outputs(outputs: Vec<OutputInfo>) -> Vec<OutputInfo> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(outputs.len());
    for mut o in outputs {
        if seen.insert(o.device_name.clone()) {
            o.index = out.len() as i32;
            out.push(o);
        }
    }
    out
}

pub fn output_matches_dxgi(output: &OutputInfo, device_name: &str, hmonitor: isize) -> bool {
    output.device_name == device_name || (output.monitor != 0 && hmonitor == output.monitor)
}

pub struct GpuDevice {
    pub luid: i64,
    pub vendor_id: u32,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub multithread: ID3D11Multithread,
    pub video_device: ID3D11VideoDevice,
    pub video_context: ID3D11VideoContext,
    pub gate: Mutex<()>,
    disposed: AtomicBool,
}

// SAFETY: D3D11 device/context interfaces are created with `SetMultithreadProtected(true)` and shared access is serialized by `gate`.
unsafe impl Send for GpuDevice {}
// SAFETY: `ID3D11Device` is free-threaded and immediate context/video context access is protected by `SetMultithreadProtected(true)` and `gate`.
unsafe impl Sync for GpuDevice {}

impl GpuDevice {
    pub fn is_disposed(&self) -> bool {
        self.disposed.load(Ordering::Acquire)
    }

    pub fn mark_disposed(&self) {
        self.disposed.store(true, Ordering::Release);
    }
}

pub struct GpuDevices;

pub fn is_integrated_adapter(name: &str, dedicated_vram_bytes: u64, software: bool) -> bool {
    !software && br_contracts::is_integrated_gpu(name, dedicated_vram_bytes)
}

impl GpuDevices {
    pub const VENDOR_INTEL: u32 = 0x8086;
    pub const VENDOR_AMD: u32 = 0x1002;
    pub const VENDOR_NVIDIA: u32 = 0x10DE;

    pub const fn luid_to_i64(luid: LUID) -> i64 {
        ((luid.HighPart as i64) << 32) | (luid.LowPart as i64)
    }

    pub fn pdh_luid_token(luid: i64) -> String {
        let hi = (luid >> 32) as u32;
        let lo = luid as u32;
        format!("luid_0x{hi:08X}_0x{lo:08X}")
    }

    pub fn adapters() -> Vec<AdapterInfo> {
        let mut list = Vec::new();
        // SAFETY: CreateDXGIFactory1 has no pointer preconditions and returns a fresh DXGI factory.
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return list;
        };
        let mut i = 0u32;
        // SAFETY: `factory` is a live IDXGIFactory1.
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
            i += 1;
            // SAFETY: `adapter` is a live IDXGIAdapter1 returned by EnumAdapters1.
            if let Ok(d) = unsafe { adapter.GetDesc1() } {
                let vram = (d.DedicatedVideoMemory / 1_048_576) as i64;
                let software = (d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;
                let name = wide_z_to_string(&d.Description);
                list.push(AdapterInfo {
                    luid: Self::luid_to_i64(d.AdapterLuid),
                    vendor_id: d.VendorId,
                    software,
                    integrated: is_integrated_adapter(&name, d.DedicatedVideoMemory as u64, software),
                    name,
                    vram_mb: vram,
                    device_id: d.DeviceId,
                });
            }
        }
        list
    }

    pub fn outputs() -> Vec<OutputInfo> {
        let mut list = Vec::new();
        // SAFETY: CreateDXGIFactory1 has no pointer preconditions and returns a fresh DXGI factory.
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return list;
        };
        let mut index = 0i32;
        let mut a = 0u32;
        // SAFETY: `factory` is a live IDXGIFactory1.
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(a) } {
            a += 1;
            // SAFETY: `adapter` is a live IDXGIAdapter1 returned by EnumAdapters1.
            let Ok(ad) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            if (ad.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0 {
                continue;
            }
            let adapter_name = wide_z_to_string(&ad.Description);
            let luid = Self::luid_to_i64(ad.AdapterLuid);
            let mut o = 0u32;
            // SAFETY: `adapter` is a live IDXGIAdapter1.
            while let Ok(output) = unsafe { adapter.EnumOutputs(o) } {
                o += 1;
                // SAFETY: `output` is a live IDXGIOutput returned by EnumOutputs.
                let Ok(od) = (unsafe { output.GetDesc() }) else {
                    continue;
                };
                if !od.AttachedToDesktop.as_bool() {
                    continue;
                }
                let r = od.DesktopCoordinates;
                let dev_name = wide_z_to_string(&od.DeviceName);
                let hz = normalize_refresh(refresh_hz(&dev_name));
                list.push(OutputInfo {
                    index,
                    device_name: dev_name,
                    adapter_luid: luid,
                    vendor_id: ad.VendorId,
                    adapter_name: adapter_name.clone(),
                    left: r.left,
                    top: r.top,
                    width: r.right - r.left,
                    height: r.bottom - r.top,
                    monitor: od.Monitor.0 as isize,
                    refresh_hz: hz,
                });
                index += 1;
            }
        }
        dedupe_outputs(list)
    }

    pub fn adapter_candidates(
        output: &OutputInfo,
    ) -> Vec<(AdapterCandidate, Option<IDXGIOutput>)> {
        // SAFETY: CreateDXGIFactory1 has no pointer preconditions and returns a fresh DXGI factory.
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return Vec::new();
        };
        let display_luid = Self::display_adapter_luid(&output.device_name);
        let mut adapters_raw: Vec<IDXGIAdapter1> = Vec::new();
        if let Ok(f6) = factory.cast::<IDXGIFactory6>() {
            let mut i = 0u32;
            // SAFETY: `f6` is a valid IDXGIFactory6 obtained via QueryInterface.
            while let Ok(a) = unsafe {
                f6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_MINIMUM_POWER)
            } {
                adapters_raw.push(a);
                i += 1;
            }
        } else {
            let mut i = 0u32;
            // SAFETY: `factory` is a live IDXGIFactory1.
            while let Ok(a) = unsafe { factory.EnumAdapters1(i) } {
                adapters_raw.push(a);
                i += 1;
            }
        }
        let mut out = Vec::with_capacity(adapters_raw.len());
        for adapter in adapters_raw {
            // SAFETY: `adapter` is a live IDXGIAdapter1 from factory enumeration.
            let Ok(ad) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            let luid = Self::luid_to_i64(ad.AdapterLuid);
            let software = (ad.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;
            let name = wide_z_to_string(&ad.Description);
            let integrated = is_integrated_adapter(&name, ad.DedicatedVideoMemory as u64, software);
            let mut matched: Option<IDXGIOutput> = None;
            let mut o = 0u32;
            // SAFETY: `adapter` is a live IDXGIAdapter1.
            while let Ok(dx_out) = unsafe { adapter.EnumOutputs(o) } {
                o += 1;
                // SAFETY: `dx_out` is a live IDXGIOutput returned by EnumOutputs.
                let Ok(od) = (unsafe { dx_out.GetDesc() }) else {
                    continue;
                };
                if !od.AttachedToDesktop.as_bool() {
                    continue;
                }
                let dev_name = wide_z_to_string(&od.DeviceName);
                if output_matches_dxgi(output, &dev_name, od.Monitor.0 as isize) {
                    matched = Some(dx_out);
                    break;
                }
            }
            out.push((
                AdapterCandidate {
                    luid,
                    name,
                    vendor_id: ad.VendorId,
                    software,
                    integrated,
                    lists_output: matched.is_some(),
                    drives_output: display_luid == Some(luid),
                },
                matched,
            ));
        }
        out
    }

    pub fn display_adapter_luid(device_name: &str) -> Option<i64> {
        let mut n_paths = 0u32;
        let mut n_modes = 0u32;
        // SAFETY: `n_paths` and `n_modes` are valid stack out-pointers.
        let r = unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, &mut n_modes)
        };
        if r != ERROR_SUCCESS || n_paths == 0 {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); n_modes as usize];
        // SAFETY: `paths` and `modes` are allocated with capacities matching `n_paths` and `n_modes`.
        let r = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut n_paths,
                paths.as_mut_ptr(),
                &mut n_modes,
                modes.as_mut_ptr(),
                None,
            )
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        paths.truncate(n_paths as usize);
        for p in &paths {
            let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            src.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            src.header.adapterId = p.sourceInfo.adapterId;
            src.header.id = p.sourceInfo.id;
            // SAFETY: `src.header` is the leading field of `DISPLAYCONFIG_SOURCE_DEVICE_NAME` with `header.size` set to the full struct size.
            let rc = unsafe { DisplayConfigGetDeviceInfo(&mut src.header) };
            if rc == 0 && wide_z_to_string(&src.viewGdiDeviceName).eq_ignore_ascii_case(device_name)
            {
                return Some(Self::luid_to_i64(p.sourceInfo.adapterId));
            }
        }
        None
    }

    pub fn find_adapter(factory: &IDXGIFactory1, luid: i64) -> Option<IDXGIAdapter1> {
        let mut i = 0u32;
        // SAFETY: `factory` is a live IDXGIFactory1.
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
            i += 1;
            // SAFETY: `adapter` is a live IDXGIAdapter1 returned by EnumAdapters1.
            if let Ok(d) = unsafe { adapter.GetDesc1() }
                && Self::luid_to_i64(d.AdapterLuid) == luid
            {
                return Some(adapter);
            }
        }
        None
    }

    pub fn create_device(luid: i64) -> Result<Arc<GpuDevice>, String> {
        // SAFETY: CreateDXGIFactory1 has no pointer preconditions.
        let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }
            .map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
        let adapter =
            Self::find_adapter(&factory, luid).ok_or_else(|| "Adapter not found.".to_string())?;
        // SAFETY: `adapter` is a live IDXGIAdapter1 returned by `find_adapter`.
        let desc = unsafe { adapter.GetDesc1() }.map_err(|e| format!("GetDesc1: {e}"))?;
        let base_adapter: IDXGIAdapter = adapter
            .cast()
            .map_err(|e| format!("IDXGIAdapter cast: {e}"))?;
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let mut device = None;
        let mut context = None;
        // SAFETY: `base_adapter` is a valid IDXGIAdapter, `levels` is a valid slice, and `device`/`context` are valid out-pointers.
        unsafe {
            D3D11CreateDevice(
                &base_adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
        let device = device.ok_or_else(|| "D3D11CreateDevice returned null device".to_string())?;
        let context =
            context.ok_or_else(|| "D3D11CreateDevice returned null context".to_string())?;
        let multithread: ID3D11Multithread = device
            .cast()
            .map_err(|e| format!("ID3D11Multithread: {e}"))?;
        // SAFETY: `multithread` is a valid ID3D11Multithread queried from the newly created device.
        unsafe {
            let _ = multithread.SetMultithreadProtected(true);
        }
        let video_device: ID3D11VideoDevice = device
            .cast()
            .map_err(|e| format!("ID3D11VideoDevice: {e}"))?;
        let video_context: ID3D11VideoContext = context
            .cast()
            .map_err(|e| format!("ID3D11VideoContext: {e}"))?;
        AgentLog::info(&format!("d3d11 device on vendor 0x{:04X}", desc.VendorId));
        Ok(Arc::new(GpuDevice {
            luid,
            vendor_id: desc.VendorId,
            device,
            context,
            multithread,
            video_device,
            video_context,
            gate: Mutex::new(()),
            disposed: AtomicBool::new(false),
        }))
    }
}

#[derive(Default)]
pub struct GpuDeviceCache {
    devices: Mutex<HashMap<i64, Arc<GpuDevice>>>,
}

impl GpuDeviceCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, luid: i64) -> Result<Arc<GpuDevice>, String> {
        let mut map = self.devices.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(d) = map.get(&luid) {
            return Ok(d.clone());
        }
        let d = GpuDevices::create_device(luid)?;
        map.insert(luid, d.clone());
        Ok(d)
    }

    pub fn invalidate(&self, luid: i64) {
        let removed = self
            .devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&luid);
        // LOCK: drop `self.devices` before `dispose_shared()` which polls `d.gate` for up to 1 s.
        if let Some(d) = removed {
            dispose_shared(&d);
        }
    }

    pub fn is_current(&self, dev: &Arc<GpuDevice>) -> bool {
        if dev.is_disposed() {
            return false;
        }
        let map = self.devices.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&dev.luid).is_some_and(|d| Arc::ptr_eq(d, dev))
    }

    pub fn invalidate_if_removed(&self, dev: &Arc<GpuDevice>) -> bool {
        if !self.is_current(dev) {
            return true;
        }
        // SAFETY: `dev.device` is a live, multithread-protected ID3D11Device.
        let removed = unsafe { dev.device.GetDeviceRemovedReason() }.is_err();
        if !removed {
            return false;
        }
        let dropped = {
            let mut map = self.devices.lock().unwrap_or_else(|e| e.into_inner());
            if map.get(&dev.luid).is_some_and(|d| Arc::ptr_eq(d, dev)) {
                map.remove(&dev.luid)
            } else {
                None
            }
        };
        // LOCK: drop `self.devices` before `dispose_shared()` so cache lookups do not block on `d.gate`.
        if let Some(d) = dropped {
            dispose_shared(&d);
        }
        AgentLog::warn(&format!(
            "d3d11 device on adapter {:X} was removed; recreating",
            dev.luid
        ));
        true
    }

    pub fn clear(&self) {
        let all: Vec<Arc<GpuDevice>> = self
            .devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(_, d)| d)
            .collect();
        // LOCK: drain and drop `self.devices` before calling `dispose_shared()` on each device.
        for d in all {
            dispose_shared(&d);
        }
    }
}

impl Drop for GpuDeviceCache {
    fn drop(&mut self) {
        self.clear();
    }
}

fn dispose_shared(d: &GpuDevice) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        if let Ok(_g) = d.gate.try_lock() {
            d.mark_disposed();
            return;
        }
        if std::time::Instant::now() >= deadline {
            d.mark_disposed();
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

pub fn refresh_hz(device_name: &str) -> i32 {
    let wide = to_wide_z(device_name);
    let mut dm = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: `wide` is NUL-terminated UTF-16 and `dm.dmSize` is initialized to `size_of::<DEVMODEW>()`.
    let ok = unsafe { EnumDisplaySettingsW(PCWSTR(wide.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) };
    if ok.as_bool() {
        dm.dmDisplayFrequency as i32
    } else {
        0
    }
}

pub fn normalize_refresh(hz: i32) -> i32 {
    if hz <= 1 {
        return 60;
    }
    if ReplaySettings::FPS_CHOICES.contains(&(hz + 1)) {
        return hz + 1;
    }
    hz
}

fn wide_z_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..len])
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::is_integrated_adapter;

    #[test]
    fn apu_carve_outs_up_to_1_gb_are_integrated_bc4() {
        let _why = br_testwhy::why!("Bc4 (f88a64a): encoder order and bench recommender disagreed on iGPU for 512-1024 MB adapters; integrated threshold must be <= 1 GB dedicated");
        const MB: u64 = 1_048_576;
        assert!(is_integrated_adapter("Intel(R) UHD Graphics", 128 * MB, false));
        assert!(is_integrated_adapter("AMD Radeon(TM) Graphics", 512 * MB, false));
        assert!(is_integrated_adapter("AMD Radeon(TM) Graphics", 1024 * MB, false));
        assert!(!is_integrated_adapter("NVIDIA GeForce GTX 1050", 2048 * MB, false));
        assert!(!is_integrated_adapter("Microsoft Basic Render Driver", 0, true));
    }

    #[test]
    fn clear_does_not_wait_forever_on_a_held_gate() {
        let _why = br_testwhy::why!("0.4.6 C5 (6d08834): capture stop hung indefinitely when a GPU device gate stayed held; cache clear must bound its wait and mark disposed");
        use super::{GpuDeviceCache, GpuDevices};
        let Some(adapter) = GpuDevices::adapters().into_iter().next() else {
            return;
        };
        let cache = GpuDeviceCache::new();
        let Ok(dev) = cache.get(adapter.luid) else {
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let (rel_tx, rel_rx) = std::sync::mpsc::channel();
        let dev_bg = dev.clone();
        let holder = std::thread::spawn(move || {
            let _g = dev_bg.gate.lock().unwrap();
            let _ = tx.send(());
            let _ = rel_rx.recv();
        });
        rx.recv().unwrap();
        let t0 = std::time::Instant::now();
        cache.clear();
        let elapsed = t0.elapsed();
        let _ = rel_tx.send(());
        let _ = holder.join();
        assert!(dev.is_disposed());
        assert!(elapsed < std::time::Duration::from_millis(2500), "took {elapsed:?}");
    }

    fn fake_output(index: i32, name: &str, luid: i64, monitor: isize) -> super::OutputInfo {
        super::OutputInfo {
            index,
            device_name: name.to_string(),
            adapter_luid: luid,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            monitor,
            refresh_hz: 60,
        }
    }

    fn cand(
        luid: i64,
        software: bool,
        integrated: bool,
        lists_output: bool,
        drives_output: bool,
    ) -> super::AdapterCandidate {
        super::AdapterCandidate {
            luid,
            name: format!("gpu-{luid}"),
            vendor_id: 0x8086,
            software,
            integrated,
            lists_output,
            drives_output,
        }
    }

    #[test]
    fn candidate_adapters_puts_the_driving_adapter_first() {
        let _why = br_testwhy::why!("0.4.6 C2 (0f95d68): DXGI duplication failed on hybrid GPUs without trying the display-driving adapter first (agents.md 3.2)");
        let out = fake_output(0, r"\\.\DISPLAY1", 10, 42);
        let cands = [
            cand(10, false, false, true, false),
            cand(20, false, true, true, false),
            cand(30, false, true, false, true),
        ];
        assert_eq!(vec![30, 20], super::candidate_adapters(&out, &cands, &[10]));
    }

    #[test]
    fn candidate_adapters_keeps_low_power_order_for_listing_adapters() {
        let _why = br_testwhy::why!("0.4.6 C2 (0f95d68): fallback adapter order must try low-power integrated adapters before discrete GPUs (agents.md 3.2)");
        let out = fake_output(0, r"\\.\DISPLAY1", 10, 42);
        let cands = [
            cand(20, false, true, true, false),
            cand(30, false, false, true, false),
        ];
        assert_eq!(vec![20, 30], super::candidate_adapters(&out, &cands, &[10]));
    }

    #[test]
    fn candidate_adapters_skips_software_and_tried() {
        let _why = br_testwhy::why!("0.4.6 C2 (0f95d68): adapter fallback must skip software renderers and already-tried adapters to avoid repeat failures (agents.md 3.2)");
        let out = fake_output(0, r"\\.\DISPLAY1", 10, 42);
        let cands = [
            cand(10, false, false, true, true),
            cand(20, true, false, true, true),
            cand(30, false, true, true, false),
        ];
        assert_eq!(vec![30], super::candidate_adapters(&out, &cands, &[10]));
    }

    #[test]
    fn candidate_adapters_matches_by_hmonitor_when_names_differ() {
        let _why = br_testwhy::why!("0.4.6 C2 (0f95d68): hybrid GPU adapters can report different GDI device names for the same display; matching must fall back to HMONITOR");
        let out = fake_output(0, r"\\.\DISPLAY1", 10, 999);
        assert!(super::output_matches_dxgi(&out, r"\\.\DISPLAY5", 999));
        assert!(!super::output_matches_dxgi(&out, r"\\.\DISPLAY5", 111));
        assert!(super::output_matches_dxgi(&out, r"\\.\DISPLAY1", 111));
    }

    #[test]
    fn candidate_adapters_empty_when_no_other_adapter_lists_or_drives() {
        let _why = br_testwhy::why!("0.4.6 C2 (0f95d68): adapters that neither list nor drive the output must not be probed as fallback candidates");
        let out = fake_output(0, r"\\.\DISPLAY1", 10, 42);
        let cands = [
            cand(10, false, false, true, false),
            cand(20, false, true, false, false),
        ];
        assert!(super::candidate_adapters(&out, &cands, &[10]).is_empty());
    }

    #[test]
    fn outputs_dedupe_keeps_first_device_name() {
        let _why = br_testwhy::why!("0.4.6 C2 (0f95d68): multi-adapter enumeration can list one display twice; dedupe must keep the first adapter and compact indices");
        let a = fake_output(0, r"\\.\DISPLAY1", 10, 1);
        let dup = fake_output(1, r"\\.\DISPLAY1", 20, 1);
        let b = fake_output(2, r"\\.\DISPLAY2", 20, 2);
        let deduped = super::dedupe_outputs(vec![a, dup, b]);
        assert_eq!(2, deduped.len());
        assert_eq!(0, deduped[0].index);
        assert_eq!(10, deduped[0].adapter_luid);
        assert_eq!(1, deduped[1].index);
        assert_eq!(r"\\.\DISPLAY2", deduped[1].device_name);
    }
}

