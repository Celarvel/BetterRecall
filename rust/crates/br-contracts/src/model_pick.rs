// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! One pick rule for every model kind: the most accurate runnable candidate that meets the
//! kind's speed target, else the fastest; caps and user values limit it. Plus the cached pick.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const KIND_EMBEDDER: &str = "embedder";
pub const KIND_NSFW: &str = "nsfw";
pub const KIND_OCR: &str = "ocr";
pub const KIND_WHISPER: &str = "whisper";
pub const KIND_NER: &str = "ner";

pub const EMBEDDER_DUTY: f64 = 0.20;
pub const NPU_KEEP_UP_DUTY: f64 = 1.0;
pub const NSFW_DUTY: f64 = 0.10;
pub const OCR_DUTY: f64 = 0.20;
pub const WHISPER_RTF: f64 = 0.5;
pub const NER_MS: f64 = 150.0;

pub const WORKER_SHARE_LITE_MB: f64 = 3072.0;

pub const HEADROOM_MIN_MB: f64 = 1536.0;
pub const HEADROOM_SHARE: f64 = 0.15;
pub const MAX_CHAR_ERROR: f64 = 0.10;

#[derive(Debug, Clone, PartialEq)]
pub struct PickCandidate {
    pub class: String,
    pub precision: Option<String>,
    pub device: String,
    pub class_rank: i32,
    pub cost: f64,
    pub mem_mb: Option<f64>,
    pub ok: bool,
    pub headroom_ok: bool,
    pub capped: bool,
}

impl PickCandidate {
    pub fn runnable(&self) -> bool {
        self.ok && self.headroom_ok && !self.capped && self.cost > 0.0
    }

    pub fn accuracy(&self) -> i32 {
        self.class_rank * 10 + precision_rank(self.precision.as_deref())
    }
}

pub fn precision_rank(precision: Option<&str>) -> i32 {
    match precision.map(str::trim) {
        Some("int8") => 1,
        _ => 2,
    }
}

pub fn pick(cands: &[PickCandidate], target: f64) -> Option<usize> {
    let runnable = || cands.iter().enumerate().filter(|(_, c)| c.runnable());
    let best_meeting = runnable()
        .filter(|(_, c)| c.cost <= target)
        .max_by(|a, b| {
            a.1.accuracy()
                .cmp(&b.1.accuracy())
                .then_with(|| b.1.cost.total_cmp(&a.1.cost))
        })
        .map(|(i, _)| i);
    best_meeting.or_else(|| {
        runnable()
            .min_by(|a, b| a.1.cost.total_cmp(&b.1.cost))
            .map(|(i, _)| i)
    })
}

pub fn worker_share_for(lite_edition: bool, total_ram_mb: f64) -> f64 {
    let machine = crate::hw_balance::ram_budget_mb(total_ram_mb);
    if lite_edition {
        machine.min(WORKER_SHARE_LITE_MB)
    } else {
        machine
    }
}

pub fn worker_share_mb(lite_edition: bool) -> f64 {
    worker_share_for(lite_edition, crate::hw_balance::total_ram_mb())
}

pub fn over_budget(mem_mb: Option<f64>, budget_mb: f64) -> bool {
    mem_mb.is_some_and(|m| m > budget_mb)
}

pub fn pick_in_budget(cands: &[PickCandidate], target: f64, budget_mb: f64) -> Option<usize> {
    let fits: Vec<PickCandidate> = cands
        .iter()
        .map(|c| PickCandidate {
            headroom_ok: c.headroom_ok && !over_budget(c.mem_mb, budget_mb),
            ..c.clone()
        })
        .collect();
    pick(&fits, target).or_else(|| {
        cands
            .iter()
            .enumerate()
            .filter(|(_, c)| c.runnable())
            .min_by(|a, b| {
                let m = |c: &PickCandidate| c.mem_mb.unwrap_or(f64::MAX);
                m(a.1)
                    .total_cmp(&m(b.1))
                    .then_with(|| a.1.cost.total_cmp(&b.1.cost))
            })
            .map(|(i, _)| i)
    })
}

pub fn meets_target(cost: f64, target: f64) -> bool {
    cost > 0.0 && cost <= target
}

