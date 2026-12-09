// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.5 GPU yield (`governance.gpuYield`): while another program runs AI work on the graphics
//! card (CUDA, DirectML, OpenVINO and similar runtimes), BetterRecall gives it the GPU. Its own
//! models move to the NPU, else the CPU (the worker restarts with every model device set to
//! `npu`, which tries the NPU and falls back to the CPU), so their video memory is freed. In
//! `pause` indexing also waits until the program is gone. Pure rules; the agent probes the PC.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::settings::Settings;

/// `governance.gpuYield` values, in Settings order.
pub const GPU_YIELD_MODES: [&str; 3] = ["cpu", "pause", "off"];

/// `governance.gpuYield`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuYieldMode {
    /// Models move to the NPU, else the CPU; indexing goes on.
    #[default]
    Cpu,
    /// Models move to the NPU, else the CPU, and indexing waits.
    Pause,
    /// Never yield on its own (an `gpu yield` request over IPC still does).
    Off,
}

impl GpuYieldMode {
    /// Unknown values read as the default.
    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "pause" => Self::Pause,
            "off" => Self::Off,
            _ => Self::Cpu,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Pause => "pause",
            Self::Off => "off",
        }
    }
}

/// A program BetterRecall gives the GPU to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuProgram {
    pub pid: u32,
    /// Executable file name (`python.exe`), or the name an IPC client gave.
    pub name: String,
    /// Dedicated video memory it holds, in MB (0 when unknown).
    pub vram_mb: u64,
    /// The AI runtime it loaded (`CUDA`, `DirectML`, `OpenVINO`, ...), or `ipc`.
    pub runtime: String,
}

/// `status.gpuYield`, present while BetterRecall yields the GPU.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuYieldStatus {
    /// `governance.gpuYield` at the time (`cpu` or `pause`; `off` when only an IPC request yields).
    pub mode: String,
    pub programs: Vec<GpuProgram>,
    /// An IPC `gpu yield` request is in force until then.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::json::utc_timestamp::opt"
    )]
    pub requested_until: Option<DateTime<Utc>>,
}

/// Reply of the `gpu` IPC verb.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuReply {
    /// BetterRecall's models are off the GPU now.
    pub yielding: bool,
    /// `governance.gpuYield`.
    pub mode: String,
    pub programs: Vec<GpuProgram>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::json::utc_timestamp::opt"
    )]
    pub requested_until: Option<DateTime<Utc>>,
}

/// Module file names (lower case) that mark a process as running an AI runtime on a GPU, with
/// the runtime they belong to. A prefix entry ends in `*`.
pub const AI_RUNTIME_MODULES: &[(&str, &str)] = &[
    ("nvcuda.dll", "CUDA"),
    ("cudart64_*", "CUDA"),
    ("cublas64_*", "CUDA"),
    ("cudnn*", "CUDA"),
    ("torch_cuda.dll", "CUDA"),
    ("c10_cuda.dll", "CUDA"),
    ("onnxruntime_providers_cuda.dll", "CUDA"),
    ("onnxruntime_providers_tensorrt.dll", "TensorRT"),
    ("nvinfer*", "TensorRT"),
    ("ggml-cuda*", "CUDA"),
    ("directml.dll", "DirectML"),
    ("openvino.dll", "OpenVINO"),
    ("openvino_intel_gpu_plugin.dll", "OpenVINO"),
    ("amdhip64*", "ROCm"),
    ("rocblas.dll", "ROCm"),
    ("ggml-vulkan*", "Vulkan (llama.cpp)"),
];

/// The AI runtime among `modules` (file names, any case), if any.
pub fn ai_runtime_of<'a, I: IntoIterator<Item = &'a str>>(modules: I) -> Option<&'static str> {
    for m in modules {
        let lower = m.to_ascii_lowercase();
        for &(pat, runtime) in AI_RUNTIME_MODULES {
            let hit = match pat.strip_suffix('*') {
                Some(prefix) => lower.starts_with(prefix) && lower.ends_with(".dll"),
                None => lower == pat,
            };
            if hit {
                return Some(runtime);
            }
        }
    }
    None
}

/// A program with an AI runtime counts once it holds this much video memory...
pub const VRAM_MIN_MB: u64 = 512;
/// ...or keeps a compute engine this busy (percent).
pub const COMPUTE_MIN_PERCENT: f64 = 10.0;

