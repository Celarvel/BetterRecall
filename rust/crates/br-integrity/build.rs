// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=BR_TRUST_ROOT");
    println!("cargo::rustc-check-cfg=cfg(br_release)");

    let Ok(raw_path) = env::var("BR_TRUST_ROOT") else {
        return;
    };
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return;
    }

    let dir = PathBuf::from(trimmed);
    // 0.4.5: a hybrid root (`trust-pq-1`) wins over the classical one; the classical chain is
    // still published for 0.4.4 and older, but a build embeds only one root.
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
