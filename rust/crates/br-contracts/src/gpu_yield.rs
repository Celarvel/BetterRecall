// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5 GPU yield (`governance.gpuYield`): while another program runs AI work on the graphics
//! card (CUDA, DirectML, OpenVINO and similar runtimes), BetterRecall gives it the GPU.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::settings::Settings;

pub const GPU_YIELD_MODES: [&str; 3] = ["cpu", "pause", "off"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuYieldMode {
    #[default]
    Cpu,
    Pause,
    Off,
}

impl GpuYieldMode {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuProgram {
    pub pid: u32,
    pub name: String,
    pub vram_mb: u64,
    pub runtime: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuYieldStatus {
    pub mode: String,
    pub programs: Vec<GpuProgram>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::json::utc_timestamp::opt"
    )]
    pub requested_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuReply {
    pub yielding: bool,
    pub mode: String,
    pub programs: Vec<GpuProgram>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::json::utc_timestamp::opt"
    )]
    pub requested_until: Option<DateTime<Utc>>,
}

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

pub const VRAM_MIN_MB: u64 = 512;
pub const COMPUTE_MIN_PERCENT: f64 = 10.0;

pub fn uses_gpu(vram_mb: u64, compute_percent: f64) -> bool {
    vram_mb >= VRAM_MIN_MB || compute_percent >= COMPUTE_MIN_PERCENT
}

pub fn pdh_instance_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("pid_")?;
    let end = rest.find('_').unwrap_or(rest.len());
    rest[..end].parse().ok()
}

pub fn pdh_instance_engtype(name: &str) -> Option<&str> {
    name.rsplit_once("_engtype_").map(|(_, t)| t)
}

pub fn is_compute_engine(engtype: &str) -> bool {
    let t = engtype.to_ascii_lowercase();
    t.starts_with("compute") || t.starts_with("cuda")
}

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
        let _why = br_testwhy::why!("documented: governance.gpuYield accepts cpu, pause or off and defaults unknown values to cpu (agents.md 3.10)");
        for m in GPU_YIELD_MODES {
            assert_eq!(m, GpuYieldMode::parse(m).as_str());
        }
        assert_eq!(GpuYieldMode::Cpu, GpuYieldMode::parse("nonsense"));
    }

    #[test]
    fn ai_runtimes_are_found_by_module_name() {
        let _why = br_testwhy::why!("documented: GPU yield identifies competing AI apps by loaded CUDA/DirectML/OpenVINO runtime DLLs, not graphics DLLs (agents.md 3.2)");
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
        let _why = br_testwhy::why!("documented: GPU yield triggers at >= 512 MB VRAM or >= 10% compute usage (agents.md 3.2, 3.10)");
        assert!(uses_gpu(512, 0.0));
        assert!(uses_gpu(0, 10.0));
        assert!(!uses_gpu(300, 2.0));
    }

    #[test]
    fn worker_devices_move_off_the_gpu() {
        let _why = br_testwhy::why!("documented: governance.gpuYield=cpu moves worker embedder, NSFW and OCR off GPU to NPU/CPU and resets directml (agents.md 3.2)");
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
        let _why = br_testwhy::why!("documented: GPU yield holds through 60 s quiet and a 2-minute initial cooldown before releasing (agents.md 3.2)");
        let mut h = YieldHold::default();
        assert_eq!(None, h.sample(0, false));
        assert_eq!(Some(true), h.sample(1_000, true));
        assert_eq!(None, h.sample(6_000, true));
        assert_eq!(None, h.sample(70_000, false));
        assert_eq!(None, h.sample(120_000, false));
        assert_eq!(Some(false), h.sample(121_000, false));
    }

    #[test]
    fn flapping_doubles_the_cooldown_and_quiet_resets_it() {
        let _why = br_testwhy::why!("documented: repeated GPU yield flapping doubles cooldown from 2 to 30 min and resets after quiet (agents.md 3.2)");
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
            now += 5_000;
        }
        assert_eq!(120_000, on_times[0]);
        assert_eq!(240_000, on_times[1]);
        assert_eq!(480_000, on_times[2]);
        assert_eq!(YieldHold::MAX_COOLDOWN_MS, *on_times.last().unwrap());
        now += YieldHold::REARM_MS;
        assert_eq!(Some(true), h.sample(now, true));
        assert_eq!(YieldHold::BASE_COOLDOWN_MS, h.cooldown_ms);
        assert_eq!(Some(false), h.force_off());
        assert_eq!(None, h.force_off());
    }
}