/// Whether a program with an AI runtime loaded is using the GPU enough to yield to.
pub fn uses_gpu(vram_mb: u64, compute_percent: f64) -> bool {
    vram_mb >= VRAM_MIN_MB || compute_percent >= COMPUTE_MIN_PERCENT
}

/// `pid_1234_luid_0x..._phys_0[_eng_3_engtype_Compute]` (PDH `GPU Engine` and
/// `GPU Process Memory` instance names): the PID.
pub fn pdh_instance_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("pid_")?;
    let end = rest.find('_').unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// The engine type of a `GPU Engine` instance (`3D`, `Compute`, `Cuda`, `VideoDecode`, ...).
pub fn pdh_instance_engtype(name: &str) -> Option<&str> {
    name.rsplit_once("_engtype_").map(|(_, t)| t)
}

/// Engine types that carry compute work (CUDA, DirectML and OpenCL queues).
pub fn is_compute_engine(engtype: &str) -> bool {
    let t = engtype.to_ascii_lowercase();
    t.starts_with("compute") || t.starts_with("cuda")
}

/// The settings handed to the worker while yielding: each model device that may use a GPU
/// becomes `npu` (the NPU, else the CPU). `cpu` stays.
pub fn worker_settings_while_yielding(s: &mut Settings) {
    if s.inference.device != "cpu" {
        s.inference.runtime = "auto".to_string();
    }
    for d in [
        &mut s.inference.device,
        &mut s.privacy.nsfw_device,
        &mut s.ocr.device,
    ] {
        if d.as_str() != "cpu" {
            *d = "npu".to_string();
        }
    }
}

/// Yield state with a hold and a growing cooldown, so a program that loads and unloads models
/// in bursts cannot drive a worker restart loop. Starting is immediate (the other program gets
/// the GPU at once); ending needs [`Self::HOLD_MS`] without a sighting and at least the current
/// cooldown since the start. A start within [`Self::REARM_MS`] of the last end doubles the
/// cooldown (up to [`Self::MAX_COOLDOWN_MS`]); a quiet [`Self::REARM_MS`] resets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YieldHold {
    pub active: bool,
    last_seen_ms: Option<i64>,
    started_ms: i64,
    ended_ms: Option<i64>,
    pub cooldown_ms: i64,
}

impl Default for YieldHold {
    fn default() -> Self {
        Self {
            active: false,
            last_seen_ms: None,
            started_ms: 0,
            ended_ms: None,
            cooldown_ms: Self::BASE_COOLDOWN_MS,
        }
    }
}

impl YieldHold {
    pub const HOLD_MS: i64 = 60_000;
    pub const BASE_COOLDOWN_MS: i64 = 120_000;
    pub const MAX_COOLDOWN_MS: i64 = 30 * 60_000;
    pub const REARM_MS: i64 = 10 * 60_000;

    /// Records one sample; returns `Some(new state)` when it changed.
    pub fn sample(&mut self, now_ms: i64, seen: bool) -> Option<bool> {
        if seen {
            self.last_seen_ms = Some(now_ms);
        }
        if !self.active {
            if !seen {
                return None;
            }
            self.cooldown_ms = match self.ended_ms {
                Some(end) if now_ms - end < Self::REARM_MS => {
                    (self.cooldown_ms * 2).min(Self::MAX_COOLDOWN_MS)
                }
                _ => Self::BASE_COOLDOWN_MS,
            };
            self.active = true;
            self.started_ms = now_ms;
            return Some(true);
        }
        let quiet = self.last_seen_ms.is_none_or(|t| now_ms - t >= Self::HOLD_MS);
        if quiet && now_ms - self.started_ms >= self.cooldown_ms {
            self.active = false;
            self.ended_ms = Some(now_ms);
            return Some(false);
        }
        None
    }

