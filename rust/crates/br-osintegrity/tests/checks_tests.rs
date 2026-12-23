// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Unit tests for all 22 OS Integrity checks using `FakeProvider`, plus an ignored smoke test
//! against the real machine via `WindowsProvider`.

use std::time::Duration;

use br_osintegrity::{
    CHECKS, CheckId, DateYmd, DefenderStatus, FakeProvider, FirewallProfiles, FirmwareKind,
    LocalAccount, OsVersionInfo, Outcome, ProviderError, Report, ScheduledTaskEntry, ServiceEntry,
    Severity, SigState, WmiConsumer, run_all, run_check,
};

fn findings_of(outcome: Outcome) -> Vec<br_osintegrity::Finding> {
    match outcome {
        Outcome::Findings(f) => f,
        other => panic!("expected Findings, got {other:?}"),
    }
}

#[test]
fn clean_system_gives_no_findings() {
    let _why = br_testwhy::why!("documented: all 22 OS Integrity security checks must report Clean or NotPresent on a clean Windows state without false alarms (agents.md 3.13)");
    let provider = FakeProvider::clean();
    let report = run_all(&provider, Duration::from_secs(10));

    assert_eq!(report.results.len(), CHECKS.len());
    assert!(!report.started.is_empty());
    for res in &report.results {
        assert!(
            matches!(res.outcome, Outcome::Clean | Outcome::NotPresent),
            "expected Clean/NotPresent for {:?}, got {:?}",
            res.check,
            res.outcome
        );
    }
}

#[test]
fn check_table_has_22_unique_ids_matching_wire_names() {
    let _why = br_testwhy::why!("documented: OS Integrity defines 22 fixed wire check IDs in table order for IPC, CLI, and ignore storage (agents.md 3.13)");
    assert_eq!(CHECKS.len(), 22);
    let expected = [
        "accessibility-binary",
        "ifeo-debugger",
        "winlogon",
        "appinit-dlls",
        "lsa-packages",
        "system-shell-service",
        "system-shell-task",
        "wmi-persistence",
        "netsh-helper",
        "port-monitor",
        "builtin-admin",
        "admin-no-password",
        "uac-off",
        "wdigest",
        "lsa-protection",
        "defender-off",
        "firewall-off",
        "rdp-no-nla",
        "smb1",
        "secure-boot-off",
        "os-out-of-support",
        "hosts-redirect",
    ];
    let actual: Vec<&str> = CHECKS.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(actual, expected);
}

#[test]
fn accessibility_binary_catches_cmd_copied_over_sethc() {
    let _why = br_testwhy::why!("documented: accessibility-binary must catch Microsoft-signed swaps like cmd.exe over sethc.exe via OriginalFilename (agents.md 3.13)");
    let provider = FakeProvider::clean().with_file(
        r"C:\Windows\System32\sethc.exe",
        SigState::MicrosoftSigned,
        Some("Cmd.Exe"),
    );

    let res = run_check(CheckId::AccessibilityBinary, &provider);
    let findings = findings_of(res.outcome);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].severity, Severity::Critical);
    assert!(findings[0].manual_steps.is_some());
    assert!(findings[0].detail.contains("Cmd.Exe"));
}

#[test]
fn accessibility_binary_catches_unsigned_replacement() {
    let _why = br_testwhy::why!("documented: accessibility-binary flags unsigned accessibility binaries as Critical (agents.md 3.13)");
    let provider = FakeProvider::clean().with_file(
        r"C:\Windows\System32\utilman.exe",
        SigState::Unsigned,
        Some("utilman.exe"),
    );

    let findings = findings_of(run_check(CheckId::AccessibilityBinary, &provider).outcome);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].severity, Severity::Critical);
    assert!(findings[0].manual_steps.is_some());
}

#[test]
fn lite_build_missing_magnify_gives_info() {
    let _why = br_testwhy::why!("documented: debloated or Lite Windows builds remove accessibility tools so a missing binary must report Info, not Critical (v0.4.2-plan.md 1)");
    let provider = FakeProvider::clean().without_file(r"C:\Windows\System32\magnify.exe");

    let findings = findings_of(run_check(CheckId::AccessibilityBinary, &provider).outcome);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].severity, Severity::Info);
    assert!(findings[0].manual_steps.is_some());
    assert!(findings[0].detail.contains("magnify.exe"));
}

