// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! How long each AI model takes on the device it runs on: the totals the worker adds up from real
//! work, and what the agent shows of them.

use serde::{Deserialize, Serialize};

use crate::placement::DeviceId;
use crate::placement_plan::PlacementPlan;
use crate::usage::ProcMem;

pub const RUNS_SEARCH_TEXT: &str = "embedderText";

const PER_DOUBLING: f64 = 4.0;
const LAST_BUCKET: u8 = 79;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunTimes(Vec<(u8, u32)>);

impl RunTimes {
    pub fn add(&mut self, ms: f64) {
        let bucket = (ms.max(1.0).log2() * PER_DOUBLING).min(f64::from(LAST_BUCKET)) as u8;
        self.put(bucket, 1);
    }

    fn put(&mut self, bucket: u8, n: u32) {
        match self.0.binary_search_by_key(&bucket, |b| b.0) {
            Ok(i) => self.0[i].1 = self.0[i].1.saturating_add(n),
            Err(i) => self.0.insert(i, (bucket, n)),
        }
    }

    pub fn merge(&mut self, other: &Self) {
        for &(bucket, n) in &other.0 {
            self.put(bucket, n);
        }
    }

    pub fn since(&self, older: &Self) -> Self {
        let before = |b: u8| older.0.iter().find(|o| o.0 == b).map_or(0, |o| o.1);
        Self(
            self.0
                .iter()
                .map(|&(b, n)| (b, n.saturating_sub(before(b))))
                .filter(|&(_, n)| n > 0)
                .collect(),
        )
    }

