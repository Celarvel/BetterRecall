// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Shared model pick rule and pick cache.

use br_contracts::model_pick::{
    ModelPick, PickCandidate, PickKey, PickSource, headroom_ok, pick, read_pick,
    read_pick_of_part, write_pick,
};

fn c(class: &str, rank: i32, precision: &str, device: &str, cost: f64) -> PickCandidate {
    PickCandidate {
        class: class.into(),
        precision: Some(precision.into()),
        device: device.into(),
        class_rank: rank,
        cost,
        mem_mb: Some(100.0),
        ok: true,
        headroom_ok: true,
        capped: false,
    }
}

#[test]
fn pick_rule_table() {
    let _why = br_testwhy::why!("documented: shared model pick rule chooses highest accuracy runnable candidate meeting target, cap and headroom, else fastest (agents.md 3.5)");
    let cands = vec![
        c("medium", 2, "fp32", "igpu", 900.0),
        c("medium", 2, "int8", "cpu", 400.0),
        c("lite", 1, "int8", "cpu", 120.0),
    ];
    assert_eq!(Some(0), pick(&cands, 1_000.0), "most accurate that meets the target");
    assert_eq!(Some(1), pick(&cands, 500.0), "accuracy order: medium int8 before lite");
    assert_eq!(Some(2), pick(&cands, 50.0), "none meets: fastest");

    let mut capped = cands.clone();
    capped[0].capped = true;
    capped[1].capped = true;
    assert_eq!(Some(2), pick(&capped, 1_000.0), "cap limits the choice");

    let mut tight = cands.clone();
    tight[0].headroom_ok = false;
    assert_eq!(Some(1), pick(&tight, 1_000.0), "memory headroom excludes a candidate");

    let mut wrong = cands.clone();
    wrong[0].ok = false;
    wrong[1].ok = false;
    assert_eq!(Some(2), pick(&wrong, 1_000.0), "failed correctness excluded");

    let fp = vec![c("medium", 2, "int8", "cpu", 300.0), c("medium", 2, "fp16", "igpu", 600.0)];
    assert_eq!(Some(1), pick(&fp, 1_000.0), "fp16 before int8 within the target");
    let same = vec![c("medium", 2, "fp32", "cpu", 600.0), c("medium", 2, "fp16", "igpu", 300.0)];
    assert_eq!(Some(1), pick(&same, 1_000.0), "fp32 = fp16, then the faster");

    let none: Vec<PickCandidate> = wrong.into_iter().map(|mut x| {
        x.ok = false;
        x
    }).collect();
    assert_eq!(None, pick(&none, 1_000.0));
}

#[test]
fn headroom_is_the_larger_of_1_5_gb_and_15_percent() {
    let _why = br_testwhy::why!("documented: model pick memory headroom threshold is max(1536 MB, 15% RAM) (agents.md 3.5)");
    assert!(headroom_ok(2_000.0, 8_000.0));
    assert!(!headroom_ok(1_400.0, 8_000.0));
    assert!(!headroom_ok(4_000.0, 32_768.0));
    assert!(headroom_ok(5_000.0, 32_768.0));
    assert!(headroom_ok(0.0, 0.0));
}