#[test]
fn ifeo_debugger_on_sethc_and_silent_process_exit_on_agent() {
    let _why = br_testwhy::why!("documented: ifeo-debugger flags IFEO Debugger and SilentProcessExit MonitorProcess on watched and own exes as Critical (agents.md 3.13)");
    let provider = FakeProvider::clean()
        .with_reg_string(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\sethc.exe",
            "Debugger",
            r"C:\Windows\System32\cmd.exe",
        )
        .with_reg_string(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\SilentProcessExit\BetterRecall.Agent.exe",
            "MonitorProcess",
            r"C:\Temp\evil.exe",
        );

    let findings = findings_of(run_check(CheckId::IfeoDebugger, &provider).outcome);
    assert_eq!(findings.len(), 2);
    assert!(findings.iter().all(|f| f.severity == Severity::Critical));
    assert!(findings.iter().all(|f| f.manual_steps.is_some()));
}

#[test]
fn winlogon_shell_userinit_taskman_detected() {
    let _why = br_testwhy::why!("documented: winlogon flags unexpected Shell, Userinit, or TaskMan values as Critical (agents.md 3.13)");
    let bad_shell = FakeProvider::clean().with_reg_string(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon",
        "Shell",
        "explorer.exe, C:\\Temp\\backdoor.exe",
    );
    let f1 = findings_of(run_check(CheckId::Winlogon, &bad_shell).outcome);
    assert_eq!(f1.len(), 1);
    assert_eq!(f1[0].severity, Severity::Critical);
    assert!(f1[0].manual_steps.is_some());

    let bad_userinit = FakeProvider::clean().with_reg_string(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon",
        "Userinit",
        r"C:\Windows\system32\userinit.exe,C:\Temp\evil.exe,",
    );
    let f2 = findings_of(run_check(CheckId::Winlogon, &bad_userinit).outcome);
    assert_eq!(f2.len(), 1);
    assert_eq!(f2[0].severity, Severity::Critical);

    let bad_taskman = FakeProvider::clean().with_reg_string(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon",
        "TaskMan",
        r"C:\Temp\hook.exe",
    );
    let f3 = findings_of(run_check(CheckId::Winlogon, &bad_taskman).outcome);
    assert_eq!(f3.len(), 1);
    assert_eq!(f3[0].severity, Severity::Critical);
}

#[test]
fn non_ascii_paths_do_not_panic_in_system_root_expansion() {
    let _why = br_testwhy::why!("S17-6-01 (bcd1132): OS Integrity check panicked on non-ASCII paths in Winlogon, services, and tasks; prefix strip must use str::get");
    let paths = [
        r"C:\Users\Đức\tool.exe",
        r"D:\a日本語\svc.exe",
        r"C:\Người dùng\Tải xuống\app.exe",
        r"\SystemRoot\システム\x.exe",
        r"System32\ユーザー\x.exe",
        "Đ",
        "日本",
    ];
    for path in paths {
        let shell = FakeProvider::clean().with_reg_string(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon",
            "Shell",
            path,
        );
        let f = findings_of(run_check(CheckId::Winlogon, &shell).outcome);
        assert_eq!(f.len(), 1, "{path}");

        let userinit = FakeProvider::clean().with_reg_string(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon",
            "Userinit",
            path,
        );
        let f = findings_of(run_check(CheckId::Winlogon, &userinit).outcome);
        assert_eq!(f.len(), 1, "{path}");

        let services = FakeProvider::clean().with_services(Ok(vec![ServiceEntry {
            name: "UnicodeSvc".to_string(),
            image_path: path.to_string(),
            account: "LocalSystem".to_string(),
            start_type: Some(2),
            service_type: Some(0x10),
        }]));
        assert!(!matches!(
            run_check(CheckId::SystemShellService, &services).outcome,
            Outcome::NotChecked(_)
        ));

        let tasks = FakeProvider::clean().with_tasks(Ok(vec![ScheduledTaskEntry {
            path: r"\UnicodeTask".to_string(),
            principal: "SYSTEM".to_string(),
            command: path.to_string(),
            arguments: path.to_string(),
            enabled: true,
        }]));
        assert!(!matches!(
            run_check(CheckId::SystemShellTask, &tasks).outcome,
            Outcome::NotChecked(_)
        ));
    }
}

