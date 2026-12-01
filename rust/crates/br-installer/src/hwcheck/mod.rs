// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Installer hardware check, stage 1 (0.4.1 plan): CPU cores, installed RAM, and the AI accelerator
//! against the limits below. The accelerator is an Intel NPU (Core Ultra; the worker runs the
//! models on it through OpenVINO, so it needs no GPU) or else the best discrete GPU, judged by its
//! theoretical FP32 TFLOPS. Other NPUs are not used by the worker yet and do not count. Stage 2 (a
//! measured run of the app's own models after they are downloaded) decides for GPUs this stage
//! does not know, and measures the NPU.
//!
//! The README's minimum (4 cores, 8 GB) is what the app runs on at all; the limits here are where
//! Setup starts warning that the experience is not guaranteed.
//!
//! # Where the GPU limit comes from
//!
//! The default Full workload: one monitor, `capture.intervalMs` 2000, `inference.imageTokens` 140,
//! transcription on.
//! - Image embedding (EmbeddingGemma-2 vision, about 168 M parameters, 1260 patches at 140 tokens):
//!   `2 * 168e6 * 1260` for the dense layers plus about 0.09 TFLOP of attention, about 0.51 TFLOP per
//!   keyframe. The fusion pass through the text tower adds about 0.04 TFLOP. The export report's CPU
//!   timings for 70, 140 and 280 tokens scale the same way (265, 565, 1223 ms).
//! - Keyframes: `monitors * 0.3 / (intervalMs / 1000)` = 0.15 per second (`Recommender`), so about
//!   0.08 TFLOPS sustained.
//! - Whisper large-v3-turbo on continuous speech: about 2.3 TFLOP per 30 s window, 0.077 TFLOPS.
//!
//! That is about 0.16 TFLOPS of real work. ML runtimes (DirectML, OpenVINO) reach about
//! [`RUNTIME_EFFICIENCY`] of a GPU's FP32 peak on these transformer graphs, and the AI should use no
//! more than [`GPU_SHARE`] of the GPU so the PC stays responsive: `0.16 / (0.25 * 0.2)` = 3.2 TFLOPS.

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

/// Fewest physical CPU cores that count as enough.
pub const MIN_CORES: u32 = 6;
/// Least installed RAM that counts as enough (12 GB).
pub const MIN_RAM_MB: u64 = 12 * 1024;
/// Sustained work of the default Full workload, in effective TFLOPS (see the module docs).
pub const WORKLOAD_TFLOPS: f64 = 0.16;
/// Share of a GPU's FP32 peak that ML runtimes reach on the app's models.
pub const RUNTIME_EFFICIENCY: f64 = 0.25;
/// Most of the GPU the AI may use.
pub const GPU_SHARE: f64 = 0.2;
/// Theoretical FP32 TFLOPS below which a discrete GPU is weak: `WORKLOAD / (EFFICIENCY * SHARE)`.
pub const WEAK_GPU_TFLOPS: f64 = WORKLOAD_TFLOPS / (RUNTIME_EFFICIENCY * GPU_SHARE);

const VENDOR_MICROSOFT: u32 = 0x1414;
const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;
/// Integrated GPUs report a small carve-out as dedicated memory; discrete cards have GBs.
const INTEGRATED_MAX_VRAM: u64 = 1024 * 1024 * 1024;

/// One hardware GPU (software and Basic Render adapters are left out).
#[derive(Debug, Clone, PartialEq)]
pub struct GpuInfo {
    pub name: String,
    pub vendor_id: u32,
    pub dedicated_vram: u64,
}

impl GpuInfo {
    /// Integrated: a known iGPU name, or under 1 GB of dedicated memory.
    pub fn is_integrated(&self) -> bool {
        self.dedicated_vram < INTEGRATED_MAX_VRAM || gpu_table::is_integrated_name(&self.name)
    }
}

