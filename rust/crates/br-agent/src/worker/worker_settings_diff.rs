// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Worker-side settings diff and partial JSON extraction (`WorkerSettingsDiff.cs`).

use br_contracts::placement::auto_placement_on;
use br_contracts::{BenchReport, Settings};
use br_core::Recommender;
use serde_json::{Map, Value};

pub struct WorkerSettingsDiff;

impl WorkerSettingsDiff {
    pub const KEY_NAMES: &'static [&'static str] = &[
        "inference.device",
        "inference.runtime",
        "inference.gpuAdapter",
        "inference.modelDir",
        "inference.imageTokens",
        "inference.idleExitS",
        "inference.fake",
        "developer.mode",
        "inference.laptopMode",
        "inference.cpuThreads",
        "index.dim",
        "audio.language",
        "audio.whisperModel",
        "governance.ecoQos",
        "security.memoryIsolation",
        "log.level",
        "privacy.nsfwFilter",
        "privacy.nsfwLevel",
        "privacy.nsfwPrecision",
        "privacy.nsfwDevice",
        "privacy.nsfwGpuAdapter",
        "ocr.enabled",
        "ocr.engine",
        "ocr.languages",
        "ocr.device",
        "ocr.model",
        "ocr.precision",
        "inference.edition",
        "inference.embeddingPrecision",
        "inference.embeddingModel",
        "inference.nerPrecision",
        "inference.residencyEnabled",
        "inference.amdExperimental",
        "perf.workerEcoQos",
        "perf.workerPriority",
        "perf.workerMemoryLow",
        "perf.cpuThreadsRule",
        "perf.ocrPrecisionBest",
        "perf.whisperCap",
        "perf.mode",
        "perf.audio",
        "perf.captureMonitors",
        "perf.captureIntervalMs",
    ];

    pub fn resolved(s: &Settings, bench: Option<&BenchReport>) -> Settings {
        let mut out = s.clone();
        let bench = bench.filter(|_| !auto_placement_on());
        if s.inference.image_tokens == 0 {
            out.inference.image_tokens = Recommender::resolve_image_tokens(s, bench)
                .max(s.budget.image_tokens_floor);
        }
        if auto_placement_on() {
            out.inference.amd_experimental = s.inference.amd_packages_allowed();
        }
        out
    }

    pub fn changed(a: &Settings, b: &Settings) -> Option<&'static str> {
        Self::changed_with_bench(a, b, None)
    }

    pub fn changed_with_bench(
        a: &Settings,
        b: &Settings,
        bench: Option<&BenchReport>,
    ) -> Option<&'static str> {
        Self::all_changed(a, b, bench).first().copied()
    }

    pub fn all_changed(a: &Settings, b: &Settings, bench: Option<&BenchReport>) -> Vec<&'static str> {
        let ra = Self::resolved(a, bench);
        let rb = Self::resolved(b, bench);
        let attached = attached_monitors(&crate::native::attached_monitors(), bench);
        let changed = |key: &&&'static str| get_key(&ra, key, &attached) != get_key(&rb, key, &attached);
        Self::KEY_NAMES.iter().filter(changed).copied().collect()
    }

    pub fn json(s: &Settings) -> String {
        Self::json_with_bench(s, None)
    }

    // PRIVACY: Forward only the explicit KEY_NAMES allowlist to the worker so cloud keys and unrelated settings stay in the agent.
    pub fn json_with_bench(s: &Settings, bench: Option<&BenchReport>) -> String {
        Self::json_with_monitors(s, bench, &crate::native::attached_monitors())
    }

    pub fn json_with_monitors(s: &Settings, bench: Option<&BenchReport>, present: &[i32]) -> String {
        let resolved = Self::resolved(s, bench);
        let full = serde_json::to_value(&resolved).unwrap_or(Value::Object(Map::new()));
        let mut out = Map::new();
        for &key in Self::KEY_NAMES {
            let Some((section, name)) = key.split_once('.') else {
                continue;
            };
            if section == "perf" {
                continue;
            }
            let Some(val) = full.get(section).and_then(|sec| sec.get(name)) else {
                continue;
            };
            let dst = out
                .entry(section.to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(map) = dst {
                map.insert(name.to_string(), val.clone());
            }
        }
        let mut perf = Map::new();
        perf.insert(
            "workerEcoQos".to_string(),
            Value::Bool(resolved.budget.worker_eco_qos),
        );
        perf.insert(
            "workerPriority".to_string(),
            Value::String(resolved.budget.worker_priority.as_str().to_string()),
        );
        perf.insert(
            "workerMemoryLow".to_string(),
            Value::Bool(resolved.budget.worker_memory_low),
        );
        perf.insert(
            "cpuThreadsRule".to_string(),
            Value::String(resolved.budget.cpu_threads_rule.as_str().to_string()),
        );
        perf.insert(
            "ocrPrecisionBest".to_string(),
            Value::Bool(resolved.budget.ocr_precision_best),
        );
        perf.insert(
            "whisperCap".to_string(),
            Value::String(resolved.budget.whisper_rule.as_str().to_string()),
        );
        perf.insert(
            "mode".to_string(),
            Value::String(resolved.budget.mode.as_str().to_string()),
        );
        perf.insert(
            "audio".to_string(),
            Value::Bool(resolved.audio.system || resolved.audio.mic),
        );
        perf.insert(
            "captureMonitors".to_string(),
            Value::from(br_contracts::model_pick::captured_monitors(
                &attached_monitors(present, bench),
                &resolved.capture.monitors,
            )),
        );
        perf.insert(
            "captureIntervalMs".to_string(),
            Value::from(resolved.capture.interval_ms),
        );
        out.insert("perf".to_string(), Value::Object(perf));
        serde_json::to_string(&Value::Object(out)).unwrap_or_else(|_| "{}".to_string())
    }
}