#[test]
fn appinit_dlls_fires_only_when_set_and_enabled() {
    let _why = br_testwhy::why!("documented: appinit-dlls flags AppInit_DLLs only when LoadAppInit_DLLs is enabled, plus any AppCertDlls entry, as Critical (agents.md 3.13)");
    let disabled = FakeProvider::clean()
        .with_reg_string(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows",
            "AppInit_DLLs",
            r"C:\Temp\hook.dll",
        )
        .with_reg_dword(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows",
            "LoadAppInit_DLLs",
            0,
        );
    assert_eq!(
        run_check(CheckId::AppInitDlls, &disabled).outcome,
        Outcome::Clean
    );

    let enabled = disabled.with_reg_dword(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows",
        "LoadAppInit_DLLs",
        1,
    );
    let findings = findings_of(run_check(CheckId::AppInitDlls, &enabled).outcome);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].severity, Severity::Critical);
    assert!(findings[0].manual_steps.is_some());

    let appcert = FakeProvider::clean().with_reg_string(
        r"SYSTEM\CurrentControlSet\Control\Session Manager\AppCertDlls",
        "EvilHook",
        r"C:\Temp\appcert.dll",
    );
    let f_cert = findings_of(run_check(CheckId::AppInitDlls, &appcert).outcome);
    assert_eq!(f_cert.len(), 1);
    assert_eq!(f_cert[0].severity, Severity::Critical);
}

#[test]
fn lsa_packages_catches_unsigned_package() {
    let _why = br_testwhy::why!("documented: lsa-packages flags unsigned Security/Authentication/Notification package DLLs as Critical (agents.md 3.13)");
    let provider = FakeProvider::clean()
        .with_reg_multi_string(
            r"SYSTEM\CurrentControlSet\Control\Lsa",
            "Security Packages",
            &["kerberos", "evilssp"],
        )
        .with_file(
            r"C:\Windows\System32\evilssp.dll",
            SigState::Unsigned,
            Some("evilssp.dll"),
        );

    let findings = findings_of(run_check(CheckId::LsaPackages, &provider).outcome);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].severity, Severity::Critical);
    assert!(findings[0].manual_steps.is_some());
    assert!(findings[0].detail.contains("evilssp"));
}

#[test]
fn system_shell_service_catches_powershell_enc_from_user_writable_folder() {
    let _why = br_testwhy::why!("documented: system-shell-service flags enabled LocalSystem shell services from writable folders as Critical and skips disabled services (agents.md 3.13)");
    let provider = FakeProvider::clean().with_services(Ok(vec![
        ServiceEntry {
            name: "CleanSvc".to_string(),
            image_path: r"C:\Windows\System32\svchost.exe -k netsvcs".to_string(),
            account: "LocalSystem".to_string(),
            start_type: Some(2),
            service_type: Some(0x20),
        },
        ServiceEntry {
            name: "EvilSvc".to_string(),
            image_path: r"C:\Users\Public\powershell.exe -enc SQBFAFgA".to_string(),
            account: "LocalSystem".to_string(),
            start_type: Some(2),
            service_type: Some(0x10),
        },
        ServiceEntry {
            name: "DisabledEvilSvc".to_string(),
            image_path: r"C:\Users\Public\powershell.exe -enc SQBFAFgA".to_string(),
            account: "LocalSystem".to_string(),
            start_type: Some(4),
            service_type: Some(0x10),
        },
    ]));

    let findings = findings_of(run_check(CheckId::SystemShellService, &provider).outcome);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].severity, Severity::Critical);
    assert!(findings[0].manual_steps.is_some());
    assert!(findings[0].detail.contains("EvilSvc"));
}

#[test]
fn wmi_persistence_fires_on_consumer_and_skips_on_access_denied() {
    let _why = br_testwhy::why!("documented: wmi-persistence flags root\\subscription CommandLineEventConsumer as Critical and reports NotChecked on access denied (agents.md 3.13)");
    let present = FakeProvider::clean().with_wmi_consumers(Ok(vec![WmiConsumer {
        name: "BackdoorConsumer".to_string(),
        executable_path: r"C:\Windows\System32\cmd.exe".to_string(),
        command_line_template: r"cmd.exe /c C:\Users\Public\run.bat".to_string(),
    }]));
    let findings = findings_of(run_check(CheckId::WmiPersistence, &present).outcome);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].severity, Severity::Critical);
    assert!(findings[0].manual_steps.is_some());

    let denied = FakeProvider::clean().with_wmi_consumers(Err(ProviderError::AccessDenied(
        "root\\subscription".to_string(),
    )));
    assert!(matches!(
        run_check(CheckId::WmiPersistence, &denied).outcome,
        Outcome::NotChecked(_)
    ));
}

