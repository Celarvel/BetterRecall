// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Hardware inventory probe (`HardwareProbe.cs`).

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;

use br_contracts::{GpuInfo, HardwareInfo, MonitorInfo, NpuInfo};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_PRESENT, SP_DEVINFO_DATA, SPDRP_DEVICEDESC, SPDRP_DRIVER, SPDRP_FRIENDLYNAME,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceRegistryPropertyW,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIDevice, IDXGIFactory1,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, GlobalMemoryStatusEx, MEMORYSTATUSEX, RelationProcessorCore,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows::core::{GUID, Interface};

use crate::host::shell::reg_get_string;

pub const VENDOR_INTEL: u32 = 0x8086;
pub const VENDOR_AMD: u32 = 0x1002;
pub const VENDOR_NVIDIA: u32 = 0x10DE;
const VENDOR_MICROSOFT: u32 = 0x1414;

#[derive(Debug, Clone)]
pub struct OutputDesc {
    pub index: i32,
    pub width: i32,
    pub height: i32,
    pub refresh_hz: i32,
    pub adapter_name: String,
}

pub struct HardwareProbe;

impl HardwareProbe {
    pub fn collect(outputs: &[OutputDesc]) -> HardwareInfo {
        let cpu = Self::probe_cpu();
        let cores = Self::probe_cores();
        let threads = std::thread::available_parallelism()
            .map(|n| n.get() as i32)
            .unwrap_or(1);
        let ram_mb = Self::probe_ram_mb();
        let has_battery = Self::probe_battery();
        let gpus = Self::probe_gpus();
        let npu = Self::probe_npu();
        let monitors = outputs
            .iter()
            .map(|o| MonitorInfo {
                index: o.index,
                width: o.width,
                height: o.height,
                refresh_hz: o.refresh_hz,
                adapter: o.adapter_name.clone(),
            })
            .collect();
        let os = probe_os();

        HardwareInfo {
            cpu,
            cores,
            threads,
            ram_mb,
            has_battery,
            gpus,
            npu,
            monitors,
            os,
        }
    }