    /// `governance.gpuYield` `off`: ends at once (a later start counts as a fresh one).
    pub fn force_off(&mut self) -> Option<bool> {
        let was = self.active;
        *self = Self::default();
        was.then_some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_parse_and_print() {
        for m in GPU_YIELD_MODES {
            assert_eq!(m, GpuYieldMode::parse(m).as_str());
        }
        assert_eq!(GpuYieldMode::Cpu, GpuYieldMode::parse("nonsense"));
    }

    #[test]
    fn ai_runtimes_are_found_by_module_name() {
        assert_eq!(
            Some("CUDA"),
            ai_runtime_of(["KERNEL32.DLL", "python.exe", "torch_cuda.dll"])
        );
        assert_eq!(Some("CUDA"), ai_runtime_of(["cudart64_12.dll"]));
        assert_eq!(Some("DirectML"), ai_runtime_of(["DirectML.dll"]));
        assert_eq!(Some("OpenVINO"), ai_runtime_of(["openvino.dll"]));
        assert_eq!(None, ai_runtime_of(["d3d11.dll", "vulkan-1.dll", "opencl.dll"]));
        assert_eq!(None, ai_runtime_of(["cudnn_notes.txt"]));
    }

    #[test]
    fn use_threshold() {
        assert!(uses_gpu(512, 0.0));
        assert!(uses_gpu(0, 10.0));
        assert!(!uses_gpu(300, 2.0));
    }

    #[test]
    fn pdh_instance_names() {
        let e = "pid_9876_luid_0x00000000_0x0000D1B5_phys_0_eng_3_engtype_Compute_0";
        assert_eq!(Some(9876), pdh_instance_pid(e));
        assert_eq!(Some("Compute_0"), pdh_instance_engtype(e));
        assert!(is_compute_engine("Compute_0"));
        assert!(is_compute_engine("Cuda"));
        assert!(!is_compute_engine("3D"));
        assert!(!is_compute_engine("VideoDecode"));
        assert_eq!(
            Some(12),
            pdh_instance_pid("pid_12_luid_0x00000000_0x0000D1B5_phys_0")
        );
        assert_eq!(None, pdh_instance_pid("_Total"));
    }

    #[test]
    fn worker_devices_move_off_the_gpu() {
        let mut s = Settings::default();
        s.inference.device = "gpu".into();
        s.privacy.nsfw_device = "igpu".into();
        s.ocr.device = "cpu".into();
        worker_settings_while_yielding(&mut s);
        assert_eq!("npu", s.inference.device);
        assert_eq!("npu", s.privacy.nsfw_device);
        assert_eq!("cpu", s.ocr.device);
        let mut d = Settings::default();
        worker_settings_while_yielding(&mut d);
        assert_eq!(
            ("npu", "npu", "npu"),
            (
                d.inference.device.as_str(),
                d.privacy.nsfw_device.as_str(),
                d.ocr.device.as_str()
            )
        );

        let mut dm = Settings::default();
        dm.inference.device = "gpu".into();
        dm.inference.runtime = "directml".into();
        worker_settings_while_yielding(&mut dm);
        assert_eq!("npu", dm.inference.device);
        assert_eq!("auto", dm.inference.runtime);
    }

    #[test]
    fn hold_keeps_yielding_for_a_minute_then_the_cooldown() {
        let mut h = YieldHold::default();
        assert_eq!(None, h.sample(0, false));
        assert_eq!(Some(true), h.sample(1_000, true));
        assert_eq!(None, h.sample(6_000, true));
        // Quiet for a minute, but the 2-minute cooldown since the start is not up yet.
        assert_eq!(None, h.sample(70_000, false));
        assert_eq!(None, h.sample(120_000, false));
        assert_eq!(Some(false), h.sample(121_000, false));
    }

    #[test]
    fn flapping_doubles_the_cooldown_and_quiet_resets_it() {
        let mut h = YieldHold::default();
        let mut now = 0;
        let mut on_times = Vec::new();
        for _ in 0..6 {
            assert_eq!(Some(true), h.sample(now, true));
            let start = now;
            loop {
                now += 5_000;
                if h.sample(now, false) == Some(false) {
                    break;
                }
            }
            on_times.push(now - start);
            now += 5_000; // the program loads again 5 s later
        }
        assert_eq!(120_000, on_times[0]);
        assert_eq!(240_000, on_times[1]);
        assert_eq!(480_000, on_times[2]);
        assert_eq!(YieldHold::MAX_COOLDOWN_MS, *on_times.last().unwrap());
        // Five at most, then at least 30 minutes each: no restart loop.
        now += YieldHold::REARM_MS;
        assert_eq!(Some(true), h.sample(now, true));
        assert_eq!(YieldHold::BASE_COOLDOWN_MS, h.cooldown_ms);
        assert_eq!(Some(false), h.force_off());
        assert_eq!(None, h.force_off());
    }
}