#[test]
fn system_shell_task_fires_on_encoded_or_writable_and_clean_on_good() {
    let _why = br_testwhy::why!("documented: system-shell-task flags SYSTEM tasks with encoded PowerShell or writable cmd paths as Warning (agents.md 3.13)");
    let clean = FakeProvider::clean();
    assert_eq!(
        run_check(CheckId::SystemShellTask, &clean).outcome,
        Outcome::Clean
    );

    let bad = FakeProvider::clean().with_tasks(Ok(vec![
        ScheduledTaskEntry {
            path: r"\EvilTask".to_string(),
            principal: r"NT AUTHORITY\SYSTEM".to_string(),
            command: r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string(),
            arguments: "-NoP -enc AAAA".to_string(),
            enabled: true,
        },
        ScheduledTaskEntry {
            path: r"\EvilCmdTask".to_string(),
            principal: "SYSTEM".to_string(),
            command: r"C:\Windows\System32\cmd.exe".to_string(),
            arguments: r"/c C:\Users\Public\payload.bat".to_string(),
            enabled: true,
        },
    ]));
    let findings = findings_of(run_check(CheckId::SystemShellTask, &bad).outcome);
    assert_eq!(findings.len(), 2);
    assert!(findings.iter().all(|f| f.severity == Severity::Warning));
    assert!(
        findings
            .iter()
            .all(|f| f.manual_steps.is_some())
    );
}

#[test]
fn netsh_helper_and_port_monitor_fire_on_unsigned_and_clean_on_ms_signed() {
    let _why = br_testwhy::why!("documented: netsh-helper and port-monitor flag non-Microsoft-signed DLLs as Warning (agents.md 3.13)");
    let clean = FakeProvider::clean();
    assert_eq!(
        run_check(CheckId::NetshHelper, &clean).outcome,
        Outcome::Clean
    );
    assert_eq!(
        run_check(CheckId::PortMonitor, &clean).outcome,
        Outcome::Clean
    );

    let bad = FakeProvider::clean()
        .with_reg_string(r"SOFTWARE\Microsoft\NetSh", "evil", r"C:\Temp\evil_netsh.dll")
        .with_file(r"C:\Temp\evil_netsh.dll", SigState::Unsigned, None)
        .with_reg_string(
            r"SYSTEM\CurrentControlSet\Control\Print\Monitors\EvilMon",
            "Driver",
            "evilmon.dll",
        )
        .with_file(
            r"C:\Windows\System32\evilmon.dll",
            SigState::OtherSigned("Unknown Vendor".to_string()),
            None,
        );

    let f_netsh = findings_of(run_check(CheckId::NetshHelper, &bad).outcome);
    assert_eq!(f_netsh.len(), 1);
    assert_eq!(f_netsh[0].severity, Severity::Warning);

    let f_mon = findings_of(run_check(CheckId::PortMonitor, &bad).outcome);
    assert_eq!(f_mon.len(), 1);
    assert_eq!(f_mon[0].severity, Severity::Warning);
}

#[test]
fn builtin_admin_and_admin_no_password_checks() {
    let _why = br_testwhy::why!("documented: builtin-admin flags enabled RID 500/501 accounts and admin-no-password flags UF_PASSWD_NOTREQD admins as Warning (agents.md 3.13)");
    let clean = FakeProvider::clean();
    assert_eq!(
        run_check(CheckId::BuiltinAdmin, &clean).outcome,
        Outcome::Clean
    );
    assert_eq!(
        run_check(CheckId::AdminNoPassword, &clean).outcome,
        Outcome::Clean
    );

    let weak = FakeProvider::clean().with_accounts(Ok(vec![
        LocalAccount {
            name: "Administrator".to_string(),
            rid: 500,
            enabled: true,
            password_not_required: false,
            is_admin: true,
        },
        LocalAccount {
            name: "Guest".to_string(),
            rid: 501,
            enabled: true,
            password_not_required: true,
            is_admin: false,
        },
        LocalAccount {
            name: "Bob".to_string(),
            rid: 1002,
            enabled: true,
            password_not_required: true,
            is_admin: true,
        },
    ]));

    let f_builtin = findings_of(run_check(CheckId::BuiltinAdmin, &weak).outcome);
    assert_eq!(f_builtin.len(), 2);
    assert!(f_builtin.iter().all(|f| f.severity == Severity::Warning));
    assert!(
        f_builtin
            .iter()
            .all(|f| f.manual_steps.is_some())
    );

    let f_nopw = findings_of(run_check(CheckId::AdminNoPassword, &weak).outcome);
    assert_eq!(f_nopw.len(), 1);
    assert_eq!(f_nopw[0].severity, Severity::Warning);
    assert!(f_nopw[0].detail.contains("Bob"));
}

