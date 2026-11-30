// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Fix helper: plan per fix id, wanted/changed fingerprints, undo log before each change, exact
//! undo, failures, hosts rewrite, sealed log.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use br_osintegrity::fix::{
    RESULT_FILE, SEAL_KEY, UNDO_FILE, backup_folder_name, is_backup_folder_name, remove_hosts_entry,
};
use br_osintegrity::{
    CheckId, FakeProvider, FakeWriter, Finding, FixId, FixReport, LocalAccount, Op, Outcome,
    PlannedFix, RegData, ScheduledTaskEntry, ServiceEntry, SigState, apply, plan, run_check, undo,
};

const SYS32: &str = r"C:\Windows\System32";
const IFEO_SETHC: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\sethc.exe";
const WINLOGON: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon";
const WINDOWS: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows";
const LSA: &str = r"SYSTEM\CurrentControlSet\Control\Lsa";
const SVC_KEY: &str = r"SYSTEM\CurrentControlSet\Services\EvilSvc";
const UAC: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
const WDIGEST: &str = r"SYSTEM\CurrentControlSet\Control\SecurityProviders\WDigest";
const TS: &str = r"SYSTEM\CurrentControlSet\Control\Terminal Server";
const RDP: &str = r"SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp";
const SMB: &str = r"SYSTEM\CurrentControlSet\Services\LanmanServer\Parameters";
const HOSTS: &str = r"C:\Windows\System32\drivers\etc\hosts";
const HOSTS_TEXT: &str = "# Copyright (c) Microsoft Corp.\r\n127.0.0.1 localhost\r\n0.0.0.0 github.com api.example.org # mine\r\n10.0.0.5 nas.local\r\n0.0.0.0 huggingface.co\r\n";

fn tmp_dir(name: &str) -> PathBuf {
    let base = std::env::var_os("BR_TEST_TMP")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("osi-fix-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(dir.with_file_name(format!(
        "{}-undone",
        dir.file_name().unwrap().to_string_lossy()
    )));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Sets each value on both the provider (what the checks read) and the writer (what fixes change).
fn both(
    mut p: FakeProvider,
    mut w: FakeWriter,
    values: &[(&str, &str, RegData)],
) -> (FakeProvider, FakeWriter) {
    for (key, name, data) in values {
        p = match data {
            RegData::Sz(s) | RegData::ExpandSz(s) => p.with_reg_string(key, name, s),
            RegData::MultiSz(v) => {
                let refs: Vec<&str> = v.iter().map(String::as_str).collect();
                p.with_reg_multi_string(key, name, &refs)
            }
            RegData::Dword(d) => p.with_reg_dword(key, name, *d),
            RegData::Raw { .. } => p,
        };
        w = w.with_reg(key, name, data.clone());
    }
    (p, w)
}

fn sz(s: &str) -> RegData {
    RegData::Sz(s.to_string())
}

/// A system with one problem per automatic fix.
fn broken() -> (FakeProvider, FakeWriter) {
    let p = FakeProvider::clean()
        .with_file(Path::new(SYS32).join("sethc.exe"), SigState::Unsigned, None)
        .with_file(Path::new(SYS32).join("evil.dll"), SigState::Unsigned, None)
        .with_services(Ok(vec![ServiceEntry {
            name: "EvilSvc".to_string(),
            image_path: r"C:\Windows\System32\cmd.exe /c C:\Users\Public\x.bat".to_string(),
            account: "LocalSystem".to_string(),
            start_type: Some(2),
            service_type: Some(0x10),
        }]))
        .with_tasks(Ok(vec![ScheduledTaskEntry {
            path: r"\Evil\Updater".to_string(),
            principal: r"NT AUTHORITY\SYSTEM".to_string(),
            command: "powershell.exe".to_string(),
            arguments: "-enc AAAA".to_string(),
            enabled: true,
        }]))
        .with_accounts(Ok(vec![LocalAccount {
            name: "Guest".to_string(),
            rid: 501,
            enabled: true,
            password_not_required: true,
            is_admin: false,
        }]))
        .with_firewall(Ok(br_osintegrity::FirewallProfiles {
            domain: true,
            private: true,
            public: false,
        }))
        .with_hosts(Ok(Some(HOSTS_TEXT.to_string())))
        .without_reg_value(RDP, "UserAuthentication");
    let w = FakeWriter::new().with_file(HOSTS, HOSTS_TEXT.as_bytes());
    both(
        p,
        w,
        &[
            (IFEO_SETHC, "Debugger", sz(r"C:\Windows\System32\cmd.exe")),
            (
                WINLOGON,
                "Shell",
                sz(r"explorer.exe, C:\Users\Public\evil.exe"),
            ),
            (
                WINLOGON,
                "Userinit",
                sz(r"C:\Windows\system32\userinit.exe, C:\evil.exe,"),
            ),
            (WINLOGON, "TaskMan", sz(r"C:\evil.exe")),
            (WINDOWS, "AppInit_DLLs", sz(r"C:\evil.dll")),
            (WINDOWS, "LoadAppInit_DLLs", RegData::Dword(1)),
            (
                LSA,
                "Security Packages",
                RegData::MultiSz(vec!["kerberos".into(), "evil".into(), "schannel".into()]),
            ),
            (SVC_KEY, "Start", RegData::Dword(2)),
            (UAC, "EnableLUA", RegData::Dword(0)),
            (UAC, "ConsentPromptBehaviorAdmin", RegData::Dword(0)),
            (WDIGEST, "UseLogonCredential", RegData::Dword(1)),
            (TS, "fDenyTSConnections", RegData::Dword(0)),
            (SMB, "SMB1", RegData::Dword(1)),
        ],
    )
}

