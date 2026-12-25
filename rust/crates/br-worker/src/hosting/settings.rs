// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::io::Read;
use std::path::{Path, PathBuf};

pub(crate) use br_contracts::strip_jsonc;
use br_contracts::{
    DataPaths, Settings, WhisperLanguages, full_path, merge_section, parse_jsonc_object,
};
use serde_json::Value;

use crate::hosting::Log;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSettings {
    pub fake: bool,
    pub device: String,
    pub runtime: String,
    pub model_dir: PathBuf,
    pub image_tokens: i32,
    pub image_tokens_auto: bool,
    pub idle_exit_s: i32,
    pub dim: i32,
    pub audio_language: String,
    pub whisper_model: String,
    pub memory_isolation: bool,
    pub log_level: String,
    pub nsfw_filter: bool,
    pub nsfw_level: String,
    pub nsfw_precision: String,
    pub nsfw_device: String,
    pub nsfw_gpu_adapter: String,
    pub gpu_adapter: String,
    pub ocr_enabled: bool,
    pub ocr_engine: String,
    pub ocr_languages: String,
    pub ocr_device: String,
    pub laptop_mode: String,
    pub cpu_threads: i32,
    pub ocr_model: String,
    pub ocr_precision: String,
    pub lite_edition: bool,
    pub embedding_precision: String,
    pub embedding_model: String,
    pub ner_precision: String,
    pub residency_enabled: bool,
    pub amd_experimental: bool,
    pub worker_eco_qos: bool,
    pub worker_priority: br_contracts::WorkerPriority,
    pub worker_memory_low: bool,
    pub cpu_threads_rule: br_contracts::ThreadsRule,
    pub ocr_precision_best: bool,
    pub capture_monitors: i32,
    pub capture_interval_ms: i32,
    pub whisper_cap: br_contracts::WhisperRule,
    pub perf_mode: br_contracts::performance::PerfMode,
    pub audio_on: bool,
}