#[test]
fn uac_wdigest_lsa_protection_checks() {
    let _why = br_testwhy::why!("documented: uac-off and wdigest report Warning while lsa-protection reports Info and treats Win11 RunAsPPL=2 as Clean (agents.md 3.13)");
    let weak = FakeProvider::clean()
        .with_reg_dword(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System",
            "EnableLUA",
            0,
        )
        .with_reg_dword(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System",
            "ConsentPromptBehaviorAdmin",
            0,
        )
        .with_reg_dword(
            r"SYSTEM\CurrentControlSet\Control\SecurityProviders\WDigest",
            "UseLogonCredential",
            1,
        )
        .with_reg_dword(r"SYSTEM\CurrentControlSet\Control\Lsa", "RunAsPPL", 0);

    let f_uac = findings_of(run_check(CheckId::UacOff, &weak).outcome);
    assert_eq!(f_uac.len(), 2);
    assert!(f_uac.iter().all(|f| f.severity == Severity::Warning));

    let f_wd = findings_of(run_check(CheckId::Wdigest, &weak).outcome);
    assert_eq!(f_wd.len(), 1);
    assert_eq!(f_wd[0].severity, Severity::Warning);
    assert!(f_wd[0].manual_steps.is_some());

    let f_ppl = findings_of(run_check(CheckId::LsaProtection, &weak).outcome);
    assert_eq!(f_ppl.len(), 1);
    assert_eq!(f_ppl[0].severity, Severity::Info);
    assert!(f_ppl[0].manual_steps.is_some());

    let ppl2 = FakeProvider::clean().with_reg_dword(
        r"SYSTEM\CurrentControlSet\Control\Lsa",
        "RunAsPPL",
        2,
    );
    assert_eq!(
        run_check(CheckId::LsaProtection, &ppl2).outcome,
        Outcome::Clean
    );
}

#[test]
fn defender_and_firewall_checks() {
    let _why = br_testwhy::why!("documented: defender-off flags inactive RT/tamper only when Defender is active AV and firewall-off flags disabled profiles as Warning (agents.md 3.13)");
    let weak_def = FakeProvider::clean().with_defender(Ok(Some(DefenderStatus {
        is_active_av: true,
        real_time_protection_enabled: Some(false),
        tamper_protection_enabled: Some(false),
    })));
    let f_def = findings_of(run_check(CheckId::DefenderOff, &weak_def).outcome);
    assert_eq!(f_def.len(), 2);
    assert!(f_def.iter().all(|f| f.severity == Severity::Warning));
    assert!(f_def.iter().all(|f| f.manual_steps.is_some()));

    let third_party = FakeProvider::clean().with_defender(Ok(Some(DefenderStatus {
        is_active_av: false,
        real_time_protection_enabled: Some(false),
        tamper_protection_enabled: Some(false),
    })));
    assert_eq!(
        run_check(CheckId::DefenderOff, &third_party).outcome,
        Outcome::Clean
    );

    let weak_fw = FakeProvider::clean().with_firewall(Ok(FirewallProfiles {
        domain: true,
        private: false,
        public: false,
    }));
    let f_fw = findings_of(run_check(CheckId::FirewallOff, &weak_fw).outcome);
    assert_eq!(f_fw.len(), 2);
    assert!(f_fw.iter().all(|f| f.severity == Severity::Warning));
    assert!(
        f_fw.iter()
            .all(|f| f.manual_steps.is_some())
    );
}