/// What stage 1 reads from the PC.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HwInfo {
    /// Physical cores (0 when unknown).
    pub cores: u32,
    /// Installed RAM in MB (0 when unknown).
    pub ram_mb: u64,
    pub gpus: Vec<GpuInfo>,
    /// Name of an NPU the worker uses (Intel AI Boost), when present.
    pub npu: Option<String>,
}

/// One reason the PC is below the limits.
#[derive(Debug, Clone, PartialEq)]
pub enum HwIssue {
    /// No Intel NPU, and only integrated or no hardware GPUs.
    NoAccelerator,
    /// Best discrete GPU is known and below [`WEAK_GPU_TFLOPS`].
    WeakGpu {
        name: String,
        tflops: f64,
    },
    FewCores(u32),
    LowRam(u64),
}

/// Stage 1 result.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HwVerdict {
    pub issues: Vec<HwIssue>,
    /// Best discrete GPU and its theoretical TFLOPS (`None` when not in the table: stage 2 decides).
    pub best_gpu: Option<(String, Option<f64>)>,
}

impl HwVerdict {
    pub fn is_weak(&self) -> bool {
        !self.issues.is_empty()
    }

    /// One line for `setup.log`.
    pub fn log_line(&self, hw: &HwInfo) -> String {
        let gpu = match &self.best_gpu {
            Some((n, Some(t))) => format!("{n} ({t:.1} TFLOPS)"),
            Some((n, None)) => format!("{n} (not in table)"),
            None => "none".to_string(),
        };
        format!(
            "hwcheck: cores={} ramMb={} npu={} dGPU={gpu} weak={} issues={:?}",
            hw.cores,
            hw.ram_mb,
            hw.npu.as_deref().unwrap_or("none"),
            self.is_weak(),
            self.issues
        )
    }
}

/// Applies the limits. Pure, so tests feed it any [`HwInfo`].
pub fn evaluate(hw: &HwInfo) -> HwVerdict {
    let mut issues = Vec::new();
    let discrete: Vec<(&GpuInfo, Option<f64>)> = hw
        .gpus
        .iter()
        .filter(|g| !g.is_integrated())
        .map(|g| (g, theoretical_tflops_with_vram(&g.name, g.dedicated_vram)))
        .collect();
    // Best: highest known TFLOPS; an unknown discrete GPU beats every known weak one (stage 2 decides).
    let best = discrete.iter().max_by(|a, b| {
        let ka = a.1.unwrap_or(f64::INFINITY);
        let kb = b.1.unwrap_or(f64::INFINITY);
        ka.total_cmp(&kb)
    });
    // An Intel NPU carries the AI work, so the GPU does not matter then.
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
    if hw.ram_mb > 0 && hw.ram_mb < MIN_RAM_MB {
        issues.push(HwIssue::LowRam(hw.ram_mb));
    }
    HwVerdict {
        issues,
        best_gpu: best.map(|(g, t)| (g.name.clone(), *t)),
    }
}

/// True when the CPU is an Intel one (CPUID vendor): OpenVINO is then the worker's main backend.
#[allow(unused_unsafe)]
pub fn intel_cpu() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: CPUID leaf 0 exists on every x86-64 CPU.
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

/// Intel's PCI vendor id.
pub const INTEL_VENDOR_ID: u32 = 0x8086;

/// The probe reduced to what decides which model files Setup downloads (0.4.3).
pub fn hardware_profile(hw: &HwInfo, intel_cpu: bool) -> br_fetch::HardwareProfile {
    br_fetch::HardwareProfile {
        intel_cpu,
        intel_gpu: hw.gpus.iter().any(|g| g.vendor_id == INTEL_VENDOR_ID),
        intel_npu: hw.npu.is_some(),
        other_gpu: hw.gpus.iter().any(|g| g.vendor_id != INTEL_VENDOR_ID),
    }
}

/// Reads cores, RAM and GPUs from this PC.
pub fn probe() -> HwInfo {
    HwInfo {
        cores: probe_cores(),
        ram_mb: probe_ram_mb(),
        gpus: probe_gpus(),
        npu: npu::probe_npu(),
    }
}

