// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use br_contracts::Settings;

use br_agent::worker::WorkerSettingsDiff;

#[test]
fn worker_side_settings_are_detected() {
    let _why = br_testwhy::why!("62f7d8f: WorkerSettingsDiff must detect worker-side setting changes for restart and ignore agent-only keys like nsfwThreshold (agents.md 2.3); A10: the worker picks models by capture.intervalMs, so it counts too");
    let a = Settings::default();
    assert_eq!(None, WorkerSettingsDiff::changed(&a, &Settings::default()));
    let mut b = Settings::default();
    b.ocr.languages = "en,vi".to_string();
    assert_eq!(Some("ocr.languages"), WorkerSettingsDiff::changed(&a, &b));
    let mut c = Settings::default();
    c.privacy.nsfw_device = "cpu".to_string();
    assert_eq!(
        Some("privacy.nsfwDevice"),
        WorkerSettingsDiff::changed(&a, &c)
    );
    let mut d = Settings::default();
    d.index.dim = 512;
    assert_eq!(Some("index.dim"), WorkerSettingsDiff::changed(&a, &d));
    let mut e = Settings::default();
    e.privacy.nsfw_threshold = 0.5;
    assert_eq!(None, WorkerSettingsDiff::changed(&a, &e));
    e.capture.interval_ms = 5000;
    assert_eq!(Some("perf.captureIntervalMs"), WorkerSettingsDiff::changed(&a, &e));

    let mut f = Settings::default();
    f.privacy.nsfw_level = "balanced".to_string();
    assert_eq!(Some("privacy.nsfwLevel"), WorkerSettingsDiff::changed(&a, &f));

    let mut g = Settings::default();
    g.privacy.nsfw_precision = "int8".to_string();
    assert_eq!(Some("privacy.nsfwPrecision"), WorkerSettingsDiff::changed(&a, &g));

    let mut h = Settings::default();
    h.inference.embedding_model = "siglip2".to_string();
    assert_eq!(
        Some("inference.embeddingModel"),
        WorkerSettingsDiff::changed(&a, &h)
    );
}

#[test]
fn worker_settings_argument_carries_the_agents_worker_keys_only() {
    let _why = br_testwhy::why!("PRIVACY / 62f7d8f: worker stdin JSON must carry only the explicit worker key allowlist, excluding ai, capture, and privacy.denyProcesses (agents.md 2.3)");
    let mut s = Settings::default();
    s.index.dim = 512;
    s.inference.device = "cpu".to_string();
    s.ocr.languages = "en,vi".to_string();
    let json = WorkerSettingsDiff::json(&s);
    let root: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(512, root["index"]["dim"].as_i64().unwrap());
    assert_eq!("cpu", root["inference"]["device"].as_str().unwrap());
    assert_eq!("en,vi", root["ocr"]["languages"].as_str().unwrap());
    assert!(root["governance"]["ecoQos"].is_boolean());
    assert!(root.get("ai").is_none());
    assert!(root.get("capture").is_none());
    assert!(root["privacy"].get("denyProcesses").is_none());

    let back: Settings = serde_json::from_str(&json).unwrap();
    assert_eq!(None, WorkerSettingsDiff::changed(&s, &back));
}

#[test]
fn worker_settings_keys_are_pinned() {
    let _why = br_testwhy::why!("documented: WorkerSettingsDiff::KEY_NAMES is test-pinned to the exact worker stdin contract so worker keys cannot drift silently (agents.md 2.3)");
    assert_eq!(
        &[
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
        ],
        WorkerSettingsDiff::KEY_NAMES
    );
}

#[test]
fn laptop_mode_goes_to_the_worker_and_restarts_it() {
    let _why = br_testwhy::why!("documented: inference.laptopMode is forwarded to worker stdin and triggers worker restart on change (e402bbb, agents.md 2.3)");
    let a = Settings::default();
    let mut b = a.clone();
    b.inference.laptop_mode = "igpuOnAcOnly".into();
    assert_eq!(Some("inference.laptopMode"), WorkerSettingsDiff::changed(&a, &b));
    let root: serde_json::Value = serde_json::from_str(&WorkerSettingsDiff::json(&b)).unwrap();
    assert_eq!("igpuOnAcOnly", root["inference"]["laptopMode"].as_str().unwrap());
}

#[test]
fn cpu_threads_goes_to_the_worker_and_restarts_it() {
    let _why = br_testwhy::why!("documented: inference.cpuThreads is forwarded to worker stdin and triggers worker restart on change (14e8115, agents.md 2.3)");
    let a = Settings::default();
    let mut b = a.clone();
    b.inference.cpu_threads = 6;
    assert_eq!(Some("inference.cpuThreads"), WorkerSettingsDiff::changed(&a, &b));
    let root: serde_json::Value = serde_json::from_str(&WorkerSettingsDiff::json(&b)).unwrap();
    assert_eq!(6, root["inference"]["cpuThreads"].as_i64().unwrap());
    let root: serde_json::Value = serde_json::from_str(&WorkerSettingsDiff::json(&a)).unwrap();
    assert_eq!(0, root["inference"]["cpuThreads"].as_i64().unwrap());
}

