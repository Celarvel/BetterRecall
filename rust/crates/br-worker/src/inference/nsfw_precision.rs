// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Precision selection and `cache\nsfw.json` cache for Celarvel NSFW Filter 1.0 (X1c).

use std::path::{Path, PathBuf};

use br_contracts::NsfwBenchRow;
use serde::{Deserialize, Serialize};

use crate::inference::DeviceKind;

/// Target median latency per frame for `auto` precision selection (gate G4, finetune 18.8).
pub const NSFW_BUDGET_MS: f64 = 60.0;

/// Cap per timed run during the NSFW precision probe; slower runs count as failed.
pub const NSFW_MAX_RUN_MS: f64 = 5000.0;

/// Precision try order for `privacy.nsfwPrecision` on `kind`.
pub fn order(setting: &str, kind: DeviceKind) -> Vec<&'static str> {
    match setting.trim().to_ascii_lowercase().as_str() {
        "fp32" => vec!["fp32", "fp16", "int8"],
        "fp16" => vec!["fp16", "fp32", "int8"],
        "int8" => vec!["int8", "fp32", "fp16"],
        _ => match kind {
            DeviceKind::Cpu => vec!["fp32", "int8", "fp16"],
            DeviceKind::Npu | DeviceKind::Gpu => vec!["fp16", "fp32", "int8"],
        },
    }
}

/// Allowed frame-score drift against the fp32 CPU reference (`|dnsfw|, |dborder|`).
pub fn tolerance(precision: &str) -> Option<f64> {
    match precision {
        "fp16" => Some(0.01),
        "int8" => Some(0.15),
        _ => None,
    }
}

/// Checks `score` against `fp32_ref` when present. Returns `(accepted, max_diff)`.
pub fn within_tolerance(
    precision: &str,
    score: (f64, f64),
    fp32_ref: Option<(f64, f64)>,
) -> (bool, Option<f64>) {
    let Some((ref_n, ref_b)) = fp32_ref else {
        return (true, None);
    };
    let diff = (score.0 - ref_n).abs().max((score.1 - ref_b).abs());
    match tolerance(precision) {
        Some(tol) => (diff <= tol, Some(diff)),
        None => (true, Some(diff)),
    }
}

/// Evaluation outcome of one precision build on one device.
#[derive(Debug, Clone)]
pub struct PrecisionEval {
    pub precision: String,
    pub ok: bool,
    pub ms: f64,
    pub diff: Option<f64>,
    pub error: Option<String>,
}

fn accuracy_rank(precision: &str) -> u8 {
    match precision {
        "fp32" | "fp16" => 2,
        "int8" => 1,
        _ => 0,
    }
}

fn device_tie_rank(precision: &str, kind: DeviceKind) -> u8 {
    match (kind, precision) {
        (DeviceKind::Cpu, "fp32") => 2,
        (DeviceKind::Cpu, "fp16") => 1,
        (_, "fp16") => 2,
        (_, "fp32") => 1,
        _ => 0,
    }
}

/// Automatic CNN precision rule (X-Q4):
/// Most accurate passing build with `ms <= NSFW_BUDGET_MS` (fp16 before fp32 on accelerators
/// for memory; fp32 before fp16 on CPU); otherwise the fastest passing build.
pub fn pick_auto(candidates: &[PrecisionEval], kind: DeviceKind) -> Option<&PrecisionEval> {
    let passing: Vec<&PrecisionEval> = candidates
        .iter()
        .filter(|c| c.ok && c.ms.is_finite() && c.ms <= NSFW_MAX_RUN_MS)
        .collect();
    if passing.is_empty() {
        return None;
    }
    let under_budget: Vec<&PrecisionEval> = passing
        .iter()
        .copied()
        .filter(|c| c.ms <= NSFW_BUDGET_MS)
        .collect();
    if !under_budget.is_empty() {
        return under_budget.into_iter().max_by(|a, b| {
            accuracy_rank(&a.precision)
                .cmp(&accuracy_rank(&b.precision))
                .then_with(|| {
                    device_tie_rank(&a.precision, kind).cmp(&device_tie_rank(&b.precision, kind))
                })
                .then_with(|| b.ms.total_cmp(&a.ms))
        });
    }
    passing.into_iter().min_by(|a, b| {
        a.ms.total_cmp(&b.ms)
            .then_with(|| accuracy_rank(&b.precision).cmp(&accuracy_rank(&a.precision)))
    })
}

/// Cache key of `cache\nsfw.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NsfwCacheKey {
    pub runtime: String,
    pub runtime_version: String,
    pub npu_driver: String,
    pub model_hash: String,
    pub setting: String,
}

impl NsfwCacheKey {
    pub fn setting_of(device: &str, adapter: &str, precision: &str) -> String {
        format!("{}|{}|{}", device.trim(), adapter.trim(), precision.trim())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NsfwChosen {
    pub device_id: String,
    pub ep: String,
    pub precision: String,
    pub ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NsfwCacheFile {
    #[serde(default)]
    pub key: Option<NsfwCacheKey>,
    #[serde(default)]
    pub chosen: Option<NsfwChosen>,
    #[serde(default)]
    pub rows: Vec<NsfwBenchRow>,
    #[serde(default)]
    pub written_utc: String,
}

pub struct NsfwCache;

impl NsfwCache {
    pub fn read(path: &Path, key: &NsfwCacheKey) -> Option<NsfwCacheFile> {
        let bytes = std::fs::read(path).ok()?;
        let f: NsfwCacheFile = serde_json::from_slice(&bytes).ok()?;
        let f_key = f.key.as_ref()?;
        f.chosen.as_ref()?;
        if f_key == key { Some(f) } else { None }
    }

    pub fn write(path: &Path, f: &NsfwCacheFile) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = PathBuf::from(format!("{}.tmp", path.display()));
        let bytes = serde_json::to_vec_pretty(f).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(p: &str, ok: bool, ms: f64) -> PrecisionEval {
        PrecisionEval {
            precision: p.into(),
            ok,
            ms,
            diff: Some(0.0),
            error: None,
        }
    }

    #[test]
    fn auto_prefers_fp16_on_npu_when_under_budget() {
        let cands = vec![eval("fp32", true, 30.0), eval("fp16", true, 45.0), eval("int8", true, 12.0)];
        let picked = pick_auto(&cands, DeviceKind::Npu).unwrap();
        assert_eq!("fp16", picked.precision);

        let picked_cpu = pick_auto(&cands, DeviceKind::Cpu).unwrap();
        assert_eq!("fp32", picked_cpu.precision);
    }

    #[test]
    fn auto_falls_back_to_fastest_when_all_over_budget() {
        let cands = vec![eval("fp32", true, 220.0), eval("fp16", true, 140.0), eval("int8", true, 75.0)];
        let picked = pick_auto(&cands, DeviceKind::Gpu).unwrap();
        assert_eq!("int8", picked.precision);
    }

    #[test]
    fn explicit_int8_kept() {
        assert_eq!(vec!["int8", "fp32", "fp16"], order("int8", DeviceKind::Npu));
    }

    #[test]
    fn explicit_fp16_falls_back_when_absent() {
        assert_eq!(vec!["fp16", "fp32", "int8"], order("fp16", DeviceKind::Cpu));
    }
}
