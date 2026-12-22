// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::path::{Path, PathBuf};

use br_contracts::BenchResult;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::hosting::Log;
use crate::inference::gpu_selection::GpuSelection;
use crate::inference::{DeviceInfo, DeviceKind, EXPERIMENTAL_SUFFIX, PLUGIN_EP_PREFIX};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCacheKey {
    pub runtime: String,
    pub runtime_version: String,
    pub npu_driver: String,
    pub model_hash: String,
    pub setting: String,
    pub image_tokens: i32,
    #[serde(default)]
    pub policy: u32,
}

impl DeviceCacheKey {
    pub const POLICY_VERSION: u32 = 4;

    pub fn id(&self) -> String {
        sha256_hex_16(&format!(
            "{}|{}|{}|{}|{}|{}|{}",
            self.runtime,
            self.runtime_version,
            self.npu_driver,
            self.model_hash,
            self.setting,
            self.image_tokens,
            self.policy
        ))
    }

    pub fn compiled_id(&self) -> String {
        sha256_hex_16(&format!(
            "{}|{}|{}|{}",
            self.runtime, self.runtime_version, self.npu_driver, self.model_hash
        ))
    }

    pub fn setting_of(device: &str, gpu_adapter: &str) -> String {
        if GpuSelection::is_auto(Some(gpu_adapter)) {
            device.to_string()
        } else {
            format!("{device}|{}", gpu_adapter.trim())
        }
    }

    pub fn setting_of_with_precision(
        device: &str,
        gpu_adapter: &str,
        embedding_precision: &str,
    ) -> String {
        Self::setting_of_with_precision_and_model(device, gpu_adapter, embedding_precision, "auto")
    }

    pub fn setting_of_with_precision_and_model(
        device: &str,
        gpu_adapter: &str,
        embedding_precision: &str,
        embedding_model: &str,
    ) -> String {
        Self::setting_of_full(device, gpu_adapter, embedding_precision, embedding_model, "auto")
    }

    pub fn setting_of_full(
        device: &str,
        gpu_adapter: &str,
        embedding_precision: &str,
        embedding_model: &str,
        runtime: &str,
    ) -> String {
        let mut out = Self::setting_of(device, gpu_adapter);
        let p = embedding_precision.trim();
        if !p.is_empty() && p != "auto" {
            out.push_str(&format!("|p={p}"));
        }
        let m = embedding_model.trim();
        if !m.is_empty() && m != "auto" {
            out.push_str(&format!("|m={m}"));
        }
        let rt = runtime.trim();
        if !rt.is_empty() && rt != "auto" {
            out.push_str(&format!("|rt={rt}"));
        }
        out
    }
}