    pub fn intel_igpu_pdh_token() -> Option<String> {
        // SAFETY: CreateDXGIFactory1 takes no borrowed pointers and returns an owned IDXGIFactory1 COM object.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        let mut idx = 0u32;
        // SAFETY: factory is a live IDXGIFactory1 and idx enumerates adapters until DXGI_ERROR_NOT_FOUND.
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
            idx += 1;
            // SAFETY: adapter is a live IDXGIAdapter1 returned by EnumAdapters1.
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                continue;
            }
            if desc.VendorId == VENDOR_INTEL {
                let high = desc.AdapterLuid.HighPart as u32;
                let low = desc.AdapterLuid.LowPart;
                return Some(format!("luid_0x{high:08X}_0x{low:08X}"));
            }
        }
        None
    }

    pub fn discrete_gpu_present() -> bool {
        // SAFETY: CreateDXGIFactory1 takes no borrowed pointers and returns an owned IDXGIFactory1 COM object.
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return false;
        };
        let mut idx = 0u32;
        // SAFETY: factory is a live IDXGIFactory1 and idx enumerates adapters until DXGI_ERROR_NOT_FOUND.
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
            idx += 1;
            // SAFETY: adapter is a live IDXGIAdapter1 returned by EnumAdapters1.
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            let software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            if br_contracts::is_discrete_adapter(
                &String::from_utf16_lossy(&desc.Description[..end]),
                desc.VendorId,
                desc.DedicatedVideoMemory as u64,
                software,
            ) {
                return true;
            }
        }
        false
    }

    pub fn probe_cpu() -> String {
        reg_get_string(
            HKEY_LOCAL_MACHINE,
            r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
            "ProcessorNameString",
        )
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
    }

    pub fn probe_cores() -> i32 {
        let fallback = std::thread::available_parallelism()
            .map(|n| n.get() as i32)
            .unwrap_or(1);
        let mut len = 0u32;
        // SAFETY: Passing None queries the required buffer size into the valid stack u32 len.
        let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
        if len == 0 {
            return fallback;
        }
        let mut buf = vec![0u8; len as usize];
        // SAFETY: buf has len writable heap bytes and len is a valid in/out byte length pointer.
        let ok = unsafe {
            GetLogicalProcessorInformationEx(
                RelationProcessorCore,
                Some(buf.as_mut_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()),
                &mut len,
            )
        };
        if ok.is_err() {
            return fallback;
        }
        let mut cores = 0i32;
        let mut offset = 0usize;
        while offset + 8 <= len as usize {
            let rel = u32::from_ne_bytes(buf[offset..offset + 4].try_into().unwrap());
            let size = u32::from_ne_bytes(buf[offset + 4..offset + 8].try_into().unwrap()) as usize;
            if size == 0 {
                break;
            }
            if rel == RelationProcessorCore.0 as u32 {
                cores += 1;
            }
            offset += size;
        }
        if cores > 0 { cores } else { fallback }
    }

    pub fn probe_ram_mb() -> i64 {
        let mut mem = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: mem is a valid writable MEMORYSTATUSEX with dwLength initialized to size_of::<MEMORYSTATUSEX>().
        if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() {
            (mem.ullTotalPhys / (1024 * 1024)) as i64
        } else {
            0
        }
    }

    pub fn probe_battery() -> bool {
        let mut st = SYSTEM_POWER_STATUS::default();
        // SAFETY: st is a valid writable stack SYSTEM_POWER_STATUS out-pointer.
        if unsafe { GetSystemPowerStatus(&mut st) }.is_ok() {
            st.BatteryFlag != 128 && st.BatteryFlag != 255
        } else {
            false
        }
    }

    pub fn battery_percent() -> Option<u8> {
        let mut st = SYSTEM_POWER_STATUS::default();
        // SAFETY: st is a valid writable stack SYSTEM_POWER_STATUS out-pointer.
        let ok = unsafe { GetSystemPowerStatus(&mut st) }.is_ok();
        (ok && st.BatteryLifePercent <= 100).then_some(st.BatteryLifePercent)
    }

    pub fn probe_gpus() -> Vec<GpuInfo> {
        // SAFETY: CreateDXGIFactory1 takes no borrowed pointers and returns an owned IDXGIFactory1 COM object.
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return Vec::new();
        };
        let mut list = Vec::new();
        let mut idx = 0u32;
        // SAFETY: factory is a live IDXGIFactory1 and idx enumerates adapters until DXGI_ERROR_NOT_FOUND.
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
            idx += 1;
            // SAFETY: adapter is a live IDXGIAdapter1 returned by EnumAdapters1.
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            let software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
            if software || desc.VendorId == VENDOR_MICROSOFT {
                continue;
            }
            let name_len = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = OsString::from_wide(&desc.Description[..name_len])
                .to_string_lossy()
                .trim()
                .to_string();
            let vendor = match desc.VendorId {
                VENDOR_INTEL => "Intel".to_string(),
                VENDOR_AMD => "AMD".to_string(),
                VENDOR_NVIDIA => "NVIDIA".to_string(),
                v => format!("0x{v:X}"),
            };
            let vram_mb = (desc.DedicatedVideoMemory / (1024 * 1024)) as i64;
            let integrated =
                crate::capture::gpu_devices::is_integrated_adapter(&name, desc.DedicatedVideoMemory as u64, false);
            let luid = ((desc.AdapterLuid.HighPart as i64) << 32)
                | (desc.AdapterLuid.LowPart as i64);
            // SAFETY: adapter is a live IDXGIAdapter1 and IDXGIDevice::IID is a valid static interface GUID.
            let driver = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }
                .map(|umd| {
                    let v = umd as u64;
                    format!(
                        "{}.{}.{}.{}",
                        (v >> 48) as u16,
                        (v >> 32) as u16,
                        (v >> 16) as u16,
                        v as u16
                    )
                })
                .unwrap_or_default();
            let adapter_info = crate::capture::AdapterInfo {
                luid,
                vendor_id: desc.VendorId,
                name: name.clone(),
                software,
                integrated,
                vram_mb,
                device_id: desc.DeviceId,
            };
            let codecs = crate::replay::EncoderFactory::codecs(&adapter_info);
            list.push(GpuInfo {
                name,
                vendor,
                integrated,
                vram_mb,
                luid: format!("0x{luid:016X}"),
                driver,
                codecs,
            });
        }
        list
    }

    pub fn probe_npu() -> Option<NpuInfo> {
        let guid = GUID::from_u128(0xf01a9d53_3ff6_48d2_9f97_c8a7004be10c);
        // SAFETY: guid is a valid device class GUID and the returned HDEVINFO is destroyed below on every path.
        let set = unsafe { SetupDiGetClassDevsW(Some(&guid), None, None, DIGCF_PRESENT) }.ok()?;
        let mut data = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: set is an open HDEVINFO and data has cbSize initialized to size_of::<SP_DEVINFO_DATA>().
        let found = unsafe { SetupDiEnumDeviceInfo(set, 0, &mut data) }.is_ok();
        if !found {
            // SAFETY: set was returned by SetupDiGetClassDevsW and is destroyed once on this early-exit path.
            unsafe {
                let _ = SetupDiDestroyDeviceInfoList(set);
            }
            return None;
        }
        let name = get_dev_prop(set, &data, SPDRP_FRIENDLYNAME)
            .or_else(|| get_dev_prop(set, &data, SPDRP_DEVICEDESC))
            .unwrap_or_default();
        let driver_key = get_dev_prop(set, &data, SPDRP_DRIVER);
        // SAFETY: set was returned by SetupDiGetClassDevsW and is destroyed once here after property reads finish.
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(set);
        }
        let driver_version = driver_key
            .and_then(|d| {
                reg_get_string(
                    HKEY_LOCAL_MACHINE,
                    &format!(r"SYSTEM\CurrentControlSet\Control\Class\{d}"),
                    "DriverVersion",
                )
            })
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        Some(NpuInfo {
            name,
            driver: driver_version,
        })
    }
}

