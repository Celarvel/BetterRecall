// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! NPU detection for stage 1: present devices in the Compute Accelerator setup class
//! (`{F01A9D53-3FF6-48D2-9F97-C8A7004BE10C}`); Intel (`VEN_8086`) and AMD XDNA (Experimental).

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_PRESENT, SETUP_DI_REGISTRY_PROPERTY, SP_DEVINFO_DATA, SPDRP_DEVICEDESC,
    SPDRP_FRIENDLYNAME, SPDRP_HARDWAREID, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW,
};
use windows::Win32::Foundation::HWND;
use windows::core::{GUID, PCWSTR};

const COMPUTE_ACCELERATOR_CLASS: GUID = GUID::from_u128(0xf01a9d53_3ff6_48d2_9f97_c8a7004be10c);

const AMD_XDNA_DEVICES: [&str; 2] = ["DEV_1502", "DEV_17F0"];

pub const EXPERIMENTAL: &str = " (Experimental)";

pub fn is_used_npu(hardware_ids: &str) -> bool {
    hardware_ids.to_ascii_uppercase().contains("VEN_8086")
}

pub fn is_amd_xdna(hardware_ids: &str) -> bool {
    let ids = hardware_ids.to_ascii_uppercase();
    ids.contains("VEN_1022") && AMD_XDNA_DEVICES.iter().any(|d| ids.contains(d))
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Npus {
    pub intel: Option<String>,
    pub amd: Option<String>,
}

pub fn probe_npus() -> Npus {
    // SAFETY: COMPUTE_ACCELERATOR_CLASS is a valid static GUID and optional parameters are null.
    let set = unsafe {
        SetupDiGetClassDevsW(
            Some(&COMPUTE_ACCELERATOR_CLASS),
            PCWSTR::null(),
            None::<HWND>,
            DIGCF_PRESENT,
        )
    }
    .ok();
    let Some(set) = set else {
        return Npus::default();
    };
    let mut found = Npus::default();
    for i in 0..32u32 {
        let mut data = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: set is a valid HDEVINFO from SetupDiGetClassDevsW and data.cbSize matches sizeof(SP_DEVINFO_DATA).
        if unsafe { SetupDiEnumDeviceInfo(set, i, &mut data) }.is_err() {
            break;
        }
        let ids = property(set, &data, SPDRP_HARDWAREID).unwrap_or_default();
        let name = |fallback: &str| {
            property(set, &data, SPDRP_FRIENDLYNAME)
                .or_else(|| property(set, &data, SPDRP_DEVICEDESC))
                .unwrap_or_else(|| fallback.to_string())
        };
        if found.intel.is_none() && is_used_npu(&ids) {
            found.intel = Some(name("Intel NPU"));
        } else if found.amd.is_none() && is_amd_xdna(&ids) {
            found.amd = Some(format!("{}{EXPERIMENTAL}", name("AMD NPU")));
        }
    }
    // SAFETY: set is owned by probe_npus and destroyed once after enumeration finishes.
    let _ = unsafe { SetupDiDestroyDeviceInfoList(set) };
    found
}

fn property(
    set: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    data: &SP_DEVINFO_DATA,
    prop: SETUP_DI_REGISTRY_PROPERTY,
) -> Option<String> {
    let mut buf = vec![0u8; 2048];
    let mut needed = 0u32;
    // SAFETY: set and data are valid from SetupDiEnumDeviceInfo, buf is writable, and needed is a valid out-pointer.
    unsafe {
        SetupDiGetDeviceRegistryPropertyW(set, data, prop, None, Some(&mut buf), Some(&mut needed))
    }
    .ok()?;
    let len = (needed as usize).min(buf.len()) / 2;
    let wide: Vec<u16> = buf[..len * 2]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let s: String = String::from_utf16_lossy(&wide)
        .split('\0')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!s.trim().is_empty()).then(|| s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_intel_npus_count() {
        let _why = br_testwhy::why!("42fa172: stage 1 AI accelerator NPU check accepts Intel VEN_8086 only and rejects AMD/Qualcomm NPUs (agents.md 3.9)");
        assert!(is_used_npu(
            r"PCI\VEN_8086&DEV_7D1D&SUBSYS_00000000&REV_04 PCI\VEN_8086&DEV_7D1D"
        ));
        assert!(is_used_npu(r"pci\ven_8086&dev_643e"));
        assert!(!is_used_npu(r"PCI\VEN_1022&DEV_1502"));
        assert!(!is_used_npu(r"ACPI\VEN_QCOM&DEV_0D0A"));
        assert!(!is_used_npu(""));
    }

    #[test]
    fn amd_xdna_npus_are_recognised() {
        let _why = br_testwhy::why!("10e0e04: AMD XDNA NPUs (VEN_1022 DEV_1502/DEV_17F0) are detected as Experimental without matching other AMD PCI devices (agents.md 3.9)");
        assert!(is_amd_xdna(r"PCI\VEN_1022&DEV_1502&SUBSYS_00000000&REV_00"));
        assert!(is_amd_xdna(r"pci\ven_1022&dev_17f0&rev_10"));
        assert!(!is_amd_xdna(r"PCI\VEN_1022&DEV_1481"));
        assert!(!is_amd_xdna(r"PCI\VEN_8086&DEV_7D1D"));
        assert!(!is_amd_xdna(""));
    }
}
