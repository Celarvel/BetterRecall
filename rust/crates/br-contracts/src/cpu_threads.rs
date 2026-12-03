// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! CPU threads for background AI work (0.4.5, `inference.cpuThreads`). The benchmark times CPU
//! embedding at a few thread counts on a CPU without efficiency cores and keeps the fewest threads
//! that are about as fast as the most. Pure; the worker measures and applies, the agent stores the
//! result in `bench.json`.

use serde::{Deserialize, Serialize};

use crate::json::dotnet_float;

/// Highest `inference.cpuThreads` value; 0 is Auto. The worker also caps a value at the logical
/// processors of the PC.
pub const CPU_THREADS_MAX: i32 = 64;

/// One timed thread count.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuThreadsRun {
    pub threads: i32,
    /// Median CPU embedding time.
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub ms: f64,
}

/// Result of the CPU thread benchmark (worker op `benchThreads`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuThreadsBench {
    /// Logical processors when it ran; a different count makes the result stale.
    pub logical: i32,
    pub runs: Vec<CpuThreadsRun>,
    /// What Auto uses on this CPU.
    pub recommended: i32,
}

impl CpuThreadsBench {
    /// A count is as fast as the fastest when its time is at most 10% above it.
    pub const WITHIN: f64 = 1.10;

    /// Thread counts to time: 2, 4, half the logical processors and all but one, each within
    /// 1..=`logical`, ascending, without repeats.
    pub fn candidates(logical: usize) -> Vec<usize> {
        let mut v: Vec<usize> = [2, 4, logical / 2, logical.saturating_sub(1)]
            .into_iter()
            .filter(|&n| (1..=logical).contains(&n))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// The fewest threads whose time is within [`Self::WITHIN`] of the fastest, capped at half the
    /// logical processors (at least 1). Runs with a count outside 1..=`logical` or a time that is
    /// not a positive number are ignored; `None` when nothing is left.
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

    /// Builds the stored result from timed runs; `None` when [`Self::recommend`] finds nothing.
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

    /// The recommendation, when it was measured on a CPU with `logical` processors.
    pub fn recommended_for(&self, logical: usize) -> Option<usize> {
        let r = usize::try_from(self.recommended).ok()?;
        (self.logical as usize == logical && (1..=logical).contains(&r)).then_some(r)
    }
}
