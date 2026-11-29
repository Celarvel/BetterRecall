// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Setup's `--bench-once <out.json> --home <dir>` argument parsing.

use br_worker::parse_bench_once;

#[test]
fn bench_once_takes_out_and_home() {
    let (out, home) = parse_bench_once(&[r"C:\t\bench.json", "--home", r"C:\t\home"]).unwrap();
    assert_eq!(out, std::path::PathBuf::from(r"C:\t\bench.json"));
    assert_eq!(home, std::path::PathBuf::from(r"C:\t\home"));
}

#[test]
fn bench_once_rejects_anything_else() {
    assert!(parse_bench_once::<&str>(&[]).is_none());
    assert!(parse_bench_once(&["out.json"]).is_none());
    assert!(parse_bench_once(&["out.json", "--pipe", "x"]).is_none());
    assert!(parse_bench_once(&["", "--home", r"C:\h"]).is_none());
    assert!(parse_bench_once(&["o.json", "--home", " "]).is_none());
    assert!(parse_bench_once(&["o.json", "--home", r"C:\h", "--extra"]).is_none());
}
