// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! How much memory and load the AI models may use on this PC.

use crate::model_pick::{HEADROOM_MIN_MB, HEADROOM_SHARE, WORKER_SHARE_LITE_MB};
use crate::performance::PerfMode;

pub const RAM_RESERVE_MB: f64 = 6144.0;
pub const RAM_SHARE: f64 = 0.25;
pub const RAM_FLOOR_MB: f64 = 600.0;
pub const RAM_CEIL_MB: f64 = 6144.0;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceClass {
    Cpu,
    IntegratedGpu,
    DiscreteGpu,
    Npu,
}

impl DeviceClass {
    pub const fn base_load_cap(self) -> f64 {
        match self {
            Self::Cpu => 0.5,
            Self::IntegratedGpu | Self::DiscreteGpu => 0.6,
            Self::Npu => 0.8,
        }
    }

    pub const fn uses_system_memory(self) -> bool {
        !matches!(self, Self::DiscreteGpu)
    }
}

pub fn mode_load_factor(mode: PerfMode) -> f64 {
    match mode {
        PerfMode::Throttled => 0.5,
        PerfMode::Low => 0.75,
        PerfMode::Normal => 1.0,
        PerfMode::High => 1.25,
        PerfMode::Highest => 1.5,
        PerfMode::FullSteam => 2.0,
    }
}

pub fn load_cap(class: DeviceClass, mode: PerfMode) -> f64 {
    (class.base_load_cap() * mode_load_factor(mode)).min(0.95)
}

pub fn physical_cores() -> Option<u32> {
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore,
        SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    let mut len = 0u32;
    // SAFETY: passing None queries the required buffer size into the valid stack u32 len.
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: buf has len writable heap bytes and len is a valid in/out byte length pointer.
    unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            Some(buf.as_mut_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()),
            &mut len,
        )
    }
    .ok()?;
    let mut cores = 0u32;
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
    (cores > 0).then_some(cores)
}

pub fn total_ram_mb() -> f64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut st = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: st is a valid stack MEMORYSTATUSEX with dwLength initialized to its exact size.
    if unsafe { GlobalMemoryStatusEx(&mut st) }.is_err() {
        return 0.0;
    }
    st.ullTotalPhys as f64 / (1024.0 * 1024.0)
}

pub fn ram_budget_mb(total_mb: f64) -> f64 {
    if total_mb <= 0.0 {
        return RAM_FLOOR_MB;
    }
    ((total_mb - RAM_RESERVE_MB) * RAM_SHARE).clamp(RAM_FLOOR_MB, RAM_CEIL_MB)
}

pub fn ram_budget_now_mb(total_mb: f64, available_mb: f64, worker_mb: f64) -> f64 {
    ram_budget_mb(total_mb).min(room_now_mb(total_mb, available_mb, worker_mb)).max(RAM_FLOOR_MB)
}

fn room_now_mb(total_mb: f64, available_mb: f64, worker_mb: f64) -> f64 {
    if available_mb <= 0.0 || total_mb <= 0.0 {
        return f64::INFINITY;
    }
    let headroom = HEADROOM_MIN_MB.max(total_mb * HEADROOM_SHARE);
    worker_mb.max(0.0) + available_mb - headroom
}

pub fn preset_memory_limit_mb(mode: PerfMode, lite: bool, total_mb: f64) -> f64 {
    plan_memory_limit_mb(mode, lite, 0, total_mb, 0.0, 0.0)
}

pub fn plan_memory_limit_mb(
    mode: PerfMode,
    lite: bool,
    own_mb: i32,
    total_mb: f64,
    available_mb: f64,
    worker_mb: f64,
) -> f64 {
    if own_mb > 0 {
        return f64::from(own_mb).min(room_now_mb(total_mb, available_mb, worker_mb)).max(RAM_FLOOR_MB);
    }
    let of_preset = match mode {
        PerfMode::Throttled | PerfMode::Low => 3072.0,
        PerfMode::Normal => 4096.0,
        PerfMode::High => 5120.0,
        PerfMode::Highest | PerfMode::FullSteam => 6144.0,
    };
    let ceiling = if lite { WORKER_SHARE_LITE_MB.min(of_preset) } else { of_preset };
    ram_budget_now_mb(total_mb, available_mb, worker_mb).min(ceiling)
}
