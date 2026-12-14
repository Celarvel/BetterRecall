// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Agent OS Integrity service on the fake system: open criticals, ignore per value and across
//! restarts, Ignore all, daily due, state rows with manual steps.

mod common;

use std::fs;
use std::sync::{Arc, Mutex};

use br_agent::host::OsIntegrityService;
use br_agent::host::os_integrity::ProviderFactory;
use br_osintegrity::{FakeProvider, SystemProvider};
use common::TempDir;

const WINLOGON: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon";

fn switchable(start: FakeProvider) -> (ProviderFactory, Arc<Mutex<FakeProvider>>) {
    let cur = Arc::new(Mutex::new(start));
    let c = cur.clone();
    let f: ProviderFactory = Arc::new(move || Box::new(c.lock().unwrap().clone()) as Box<dyn SystemProvider>);
    (f, cur)
}

fn bad_shell(v: &str) -> FakeProvider {
    FakeProvider::clean().with_reg_string(WINLOGON, "Shell", v)
}

#[test]
fn clean_system_has_no_open_finding_and_full_rows() {
    let _why = br_testwhy::why!("documented: OS Integrity reports all 22 read-only checks with zero open critical findings on a clean system (1d10e14, agents.md 3.2)");
    let home = TempDir::new("osi-clean");
    let (f, _) = switchable(FakeProvider::clean());
    let svc = OsIntegrityService::new(home.path(), f);
    let before = svc.state(true);
    assert!(before.last_run.is_none() && before.rows.is_empty());
    assert!(!svc.run(OsIntegrityService::MANUAL_BUDGET), "no change on a clean PC");
    let st = svc.state(true);
    assert!(st.enabled && !st.running && st.last_run.is_some());
    assert_eq!(br_osintegrity::CHECKS.len(), st.rows.len());
    assert_eq!(0, st.critical_open);
    assert!(!svc.critical_open());
    assert!(st.rows.iter().all(|r| r.state != "findings"), "{:?}", st.rows);
    assert!(st.rows.iter().all(|r| !r.title.is_empty()));
}

#[test]
fn critical_finding_ignore_per_value_and_restart() {
    let _why = br_testwhy::why!("documented: OS Integrity ignores persist per (check, value_fingerprint) across restarts, resurface if value changes, and prune stale entries (agents.md 3.2)");
    let home = TempDir::new("osi-ignore");
    let (f, cur) = switchable(bad_shell(r"explorer.exe, C:\Temp\one.exe"));
    let svc = OsIntegrityService::new(home.path(), f.clone());
    assert!(svc.run(OsIntegrityService::MANUAL_BUDGET), "critical appeared");
    assert!(svc.critical_open());
    let st = svc.state(true);
    assert_eq!(1, st.critical_open);
    let row = st.rows.iter().find(|r| r.check == "winlogon").unwrap();
    assert_eq!("findings", row.state);
    assert_eq!("critical", row.severity);
    let fnd = &row.findings[0];
    assert!(fnd.manual.as_deref().is_some_and(|m| m.contains("explorer.exe")), "{fnd:?}");
    assert!(!fnd.ignored);

    assert!(svc.set_ignored("winlogon", &fnd.fingerprint, true).unwrap());
    assert!(!svc.critical_open());
    let st2 = svc.state(true);
    assert_eq!(0, st2.critical_open);
    assert!(st2.rows.iter().find(|r| r.check == "winlogon").unwrap().findings[0].ignored);
    assert!(svc.set_ignored("bogus", &fnd.fingerprint, true).is_err());

    let svc2 = OsIntegrityService::new(home.path(), f.clone());
    svc2.run(OsIntegrityService::MANUAL_BUDGET);
    assert!(!svc2.critical_open());

    *cur.lock().unwrap() = bad_shell(r"explorer.exe, C:\Temp\two.exe");
    assert!(svc2.run(OsIntegrityService::MANUAL_BUDGET));
    assert!(svc2.critical_open());

    let ig = fs::read_to_string(home.path().join("os-integrity").join("ignored.json")).unwrap();
    assert!(!ig.contains(&fnd.fingerprint), "stale ignore pruned: {ig}");
}

#[test]
fn ignore_all_and_stop_ignoring() {
    let _why = br_testwhy::why!("documented: os-integrity ignore-all suppresses all open findings and unignore reopens them (1d10e14, agents.md 2.2, 3.2)");
    let home = TempDir::new("osi-all");
    let p = bad_shell(r"C:\Temp\evil.exe").with_reg_string(WINLOGON, "TaskMan", r"C:\Temp\t.exe");
    let (f, _) = switchable(p);
    let svc = OsIntegrityService::new(home.path(), f);
    svc.run(OsIntegrityService::MANUAL_BUDGET);
    assert!(svc.critical_open());
    let n = svc.ignore_all().unwrap();
    assert!(n >= 2, "{n}");
    assert!(!svc.critical_open());
    let st = svc.state(true);
    assert_eq!(0, st.critical_open);
    let row = st.rows.iter().find(|r| r.check == "winlogon").unwrap();
    assert!(row.findings.iter().all(|x| x.ignored));
    let fp = row.findings[0].fingerprint.clone();
    assert!(svc.set_ignored("winlogon", &fp, false).unwrap());
    assert!(svc.critical_open());
    assert!(!svc.set_ignored("winlogon", &fp, false).unwrap(), "already not ignored");
}

#[test]
fn a_failed_ignore_save_keeps_the_finding_open() {
    let _why = br_testwhy::why!("S17-1-05 (bcd1132): OS Integrity updated its in-RAM ignore list even when saving ignored.json failed; failed save must roll back and keep findings open");
    let home = TempDir::new("osi-nosave");
    let (f, _) = switchable(bad_shell(r"C:\Temp\evil.exe"));
    let svc = OsIntegrityService::new(home.path(), f);
    svc.run(OsIntegrityService::MANUAL_BUDGET);
    assert!(svc.critical_open());
    fs::create_dir_all(home.path().join("os-integrity").join("ignored.json.tmp")).unwrap();
    let st = svc.state(true);
    let fp = st.rows.iter().find(|r| r.check == "winlogon").unwrap().findings[0]
        .fingerprint
        .clone();
    assert!(svc.set_ignored("winlogon", &fp, true).is_err());
    assert!(svc.critical_open());
    assert!(svc.ignore_all().is_err());
    assert!(svc.critical_open());
    let st = svc.state(true);
    assert!(st.rows.iter().all(|r| r.findings.iter().all(|x| !x.ignored)));
}

#[test]
fn auto_run_once_a_day() {
    let _why = br_testwhy::why!("documented: OS Integrity automatic check runs at most once every 24 hours (1d10e14, agents.md 3.2)");
    let home = TempDir::new("osi-due");
    let (f, _) = switchable(FakeProvider::clean());
    let svc = OsIntegrityService::new(home.path(), f);
    assert!(svc.auto_due());
    svc.run_if_due();
    assert!(svc.state(true).last_run.is_some());
    assert!(!svc.auto_due(), "next automatic run in 24 h");
}
