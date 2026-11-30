// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Agent OS Integrity service on the fake system: open criticals, ignore per value and across
//! restarts, Ignore all, daily due, state rows, Undo folder.

mod common;

use std::fs;
use std::sync::{Arc, Mutex};

use br_agent::host::OsIntegrityService;
use br_agent::host::os_integrity::ProviderFactory;
use br_osintegrity::{FakeProvider, SystemProvider};
use common::TempDir;

const WINLOGON: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon";

/// Factory whose system can be swapped between runs.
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
    assert_eq!(Some("restoreWinlogon"), fnd.fix.as_deref());
    assert!(!fnd.ignored);

    assert!(svc.set_ignored("winlogon", &fnd.fingerprint, true).unwrap());
    assert!(!svc.critical_open());
    let st2 = svc.state(true);
    assert_eq!(0, st2.critical_open);
    assert!(st2.rows.iter().find(|r| r.check == "winlogon").unwrap().findings[0].ignored);
    assert!(svc.set_ignored("bogus", &fnd.fingerprint, true).is_err());

    // Restart: the ignore is kept.
    let svc2 = OsIntegrityService::new(home.path(), f.clone());
    svc2.run(OsIntegrityService::MANUAL_BUDGET);
    assert!(!svc2.critical_open());

    // The value changes: the finding is back on its own.
    *cur.lock().unwrap() = bad_shell(r"explorer.exe, C:\Temp\two.exe");
    assert!(svc2.run(OsIntegrityService::MANUAL_BUDGET));
    assert!(svc2.critical_open());

    // Stop ignoring the old value; it no longer matters (pruned once the value is gone).
    let ig = fs::read_to_string(home.path().join("os-integrity").join("ignored.json")).unwrap();
    assert!(!ig.contains(&fnd.fingerprint), "stale ignore pruned: {ig}");
}

#[test]
fn ignore_all_and_stop_ignoring() {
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
fn auto_run_once_a_day_and_last_fix_folder() {
    let home = TempDir::new("osi-due");
    let (f, _) = switchable(FakeProvider::clean());
    let svc = OsIntegrityService::new(home.path(), f);
    assert!(svc.auto_due());
    svc.run_if_due();
    assert!(svc.state(true).last_run.is_some());
    assert!(!svc.auto_due(), "next automatic run in 24 h");

    let dir = home.path().join("os-integrity");
    assert_eq!(None, svc.last_fix());
    for name in ["backup-20261130T100000Z", "backup-20261130T120000Z"] {
        fs::create_dir_all(dir.join(name)).unwrap();
        fs::write(dir.join(name).join("undo.json"), b"{}").unwrap();
    }
    fs::create_dir_all(dir.join("backup-20261130T130000Z")).unwrap(); // no undo.json: not usable
    assert_eq!(Some("backup-20261130T120000Z".to_string()), svc.last_fix());
    assert_eq!(svc.last_fix(), svc.state(false).last_fix);
}

#[test]
fn plan_lists_changes_and_drops_values_that_changed() {
    let home = TempDir::new("osi-plan");
    let (f, cur) = switchable(bad_shell("explorer.exe, C:/Temp/one.exe"));
    let svc = OsIntegrityService::new(home.path(), f);
    svc.run(OsIntegrityService::MANUAL_BUDGET);
    let st = svc.state(true);
    let fp = st.rows.iter().find(|r| r.check == "winlogon").unwrap().findings[0]
        .fingerprint
        .clone();
    let items = vec![("winlogon".to_string(), fp)];

    let plan = svc.plan(&items).unwrap();
    assert_eq!(1, plan.items.len(), "{plan:?}");
    let item = &plan.items[0];
    assert_eq!("winlogon", item.check);
    assert!(!item.title.is_empty() && !item.changes.is_empty(), "{item:?}");

    // The value changed since the check: nothing to fix for that fingerprint.
    *cur.lock().unwrap() = bad_shell("explorer.exe, C:/Temp/two.exe");
    assert!(svc.plan(&items).unwrap().items.is_empty());

    assert!(svc.plan(&[("bogus".to_string(), "a".repeat(64))]).is_err());
}
