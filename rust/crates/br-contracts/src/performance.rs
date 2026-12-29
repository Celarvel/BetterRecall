// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Performance modes, mode budgets, effective layer, source tracking, and daily storage scaling.

use serde_json::Value;

use crate::settings::{PerformanceSettings, Settings};

pub const PERF_MODES: [&str; 6] = [
    "throttled",
    "low",
    "normal",
    "high",
    "highest",
    "fullSteam",
];

pub const MODE_KEYS: &[&str] = &[
    "capture.intervalMs",
    "capture.dhashThreshold",
    "capture.dirtyMinPercent",
    "capture.maxWidth",
    "keyframes.quality",
    "keyframes.thumbCacheMb",
    "replay.fps",
    "replay.bitrateKbps",
    "replay.scalePercent",
    "replay.sampleSeconds",
    "ocr.precision",
    "inference.idleExitS",
    "inference.cpuThreads",
    "governance.deferCpuPercent",
    "governance.deferGpuPercent",
    "governance.ecoQos",
    "performance.limitNpu",
    "performance.limitGraphics",
    "performance.limitCpu",
    "performance.limitMemoryMb",
];

pub const LIMIT_KEYS: &[&str] = &[
    "performance.limitNpu",
    "performance.limitGraphics",
    "performance.limitCpu",
    "performance.limitMemoryMb",
];

pub const LIMIT_PERCENT_MIN: i32 = 10;
pub const LIMIT_PERCENT_MAX: i32 = 100;
pub const LIMIT_MEMORY_MIN_MB: i32 = 600;
pub const LIMIT_MEMORY_MAX_MB: i32 = 1_048_576;
pub const DEVICE_LIST_MAX: usize = 16;

pub fn own_limit(p: &PerformanceSettings, key: &str) -> i32 {
    match key {
        "performance.limitNpu" => p.limit_npu,
        "performance.limitGraphics" => p.limit_graphics,
        "performance.limitCpu" => p.limit_cpu,
        "performance.limitMemoryMb" => p.limit_memory_mb,
        _ => 0,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PerfMode {
    Throttled,
    Low,
    #[default]
    Normal,
    High,
    Highest,
    FullSteam,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HwCheckVerdict {
    pub weak: bool,
    pub share: f64,
    pub device: String,
    pub model: String,
    pub image_ms: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentUse {
    pub captures: i64,
    pub keyframe_bytes: i64,
    pub hours_covered: f64,
}

pub const QUALITY_FACTOR: &[(i32, f64)] = &[
    (10, 0.15),
    (50, 0.45),
    (65, 0.70),
    (75, 1.00),
    (80, 1.25),
    (85, 1.65),
    (90, 2.30),
    (100, 3.50),
];

pub fn quality_factor(quality: i32) -> f64 {
    let q = quality.clamp(10, 100);
    for w in QUALITY_FACTOR.windows(2) {
        let (q0, f0) = w[0];
        let (q1, f1) = w[1];
        if q <= q1 {
            let t = f64::from(q - q0) / f64::from((q1 - q0).max(1));
            return f0 + t * (f1 - f0);
        }
    }
    QUALITY_FACTOR.last().map_or(1.0, |p| p.1)
}

pub fn estimate_per_day(recent: &RecentUse, current: &Settings, target: PerfMode) -> Option<u64> {
    let mut wanted = current.clone();
    wanted.performance.mode = target.as_str().to_string();
    apply(&mut wanted, &PerfContext::default());
    estimate_for(recent, current, &wanted)
}

pub fn estimate_for(recent: &RecentUse, current: &Settings, wanted: &Settings) -> Option<u64> {
    if recent.hours_covered < 1.0 || recent.captures <= 0 || recent.keyframe_bytes < 0 {
        return None;
    }
    let w_c = f64::from(current.capture.max_width.max(1));
    let w_t = f64::from(wanted.capture.max_width.max(1));
    let size_ratio =
        (w_t / w_c).powi(2) * (quality_factor(wanted.keyframes.quality) / quality_factor(current.keyframes.quality).max(0.01));
    let int_c = f64::from(current.capture.interval_ms.max(1));
    let int_t = f64::from(wanted.capture.interval_ms.max(1));
    let timer_share = if current.capture.event_triggers { 0.65 } else { 1.0 };
    let interval_ratio = (1.0 - timer_share) + timer_share * (int_c / int_t);
    let bytes_per_capture = recent.keyframe_bytes as f64 / recent.captures as f64;
    let captures_per_day = recent.captures as f64 * (24.0 / recent.hours_covered);
    let est = bytes_per_capture * size_ratio * captures_per_day * interval_ratio;
    Some(est.max(0.0).round() as u64)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Notice {
    None,
    Grey,
    Yellow,
    Red,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum WorkerPriority {
    Idle,
    #[default]
    BelowNormal,
    Normal,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ThreadsRule {
    One,
    AutoHalf,
    #[default]
    Auto,
    AutoDouble,
    HalfLogical,
    AllButOne,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum WhisperRule {
    Base,
    Small,
    #[default]
    Uncapped,
}

impl PerfMode {
    pub const ALL: [Self; 6] = [
        Self::Throttled,
        Self::Low,
        Self::Normal,
        Self::High,
        Self::Highest,
        Self::FullSteam,
    ];

    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "throttled" => Self::Throttled,
            "low" => Self::Low,
            "normal" => Self::Normal,
            "high" => Self::High,
            "highest" => Self::Highest,
            "fullSteam" => Self::FullSteam,
            _ => Self::Normal,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Throttled => "throttled",
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
            Self::Highest => "highest",
            Self::FullSteam => "fullSteam",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Throttled => "Throttled",
            Self::Low => "Low",
            Self::Normal => "Normal",
            Self::High => "High",
            Self::Highest => "Highest",
            Self::FullSteam => "Full Steam Ahead",
        }
    }

    pub const fn notice(self) -> Notice {
        match self {
            Self::Throttled => Notice::Grey,
            Self::Low | Self::Normal => Notice::None,
            Self::High | Self::Highest => Notice::Yellow,
            Self::FullSteam => Notice::Red,
        }
    }
}

impl WorkerPriority {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::BelowNormal => "belowNormal",
            Self::Normal => "normal",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "idle" => Self::Idle,
            "normal" => Self::Normal,
            _ => Self::BelowNormal,
        }
    }
}

impl ThreadsRule {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::One => "one",
            Self::AutoHalf => "autoHalf",
            Self::Auto => "auto",
            Self::AutoDouble => "autoDouble",
            Self::HalfLogical => "halfLogical",
            Self::AllButOne => "allButOne",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "one" => Self::One,
            "autoHalf" => Self::AutoHalf,
            "autoDouble" => Self::AutoDouble,
            "halfLogical" => Self::HalfLogical,
            "allButOne" => Self::AllButOne,
            _ => Self::Auto,
        }
    }
}

impl WhisperRule {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Small => "small",
            Self::Uncapped => "none",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "base" => Self::Base,
            "small" => Self::Small,
            _ => Self::Uncapped,
        }
    }
}