#[test]
fn rdp_smb1_and_secure_boot_checks() {
    let _why = br_testwhy::why!("documented: rdp-no-nla and smb1 report Warning while secure-boot-off reports Info on UEFI and NotPresent on BIOS (agents.md 3.13)");
    let rdp_weak = FakeProvider::clean()
        .with_reg_dword(
            r"SYSTEM\CurrentControlSet\Control\Terminal Server",
            "fDenyTSConnections",
            0,
        )
        .with_reg_dword(
            r"SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp",
            "UserAuthentication",
            0,
        );
    let f_rdp = findings_of(run_check(CheckId::RdpNoNla, &rdp_weak).outcome);
    assert_eq!(f_rdp.len(), 1);
    assert_eq!(f_rdp[0].severity, Severity::Warning);
    assert!(f_rdp[0].manual_steps.is_some());

    let rdp_good = rdp_weak.with_reg_dword(
        r"SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp",
        "UserAuthentication",
        1,
    );
    assert_eq!(run_check(CheckId::RdpNoNla, &rdp_good).outcome, Outcome::Clean);

    let smb_weak = FakeProvider::clean().with_reg_dword(
        r"SYSTEM\CurrentControlSet\Services\LanmanServer\Parameters",
        "SMB1",
        1,
    );
    let f_smb = findings_of(run_check(CheckId::Smb1, &smb_weak).outcome);
    assert_eq!(f_smb.len(), 1);
    assert_eq!(f_smb[0].severity, Severity::Warning);
    assert!(f_smb[0].manual_steps.is_some());

    let sb_off = FakeProvider::clean()
        .with_firmware(Ok(FirmwareKind::Uefi))
        .with_reg_dword(
            r"SYSTEM\CurrentControlSet\Control\SecureBoot\State",
            "UEFISecureBootEnabled",
            0,
        );
    let f_sb = findings_of(run_check(CheckId::SecureBootOff, &sb_off).outcome);
    assert_eq!(f_sb.len(), 1);
    assert_eq!(f_sb[0].severity, Severity::Info);
    assert!(f_sb[0].manual_steps.is_some());

    let sb_bios = sb_off.with_firmware(Ok(FirmwareKind::Bios));
    assert_eq!(
        run_check(CheckId::SecureBootOff, &sb_bios).outcome,
        Outcome::NotPresent
    );
}

#[test]
fn os_out_of_support_and_60_day_update_rule() {
    let _why = br_testwhy::why!("documented: os-out-of-support checks the EOS table per servicing channel and flags >60 days without updates as Warning (agents.md 3.13)");
    let eos = FakeProvider::clean()
        .with_today(DateYmd::new(2026, 6, 15))
        .with_os_version(Ok(OsVersionInfo {
            build: 19045,
            ubr: Some(5000),
            edition_id: "Professional".to_string(),
            display_version: "22H2".to_string(),
            product_name: "Windows 10 Pro".to_string(),
            is_server: false,
        }));
    let f_eos = findings_of(run_check(CheckId::OsOutOfSupport, &eos).outcome);
    assert_eq!(f_eos.len(), 1);
    assert_eq!(f_eos[0].severity, Severity::Warning);
    assert!(f_eos[0].detail.contains("19045"));

    let ltsc = FakeProvider::clean()
        .with_today(DateYmd::new(2026, 6, 15))
        .with_os_version(Ok(OsVersionInfo {
            build: 19044,
            ubr: Some(5000),
            edition_id: "EnterpriseS".to_string(),
            display_version: "21H2".to_string(),
            product_name: "Windows 10 Enterprise LTSC 2021".to_string(),
            is_server: false,
        }));
    assert_eq!(
        run_check(CheckId::OsOutOfSupport, &ltsc).outcome,
        Outcome::Clean
    );

    let stale = FakeProvider::clean()
        .with_today(DateYmd::new(2026, 6, 15))
        .with_last_update(Ok(Some(DateYmd::new(2026, 4, 1))));
    let f_stale = findings_of(run_check(CheckId::OsOutOfSupport, &stale).outcome);
    assert_eq!(f_stale.len(), 1);
    assert_eq!(f_stale[0].severity, Severity::Warning);
    assert!(f_stale[0].detail.contains("2026-04-01"));
}

#[test]
fn hosts_redirect_matches_only_watched_domains() {
    let _why = br_testwhy::why!("documented: hosts-redirect flags only uncommented redirects for Microsoft Update, Hugging Face, and GitHub domains as Warning (agents.md 3.13)");
    let benign = FakeProvider::clean().with_hosts(Ok(Some(
        "# 0.0.0.0 github.com\n127.0.0.1 localhost\n10.0.0.5 intranet.example.com\n".to_string(),
    )));
    assert_eq!(
        run_check(CheckId::HostsRedirect, &benign).outcome,
        Outcome::Clean
    );

    let redirected = FakeProvider::clean().with_hosts(Ok(Some(
        "0.0.0.0 update.microsoft.com\n127.0.0.1 huggingface.co\n127.0.0.1 api.github.com\n"
            .to_string(),
    )));
    let findings = findings_of(run_check(CheckId::HostsRedirect, &redirected).outcome);
    assert_eq!(findings.len(), 3);
    assert!(findings.iter().all(|f| f.severity == Severity::Warning));
    assert!(
        findings
            .iter()
            .all(|f| f.manual_steps.is_some())
    );
}

