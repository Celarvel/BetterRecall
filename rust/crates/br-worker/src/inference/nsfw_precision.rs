// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Precision selection and `cache\nsfw.json` cache for Celarvel NSFW Filter 1.0 (X1c).

use std::path::{Path, PathBuf};

use br_contracts::NsfwBenchRow;
use serde::{Deserialize, Serialize};

use crate::inference::DeviceKind;

pub const NSFW_BUDGET_MS: f64 = 60.0;

pub const NSFW_MAX_RUN_MS: f64 = 5000.0;

pub fn order(setting: &str, kind: DeviceKind) -> Vec<&'static str> {
    // PRIVACY: int8 answers about 0 for every picture on the NPU. Until that is understood only fp16 runs there,
    //  whatever a setting or a stored choice says; without its file the filter runs on another device.
    if kind == DeviceKind::Npu {
        return vec![br_contracts::nsfw::NPU_PRECISION];
    }
    match setting.trim().to_ascii_lowercase().as_str() {
        "fp32" => vec!["fp32", "fp16", "int8"],
        "fp16" => vec!["fp16", "fp32", "int8"],
        "int8" => vec!["int8", "fp32", "fp16"],
        _ => match kind {
            DeviceKind::Cpu => vec!["fp32", "int8", "fp16"],
            _ => vec!["fp16", "fp32", "int8"],
        },
    }
}

pub fn tolerance(precision: &str) -> Option<f64> {
    match precision {
        "fp16" => Some(0.01),
        "int8" => Some(0.15),
        _ => None,
    }
}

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

pub const EXPERIMENTAL_FP32_TOLERANCE: f64 = 0.01;

// PRIVACY: Experimental providers must fail closed when no FP32 CPU reference is available;
//  accepting unverified scores could silently disable NSFW filtering on explicit captures.
pub fn within_tolerance_for(
    experimental: bool,
    precision: &str,
    score: (f64, f64),
    fp32_ref: Option<(f64, f64)>,
) -> (bool, Option<f64>) {
    if !experimental {
        return within_tolerance(precision, score, fp32_ref);
    }
    let Some((ref_n, ref_b)) = fp32_ref else {
        return (false, None);
    };
    let diff = (score.0 - ref_n).abs().max((score.1 - ref_b).abs());
    let tol = tolerance(precision).unwrap_or(EXPERIMENTAL_FP32_TOLERANCE);
    (diff <= tol, Some(diff))
}