#[test]
fn automatic_image_tokens_sends_concrete_budget_to_worker() {
    let _why = br_testwhy::why!("documented: inference.imageTokens=0 resolves to 140 tokens, an old benchmark no longer chooses the budget (0.8.0 Auto hardware) and perf.captureMonitors reflects selected monitors (752cf13, agents.md 3.2)");
    use br_contracts::{BenchReport, BenchResult, HardwareInfo, TokenBench};
    use chrono::Utc;

    let s = Settings::default();
    assert_eq!(0, s.inference.image_tokens);

    let root: serde_json::Value = serde_json::from_str(&WorkerSettingsDiff::json(&s)).unwrap();
    assert_eq!(140, root["inference"]["imageTokens"].as_i64().unwrap());

    let fast = BenchReport {
        ts: Utc::now(),
        took_ms: 100,
        hardware: HardwareInfo::default(),
        inference: Some(BenchResult {
            chosen: "GPU".to_string(),
            devices: Vec::new(),
            tokens: Some(vec![
                TokenBench { device: "GPU".to_string(), image_tokens: 70, image_ms: 40.0 },
                TokenBench { device: "GPU".to_string(), image_tokens: 140, image_ms: 80.0 },
                TokenBench { device: "GPU".to_string(), image_tokens: 280, image_ms: 160.0 },
            ]),
            chosen_adapter: None,
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        }),
        encoders: Vec::new(),
        capture: None,
        search: None,
        recommendations: Vec::new(),
        cpu_threads: None,
        replay_skipped: false,
        undo: None,
    };
    let root_fast: serde_json::Value =
        serde_json::from_str(&WorkerSettingsDiff::json_with_bench(&s, Some(&fast))).unwrap();
    assert_eq!(140, root_fast["inference"]["imageTokens"].as_i64().unwrap());

    let mut cpu = s.clone();
    cpu.inference.device = "cpu".to_string();
    let root_cpu: serde_json::Value =
        serde_json::from_str(&WorkerSettingsDiff::json_with_bench(&cpu, Some(&fast))).unwrap();
    assert_eq!(140, root_cpu["inference"]["imageTokens"].as_i64().unwrap());
    assert_eq!(
        Some("inference.device"),
        WorkerSettingsDiff::changed_with_bench(&s, &cpu, Some(&fast))
    );

    let mut three = fast.clone();
    three.hardware.monitors = (0..3)
        .map(|index| br_contracts::MonitorInfo {
            index,
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            adapter: String::new(),
        })
        .collect();
    let root3: serde_json::Value =
        serde_json::from_str(&WorkerSettingsDiff::json_with_monitors(&s, Some(&three), &[])).unwrap();
    assert_eq!(3, root3["perf"]["captureMonitors"].as_i64().unwrap(), "empty list = all monitors");
    let mut one = s.clone();
    one.capture.monitors = vec![1];
    let root1: serde_json::Value =
        serde_json::from_str(&WorkerSettingsDiff::json_with_monitors(&one, Some(&three), &[])).unwrap();
    assert_eq!(1, root1["perf"]["captureMonitors"].as_i64().unwrap());
    let now: serde_json::Value =
        serde_json::from_str(&WorkerSettingsDiff::json_with_monitors(&s, Some(&three), &[0, 1])).unwrap();
    assert_eq!(
        2,
        now["perf"]["captureMonitors"].as_i64().unwrap(),
        "A10: monitors present now win over the benchmark's list"
    );
}

#[test]
fn developer_mode_restarts_worker_and_relaxes_unlock_until_turned_off() {
    let _why = br_testwhy::why!("documented: developer.mode restarts worker and relaxes security.requireUnlock only while both the setting and HKLM flag are active (caab73c, f5fa109, agents.md 3.2)");
    use br_agent::host::ReadGate;

    let mut s = Settings::default();
    assert!(s.security.require_unlock);
    let gate = ReadGate::new();

    assert!(!gate.is_ui_open(br_contracts::developer::effective_require_unlock(&s)));
    assert!(!gate.is_open(br_contracts::developer::effective_require_unlock(&s)));

    let mut on = s.clone();
    on.developer.mode = true;
    assert_eq!(Some("developer.mode"), WorkerSettingsDiff::changed(&s, &on));
    let root: serde_json::Value = serde_json::from_str(&WorkerSettingsDiff::json(&on)).unwrap();
    assert_eq!(Some(true), root["developer"]["mode"].as_bool());
    br_contracts::developer::with_machine_flag_override(false, || {
        assert!(!gate.is_ui_open(br_contracts::developer::effective_require_unlock(&on)));
        assert!(!gate.is_open(br_contracts::developer::effective_require_unlock(&on)));
    });
    br_contracts::developer::with_machine_flag_override(true, || {
        assert!(gate.is_ui_open(br_contracts::developer::effective_require_unlock(&on)));
        assert!(gate.is_open(br_contracts::developer::effective_require_unlock(&on)));
    });
    assert!(on.security.require_unlock);

    s.developer.mode = false;
    assert_eq!(Some("developer.mode"), WorkerSettingsDiff::changed(&on, &s));
    br_contracts::developer::with_machine_flag_override(true, || {
        assert!(!gate.is_ui_open(br_contracts::developer::effective_require_unlock(&s)));
        assert!(!gate.is_open(br_contracts::developer::effective_require_unlock(&s)));
    });
}
