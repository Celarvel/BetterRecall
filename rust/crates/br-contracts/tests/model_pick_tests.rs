// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Shared model pick rule and pick cache.

use br_contracts::model_pick::{
    ModelPick, PickCandidate, PickKey, PickSource, char_error_rate, headroom_ok, pick, read_pick,
    write_pick,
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
    assert!(headroom_ok(2_000.0, 8_000.0));
    assert!(!headroom_ok(1_400.0, 8_000.0));
    assert!(!headroom_ok(4_000.0, 32_768.0));
    assert!(headroom_ok(5_000.0, 32_768.0));
    assert!(headroom_ok(0.0, 0.0));
}

#[test]
fn char_error_rate_counts_edits() {
    assert_eq!(0.0, char_error_rate("Hello world", "hello   WORLD"));
    assert!((char_error_rate("abcdefghij", "abcdefghiX") - 0.1).abs() < 1e-9);
    assert_eq!(1.0, char_error_rate("abc", ""));
}

#[test]
fn pick_cache_round_trip_and_key_invalidation() {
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