fn sha256_hex_16(s: &str) -> String {
    let d = Sha256::digest(s.as_bytes());
    let mut out = String::with_capacity(16);
    for b in &d[..8] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceChoice {
    pub device: String,
    pub device_id: String,
    pub ep: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<String>,
}

impl DeviceChoice {
    pub fn shown_device(&self) -> String {
        if self.ep.starts_with(PLUGIN_EP_PREFIX) && !self.device.ends_with(EXPERIMENTAL_SUFFIX) {
            format!("{}{EXPERIMENTAL_SUFFIX}", self.device)
        } else {
            self.device.clone()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrecisionRef {
    pub model_hash: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image: Vec<f32>,
    pub text: Vec<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCacheFile {
    #[serde(default)]
    pub key: Option<DeviceCacheKey>,
    #[serde(default)]
    pub chosen: Option<DeviceChoice>,
    #[serde(default)]
    pub bench: Option<BenchResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fp16_cpu_ref: Option<PrecisionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick: Option<br_contracts::model_pick::ModelPick>,
    #[serde(default)]
    pub written_utc: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<DeviceCacheFile>,
}

pub struct DeviceCache;

impl DeviceCache {
    pub const OTHERS_MAX: usize = 6;

    pub fn read(path: &Path, key: &DeviceCacheKey) -> Option<DeviceCacheFile> {
        let bytes = std::fs::read(path).ok()?;
        let f: DeviceCacheFile = serde_json::from_slice(&bytes).ok()?;
        let hit = |e: &DeviceCacheFile| e.key.as_ref() == Some(key) && e.chosen.is_some();
        if hit(&f) {
            return Some(DeviceCacheFile { others: Vec::new(), ..f });
        }
        let fp16_cpu_ref = f.fp16_cpu_ref.clone();
        let mut e = f.others.into_iter().find(|e| hit(e))?;
        e.others = Vec::new();
        if e.fp16_cpu_ref.is_none() {
            e.fp16_cpu_ref = fp16_cpu_ref;
        }
        Some(e)
    }

    pub fn merged_for_write(previous: Option<DeviceCacheFile>, f: &DeviceCacheFile) -> DeviceCacheFile {
        let mut out = f.clone();
        out.others = Vec::new();
        let Some(prev) = previous else {
            return out;
        };
        let mut pool = vec![DeviceCacheFile {
            others: Vec::new(),
            fp16_cpu_ref: None,
            ..prev.clone()
        }];
        pool.extend(prev.others);
        for e in pool {
            let Some(ref k) = e.key else { continue };
            if e.chosen.is_none() || out.key.as_ref() == Some(k) {
                continue;
            }
            if out.others.iter().any(|o| o.key.as_ref() == Some(k)) {
                continue;
            }
            if out.others.len() >= Self::OTHERS_MAX {
                break;
            }
            out.others.push(DeviceCacheFile {
                others: Vec::new(),
                fp16_cpu_ref: None,
                ..e
            });
        }
        if out.fp16_cpu_ref.is_none() {
            out.fp16_cpu_ref = prev.fp16_cpu_ref;
        }
        out
    }

    pub fn read_fp16_ref(path: &Path, model_hash: &str) -> Option<PrecisionRef> {
        let bytes = std::fs::read(path).ok()?;
        let f: DeviceCacheFile = serde_json::from_slice(&bytes).ok()?;
        let r = f.fp16_cpu_ref?;
        if r.model_hash == model_hash && !r.text.is_empty() {
            Some(r)
        } else {
            None
        }
    }

    pub fn write(path: &Path, f: &DeviceCacheFile) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = PathBuf::from(format!("{}.tmp", path.display()));
        let previous = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<DeviceCacheFile>(&b).ok());
        let merged = Self::merged_for_write(previous, f);
        let bytes = serde_json::to_vec_pretty(&merged).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn compiled_dir(compiled_root: &Path, model_name: &str, id: &str) -> PathBuf {
        let dir = compiled_root.join(format!("{model_name}-{id}"));
        let dir_name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if compiled_root.is_dir()
            && let Ok(entries) = std::fs::read_dir(compiled_root)
        {
            for entry in entries.flatten() {
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if !Self::is_stale_sibling(&name, model_name, &dir_name) {
                    continue;
                }
                match std::fs::remove_dir_all(&p) {
                    Ok(()) => Log::info(&format!("pruned stale compiled cache {name}")),
                    Err(e) => Log::warn(&format!(
                        "stale compiled cache {name} not pruned: {}",
                        e.kind()
                    )),
                }
            }
        }
        if let Err(e) = std::fs::create_dir_all(&dir) {
            Log::warn(&format!("compiled cache: {}", e.kind()));
        }
        dir
    }

    pub fn is_stale_sibling(name: &str, model_name: &str, keep: &str) -> bool {
        if name.eq_ignore_ascii_case(keep) || name.len() != model_name.len() + 17 {
            return false;
        }
        let Some((head, id)) = name.split_at_checked(model_name.len()) else {
            return false;
        };
        head.eq_ignore_ascii_case(model_name)
            && id.len() == 17
            && id.starts_with('-')
            && id[1..].bytes().all(|b| b.is_ascii_hexdigit())
    }
}

#[derive(Debug, Clone)]
pub struct BenchOutcome {
    pub device: DeviceInfo,
    pub model: String,
    pub ok: bool,
    pub image_ms: f64,
    pub text_ms: f64,
    pub cosine: f64,
    pub error: Option<String>,
    pub compile_ms: f64,
    pub text_device: Option<DeviceInfo>,
    pub compile_cached: bool,
    pub precision: Option<String>,
    pub mem_mb: Option<f64>,
    pub vram_mb: f64,
}

#[derive(Debug, Clone)]
pub struct PrecisionCandidate {
    pub precision: String,
    pub ok: bool,
    pub total_ms: f64,
    pub cosine: f64,
    pub error: Option<String>,
    pub mem_mb: Option<f64>,
}

impl BenchOutcome {
    pub fn split(&self) -> bool {
        self.text_device
            .as_ref()
            .is_some_and(|td| td.id != self.device.id)
    }
}

pub struct DevicePolicy;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DevicePreference {
    pub kind: DeviceKind,
    pub max_ms: f64,
}

impl DevicePolicy {
    pub const MIN_COSINE: f64 = 0.999;
    pub const PRECISION_MIN_COSINE: f64 = 0.95;

    pub fn preference(setting: &str, keyframes_per_second: f64) -> Option<DevicePreference> {
        let kind = Self::preferred_kind(setting)?;
        let auto = setting.split('|').next().unwrap_or("").trim() == "auto";
        let max_ms = if auto {
            br_contracts::model_pick::duty_target_ms(
                br_contracts::model_pick::NPU_KEEP_UP_DUTY,
                keyframes_per_second,
            )
        } else {
            f64::INFINITY
        };
        Some(DevicePreference { kind, max_ms })
    }

    pub fn preferred_kind(setting: &str) -> Option<DeviceKind> {
        match setting.split('|').next().unwrap_or("").trim() {
            "auto" | "npu" => Some(DeviceKind::Npu),
            "gpu" => Some(DeviceKind::Gpu),
            "cpu" => Some(DeviceKind::Cpu),
            _ => None,
        }
    }

    pub fn preferred_stages(measured: &[DeviceInfo], preferred: Option<DeviceKind>) -> Vec<Vec<DeviceInfo>> {
        let Some(kind) = preferred else {
            return vec![measured.to_vec()];
        };
        if !measured.iter().any(|d| d.kind == kind) {
            return vec![measured.to_vec()];
        }
        let first_stage = |d: &DeviceInfo| d.kind == kind || d.kind == DeviceKind::Cpu;
        let first: Vec<DeviceInfo> = measured.iter().filter(|d| first_stage(d)).cloned().collect();
        let rest: Vec<DeviceInfo> = measured.iter().filter(|d| !first_stage(d)).cloned().collect();
        if rest.is_empty() {
            vec![first]
        } else {
            vec![first, rest]
        }
    }

    pub fn preferred_pick(
        candidates: &[BenchOutcome],
        primary: &str,
        preferred: Option<DevicePreference>,
    ) -> Option<usize> {
        let p = preferred?;
        candidates
            .iter()
            .enumerate()
            .filter(|(_, o)| {
                o.ok && o.model == primary && o.device.kind == p.kind && o.image_ms > 0.0 && o.image_ms <= p.max_ms
            })
            .min_by(|a, b| a.1.image_ms.total_cmp(&b.1.image_ms))
            .map(|(i, _)| i)
    }

    pub fn allowed(
        setting: &str,
        available: &[DeviceInfo],
        gpu_choice: Option<&DeviceInfo>,
        gpus: &[DeviceInfo],
    ) -> Vec<DeviceInfo> {
        let npu = available.iter().find(|d| d.kind == DeviceKind::Npu).cloned();
        let mut gpu = available.iter().find(|d| d.kind == DeviceKind::Gpu).cloned();
        if setting == "gpu"
            && let Some(choice) = gpu_choice
        {
            gpu = Some(choice.clone());
        }
        let cpu = available
            .iter()
            .find(|d| d.kind == DeviceKind::Cpu)
            .cloned();
        let mut list = Vec::new();
        match setting {
            "cpu" => {}
            "npu" => {
                if let Some(d) = npu {
                    list.push(d);
                }
            }
            "gpu" => {
                if let Some(d) = gpu {
                    list.push(d);
                }
            }
            _ => {
                if let Some(d) = npu {
                    list.push(d);
                }
                if gpus.is_empty() {
                    if let Some(d) = gpu {
                        list.push(d);
                    }
                } else {
                    for g in gpus {
                        if g.kind == DeviceKind::Gpu && !list.iter().any(|x| x.id == g.id) {
                            list.push(g.clone());
                        }
                    }
                }
            }
        }
        list.extend(cpu);
        list
    }

    pub fn allowed_for_runtime(
        runtime: &str,
        setting: &str,
        available: &[DeviceInfo],
        gpu_choice: Option<&DeviceInfo>,
        gpus: &[DeviceInfo],
    ) -> Vec<DeviceInfo> {
        let rt = runtime.trim().to_ascii_lowercase();
        let filtered: Vec<DeviceInfo> = match rt.as_str() {
            "openvino" => available
                .iter()
                .filter(|d| d.ep == "OpenVINO")
                .cloned()
                .collect(),
            "ort" => available
                .iter()
                .filter(|d| d.ep == "CPU" && d.kind == DeviceKind::Cpu)
                .cloned()
                .collect(),
            "directml" => available
                .iter()
                .filter(|d| d.ep == "DirectML")
                .cloned()
                .collect(),
            _ => available.to_vec(),
        };
        let eff_gpu = gpu_choice.filter(|g| match rt.as_str() {
            "openvino" => g.ep == "OpenVINO",
            "directml" => g.ep == "DirectML",
            "ort" => false,
            _ => true,
        });
        let eff_gpus: Vec<DeviceInfo> = gpus
            .iter()
            .filter(|g| match rt.as_str() {
                "openvino" => g.ep == "OpenVINO",
                "directml" => g.ep == "DirectML",
                "ort" => false,
                _ => true,
            })
            .cloned()
            .collect();
        Self::allowed(setting, &filtered, eff_gpu, &eff_gpus)
    }

    pub fn whisper_allowed(setting: &str, available: &[DeviceInfo]) -> Vec<DeviceInfo> {
        let effective = if setting == "gpu" || setting == "cpu" {
            setting
        } else {
            "npu"
        };
        Self::allowed(effective, available, None, &[])
    }

    pub fn bench_devices(allowed: &[DeviceInfo], gpus: &[DeviceInfo]) -> Vec<DeviceInfo> {
        if gpus.len() <= 1 {
            return allowed.to_vec();
        }
        let mut out = allowed.to_vec();
        for g in gpus {
            if !allowed.iter().any(|a| a.id == g.id) {
                out.push(g.clone());
            }
        }
        out
    }

    pub fn accept(cosine: f64, output_has_nan: bool) -> bool {
        !output_has_nan && !cosine.is_nan() && cosine >= Self::MIN_COSINE
    }

    pub fn accept_precision(cosine: f64, output_has_nan: bool) -> bool {
        !output_has_nan && !cosine.is_nan() && cosine >= Self::PRECISION_MIN_COSINE
    }

    pub fn accept_checked(ok: bool, checked: bool, devices: &[&DeviceInfo]) -> bool {
        ok && (checked || !devices.iter().any(|d| d.is_experimental()))
    }

    pub fn choose_precision<'a>(
        setting: &str,
        candidates: &'a [PrecisionCandidate],
    ) -> Option<(&'a PrecisionCandidate, bool)> {
        Self::choose_precision_in_budget(setting, candidates, f64::INFINITY)
    }

    pub fn choose_precision_in_budget<'a>(
        setting: &str,
        candidates: &'a [PrecisionCandidate],
        budget_mb: f64,
    ) -> Option<(&'a PrecisionCandidate, bool)> {
        use br_contracts::model_pick::over_budget;
        let s = setting.trim();
        if s == "fp16" || s == "int8" {
            if let Some(forced) = candidates.iter().find(|c| c.precision == s && c.ok) {
                return Some((forced, false));
            }
            let fallback = candidates
                .iter()
                .filter(|c| c.precision != s && c.ok)
                .min_by(|a, b| a.total_ms.total_cmp(&b.total_ms))?;
            return Some((fallback, true));
        }
        let in_budget = candidates
            .iter()
            .filter(|c| c.ok && !over_budget(c.mem_mb, budget_mb))
            .min_by(|a, b| a.total_ms.total_cmp(&b.total_ms));
        let best = in_budget.or_else(|| {
            candidates.iter().filter(|c| c.ok).min_by(|a, b| {
                Self::mem_or_max(a.mem_mb)
                    .total_cmp(&Self::mem_or_max(b.mem_mb))
                    .then_with(|| a.total_ms.total_cmp(&b.total_ms))
            })
        })?;
        Some((best, false))
    }

    pub fn choose_precision_small_first<'a>(
        setting: &str,
        candidates: &'a [PrecisionCandidate],
        budget_mb: f64,
        target_ms: f64,
    ) -> Option<(&'a PrecisionCandidate, bool)> {
        use br_contracts::model_pick::{over_budget, precision_rank};
        let s = setting.trim();
        if s == "fp16" || s == "int8" {
            return Self::choose_precision_in_budget(setting, candidates, budget_mb);
        }
        let small_enough = candidates
            .iter()
            .filter(|c| c.ok && !over_budget(c.mem_mb, budget_mb) && c.total_ms <= target_ms)
            .min_by(|a, b| {
                Self::mem_or_max(a.mem_mb)
                    .total_cmp(&Self::mem_or_max(b.mem_mb))
                    .then_with(|| {
                        precision_rank(Some(&a.precision)).cmp(&precision_rank(Some(&b.precision)))
                    })
                    .then_with(|| a.total_ms.total_cmp(&b.total_ms))
            });
        match small_enough {
            Some(c) => Some((c, false)),
            None => Self::choose_precision_in_budget(setting, candidates, budget_mb),
        }
    }

    fn mem_or_max(mem_mb: Option<f64>) -> f64 {
        mem_mb.unwrap_or(f64::MAX)
    }

    pub fn choose<'a>(
        outcomes: &'a [BenchOutcome],
        primary: &str,
        fallback: &str,
    ) -> Option<&'a BenchOutcome> {
        Self::choose_in_budget(outcomes, primary, fallback, f64::INFINITY)
    }

    pub fn choose_in_budget<'a>(
        outcomes: &'a [BenchOutcome],
        primary: &str,
        fallback: &str,
        budget_mb: f64,
    ) -> Option<&'a BenchOutcome> {
        use br_contracts::model_pick::over_budget;
        let fits: Vec<&BenchOutcome> = outcomes
            .iter()
            .filter(|o| !over_budget(o.mem_mb, budget_mb))
            .collect();
        if let Some(fb_npu) = Self::npu_fallback(outcomes, primary, fallback, budget_mb) {
            return Some(fb_npu);
        }
        Self::choose_among(&fits, primary, fallback).or_else(|| {
            outcomes
                .iter()
                .filter(|o| o.ok && (o.model == primary || o.model == fallback))
                .min_by(|a, b| {
                    Self::mem_or_max(a.mem_mb)
                        .total_cmp(&Self::mem_or_max(b.mem_mb))
                        .then_with(|| (a.image_ms + a.text_ms).total_cmp(&(b.image_ms + b.text_ms)))
                })
        })
    }

    pub fn npu_fallback_pick(
        candidates: &[BenchOutcome],
        primary: &str,
        fallback: &str,
        budget_mb: f64,
    ) -> Option<usize> {
        let pick = Self::npu_fallback(candidates, primary, fallback, budget_mb)?;
        candidates.iter().position(|o| std::ptr::eq(o, pick))
    }

    fn npu_fallback<'a>(
        outcomes: &'a [BenchOutcome],
        primary: &str,
        fallback: &str,
        budget_mb: f64,
    ) -> Option<&'a BenchOutcome> {
        let on_npu = |o: &&BenchOutcome, model: &str| o.model == model && o.device.kind == DeviceKind::Npu;
        let passes = |model: &str| {
            outcomes.iter().find(|o| {
                on_npu(o, model) && o.ok && !br_contracts::model_pick::over_budget(o.mem_mb, budget_mb)
            })
        };
        let primary_failed = outcomes.iter().any(|o| on_npu(&o, primary) && !o.ok);
        if !primary_failed || passes(primary).is_some() {
            return None;
        }
        passes(fallback)
    }

    fn choose_among<'a>(
        outcomes: &[&'a BenchOutcome],
        primary: &str,
        fallback: &str,
    ) -> Option<&'a BenchOutcome> {
        Self::best(outcomes.iter().copied().filter(|o| o.model == primary && o.ok))
            .or_else(|| Self::best(outcomes.iter().copied().filter(|o| o.model == fallback && o.ok)))
    }

    fn best<'a>(passing: impl Iterator<Item = &'a BenchOutcome>) -> Option<&'a BenchOutcome> {
        passing.min_by(|a, b| {
            let key = |o: &BenchOutcome| {
                (
                    if o.device.kind == DeviceKind::Cpu { 1u8 } else { 0u8 },
                    if o.split() { 1u8 } else { 0u8 },
                    o.image_ms + o.text_ms,
                )
            };
            let ka = key(a);
            let kb = key(b);
            (ka.0, ka.1)
                .cmp(&(kb.0, kb.1))
                .then_with(|| ka.2.total_cmp(&kb.2))
        })
    }
}
