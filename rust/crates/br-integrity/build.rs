// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::env;
use std::fs;
use std::path::PathBuf;

#[path = "src/eval.rs"]
mod eval;

fn main() {
    println!("cargo:rerun-if-env-changed=BR_TRUST_ROOT");
    println!("cargo:rerun-if-env-changed=BR_EVAL_BUILD");
    println!("cargo::rustc-check-cfg=cfg(br_release)");

    let eval_build = env::var("BR_EVAL_BUILD").is_ok_and(|v| v.trim() == "1");
    let raw_path = env::var("BR_TRUST_ROOT").unwrap_or_default();
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        assert!(!eval_build, "BR_EVAL_BUILD=1 needs BR_TRUST_ROOT with the evaluation trust file");
        return;
    }

    let dir = PathBuf::from(trimmed);
    let pq = dir.join("trust-pq-1.json");
    println!("cargo:rerun-if-changed={}", pq.display());
    let stem = if pq.is_file() { "trust-pq-1" } else { "trust-1" };
    let trust_src = dir.join(format!("{stem}.json"));
    let sig_src = dir.join(format!("{stem}.sig.json"));
    println!("cargo:rerun-if-changed={}", trust_src.display());
    println!("cargo:rerun-if-changed={}", sig_src.display());

    let trust_bytes = fs::read(&trust_src).unwrap_or_else(|e| {
        panic!(
            "BR_TRUST_ROOT missing '{}': {e}",
            trust_src.display()
        )
    });
    if trust_bytes.is_empty() {
        panic!("BR_TRUST_ROOT file '{}' is empty", trust_src.display());
    }
    let eval_root = String::from_utf8_lossy(&trust_bytes).contains(eval::EVAL_OWNER);
    assert!(
        eval_root == eval_build,
        "BR_EVAL_BUILD=1 and the evaluation trust file only go together ('{}')",
        trust_src.display()
    );

    let sig_bytes = fs::read(&sig_src).unwrap_or_else(|e| {
        panic!(
            "BR_TRUST_ROOT missing '{}': {e}",
            sig_src.display()
        )
    });
    if sig_bytes.is_empty() {
        panic!("BR_TRUST_ROOT file '{}' is empty", sig_src.display());
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    let trust_dst = out_dir.join("trust-1.json");
    fs::write(&trust_dst, &trust_bytes).unwrap_or_else(|e| {
        panic!(
            "failed to write embedded trust-1.json to '{}': {e}",
            trust_dst.display()
        )
    });
    let sig_dst = out_dir.join("trust-1.sig.json");
    fs::write(&sig_dst, &sig_bytes).unwrap_or_else(|e| {
        panic!(
            "failed to write embedded trust-1.sig.json to '{}': {e}",
            sig_dst.display()
        )
    });

    println!("cargo:rustc-cfg=br_release");
}
