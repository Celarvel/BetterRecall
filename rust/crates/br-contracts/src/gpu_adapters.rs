// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The one rule for integrated and discrete graphics adapters, and the list of graphics cards with an id
//! that stays the same after a restart; shared by Setup, agent and worker.

use std::collections::HashMap;

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_DevNode_PropertyW, CM_Get_Device_Interface_List_SizeW,
    CM_Get_Device_Interface_ListW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
};
use windows::Win32::Devices::Properties::{DEVPROP_TYPE_STRING, DEVPROP_TYPE_UINT64, DEVPROPTYPE};
use windows::Win32::Foundation::DEVPROPKEY;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
use windows::core::{GUID, PCWSTR};

use crate::placement::DeviceId;

pub const INTEGRATED_MAX_VRAM_MB: u64 = 1024;
const VENDOR_MICROSOFT: u32 = 0x1414;
const DISPLAY_ADAPTER_INTERFACE: GUID = GUID::from_u128(0x5b45201d_f2f2_4f3b_85bb_30ff1f953599);
const GPU_LUID: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x60b193cb_5276_4d0f_96fc_f173abad3ec6),
    pid: 2,
};
const DRIVER_VERSION: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xa8b865dd_2e3d_4094_ad97_e593a70c75d6),
    pid: 3,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsCard {
    pub id: DeviceId,
    pub luid: u64,
    pub dxgi_index: i32,
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub integrated: bool,
    pub memory_mb: u32,
    pub driver: String,
}

pub fn is_integrated_gpu(name: &str, dedicated_bytes: u64) -> bool {
    dedicated_bytes / 1_048_576 <= INTEGRATED_MAX_VRAM_MB || is_integrated_name(name)
}

pub fn is_discrete_adapter(name: &str, vendor_id: u32, dedicated_bytes: u64, software: bool) -> bool {
    !software && vendor_id != VENDOR_MICROSOFT && !is_integrated_gpu(name, dedicated_bytes)
}

pub fn words(name: &str) -> Vec<String> {
    let lower = name
        .to_lowercase()
        .replace("(r)", " ")
        .replace("(tm)", " ")
        .replace(['®', '™'], " ");
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn contains_run(hay: &[String], key: &[&str]) -> bool {
    !key.is_empty()
        && hay
            .windows(key.len())
            .any(|w| w.iter().zip(key).all(|(a, b)| a == b))
}

pub fn is_integrated_name(name: &str) -> bool {
    let w = words(name);
    let has = |s: &str| w.iter().any(|x| x == s);
    let after = |s: &str| w.iter().position(|x| x == s).and_then(|i| w.get(i + 1));
    if has("adreno") || has("uhd") {
        return true;
    }
    if has("iris") {
        return !contains_run(&w, &["xe", "max"]);
    }
    if has("intel") && contains_run(&w, &["hd", "graphics"]) {
        return true;
    }
    if has("arc") {
        let next = after("arc").map(String::as_str).unwrap_or("");
        return next == "graphics" || next.starts_with(|c: char| c.is_ascii_digit());
    }
    if has("radeon") && contains_run(&w, &["rx", "vega"]) {
        return after("vega").is_some_and(|n| ["3", "6", "8", "10", "11"].contains(&n.as_str()));
    }
    if has("radeon") && !has("rx") && !has("pro") && !has("vii") {
        let next = after("radeon").map(String::as_str).unwrap_or("");
        let apu_model = next.len() >= 4
            && next.starts_with(|c: char| c.is_ascii_digit())
            && next.ends_with(['m', 's']);
        return next == "graphics" || next == "vega" || apu_model;
    }
    false
}

pub fn graphics_cards() -> Vec<GraphicsCard> {
    let instances = instance_ids_by_luid();
    let mut cards = Vec::new();
    let mut unnamed: HashMap<(u32, u32), usize> = HashMap::new();
    // SAFETY: CreateDXGIFactory1 has no preconditions; the returned COM pointer is owned by the wrapper.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return cards;
    };
    for i in 0..64u32 {
        // SAFETY: factory is a live IDXGIFactory1; EnumAdapters1 fails once i is past the last adapter.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
            break;
        };
        // SAFETY: adapter is a live IDXGIAdapter1 returned by the call above.
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || desc.VendorId == VENDOR_MICROSOFT {
            continue;
        }
        let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]).trim().to_string();
        let integrated = is_integrated_gpu(&name, desc.DedicatedVideoMemory as u64);
        let luid = crate::usage::luid_to_u64(desc.AdapterLuid);
        let known = instances.get(&luid);
        let driver = known.and_then(|id| driver_version(id)).unwrap_or_default();
        let instance = known.cloned().unwrap_or_else(|| {
            let n = unnamed.entry((desc.VendorId, desc.DeviceId)).or_default();
            *n += 1;
            format!("VEN_{:04X}&DEV_{:04X}#{n}", desc.VendorId, desc.DeviceId)
        });
        cards.push(GraphicsCard {
            id: DeviceId::card(integrated, &instance),
            luid,
            dxgi_index: i as i32,
            name,
            vendor_id: desc.VendorId,
            device_id: desc.DeviceId,
            integrated,
            memory_mb: (desc.DedicatedVideoMemory >> 20) as u32,
            driver,
        });
    }
    cards
}

