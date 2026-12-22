// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

use crate::hosting::Log;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DxgiAdapter {
    pub index: i32,
    pub description: String,
    pub dedicated_video_memory: u64,
    pub flags: u32,
    pub vendor_id: u32,
    pub device_id: u32,
}

impl DxgiAdapter {
    pub const FLAG_SOFTWARE: u32 = 2;
    pub const VENDOR_INTEL: u32 = 0x8086;
    pub const VENDOR_MICROSOFT: u32 = 0x1414;

    pub fn is_software(&self) -> bool {
        (self.flags & Self::FLAG_SOFTWARE) != 0
    }

    pub fn is_basic_render(&self) -> bool {
        self.vendor_id == Self::VENDOR_MICROSOFT
            || self
                .description
                .to_ascii_lowercase()
                .contains("basic render")
    }

    pub fn is_integrated(&self) -> bool {
        br_contracts::is_integrated_gpu(&self.description, self.dedicated_video_memory)
    }

    pub fn is_discrete(&self) -> bool {
        !self.is_basic_render()
            && br_contracts::is_discrete_adapter(
                &self.description,
                self.vendor_id,
                self.dedicated_video_memory,
                self.is_software(),
            )
    }
}

pub struct DxgiAdapters;

impl DxgiAdapters {
    pub fn first_choices(adapters: &[DxgiAdapter]) -> Vec<&DxgiAdapter> {
        let discrete: Vec<&DxgiAdapter> = adapters.iter().filter(|a| a.is_discrete()).collect();
        if !discrete.is_empty() {
            return discrete;
        }
        adapters
            .iter()
            .filter(|a| !a.is_software() && !a.is_basic_render() && a.vendor_id != DxgiAdapter::VENDOR_INTEL)
            .collect()
    }

    pub fn pick(setting: Option<&str>, adapters: &[DxgiAdapter]) -> Option<DxgiAdapter> {
        let s = setting.map(str::trim).unwrap_or("");
        if s.is_empty() || s.eq_ignore_ascii_case("auto") {
            return Self::first_choices(adapters).first().map(|a| (*a).clone());
        }
        let needle = s.to_lowercase();
        adapters
            .iter()
            .find(|a| a.description.to_lowercase().contains(&needle))
            .cloned()
    }

    pub fn enumerate() -> Vec<DxgiAdapter> {
        let mut list = Vec::new();
        // SAFETY: CreateDXGIFactory1 is a Win32 DXGI entry point with no preconditions;
        //  the returned IDXGIFactory1 COM pointer is managed by the windows crate wrapper.
        let factory: IDXGIFactory1 = match unsafe { CreateDXGIFactory1() } {
            Ok(f) => f,
            Err(e) => {
                Log::info(&format!("DXGI unavailable: {e}"));
                return list;
            }
        };
        for i in 0..64u32 {
            // SAFETY: factory is a valid IDXGIFactory1 COM interface; EnumAdapters1 returns
            //  DXGI_ERROR_NOT_FOUND once i reaches the end of the adapter list.
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
                break;
            };
            // SAFETY: adapter is a valid IDXGIAdapter1 returned by EnumAdapters1; GetDesc1
            //  writes into a stack-allocated DXGI_ADAPTER_DESC1.
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end])
                .trim()
                .to_string();
            list.push(DxgiAdapter {
                index: i as i32,
                description: name,
                dedicated_video_memory: desc.DedicatedVideoMemory as u64,
                flags: desc.Flags,
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
            });
        }
        list
    }
}