    pub fn count(&self) -> u64 {
        self.0.iter().map(|&(_, n)| u64::from(n)).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn shrink(&mut self, divide_by: u32) {
        for b in &mut self.0 {
            b.1 = b.1.div_ceil(divide_by.max(1));
        }
    }

    pub fn quantile(&self, q: f64) -> Option<f64> {
        let want = self.count() as f64 * q;
        let mut seen = 0.0;
        for &(bucket, n) in &self.0 {
            let n = f64::from(n);
            if seen + n >= want {
                let inside = ((want - seen) / n).clamp(0.0, 1.0);
                return Some(((f64::from(bucket) + inside) / PER_DOUBLING).exp2());
            }
            seen += n;
        }
        None
    }

    pub fn median(&self) -> Option<f64> {
        self.quantile(0.5)
    }

    pub fn slow(&self) -> Option<f64> {
        self.quantile(0.9)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSetup {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    pub model_hash: String,
    pub device: DeviceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<String>,
    pub runtime: String,
    pub runtime_version: String,
    pub driver: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunTotals {
    pub count: u64,
    pub total_us: u64,
    pub first: u64,
    pub first_us: u64,
    pub failed: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub audio_ms: u64,
    pub times: RunTimes,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl RunTotals {
    pub fn add(&mut self, ms: f64, first: bool, audio_ms: u64) {
        let us = (ms * 1000.0).max(0.0) as u64;
        if first {
            self.first += 1;
            self.first_us += us;
        } else {
            self.count += 1;
            self.total_us += us;
            self.audio_ms += audio_ms;
            self.times.add(ms);
        }
    }

    pub fn since(&self, older: &Self) -> Self {
        Self {
            count: self.count.saturating_sub(older.count),
            total_us: self.total_us.saturating_sub(older.total_us),
            first: self.first.saturating_sub(older.first),
            first_us: self.first_us.saturating_sub(older.first_us),
            failed: self.failed.saturating_sub(older.failed),
            audio_ms: self.audio_ms.saturating_sub(older.audio_ms),
            times: self.times.since(&older.times),
        }
    }

    pub fn merge(&mut self, other: &Self) {
        self.count += other.count;
        self.total_us += other.total_us;
        self.first += other.first;
        self.first_us += other.first_us;
        self.failed += other.failed;
        self.audio_ms += other.audio_ms;
        self.times.merge(&other.times);
    }

    pub fn device_ms(&self) -> f64 {
        (self.total_us + self.first_us) as f64 / 1000.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRuns {
    pub setup: ModelSetup,
    pub totals: RunTotals,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelMeasurements {
    pub on: bool,
    pub window_seconds: f64,
    pub next_seconds: u64,
    pub other_program: bool,
    pub models: Vec<MeasuredModel>,
    pub devices: Vec<MeasuredDevice>,
    pub waiting_screens: i64,
    pub waiting_speech_seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_memory: Option<ProcMem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlacementPlan>,
    #[serde(default)]
    pub hardware: Vec<HardwareRow>,
    #[serde(default)]
    pub total_memory_mb: u32,
    #[serde(default)]
    pub worker_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_in_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareRow {
    pub device: DeviceId,
    pub name: String,
    pub state: HardwareState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_percent: Option<f64>,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HardwareState {
    #[default]
    Used,
    Off,
    SavesPower,
    Taken,
    AmdOff,
    AmdFault,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeasuredModel {
    pub setup: ModelSetup,
    pub runs: u64,
    pub median_ms: f64,
    pub slow_ms: f64,
    pub average_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms_per_audio_second: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_program_factor: Option<f64>,
    pub done_per_minute: f64,
    pub wanted_per_minute: f64,
    pub failures: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeasuredDevice {
    pub device: DeviceId,
    pub models_percent: f64,
    pub wanted_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub others_percent: Option<f64>,
}

impl ModelMeasurements {
    pub fn summary(&self) -> String {
        let mut out: Vec<String> = self
            .models
            .iter()
            .map(|m| {
                let times = if m.runs == 0 {
                    "no time yet".to_string()
                } else {
                    format!("median {:.0} ms, slow {:.0} ms", m.median_ms, m.slow_ms)
                };
                format!(
                    "{} {} {} {times}, {} runs, {:.1}/min of {:.1}/min wanted{}{}{}",
                    m.setup.model,
                    m.setup.device,
                    m.setup.precision.as_deref().unwrap_or("-"),
                    m.runs,
                    m.done_per_minute,
                    m.wanted_per_minute,
                    m.ms_per_audio_second.map_or(String::new(), |v| format!(", {v:.0} ms per second of sound")),
                    m.other_program_factor.map_or(String::new(), |v| format!(", x{v:.2} next to a game")),
                    if m.failures > 0 { format!(", {} failed", m.failures) } else { String::new() },
                )
            })
            .collect();
        let part = |v: Option<f64>| v.map_or("?".to_string(), |v| format!("{v:.0}"));
        out.extend(self.devices.iter().map(|d| {
            format!(
                "{} models {:.0} % of {:.0} % wanted, BetterRecall {} %, others {} %",
                d.device,
                d.models_percent,
                d.wanted_percent,
                part(d.own_percent),
                part(d.others_percent),
            )
        }));
        out.push(format!(
            "waiting {} screens, {:.0} s speech",
            self.waiting_screens, self.waiting_speech_seconds
        ));
        if let Some(m) = &self.worker_memory {
            out.push(format!("worker {}", m.short()));
        }
        format!(
            "measured over {:.0} s: {}; next in {} s",
            self.window_seconds,
            out.join("; "),
            self.next_seconds
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_give_the_median_and_leave_the_first_run_out() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step C): the first run after a load can take 30 times as long, so it must not move the median; the median and the slow tenth stay within one step (19 %) of the real values");
        let mut t = RunTotals::default();
        t.add(30_000.0, true, 0);
        for ms in 0..90 {
            t.add(800.0 + f64::from(ms), false, 0);
        }
        for _ in 0..10 {
            t.add(5_000.0, false, 0);
        }
        assert_eq!((t.count, t.first), (100, 1));
        let near = |got: Option<f64>, real: f64| (got.unwrap() / real - 1.0).abs() < 0.19;
        assert!(near(t.times.median(), 850.0), "{:?}", t.times.median());
        assert!(near(t.times.quantile(0.95), 5_000.0), "{:?}", t.times.quantile(0.95));

        let before = t.clone();
        t.add(100.0, false, 0);
        let new = t.since(&before);
        assert_eq!((new.count, new.first, new.times.count()), (1, 0, 1));
    }
}