fn get_dev_prop(
    set: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dev: &SP_DEVINFO_DATA,
    prop: windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_REGISTRY_PROPERTY,
) -> Option<String> {
    let mut buf = vec![0u8; 512];
    let mut req = 0u32;
    // SAFETY: set and dev are valid SetupAPI handles/info from probe_npu, and buf/req are valid writable outputs.
    let ok = unsafe {
        SetupDiGetDeviceRegistryPropertyW(set, dev, prop, None, Some(&mut buf), Some(&mut req))
    };
    if ok.is_err() && req > 512 {
        buf.resize(req as usize, 0);
        // SAFETY: buf was resized to req bytes and set, dev, and req remain valid for the retry call.
        unsafe {
            SetupDiGetDeviceRegistryPropertyW(set, dev, prop, None, Some(&mut buf), Some(&mut req))
        }
        .ok()?;
    } else if ok.is_err() {
        return None;
    }
    let words: Vec<u16> = buf
        .as_chunks::<2>().0.iter()
        .map(|c| u16::from_ne_bytes([c[0], c[1]]))
        .collect();
    let len = words.iter().position(|&c| c == 0).unwrap_or(words.len());
    Some(
        OsString::from_wide(&words[..len])
            .to_string_lossy()
            .trim()
            .to_string(),
    )
}

pub fn windows_name(product: &str, build: u32) -> String {
    match product.strip_prefix("Windows 10") {
        Some(rest) if build >= 22000 => format!("Windows 11{rest}"),
        _ => product.to_string(),
    }
}

fn probe_os() -> String {
    let name = reg_get_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "ProductName",
    )
    .unwrap_or_else(|| "Windows".to_string());
    let build = reg_get_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "CurrentBuildNumber",
    )
    .unwrap_or_default();
    let name = windows_name(&name, build.parse().unwrap_or(0));
    if build.is_empty() {
        name
    } else {
        format!("{name} (build {build})")
    }
}

#[cfg(test)]
mod tests {
    use super::windows_name;

    #[test]
    fn windows_11_is_named_from_the_build() {
        let _why = br_testwhy::why!("c82a638: Windows 11 reports ProductName as Windows 10 in registry; build >= 22000 must be named Windows 11 while leaving Win10 and Server intact");
        assert_eq!("Windows 11 Pro", windows_name("Windows 10 Pro", 26200));
        assert_eq!("Windows 10 Pro", windows_name("Windows 10 Pro", 19045));
        assert_eq!("Windows Server 2022", windows_name("Windows Server 2022", 20348));
    }
}
