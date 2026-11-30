// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! `betterrecall os-fix` grammar and exit codes, run on the fake provider and writer.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use br_cli::{OsFixAction, OsFixEnv, parse_os_fix_args, run_os_fix};
use br_osintegrity::{CheckId, FakeProvider, FakeWriter, Outcome, RegData, run_check};

const WDIGEST: &str = r"SYSTEM\CurrentControlSet\Control\SecurityProviders\WDigest";
const FP: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_string()).collect()
}

fn home(name: &str) -> PathBuf {
    let base = std::env::var_os("BR_TEST_TMP")
        .filter(|t| !t.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("osfix-cli-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(args: &[String], p: &FakeProvider, w: &FakeWriter, elevated: bool) -> (i32, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_os_fix(
        args,
        OsFixEnv {
            provider: p,
            writer: w,
            elevated,
            now: UNIX_EPOCH + Duration::from_secs(1_795_953_600),
            stdout: &mut out,
            stderr: &mut err,
        },
    );
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn wdigest_on() -> (FakeProvider, FakeWriter, String) {
    let p = FakeProvider::clean().with_reg_dword(WDIGEST, "UseLogonCredential", 1);
    let w = FakeWriter::new().with_reg(WDIGEST, "UseLogonCredential", RegData::Dword(1));
    let Outcome::Findings(f) = run_check(CheckId::Wdigest, &p).outcome else {
        panic!("wdigest finding expected");
    };
    (p, w, f[0].value_fingerprint.clone())
}

#[test]
fn parse_accepts_items_and_undo() {
    let h = home("parse-ok");
    let hs = h.to_string_lossy().into_owned();
    let upper = FP.to_ascii_uppercase();
    let items = format!("wdigest:{upper}, winlogon:{FP},wdigest:{FP}");
    let a = parse_os_fix_args(&s(&["--home", &hs, "--items", &items])).unwrap();
    assert_eq!(a.home, h);
    assert_eq!(
        a.action,
        OsFixAction::Fix(vec![
            (CheckId::Wdigest, FP.to_string()),
            (CheckId::Winlogon, FP.to_string())
        ]),
        "lowercased and de-duplicated"
    );
    let u = parse_os_fix_args(&s(&["--undo", "backup-20261129T120000Z", "--home", &hs])).unwrap();
    assert_eq!(
        u.action,
        OsFixAction::Undo("backup-20261129T120000Z".to_string())
    );
}

#[test]
fn bad_arguments_exit_2_before_the_elevation_check() {
    let h = home("parse-bad");
    let hs = h.to_string_lossy().into_owned();
    let missing = h.join("nope").to_string_lossy().into_owned();
    let short = format!("wdigest:{}", &FP[..63]);
    let nonhex = format!("wdigest:{}g", &FP[..63]);
    let unknown = format!("no-such-check:{FP}");
    let item = format!("wdigest:{FP}");
    let cases: Vec<Vec<String>> = vec![
        s(&[]),
        s(&["--home", &hs]),
        s(&["--home", &hs, "--items", &unknown]),
        s(&["--home", &hs, "--items", &short]),
        s(&["--home", &hs, "--items", &nonhex]),
        s(&["--home", &hs, "--items", FP]),
        s(&["--home", &hs, "--items", ","]),
        s(&["--home", &hs, "--undo", "backup-2026-11-29"]),
        s(&["--home", &hs, "--undo", r"..\backup-20261129T120000Z"]),
        s(&["--home", &missing, "--items", &item]),
        s(&[
            "--home",
            &hs,
            "--items",
            &item,
            "--undo",
            "backup-20261129T120000Z",
        ]),
        s(&["--home", &hs, "--items"]),
        s(&["--home", &hs, "--home", &hs, "--items", &item]),
        s(&["--home", &hs, "--items", &item, "--force"]),
    ];
    let (p, w, _) = wdigest_on();
    for args in cases {
        let (code, out, err) = run(&args, &p, &w, false);
        assert_eq!(code, 2, "{args:?}");
        assert!(out.is_empty());
        assert!(err.contains("os-fix:") && err.contains("Usage:"), "{err}");
    }
    assert!(w.calls().is_empty());
}

#[test]
fn not_elevated_exits_3_and_changes_nothing() {
    let h = home("not-elevated");
    let (p, w, fp) = wdigest_on();
    let items = format!("wdigest:{fp}");
    let (code, _, err) = run(
        &s(&["--home", &h.to_string_lossy(), "--items", &items]),
        &p,
        &w,
        false,
    );
    assert_eq!(code, 3);
    assert!(err.contains("administrator"));
    assert!(w.calls().is_empty());
    assert!(!h.join("os-integrity").exists());
}

#[test]
fn fix_then_undo_round_trip() {
    let h = home("round-trip");
    let hs = h.to_string_lossy().into_owned();
    let (p, w, fp) = wdigest_on();
    let items = format!("wdigest:{fp}");
    let (code, out, _) = run(&s(&["--home", &hs, "--items", &items]), &p, &w, true);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("fixed    wdigest"));
    assert!(out.contains("Restore point: created"));
    assert_eq!(
        w.reg(WDIGEST, "UseLogonCredential"),
        Some(RegData::Dword(0))
    );
    let backup = h.join("os-integrity").join("backup-20261129T120000Z");
    assert!(backup.join("undo.json").is_file() && backup.join("result.json").is_file());

    let (code, out, _) = run(
        &s(&["--home", &hs, "--undo", "backup-20261129T120000Z"]),
        &p,
        &w,
        true,
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Undone."));
    assert_eq!(
        w.reg(WDIGEST, "UseLogonCredential"),
        Some(RegData::Dword(1))
    );
    assert!(
        h.join("os-integrity")
            .join("backup-20261129T120000Z-undone")
            .is_dir()
    );

    // Same name again: the folder is gone (renamed), so the undo is refused as a bad argument.
    let (code, _, err) = run(
        &s(&["--home", &hs, "--undo", "backup-20261129T120000Z"]),
        &p,
        &w,
        true,
    );
    assert_eq!(code, 2);
    assert!(err.contains("no undo log"));
}

#[test]
fn second_fix_in_the_same_second_gets_its_own_folder() {
    let h = home("same-second");
    let hs = h.to_string_lossy().into_owned();
    let (p, w, fp) = wdigest_on();
    let items = format!("wdigest:{fp}");
    assert_eq!(
        run(&s(&["--home", &hs, "--items", &items]), &p, &w, true).0,
        0
    );
    let w2 = FakeWriter::new().with_reg(WDIGEST, "UseLogonCredential", RegData::Dword(1));
    assert_eq!(
        run(&s(&["--home", &hs, "--items", &items]), &p, &w2, true).0,
        0
    );
    assert!(
        h.join("os-integrity")
            .join("backup-20261129T120001Z")
            .join("undo.json")
            .is_file()
    );
}

#[test]
fn stale_or_failed_items_exit_1() {
    let h = home("stale");
    let hs = h.to_string_lossy().into_owned();
    let (p, w, fp) = wdigest_on();

    // A fingerprint that no longer matches: nothing changes.
    let stale = format!("wdigest:{FP}");
    let (code, out, _) = run(&s(&["--home", &hs, "--items", &stale]), &p, &w, true);
    assert_eq!(code, 1);
    assert!(out.contains("skipped") && out.contains("Nothing changed."));
    assert!(w.calls().is_empty());
    assert!(!h.join("os-integrity").exists());

    // One applied, one stale: still exit 1.
    let mixed = format!("wdigest:{fp},winlogon:{FP}");
    let (code, out, _) = run(&s(&["--home", &hs, "--items", &mixed]), &p, &w, true);
    assert_eq!(code, 1);
    assert!(out.contains("fixed    wdigest") && out.contains(&format!("skipped  winlogon:{FP}")));

    // A failing write: exit 1 with the reason.
    let h2 = home("stale-fail");
    let w2 = FakeWriter::new()
        .with_reg(WDIGEST, "UseLogonCredential", RegData::Dword(1))
        .with_failing_value(WDIGEST, "UseLogonCredential");
    let items = format!("wdigest:{fp}");
    let (code, out, _) = run(
        &s(&["--home", &h2.to_string_lossy(), "--items", &items]),
        &p,
        &w2,
        true,
    );
    assert_eq!(code, 1);
    assert!(out.contains("FAILED   wdigest") && out.contains("access denied"));
}