#[derive(Debug, Clone)]
pub struct PrecisionEval {
    pub precision: String,
    pub ok: bool,
    pub ms: f64,
    pub diff: Option<f64>,
    pub error: Option<String>,
    pub mem_mb: Option<f64>,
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

pub fn pick_device_in_budget(
    per_device: &[(DeviceKind, Vec<PrecisionEval>)],
    budget_mb: f64,
) -> Option<(usize, usize)> {
    use br_contracts::model_pick::over_budget;
    for (i, (kind, evals)) in per_device.iter().enumerate() {
        let fits: Vec<usize> = evals
            .iter()
            .enumerate()
            .filter(|(_, e)| e.ok && !over_budget(e.mem_mb, budget_mb))
            .map(|(j, _)| j)
            .collect();
        let Some(&first) = fits.first() else {
            continue;
        };
        let subset: Vec<PrecisionEval> = fits.iter().map(|&j| evals[j].clone()).collect();
        let j = pick_auto(&subset, *kind)
            .and_then(|w| fits.iter().copied().find(|&j| evals[j].precision == w.precision))
            .unwrap_or(first);
        return Some((i, j));
    }
    per_device
        .iter()
        .enumerate()
        .flat_map(|(i, (_, evals))| evals.iter().enumerate().map(move |(j, e)| (i, j, e)))
        .filter(|(_, _, e)| e.ok)
        .min_by(|a, b| {
            a.2.mem_mb
                .unwrap_or(f64::MAX)
                .total_cmp(&b.2.mem_mb.unwrap_or(f64::MAX))
                .then_with(|| a.2.ms.total_cmp(&b.2.ms))
        })
        .map(|(i, j, _)| (i, j))
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_mb: Option<f64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick: Option<br_contracts::model_pick::ModelPick>,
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
            mem_mb: None,
        }
    }

    fn with_mem(p: &str, ms: f64, mem: f64) -> PrecisionEval {
        PrecisionEval {
            mem_mb: Some(mem),
            ..eval(p, true, ms)
        }
    }

    #[test]
    fn memory_budget_skips_a_device_whose_rows_are_all_over() {
        let _why = br_testwhy::why!("documented: NSFW picker enforces edition memory budget (2,200 MB Full, 600 MB Lite) and skips devices over budget (a7b4381, agents.md 3.3)");
        let per_device = vec![
            (DeviceKind::Npu, vec![with_mem("fp16", 20.0, 900.0), with_mem("int8", 10.0, 800.0)]),
            (DeviceKind::Cpu, vec![with_mem("fp32", 50.0, 300.0), with_mem("int8", 30.0, 200.0)]),
        ];
        assert_eq!(Some((1, 0)), pick_device_in_budget(&per_device, 600.0));
        assert_eq!(Some((0, 0)), pick_device_in_budget(&per_device, 2_200.0));
    }

    #[test]
    fn memory_budget_picks_the_smallest_row_when_every_row_is_over() {
        let _why = br_testwhy::why!("documented: when every NSFW precision exceeds the memory budget, picker selects the smallest runnable build (a7b4381, agents.md 3.3)");
        let per_device = vec![
            (DeviceKind::Gpu, vec![with_mem("fp16", 20.0, 900.0)]),
            (DeviceKind::Cpu, vec![with_mem("fp32", 50.0, 800.0), with_mem("int8", 30.0, 700.0)]),
        ];
        assert_eq!(Some((1, 1)), pick_device_in_budget(&per_device, 600.0));
    }

    #[test]
    fn memory_budget_within_a_device_drops_the_rows_over_it() {
        let _why = br_testwhy::why!("documented: within a device, NSFW rows exceeding the memory budget are dropped before auto precision selection (a7b4381, agents.md 3.3)");
        let per_device = vec![(
            DeviceKind::Npu,
            vec![with_mem("fp16", 20.0, 700.0), with_mem("fp32", 30.0, 900.0), with_mem("int8", 10.0, 400.0)],
        )];
        assert_eq!(Some((0, 2)), pick_device_in_budget(&per_device, 600.0));
    }

    #[test]
    fn auto_prefers_fp16_on_npu_when_under_budget() {
        let _why = br_testwhy::why!("documented: privacy.nsfwPrecision auto prefers fp16 on NPU/GPU and fp32 on CPU when latency is within 60 ms budget (agents.md 3.3)");
        let cands = vec![eval("fp32", true, 30.0), eval("fp16", true, 45.0), eval("int8", true, 12.0)];
        let picked = pick_auto(&cands, DeviceKind::Npu).unwrap();
        assert_eq!("fp16", picked.precision);

        let picked_cpu = pick_auto(&cands, DeviceKind::Cpu).unwrap();
        assert_eq!("fp32", picked_cpu.precision);
    }

    #[test]
    fn auto_falls_back_to_fastest_when_all_over_budget() {
        let _why = br_testwhy::why!("documented: privacy.nsfwPrecision auto picks the fastest precision when every candidate exceeds the 60 ms latency budget (agents.md 3.3)");
        let cands = vec![eval("fp32", true, 220.0), eval("fp16", true, 140.0), eval("int8", true, 75.0)];
        let picked = pick_auto(&cands, DeviceKind::Gpu).unwrap();
        assert_eq!("int8", picked.precision);
    }

    #[test]
    fn explicit_int8_kept() {
        let _why = br_testwhy::why!("documented: explicit privacy.nsfwPrecision=int8 orders int8 before fp32 and fp16 fallbacks (agents.md 3.3)");
        assert_eq!(vec!["int8", "fp32", "fp16"], order("int8", DeviceKind::Cpu));
    }

    #[test]
    fn only_fp16_runs_on_the_npu() {
        let _why = br_testwhy::why!("2026-12-29: the int8 filter scored about 0 on the NPU for pictures the CPU blocks, and the check with the pattern picture let it pass; only fp16 is offered there");
        for setting in ["auto", "int8", "fp16", "fp32"] {
            assert_eq!(vec!["fp16"], order(setting, DeviceKind::Npu), "{setting}");
        }
    }

    #[test]
    fn explicit_fp16_falls_back_when_absent() {
        let _why = br_testwhy::why!("documented: explicit privacy.nsfwPrecision=fp16 orders fp16 before fp32 and int8 fallbacks (agents.md 3.3)");
        assert_eq!(vec!["fp16", "fp32", "int8"], order("fp16", DeviceKind::Cpu));
    }
}