const ALL: &[CheckId] = &[
    CheckId::AccessibilityBinary,
    CheckId::IfeoDebugger,
    CheckId::Winlogon,
    CheckId::AppInitDlls,
    CheckId::LsaPackages,
    CheckId::SystemShellService,
    CheckId::SystemShellTask,
    CheckId::WmiPersistence,
    CheckId::BuiltinAdmin,
    CheckId::UacOff,
    CheckId::Wdigest,
    CheckId::FirewallOff,
    CheckId::RdpNoNla,
    CheckId::Smb1,
    CheckId::HostsRedirect,
    CheckId::DefenderOff,
    CheckId::SecureBootOff,
    CheckId::LsaProtection,
    CheckId::OsOutOfSupport,
];

fn findings(p: &FakeProvider, checks: &[CheckId]) -> Vec<Finding> {
    checks
        .iter()
        .flat_map(|c| match run_check(*c, p).outcome {
            Outcome::Findings(v) => v,
            _ => Vec::new(),
        })
        .collect()
}

fn wanted_of(f: &[Finding]) -> Vec<(CheckId, String)> {
    f.iter()
        .filter(|f| f.fix.is_some())
        .map(|f| (f.check, f.value_fingerprint.clone()))
        .collect()
}

fn ops_for<'a>(plans: &'a [PlannedFix], title_part: &str, all: &[Finding]) -> &'a PlannedFix {
    let f = all
        .iter()
        .find(|f| f.title.contains(title_part))
        .unwrap_or_else(|| panic!("no finding titled *{title_part}*"));
    plans
        .iter()
        .find(|p| p.fingerprint == f.value_fingerprint)
        .unwrap_or_else(|| panic!("no plan for *{title_part}*"))
}

fn set(key: &str, name: &str, data: RegData) -> Op {
    Op::SetValue {
        key: key.to_string(),
        name: name.to_string(),
        data,
    }
}

fn del(key: &str, name: &str) -> Op {
    Op::DeleteValue {
        key: key.to_string(),
        name: name.to_string(),
    }
}

fn run(argv: &[&str], undo: Option<&[&str]>) -> Op {
    let v = |a: &[&str]| a.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    Op::Run {
        argv: v(argv),
        undo_argv: undo.map(v),
    }
}