#[test]
fn pick_cache_round_trip_and_key_invalidation() {
    let _why = br_testwhy::why!("documented: ModelPick JSON cache format invalidates on kind or PickKey mismatch (runtime, devices, RAM, model hash) (agents.md 2.1, 3.5)");
    let dir = std::env::var_os("BR_TEST_TMP")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("model-pick-{}", std::process::id()));
    let path = dir.join("cache").join("ocr.json");
    let key = PickKey {
        runtime: "OpenVINO".into(),
        runtime_version: "2026.0".into(),
        npu_driver: String::new(),
        model_hash: "abc".into(),
        devices: "CPU:OpenVINO".into(),
        ram_mb: 16_384,
    };
    let p = ModelPick::of("ocr", &c("lite", 1, "int8", "cpu", 120.0), 1_000.0, key.clone(), "t".into());
    assert!(p.meets_target);
    write_pick(&path, &p).unwrap();
    assert_eq!(Some(p.clone()), read_pick(&path, "ocr", &key));
    assert_eq!(None, read_pick(&path, "ner", &key));
    let mut other = key.clone();
    other.ram_mb = 8_192;
    assert_eq!(None, read_pick(&path, "ocr", &other));
    assert_eq!(
        "diag pick ocr: lite int8 cpu 120 100 (auto)",
        p.diag_line(PickSource::Auto)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn whisper_pick_survives_removing_the_sizes_it_did_not_pick() {
    let _why = br_testwhy::why!("3c478fd: pruning unpicked Whisper sizes invalidated whisper.json hash; read_pick_of_part must match the picked model hash");
    let dir = std::env::var_os("BR_TEST_TMP")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("model-pick-part-{}", std::process::id()));
    let path = dir.join("cache").join("whisper.json");
    let key = PickKey {
        runtime: "OpenVINO".into(),
        model_hash: "large1+small1+base1".into(),
        ram_mb: 16_384,
        ..PickKey::default()
    };
    let p = ModelPick::of("whisper", &c("small", 2, "int8", "cpu", 400.0), 1_000.0, key.clone(), "t".into());
    write_pick(&path, &p).unwrap();
    let mut now = key.clone();
    now.model_hash = String::new();
    let part = |h: &'static str| move |_: &ModelPick| Some(h.to_string());
    assert_eq!(Some(p.clone()), read_pick_of_part(&path, "whisper", &now, &part("small1")));
    assert_eq!(None, read_pick_of_part(&path, "whisper", &now, &part("small2")));
    assert_eq!(None, read_pick_of_part(&path, "whisper", &now, &|_| None));
    let mut other = now.clone();
    other.ram_mb = 8_192;
    assert_eq!(None, read_pick_of_part(&path, "whisper", &other, &part("small1")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn files_named_by_the_pick_caches() {
    let _why = br_testwhy::why!("ac6e8f6: pick cache file resolution maps picked OCR/NER models to files while explicit precision wins over cached picks (agents.md 5)");
    let key = PickKey::default();
    let ocr = ModelPick::of("ocr", &c("medium", 2, "fp16", "igpu", 300.0), 1_000.0, key.clone(), "t".into());
    assert_eq!(
        Some(["rec-br.fp16.onnx", "dict-vi.txt"]),
        br_contracts::ocr_models::pick_files("auto", "auto", "auto", false, &ocr)
    );
    assert_eq!(
        Some(["rec-br.int8.onnx", "dict-vi.txt"]),
        br_contracts::ocr_models::pick_files("auto", "int8", "auto", false, &ocr),
        "explicit precision wins over the pick"
    );
    let ner = ModelPick::of("ner", &c("ner", 1, "fp32", "cpu", 90.0), 150.0, key.clone(), "t".into());
    assert_eq!(Some("model.onnx"), br_contracts::ner_models::pick_file("auto", &ner));
    assert_eq!(None, br_contracts::ner_models::pick_file("int8", &ner));
    let ner8 = ModelPick::of("ner", &c("ner", 1, "int8", "cpu", 90.0), 150.0, key, "t".into());
    assert_eq!(Some("model.int8.onnx"), br_contracts::ner_models::pick_file("auto", &ner8));
    let dir = std::env::var_os("BR_TEST_TMP")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("br-pick-kind-{}", std::process::id()));
    let path = dir.join("ner.json");
    write_pick(&path, &ner8).unwrap();
    assert_eq!(Some(ner8), br_contracts::model_pick::read_pick_of_kind(&path, "ner"));
    assert_eq!(None, br_contracts::model_pick::read_pick_of_kind(&path, "ocr"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn memory_budget_limits_the_pick() {
    let _why = br_testwhy::why!("O8 (ac6e8f6): model picks exceeded worker memory budget; pick_in_budget enforces edition cap and picks smallest runnable when all over (agents.md 3.5, 5)");
    use br_contracts::model_pick::{pick_in_budget, worker_share_for};
    let m = |mut x: PickCandidate, mb: f64| {
        x.mem_mb = Some(mb);
        x
    };
    let cands = vec![
        m(c("medium", 2, "fp32", "igpu", 100.0), 2_500.0),
        m(c("medium", 2, "int8", "cpu", 400.0), 900.0),
        m(c("lite", 1, "int8", "cpu", 120.0), 300.0),
    ];
    assert_eq!(Some(1), pick_in_budget(&cands, 1_000.0, worker_share_for(false, 15_000.0)), "over-budget fastest not picked");
    assert_eq!(Some(1), pick_in_budget(&cands, 1_000.0, worker_share_for(true, 15_000.0)), "Lite follows the machine budget");
    assert_eq!(3_072.0, worker_share_for(true, 65_536.0), "Lite balancing stops at 3 GB");
    let all_over = vec![
        m(c("medium", 2, "fp32", "igpu", 100.0), 2_900.0),
        m(c("lite", 1, "int8", "cpu", 120.0), 2_400.0),
    ];
    assert_eq!(Some(1), pick_in_budget(&all_over, 1_000.0, worker_share_for(false, 15_000.0)), "all over: smallest");
    assert!(br_contracts::model_pick::over_budget(all_over[1].mem_mb, worker_share_for(false, 15_000.0)));
    assert_eq!(Some(0), pick_in_budget(&cands, 1_000.0, f64::INFINITY));
}