fn attached_monitors(present: &[i32], bench: Option<&BenchReport>) -> Vec<i32> {
    match bench {
        Some(b) if present.is_empty() => b.hardware.monitors.iter().map(|m| m.index).collect(),
        _ => present.to_vec(),
    }
}

fn get_key(s: &Settings, key: &str, attached: &[i32]) -> String {
    match key {
        "inference.device" => s.inference.device.clone(),
        "inference.runtime" => s.inference.runtime.clone(),
        "inference.gpuAdapter" => s.inference.gpu_adapter.clone(),
        "inference.modelDir" => s.inference.model_dir.clone(),
        "inference.imageTokens" => s.inference.image_tokens.to_string(),
        "inference.idleExitS" => s.inference.idle_exit_s.to_string(),
        "inference.fake" => s.inference.fake.to_string(),
        "developer.mode" => s.developer.mode.to_string(),
        "inference.laptopMode" => s.inference.laptop_mode.clone(),
        "inference.cpuThreads" => s.inference.cpu_threads.to_string(),
        "index.dim" => s.index.dim.to_string(),
        "audio.language" => s.audio.language.clone(),
        "audio.whisperModel" => s.audio.whisper_model.clone(),
        "governance.ecoQos" => s.governance.eco_qos.to_string(),
        "security.memoryIsolation" => s.security.memory_isolation.to_string(),
        "log.level" => s.log.level.clone(),
        "privacy.nsfwFilter" => s.privacy.nsfw_filter.to_string(),
        "privacy.nsfwLevel" => s.privacy.nsfw_level.clone(),
        "privacy.nsfwPrecision" => s.privacy.nsfw_precision.clone(),
        "privacy.nsfwDevice" => s.privacy.nsfw_device.clone(),
        "privacy.nsfwGpuAdapter" => s.privacy.nsfw_gpu_adapter.clone(),
        "ocr.enabled" => s.ocr.enabled.to_string(),
        "ocr.engine" => s.ocr.engine.clone(),
        "ocr.languages" => s.ocr.languages.clone(),
        "ocr.device" => s.ocr.device.clone(),
        "ocr.model" => s.ocr.model.clone(),
        "ocr.precision" => s.ocr.precision.clone(),
        "inference.edition" => s.inference.edition.clone(),
        "inference.embeddingPrecision" => s.inference.embedding_precision.clone(),
        "inference.embeddingModel" => s.inference.embedding_model.clone(),
        "inference.nerPrecision" => s.inference.ner_precision.clone(),
        "inference.residencyEnabled" => s.inference.residency_enabled.to_string(),
        "inference.amdExperimental" => s.inference.amd_experimental.to_string(),
        "perf.workerEcoQos" => s.budget.worker_eco_qos.to_string(),
        "perf.workerPriority" => s.budget.worker_priority.as_str().to_string(),
        "perf.workerMemoryLow" => s.budget.worker_memory_low.to_string(),
        "perf.cpuThreadsRule" => s.budget.cpu_threads_rule.as_str().to_string(),
        "perf.ocrPrecisionBest" => s.budget.ocr_precision_best.to_string(),
        "perf.whisperCap" => s.budget.whisper_rule.as_str().to_string(),
        "perf.mode" => s.budget.mode.as_str().to_string(),
        "perf.audio" => (s.audio.system || s.audio.mic).to_string(),
        "perf.captureMonitors" => {
            br_contracts::model_pick::captured_monitors(attached, &s.capture.monitors).to_string()
        }
        "perf.captureIntervalMs" => s.capture.interval_ms.to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use br_contracts::{PerfContext, PerfMode, performance};

    use super::*;

    #[test]
    fn mode_switch_restarts_only_for_restart_keys() {
        let _why = br_testwhy::why!("documented: WorkerSettingsDiff triggers idle worker restart only when worker-side settings or perf keys change, not agent-only keys (0eacca9, agents.md 2.3)");
        let mut high = Settings::default();
        high.performance.mode = PerfMode::High.as_str().to_string();
        performance::apply(&mut high, &PerfContext::default());

        let mut highest = Settings::default();
        highest.performance.mode = PerfMode::Highest.as_str().to_string();
        performance::apply(&mut highest, &PerfContext::default());

        assert!(WorkerSettingsDiff::changed(&high, &highest).is_some());

        let mut interval_only = high.clone();
        interval_only.capture.interval_ms = 5_000;
        assert_eq!(
            Some("perf.captureIntervalMs"),
            WorkerSettingsDiff::changed(&high, &interval_only)
        );
        let mut agent_only = high.clone();
        agent_only.retention.days += 1;
        assert_eq!(None, WorkerSettingsDiff::changed(&high, &agent_only));
    }

    #[test]
    fn monitor_choice_restarts_the_worker_when_the_number_changes() {
        let _why = br_testwhy::why!("A10: a change of captured monitors or capture interval never reached the running worker, which kept picking models for the old keyframe rate; both keys are part of the settings diff");
        let key = |monitors: &[i32]| {
            let mut s = Settings::default();
            s.capture.monitors = monitors.to_vec();
            get_key(&s, "perf.captureMonitors", &[0, 1, 2])
        };
        assert_eq!("3", key(&[]));
        assert_eq!("1", key(&[0]));
        assert_eq!(key(&[0]), key(&[2]), "the worker only needs the number");
        assert_eq!("2", key(&[0, 1]));
    }
}