pub fn instance_of_interface(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    let (instance, _) = rest.rsplit_once('#')?;
    Some(instance.replace('#', "\\"))
}

fn instance_ids_by_luid() -> HashMap<u64, String> {
    display_interfaces()
        .iter()
        .filter_map(|p| instance_of_interface(p))
        .filter_map(|id| Some((luid_of_instance(&id)?, id)))
        .collect()
}

fn display_interfaces() -> Vec<String> {
    for _ in 0..3 {
        let mut len = 0u32;
        // SAFETY: len is a valid out-parameter and the interface class GUID is a static constant.
        let sized = unsafe {
            CM_Get_Device_Interface_List_SizeW(
                &mut len,
                &DISPLAY_ADAPTER_INTERFACE,
                PCWSTR::null(),
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if sized != CR_SUCCESS || len == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        // SAFETY: buf is a writable UTF-16 buffer whose length is passed with it.
        let read = unsafe {
            CM_Get_Device_Interface_ListW(
                &DISPLAY_ADAPTER_INTERFACE,
                PCWSTR::null(),
                &mut buf,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if read == CR_SUCCESS {
            return buf
                .split(|&c| c == 0)
                .filter(|s| !s.is_empty())
                .map(String::from_utf16_lossy)
                .collect();
        }
    }
    Vec::new()
}

fn devnode(instance: &str) -> Option<u32> {
    let wide: Vec<u16> = instance.encode_utf16().chain(Some(0)).collect();
    let mut node = 0u32;
    // SAFETY: wide is NUL-terminated and outlives the call; node is a valid out-parameter.
    let found = unsafe { CM_Locate_DevNodeW(&mut node, PCWSTR(wide.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) };
    (found == CR_SUCCESS).then_some(node)
}

fn driver_version(instance: &str) -> Option<String> {
    let node = devnode(instance)?;
    let mut ty = DEVPROPTYPE::default();
    let mut value = [0u8; 128];
    let mut size = value.len() as u32;
    // SAFETY: value is a writable buffer, its size in bytes is passed in size, and node comes from CM_Locate_DevNodeW.
    let read = unsafe {
        CM_Get_DevNode_PropertyW(node, &DRIVER_VERSION, &mut ty, Some(value.as_mut_ptr()), &mut size, 0)
    };
    if read != CR_SUCCESS || ty != DEVPROP_TYPE_STRING {
        return None;
    }
    let wide: Vec<u16> = value[..(size as usize).min(value.len())]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&c| c != 0)
        .collect();
    Some(String::from_utf16_lossy(&wide))
}

fn luid_of_instance(instance: &str) -> Option<u64> {
    let node = devnode(instance)?;
    let mut ty = DEVPROPTYPE::default();
    let mut value = [0u8; 8];
    let mut size = value.len() as u32;
    // SAFETY: value is a writable 8-byte buffer, its size is passed in size, and node comes from CM_Locate_DevNodeW.
    let read = unsafe {
        CM_Get_DevNode_PropertyW(node, &GPU_LUID, &mut ty, Some(value.as_mut_ptr()), &mut size, 0)
    };
    (read == CR_SUCCESS && ty == DEVPROP_TYPE_UINT64 && size == 8).then(|| u64::from_le_bytes(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn one_rule_uses_memory_and_name() {
        let _why = br_testwhy::why!("J1 four versions of the integrated graphics rule disagreed on AMD and large Intel integrated graphics; one shared rule by memory and name");
        for (name, vendor, bytes) in [
            ("AMD Radeon 780M Graphics", 0x1002, 4 * GB),
            ("AMD Radeon(TM) Graphics", 0x1002, GB / 2),
            ("Intel(R) Arc(TM) 140V GPU (16GB)", 0x8086, 2 * GB),
            ("Some new integrated GPU", 0x1002, GB),
            ("AMD Radeon(TM) RX Vega 10 Graphics", 0x1002, 2 * GB),
            ("AMD Radeon(TM) RX Vega 11 Graphics", 0x1002, 2 * GB),
            ("Intel(R) Iris(R) Xe Graphics", 0x8086, 2 * GB),
        ] {
            assert!(is_integrated_gpu(name, bytes), "{name}");
            assert!(!is_discrete_adapter(name, vendor, bytes, false), "{name}");
        }
        assert!(is_discrete_adapter("AMD Radeon RX 6600", 0x1002, 8 * GB, false));
        assert!(is_discrete_adapter("Intel(R) Arc(TM) A770 Graphics", 0x8086, 16 * GB, false));
        assert!(is_discrete_adapter("Radeon RX Vega 56", 0x1002, 8 * GB, false));
        assert!(is_discrete_adapter("Radeon RX Vega 64", 0x1002, 8 * GB, false));
        assert!(is_discrete_adapter("Radeon RX Vega M GH Graphics", 0x1002, 4 * GB, false));
        assert!(is_discrete_adapter("Intel(R) Iris(R) Xe MAX Graphics", 0x8086, 4 * GB, false));
    }
}