fn probe_cores() -> u32 {
    let mut len = 0u32;
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
    if len == 0 {
        return 0;
    }
    let mut buf = vec![0u8; len as usize];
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

/// Installed RAM (what the user bought, not what Windows can use); falls back to total physical.
fn probe_ram_mb() -> u64 {
    let mut kb = 0u64;
    if unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) }.is_ok() && kb > 0 {
        return kb / 1024;
    }
    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() {
        mem.ullTotalPhys / (1024 * 1024)
    } else {
        0
    }
}

fn probe_gpus() -> Vec<GpuInfo> {
    let mut list = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return list;
    };
    for i in 0..64u32 {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
            break;
        };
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
        }
    }

    #[test]
    fn limit_is_about_3_2_tflops() {
        assert!((WEAK_GPU_TFLOPS - 3.2).abs() < 1e-9);
    }

    #[test]
    fn strong_pc_passes() {
        let v = evaluate(&hw(8, 32, vec![gpu("NVIDIA GeForce RTX 3050", 8)]));
        assert!(!v.is_weak(), "{:?}", v.issues);
        assert_eq!(
            v.best_gpu,
            Some(("NVIDIA GeForce RTX 3050".into(), Some(9.1)))
        );
    }

    #[test]
    fn test_matrix_low_end_pc_is_weak_on_every_count() {
        // i5-7500, iGPU only, 8 GB.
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
    fn intel_npu_counts_as_the_accelerator() {
        // Core Ultra laptop: integrated graphics only, the NPU runs the models.
        let mut h = hw(16, 32, vec![gpu("Intel(R) Arc(TM) Graphics", 0)]);
        h.npu = Some("Intel(R) AI Boost".into());
        let v = evaluate(&h);
        assert!(!v.is_weak(), "{:?}", v.issues);
        // A weak discrete GPU next to the NPU does not matter either.
        h.gpus.push(gpu("NVIDIA GeForce GTX 1650", 4));
        assert!(!evaluate(&h).is_weak());
        // Cores and RAM still count.
        h.ram_mb = 8 * 1024;
        assert_eq!(evaluate(&h).issues, vec![HwIssue::LowRam(8 * 1024)]);
    }

    #[test]
    fn weak_discrete_gpu_is_flagged() {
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
        let v = evaluate(&hw(8, 16, vec![gpu("Contoso Compute 9000", 12)]));
        assert!(!v.is_weak());
        assert_eq!(v.best_gpu, Some(("Contoso Compute 9000".into(), None)));
    }

    #[test]
    fn integrated_by_name_even_with_large_carve_out() {
        assert!(gpu("AMD Radeon 780M Graphics", 4).is_integrated());
        assert!(gpu("Intel(R) Arc(TM) 140V GPU (16GB)", 2).is_integrated());
        assert!(gpu("Intel(R) Arc(TM) Graphics", 2).is_integrated());
        assert!(!gpu("Intel(R) Arc(TM) A770 Graphics", 16).is_integrated());
        assert!(!gpu("NVIDIA GeForce RTX 3050", 8).is_integrated());
    }

    #[test]
    fn exactly_at_the_limits_passes() {
        let v = evaluate(&hw(6, 12, vec![gpu("NVIDIA GeForce RTX 3060", 12)]));
        assert!(!v.is_weak(), "{:?}", v.issues);
    }

    /// `cargo test -p br-installer probe_this_pc -- --ignored --nocapture` prints this PC's verdict.
    #[test]
    #[ignore]
    fn probe_this_pc() {
        let hw = probe();
        println!("{hw:#?}");
        println!("{}", evaluate(&hw).log_line(&hw));
    }

    #[test]
    fn unknown_cores_and_ram_are_not_issues() {
        let v = evaluate(&hw(0, 0, vec![gpu("NVIDIA GeForce RTX 3060", 12)]));
        assert!(!v.is_weak());
    }

    // 0.4.3: what decides the backends Setup downloads graphs for.
    #[test]
    fn hardware_profile_reads_vendors_and_the_npu() {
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