pub const fn threads(rule: ThreadsRule, auto_n: usize, logical: usize) -> usize {
    let half = if logical / 2 > 0 { logical / 2 } else { 1 };
    match rule {
        ThreadsRule::One => 1,
        ThreadsRule::AutoHalf => {
            let v = auto_n / 2;
            if v > 1 { v } else { 1 }
        }
        ThreadsRule::Auto => {
            if auto_n > 1 { auto_n } else { 1 }
        }
        ThreadsRule::AutoDouble => {
            let dbl = auto_n.saturating_mul(2);
            let capped = if dbl < half { dbl } else { half };
            if capped > 1 { capped } else { 1 }
        }
        ThreadsRule::HalfLogical => half,
        ThreadsRule::AllButOne => {
            let v = logical.saturating_sub(1);
            if v > 1 { v } else { 1 }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModeValues {
    pub capture_interval_ms: i32,
    pub capture_dhash_threshold: Option<i32>,
    pub capture_dirty_min_percent: Option<f64>,
    pub capture_max_width: i32,
    pub keyframes_quality: i32,
    pub keyframes_thumb_cache_mb: i32,
    pub replay_fps: i32,
    pub replay_bitrate_kbps: i32,
    pub replay_scale_percent: i32,
    pub replay_sample_seconds: i32,
    pub ocr_model: &'static str,
    pub ocr_precision: &'static str,
    pub inference_image_tokens: i32,
    pub inference_idle_exit_s: i32,
    pub inference_cpu_threads: i32,
    pub governance_defer_cpu_percent: i32,
    pub governance_defer_gpu_percent: i32,
    pub governance_eco_qos: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PerfBudget {
    pub mode: PerfMode,
    pub encode_avg_pct: Option<f64>,
    pub encode_peak_pct: Option<f64>,
    pub rec_cpu_limit_pct: Option<f64>,
    pub rec_realtime_share: f64,
    pub never_defer: bool,
    pub agent_eco_qos: bool,
    pub worker_eco_qos: bool,
    pub worker_priority: WorkerPriority,
    pub worker_memory_low: bool,
    pub cpu_threads_rule: ThreadsRule,
    pub event_gap_ms: i64,
    pub avif_speed: i32,
    pub avif_threads: i32,
    pub image_tokens_floor: i32,
    pub ocr_precision_best: bool,
    pub batch_active: (usize, u64),
    pub batch_idle: (usize, u64),
    pub continuous: bool,
    pub reindex_pace_ms: u64,
    pub reindex_idle_only: bool,
    pub transcribe_queue: usize,
    pub whisper_rule: WhisperRule,
}

impl PerfBudget {
    pub const NORMAL: Self = table(PerfMode::Normal).1;
}

impl Default for PerfBudget {
    fn default() -> Self {
        Self::NORMAL
    }
}

pub const fn table(mode: PerfMode) -> (ModeValues, PerfBudget) {
    match mode {
        PerfMode::Throttled => (
            ModeValues {
                capture_interval_ms: 10_000,
                capture_dhash_threshold: Some(10),
                capture_dirty_min_percent: Some(30.0),
                capture_max_width: 960,
                keyframes_quality: 50,
                keyframes_thumb_cache_mb: 16,
                replay_fps: 15,
                replay_bitrate_kbps: 2_000,
                replay_scale_percent: 50,
                replay_sample_seconds: 30,
                ocr_model: "lite",
                ocr_precision: "int8",
                inference_image_tokens: 70,
                inference_idle_exit_s: 30,
                inference_cpu_threads: 0,
                governance_defer_cpu_percent: 50,
                governance_defer_gpu_percent: 40,
                governance_eco_qos: true,
            },
            PerfBudget {
                mode,
                encode_avg_pct: Some(0.25),
                encode_peak_pct: Some(0.5),
                rec_cpu_limit_pct: Some(0.25),
                rec_realtime_share: 0.25,
                never_defer: false,
                agent_eco_qos: true,
                worker_eco_qos: true,
                worker_priority: WorkerPriority::Idle,
                worker_memory_low: true,
                cpu_threads_rule: ThreadsRule::One,
                event_gap_ms: 2_000,
                avif_speed: 9,
                avif_threads: 1,
                image_tokens_floor: 0,
                ocr_precision_best: false,
                batch_active: (2, 6_000),
                batch_idle: (16, 1_000),
                continuous: false,
                reindex_pace_ms: 5_000,
                reindex_idle_only: true,
                transcribe_queue: 4,
                whisper_rule: WhisperRule::Base,
            },
        ),
        PerfMode::Low => (
            ModeValues {
                capture_interval_ms: 4_000,
                capture_dhash_threshold: Some(8),
                capture_dirty_min_percent: Some(20.0),
                capture_max_width: 1_280,
                keyframes_quality: 65,
                keyframes_thumb_cache_mb: 32,
                replay_fps: 24,
                replay_bitrate_kbps: 4_000,
                replay_scale_percent: 75,
                replay_sample_seconds: 10,
                ocr_model: "auto",
                ocr_precision: "auto",
                inference_image_tokens: 70,
                inference_idle_exit_s: 60,
                inference_cpu_threads: 0,
                governance_defer_cpu_percent: 60,
                governance_defer_gpu_percent: 50,
                governance_eco_qos: true,
            },
            PerfBudget {
                mode,
                encode_avg_pct: Some(0.5),
                encode_peak_pct: Some(0.75),
                rec_cpu_limit_pct: Some(0.5),
                rec_realtime_share: 0.35,
                never_defer: false,
                agent_eco_qos: true,
                worker_eco_qos: true,
                worker_priority: WorkerPriority::BelowNormal,
                worker_memory_low: true,
                cpu_threads_rule: ThreadsRule::AutoHalf,
                event_gap_ms: 2_000,
                avif_speed: 8,
                avif_threads: 1,
                image_tokens_floor: 0,
                ocr_precision_best: false,
                batch_active: (4, 4_000),
                batch_idle: (32, 500),
                continuous: false,
                reindex_pace_ms: 2_000,
                reindex_idle_only: false,
                transcribe_queue: 8,
                whisper_rule: WhisperRule::Small,
            },
        ),
        PerfMode::Normal => (
            ModeValues {
                capture_interval_ms: 2_000,
                capture_dhash_threshold: Some(6),
                capture_dirty_min_percent: Some(15.0),
                capture_max_width: 1_280,
                keyframes_quality: 75,
                keyframes_thumb_cache_mb: 64,
                replay_fps: 30,
                replay_bitrate_kbps: 6_000,
                replay_scale_percent: 100,
                replay_sample_seconds: 5,
                ocr_model: "auto",
                ocr_precision: "auto",
                inference_image_tokens: 0,
                inference_idle_exit_s: 120,
                inference_cpu_threads: 0,
                governance_defer_cpu_percent: 70,
                governance_defer_gpu_percent: 60,
                governance_eco_qos: true,
            },
            PerfBudget {
                mode,
                encode_avg_pct: Some(1.0),
                encode_peak_pct: Some(1.5),
                rec_cpu_limit_pct: Some(1.0),
                rec_realtime_share: 0.5,
                never_defer: false,
                agent_eco_qos: true,
                worker_eco_qos: true,
                worker_priority: WorkerPriority::BelowNormal,
                worker_memory_low: true,
                cpu_threads_rule: ThreadsRule::Auto,
                event_gap_ms: 1_000,
                avif_speed: 7,
                avif_threads: 1,
                image_tokens_floor: 0,
                ocr_precision_best: false,
                batch_active: (4, 3_000),
                batch_idle: (32, 500),
                continuous: false,
                reindex_pace_ms: 1_000,
                reindex_idle_only: false,
                transcribe_queue: 8,
                whisper_rule: WhisperRule::Uncapped,
            },
        ),
        PerfMode::High => (
            ModeValues {
                capture_interval_ms: 1_500,
                capture_dhash_threshold: Some(5),
                capture_dirty_min_percent: Some(10.0),
                capture_max_width: 1_920,
                keyframes_quality: 80,
                keyframes_thumb_cache_mb: 128,
                replay_fps: 60,
                replay_bitrate_kbps: 12_000,
                replay_scale_percent: 100,
                replay_sample_seconds: 3,
                ocr_model: "auto",
                ocr_precision: "auto",
                inference_image_tokens: 0,
                inference_idle_exit_s: 300,
                inference_cpu_threads: 0,
                governance_defer_cpu_percent: 80,
                governance_defer_gpu_percent: 75,
                governance_eco_qos: true,
            },
            PerfBudget {
                mode,
                encode_avg_pct: Some(2.0),
                encode_peak_pct: Some(3.0),
                rec_cpu_limit_pct: Some(2.0),
                rec_realtime_share: 0.6,
                never_defer: false,
                agent_eco_qos: true,
                worker_eco_qos: false,
                worker_priority: WorkerPriority::BelowNormal,
                worker_memory_low: false,
                cpu_threads_rule: ThreadsRule::AutoDouble,
                event_gap_ms: 700,
                avif_speed: 6,
                avif_threads: 1,
                image_tokens_floor: 140,
                ocr_precision_best: false,
                batch_active: (8, 2_000),
                batch_idle: (32, 500),
                continuous: false,
                reindex_pace_ms: 500,
                reindex_idle_only: false,
                transcribe_queue: 16,
                whisper_rule: WhisperRule::Uncapped,
            },
        ),
        PerfMode::Highest => (
            ModeValues {
                capture_interval_ms: 1_000,
                capture_dhash_threshold: Some(4),
                capture_dirty_min_percent: Some(5.0),
                capture_max_width: 2_560,
                keyframes_quality: 85,
                keyframes_thumb_cache_mb: 256,
                replay_fps: 60,
                replay_bitrate_kbps: 20_000,
                replay_scale_percent: 100,
                replay_sample_seconds: 2,
                ocr_model: "auto",
                ocr_precision: "auto",
                inference_image_tokens: 280,
                inference_idle_exit_s: 900,
                inference_cpu_threads: 0,
                governance_defer_cpu_percent: 90,
                governance_defer_gpu_percent: 90,
                governance_eco_qos: false,
            },
            PerfBudget {
                mode,
                encode_avg_pct: Some(4.0),
                encode_peak_pct: Some(6.0),
                rec_cpu_limit_pct: Some(4.0),
                rec_realtime_share: 0.75,
                never_defer: false,
                agent_eco_qos: false,
                worker_eco_qos: false,
                worker_priority: WorkerPriority::Normal,
                worker_memory_low: false,
                cpu_threads_rule: ThreadsRule::HalfLogical,
                event_gap_ms: 500,
                avif_speed: 5,
                avif_threads: 2,
                image_tokens_floor: 0,
                ocr_precision_best: true,
                batch_active: (16, 1_000),
                batch_idle: (32, 500),
                continuous: false,
                reindex_pace_ms: 250,
                reindex_idle_only: false,
                transcribe_queue: 32,
                whisper_rule: WhisperRule::Uncapped,
            },
        ),
        PerfMode::FullSteam => (
            ModeValues {
                capture_interval_ms: 1_000,
                capture_dhash_threshold: None,
                capture_dirty_min_percent: None,
                capture_max_width: 3_840,
                keyframes_quality: 90,
                keyframes_thumb_cache_mb: 512,
                replay_fps: 240,
                replay_bitrate_kbps: 35_000,
                replay_scale_percent: 100,
                replay_sample_seconds: 2,
                ocr_model: "auto",
                ocr_precision: "auto",
                inference_image_tokens: 280,
                inference_idle_exit_s: 3_600,
                inference_cpu_threads: 0,
                governance_defer_cpu_percent: 100,
                governance_defer_gpu_percent: 100,
                governance_eco_qos: false,
            },
            PerfBudget {
                mode,
                encode_avg_pct: None,
                encode_peak_pct: None,
                rec_cpu_limit_pct: None,
                rec_realtime_share: 0.9,
                never_defer: true,
                agent_eco_qos: false,
                worker_eco_qos: false,
                worker_priority: WorkerPriority::Normal,
                worker_memory_low: false,
                cpu_threads_rule: ThreadsRule::AllButOne,
                event_gap_ms: 500,
                avif_speed: 4,
                avif_threads: 4,
                image_tokens_floor: 0,
                ocr_precision_best: true,
                batch_active: (32, 0),
                batch_idle: (32, 0),
                continuous: true,
                reindex_pace_ms: 0,
                reindex_idle_only: false,
                transcribe_queue: 64,
                whisper_rule: WhisperRule::Uncapped,
            },
        ),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PerfContext {
    pub has_battery: bool,
    pub on_battery: bool,
    pub installed_ocr: Vec<String>,
    pub installed_ocr_precisions: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Mode(PerfMode),
    User,
    Edition,
}

impl Source {
    pub fn diag_label(self) -> String {
        match self {
            Self::Mode(m) => format!("mode {}", m.as_str()),
            Self::User => "user".to_string(),
            Self::Edition => "edition".to_string(),
        }
    }

    pub fn api_str(self) -> String {
        match self {
            Self::Mode(m) => format!("mode:{}", m.as_str()),
            Self::User => "user".to_string(),
            Self::Edition => "edition".to_string(),
        }
    }
}

pub fn active_mode(p: &PerformanceSettings, ctx: &PerfContext) -> PerfMode {
    if ctx.has_battery && ctx.on_battery {
        PerfMode::parse(&p.battery_mode)
    } else {
        PerfMode::parse(&p.mode)
    }
}

pub fn resolve_ocr_model(want: &str, installed: &[String]) -> &'static str {
    if want == "auto" {
        return "auto";
    }
    let has = |candidate: &str| installed.iter().any(|x| x == candidate);
    let order: &[&str] = match want {
        "lite" => &["lite", "medium"],
        "medium" => &["medium", "lite"],
        _ => return "auto",
    };
    order.iter().copied().find(|c| has(c)).unwrap_or("auto")
}

pub fn resolve_ocr_precision(want: &str, installed: &[String]) -> &'static str {
    if want == "int8" && installed.iter().any(|p| p == "int8") {
        "int8"
    } else {
        "auto"
    }
}

pub fn apply(s: &mut Settings, ctx: &PerfContext) {
    let mode = active_mode(&s.performance, ctx);
    let (vals, mut budget) = table(mode);
    let custom = s.performance.custom.clone();
    let has = |k: &str| custom.iter().any(|c| c == k);

    if !has("capture.intervalMs") {
        s.capture.interval_ms = vals.capture_interval_ms;
    }
    if !has("capture.dhashThreshold")
        && let Some(v) = vals.capture_dhash_threshold
    {
        s.capture.dhash_threshold = v;
    }
    if !has("capture.dirtyMinPercent")
        && let Some(v) = vals.capture_dirty_min_percent
    {
        s.capture.dirty_min_percent = v;
    }
    if !has("capture.maxWidth") {
        s.capture.max_width = vals.capture_max_width;
    }
    if !has("keyframes.quality") {
        s.keyframes.quality = vals.keyframes_quality;
    }
    if !has("keyframes.thumbCacheMb") {
        s.keyframes.thumb_cache_mb = vals.keyframes_thumb_cache_mb;
    }
    if !has("replay.fps") {
        s.replay.fps = vals.replay_fps;
    }
    if !has("replay.bitrateKbps") {
        s.replay.bitrate_kbps = vals.replay_bitrate_kbps;
    }
    if !has("replay.scalePercent") {
        s.replay.scale_percent = vals.replay_scale_percent;
    }
    if !has("replay.sampleSeconds") {
        s.replay.sample_seconds = vals.replay_sample_seconds;
    }
    if ocr_model_is_auto(s) {
        s.ocr.model = resolve_ocr_model(vals.ocr_model, &ctx.installed_ocr).to_string();
    }
    if !has("ocr.precision") {
        s.ocr.precision =
            resolve_ocr_precision(vals.ocr_precision, &ctx.installed_ocr_precisions).to_string();
    } else {
        budget.ocr_precision_best = false;
    }
    if s.inference.image_tokens == 0 {
        s.inference.image_tokens = vals.inference_image_tokens;
    } else {
        budget.image_tokens_floor = 0;
    }
    if !has("inference.idleExitS") {
        s.inference.idle_exit_s = vals.inference_idle_exit_s;
    }
    if !has("inference.cpuThreads") {
        s.inference.cpu_threads = vals.inference_cpu_threads;
    } else {
        budget.cpu_threads_rule = ThreadsRule::Auto;
    }
    if !has("governance.deferCpuPercent") {
        s.governance.defer_cpu_percent = vals.governance_defer_cpu_percent;
    }
    if !has("governance.deferGpuPercent") {
        s.governance.defer_gpu_percent = vals.governance_defer_gpu_percent;
    }
    if has("governance.deferCpuPercent") || has("governance.deferGpuPercent") {
        budget.never_defer = false;
    }
    if !has("governance.ecoQos") {
        s.governance.eco_qos = vals.governance_eco_qos;
    } else {
        budget.agent_eco_qos = s.governance.eco_qos;
        budget.worker_eco_qos = s.governance.eco_qos;
    }
    if !has("performance.limitNpu") {
        s.performance.limit_npu = 0;
    }
    if !has("performance.limitGraphics") {
        s.performance.limit_graphics = 0;
    }
    if !has("performance.limitCpu") {
        s.performance.limit_cpu = 0;
    }
    if !has("performance.limitMemoryMb") {
        s.performance.limit_memory_mb = 0;
    }

    s.budget = budget;
}

fn ocr_model_is_auto(s: &Settings) -> bool {
    matches!(s.ocr.model.trim(), "" | "auto")
}

pub fn sources(
    stored: &Settings,
    effective: &Settings,
    ctx: &PerfContext,
) -> Vec<(String, String, Source)> {
    let mode = active_mode(&stored.performance, ctx);
    let (vals, _) = table(mode);
    let has = |k: &str| stored.performance.custom.iter().any(|c| c == k);
    let key_src = |k: &str| {
        if has(k) {
            Source::User
        } else {
            Source::Mode(mode)
        }
    };
    let dhash_src = if vals.capture_dhash_threshold.is_none() || has("capture.dhashThreshold") {
        Source::User
    } else {
        Source::Mode(mode)
    };
    let dirty_src = if vals.capture_dirty_min_percent.is_none() || has("capture.dirtyMinPercent") {
        Source::User
    } else {
        Source::Mode(mode)
    };
    let auto_src = |auto: bool| if auto { Source::Mode(mode) } else { Source::User };
    let ocr_model_src = auto_src(ocr_model_is_auto(stored));
    let tokens_src = auto_src(stored.inference.image_tokens == 0);
    let b = &effective.budget;
    let opt_f64 = |v: Option<f64>| v.map_or_else(|| "none".to_string(), |x| x.to_string());

    vec![
        ("capture.intervalMs".into(), effective.capture.interval_ms.to_string(), key_src("capture.intervalMs")),
        ("capture.dhashThreshold".into(), effective.capture.dhash_threshold.to_string(), dhash_src),
        ("capture.dirtyMinPercent".into(), effective.capture.dirty_min_percent.to_string(), dirty_src),
        ("capture.maxWidth".into(), effective.capture.max_width.to_string(), key_src("capture.maxWidth")),
        ("keyframes.quality".into(), effective.keyframes.quality.to_string(), key_src("keyframes.quality")),
        ("keyframes.thumbCacheMb".into(), effective.keyframes.thumb_cache_mb.to_string(), key_src("keyframes.thumbCacheMb")),
        ("replay.fps".into(), effective.replay.fps.to_string(), key_src("replay.fps")),
        ("replay.bitrateKbps".into(), effective.replay.bitrate_kbps.to_string(), key_src("replay.bitrateKbps")),
        ("replay.scalePercent".into(), effective.replay.scale_percent.to_string(), key_src("replay.scalePercent")),
        ("replay.sampleSeconds".into(), effective.replay.sample_seconds.to_string(), key_src("replay.sampleSeconds")),
        ("ocr.model".into(), effective.ocr.model.clone(), ocr_model_src),
        ("ocr.precision".into(), effective.ocr.precision.clone(), key_src("ocr.precision")),
        ("inference.imageTokens".into(), effective.inference.image_tokens.to_string(), tokens_src),
        ("inference.idleExitS".into(), effective.inference.idle_exit_s.to_string(), key_src("inference.idleExitS")),
        ("inference.cpuThreads".into(), effective.inference.cpu_threads.to_string(), key_src("inference.cpuThreads")),
        ("governance.deferCpuPercent".into(), effective.governance.defer_cpu_percent.to_string(), key_src("governance.deferCpuPercent")),
        ("governance.deferGpuPercent".into(), effective.governance.defer_gpu_percent.to_string(), key_src("governance.deferGpuPercent")),
        ("governance.ecoQos".into(), effective.governance.eco_qos.to_string(), key_src("governance.ecoQos")),
        ("performance.limitNpu".into(), effective.performance.limit_npu.to_string(), key_src("performance.limitNpu")),
        ("performance.limitGraphics".into(), effective.performance.limit_graphics.to_string(), key_src("performance.limitGraphics")),
        ("performance.limitCpu".into(), effective.performance.limit_cpu.to_string(), key_src("performance.limitCpu")),
        ("performance.limitMemoryMb".into(), effective.performance.limit_memory_mb.to_string(), key_src("performance.limitMemoryMb")),
        ("budget.encodeAvgPct".into(), opt_f64(b.encode_avg_pct), Source::Mode(mode)),
        ("budget.encodePeakPct".into(), opt_f64(b.encode_peak_pct), Source::Mode(mode)),
        ("budget.recCpuLimitPct".into(), opt_f64(b.rec_cpu_limit_pct), Source::Mode(mode)),
        ("budget.recRealtimeShare".into(), b.rec_realtime_share.to_string(), Source::Mode(mode)),
        ("budget.neverDefer".into(), b.never_defer.to_string(), if has("governance.deferCpuPercent") || has("governance.deferGpuPercent") { Source::User } else { Source::Mode(mode) }),
        ("budget.agentEcoQos".into(), b.agent_eco_qos.to_string(), key_src("governance.ecoQos")),
        ("budget.workerEcoQos".into(), b.worker_eco_qos.to_string(), key_src("governance.ecoQos")),
        ("budget.workerPriority".into(), b.worker_priority.as_str().to_string(), Source::Mode(mode)),
        ("budget.workerMemoryLow".into(), b.worker_memory_low.to_string(), Source::Mode(mode)),
        ("budget.cpuThreadsRule".into(), b.cpu_threads_rule.as_str().to_string(), key_src("inference.cpuThreads")),
        ("budget.eventGapMs".into(), b.event_gap_ms.to_string(), Source::Mode(mode)),
        ("budget.avifSpeed".into(), b.avif_speed.to_string(), Source::Mode(mode)),
        ("budget.avifThreads".into(), b.avif_threads.to_string(), Source::Mode(mode)),
        ("budget.imageTokensFloor".into(), b.image_tokens_floor.to_string(), tokens_src),
        ("budget.ocrPrecisionBest".into(), b.ocr_precision_best.to_string(), key_src("ocr.precision")),
        ("budget.batchActive".into(), format!("{}/{}ms", b.batch_active.0, b.batch_active.1), Source::Mode(mode)),
        ("budget.batchIdle".into(), format!("{}/{}ms", b.batch_idle.0, b.batch_idle.1), Source::Mode(mode)),
        ("budget.continuous".into(), b.continuous.to_string(), Source::Mode(mode)),
        ("budget.reindexPaceMs".into(), b.reindex_pace_ms.to_string(), Source::Mode(mode)),
        ("budget.reindexIdleOnly".into(), b.reindex_idle_only.to_string(), Source::Mode(mode)),
        ("budget.transcribeQueue".into(), b.transcribe_queue.to_string(), Source::Mode(mode)),
        ("budget.whisperRule".into(), b.whisper_rule.as_str().to_string(), Source::Mode(mode)),
    ]
}

fn json_values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => na == nb || na.as_f64() == nb.as_f64(),
        _ => a == b,
    }
}

pub fn differing_mode_keys(stored_json: &serde_json::Map<String, Value>) -> Vec<String> {
    let Value::Object(defaults) = serde_json::to_value(Settings::default()).unwrap_or(Value::Null) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for &full_key in MODE_KEYS {
        let Some((sec, field)) = full_key.split_once('.') else {
            continue;
        };
        let Some(stored_val) = stored_json
            .get(sec)
            .and_then(Value::as_object)
            .and_then(|o| o.get(field))
        else {
            continue;
        };
        let Some(def_val) = defaults
            .get(sec)
            .and_then(Value::as_object)
            .and_then(|o| o.get(field))
        else {
            continue;
        };
        if !json_values_equal(stored_val, def_val) {
            out.push(full_key.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_ctx() -> PerfContext {
        PerfContext {
            has_battery: false,
            on_battery: false,
            installed_ocr: vec![
                "lite".to_string(),
                "medium".to_string(),
            ],
            installed_ocr_precisions: vec![
                "int8".to_string(),
                "fp16".to_string(),
                "fp32".to_string(),
            ],
        }
    }

    #[test]
    fn modes_parse_and_print() {
        let _why = br_testwhy::why!("documented: performance.mode and batteryMode accept 6 modes (throttled..fullSteam) with normal fallback (agents.md 3.10)");
        assert_eq!(PERF_MODES.len(), PerfMode::ALL.len());
        for (&name, &expected) in PERF_MODES.iter().zip(PerfMode::ALL.iter()) {
            let parsed = PerfMode::parse(name);
            assert_eq!(expected, parsed);
            assert_eq!(name, parsed.as_str());
        }
        assert_eq!(PerfMode::Normal, PerfMode::parse("nonsense"));
        assert_eq!(Notice::Grey, PerfMode::Throttled.notice());
        assert_eq!(Notice::None, PerfMode::Low.notice());
        assert_eq!(Notice::None, PerfMode::Normal.notice());
        assert_eq!(Notice::Yellow, PerfMode::High.notice());
        assert_eq!(Notice::Yellow, PerfMode::Highest.notice());
        assert_eq!(Notice::Red, PerfMode::FullSteam.notice());
    }

    #[test]
    fn default_is_normal_and_low_on_battery() {
        let _why = br_testwhy::why!("documented: performance.mode defaults to normal and performance.batteryMode defaults to low (agents.md 3.10, v0.4.6-plan 9.4)");
        let p = PerformanceSettings::default();
        assert_eq!("normal", p.mode);
        assert_eq!("low", p.battery_mode);
        assert!(p.custom.is_empty());
        assert_eq!(PerfMode::Normal, active_mode(&p, &PerfContext::default()));
        let bat = PerfContext {
            has_battery: true,
            on_battery: true,
            ..Default::default()
        };
        assert_eq!(PerfMode::Low, active_mode(&p, &bat));
    }

    #[test]
    fn normal_mode_equals_defaults() {
        let _why = br_testwhy::why!("documented: Normal performance mode matches Settings::default() and PerfBudget::NORMAL (v0.4.6-plan 9.6, agents.md 3.10)");
        let mut s = Settings::default();
        let def = Settings::default();
        apply(&mut s, &PerfContext::default());
        assert_eq!(def.capture, s.capture);
        assert_eq!(def.keyframes, s.keyframes);
        assert_eq!(def.replay, s.replay);
        assert_eq!(def.ocr, s.ocr);
        assert_eq!(def.inference, s.inference);
        assert_eq!(def.governance, s.governance);
        assert_eq!(def.privacy, s.privacy);
        assert_eq!(PerfBudget::NORMAL, s.budget);
    }

    #[test]
    fn table_matches_plan() {
        let _why = br_testwhy::why!("documented: 6 performance modes set the values of the preset table and internal resource budgets per table (agents.md 3.5, v0.4.6-plan 9.5)");
        let ctx = full_ctx();
        let mut s_all = Vec::new();
        for m in PerfMode::ALL {
            let mut s = Settings::default();
            s.performance.mode = m.as_str().to_string();
            apply(&mut s, &ctx);
            s_all.push(s);
        }
        let assert_i32 = |key: &str, exp: [i32; 6], get: fn(&Settings) -> i32| {
            for (i, m) in PerfMode::ALL.iter().enumerate() {
                assert_eq!(exp[i], get(&s_all[i]), "{key} in {}", m.as_str());
            }
        };
        assert_i32("capture.intervalMs", [10_000, 4_000, 2_000, 1_500, 1_000, 1_000], |s| s.capture.interval_ms);
        assert_i32("capture.dhashThreshold", [10, 8, 6, 5, 4, 6], |s| s.capture.dhash_threshold);
        let dirty_exp = [30.0, 20.0, 15.0, 10.0, 5.0, 15.0];
        for (i, m) in PerfMode::ALL.iter().enumerate() {
            assert_eq!(dirty_exp[i], s_all[i].capture.dirty_min_percent, "capture.dirtyMinPercent in {}", m.as_str());
        }
        assert_i32("capture.maxWidth", [960, 1_280, 1_280, 1_920, 2_560, 3_840], |s| s.capture.max_width);
        assert_i32("keyframes.quality", [50, 65, 75, 80, 85, 90], |s| s.keyframes.quality);
        assert_i32("keyframes.thumbCacheMb", [16, 32, 64, 128, 256, 512], |s| s.keyframes.thumb_cache_mb);
        assert_i32("replay.fps", [15, 24, 30, 60, 60, 240], |s| s.replay.fps);
        assert_i32("replay.bitrateKbps", [2_000, 4_000, 6_000, 12_000, 20_000, 35_000], |s| s.replay.bitrate_kbps);
        assert_i32("replay.scalePercent", [50, 75, 100, 100, 100, 100], |s| s.replay.scale_percent);
        assert_i32("replay.sampleSeconds", [30, 10, 5, 3, 2, 2], |s| s.replay.sample_seconds);
        let ocr_m = ["lite", "auto", "auto", "auto", "auto", "auto"];
        for (i, m) in PerfMode::ALL.iter().enumerate() {
            assert_eq!(ocr_m[i], s_all[i].ocr.model, "ocr.model in {}", m.as_str());
        }
        let ocr_p = ["int8", "auto", "auto", "auto", "auto", "auto"];
        for (i, m) in PerfMode::ALL.iter().enumerate() {
            assert_eq!(ocr_p[i], s_all[i].ocr.precision, "ocr.precision in {}", m.as_str());
        }
        assert_i32("inference.imageTokens", [70, 70, 0, 0, 280, 280], |s| s.inference.image_tokens);
        assert_i32("inference.idleExitS", [30, 60, 120, 300, 900, 3_600], |s| s.inference.idle_exit_s);
        assert_i32("inference.cpuThreads", [0, 0, 0, 0, 0, 0], |s| s.inference.cpu_threads);
        assert_i32("governance.deferCpuPercent", [50, 60, 70, 80, 90, 100], |s| s.governance.defer_cpu_percent);
        assert_i32("governance.deferGpuPercent", [40, 50, 60, 75, 90, 100], |s| s.governance.defer_gpu_percent);
        let eco = [true, true, true, true, false, false];
        let worker_eco = [true, true, true, false, false, false];
        for (i, m) in PerfMode::ALL.iter().enumerate() {
            assert_eq!(eco[i], s_all[i].governance.eco_qos, "governance.ecoQos in {}", m.as_str());
            assert_eq!(eco[i], s_all[i].budget.agent_eco_qos, "budget.agent_eco_qos in {}", m.as_str());
            assert_eq!(worker_eco[i], s_all[i].budget.worker_eco_qos, "budget.worker_eco_qos in {}", m.as_str());
        }
        let enc_avg = [Some(0.25), Some(0.5), Some(1.0), Some(2.0), Some(4.0), None];
        let enc_peak = [Some(0.5), Some(0.75), Some(1.5), Some(3.0), Some(6.0), None];
        let rec_cpu = [Some(0.25), Some(0.5), Some(1.0), Some(2.0), Some(4.0), None];
        let rec_share = [0.25, 0.35, 0.5, 0.6, 0.75, 0.9];
        let prios = [
            WorkerPriority::Idle,
            WorkerPriority::BelowNormal,
            WorkerPriority::BelowNormal,
            WorkerPriority::BelowNormal,
            WorkerPriority::Normal,
            WorkerPriority::Normal,
        ];
        let mem_low = [true, true, true, false, false, false];
        let trules = [
            ThreadsRule::One,
            ThreadsRule::AutoHalf,
            ThreadsRule::Auto,
            ThreadsRule::AutoDouble,
            ThreadsRule::HalfLogical,
            ThreadsRule::AllButOne,
        ];
        let gaps = [2_000, 2_000, 1_000, 700, 500, 500];
        let speeds = [9, 8, 7, 6, 5, 4];
        let a_threads = [1, 1, 1, 1, 2, 4];
        let floors = [0, 0, 0, 140, 0, 0];
        let best_p = [false, false, false, false, true, true];
        let b_act = [(2, 6_000), (4, 4_000), (4, 3_000), (8, 2_000), (16, 1_000), (32, 0)];
        let b_idle = [(16, 1_000), (32, 500), (32, 500), (32, 500), (32, 500), (32, 0)];
        let cont = [false, false, false, false, false, true];
        let paces = [5_000, 2_000, 1_000, 500, 250, 0];
        let idle_only = [true, false, false, false, false, false];
        let queues = [4, 8, 8, 16, 32, 64];
        let whisper = [
            WhisperRule::Base,
            WhisperRule::Small,
            WhisperRule::Uncapped,
            WhisperRule::Uncapped,
            WhisperRule::Uncapped,
            WhisperRule::Uncapped,
        ];
        for (i, m) in PerfMode::ALL.iter().enumerate() {
            let b = &s_all[i].budget;
            assert_eq!(enc_avg[i], b.encode_avg_pct, "encode_avg_pct in {}", m.as_str());
            assert_eq!(enc_peak[i], b.encode_peak_pct, "encode_peak_pct in {}", m.as_str());
            assert_eq!(rec_cpu[i], b.rec_cpu_limit_pct, "rec_cpu_limit_pct in {}", m.as_str());
            assert_eq!(rec_share[i], b.rec_realtime_share, "rec_realtime_share in {}", m.as_str());
            assert_eq!(m == &PerfMode::FullSteam, b.never_defer, "never_defer in {}", m.as_str());
            assert_eq!(prios[i], b.worker_priority, "worker_priority in {}", m.as_str());
            assert_eq!(mem_low[i], b.worker_memory_low, "worker_memory_low in {}", m.as_str());
            assert_eq!(trules[i], b.cpu_threads_rule, "cpu_threads_rule in {}", m.as_str());
            assert_eq!(gaps[i], b.event_gap_ms, "event_gap_ms in {}", m.as_str());
            assert_eq!(speeds[i], b.avif_speed, "avif_speed in {}", m.as_str());
            assert_eq!(a_threads[i], b.avif_threads, "avif_threads in {}", m.as_str());
            assert_eq!(floors[i], b.image_tokens_floor, "image_tokens_floor in {}", m.as_str());
            assert_eq!(best_p[i], b.ocr_precision_best, "ocr_precision_best in {}", m.as_str());
            assert_eq!(b_act[i], b.batch_active, "batch_active in {}", m.as_str());
            assert_eq!(b_idle[i], b.batch_idle, "batch_idle in {}", m.as_str());
            assert_eq!(cont[i], b.continuous, "continuous in {}", m.as_str());
            assert_eq!(paces[i], b.reindex_pace_ms, "reindex_pace_ms in {}", m.as_str());
            assert_eq!(idle_only[i], b.reindex_idle_only, "reindex_idle_only in {}", m.as_str());
            assert_eq!(queues[i], b.transcribe_queue, "transcribe_queue in {}", m.as_str());
            assert_eq!(whisper[i], b.whisper_rule, "whisper_rule in {}", m.as_str());
        }
    }

    #[test]
    fn custom_keys_keep_stored_values() {
        let _why = br_testwhy::why!("documented: keys listed in performance.custom stay pinned to stored user values across mode switches (agents.md 3.10, v0.4.6-plan 9.4)");
        let mut s = Settings::default();
        s.performance.mode = "high".to_string();
        s.performance.custom = vec!["capture.intervalMs".to_string()];
        s.capture.interval_ms = 2_000;
        apply(&mut s, &PerfContext::default());
        assert_eq!(2_000, s.capture.interval_ms);
        assert_eq!(1_920, s.capture.max_width);
    }

    #[test]
    fn active_mode_follows_power() {
        let _why = br_testwhy::why!("documented: active_mode switches to performance.batteryMode only when PC has a battery and is on battery (agents.md 3.5, v0.4.6-plan 9.4)");
        let p = PerformanceSettings {
            mode: "high".to_string(),
            battery_mode: "throttled".to_string(),
            custom: Vec::new(),
            ..Default::default()
        };
        assert_eq!(
            PerfMode::High,
            active_mode(&p, &PerfContext { has_battery: false, on_battery: true, ..Default::default() })
        );
        assert_eq!(
            PerfMode::High,
            active_mode(&p, &PerfContext { has_battery: true, on_battery: false, ..Default::default() })
        );
        assert_eq!(
            PerfMode::Throttled,
            active_mode(&p, &PerfContext { has_battery: true, on_battery: true, ..Default::default() })
        );
    }

    #[test]
    fn edition_then_mode_order() {
        let _why = br_testwhy::why!("documented: effective settings apply edition gating before performance mode so Lite keeps replay off in fullSteam (agents.md 3.4)");
        let mut stored = Settings::default();
        stored.inference.edition = "lite".to_string();
        stored.performance.mode = "fullSteam".to_string();
        stored.replay.enabled = true;
        let mut eff = crate::edition::effective_settings(&stored, 26_100);
        let lite_ctx = PerfContext {
            installed_ocr: vec!["lite".to_string()],
            installed_ocr_precisions: vec!["int8".to_string()],
            ..Default::default()
        };
        apply(&mut eff, &lite_ctx);
        assert!(!eff.replay.enabled);
        assert_eq!("auto", eff.ocr.model, "the benchmark picks the OCR model");
        assert_eq!(
            crate::ocr_models::OcrModel::Lite,
            crate::ocr_models::OcrModel::resolve(&eff.ocr.model, true)
        );
    }

    #[test]
    fn unplug_switches_to_battery_mode() {
        let _why = br_testwhy::why!("documented: unplugging a battery PC switches effective settings to performance.batteryMode (v0.4.6-plan 9.4, 9.5)");
        let mut s = Settings::default();
        s.performance.mode = "high".to_string();
        s.performance.battery_mode = "low".to_string();
        let ac = PerfContext {
            has_battery: true,
            on_battery: false,
            ..Default::default()
        };
        let bat = PerfContext {
            has_battery: true,
            on_battery: true,
            ..Default::default()
        };
        let mut eff_ac = s.clone();
        apply(&mut eff_ac, &ac);
        assert_eq!(1_500, eff_ac.capture.interval_ms);

        let mut eff_bat = s;
        apply(&mut eff_bat, &bat);
        assert_eq!(4_000, eff_bat.capture.interval_ms);
        assert_eq!(PerfMode::Low, active_mode(&eff_bat.performance, &bat));
    }

    #[test]
    fn plug_in_switches_back() {
        let _why = br_testwhy::why!("documented: plugging a battery PC back into AC restores performance.mode (v0.4.6-plan 9.4, 9.5)");
        let mut s = Settings::default();
        s.performance.mode = "highest".to_string();
        s.performance.battery_mode = "throttled".to_string();
        let bat = PerfContext {
            has_battery: true,
            on_battery: true,
            ..Default::default()
        };
        let ac = PerfContext {
            has_battery: true,
            on_battery: false,
            ..Default::default()
        };
        let mut eff = s.clone();
        apply(&mut eff, &bat);
        assert_eq!(10_000, eff.capture.interval_ms);
        let mut eff2 = s;
        apply(&mut eff2, &ac);
        assert_eq!(1_000, eff2.capture.interval_ms);
        assert_eq!(PerfMode::Highest, active_mode(&eff2.performance, &ac));
    }

    #[test]
    fn no_battery_one_mode() {
        let _why = br_testwhy::why!("documented: PCs without a battery use performance.mode only and ignore batteryMode (v0.4.6-plan 9.4, 9.5)");
        let mut s = Settings::default();
        s.performance.mode = "high".to_string();
        s.performance.battery_mode = "throttled".to_string();
        let ctx = PerfContext {
            has_battery: false,
            on_battery: true,
            ..Default::default()
        };
        apply(&mut s, &ctx);
        assert_eq!(PerfMode::High, active_mode(&s.performance, &ctx));
        assert_eq!(1_500, s.capture.interval_ms);
    }

    #[test]
    fn gaming_laptop_with_battery_gets_battery_mode() {
        let _why = br_testwhy::why!("documented: any laptop with a battery uses performance.batteryMode on battery, even with a discrete GPU (v0.4.6-plan 9.4)");
        let mut s = Settings::default();
        s.performance.mode = "normal".to_string();
        s.performance.battery_mode = "low".to_string();
        let dgpu_power = crate::laptop_power::PowerState::new(true, true, true);
        assert!(!dgpu_power.power_limited);
        let ctx = PerfContext {
            has_battery: true,
            on_battery: dgpu_power.on_battery,
            ..Default::default()
        };
        apply(&mut s, &ctx);
        assert_eq!(PerfMode::Low, active_mode(&s.performance, &ctx));
        assert_eq!(4_000, s.capture.interval_ms);
    }

    #[test]
    fn estimate_needs_one_hour() {
        let _why = br_testwhy::why!("documented: per-mode daily storage estimate requires at least 1 hour of non-empty capture data (agents.md 2.2, 3.5)");
        let cur = Settings::default();
        let short = RecentUse {
            captures: 100,
            keyframe_bytes: 10_000_000,
            hours_covered: 0.9,
        };
        assert_eq!(None, estimate_per_day(&short, &cur, PerfMode::High));
        let empty = RecentUse {
            captures: 0,
            keyframe_bytes: 0,
            hours_covered: 12.0,
        };
        assert_eq!(None, estimate_per_day(&empty, &cur, PerfMode::High));
        let ok = RecentUse {
            captures: 100,
            keyframe_bytes: 10_000_000,
            hours_covered: 1.0,
        };
        assert!(estimate_per_day(&ok, &cur, PerfMode::Normal).is_some());
    }

    fn strip_mode_keys(v: &mut Value) {
        let Some(root) = v.as_object_mut() else {
            return;
        };
        for &full_key in MODE_KEYS.iter().chain(&["ocr.model", "inference.imageTokens"]) {
            if let Some((sec, field)) = full_key.split_once('.')
                && let Some(obj) = root.get_mut(sec).and_then(Value::as_object_mut)
            {
                obj.remove(field);
            }
        }
        if let Some(obj) = root.get_mut("performance").and_then(Value::as_object_mut) {
            obj.remove("mode");
        }
    }

    #[test]
    fn privacy_and_feature_keys_unchanged_by_modes() {
        let _why = br_testwhy::why!("documented: performance modes never change privacy, security, retention, storage or feature-enable keys (v0.4.6-plan 9.5, 9.7)");
        let mut base = Settings::default();
        base.privacy.pause_on_lock = false;
        base.privacy.redact_passwords = true;
        base.privacy.nsfw_filter = true;
        base.privacy.nsfw_level = "fast".to_string();
        base.privacy.nsfw_precision = "int8".to_string();
        base.retention.days = 90;
        base.storage.max_gb = 250;
        base.security.require_unlock = true;
        base.capture.monitors = vec![1];
        base.capture.event_triggers = false;
        base.capture.pause_on_fullscreen = false;
        base.replay.enabled = false;
        base.replay.seconds = 45;
        base.replay.layout = "perMonitor".to_string();
        base.replay.encoder = "cpu".to_string();
        base.ocr.engine = "windows".to_string();
        base.audio.system = true;
        base.audio.mic = true;
        base.governance.gpu_yield = "always".to_string();
        base.governance.pause_on_battery = true;

        let mut expected = serde_json::to_value(&base).unwrap();
        strip_mode_keys(&mut expected);
        let ctx = full_ctx();

        for m in PerfMode::ALL {
            let mut s = base.clone();
            s.performance.mode = m.as_str().to_string();
            apply(&mut s, &ctx);
            assert_eq!(base.privacy, s.privacy, "privacy changed in {}", m.as_str());
            assert_eq!(base.retention, s.retention, "retention changed in {}", m.as_str());
            assert_eq!(base.storage, s.storage, "storage changed in {}", m.as_str());
            assert_eq!(base.security, s.security, "security changed in {}", m.as_str());
            assert_eq!(base.capture.monitors, s.capture.monitors, "monitors in {}", m.as_str());
            assert_eq!(base.capture.event_triggers, s.capture.event_triggers, "eventTriggers in {}", m.as_str());
            assert_eq!(base.capture.pause_on_fullscreen, s.capture.pause_on_fullscreen, "pauseOnFullscreen in {}", m.as_str());
            assert_eq!(base.replay.enabled, s.replay.enabled, "replay.enabled in {}", m.as_str());
            assert_eq!(base.replay.seconds, s.replay.seconds, "replay.seconds in {}", m.as_str());
            assert_eq!(base.replay.layout, s.replay.layout, "replay.layout in {}", m.as_str());
            assert_eq!(base.replay.encoder, s.replay.encoder, "replay.encoder in {}", m.as_str());
            assert_eq!(base.ocr.engine, s.ocr.engine, "ocr.engine in {}", m.as_str());
            assert_eq!(base.audio.system, s.audio.system, "audio.system in {}", m.as_str());
            assert_eq!(base.audio.mic, s.audio.mic, "audio.mic in {}", m.as_str());
            assert_eq!(base.governance.gpu_yield, s.governance.gpu_yield, "gpuYield in {}", m.as_str());
            assert_eq!(base.governance.pause_on_battery, s.governance.pause_on_battery, "pauseOnBattery in {}", m.as_str());
            let mut stripped = serde_json::to_value(&s).unwrap();
            strip_mode_keys(&mut stripped);
            assert_eq!(expected, stripped, "non-mode keys changed in {}", m.as_str());
        }
    }

    #[test]
    fn nsfw_level_never_changed_by_modes() {
        let _why = br_testwhy::why!("documented: performance modes never alter privacy.nsfwLevel (v0.4.6-plan 9.7, agents.md 3.10)");
        let ctx = full_ctx();
        for level in crate::nsfw::NSFW_LEVELS {
            for m in PerfMode::ALL {
                let mut s = Settings::default();
                s.privacy.nsfw_level = level.to_string();
                s.performance.mode = m.as_str().to_string();
                apply(&mut s, &ctx);
                assert_eq!(level, s.privacy.nsfw_level, "{}", m.as_str());
            }
        }
    }
}