#[test]
fn plan_per_fix_id_gives_expected_ops() {
    let (p, _) = broken();
    let all = findings(&p, ALL);
    let plans = plan(&p, &wanted_of(&all));
    assert_eq!(
        plans.len(),
        wanted_of(&all).len(),
        "every fixable finding is planned"
    );

    let sethc = format!(r"{SYS32}\sethc.exe");
    let a = ops_for(&plans, "Unsigned accessibility binary: sethc.exe", &all);
    assert_eq!(a.fix, FixId::RepairAccessibilityBinary);
    let sfc = format!(r"{SYS32}\sfc.exe");
    let scan = format!("/scanfile={sethc}");
    assert_eq!(a.ops, vec![run(&[&sfc, &scan], None)]);
    assert!(a.summary[0].contains("cannot be undone"));

    assert_eq!(
        ops_for(&plans, "IFEO Debugger set on sethc.exe", &all).ops,
        vec![del(IFEO_SETHC, "Debugger")]
    );
    assert_eq!(
        ops_for(&plans, "Winlogon Shell modified", &all).ops,
        vec![set(WINLOGON, "Shell", sz("explorer.exe"))]
    );
    assert_eq!(
        ops_for(&plans, "Winlogon Userinit modified", &all).ops,
        vec![set(
            WINLOGON,
            "Userinit",
            sz(r"C:\Windows\System32\userinit.exe,")
        )]
    );
    assert_eq!(
        ops_for(&plans, "Winlogon TaskMan", &all).ops,
        vec![del(WINLOGON, "TaskMan")]
    );
    assert_eq!(
        ops_for(&plans, "AppInit_DLLs injection", &all).ops,
        vec![
            set(WINDOWS, "AppInit_DLLs", sz("")),
            set(WINDOWS, "LoadAppInit_DLLs", RegData::Dword(0))
        ]
    );
    let lsa = ops_for(&plans, "Unsigned LSA package: evil", &all);
    assert!(lsa.restart_needed);
    assert_eq!(
        lsa.ops,
        vec![Op::RemoveMultiSzEntry {
            key: LSA.to_string(),
            name: "Security Packages".to_string(),
            entry: "evil".to_string()
        }]
    );
    let svc = ops_for(&plans, "Suspicious LocalSystem service: EvilSvc", &all);
    assert_eq!(svc.ops, vec![set(SVC_KEY, "Start", RegData::Dword(4))]);
    let schtasks = format!(r"{SYS32}\schtasks.exe");
    assert_eq!(
        ops_for(
            &plans,
            r"Suspicious SYSTEM scheduled task: \Evil\Updater",
            &all
        )
        .ops,
        vec![run(
            &[&schtasks, "/Change", "/TN", r"\Evil\Updater", "/Disable"],
            Some(&[&schtasks, "/Change", "/TN", r"\Evil\Updater", "/Enable"])
        )]
    );
    let net = format!(r"{SYS32}\net.exe");
    assert_eq!(
        ops_for(&plans, "Built-in Guest account is enabled", &all).ops,
        vec![run(
            &[&net, "user", "Guest", "/active:no"],
            Some(&[&net, "user", "Guest", "/active:yes"])
        )]
    );
    let lua = ops_for(&plans, "(EnableLUA) is off", &all);
    assert!(lua.restart_needed);
    assert_eq!(lua.ops, vec![set(UAC, "EnableLUA", RegData::Dword(1))]);
    assert_eq!(
        ops_for(&plans, "UAC admin elevation prompt is off", &all).ops,
        vec![set(UAC, "ConsentPromptBehaviorAdmin", RegData::Dword(5))]
    );
    assert_eq!(
        ops_for(&plans, "WDigest", &all).ops,
        vec![set(WDIGEST, "UseLogonCredential", RegData::Dword(0))]
    );
    let netsh = format!(r"{SYS32}\netsh.exe");
    assert_eq!(
        ops_for(&plans, "Firewall Public profile is off", &all).ops,
        vec![run(
            &[&netsh, "advfirewall", "set", "publicprofile", "state", "on"],
            Some(&[
                &netsh,
                "advfirewall",
                "set",
                "publicprofile",
                "state",
                "off"
            ])
        )]
    );
    assert_eq!(
        ops_for(&plans, "Remote Desktop enabled without", &all).ops,
        vec![set(RDP, "UserAuthentication", RegData::Dword(1))]
    );
    assert_eq!(
        ops_for(&plans, "SMBv1 server", &all).ops,
        vec![set(SMB, "SMB1", RegData::Dword(0))]
    );
    assert_eq!(
        ops_for(&plans, "Hosts file redirects github.com", &all).ops,
        vec![Op::RemoveHostsEntry {
            path: PathBuf::from(HOSTS),
            host: "github.com".to_string(),
            ip: "0.0.0.0".to_string()
        }]
    );
    for p in &plans {
        assert!(!p.summary.is_empty(), "{:?} has a summary", p.fix);
    }
}

