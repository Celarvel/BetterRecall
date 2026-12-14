// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Ignore list: persisted per value, comes back when the value changes, Ignore all, pruning.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use br_osintegrity::{FakeProvider, IgnoreList, findings, run_all};

const WINLOGON: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon";

fn tmp_file(name: &str) -> PathBuf {
    let base = std::env::var_os("BR_TEST_TMP")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("osi-ignore-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.join("os-integrity").join("ignored.json")
}

fn shell(value: &str) -> FakeProvider {
    FakeProvider::clean().with_reg_string(WINLOGON, "Shell", value)
}

#[test]
fn ignore_is_per_value_and_survives_reload() {
    let _why = br_testwhy::why!("documented: OS Integrity ignores persist per (check id, value fingerprint) and resurface when the underlying value changes (agents.md 3.13)");
    let path = tmp_file("per-value");
    let r1 = run_all(&shell(r"explorer.exe, C:\Temp\one.exe"), Duration::from_secs(10));
    let f1 = findings(&r1).next().expect("finding").clone();

    let mut list = IgnoreList::load(&path);
    assert!(list.is_empty(), "missing file = nothing ignored");
    assert!(list.add(f1.check.as_str(), &f1.value_fingerprint));
    assert!(list.is_ignored(&f1));
    list.save(&path).unwrap();

    let reloaded = IgnoreList::load(&path);
    assert!(reloaded.is_ignored(&f1), "restart keeps the ignore");

    let r2 = run_all(&shell(r"explorer.exe, C:\Temp\two.exe"), Duration::from_secs(10));
    let f2 = findings(&r2).next().expect("finding").clone();
    assert_ne!(f1.value_fingerprint, f2.value_fingerprint);
    assert!(!reloaded.is_ignored(&f2));

    let mut l = reloaded;
    assert!(l.remove(f1.check.as_str(), &f1.value_fingerprint.to_uppercase()));
    assert!(!l.is_ignored(&f1));
    assert!(!l.remove(f1.check.as_str(), &f1.value_fingerprint));
}

#[test]
fn ignore_all_prune_and_bad_input() {
    let _why = br_testwhy::why!("documented: IgnoreList persists Ignore all, prunes resolved findings, rejects invalid check/fingerprint inputs, and treats damaged JSON as empty (agents.md 3.13)");
    let path = tmp_file("all");
    let p = shell(r"C:\Temp\evil.exe")
        .with_reg_string(WINLOGON, "TaskMan", r"C:\Temp\hook.exe")
        .with_reg_string(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows",
            "AppInit_DLLs",
            r"C:\Temp\x.dll",
        )
        .with_reg_dword(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows",
            "LoadAppInit_DLLs",
            1,
        );
    let report = run_all(&p, Duration::from_secs(10));
    let total = findings(&report).count();
    assert!(total >= 2, "{total}");

    let mut list = IgnoreList::default();
    assert_eq!(total, list.add_all(&report));
    assert!(findings(&report).all(|f| list.is_ignored(f)));
    list.save(&path).unwrap();
    assert_eq!(total, IgnoreList::load(&path).len());

    let clean = run_all(&FakeProvider::clean(), Duration::from_secs(10));
    list.prune_to(&clean);
    assert!(list.is_empty());

    assert!(!list.add("no-such-check", &"a".repeat(64)));
    assert!(!list.add("winlogon", "abc"));
    assert!(!list.add("winlogon", &"g".repeat(64)));

    fs::write(&path, b"{ not json").unwrap();
    assert!(IgnoreList::load(&path).is_empty());
}