impl WorkerSettings {
    pub const OCR_DEVICES: [&'static str; 5] = ["auto", "npu", "igpu", "gpu", "cpu"];
    pub const DIMS: [i32; 3] = [768, 512, 256];
    pub const TOKEN_BUDGETS: [i32; 3] = [70, 140, 280];
    pub const DEVICE_VALUES: [&'static str; 4] = ["auto", "npu", "gpu", "cpu"];
    pub const NSFW_DEVICE_VALUES: [&'static str; 5] = ["auto", "npu", "igpu", "gpu", "cpu"];

    pub const MAX_AGENT_INPUT_BYTES: usize = 64 * 1024;

    pub fn load(home: &Path) -> Self {
        let file = DataPaths::settings_file(home);
        let checked_strongest = || {
            let mut s = Settings::default();
            s.privacy.nsfw_level = br_contracts::nsfw::LEVEL_BEFORE_080.to_string();
            s
        };
        let s = if file.exists() {
            match std::fs::read_to_string(&file) {
                Ok(text) => match Self::parse(&text) {
                    Ok(parsed) => parsed,
                    Err(why) => {
                        Log::warn(&format!("settings.json unreadable ({why}); using defaults"));
                        checked_strongest()
                    }
                },
                Err(e) => {
                    Log::warn(&format!(
                        "settings.json unreadable ({}); using defaults",
                        e.kind()
                    ));
                    checked_strongest()
                }
            }
        } else if DataPaths::settings_guard_file(home).exists() {
            checked_strongest()
        } else {
            Settings::default()
        };
        Self::from(&s, home)
    }

    pub fn read_agent_input<R: Read>(input: &mut R) -> Result<String, String> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match input.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if buf.len() + n > Self::MAX_AGENT_INPUT_BYTES {
                        return Err(format!("larger than {} bytes", Self::MAX_AGENT_INPUT_BYTES));
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        if buf.is_empty() {
            return Err("missing".to_string());
        }
        String::from_utf8(buf).map_err(|_| "InvalidUtf8".to_string())
    }

    pub fn try_from_json(json: &str, home: &Path) -> Result<Self, String> {
        let obj = parse_jsonc_object(json)?;
        let s = Self::parse(json)?;
        let mut out = Self::from(&s, home);
        if let Some(Value::Object(perf)) = obj.get("perf") {
            if let Some(v) = perf.get("workerEcoQos").and_then(Value::as_bool) {
                out.worker_eco_qos = v;
            }
            if let Some(v) = perf.get("workerPriority").and_then(Value::as_str) {
                out.worker_priority = br_contracts::WorkerPriority::parse(v);
            }
            if let Some(v) = perf.get("workerMemoryLow").and_then(Value::as_bool) {
                out.worker_memory_low = v;
            }
            if let Some(v) = perf.get("cpuThreadsRule").and_then(Value::as_str) {
                out.cpu_threads_rule = br_contracts::ThreadsRule::parse(v);
            }
            if let Some(v) = perf.get("ocrPrecisionBest").and_then(Value::as_bool) {
                out.ocr_precision_best = v;
            }
            if let Some(v) = perf.get("whisperCap").and_then(Value::as_str) {
                out.whisper_cap = br_contracts::WhisperRule::parse(v);
            }
            if let Some(v) = perf.get("audio").and_then(Value::as_bool) {
                out.audio_on = v;
            }
            if let Some(v) = perf.get("mode").and_then(Value::as_str) {
                out.perf_mode = br_contracts::performance::PerfMode::parse(v);
            }
            if let Some(v) = perf.get("captureMonitors").and_then(Value::as_i64) {
                out.capture_monitors = i32::try_from(v).unwrap_or(1).max(1);
            }
            if let Some(v) = perf.get("captureIntervalMs").and_then(Value::as_i64) {
                out.capture_interval_ms = i32::try_from(v).unwrap_or(out.capture_interval_ms);
            }
        }
        Ok(out)
    }

    pub fn parse(json: &str) -> Result<Settings, String> {
        let obj = parse_jsonc_object(json)?;
        let level_before_080 = br_contracts::nsfw::LEVEL_BEFORE_080.to_string();
        let has_level = obj
            .get("privacy")
            .and_then(|p| p.get("nsfwLevel"))
            .is_some_and(Value::is_string);
        if let Ok(mut whole) = serde_json::from_value::<Settings>(Value::Object(obj.clone())) {
            if !has_level {
                whole.privacy.nsfw_level = level_before_080;
            }
            return Ok(whole);
        }

        let warn = |section_name: &str, key: &str| {
            Log::warn(&format!(
                "settings: {section_name}.{key} unreadable, default kept"
            ));
        };
        let mut out = Settings::default();
        out.privacy.nsfw_level = level_before_080;
        for (section, sec_val) in obj {
            let Value::Object(sec_map) = sec_val else {
                continue;
            };
            match section.as_str() {
                "index" => merge_section("index", sec_map, &mut out.index, warn),
                "audio" => merge_section("audio", sec_map, &mut out.audio, warn),
                "privacy" => merge_section("privacy", sec_map, &mut out.privacy, warn),
                "inference" => merge_section("inference", sec_map, &mut out.inference, warn),
                "governance" => merge_section("governance", sec_map, &mut out.governance, warn),
                "security" => merge_section("security", sec_map, &mut out.security, warn),
                "log" => merge_section("log", sec_map, &mut out.log, warn),
                "ocr" => merge_section("ocr", sec_map, &mut out.ocr, warn),
                "developer" => merge_section("developer", sec_map, &mut out.developer, warn),
                "capture" => merge_section("capture", sec_map, &mut out.capture, warn),
                "performance" => merge_section("performance", sec_map, &mut out.performance, warn),
                _ => {}
            }
        }
        Ok(out)
    }

    pub fn from(s: &Settings, home: &Path) -> Self {
        let inf = &s.inference;
        let device_norm = inf.device.trim().to_ascii_lowercase();
        let device = if Self::DEVICE_VALUES.contains(&device_norm.as_str()) {
            device_norm
        } else {
            "auto".to_string()
        };
        let rt_norm = inf.runtime.trim().to_ascii_lowercase();
        let runtime = if br_contracts::settings::INFERENCE_RUNTIMES.contains(&rt_norm.as_str()) {
            rt_norm
        } else {
            "auto".to_string()
        };
        let image_tokens_auto = inf.image_tokens == 0;
        let image_tokens = if Self::TOKEN_BUDGETS.contains(&inf.image_tokens) {
            inf.image_tokens
        } else {
            br_contracts::IMAGE_TOKEN_FALLBACK
        };
        let dim = if Self::DIMS.contains(&s.index.dim) {
            s.index.dim
        } else {
            768
        };
        let idle_exit_s = inf.idle_exit_s.clamp(10, 3600);
        let raw_model_dir = DataPaths::models_dir(home, s);
        let model_dir = full_path(&raw_model_dir).unwrap_or(raw_model_dir);

        let lang_norm = s.audio.language.trim().to_ascii_lowercase();
        let audio_language = if lang_norm.is_empty() || !WhisperLanguages::is_valid(&lang_norm) {
            "auto".to_string()
        } else {
            lang_norm
        };
        let wm_norm = s.audio.whisper_model.trim().to_ascii_lowercase();
        let whisper_model = if br_contracts::settings::WHISPER_MODELS.contains(&wm_norm.as_str()) {
            wm_norm
        } else {
            "auto".to_string()
        };

        let pv = &s.privacy;
        let nsfw_level_norm = pv.nsfw_level.trim().to_ascii_lowercase();
        let nsfw_level = if br_contracts::nsfw::NSFW_LEVELS.contains(&nsfw_level_norm.as_str()) {
            nsfw_level_norm
        } else {
            "strongest".to_string()
        };
        let nsfw_prec_norm = pv.nsfw_precision.trim().to_ascii_lowercase();
        let nsfw_precision = if br_contracts::nsfw::NSFW_PRECISIONS.contains(&nsfw_prec_norm.as_str())
        {
            nsfw_prec_norm
        } else {
            "auto".to_string()
        };
        let nsfw_dev_norm = pv.nsfw_device.trim().to_ascii_lowercase();
        let nsfw_device = if Self::NSFW_DEVICE_VALUES.contains(&nsfw_dev_norm.as_str()) {
            nsfw_dev_norm
        } else {
            "auto".to_string()
        };
        let adapter_trim = pv.nsfw_gpu_adapter.trim();
        let adapter_len = adapter_trim.encode_utf16().count();
        let nsfw_gpu_adapter = if adapter_len == 0 || adapter_len > 128 {
            "auto".to_string()
        } else {
            adapter_trim.to_string()
        };
        let gpu_trim = inf.gpu_adapter.trim();
        let gpu_len = gpu_trim.encode_utf16().count();
        let gpu_adapter = if gpu_len == 0 || gpu_len > 128 {
            "auto".to_string()
        } else {
            gpu_trim.to_string()
        };

        let ocr = &s.ocr;
        let ocr_engine = if ocr.engine == "windows" {
            "windows".to_string()
        } else {
            "onnx".to_string()
        };
        let ocr_dev_norm = ocr.device.trim().to_ascii_lowercase();
        let ocr_device = if Self::OCR_DEVICES.contains(&ocr_dev_norm.as_str()) {
            ocr_dev_norm
        } else {
            "auto".to_string()
        };
        let ocr_lang_trim = ocr.languages.trim();
        let ocr_languages =
            if ocr_lang_trim.is_empty() || ocr.languages.encode_utf16().count() > 128 {
                "auto".to_string()
            } else {
                ocr_lang_trim.to_string()
            };

        let laptop_mode = br_contracts::LaptopMode::parse(&inf.laptop_mode)
            .as_str()
            .to_string();

        let cpu_threads = if (0..=br_contracts::CPU_THREADS_MAX).contains(&inf.cpu_threads) {
            inf.cpu_threads
        } else {
            0
        };

        let release_build = br_integrity::is_release_build();
        if br_contracts::developer::ignored_stored_fake(s, release_build) {
            Log::warn("settings: inference.fake=true ignored in release build (use Developer Mode)");
        }
        let fake = br_contracts::developer::effective_fake_inference(s, release_build);

        Self {
            fake,
            device,
            runtime,
            model_dir,
            image_tokens,
            image_tokens_auto,
            idle_exit_s,
            dim,
            audio_language,
            whisper_model,
            memory_isolation: s.security.memory_isolation,
            log_level: s.log.level.to_ascii_lowercase(),
            nsfw_filter: pv.nsfw_filter,
            nsfw_level,
            nsfw_precision,
            nsfw_device,
            nsfw_gpu_adapter,
            gpu_adapter,
            ocr_enabled: ocr.enabled,
            ocr_engine,
            ocr_languages,
            ocr_device,
            ocr_model: if br_contracts::ocr_models::OCR_MODELS.contains(&ocr.model.trim()) {
                ocr.model.trim().to_string()
            } else {
                "auto".to_string()
            },
            ocr_precision: if br_contracts::ocr_models::OCR_PRECISIONS
                .contains(&ocr.precision.trim())
            {
                ocr.precision.trim().to_string()
            } else {
                "auto".to_string()
            },
            lite_edition: inf.edition.trim() == "lite",
            embedding_precision: if br_contracts::embedding_models::EMBEDDING_PRECISIONS
                .contains(&inf.embedding_precision.trim())
            {
                inf.embedding_precision.trim().to_string()
            } else {
                "auto".to_string()
            },
            embedding_model: if br_contracts::embedding_models::EMBEDDING_MODELS
                .contains(&inf.embedding_model.trim())
            {
                inf.embedding_model.trim().to_string()
            } else {
                "auto".to_string()
            },
            ner_precision: if br_contracts::ner_models::NER_PRECISIONS
                .contains(&inf.ner_precision.trim())
            {
                inf.ner_precision.trim().to_string()
            } else {
                "auto".to_string()
            },
            laptop_mode,
            cpu_threads,
            residency_enabled: inf.residency_enabled,
            amd_experimental: inf.amd_experimental,
            worker_eco_qos: s.budget.worker_eco_qos,
            worker_priority: s.budget.worker_priority,
            worker_memory_low: s.budget.worker_memory_low,
            cpu_threads_rule: s.budget.cpu_threads_rule,
            ocr_precision_best: s.budget.ocr_precision_best,
            capture_monitors: br_contracts::model_pick::captured_monitors(
                &(0..display_count()).collect::<Vec<i32>>(),
                &s.capture.monitors,
            ),
            capture_interval_ms: s.capture.interval_ms,
            whisper_cap: s.budget.whisper_rule,
            perf_mode: s.budget.mode,
            audio_on: s.audio.system || s.audio.mic,
        }
    }
}

fn display_count() -> i32 {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    unsafe extern "system" fn count(_: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> windows::core::BOOL {
        // SAFETY: EnumDisplayMonitors passes the valid stack &mut i32 from display_count and invokes count synchronously on this thread.
        unsafe {
            *(data.0 as *mut i32) += 1;
        }
        windows::core::BOOL(1)
    }
    let mut n = 0i32;
    // SAFETY: n stays alive on the stack for the synchronous EnumDisplayMonitors enumeration.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(count), LPARAM(&mut n as *mut i32 as isize));
    }
    n.max(1)
}
