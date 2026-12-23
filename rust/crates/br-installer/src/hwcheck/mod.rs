// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Installer hardware check, stage 1 (0.4.1 plan): CPU cores, installed RAM, and the AI accelerator
//! against the limits below.

mod gpu_table;
mod npu;
pub mod speed;

use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, GetPhysicallyInstalledSystemMemory, GlobalMemoryStatusEx,
    MEMORYSTATUSEX, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};

pub use gpu_table::{theoretical_tflops, theoretical_tflops_with_vram};
pub use speed::SpeedCheck;

pub const MIN_CORES: u32 = 6;
pub const MIN_RAM_GB: u64 = 12;
pub const WORKLOAD_TFLOPS: f64 = 0.16;
pub const RUNTIME_EFFICIENCY: f64 = 0.25;
pub const GPU_SHARE: f64 = 0.2;
pub const WEAK_GPU_TFLOPS: f64 = WORKLOAD_TFLOPS / (RUNTIME_EFFICIENCY * GPU_SHARE);

const VENDOR_MICROSOFT: u32 = 0x1414;
const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;
const INTEGRATED_MAX_VRAM: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct GpuInfo {
    pub name: String,
    pub vendor_id: u32,
    pub dedicated_vram: u64,
}

impl GpuInfo {
    pub fn is_integrated(&self) -> bool {
        self.dedicated_vram < INTEGRATED_MAX_VRAM || gpu_table::is_integrated_name(&self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct HwInfo {
    pub cores: u32,
    pub ram_mb: u64,
    pub gpus: Vec<GpuInfo>,
    pub npu: Option<String>,
    pub amd_npu: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HwIssue {
    NoAccelerator,
    WeakGpu {
        name: String,
        tflops: f64,
    },
    FewCores(u32),
    LowRam(u64),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct HwVerdict {
    pub issues: Vec<HwIssue>,
    pub best_gpu: Option<(String, Option<f64>)>,
}

impl HwVerdict {
    pub fn is_weak(&self) -> bool {
        !self.issues.is_empty()
    }

    pub fn log_line(&self, hw: &HwInfo) -> String {
        let gpu = match &self.best_gpu {
            Some((n, Some(t))) => format!("{n} ({t:.1} TFLOPS)"),
            Some((n, None)) => format!("{n} (not in table)"),
            None => "none".to_string(),
        };
        format!(
            "hwcheck: cores={} ramMb={} npu={} amdNpu={} dGPU={gpu} weak={} issues={:?}",
            hw.cores,
            hw.ram_mb,
            hw.npu.as_deref().unwrap_or("none"),
            hw.amd_npu.as_deref().unwrap_or("none"),
            self.is_weak(),
            self.issues
        )
    }
}

pub fn ram_gb(mb: u64) -> u64 {
    (mb as f64 / 1024.0).round() as u64
}

pub fn evaluate(hw: &HwInfo) -> HwVerdict {
    let mut issues = Vec::new();
    let discrete: Vec<(&GpuInfo, Option<f64>)> = hw
        .gpus
        .iter()
        .filter(|g| !g.is_integrated())
        .map(|g| (g, theoretical_tflops_with_vram(&g.name, g.dedicated_vram)))
        .collect();
    let best = discrete.iter().max_by(|a, b| {
        let ka = a.1.unwrap_or(f64::INFINITY);
        let kb = b.1.unwrap_or(f64::INFINITY);
        ka.total_cmp(&kb)
    });
    if hw.npu.is_none() {
        match best {
            None => issues.push(HwIssue::NoAccelerator),
            Some((g, Some(t))) if *t < WEAK_GPU_TFLOPS => issues.push(HwIssue::WeakGpu {
                name: g.name.clone(),
                tflops: *t,
            }),
            _ => {}
        }
    }
    if hw.cores > 0 && hw.cores < MIN_CORES {
        issues.push(HwIssue::FewCores(hw.cores));
    }
    if hw.ram_mb > 0 && ram_gb(hw.ram_mb) < MIN_RAM_GB {
        issues.push(HwIssue::LowRam(hw.ram_mb));
    }
    HwVerdict {
        issues,
        best_gpu: best.map(|(g, t)| (g.name.clone(), *t)),
    }
}

#[allow(unused_unsafe)]
pub fn intel_cpu() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: x86_64 CPUs always support CPUID leaf 0 to query the vendor string.
        let r = unsafe { std::arch::x86_64::__cpuid(0) };
        let mut v = [0u8; 12];
        v[0..4].copy_from_slice(&r.ebx.to_le_bytes());
        v[4..8].copy_from_slice(&r.edx.to_le_bytes());
        v[8..12].copy_from_slice(&r.ecx.to_le_bytes());
        &v == b"GenuineIntel"
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub const INTEL_VENDOR_ID: u32 = 0x8086;

pub fn hardware_profile(hw: &HwInfo, intel_cpu: bool) -> br_fetch::HardwareProfile {
    br_fetch::HardwareProfile {
        intel_cpu,
        intel_gpu: hw.gpus.iter().any(|g| g.vendor_id == INTEL_VENDOR_ID),
        intel_npu: hw.npu.is_some(),
        other_gpu: hw.gpus.iter().any(|g| g.vendor_id != INTEL_VENDOR_ID),
    }
}

pub fn probe() -> HwInfo {
    let npus = npu::probe_npus();
    HwInfo {
        cores: probe_cores(),
        ram_mb: probe_ram_mb(),
        gpus: probe_gpus(),
        npu: npus.intel,
        amd_npu: npus.amd,
    }
}

fn probe_cores() -> u32 {
    let mut len = 0u32;
    // SAFETY: passing None buffer queries the required byte length into len.
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
    if len == 0 {
        return 0;
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: buf holds len writable bytes and len is a valid in/out length pointer.
    let ok = unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            Some(
                buf.as_mut_ptr()
                    .cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>(),
            ),
            &mut len,
        )
    };
    if ok.is_err() {
        return 0;
    }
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
    cores
}

fn probe_ram_mb() -> u64 {
    let mut kb = 0u64;
    // SAFETY: kb is a valid stack out-pointer for GetPhysicallyInstalledSystemMemory.
    if unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) }.is_ok() && kb > 0 {
        return kb / 1024;
    }
    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: mem.dwLength matches sizeof(MEMORYSTATUSEX) and mem is a valid stack out-pointer.
    if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() {
        mem.ullTotalPhys / (1024 * 1024)
    } else {
        0
    }
}

fn probe_gpus() -> Vec<GpuInfo> {
    let mut list = Vec::new();
    // SAFETY: CreateDXGIFactory1 takes no pointers and returns an owned IDXGIFactory1 COM interface.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return list;
    };
    for i in 0..64u32 {
        // SAFETY: factory is a valid IDXGIFactory1 COM interface and i is an adapter index.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
            break;
        };
        // SAFETY: adapter is a valid IDXGIAdapter1 COM interface returned by EnumAdapters1.
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE != 0 || desc.VendorId == VENDOR_MICROSOFT {
            continue;
        }
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end])
            .trim()
            .to_string();
        if list.iter().any(|g: &GpuInfo| g.name == name) {
            continue;
        }
        list.push(GpuInfo {
            name,
            vendor_id: desc.VendorId,
            dedicated_vram: desc.DedicatedVideoMemory as u64,
        });
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1024 * 1024 * 1024;

    fn gpu(name: &str, vram_gb: u64) -> GpuInfo {
        GpuInfo {
            name: name.to_string(),
            vendor_id: 0x10DE,
            dedicated_vram: vram_gb * GB,
        }
    }

    fn hw(cores: u32, ram_gb: u64, gpus: Vec<GpuInfo>) -> HwInfo {
        HwInfo {
            cores,
            ram_mb: ram_gb * 1024,
            gpus,
            npu: None,
            amd_npu: None,
        }
    }

    #[test]
    fn limit_is_about_3_2_tflops() {
        let _why = br_testwhy::why!("documented: stage 1 weak discrete GPU threshold WEAK_GPU_TFLOPS is 3.2 FP32 TFLOPS (agents.md 3.9)");
        assert!((WEAK_GPU_TFLOPS - 3.2).abs() < 1e-9);
    }

    #[test]
    fn test_matrix_low_end_pc_is_weak_on_every_count() {
        let _why = br_testwhy::why!("documented: stage 1 flags <6 physical cores, <12 GB RAM, and missing AI accelerator when only an iGPU is present (agents.md 3.9)");
        let mut igpu = gpu("Intel(R) HD Graphics 630", 0);
        igpu.dedicated_vram = 128 * 1024 * 1024;
        let v = evaluate(&hw(4, 8, vec![igpu]));
        assert_eq!(
            v.issues,
            vec![
                HwIssue::NoAccelerator,
                HwIssue::FewCores(4),
                HwIssue::LowRam(8 * 1024)
            ]
        );
        assert_eq!(v.best_gpu, None);
    }

    #[test]
    fn memory_is_compared_as_it_is_shown() {
        let _why = br_testwhy::why!("sandbox F2: a PC with 12282 MB got the warning '12 GB of memory. 12 GB or more are recommended.'; the rounded value is compared");
        let mut h = hw(16, 32, vec![gpu("NVIDIA GeForce RTX 4070", 12)]);
        h.ram_mb = 12282;
        assert!(!evaluate(&h).is_weak(), "{:?}", evaluate(&h).issues);
        h.ram_mb = 11 * 1024;
        assert_eq!(evaluate(&h).issues, vec![HwIssue::LowRam(11 * 1024)]);
    }

    #[test]
    fn intel_npu_counts_as_the_accelerator() {
        let _why = br_testwhy::why!("42fa172: Core Ultra laptops with iGPU got a weak-PC warning; Intel NPU satisfies the AI accelerator requirement so GPU is not flagged");
        let mut h = hw(16, 32, vec![gpu("Intel(R) Arc(TM) Graphics", 0)]);
        h.npu = Some("Intel(R) AI Boost".into());
        let v = evaluate(&h);
        assert!(!v.is_weak(), "{:?}", v.issues);
        h.gpus.push(gpu("NVIDIA GeForce GTX 1650", 4));
        assert!(!evaluate(&h).is_weak());
        h.ram_mb = 8 * 1024;
        assert_eq!(evaluate(&h).issues, vec![HwIssue::LowRam(8 * 1024)]);
    }

    #[test]
    fn weak_discrete_gpu_is_flagged() {
        let _why = br_testwhy::why!("documented: stage 1 flags a discrete GPU below 3.2 FP32 TFLOPS as WeakGpu (agents.md 3.9)");
        let v = evaluate(&hw(6, 16, vec![gpu("NVIDIA GeForce GTX 1650", 4)]));
        assert_eq!(
            v.issues,
            vec![HwIssue::WeakGpu {
                name: "NVIDIA GeForce GTX 1650".into(),
                tflops: 2.98
            }]
        );
    }

    #[test]
    fn best_discrete_gpu_wins_and_igpu_is_ignored() {
        let _why = br_testwhy::why!("documented: stage 1 evaluates the strongest discrete GPU and ignores integrated graphics (agents.md 3.9)");
        let v = evaluate(&hw(
            8,
            16,
            vec![
                gpu("AMD Radeon(TM) Graphics", 2),
                gpu("NVIDIA GeForce GTX 1050 Ti", 4),
                gpu("NVIDIA GeForce RTX 4060 Laptop GPU", 8),
            ],
        ));
        assert!(!v.is_weak(), "{:?}", v.issues);
        assert_eq!(v.best_gpu.unwrap().0, "NVIDIA GeForce RTX 4060 Laptop GPU");
    }

    #[test]
    fn unknown_discrete_gpu_is_left_to_stage_two() {
        let _why = br_testwhy::why!("documented: unlisted discrete GPUs are not flagged weak in stage 1 (agents.md 3.9)");
        let v = evaluate(&hw(8, 16, vec![gpu("Contoso Compute 9000", 12)]));
        assert!(!v.is_weak());
        assert_eq!(v.best_gpu, Some(("Contoso Compute 9000".into(), None)));
    }

    #[test]
    fn integrated_by_name_even_with_large_carve_out() {
        let _why = br_testwhy::why!("documented: known iGPU names stay classified as integrated even with >=1 GB carve-out VRAM (agents.md 3.9)");
        assert!(gpu("AMD Radeon 780M Graphics", 4).is_integrated());
        assert!(gpu("Intel(R) Arc(TM) 140V GPU (16GB)", 2).is_integrated());
        assert!(gpu("Intel(R) Arc(TM) Graphics", 2).is_integrated());
        assert!(!gpu("Intel(R) Arc(TM) A770 Graphics", 16).is_integrated());
        assert!(!gpu("NVIDIA GeForce RTX 3050", 8).is_integrated());
    }

    #[test]
    fn exactly_at_the_limits_passes() {
        let _why = br_testwhy::why!("documented: stage 1 minimum thresholds are inclusive at 6 physical cores and 12 GB RAM (agents.md 3.9)");
        let v = evaluate(&hw(6, 12, vec![gpu("NVIDIA GeForce RTX 3060", 12)]));
        assert!(!v.is_weak(), "{:?}", v.issues);
    }

    #[test]
    fn unknown_cores_and_ram_are_not_issues() {
        let _why = br_testwhy::why!("documented: failed core or RAM probe returning 0 does not false-warn as weak hardware (agents.md 3.9)");
        let v = evaluate(&hw(0, 0, vec![gpu("NVIDIA GeForce RTX 3060", 12)]));
        assert!(!v.is_weak());
    }

    #[test]
    fn amd_npu_is_not_the_accelerator_and_not_intel() {
        let _why = br_testwhy::why!("10e0e04: AMD XDNA NPU is logged as Experimental but weak-PC rules and HardwareProfile.intel_npu remain Intel-only (agents.md 3.9)");
        let mut h = hw(8, 16, vec![]);
        h.amd_npu = Some("NPU Compute Accelerator Device (Experimental)".into());
        assert_eq!(evaluate(&h).issues, vec![HwIssue::NoAccelerator]);
        assert!(!hardware_profile(&h, false).intel_npu);
        assert!(evaluate(&h).log_line(&h).contains("amdNpu=NPU Compute Accelerator Device (Experimental)"));
    }

    #[test]
    fn hardware_profile_reads_vendors_and_the_npu() {
        let _why = br_testwhy::why!("aa6adb8: hardware_profile maps GPU vendors and Intel NPU to br_fetch::HardwareProfile for per-PC backend selection (agents.md 3.9)");
        let mut intel_igpu = gpu("Intel(R) Arc(TM) Graphics", 0);
        intel_igpu.vendor_id = INTEL_VENDOR_ID;
        let mut h = hw(8, 16, vec![intel_igpu, gpu("NVIDIA GeForce RTX 3050", 6)]);
        h.npu = Some("Intel(R) AI Boost".to_string());
        let p = hardware_profile(&h, true);
        assert!(p.intel_cpu && p.intel_gpu && p.intel_npu && p.other_gpu);
        let p = hardware_profile(&hw(8, 16, vec![]), false);
        assert_eq!(p, br_fetch::HardwareProfile::default());
    }
}