#[test]
fn read_error_gives_not_checked() {
    let _why = br_testwhy::why!("documented: OS Integrity provider read errors must report NotChecked rather than Clean or failure (agents.md 3.13)");
    let reg_err = FakeProvider::clean().with_reg_error(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System",
        ProviderError::AccessDenied("denied".to_string()),
    );
    assert!(matches!(
        run_check(CheckId::UacOff, &reg_err).outcome,
        Outcome::NotChecked(_)
    ));

    let fw_err = FakeProvider::clean().with_firewall(Err(ProviderError::Unavailable(
        "COM unavailable".to_string(),
    )));
    assert!(matches!(
        run_check(CheckId::FirewallOff, &fw_err).outcome,
        Outcome::NotChecked(_)
    ));
}

#[test]
fn budget_exhaustion_marks_remaining_not_checked() {
    let _why = br_testwhy::why!("documented: run_all stops once its time budget is spent and marks remaining checks NotChecked(\"time limit reached\") (agents.md 3.13)");
    let provider = FakeProvider::clean();
    let zero_report = run_all(&provider, Duration::ZERO);
    assert_eq!(zero_report.results.len(), CHECKS.len());
    assert!(zero_report
        .results
        .iter()
        .all(|r| r.outcome == Outcome::NotChecked("time limit reached".to_string())));

    let slow = FakeProvider::clean().with_per_read_delay(Duration::from_millis(5));
    let partial = run_all(&slow, Duration::from_millis(30));
    assert_eq!(partial.results.len(), CHECKS.len());
    assert!(matches!(partial.results[0].outcome, Outcome::Clean));
    assert!(
        partial
            .results
            .iter()
            .any(|r| r.outcome == Outcome::NotChecked("time limit reached".to_string()))
    );
}

#[test]
fn value_fingerprint_is_stable_and_changes_on_value_change() {
    let _why = br_testwhy::why!("documented: finding value_fingerprint is a stable 64-hex SHA-256 that changes when the underlying value changes so ignores resurface (agents.md 3.13)");
    let p1 = FakeProvider::clean().with_reg_string(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\sethc.exe",
        "Debugger",
        r"C:\Windows\System32\cmd.exe",
    );
    let p2 = FakeProvider::clean().with_reg_string(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\sethc.exe",
        "Debugger",
        r"C:\Windows\System32\cmd.exe",
    );
    let p3 = FakeProvider::clean().with_reg_string(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\sethc.exe",
        "Debugger",
        r"C:\Windows\System32\powershell.exe",
    );

    let fp1 = findings_of(run_check(CheckId::IfeoDebugger, &p1).outcome)[0]
        .value_fingerprint
        .clone();
    let fp2 = findings_of(run_check(CheckId::IfeoDebugger, &p2).outcome)[0]
        .value_fingerprint
        .clone();
    let fp3 = findings_of(run_check(CheckId::IfeoDebugger, &p3).outcome)[0]
        .value_fingerprint
        .clone();

    assert_eq!(fp1.len(), 64);
    assert_eq!(fp1, fp2);
    assert_ne!(fp1, fp3);
}

#[test]
fn report_serializes_to_camel_case_json() {
    let _why = br_testwhy::why!("documented: OS Integrity report wire/CLI JSON uses camelCase field names and hyphenated check IDs (agents.md 3.13)");
    let provider = FakeProvider::clean().with_reg_dword(
        r"SYSTEM\CurrentControlSet\Control\SecurityProviders\WDigest",
        "UseLogonCredential",
        1,
    );
    let report = run_all(&provider, Duration::from_secs(10));
    let json = serde_json::to_string(&report).expect("serialize report");
    assert!(json.contains("\"elapsedMs\""));
    assert!(json.contains("\"valueFingerprint\""));
    assert!(json.contains("\"manualSteps\""));
    assert!(json.contains("\"accessibility-binary\""));
    assert!(json.contains("\"wdigest\""));

    let roundtrip: Report = serde_json::from_str(&json).expect("deserialize report");
    assert_eq!(roundtrip.results.len(), CHECKS.len());
}

