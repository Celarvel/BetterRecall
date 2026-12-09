// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! CPU threads for background AI work (0.4.5, `inference.cpuThreads`).

use serde::{Deserialize, Serialize};

use crate::json::dotnet_float;

pub const CPU_THREADS_MAX: i32 = 64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuThreadsRun {
    pub threads: i32,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuThreadsBench {
    pub logical: i32,
    pub runs: Vec<CpuThreadsRun>,
    pub recommended: i32,
}

impl CpuThreadsBench {
    pub const WITHIN: f64 = 1.10;

    pub fn candidates(logical: usize) -> Vec<usize> {
        let mut v: Vec<usize> = [2, 4, logical / 2, logical.saturating_sub(1)]
            .into_iter()
            .filter(|&n| (1..=logical).contains(&n))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    pub fn recommend(runs: &[(usize, f64)], logical: usize) -> Option<usize> {
        let valid: Vec<(usize, f64)> = runs
            .iter()
            .copied()
            .filter(|&(n, ms)| (1..=logical).contains(&n) && ms.is_finite() && ms > 0.0)
            .collect();
        let fastest = valid.iter().map(|&(_, ms)| ms).min_by(f64::total_cmp)?;
        let fewest = valid
            .iter()
            .filter(|&&(_, ms)| ms <= fastest * Self::WITHIN)
            .map(|&(n, _)| n)
            .min()?;
        Some(fewest.min((logical / 2).max(1)))
    }

    pub fn from_runs(runs: &[(usize, f64)], logical: usize) -> Option<Self> {
        let recommended = Self::recommend(runs, logical)?;
        Some(Self {
            logical: logical as i32,
            runs: runs
                .iter()
                .map(|&(n, ms)| CpuThreadsRun {
                    threads: n as i32,
                    ms: (ms * 10.0).round() / 10.0,
                })
                .collect(),
            recommended: recommended as i32,
        })
    }

    pub fn recommended_for(&self, logical: usize) -> Option<usize> {
        let r = usize::try_from(self.recommended).ok()?;
        (self.logical as usize == logical && (1..=logical).contains(&r)).then_some(r)
    }
}