pub fn headroom_ok(available_mb: f64, total_mb: f64) -> bool {
    if available_mb <= 0.0 || total_mb <= 0.0 {
        return true;
    }
    available_mb >= HEADROOM_MIN_MB.max(total_mb * HEADROOM_SHARE)
}

pub fn captured_monitors(attached: &[i32], chosen: &[i32]) -> i32 {
    let all = (attached.len() as i32).max(1);
    if chosen.is_empty() {
        return all;
    }
    let mut distinct: Vec<i32> = chosen.to_vec();
    distinct.sort_unstable();
    distinct.dedup();
    let n = if attached.is_empty() {
        distinct.len()
    } else {
        distinct.iter().filter(|i| attached.contains(i)).count()
    };
    (n as i32).max(1)
}

pub fn keyframes_per_second(monitors: i32, interval_ms: i32) -> f64 {
    f64::from(monitors.max(1)) * 0.3 / (f64::from(interval_ms.max(1)) / 1000.0)
}

pub fn duty_target_ms(duty: f64, keyframes_per_second: f64) -> f64 {
    if keyframes_per_second <= 0.0 {
        f64::INFINITY
    } else {
        duty * 1000.0 / keyframes_per_second
    }
}

pub fn char_error_rate(expected: &str, got: &str) -> f64 {
    let norm = |s: &str| -> Vec<char> {
        s.split_whitespace()
            .flat_map(|w| w.chars())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let a = norm(expected);
    let b = norm(got);
    if a.is_empty() {
        return if b.is_empty() { 0.0 } else { 1.0 };
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    (prev[b.len()] as f64 / a.len() as f64).min(1.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PickSource {
    Auto,
    User,
    Cap,
}

impl PickSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::User => "user",
            Self::Cap => "cap",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickKey {
    pub runtime: String,
    pub runtime_version: String,
    pub npu_driver: String,
    pub model_hash: String,
    pub devices: String,
    pub ram_mb: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPick {
    pub kind: String,
    pub class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<String>,
    pub device: String,
    pub ms_or_rtf: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_mb: Option<f64>,
    pub meets_target: bool,
    pub key: PickKey,
    #[serde(default)]
    pub measured_utc: String,
}

impl ModelPick {
    pub fn of(kind: &str, c: &PickCandidate, target: f64, key: PickKey, measured_utc: String) -> Self {
        Self {
            kind: kind.to_string(),
            class: c.class.clone(),
            precision: c.precision.clone(),
            device: c.device.clone(),
            ms_or_rtf: c.cost,
            mem_mb: c.mem_mb,
            meets_target: meets_target(c.cost, target),
            key,
            measured_utc,
        }
    }

    pub fn diag_line(&self, source: PickSource) -> String {
        format!(
            "diag pick {}: {} {} {} {} {} ({})",
            self.kind,
            self.class,
            self.precision.as_deref().unwrap_or("-"),
            self.device,
            self.ms_or_rtf,
            self.mem_mb.map_or("-".to_string(), |m| m.to_string()),
            source.as_str()
        )
    }
}

pub fn read_pick(path: &Path, kind: &str, key: &PickKey) -> Option<ModelPick> {
    let bytes = std::fs::read(path).ok()?;
    let p: ModelPick = serde_json::from_slice(&bytes).ok()?;
    (p.kind == kind && p.key == *key).then_some(p)
}

pub fn read_pick_of_kind(path: &Path, kind: &str) -> Option<ModelPick> {
    let bytes = std::fs::read(path).ok()?;
    let p: ModelPick = serde_json::from_slice(&bytes).ok()?;
    (p.kind == kind).then_some(p)
}

pub fn read_pick_of_part(path: &Path, kind: &str, key: &PickKey, part_hash: &dyn Fn(&ModelPick) -> Option<String>) -> Option<ModelPick> {
    let p = read_pick_of_kind(path, kind)?;
    let mut want = key.clone();
    want.model_hash = p.key.model_hash.clone();
    let part = part_hash(&p)?;
    (p.key == want && p.key.model_hash.split('+').any(|h| h == part)).then_some(p)
}

pub fn write_pick(path: &Path, p: &ModelPick) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    let bytes = serde_json::to_vec_pretty(p).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}