#[test]
fn accessibility_names_from_real_windows_pass_and_copied_programs_do_not() {
    let _why = br_testwhy::why!("1d10e14: real Windows accessibility binaries use .mui and internal names like utilman2.exe/ScreenMagnifier.exe/SR.exe while copied shells must fail");
    use br_osintegrity::checks::accessibility_name_ok;
    for (exe, orig) in [
        ("sethc.exe", "sethc.exe.mui"),
        ("utilman.exe", "utilman2.exe.mui"),
        ("osk.exe", "osk.exe.mui"),
        ("magnify.exe", "ScreenMagnifier.exe.mui"),
        ("narrator.exe", "SR.exe.mui"),
        ("displayswitch.exe", "DisplaySwitch.exe.mui"),
        ("atbroker.exe", "AtBroker.exe"),
    ] {
        assert!(accessibility_name_ok(exe, orig), "{exe} {orig}");
    }
    for (exe, orig) in [
        ("sethc.exe", "Cmd.Exe.MUI"),
        ("utilman.exe", "cmd.exe"),
        ("osk.exe", "explorer.exe.mui"),
        ("narrator.exe", "powershell.exe"),
        ("sethc.exe", "sr.exe"),
    ] {
        assert!(!accessibility_name_ok(exe, orig), "{exe} {orig}");
    }
}

#[test]
fn read_error_next_to_a_critical_finding_is_shown_and_keeps_ignores() {
    let _why = br_testwhy::why!("L19 (40399b4): a read error alongside Warning/Critical findings must emit an Info finding and preserve that check's ignore entries");
    let provider = FakeProvider::clean()
        .with_file(
            r"C:\Windows\System32\sethc.exe",
            SigState::MicrosoftSigned,
            Some("Cmd.Exe"),
        )
        .with_file_error(
            r"C:\Windows\System32\utilman.exe",
            ProviderError::AccessDenied("denied".to_string()),
        );
    let res = run_check(CheckId::AccessibilityBinary, &provider);
    let findings = findings_of(res.outcome.clone());
    assert!(findings.iter().any(|f| f.severity == Severity::Critical));
    assert!(findings.iter().any(|f| f.severity == Severity::Info
        && f.value_fingerprint == br_osintegrity::checks::READ_ERROR_FINGERPRINT));

    let mut list = br_osintegrity::IgnoreList::default();
    assert!(list.add(CheckId::AccessibilityBinary.as_str(), &"ab".repeat(32)));
    list.prune_to(&br_osintegrity::model::Report {
        results: vec![res],
        started: String::new(),
        elapsed_ms: 0,
    });
    assert_eq!(1, list.entries().count());
}

#[test]
fn lsa_packages_shows_a_read_error_next_to_a_finding_l14() {
    let _why = br_testwhy::why!("L14: the LSA package check dropped a read error when it also had a finding; it ends in finish() like the other DLL checks, which adds the Info line");
    let provider = FakeProvider::clean()
        .with_reg_multi_string(
            r"SYSTEM\CurrentControlSet\Control\Lsa",
            "Security Packages",
            &["evilssp", "lockedssp"],
        )
        .with_file(r"C:\Windows\System32\evilssp.dll", SigState::Unsigned, None)
        .with_file_error(
            r"C:\Windows\System32\lockedssp.dll",
            ProviderError::AccessDenied("denied".to_string()),
        );
    let findings = findings_of(run_check(CheckId::LsaPackages, &provider).outcome);
    assert_eq!(2, findings.len());
    assert_eq!(Severity::Critical, findings[0].severity);
    assert_eq!(br_osintegrity::checks::READ_ERROR_FINGERPRINT, findings[1].value_fingerprint);
}

#[test]
fn check_titles_state_no_fault() {
    let _why = br_testwhy::why!("0.8.0 texts: titles such as \"SMBv1 protocol enabled\" also name checks in the Not checked list, where they read as if the fault was found; a check has a neutral name, only a finding states the fault");
    for spec in CHECKS {
        let title = spec.title.to_lowercase();
        for word in ["enabled", "disabled", "silent", "without", "not required", "running", "persistence", "redirects"] {
            assert!(!title.contains(word), "{}", spec.title);
        }
    }
}
