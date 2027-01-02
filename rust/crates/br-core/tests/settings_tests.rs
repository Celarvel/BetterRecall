// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use br_contracts::{DataPaths, Settings};
use br_core::SettingsStore;
use common::TempHome;
use serde_json::Value;
use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

fn j(json: &str) -> Value {
    serde_json::from_str(json).expect("valid test json")
}

#[test]
fn missing_file_gives_defaults_and_writes_camel_case() {
    let _why = br_testwhy::why!("documented: missing settings.json writes camelCase defaults atomically without leaving a .tmp file (agents.md 3.10)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!(2000, s.current().capture.interval_ms);
    let text = fs::read_to_string(DataPaths::settings_file(h.path())).unwrap();
    assert!(text.contains("\"intervalMs\": 2000"), "text={text}");
    assert!(text.contains("\"keyProtection\": \"auto\""), "text={text}");
    let mut tmp = DataPaths::settings_file(h.path()).into_os_string();
    tmp.push(".tmp");
    assert!(!PathBuf::from(tmp).exists());
}

#[test]
fn try_update_merges_saves_and_raises_changed() {
    let _why = br_testwhy::why!("documented: SettingsStore::try_update merges partial JSON patches, persists atomically, and notifies on_changed listeners (agents.md 3.4)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    let seen = Arc::new(Mutex::new(None));
    let seen_c = seen.clone();
    s.on_changed(move |x| *seen_c.lock().unwrap() = Some(x.clone()));
    assert_eq!(
        None,
        s.try_update(&j(r#"{"capture":{"intervalMs":3000},"ipc":{"enabled":true}}"#))
    );
    assert_eq!(3000, s.current().capture.interval_ms);
    assert!(s.current().ipc.enabled);
    assert_eq!(1280, s.current().capture.max_width);
    assert!(seen.lock().unwrap().is_some());
    let reloaded = SettingsStore::load(h.path());
    assert_eq!(3000, reloaded.current().capture.interval_ms);
}

#[test]
fn try_update_rejects_bad_values_and_saves_nothing() {
    let _why = br_testwhy::why!("documented: SettingsStore::try_update rejects invalid setting values across sections without writing or notifying (agents.md 3.10)");
    let cases = [
        (r#"{"capture":{"intervalMs":499}}"#, "Invalid capture.intervalMs."),
        (r#"{"capture":{"intervalMs":60001}}"#, "Invalid capture.intervalMs."),
        (r#"{"capture":{"intervalMs":1.5}}"#, "Invalid capture.intervalMs."),
        (r#"{"capture":{"intervalMs":"2000"}}"#, "Invalid capture.intervalMs."),
        (r#"{"capture":{"maxWidth":639}}"#, "Invalid capture.maxWidth."),
        (r#"{"capture":{"dhashThreshold":33}}"#, "Invalid capture.dhashThreshold."),
        (r#"{"capture":{"dirtyMinPercent":100.5}}"#, "Invalid capture.dirtyMinPercent."),
        (r#"{"capture":{"monitors":[-1]}}"#, "Invalid capture.monitors."),
        (r#"{"keyframes":{"format":"png"}}"#, "Invalid keyframes.format."),
        (r#"{"keyframes":{"quality":29}}"#, "Invalid keyframes.quality."),
        (r#"{"keyframes":{"thumbCacheMb":1025}}"#, "Invalid keyframes.thumbCacheMb."),
        (r#"{"replay":{"seconds":14}}"#, "Invalid replay.seconds."),
        (r#"{"replay":{"fps":61}}"#, "Invalid replay.fps."),
        (r#"{"replay":{"fps":0}}"#, "Invalid replay.fps."),
        (r#"{"replay":{"bitrateKbps":499}}"#, "Invalid replay.bitrateKbps."),
        (r#"{"replay":{"encoder":"x264"}}"#, "Invalid replay.encoder."),
        (r#"{"replay":{"encoder":"av1_qsv"}}"#, "Invalid replay.encoder."),
        (r#"{"replay":{"encoderAdapter":""}}"#, "Invalid replay.encoderAdapter."),
        (r#"{"replay":{"encoderAdapter":"   "}}"#, "Invalid replay.encoderAdapter."),
        (r#"{"replay":{"layout":"grid"}}"#, "Invalid replay.layout."),
        (r#"{"replay":{"layout":"permonitor"}}"#, "Invalid replay.layout."),
        (r#"{"replay":{"resolution":"4k"}}"#, "Invalid replay.resolution."),
        (r#"{"replay":{"scalePercent":24}}"#, "Invalid replay.scalePercent."),
        (r#"{"replay":{"scalePercent":101}}"#, "Invalid replay.scalePercent."),
        (r#"{"replay":{"exportDir":"relative\\dir"}}"#, "Invalid replay.exportDir."),
        (r#"{"index":{"dim":128}}"#, "Invalid index.dim."),
        (r#"{"retention":{"days":0}}"#, "Invalid retention.days."),
        (r#"{"audio":{"language":"English"}}"#, "Invalid audio.language."),
        (r#"{"audio":{"maxSegmentS":31}}"#, "Invalid audio.maxSegmentS."),
        (r#"{"privacy":{"nsfwThreshold":0}}"#, "Invalid privacy.nsfwThreshold."),
        (r#"{"privacy":{"nsfwThreshold":1.0}}"#, "Invalid privacy.nsfwThreshold."),
        (r#"{"privacy":{"nsfwLevel":"max"}}"#, "Invalid privacy.nsfwLevel."),
        (r#"{"privacy":{"nsfwPrecision":"bf16"}}"#, "Invalid privacy.nsfwPrecision."),
        (r#"{"privacy":{"nsfwDevice":"tpu"}}"#, "Invalid privacy.nsfwDevice."),
        (r#"{"privacy":{"nsfwDevice":"NPU"}}"#, "Invalid privacy.nsfwDevice."),
        (r#"{"privacy":{"nsfwGpuAdapter":""}}"#, "Invalid privacy.nsfwGpuAdapter."),
        (r#"{"privacy":{"nsfwGpuAdapter":"   "}}"#, "Invalid privacy.nsfwGpuAdapter."),
        (r#"{"inference":{"gpuAdapter":""}}"#, "Invalid inference.gpuAdapter."),
        (r#"{"inference":{"gpuAdapter":"   "}}"#, "Invalid inference.gpuAdapter."),
        (r#"{"privacy":{"panicPurgeMinutes":1441}}"#, "Invalid privacy.panicPurgeMinutes."),
        (r#"{"security":{"unlockTimeoutMin":0}}"#, "Invalid security.unlockTimeoutMin."),
        (r#"{"security":{"foregroundRelockMin":20}}"#, "Invalid security.foregroundRelockMin."),
        (r#"{"security":{"foregroundRelockMin":0}}"#, "Invalid security.foregroundRelockMin."),
        (r#"{"security":{"backgroundRelockMin":1}}"#, "Invalid security.backgroundRelockMin."),
        (r#"{"security":{"backgroundRelockMin":-5}}"#, "Invalid security.backgroundRelockMin."),
        (r#"{"capture":{"monitors":[64]}}"#, "Invalid capture.monitors."),
        (r#"{"privacy":{"denyPathPrefixes":["x"]}}"#, "Invalid privacy.denyPathPrefixes."),
        (r#"{"inference":{"device":"tpu"}}"#, "Invalid inference.device."),
        (r#"{"inference":{"imageTokens":100}}"#, "Invalid inference.imageTokens."),
        (r#"{"inference":{"idleExitS":9}}"#, "Invalid inference.idleExitS."),
        (r#"{"governance":{"deferCpuPercent":9}}"#, "Invalid governance.deferCpuPercent."),
        (r#"{"security":{"keyProtection":"none"}}"#, "Invalid security.keyProtection."),
        (r#"{"hotkeys":{"search":"Space"}}"#, "Invalid hotkeys.search."),
        (r#"{"hotkeys":{"panic":"Ctrl+Hyper+X"}}"#, "Invalid hotkeys.panic."),
        (r#"{"hotkeys":{"timeline":"ctrl+alt+p"}}"#, "Invalid hotkeys.pause."),
        (r#"{"hotkeys":{"lock":"Lock"}}"#, "Invalid hotkeys.lock."),
        (r#"{"ipc":{"pipeName":"bad name"}}"#, "Invalid ipc.pipeName."),
        (r#"{"ipc":{"pipeName":"BetterRecall.ui"}}"#, "Invalid ipc.pipeName."),
        (r#"{"ipc":{"pipeName":"BetterRecall.mcp"}}"#, "Invalid ipc.pipeName."),
        (r#"{"ipc":{"maxResults":201}}"#, "Invalid ipc.maxResults."),
        (r#"{"ipc":{"maxResults":5}}"#, "Invalid ipc.maxResults."),
        (r#"{"ipc":{"defaultResults":51}}"#, "Invalid ipc.defaultResults."),
        (r#"{"ipc":{"maxResponseBytes":4095}}"#, "Invalid ipc.maxResponseBytes."),
        (r#"{"ipc":{"maxSearchPerMinute":601}}"#, "Invalid ipc.maxSearchPerMinute."),
        (r#"{"ipc":{"maxPauseS":59}}"#, "Invalid ipc.maxPauseS."),
        (r#"{"ipc":{"idleTimeoutS":3601}}"#, "Invalid ipc.idleTimeoutS."),
        (r#"{"ipc":{"allowClients":["notabs.exe"]}}"#, "Invalid ipc.allowClients."),
        (r#"{"keyframes":{"maxGb":20}}"#, "Invalid keyframes.maxGb."),
        (r#"{"keyframes":{"format":"heic"}}"#, "Invalid keyframes.format."),
        (r#"{"storage":{"minFreeGb":-1}}"#, "Invalid storage.minFreeGb."),
        (r#"{"storage":{"maxGb":0}}"#, "Invalid storage.maxGb."),
        (r#"{"storage":{"overwrite":1}}"#, "Invalid storage.overwrite."),
        (
            r#"{"retention":{"progressiveAfterDays":-1}}"#,
            "Invalid retention.progressiveAfterDays.",
        ),
        (
            r#"{"retention":{"progressiveOverDays":0}}"#,
            "Invalid retention.progressiveOverDays.",
        ),
        (r#"{"log":{"level":"trace"}}"#, "Invalid log.level."),
        (r#"{"capture":{"nope":1}}"#, "Invalid capture.nope."),
        (r#"{"nosection":{}}"#, "Invalid nosection."),
        (r#"{"capture":5}"#, "Invalid capture."),
        (r#"[1]"#, "Invalid JSON."),
    ];
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    let before = fs::read_to_string(DataPaths::settings_file(h.path())).unwrap();
    let changed = Arc::new(AtomicBool::new(false));
    let changed_c = changed.clone();
    s.on_changed(move |_| changed_c.store(true, Ordering::SeqCst));
    for (json, error) in cases {
        assert_eq!(
            Some(error.to_string()),
            s.try_update(&j(json)),
            "json={json}"
        );
        assert!(!changed.load(Ordering::SeqCst), "json={json}");
        assert_eq!(
            before,
            fs::read_to_string(DataPaths::settings_file(h.path())).unwrap()
        );
    }
}

#[test]
fn hotkey_format() {
    let _why = br_testwhy::why!("documented: hotkeys require modifier plus valid key and reject duplicates, bare keys, or unknown keys (agents.md 3.10)");
    let cases = [
        ("Ctrl+Alt+Space", true),
        ("Ctrl+Alt+Shift+X", true),
        ("Win+F12", true),
        ("Ctrl+=", true),
        (r"Ctrl+Alt+\", true),
        ("Alt+NumPad5", true),
        ("Ctrl+Enter", false),
        ("Ctrl+F25", false),
        ("Ctrl+", false),
        ("Ctrl+Ctrl+X", false),
        ("X", false),
        ("", false),
    ];
    for (hk, ok) in cases {
        assert_eq!(ok, SettingsStore::valid_hotkey(hk), "hk={hk}");
    }
}

#[test]
fn hotkeys_may_be_unassigned_and_new_actions_default_empty() {
    let _why = br_testwhy::why!("documented: timeline, home, and lock hotkeys default empty and any hotkey may be cleared to empty (agents.md 3.10)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!("", s.current().hotkeys.timeline);
    assert_eq!("", s.current().hotkeys.home);
    assert_eq!("", s.current().hotkeys.lock);
    assert_eq!(
        None,
        s.try_update(&j(r#"{"hotkeys":{"panic":"","lock":"Ctrl+Alt+L"}}"#))
    );
    assert_eq!("", s.current().hotkeys.panic);
    assert_eq!("Ctrl+Alt+L", s.current().hotkeys.lock);
    assert!(s.current().ui.search_always_on_top);
    assert!(s.current().ui.start_minimized);
}

#[test]
fn replay_keys_accept_spec_values() {
    let _why = br_testwhy::why!("documented: replay encoder, encoderAdapter, layout, resolution, scalePercent, and fps accept documented spec values (agents.md 3.10)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!(
        None,
        s.try_update(&j(
            r#"{"replay":{"encoder":"hevc","encoderAdapter":"Intel(R) Graphics","layout":"perMonitor","resolution":"scale","scalePercent":25,"fps":144}}"#
        ))
    );
}

#[test]
fn nsfw_gate_keys_accept_spec_values() {
    let _why = br_testwhy::why!("documented: privacy NSFW level, precision, device, threshold, and gpuAdapter defaults and valid values (agents.md 3.10, db46e7e)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!("balanced", s.current().privacy.nsfw_level);
    assert_eq!("auto", s.current().privacy.nsfw_precision);
    assert_eq!("auto", s.current().privacy.nsfw_device);
    assert_eq!("auto", s.current().privacy.nsfw_gpu_adapter);
    for d in ["auto", "npu", "igpu", "gpu", "cpu"] {
        assert_eq!(
            None,
            s.try_update(&j(&format!(r#"{{"privacy":{{"nsfwDevice":"{d}"}}}}"#)))
        );
    }
    for lvl in ["fast", "balanced", "strongest"] {
        assert_eq!(
            None,
            s.try_update(&j(&format!(r#"{{"privacy":{{"nsfwLevel":"{lvl}"}}}}"#)))
        );
    }
    for prec in ["auto", "fp32", "fp16", "int8"] {
        assert_eq!(
            None,
            s.try_update(&j(&format!(r#"{{"privacy":{{"nsfwPrecision":"{prec}"}}}}"#)))
        );
    }
    assert_eq!(
        None,
        s.try_update(&j(
            r#"{"privacy":{"nsfwThreshold":0.01,"nsfwGpuAdapter":"RTX 3050"}}"#
        ))
    );
    assert_eq!(
        None,
        s.try_update(&j(
            r#"{"privacy":{"nsfwThreshold":0.99}}"#
        ))
    );
    assert_eq!("RTX 3050", s.current().privacy.nsfw_gpu_adapter);
}

#[test]
fn adapter_names_accept_up_to_128_chars() {
    let _why = br_testwhy::why!("documented: encoderAdapter, nsfwGpuAdapter, and gpuAdapter accept up to 128 chars and reject 129 chars (agents.md 3.10)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!("auto", s.current().inference.gpu_adapter);
    assert_eq!(
        None,
        s.try_update(&j(
            r#"{"inference":{"device":"gpu","gpuAdapter":"NVIDIA GeForce RTX 3050"}}"#
        ))
    );
    let a128 = "a".repeat(128);
    let a129 = "a".repeat(129);
    for (section, key) in [
        ("replay", "encoderAdapter"),
        ("privacy", "nsfwGpuAdapter"),
        ("inference", "gpuAdapter"),
    ] {
        assert_eq!(
            None,
            s.try_update(&j(&format!(r#"{{"{section}":{{"{key}":"{a128}"}}}}"#))),
            "{section}.{key} len 128"
        );
        assert_eq!(
            Some(format!("Invalid {section}.{key}.")),
            s.try_update(&j(&format!(r#"{{"{section}":{{"{key}":"{a129}"}}}}"#))),
            "{section}.{key} len 129"
        );
    }
    assert_eq!(a128, s.current().inference.gpu_adapter);
    assert_eq!("gpu", s.current().inference.device);
}

#[test]
fn ocr_and_redaction_settings_validate() {
    let _why = br_testwhy::why!("documented: OCR engine/languages/device and privacy redaction defaults and validation rules (agents.md 3.10)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert!(s.current().ocr.enabled);
    assert_eq!(
        ("onnx", "auto", "auto"),
        (
            s.current().ocr.engine.as_str(),
            s.current().ocr.languages.as_str(),
            s.current().ocr.device.as_str()
        )
    );
    let p = s.current().privacy;
    assert!(p.redact_passwords && p.redact_cards && p.redact_ids && p.redact_birth_dates);
    assert!(!(p.redact_emails || p.redact_phones || p.redact_names || p.redact_addresses));

    assert_eq!(
        None,
        s.try_update(&j(
            r#"{"ocr":{"engine":"windows","languages":"en-US, ja,vi","device":"cpu"}}"#
        ))
    );
    assert_eq!(
        None,
        s.try_update(&j(r#"{"privacy":{"redactEmails":true,"redactNames":true}}"#))
    );
    assert_eq!(
        Some("Invalid ocr.engine.".to_string()),
        s.try_update(&j(r#"{"ocr":{"engine":"tesseract"}}"#))
    );
    assert_eq!(
        Some("Invalid ocr.languages.".to_string()),
        s.try_update(&j(r#"{"ocr":{"languages":"english"}}"#))
    );
    assert_eq!(
        Some("Invalid ocr.languages.".to_string()),
        s.try_update(&j(r#"{"ocr":{"languages":""}}"#))
    );
    assert_eq!(
        Some("Invalid ocr.device.".to_string()),
        s.try_update(&j(r#"{"ocr":{"device":"tpu"}}"#))
    );
    assert_eq!(
        ("windows", "en-US, ja,vi", "cpu"),
        (
            s.current().ocr.engine.as_str(),
            s.current().ocr.languages.as_str(),
            s.current().ocr.device.as_str()
        )
    );
    assert!(s.current().privacy.redact_emails && s.current().privacy.redact_names);
}

#[test]
fn load_resets_bad_keys_and_keeps_good_ones() {
    let _why = br_testwhy::why!("documented: loading settings.json with out-of-range keys resets only invalid keys to defaults while keeping valid ones (agents.md 3.10)");
    let h = TempHome::new(None);
    fs::write(
        DataPaths::settings_file(h.path()),
        r#"{"capture":{"intervalMs":5,"maxWidth":1920},"retention":{"days":90}}"#,
    )
    .unwrap();
    let s = SettingsStore::load(h.path());
    assert_eq!(2000, s.current().capture.interval_ms);
    assert_eq!(1920, s.current().capture.max_width);
    assert_eq!(90, s.current().retention.days);
}

#[test]
fn defaults_of_batch_2() {
    let _why = br_testwhy::why!("documented: default values for keyframes.format, dirtyMinPercent, storage, progressive retention, AI, unlockMethod, and replay sampling (agents.md 3.10)");
    let s = Settings::default();
    assert_eq!("avif", s.keyframes.format);
    assert_eq!(15.0, s.capture.dirty_min_percent);
    assert_eq!(25, s.storage.min_free_gb);
    assert_eq!(20, s.storage.max_gb);
    assert!(!s.storage.overwrite);
    assert_eq!(7, s.retention.progressive_after_days);
    assert_eq!(30, s.retention.progressive_over_days);
    assert!(!s.ai.enabled);
    assert_eq!("hello", s.security.unlock_method);
    assert!(s.replay.searchable);
    assert_eq!(5, s.replay.sample_seconds);
    assert_eq!(None, SettingsStore::validate(&s));
}

#[test]
fn old_file_moves_keyframes_max_gb_and_old_defaults() {
    let _why = br_testwhy::why!("documented: legacy settings migration moves keyframes.maxGb to storage.maxGb and upgrades old default format and dirtyMinPercent (agents.md 3.10)");
    let h = TempHome::new(None);
    fs::write(
        DataPaths::settings_file(h.path()),
        r#"{"capture":{"dirtyMinPercent":0.5,"intervalMs":3000},"keyframes":{"format":"webp","maxGb":55,"quality":80}}"#,
    )
    .unwrap();
    let s = SettingsStore::load(h.path()).current();
    assert_eq!(55, s.storage.max_gb);
    assert_eq!("avif", s.keyframes.format);
    assert_eq!(15.0, s.capture.dirty_min_percent);
    assert_eq!(3000, s.capture.interval_ms);
    assert_eq!(80, s.keyframes.quality);
    let text = fs::read_to_string(DataPaths::settings_file(h.path())).unwrap();
    assert!(!text.replace('\r', "").contains("\"maxGb\": 55,\n    \"thumbCacheMb\""));
    assert!(text.contains("\"storage\": {"));
    assert_eq!(55, SettingsStore::load(h.path()).current().storage.max_gb);
}

#[test]
fn old_file_keeps_values_the_user_changed() {
    let _why = br_testwhy::why!("documented: legacy settings migration preserves user-customized dirtyMinPercent and keyframes.format values (agents.md 3.10)");
    let h = TempHome::new(None);
    fs::write(
        DataPaths::settings_file(h.path()),
        r#"{"capture":{"dirtyMinPercent":2},"keyframes":{"format":"jpeg","maxGb":20}}"#,
    )
    .unwrap();
    let s = SettingsStore::load(h.path()).current();
    assert_eq!(2.0, s.capture.dirty_min_percent);
    assert_eq!("jpeg", s.keyframes.format);
    assert_eq!(20, s.storage.max_gb);
}

#[test]
fn good_settings_accepted() {
    let _why = br_testwhy::why!("documented: valid AI endpoints (HTTPS and loopback HTTP), providers, models, replay, jxl, storage, and retention settings pass validation (agents.md 3.10)");
    let cases = [
        r#"{"ai":{"endpoint":"https://proxy.example.com/v1"}}"#,
        r#"{"ai":{"endpoint":"http://127.0.0.1:11434/v1"}}"#,
        r#"{"ai":{"endpoint":"http://localhost:1234"}}"#,
        r#"{"ai":{"provider":"openai-compatible","model":"models/gemini-3.8-flash"}}"#,
        r#"{"replay":{"searchable":false,"sampleSeconds":60}}"#,
        r#"{"keyframes":{"format":"jxl"}}"#,
        r#"{"storage":{"minFreeGb":0,"maxGb":500,"overwrite":true}}"#,
        r#"{"retention":{"progressiveAfterDays":0,"progressiveOverDays":3650}}"#,
    ];
    for json in cases {
        let h = TempHome::new(None);
        assert_eq!(
            None,
            SettingsStore::load(h.path()).try_update(&j(json)),
            "json={json}"
        );
    }
}

#[test]
fn bad_settings_rejected() {
    let _why = br_testwhy::why!("documented: non-HTTPS non-loopback endpoints, userinfo/query URLs, unknown providers, bad unlockMethod, and ai.apiKey in settings are rejected (agents.md 3.10)");
    let cases = [
        (r#"{"ai":{"endpoint":"http://example.com"}}"#, "Invalid ai.endpoint."),
        (r#"{"ai":{"endpoint":"https://user:pw@example.com"}}"#, "Invalid ai.endpoint."),
        (r#"{"ai":{"endpoint":"https://example.com/v1?key=1"}}"#, "Invalid ai.endpoint."),
        (r#"{"ai":{"provider":"mistral"}}"#, "Invalid ai.provider."),
        (r#"{"ai":{"model":"bad model"}}"#, "Invalid ai.model."),
        (r#"{"security":{"unlockMethod":"pin"}}"#, "Invalid security.unlockMethod."),
        (r#"{"replay":{"sampleSeconds":1}}"#, "Invalid replay.sampleSeconds."),
        (r#"{"ai":{"apiKey":"x"}}"#, "Invalid ai.apiKey."),
    ];
    for (json, want) in cases {
        let h = TempHome::new(None);
        let store = SettingsStore::load(h.path());
        let before = store.current().ai.endpoint.clone();
        assert_eq!(Some(want.to_string()), store.try_update(&j(json)), "json={json}");
        assert_eq!(before, store.current().ai.endpoint, "json={json}");
    }
}

#[test]
fn audio_language_is_checked_against_whisper_codes() {
    let _why = br_testwhy::why!("documented: audio.language validates against auto and supported Whisper language codes (agents.md 3.10)");
    for (lang, ok) in [
        ("auto", true),
        ("vi", true),
        ("haw", true),
        ("xx", false),
        ("eng", false),
        ("zz", false),
    ] {
        let mut s = Settings::default();
        s.audio.language = lang.to_string();
        assert_eq!(
            if ok { None } else { Some("audio.language") },
            SettingsStore::validate(&s),
            "lang={lang}"
        );
    }
}

#[test]
fn settings_file_with_an_unknown_language_keeps_auto() {
    let _why = br_testwhy::why!("documented: settings.json with an unknown audio.language falls back to auto while preserving other keys (agents.md 3.10)");
    let h = TempHome::new(None);
    fs::write(
        DataPaths::settings_file(h.path()),
        r#"{ "audio": { "language": "xx" }, "index": { "dim": 512 } }"#,
    )
    .unwrap();
    let store = SettingsStore::load(h.path());
    assert_eq!("auto", store.current().audio.language);
    assert_eq!(512, store.current().index.dim);
}

#[test]
fn unparsable_file_is_kept_until_the_next_save() {
    let _why = br_testwhy::why!("documented: unparsable settings.json sets load_error, backs up to .bad, blocks try_update, and recovers via reset_unreadable (agents.md 3.4)");
    let h = TempHome::new(None);
    let path = DataPaths::settings_file(h.path());
    let bad = r#"{"capture":{"consented":true},"inference":{"modelDir":"C:\models"}}"#;
    fs::write(&path, bad).unwrap();
    let s = SettingsStore::load(h.path());
    assert!(!s.current().capture.consented);
    assert!(s.load_error().is_some());
    assert_eq!(bad, fs::read_to_string(&path).unwrap());
    let mut bad_file = path.as_os_str().to_os_string();
    bad_file.push(".bad");
    assert_eq!(bad, fs::read_to_string(PathBuf::from(&bad_file)).unwrap());

    assert_eq!(
        Some(SettingsStore::ERR_UNREADABLE.to_string()),
        s.try_update(&j(r#"{"retention":{"days":60}}"#))
    );
    assert_eq!(bad, fs::read_to_string(&path).unwrap());
    assert!(s.reset_unreadable().unwrap());
    assert!(s.load_error().is_none());
    assert_eq!(None, s.try_update(&j(r#"{"retention":{"days":60}}"#)));
    assert_eq!(60, SettingsStore::read_only(h.path()).retention.days);
    assert!(!s.reset_unreadable().unwrap());
}

#[test]
fn readable_and_missing_files_have_no_load_error() {
    let _why = br_testwhy::why!("documented: missing and valid settings.json load without setting load_error so settings set and consent stay enabled (agents.md 3.4)");
    let h = TempHome::new(None);
    assert!(SettingsStore::load(h.path()).load_error().is_none());
    assert!(SettingsStore::load(h.path()).load_error().is_none());
}

#[test]
fn settings_reset_keeps_the_latest_bad_file() {
    let _why = br_testwhy::why!("documented: reset_unreadable copies the latest broken settings.json to .bad so user edits since startup are not lost (agents.md 3.4)");
    let h = TempHome::new(None);
    let path = DataPaths::settings_file(h.path());
    fs::write(&path, r#"{"retention":{"days":7}} x"#).unwrap();
    let s = SettingsStore::load(h.path());
    assert!(s.load_error().is_some());
    fs::write(
        &path,
        r#"{"retention":{"days":9}} edited since the start, still broken"#,
    )
    .unwrap();
    assert!(s.reset_unreadable().unwrap());
    let mut bad_file = path.as_os_str().to_os_string();
    bad_file.push(".bad");
    assert!(
        fs::read_to_string(PathBuf::from(bad_file))
            .unwrap()
            .contains("edited since the start")
    );
}

#[test]
fn readonly_during_saves_never_returns_defaults() {
    let _why = br_testwhy::why!("documented: concurrent SettingsStore::read_only during atomic saves never observes a missing file or falls back to defaults (agents.md 3.4)");
    let h = TempHome::new(Some("dpapi"));
    let s = Arc::new(SettingsStore::load(h.path()));
    assert_eq!(None, s.try_update(&j(r#"{"ui":{"theme":"dark"}}"#)));

    let stop = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut readers = Vec::new();
    for _ in 0..4 {
        let stop_c = stop.clone();
        let seen_c = seen.clone();
        let home = h.path().to_path_buf();
        readers.push(thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                let theme = SettingsStore::read_only(&home).ui.theme;
                seen_c.lock().unwrap().push(theme);
            }
        }));
    }

    for i in 0..40usize {
        let theme = if i.is_multiple_of(2) { "light" } else { "dark" };
        assert_eq!(
            None,
            s.try_update(&j(&format!(r#"{{"ui":{{"theme":"{theme}"}}}}"#)))
        );
    }
    stop.store(true, Ordering::Relaxed);
    for r in readers {
        r.join().unwrap();
    }
    let vals = seen.lock().unwrap();
    assert!(!vals.is_empty());
    assert!(vals.iter().all(|t| t == "dark" || t == "light"));
}

#[test]
fn a_read_waits_for_a_save_that_is_halfway() {
    let _why = br_testwhy::why!("W2 readonly_during_saves failed now and then: a save that has moved the old file away tries for about a second, but a read gave up after 75 ms and returned the default settings; a read waits as long as the new file lies next to it");
    let h = TempHome::new(Some("dpapi"));
    let s = SettingsStore::load(h.path());
    assert_eq!(None, s.try_update(&j(r#"{"ui":{"theme":"dark"}}"#)));
    let path = DataPaths::settings_file(h.path());
    let tmp = br_contracts::atomic_file::temp_path(&path);
    fs::rename(&path, &tmp).unwrap();
    let save = thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        fs::rename(&tmp, &path).unwrap();
    });
    assert_eq!("dark", SettingsStore::read_only(h.path()).ui.theme);
    save.join().unwrap();
}

#[test]
fn save_succeeds_while_a_reader_holds_the_file() {
    let _why = br_testwhy::why!("documented: atomic settings save succeeds while a reader holds settings.json open with shared or read-only lock (agents.md 3.4)");
    let h = TempHome::new(Some("dpapi"));
    let s = SettingsStore::load(h.path());
    let path = DataPaths::settings_file(h.path());

    let share_all = (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0;
    {
        let _r = OpenOptions::new()
            .read(true)
            .share_mode(share_all)
            .open(&path)
            .unwrap();
        assert_eq!(None, s.try_update(&j(r#"{"ui":{"theme":"dark"}}"#)));
    }
    assert_eq!("dark", SettingsStore::read_only(h.path()).ui.theme);

    let held = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&path)
        .unwrap();
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        drop(held);
    });
    assert_eq!(None, s.try_update(&j(r#"{"ui":{"theme":"light"}}"#)));
    release.join().unwrap();
    assert_eq!("light", SettingsStore::read_only(h.path()).ui.theme);
}

#[test]
fn an_unfinished_save_is_used_at_the_next_start() {
    let _why = br_testwhy::why!("PRIVACY / W2 review L1: after a crash in the middle of a save only the temp file was left, and the start wrote the default settings, so excluded apps and the retention were lost; the newest whole temp file is put back first");
    for (temp, broken) in [("settings.json.77-3.tmp", "settings.json.77-4.tmp"), ("settings.json.tmp", "settings.json.1-1.tmp")] {
        let h = TempHome::new(Some("dpapi"));
        let path = DataPaths::settings_file(h.path());
        let _ = fs::remove_file(&path);
        let home = path.parent().unwrap();
        fs::write(home.join(temp), r#"{"retention":{"days":9}}"#).unwrap();
        fs::write(home.join(broken), r#"{"retention":{"da"#).unwrap();
        let s = SettingsStore::load(h.path());
        assert_eq!((None, 9, false), (s.load_error(), s.current().retention.days, s.is_new()));
        assert!(path.is_file() && !home.join(temp).exists());
        assert_eq!(9, SettingsStore::load(h.path()).current().retention.days);
    }
}

#[test]
fn renotify_never_delivers_an_older_copy_last() {
    let _why = br_testwhy::why!("s20 E17: the power tick and the OCR refresh handed on_settings_changed their own earlier copy, which could replace a just-saved exclusion in memory; renotify sends the newest copy through the ordered notifier");
    let h = TempHome::new(None);
    let store = Arc::new(SettingsStore::load(h.path()));
    let seen = Arc::new(Mutex::new(0));
    let seen_c = seen.clone();
    store.on_changed(move |s| {
        let v = s.capture.interval_ms;
        thread::sleep(Duration::from_micros(300));
        *seen_c.lock().unwrap() = v;
    });
    let again = store.clone();
    let t = thread::spawn(move || {
        for _ in 0..60 {
            again.renotify();
        }
    });
    for i in 0..30 {
        let patch = format!(r#"{{"capture":{{"intervalMs":{}}}}}"#, 2000 + i * 10);
        assert_eq!(None, store.try_update(&j(&patch)));
        assert_eq!(2000 + i * 10, *seen.lock().unwrap());
    }
    t.join().unwrap();
    assert_eq!(store.current().capture.interval_ms, *seen.lock().unwrap());
}

#[test]
fn concurrent_settings_updates_do_not_notify_out_of_order_e4() {
    let _why = br_testwhy::why!("E4 (eae89fb): concurrent settings updates notified listeners out of commit order; commit_seq/notified_seq must deliver latest last");
    let h = TempHome::new(Some("dpapi"));
    let store = Arc::new(SettingsStore::load(h.path()));

    let last_seen = Arc::new(Mutex::new(String::new()));
    let last_seen_cb = last_seen.clone();
    store.on_changed(move |s| {
        *last_seen_cb.lock().unwrap() = s.ai.provider.clone();
    });

    for _ in 0..10 {
        let s1 = store.clone();
        let s2 = store.clone();

        let t1 = thread::spawn(move || {
            assert_eq!(None, s1.try_update(&j(r#"{"ai":{"provider":"openai-compatible"}}"#)));
        });
        let t2 = thread::spawn(move || {
            assert_eq!(None, s2.try_update(&j(r#"{"ai":{"provider":"claude"}}"#)));
        });

        t1.join().unwrap();
        t2.join().unwrap();

        let final_provider = store.current().ai.provider;
        assert_eq!(final_provider, *last_seen.lock().unwrap());
    }
}

#[test]
fn concurrent_settings_updates_deliver_latest_last_and_reentrant_safe_s3_4() {
    let _why = br_testwhy::why!("S3-4 (13f64ff): stale settings update could be delivered last under slow or reentrant listeners; delivery must stay ordered and reentrant-safe");
    use std::sync::Condvar;

    let h = TempHome::new(Some("dpapi"));
    let store = Arc::new(SettingsStore::load(h.path()));

    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let last_seen = Arc::new(Mutex::new(String::new()));

    let e_cb = entered.clone();
    let r_cb = release.clone();
    let ls_cb = last_seen.clone();
    let g = store.on_changed_guarded(move |s| {
        if s.ai.provider == "openai-compatible" {
            *e_cb.0.lock().unwrap() = true;
            e_cb.1.notify_all();
            let mut rel = r_cb.0.lock().unwrap();
            while !*rel {
                rel = r_cb.1.wait(rel).unwrap();
            }
        }
        *ls_cb.lock().unwrap() = s.ai.provider.clone();
    });

    let s1 = store.clone();
    let t1 = thread::spawn(move || {
        assert_eq!(None, s1.try_update(&j(r#"{"ai":{"provider":"openai-compatible"}}"#)));
    });

    {
        let mut ent = entered.0.lock().unwrap();
        while !*ent {
            ent = entered.1.wait(ent).unwrap();
        }
    }

    let s2 = store.clone();
    let t2 = thread::spawn(move || {
        assert_eq!(None, s2.try_update(&j(r#"{"ai":{"provider":"claude"}}"#)));
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while store.current().ai.provider != "claude" {
        assert!(std::time::Instant::now() < deadline, "t2 did not commit");
        thread::sleep(Duration::from_millis(5));
    }

    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    t1.join().unwrap();
    t2.join().unwrap();

    assert_eq!("claude", store.current().ai.provider);
    assert_eq!("claude", *last_seen.lock().unwrap());
    drop(g);

    let reentrant_done = Arc::new(AtomicBool::new(false));
    let seen_themes = Arc::new(Mutex::new(Vec::<String>::new()));
    let s_re = store.clone();
    let r_done = reentrant_done.clone();
    let st_cb = seen_themes.clone();
    let _g2 = store.on_changed_guarded(move |s| {
        st_cb.lock().unwrap().push(s.ui.theme.clone());
        if s.ui.theme == "dark" && !r_done.swap(true, Ordering::AcqRel) {
            assert_eq!(None, s_re.try_update(&j(r#"{"ui":{"theme":"light"}}"#)));
        }
    });
    assert_eq!(None, store.try_update(&j(r#"{"ui":{"theme":"dark"}}"#)));
    assert_eq!("light", store.current().ui.theme);
    assert_eq!(vec!["dark".to_string(), "light".to_string()], *seen_themes.lock().unwrap());
}

#[test]
fn interdependent_keys_survive_reload_s3_2() {
    let _why = br_testwhy::why!("S3-2 (8fab01f): load_lenient validated key-by-key and reset valid swapped hotkeys and ipc result limits on restart; whole file must validate first");
    let h = TempHome::new(None);
    let file = DataPaths::settings_file(h.path());
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        r#"{"hotkeys":{"pause":"Ctrl+Alt+R","replay":"Ctrl+Alt+P"},"ipc":{"defaultResults":100,"maxResults":150}}"#,
    )
    .unwrap();
    let s = SettingsStore::load(h.path());
    let cur = s.current();
    assert_eq!("Ctrl+Alt+R", cur.hotkeys.pause);
    assert_eq!("Ctrl+Alt+P", cur.hotkeys.replay);
    assert_eq!(100, cur.ipc.default_results);
    assert_eq!(150, cur.ipc.max_results);
    assert!(SettingsStore::validate(&cur).is_none());
    assert!(s.try_update(&j(r#"{"capture":{"intervalMs":3000}}"#)).is_none());
}

#[test]
fn conflicting_hotkeys_are_repaired_not_saved_invalid_s3_2() {
    let _why = br_testwhy::why!("S3-2 (8fab01f): conflicting hotkeys looped repair on load; repair must reset section to a valid state before saving");
    let h = TempHome::new(None);
    let file = DataPaths::settings_file(h.path());
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, r#"{"hotkeys":{"replay":"Ctrl+Alt+P"}}"#).unwrap();
    let s = SettingsStore::load(h.path());
    assert!(SettingsStore::validate(&s.current()).is_none());
    assert!(s.try_update(&j(r#"{"capture":{"intervalMs":3000}}"#)).is_none());
}

#[test]
fn try_update_merges_mcp_tools_entry_by_entry() {
    let _why = br_testwhy::why!("M4 (099a624): toggling one MCP tool switch wiped other mcp.tools entries; try_update must merge mcp.tools entry by entry");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!(
        None,
        s.try_update(&j(r#"{"mcp":{"tools":{"search_history":false,"get_transcript":false}}}"#))
    );
    assert_eq!(None, s.try_update(&j(r#"{"mcp":{"tools":{"get_images":true}}}"#)));
    let t = &s.current().mcp.tools;
    assert_eq!(Some(&false), t.get("search_history"));
    assert_eq!(Some(&false), t.get("get_transcript"));
    assert_eq!(Some(&true), t.get("get_images"));
}

#[test]
fn laptop_mode_defaults_and_validates() {
    let _why = br_testwhy::why!("documented: inference.laptopMode defaults to npuElseCpu and accepts only documented laptop modes (agents.md 3.10, ca9babc)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!("npuElseCpu", s.current().inference.laptop_mode);
    for mode in ["igpuOnAcOnly", "npuElseWindowsOcr", "npuElseCpu"] {
        assert_eq!(
            None,
            s.try_update(&j(&format!(r#"{{"inference":{{"laptopMode":"{mode}"}}}}"#)))
        );
        assert_eq!(mode, s.current().inference.laptop_mode);
    }
    assert_eq!(
        Some("Invalid inference.laptopMode.".to_string()),
        s.try_update(&j(r#"{"inference":{"laptopMode":"igpu"}}"#))
    );
    assert_eq!("npuElseCpu", s.current().inference.laptop_mode);
}

#[test]
fn cpu_threads_defaults_and_validates() {
    let _why = br_testwhy::why!("documented: inference.cpuThreads defaults to 0 (auto) and validates integer range 0..=64 (agents.md 3.10, 14e8115)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!(0, s.current().inference.cpu_threads);
    for n in [1, 6, 64, 0] {
        assert_eq!(
            None,
            s.try_update(&j(&format!(r#"{{"inference":{{"cpuThreads":{n}}}}}"#)))
        );
        assert_eq!(n, s.current().inference.cpu_threads);
    }
    for bad in ["-1", "65", "\"4\""] {
        assert!(
            s.try_update(&j(&format!(r#"{{"inference":{{"cpuThreads":{bad}}}}}"#)))
                .is_some(),
            "{bad}"
        );
        assert_eq!(0, s.current().inference.cpu_threads);
    }
}

#[test]
fn cpu_threads_out_of_range_in_the_file_goes_back_to_auto() {
    let _why = br_testwhy::why!("documented: out-of-range inference.cpuThreads in settings.json resets to 0 (auto) without resetting sibling keys (agents.md 3.10, 14e8115)");
    let h = TempHome::new(None);
    fs::write(
        DataPaths::settings_file(h.path()),
        r#"{"inference":{"cpuThreads":500,"imageTokens":70}}"#,
    )
    .unwrap();
    let s = SettingsStore::load(h.path());
    assert_eq!(0, s.current().inference.cpu_threads);
    assert_eq!(70, s.current().inference.image_tokens);
}

#[test]
fn image_tokens_defaults_to_auto_validates_and_preserves_stored_140() {
    let _why = br_testwhy::why!("documented: inference.imageTokens defaults to 0 (auto), accepts 0/70/140/280, and preserves stored 140 on upgrade (agents.md 3.10, 752cf13)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!(0, s.current().inference.image_tokens);
    for valid in [70, 140, 280, 0] {
        assert_eq!(
            None,
            s.try_update(&j(&format!(r#"{{"inference":{{"imageTokens":{valid}}}}}"#)))
        );
        assert_eq!(valid, s.current().inference.image_tokens);
    }
    assert_eq!(
        Some("Invalid inference.imageTokens.".to_string()),
        s.try_update(&j(r#"{"inference":{"imageTokens":35}}"#))
    );
    assert_eq!(0, s.current().inference.image_tokens);

    let h2 = TempHome::new(None);
    fs::write(
        DataPaths::settings_file(h2.path()),
        r#"{"inference":{"imageTokens":140}}"#,
    )
    .unwrap();
    let s2 = SettingsStore::load(h2.path());
    assert_eq!(140, s2.current().inference.image_tokens);
}

#[test]
fn only_a_new_install_starts_at_the_normal_filter_level() {
    let _why = br_testwhy::why!("PRIVACY: D-58 (0.8.0): the default level went from strongest to balanced; an install from before whose file has no readable level, or lost its settings.json, must not drop to the weaker one");
    let level = |json: Option<&str>| {
        let h = TempHome::new(None);
        if let Some(j) = json {
            fs::write(DataPaths::settings_file(h.path()), j).unwrap();
        }
        let s = SettingsStore::load(h.path()).current();
        (s.privacy.nsfw_filter, s.privacy.nsfw_level)
    };
    let old = (true, "strongest".to_string());
    assert_eq!((true, "balanced".to_string()), level(None));
    for json in [
        "{}",
        r#"{"ui":{"theme":"dark"}}"#,
        r#"{"privacy":{"redactCards":true}}"#,
        r#"{"privacy":{"nsfwLevel":null}}"#,
        r#"{"privacy":{"nsfwLevel":"none"}}"#,
        r#"{"privacy":[]}"#,
        "not json",
    ] {
        assert_eq!(old, level(Some(json)), "{json}");
    }
    assert_eq!((true, "fast".to_string()), level(Some(r#"{"privacy":{"nsfwLevel":"fast"}}"#)));
    assert_eq!((false, "strongest".to_string()), level(Some(r#"{"privacy":{"nsfwFilter":false}}"#)));

    let h = TempHome::new(None);
    let guard = DataPaths::settings_guard_file(h.path());
    fs::create_dir_all(guard.parent().unwrap()).unwrap();
    fs::write(guard, "{}").unwrap();
    assert_eq!("strongest", SettingsStore::load(h.path()).current().privacy.nsfw_level);
}

#[test]
fn migrates_046_nsfw_keys() {
    let _why = br_testwhy::why!("documented: removed 0.4.6 NSFW grid/detector keys migrate cleanly out of settings.json while keeping nsfwThreshold (agents.md 3.10, db46e7e)");
    let h = TempHome::new(None);
    let file = DataPaths::settings_file(h.path());
    fs::write(
        &file,
        r#"{"privacy":{"nsfwGrid":3,"nsfwDetector":false,"nsfwDetectorThreshold":0.3,"nsfwThreshold":0.7}}"#,
    )
    .unwrap();
    let s = SettingsStore::load(h.path());
    assert_eq!(0.7, s.current().privacy.nsfw_threshold);
    assert_eq!("strongest", s.current().privacy.nsfw_level);
    assert_eq!("auto", s.current().privacy.nsfw_precision);
    let rewritten = fs::read_to_string(&file).unwrap();
    assert!(!rewritten.contains("nsfwGrid"), "{rewritten}");
    assert!(!rewritten.contains("nsfwDetector"), "{rewritten}");
    assert!(!rewritten.contains("nsfwDetectorThreshold"), "{rewritten}");
}

#[test]
fn guard_file_with_removed_keys_loads() {
    let _why = br_testwhy::why!("documented: restore_weakened_keys ignores removed legacy NSFW keys in an existing settings guard snapshot (agents.md 3.10, db46e7e)");
    let mut guard = std::collections::BTreeMap::new();
    guard.insert("privacy.nsfwDetector".to_string(), serde_json::json!(true));
    guard.insert("privacy.nsfwDetectorThreshold".to_string(), serde_json::json!(0.4));
    let mut s = Settings::default();
    let restored = br_contracts::restore_weakened_keys(&guard, &mut s);
    assert!(restored.is_empty());
}

#[test]
fn edit_of_mode_key_marks_custom() {
    let _why = br_testwhy::why!("documented: editing a performance-mode-owned key adds it to performance.custom so mode switches preserve the user choice (agents.md 3.10, 10a98ba)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!(None, s.try_update(&j(r#"{"capture":{"intervalMs":3000}}"#)));
    assert_eq!(vec!["capture.intervalMs".to_string()], s.current().performance.custom);
    assert_eq!(None, s.try_update(&j(r#"{"performance":{"mode":"high"}}"#)));
    assert_eq!(3000, s.effective().capture.interval_ms);
    assert_eq!(1920, s.effective().capture.max_width);
}

#[test]
fn saving_back_the_effective_value_does_not_pin_a_mode_key() {
    let _why = br_testwhy::why!("ed1dac0: saving back the app's own effective value pinned the key into performance.custom; unchanged effective values must not mark custom");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    let eff = s.effective();
    let echo = serde_json::json!({ "capture": { "intervalMs": eff.capture.interval_ms } });
    assert_eq!(None, s.try_update(&echo));
    assert!(s.current().performance.custom.is_empty(), "the app's own value is not a user choice");
    assert_eq!(None, s.try_update(&j(r#"{"capture":{"intervalMs":3000}}"#)));
    assert_eq!(vec!["capture.intervalMs".to_string()], s.current().performance.custom);
}

#[test]
fn stored_original_ocr_model_becomes_auto() {
    let _why = br_testwhy::why!("documented: removed PaddleOCR original ocr.model migrates to auto, strips ocr.model from performance.custom, and rejects original on update (agents.md 3.10, 8e55c49)");
    let h = TempHome::new(None);
    let file = DataPaths::settings_file(h.path());
    fs::write(
        &file,
        r#"{"ocr":{"model":"original","engine":"onnx"},"performance":{"mode":"normal","batteryMode":"low","custom":["ocr.model","capture.intervalMs"]},"capture":{"intervalMs":3000}}"#,
    )
    .unwrap();
    let s = SettingsStore::load(h.path());
    assert_eq!(None, s.load_error());
    assert_eq!("auto", s.current().ocr.model);
    assert_eq!(vec!["capture.intervalMs".to_string()], s.current().performance.custom);
    assert_eq!(3000, s.current().capture.interval_ms);
    let rewritten = fs::read_to_string(&file).unwrap();
    assert!(!rewritten.contains("original"), "{rewritten}");
    assert_eq!("auto", SettingsStore::read_only(h.path()).ocr.model);
    assert_eq!(Some("Invalid ocr.model.".to_string()), s.try_update(&j(r#"{"ocr":{"model":"original"}}"#)));
}

#[test]
fn explicit_custom_in_patch_wins() {
    let _why = br_testwhy::why!("documented: explicit performance.custom in a settings patch overrides automatic custom-key marking (agents.md 3.10, 10a98ba)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!(None, s.try_update(&j(r#"{"performance":{"mode":"high"}}"#)));
    assert_eq!(None, s.try_update(&j(r#"{"capture":{"intervalMs":3000}}"#)));
    assert_eq!(vec!["capture.intervalMs".to_string()], s.current().performance.custom);
    assert_eq!(None, s.try_update(&j(r#"{"performance":{"custom":[]}}"#)));
    assert!(s.current().performance.custom.is_empty());
    assert_eq!(1500, s.effective().capture.interval_ms);
    assert_eq!(
        None,
        s.try_update(&j(r#"{"capture":{"intervalMs":2500},"performance":{"custom":[]}}"#))
    );
    assert!(s.current().performance.custom.is_empty());
    assert_eq!(1500, s.effective().capture.interval_ms);
}

#[test]
fn migration_seeds_custom_from_differing_keys() {
    let _why = br_testwhy::why!("documented: first-time performance mode migration seeds performance.custom from non-default mode-owned keys (agents.md 3.10, 10a98ba)");
    let h = TempHome::new(None);
    fs::write(
        DataPaths::settings_file(h.path()),
        r#"{"capture":{"intervalMs":3000},"retention":{"days":90}}"#,
    )
    .unwrap();
    let s = SettingsStore::load(h.path());
    assert_eq!("normal", s.current().performance.mode);
    assert_eq!("low", s.current().performance.battery_mode);
    assert_eq!(vec!["capture.intervalMs".to_string()], s.current().performance.custom);
}

#[test]
fn migration_runs_once() {
    let _why = br_testwhy::why!("documented: performance mode migration runs only once and does not re-seed performance.custom after performance section exists (agents.md 3.10, 10a98ba)");
    let raw = r#"{"capture":{"intervalMs":3000},"performance":{"mode":"normal","batteryMode":"low","custom":[]}}"#;
    let mut obj = br_contracts::parse_jsonc_object(raw).unwrap();
    assert!(!SettingsStore::migrate_legacy(&mut obj));
    let h = TempHome::new(None);
    fs::write(DataPaths::settings_file(h.path()), raw).unwrap();
    let s = SettingsStore::load(h.path());
    assert!(s.current().performance.custom.is_empty());
}

#[test]
fn set_perf_context_reports_change_once() {
    let _why = br_testwhy::why!("documented: set_perf_context returns true only on context change and applies batteryMode to effective settings (agents.md 3.10, 20ed26f)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    let ctx = br_contracts::PerfContext {
        has_battery: true,
        on_battery: true,
        ..Default::default()
    };
    assert!(s.set_perf_context(ctx.clone()));
    assert!(!s.set_perf_context(ctx));
    assert_eq!(4_000, s.effective().capture.interval_ms);
}

#[test]
fn user_edit_survives_mode_change() {
    let _why = br_testwhy::why!("documented: user-edited mode key reports Source::User across mode changes until removed from performance.custom (agents.md 3.10, ac9e5b4)");
    let h = TempHome::new(None);
    let s = SettingsStore::load(h.path());
    assert_eq!(None, s.try_update(&j(r#"{"capture":{"intervalMs":3000}}"#)));
    assert!(s.current().performance.custom.iter().any(|k| k == "capture.intervalMs"));

    assert_eq!(None, s.try_update(&j(r#"{"performance":{"mode":"high"}}"#)));
    let eff = s.effective();
    assert_eq!(3_000, eff.capture.interval_ms);
    let stored = s.current();
    let ctx = s.perf_context();
    let src = br_contracts::performance::sources(&stored, &eff, &ctx)
        .into_iter()
        .find(|(k, _, _)| k == "capture.intervalMs")
        .map(|(_, _, src)| src);
    assert_eq!(Some(br_contracts::performance::Source::User), src);

    assert_eq!(None, s.try_update(&j(r#"{"performance":{"custom":[]}}"#)));
    let eff2 = s.effective();
    assert_eq!(1_500, eff2.capture.interval_ms);
    let stored2 = s.current();
    let src2 = br_contracts::performance::sources(&stored2, &eff2, &ctx)
        .into_iter()
        .find(|(k, _, _)| k == "capture.intervalMs")
        .map(|(_, _, src)| src);
    assert_eq!(
        Some(br_contracts::performance::Source::Mode(br_contracts::performance::PerfMode::High)),
        src2
    );
}

#[test]
fn settings_held_by_another_program_at_start_are_loaded_later_b15() {
    let _why = br_testwhy::why!("0.7.1 B15: one failed read of settings.json at the start left the agent on defaults until a restart; the read is tried again at once and later, a broken file is not");
    let h = TempHome::new(None);
    let path = DataPaths::settings_file(h.path());
    fs::write(&path, r#"{"retention":{"days":7}}"#).unwrap();
    let hold = || OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    let held_for_a_moment = || {
        let f = hold();
        let short = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            drop(f);
        });
        let s = SettingsStore::load(h.path());
        short.join().unwrap();
        s
    };
    let s = (0..20)
        .map(|_| held_for_a_moment())
        .find(|s| s.load_error().is_none())
        .expect("a file that is free again after 30 ms is read at once");
    assert_eq!((None, 7), (s.load_error(), s.current().retention.days));
    assert!(!s.retry_failed_read(), "nothing to retry");

    let long = hold();
    let s = SettingsStore::load(h.path());
    assert!(s.load_error().is_some());
    assert!(!s.retry_failed_read(), "still held");
    drop(long);
    assert!(s.retry_failed_read());
    assert_eq!((None, 7), (s.load_error(), s.current().retention.days));
    assert_eq!(None, s.try_update(&j(r#"{"retention":{"days":8}}"#)));

    fs::write(&path, "{ broken").unwrap();
    let s = SettingsStore::load(h.path());
    fs::write(&path, r#"{"retention":{"days":9}}"#).unwrap();
    assert!(!s.retry_failed_read(), "a broken file waits for the user");
    assert!(s.load_error().is_some());
}
