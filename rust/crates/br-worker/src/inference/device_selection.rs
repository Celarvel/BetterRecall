// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::path::{Path, PathBuf};

use br_contracts::BenchResult;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::hosting::Log;
use crate::inference::gpu_selection::GpuSelection;
use crate::inference::{DeviceInfo, DeviceKind};

/// Cache key of `cache\device.json` and `cache\compiled\`.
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
    /// 0.4.6 C7a: bumped when device policy semantics change (so stale cached choices re-bench).
    pub const POLICY_VERSION: u32 = 2;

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

    /// Compiled blobs depend on runtime, driver, and model only (not on the setting).
    pub fn compiled_id(&self) -> String {
        sha256_hex_16(&format!(
            "{}|{}|{}|{}",
            self.runtime, self.runtime_version, self.npu_driver, self.model_hash
        ))
    }

    /// Setting part of the key: `inference.device`, plus `|{gpuAdapter}` when non-auto.
    pub fn setting_of(device: &str, gpu_adapter: &str) -> String {
        if GpuSelection::is_auto(Some(gpu_adapter)) {
            device.to_string()
        } else {
            format!("{device}|{}", gpu_adapter.trim())
        }
    }

    /// Setting part of the key including `inference.embeddingPrecision` when non-auto.
    pub fn setting_of_with_precision(
        device: &str,
        gpu_adapter: &str,
        embedding_precision: &str,
    ) -> String {
        Self::setting_of_with_precision_and_model(device, gpu_adapter, embedding_precision, "auto")
    }

    /// 0.4.6 X3a: setting part of the key including `inference.embeddingPrecision` and
    /// `inference.embeddingModel` when non-auto.
    pub fn setting_of_with_precision_and_model(
        device: &str,
        gpu_adapter: &str,
        embedding_precision: &str,
        embedding_model: &str,
    ) -> String {
        Self::setting_of_full(device, gpu_adapter, embedding_precision, embedding_model, "auto")
    }

    /// 0.4.6 X3b: setting part of the key including non-auto precision, family and runtime.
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

/// `text_device_id` is set for a split choice (vision tower on `device_id`, text transformer on `text_device_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceChoice {
    pub device: String,
    pub device_id: String,
    pub ep: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_device_id: Option<String>,
    /// Chosen precision (`"fp16"` | `"int8"`) for multi-precision ONNX manifests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<String>,
}

/// Cached fp16 CPU reference vectors for a manifest hash, used by the embedding precision
/// self-test (cosine >= 0.95 against fp16 CPU at 140 tokens + `BENCH_TEXT`).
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
    #[serde(default)]
    pub written_utc: String,
}

pub struct DeviceCache;

impl DeviceCache {
    /// Returns the cached file when it exists, parses, and its key matches `key`.
    pub fn read(path: &Path, key: &DeviceCacheKey) -> Option<DeviceCacheFile> {
        let bytes = std::fs::read(path).ok()?;
        let f: DeviceCacheFile = serde_json::from_slice(&bytes).ok()?;
        let f_key = f.key.as_ref()?;
        f.chosen.as_ref()?;
        if f_key == key { Some(f) } else { None }
    }

    /// Reads the cached fp16 CPU reference vectors for `model_hash` even when the device or
    /// precision setting changed since the cache was written.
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
        let bytes = serde_json::to_vec_pretty(f).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// `cache\compiled\<model>-<id>`. Deletes sibling directories for the same model with another id.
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

    /// True for `<model_name>-<16 hex>` other than `keep`: a compiled cache of the same model under
    /// another id. A plain prefix match would also take other models whose name starts with
    /// `<model_name>-` (tag `nsfw` against `nsfw-detector-<id>`, `embeddinggemma-2` against
    /// `embeddinggemma-2-lite-<id>`). Pure.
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

/// One device run in the benchmark.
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
}

/// Measured precision candidate on one device for [`DevicePolicy::choose_precision`].
#[derive(Debug, Clone)]
pub struct PrecisionCandidate {
    pub precision: String,
    pub ok: bool,
    pub total_ms: f64,
    pub cosine: f64,
    pub error: Option<String>,
}

impl BenchOutcome {
    pub fn split(&self) -> bool {
        self.text_device
            .as_ref()
            .is_some_and(|td| td.id != self.device.id)
    }
}

/// Device policy of `docs/v1-design.md` section 4.
pub struct DevicePolicy;

impl DevicePolicy {
    pub const MIN_COSINE: f64 = 0.999;
    /// Minimum cosine to the fp16 CPU reference for an embedding precision build (`fp16` / `int8`).
    pub const PRECISION_MIN_COSINE: f64 = 0.95;

    /// Devices to try, CPU always last.
    ///
    /// 0.4.6 C7a: on `auto`, includes NPU (if any) followed by every GPU in `gpus` (or the
    /// main backend's first GPU if `gpus` is empty), then CPU.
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
        // Sweep 8 S5-12 (recheck): OpenVINO without its CPU plugin lists no CPU; the list is
        // then what it has (possibly empty, which the caller reports) instead of a panic.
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

    /// 0.4.6 X3b: [`Self::allowed`] filtered by `inference.runtime` (`auto`, `openvino`, `ort`,
    /// `directml`).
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

    /// Devices the bench op measures: allowed ones plus every other GPU when there is more than one GPU.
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

    /// Resolves the embedding precision on a device given measured candidates and
    /// `inference.embeddingPrecision` (`"auto"` | `"fp16"` | `"int8"`).
    /// Returns `(chosen, fell_back)` where `fell_back` is true when a forced precision failed and
    /// another passing precision was picked instead. Pure.
    pub fn choose_precision<'a>(
        setting: &str,
        candidates: &'a [PrecisionCandidate],
    ) -> Option<(&'a PrecisionCandidate, bool)> {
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
        let best = candidates
            .iter()
            .filter(|c| c.ok)
            .min_by(|a, b| a.total_ms.total_cmp(&b.total_ms))?;
        Some((best, false))
    }

    /// Picks the best passing device outcome across primary and fallback models.
    pub fn choose<'a>(
        outcomes: &'a [BenchOutcome],
        primary: &str,
        fallback: &str,
    ) -> Option<&'a BenchOutcome> {
        let primary_failed_on_npu = outcomes
            .iter()
            .any(|o| o.model == primary && o.device.kind == DeviceKind::Npu && !o.ok)
            && !outcomes
                .iter()
                .any(|o| o.model == primary && o.device.kind == DeviceKind::Npu && o.ok);
        if primary_failed_on_npu
            && let Some(fb_npu) = outcomes
                .iter()
                .find(|o| o.model == fallback && o.device.kind == DeviceKind::Npu && o.ok)
        {
            return Some(fb_npu);
        }
        Self::best(outcomes.iter().filter(|o| o.model == primary && o.ok))
            .or_else(|| Self::best(outcomes.iter().filter(|o| o.model == fallback && o.ok)))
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