#[test]
fn manual_only_findings_are_never_planned() {
    let p = FakeProvider::clean()
        .with_wmi_consumers(Ok(vec![br_osintegrity::WmiConsumer {
            name: "Bad".to_string(),
            executable_path: String::new(),
            command_line_template: "cmd /c calc".to_string(),
        }]))
        .with_reg_dword(r"SYSTEM\CurrentControlSet\Services\mrxsmb10", "Start", 2)
        .with_reg_dword(LSA, "RunAsPPL", 0)
        .with_defender(Ok(Some(br_osintegrity::DefenderStatus {
            is_active_av: true,
            real_time_protection_enabled: Some(false),
            tamper_protection_enabled: Some(false),
        })))
        .with_reg_dword(
            r"SYSTEM\CurrentControlSet\Control\SecureBoot\State",
            "UEFISecureBootEnabled",
            0,
        );
    let all = findings(&p, ALL);
    for c in [
        CheckId::WmiPersistence,
        CheckId::Smb1,
        CheckId::LsaProtection,
        CheckId::DefenderOff,
        CheckId::SecureBootOff,
    ] {
        let f: Vec<_> = all.iter().filter(|f| f.check == c).collect();
        assert!(!f.is_empty(), "{c} has a finding");
        assert!(
            f.iter()
                .all(|f| f.fix.is_none() && f.manual_steps.is_some()),
            "{c} manual only"
        );
    }
    let wanted: Vec<_> = all
        .iter()
        .map(|f| (f.check, f.value_fingerprint.clone()))
        .collect();
    assert!(plan(&p, &wanted).is_empty());
}

#[test]
fn only_wanted_fingerprints_are_fixed() {
    let (p, w) = broken();
    let all = findings(&p, &[CheckId::Winlogon]);
    let shell = all.iter().find(|f| f.title.contains("Shell")).unwrap();
    let plans = plan(&p, &[(CheckId::Winlogon, shell.value_fingerprint.clone())]);
    assert_eq!(plans.len(), 1);
    let dir = tmp_dir("only-wanted");
    let report = apply(&w, &plans, &dir.join("backup-20261130T120000Z"));
    assert!(report.all_applied());
    assert_eq!(w.reg(WINLOGON, "Shell"), Some(sz("explorer.exe")));
    assert_eq!(
        w.reg(WINLOGON, "TaskMan"),
        Some(sz(r"C:\evil.exe")),
        "not asked for"
    );
    assert_eq!(
        w.reg(WINLOGON, "Userinit"),
        Some(sz(r"C:\Windows\system32\userinit.exe, C:\evil.exe,"))
    );
}

#[test]
fn changed_value_is_not_fixed() {
    let (p, _) = broken();
    let f = findings(&p, &[CheckId::Winlogon]);
    let shell_fp = f
        .iter()
        .find(|f| f.title.contains("Shell"))
        .unwrap()
        .value_fingerprint
        .clone();
    // The value changed after the user looked at it: the old fingerprint no longer matches.
    let changed = p.with_reg_string(WINLOGON, "Shell", r"C:\other.exe");
    assert!(plan(&changed, &[(CheckId::Winlogon, shell_fp.clone())]).is_empty());
    // Fixed in the meantime: nothing to plan either.
    let fixed = changed.with_reg_string(WINLOGON, "Shell", "explorer.exe");
    assert!(plan(&fixed, &[(CheckId::Winlogon, shell_fp)]).is_empty());
    // Wrong check id for a real fingerprint: not planned.
    let (p2, _) = broken();
    let fp = findings(&p2, &[CheckId::Wdigest])[0]
        .value_fingerprint
        .clone();
    assert!(plan(&p2, &[(CheckId::Winlogon, fp)]).is_empty());
}

#[test]
fn undo_log_is_written_before_each_change() {
    let (p, w) = broken();
    let all = findings(&p, ALL);
    let plans = plan(&p, &wanted_of(&all));
    let backup = tmp_dir("before-each").join("backup-20261130T120000Z");
    let w = w.with_undo_probe(backup.join(UNDO_FILE));
    let report = apply(&w, &plans, &backup);
    assert!(report.all_applied(), "{report:?}");
    let counts = w.undo_probe_counts();
    assert!(counts.len() > 15, "one probe per change: {counts:?}");
    for (i, n) in counts.iter().enumerate() {
        assert_eq!(
            *n,
            i + 1,
            "change {i} happened after its undo entry was saved"
        );
    }
    let calls = w.calls();
    assert_eq!(calls.first().map(String::as_str), Some("restore-begin"));
    assert_eq!(calls.last().map(String::as_str), Some("restore-end 1"));
    let result: FixReport =
        serde_json::from_slice(&fs::read(backup.join(RESULT_FILE)).unwrap()).unwrap();
    assert_eq!(result, report);
    assert_eq!(result.restore_point, "created");
    assert!(result.restart_needed());
    assert!(
        w.reg(SEAL_KEY, "backup-20261130T120000Z").is_some(),
        "log sealed"
    );
}

