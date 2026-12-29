// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::path::{Path, PathBuf};

use br_contracts::atomic_file::write_unsynced;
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
            "v2|{}|{}|{}|{}",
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCacheFile {
    #[serde(default)]
    pub key: Option<DeviceCacheKey>,
    #[serde(default)]
    pub chosen: Option<DeviceChoice>,
    #[serde(default)]
    pub written_utc: String,
}

pub struct DeviceCache;

impl DeviceCache {
    pub fn read(path: &Path, key: &DeviceCacheKey) -> Option<DeviceCacheFile> {
        let f: DeviceCacheFile = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        let same = f.key.as_ref().is_some_and(|k| {
            k.model_hash == key.model_hash
                && k.runtime == key.runtime
                && k.runtime_version == key.runtime_version
                && k.npu_driver == key.npu_driver
        });
        (same && f.chosen.is_some()).then_some(f)
    }

    pub fn write(path: &Path, f: &DeviceCacheFile) -> std::io::Result<()> {
        write_unsynced(path, &serde_json::to_vec_pretty(f).map_err(std::io::Error::other)?)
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

pub struct DevicePolicy;

impl DevicePolicy {
    pub const MIN_COSINE: f64 = 0.999;
    pub const PRECISION_MIN_COSINE: f64 = 0.95;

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

    pub fn accept(cosine: f64, output_has_nan: bool) -> bool {
        !output_has_nan && !cosine.is_nan() && cosine >= Self::MIN_COSINE
    }

    pub fn accept_precision(cosine: f64, output_has_nan: bool) -> bool {
        !output_has_nan && !cosine.is_nan() && cosine >= Self::PRECISION_MIN_COSINE
    }
}