#[test]
fn undo_restores_every_old_value_exactly_and_renames_folder() {
    let (p, w) = broken();
    let before = w.reg_snapshot();
    assert!(
        w.reg(RDP, "UserAuthentication").is_none(),
        "absent before the fix"
    );
    let all = findings(&p, ALL);
    let plans = plan(&p, &wanted_of(&all));
    let backup = tmp_dir("undo-exact").join("backup-20261130T120000Z");
    assert!(apply(&w, &plans, &backup).all_applied());
    assert_ne!(w.reg_snapshot(), before);
    assert_eq!(w.reg(RDP, "UserAuthentication"), Some(RegData::Dword(1)));
    assert_eq!(
        w.reg(LSA, "Security Packages"),
        Some(RegData::MultiSz(vec!["kerberos".into(), "schannel".into()]))
    );
    let hosts_after = String::from_utf8(w.file(HOSTS).unwrap()).unwrap();
    assert!(!hosts_after.contains("github.com") && !hosts_after.contains("huggingface.co"));
    let calls_before_undo = w.calls().len();

    let report = undo(&w, &backup);
    assert!(report.ok(), "{report:?}");
    assert_eq!(
        w.reg_snapshot(),
        before,
        "every value restored, absent ones deleted"
    );
    assert_eq!(
        w.file(HOSTS).unwrap(),
        HOSTS_TEXT.as_bytes(),
        "hosts restored byte for byte"
    );
    let undo_calls = w.calls()[calls_before_undo..].to_vec();
    let netsh = format!(r"{SYS32}\netsh.exe");
    assert!(undo_calls.contains(&format!(
        "run {netsh} advfirewall set publicprofile state off"
    )));
    assert!(undo_calls.contains(&format!(r"run {SYS32}\net.exe user Guest /active:yes")));
    assert!(undo_calls.contains(&format!(
        r"run {SYS32}\schtasks.exe /Change /TN \Evil\Updater /Enable"
    )));
    assert!(
        !undo_calls.iter().any(|c| c.contains("sfc.exe")),
        "sfc has no inverse"
    );
    assert!(
        report
            .steps
            .iter()
            .any(|s| s.what.starts_with("Cannot be undone"))
    );

    let undone = backup.with_file_name("backup-20261130T120000Z-undone");
    assert_eq!(report.renamed_to.as_deref(), Some(undone.as_path()));
    assert!(!backup.exists() && undone.join(UNDO_FILE).is_file());
    assert!(
        w.reg(SEAL_KEY, "backup-20261130T120000Z").is_none(),
        "seal removed"
    );
}

#[test]
fn failing_op_is_reported_and_the_rest_still_applied() {
    let (p, w) = broken();
    let netsh = format!(r"{SYS32}\netsh.exe");
    let w = w
        .with_failing_value(WDIGEST, "UseLogonCredential")
        .with_exit_code(
            &[&netsh, "advfirewall", "set", "publicprofile", "state", "on"],
            1,
        )
        .with_restore_point(Err("System Restore is off".to_string()));
    let all = findings(&p, ALL);
    let plans = plan(&p, &wanted_of(&all));
    let backup = tmp_dir("failing").join("backup-20261130T120000Z");
    let report = apply(&w, &plans, &backup);
    assert!(!report.all_applied());
    assert_eq!(report.restore_point, "not created: System Restore is off");
    let failed: Vec<_> = report.plans.iter().filter(|r| !r.applied).collect();
    assert_eq!(failed.len(), 2, "{failed:?}");
    let wd = failed.iter().find(|r| r.check == CheckId::Wdigest).unwrap();
    assert!(wd.message.as_deref().unwrap().contains("access denied"));
    let fw = failed
        .iter()
        .find(|r| r.check == CheckId::FirewallOff)
        .unwrap();
    assert_eq!(fw.message.as_deref(), Some("netsh.exe exited with code 1"));
    assert_eq!(report.plans.len() - failed.len(), plans.len() - 2);
    assert_eq!(
        w.reg(SMB, "SMB1"),
        Some(RegData::Dword(0)),
        "later plans still ran"
    );
    assert!(
        !w.calls().iter().any(|c| c == "restore-end 1"),
        "no restore point to close"
    );
    assert_eq!(
        w.reg(WDIGEST, "UseLogonCredential"),
        Some(RegData::Dword(1)),
        "failed write left it"
    );
}

#[test]
fn hosts_rewrite_keeps_unrelated_lines() {
    let out = remove_hosts_entry(HOSTS_TEXT.as_bytes(), "github.com", "0.0.0.0");
    assert_eq!(
        String::from_utf8(out.clone()).unwrap(),
        "# Copyright (c) Microsoft Corp.\r\n127.0.0.1 localhost\r\n0.0.0.0 api.example.org # mine\r\n10.0.0.5 nas.local\r\n0.0.0.0 huggingface.co\r\n"
    );
    let out = remove_hosts_entry(&out, "HuggingFace.co.", "0.0.0.0");
    assert_eq!(
        String::from_utf8(out.clone()).unwrap(),
        "# Copyright (c) Microsoft Corp.\r\n127.0.0.1 localhost\r\n0.0.0.0 api.example.org # mine\r\n10.0.0.5 nas.local\r\n"
    );
    // Another IP, a comment mentioning the host, and a missing host leave the file unchanged.
    let text = b"# 0.0.0.0 github.com\n1.2.3.4 github.com\nno-newline-at-end";
    assert_eq!(
        remove_hosts_entry(text, "github.com", "0.0.0.0"),
        text.to_vec()
    );
}

#[test]
fn tampered_undo_log_is_refused() {
    let (p, w) = broken();
    let fp = findings(&p, &[CheckId::Wdigest])[0]
        .value_fingerprint
        .clone();
    let plans = plan(&p, &[(CheckId::Wdigest, fp)]);
    let backup = tmp_dir("tamper").join("backup-20261130T120000Z");
    assert!(apply(&w, &plans, &backup).all_applied());
    let log_path = backup.join(UNDO_FILE);
    let text = fs::read_to_string(&log_path).unwrap();
    fs::write(&log_path, text.replace("UseLogonCredential", "Evil")).unwrap();
    let calls = w.calls().len();
    let report = undo(&w, &backup);
    assert!(!report.ok());
    assert!(
        report
            .error
            .as_deref()
            .unwrap()
            .contains("changed after the fix")
    );
    assert_eq!(w.calls().len(), calls, "nothing replayed");
    assert!(backup.exists(), "folder kept");

    // A log with no seal at all (planted by another program) is refused too.
    let planted = tmp_dir("planted").join("backup-20261130T130000Z");
    fs::create_dir_all(&planted).unwrap();
    fs::copy(&log_path, planted.join(UNDO_FILE)).unwrap();
    assert!(
        undo(&w, &planted)
            .error
            .unwrap()
            .contains("no sealed undo record")
    );
}

#[test]
fn nothing_planned_writes_no_restore_point() {
    let w = FakeWriter::new();
    let backup = tmp_dir("empty").join("backup-20261130T120000Z");
    let report = apply(&w, &[], &backup);
    assert_eq!(report.restore_point, "not needed");
    assert!(w.calls().is_empty());
    assert!(!backup.join(UNDO_FILE).exists());
}

#[test]
fn backup_folder_names() {
    let t = UNIX_EPOCH + Duration::from_secs(1_795_953_600); // 2026-11-29T12:00:00Z
    let name = backup_folder_name(t);
    assert_eq!(name, "backup-20261129T120000Z");
    assert!(is_backup_folder_name(&name));
    for bad in [
        "backup-20261129T120000",
        "backup-20261129-120000Z",
        "backup-2026112XT120000Z",
        "backup-20261129T120000Z-undone",
        "../backup-20261129T120000Z",
        "Backup-20261129T120000Z",
    ] {
        assert!(!is_backup_folder_name(bad), "{bad}");
    }
}

#[test]
fn finding_json_without_target_still_reads_and_target_is_skipped_when_none() {
    let json = r#"{"check":"wdigest","severity":"warning","title":"t","detail":"d","valueFingerprint":"ab","fix":"disableWdigest"}"#;
    let f: Finding = serde_json::from_str(json).unwrap();
    assert_eq!(f.target, None);
    let out = serde_json::to_string(&f).unwrap();
    assert!(!out.contains("target"));
    let (p, _) = broken();
    let with_target = serde_json::to_string(&findings(&p, &[CheckId::Wdigest])[0]).unwrap();
    assert!(
        with_target.contains(r#""target":{"kind":"regValue""#),
        "{with_target}"
    );
}
