// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Read-only OS Integrity checks and table-driven runner.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::model::{
    CheckId, CheckResult, Finding, FixId, FixTarget, Outcome, Report, Severity, fingerprint_value,
    format_utc_timestamp,
};
use crate::provider::{FirmwareKind, SigState, SystemProvider};
use crate::supported_builds::{
    MAX_DAYS_WITHOUT_UPDATE, SupportStatus, check_build_support, overdue_update_days,
};

/// Metadata and runner function for one OS Integrity check.
pub struct CheckSpec {
    pub id: CheckId,
    pub severity: Severity,
    pub title: &'static str,
    pub reads: &'static str,
    pub finding_rule: &'static str,
    pub run: fn(&dyn SystemProvider) -> Outcome,
}

/// Ordered table of all OS Integrity checks (matches `docs/v0.4.2-plan.md` section 1).
pub const CHECKS: &[CheckSpec] = &[
    CheckSpec {
        id: CheckId::AccessibilityBinary,
        severity: Severity::Critical,
        title: "Accessibility binary integrity",
        reads: r"System32\sethc.exe, utilman.exe, osk.exe, magnify.exe, narrator.exe, displayswitch.exe, atbroker.exe",
        finding_rule: "Not Microsoft-signed, or OriginalFilename is another program (missing file is Info)",
        run: check_accessibility_binary,
    },
    CheckSpec {
        id: CheckId::IfeoDebugger,
        severity: Severity::Critical,
        title: "Image File Execution Options debugger",
        reads: r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\<exe>\Debugger and SilentProcessExit\<exe>\MonitorProcess",
        finding_rule: "A Debugger or MonitorProcess value is set on a watched executable",
        run: check_ifeo_debugger,
    },
    CheckSpec {
        id: CheckId::Winlogon,
        severity: Severity::Critical,
        title: "Winlogon shell and logon hooks",
        reads: r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon (Shell, Userinit, TaskMan, Notify)",
        finding_rule: "Shell is not explorer.exe, Userinit is not System32\\userinit.exe, TaskMan is set, or Notify loads an unsigned DLL",
        run: check_winlogon,
    },
    CheckSpec {
        id: CheckId::AppInitDlls,
        severity: Severity::Critical,
        title: "AppInit_DLLs and AppCertDlls",
        reads: r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows (AppInit_DLLs, LoadAppInit_DLLs) and Control\Session Manager\AppCertDlls",
        finding_rule: "AppInit_DLLs non-empty and enabled, or AppCertDlls non-empty",
        run: check_appinit_dlls,
    },
    CheckSpec {
        id: CheckId::LsaPackages,
        severity: Severity::Critical,
        title: "LSA authentication and security packages",
        reads: r"HKLM\SYSTEM\CurrentControlSet\Control\Lsa (Security Packages, Authentication Packages, Notification Packages)",
        finding_rule: "A listed package DLL is not Microsoft-signed",
        run: check_lsa_packages,
    },
    CheckSpec {
        id: CheckId::SystemShellService,
        severity: Severity::Critical,
        title: "LocalSystem shell or user-writable service",
        reads: r"HKLM\SYSTEM\CurrentControlSet\Services\*\ImagePath with LocalSystem",
        finding_rule: "Runs cmd.exe, powershell -enc, or rundll32/binary from a user-writable folder",
        run: check_system_shell_service,
    },
    CheckSpec {
        id: CheckId::SystemShellTask,
        severity: Severity::Warning,
        title: "SYSTEM scheduled task running shell command",
        reads: "Task Scheduler (COM) readable tasks running as SYSTEM",
        finding_rule: "Exec action runs cmd/powershell with an encoded command or user-writable path",
        run: check_system_shell_task,
    },
    CheckSpec {
        id: CheckId::WmiPersistence,
        severity: Severity::Critical,
        title: "WMI CommandLineEventConsumer persistence",
        reads: r"WMI root\subscription CommandLineEventConsumer",
        finding_rule: "Any CommandLineEventConsumer present (NotChecked if access denied)",
        run: check_wmi_persistence,
    },
    CheckSpec {
        id: CheckId::NetshHelper,
        severity: Severity::Warning,
        title: "NetSh helper DLLs",
        reads: r"HKLM\SOFTWARE\Microsoft\NetSh",
        finding_rule: "Registered helper DLL is not Microsoft-signed",
        run: check_netsh_helper,
    },
    CheckSpec {
        id: CheckId::PortMonitor,
        severity: Severity::Warning,
        title: "Print port monitor DLLs",
        reads: r"HKLM\SYSTEM\CurrentControlSet\Control\Print\Monitors\*\Driver",
        finding_rule: "Port monitor DLL is not Microsoft-signed",
        run: check_port_monitor,
    },
    CheckSpec {
        id: CheckId::BuiltinAdmin,
        severity: Severity::Warning,
        title: "Built-in Administrator or Guest enabled",
        reads: "Local accounts RID 500 and RID 501 (NetUserEnum)",
        finding_rule: "Built-in Administrator (RID 500) or Guest (RID 501) is enabled",
        run: check_builtin_admin,
    },
    CheckSpec {
        id: CheckId::AdminNoPassword,
        severity: Severity::Warning,
        title: "Local admin with password not required",
        reads: "Enabled local administrator accounts",
        finding_rule: "UF_PASSWD_NOTREQD flag set on an enabled local admin account",
        run: check_admin_no_password,
    },
    CheckSpec {
        id: CheckId::UacOff,
        severity: Severity::Warning,
        title: "User Account Control disabled or silent",
        reads: r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System (EnableLUA, ConsentPromptBehaviorAdmin)",
        finding_rule: "EnableLUA is 0 or ConsentPromptBehaviorAdmin is 0",
        run: check_uac_off,
    },
    CheckSpec {
        id: CheckId::Wdigest,
        severity: Severity::Warning,
        title: "WDigest plaintext credential caching",
        reads: r"HKLM\SYSTEM\CurrentControlSet\Control\SecurityProviders\WDigest\UseLogonCredential",
        finding_rule: "UseLogonCredential is 1",
        run: check_wdigest,
    },
    CheckSpec {
        id: CheckId::LsaProtection,
        severity: Severity::Info,
        title: "LSA Protection (RunAsPPL)",
        reads: r"HKLM\SYSTEM\CurrentControlSet\Control\Lsa\RunAsPPL",
        finding_rule: "RunAsPPL is 0 or absent",
        run: check_lsa_protection,
    },
    CheckSpec {
        id: CheckId::DefenderOff,
        severity: Severity::Warning,
        title: "Microsoft Defender real-time or tamper protection",
        reads: r"WMI MSFT_MpComputerStatus (when Defender is the active AV)",
        finding_rule: "Real-time protection or tamper protection is off while Defender is active",
        run: check_defender_off,
    },
    CheckSpec {
        id: CheckId::FirewallOff,
        severity: Severity::Warning,
        title: "Windows Firewall profiles",
        reads: "Windows Firewall Domain, Private, and Public profiles (INetFwPolicy2)",
        finding_rule: "Any firewall profile is disabled",
        run: check_firewall_off,
    },
    CheckSpec {
        id: CheckId::RdpNoNla,
        severity: Severity::Warning,
        title: "Remote Desktop without Network Level Authentication",
        reads: r"Terminal Server\fDenyTSConnections and WinStations\RDP-Tcp\UserAuthentication",
        finding_rule: "RDP is enabled (fDenyTSConnections=0) while NLA is off (UserAuthentication!=1)",
        run: check_rdp_no_nla,
    },
    CheckSpec {
        id: CheckId::Smb1,
        severity: Severity::Warning,
        title: "SMBv1 protocol enabled",
        reads: r"Services\LanmanServer\Parameters\SMB1 and Services\mrxsmb10\Start",
        finding_rule: "SMB1 server or client driver is enabled",
        run: check_smb1,
    },
    CheckSpec {
        id: CheckId::SecureBootOff,
        severity: Severity::Info,
        title: "UEFI Secure Boot disabled",
        reads: r"Firmware type and HKLM\SYSTEM\CurrentControlSet\Control\SecureBoot\State\UEFISecureBootEnabled",
        finding_rule: "UEFISecureBootEnabled is 0 on a UEFI PC",
        run: check_secure_boot_off,
    },
    CheckSpec {
        id: CheckId::OsOutOfSupport,
        severity: Severity::Warning,
        title: "Windows build support and update freshness",
        reads: "Windows build/edition against bundled support table and WUA COM install history",
        finding_rule: "Build is past end-of-support or no Windows update installed in 60 days",
        run: check_os_out_of_support,
    },
    CheckSpec {
        id: CheckId::HostsRedirect,
        severity: Severity::Warning,
        title: "Hosts file redirects for update, Hugging Face, or GitHub",
        reads: r"%SystemRoot%\System32\drivers\etc\hosts",
        finding_rule: "Active hosts entry redirects a Microsoft Update, Hugging Face, or GitHub domain",
        run: check_hosts_redirect,
    },
];

/// Accessibility executables checked for replacement or IFEO hijacking.
const ACCESSIBILITY_EXES: &[&str] = &[
    "sethc.exe",
    "utilman.exe",
    "osk.exe",
    "magnify.exe",
    "narrator.exe",
    "displayswitch.exe",
    "atbroker.exe",
];

/// Additional executables monitored under IFEO / SilentProcessExit.
const EXTRA_IFEO_EXES: &[&str] = &[
    "taskmgr.exe",
    "explorer.exe",
    "msmpeng.exe",
    // BetterRecall's own executables (InstallLayout + Setup).
    "BetterRecall.Agent.exe",
    "betterrecall.exe",
    "betterrecall-mcp.exe",
    "BetterRecall.Worker.exe",
    "BetterRecall.UI.exe",
    "BetterRecall-Setup.exe",
];

/// Domains watched by `hosts-redirect` (exact match or subdomain).
const WATCHED_HOST_DOMAINS: &[&str] = &[
    "update.microsoft.com",
    "windowsupdate.com",
    "windowsupdate.microsoft.com",
    "download.microsoft.com",
    "delivery.mp.microsoft.com",
    "wustat.windows.com",
    "ntservicepack.microsoft.com",
    "huggingface.co",
    "hf.co",
    "github.com",
    "githubusercontent.com",
    "githubassets.com",
];

/// Runs a single check by identifier.
pub fn run_check(id: CheckId, provider: &dyn SystemProvider) -> CheckResult {
    let outcome = CHECKS
        .iter()
        .find(|spec| spec.id == id)
        .map(|spec| (spec.run)(provider))
        .unwrap_or_else(|| Outcome::NotChecked("unknown check".to_string()));
    CheckResult { check: id, outcome }
}

/// Runs all checks in table order, stopping before starting new checks once `budget` is exhausted.
///
/// Any check not started due to budget exhaustion is recorded as `Outcome::NotChecked("time budget")`.
pub fn run_all(provider: &dyn SystemProvider, budget: Duration) -> Report {
    let started = format_utc_timestamp(SystemTime::now());
    let start = Instant::now();
    let mut results = Vec::with_capacity(CHECKS.len());

    for spec in CHECKS {
        let outcome = if start.elapsed() >= budget {
            Outcome::NotChecked("time budget".to_string())
        } else {
            (spec.run)(provider)
        };
        results.push(CheckResult {
            check: spec.id,
            outcome,
        });
    }

    Report {
        results,
        started,
        elapsed_ms: start.elapsed().as_millis() as u64,
    }
}

// ---- Individual checks ----

/// Checks the seven Windows accessibility binaries for non-Microsoft signatures or binary swaps.
pub fn check_accessibility_binary(provider: &dyn SystemProvider) -> Outcome {
    let sys32 = match provider.system32_dir() {
        Ok(p) => p,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    let mut findings = Vec::new();
    let mut read_error: Option<String> = None;

    for &exe in ACCESSIBILITY_EXES {
        let full = sys32.join(exe);
        let full_str = full.to_string_lossy().into_owned();
        match provider.is_microsoft_signed(&full) {
            Ok(SigState::Missing) => {
                findings.push(Finding {
                    check: CheckId::AccessibilityBinary,
                    severity: Severity::Info,
                    title: format!("Accessibility tool missing: {exe}"),
                    detail: format!("{full_str} is not present (common on Lite or debloated Windows builds)"),
                    value_fingerprint: fingerprint_value(&["accessibility-missing", &full_str]),
                    fix: None,
                    target: None,
                    manual_steps: Some(
                        "Missing accessibility tools are normal on Lite/debloated Windows builds. If unexpected, run `sfc /scannow` from an elevated prompt.",
                    ),
                });
            }
            Ok(SigState::Unsigned) => {
                findings.push(Finding {
                    check: CheckId::AccessibilityBinary,
                    severity: Severity::Critical,
                    title: format!("Unsigned accessibility binary: {exe}"),
                    detail: format!("{full_str} has no valid Microsoft signature"),
                    value_fingerprint: fingerprint_value(&[
                        "accessibility-unsigned",
                        &full_str,
                        "unsigned",
                    ]),
                    fix: Some(FixId::RepairAccessibilityBinary),
                    target: Some(FixTarget::File { path: full_str.clone() }),
                    manual_steps: Some(
                        "Run `sfc /scanfile=<path>` from an elevated Command Prompt to restore the Windows binary.",
                    ),
                });
            }
            Ok(SigState::OtherSigned(signer)) => {
                findings.push(Finding {
                    check: CheckId::AccessibilityBinary,
                    severity: Severity::Critical,
                    title: format!("Non-Microsoft accessibility binary: {exe}"),
                    detail: format!("{full_str} is signed by '{signer}' instead of Microsoft"),
                    value_fingerprint: fingerprint_value(&[
                        "accessibility-other-signer",
                        &full_str,
                        &signer,
                    ]),
                    fix: Some(FixId::RepairAccessibilityBinary),
                    target: Some(FixTarget::File { path: full_str.clone() }),
                    manual_steps: Some(
                        "Run `sfc /scanfile=<path>` from an elevated Command Prompt to restore the Windows binary.",
                    ),
                });
            }
            Ok(SigState::MicrosoftSigned) => match provider.original_filename(&full) {
                Ok(Some(orig)) if !accessibility_name_ok(exe, &orig) => {
                    let orig_trim = orig.trim();
                    findings.push(Finding {
                        check: CheckId::AccessibilityBinary,
                        severity: Severity::Critical,
                        title: format!("Replaced accessibility binary: {exe}"),
                        detail: format!(
                            "{full_str} has OriginalFilename '{orig_trim}' (expected '{exe}')"
                        ),
                        value_fingerprint: fingerprint_value(&[
                            "accessibility-mismatch",
                            &full_str,
                            orig_trim,
                        ]),
                        fix: Some(FixId::RepairAccessibilityBinary),
                        target: Some(FixTarget::File { path: full_str.clone() }),
                        manual_steps: Some(
                            "Run `sfc /scanfile=<path>` from an elevated Command Prompt to restore the original Windows binary.",
                        ),
                    });
                }
                Ok(_) => {}
                Err(e) => {
                    read_error.get_or_insert_with(|| e.to_string());
                }
            },
            Err(e) => {
                read_error.get_or_insert_with(|| e.to_string());
            }
        }
    }

    if !findings.is_empty() {
        Outcome::Findings(findings)
    } else if let Some(err) = read_error {
        Outcome::NotChecked(err)
    } else {
        Outcome::Clean
    }
}

/// `OriginalFilename` of a genuine accessibility tool. Windows reports it from the `.mui` resource
/// (`sethc.exe.mui`) and some tools keep an internal name (`utilman2.exe`, `ScreenMagnifier.exe`,
/// `SR.exe`). A copied program (`Cmd.Exe.MUI` over `sethc.exe`) matches none of these.
pub fn accessibility_name_ok(exe: &str, original: &str) -> bool {
    let o = original.trim().to_ascii_lowercase();
    let o = o.strip_suffix(".mui").unwrap_or(&o);
    let exe = exe.to_ascii_lowercase();
    if o == exe {
        return true;
    }
    let aliases: &[&str] = match exe.as_str() {
        "utilman.exe" => &["utilman2.exe"],
        "magnify.exe" => &["screenmagnifier.exe"],
        "narrator.exe" => &["sr.exe"],
        _ => &[],
    };
    aliases.contains(&o)
}

/// Checks IFEO `Debugger` and `SilentProcessExit\MonitorProcess` on watched executables.
pub fn check_ifeo_debugger(provider: &dyn SystemProvider) -> Outcome {
    const IFEO_BASE: &str =
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";
    const SPE_BASE: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\SilentProcessExit";

    let mut findings = Vec::new();
    let mut read_error: Option<String> = None;

    for &exe in ACCESSIBILITY_EXES.iter().chain(EXTRA_IFEO_EXES.iter()) {
        let ifeo_key = format!(r"{IFEO_BASE}\{exe}");
        match provider.reg_read_string(&ifeo_key, "Debugger") {
            Ok(Some(val)) if !val.trim().is_empty() => {
                let v = val.trim();
                findings.push(Finding {
                    check: CheckId::IfeoDebugger,
                    severity: Severity::Critical,
                    title: format!("IFEO Debugger set on {exe}"),
                    detail: format!(r"HKLM\{ifeo_key}\Debugger = {v}"),
                    value_fingerprint: fingerprint_value(&["ifeo-debugger", exe, v]),
                    fix: Some(FixId::RemoveIfeoValue),
                    target: Some(FixTarget::RegValue { key: ifeo_key.clone(), name: "Debugger".to_string() }),
                    manual_steps: Some("Delete the Debugger value under the Image File Execution Options key for this executable."),
                });
            }
            Ok(_) => {}
            Err(e) => {
                read_error.get_or_insert_with(|| e.to_string());
            }
        }

        let spe_key = format!(r"{SPE_BASE}\{exe}");
        match provider.reg_read_string(&spe_key, "MonitorProcess") {
            Ok(Some(val)) if !val.trim().is_empty() => {
                let v = val.trim();
                findings.push(Finding {
                    check: CheckId::IfeoDebugger,
                    severity: Severity::Critical,
                    title: format!("SilentProcessExit MonitorProcess set on {exe}"),
                    detail: format!(r"HKLM\{spe_key}\MonitorProcess = {v}"),
                    value_fingerprint: fingerprint_value(&["silent-process-exit", exe, v]),
                    fix: Some(FixId::RemoveIfeoValue),
                    target: Some(FixTarget::RegValue { key: spe_key.clone(), name: "MonitorProcess".to_string() }),
                    manual_steps: Some("Delete the MonitorProcess value under the SilentProcessExit key for this executable."),
                });
            }
            Ok(_) => {}
            Err(e) => {
                read_error.get_or_insert_with(|| e.to_string());
            }
        }
    }

    if !findings.is_empty() {
        Outcome::Findings(findings)
    } else if let Some(err) = read_error {
        Outcome::NotChecked(err)
    } else {
        Outcome::Clean
    }
}

/// Checks Winlogon `Shell`, `Userinit`, `TaskMan`, and `Winlogon\Notify`.
pub fn check_winlogon(provider: &dyn SystemProvider) -> Outcome {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon";
    const NOTIFY_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\Notify";

    let sys32 = match provider.system32_dir() {
        Ok(p) => p,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let windir = sys32.parent().unwrap_or(&sys32);

    let shell = match provider.reg_read_string(KEY, "Shell") {
        Ok(v) => v,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let userinit = match provider.reg_read_string(KEY, "Userinit") {
        Ok(v) => v,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let taskman = match provider.reg_read_string(KEY, "TaskMan") {
        Ok(v) => v,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let notify_subkeys = match provider.reg_enum_subkeys(NOTIFY_KEY) {
        Ok(v) => v,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    if shell.is_none() && userinit.is_none() && taskman.is_none() && notify_subkeys.is_none() {
        return Outcome::NotPresent;
    }

    let mut findings = Vec::new();
    let mut read_error: Option<String> = None;

    if let Some(shell_val) = shell {
        let trimmed = shell_val.trim();
        let expected_full = windir.join("explorer.exe").to_string_lossy().into_owned();
        let expanded = expand_system_root(trimmed, windir);
        let ok = trimmed.eq_ignore_ascii_case("explorer.exe")
            || expanded.eq_ignore_ascii_case(&expected_full);
        if !ok {
            findings.push(Finding {
                check: CheckId::Winlogon,
                severity: Severity::Critical,
                title: "Winlogon Shell modified".to_string(),
                detail: format!(r"HKLM\{KEY}\Shell = {trimmed} (expected explorer.exe)"),
                value_fingerprint: fingerprint_value(&["winlogon-shell", trimmed]),
                fix: Some(FixId::RestoreWinlogon),
                target: Some(FixTarget::RegValue { key: KEY.to_string(), name: "Shell".to_string() }),
                manual_steps: Some(r"Set HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell back to explorer.exe."),
            });
        }
    }

    if let Some(ui_val) = userinit {
        let trimmed = ui_val.trim();
        let entries: Vec<&str> = trimmed
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let expected_full = sys32.join("userinit.exe").to_string_lossy().into_owned();
        let ok = entries.len() == 1 && {
            let expanded = expand_system_root(entries[0], windir);
            entries[0].eq_ignore_ascii_case("userinit.exe")
                || expanded.eq_ignore_ascii_case(&expected_full)
        };
        if !ok {
            findings.push(Finding {
                check: CheckId::Winlogon,
                severity: Severity::Critical,
                title: "Winlogon Userinit modified".to_string(),
                detail: format!(r"HKLM\{KEY}\Userinit = {trimmed}"),
                value_fingerprint: fingerprint_value(&["winlogon-userinit", trimmed]),
                fix: Some(FixId::RestoreWinlogon),
                target: Some(FixTarget::RegValue { key: KEY.to_string(), name: "Userinit".to_string() }),
                manual_steps: Some(r"Restore HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\Userinit to C:\Windows\system32\userinit.exe,."),
            });
        }
    }

    if let Some(tm_val) = taskman
        && !tm_val.trim().is_empty()
    {
        let trimmed = tm_val.trim();
        findings.push(Finding {
            check: CheckId::Winlogon,
            severity: Severity::Critical,
            title: "Winlogon TaskMan hook present".to_string(),
            detail: format!(r"HKLM\{KEY}\TaskMan = {trimmed}"),
            value_fingerprint: fingerprint_value(&["winlogon-taskman", trimmed]),
            fix: Some(FixId::RestoreWinlogon),
            target: Some(FixTarget::RegValue { key: KEY.to_string(), name: "TaskMan".to_string() }),
            manual_steps: Some(r"Remove HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\TaskMan."),
        });
    }

    if let Some(subkeys) = notify_subkeys {
        for sub in subkeys {
            let sub_path = format!(r"{NOTIFY_KEY}\{sub}");
            match provider.reg_read_string(&sub_path, "DllName") {
                Ok(Some(dll)) if !dll.trim().is_empty() => {
                    let dll_path = resolve_system_dll(dll.trim(), &sys32, windir);
                    match provider.is_microsoft_signed(&dll_path) {
                        Ok(SigState::Unsigned) => {
                            findings.push(Finding {
                                check: CheckId::Winlogon,
                                severity: Severity::Critical,
                                title: format!("Unsigned Winlogon Notify DLL: {sub}"),
                                detail: format!(
                                    r"HKLM\{sub_path}\DllName = {} (unsigned)",
                                    dll.trim()
                                ),
                                value_fingerprint: fingerprint_value(&[
                                    "winlogon-notify",
                                    &sub,
                                    dll.trim(),
                                    "unsigned",
                                ]),
                                fix: Some(FixId::RestoreWinlogon),
                                target: Some(FixTarget::RegValue { key: sub_path.clone(), name: "DllName".to_string() }),
                                manual_steps: Some("Inspect and remove the untrusted Winlogon\\Notify subkey."),
                            });
                        }
                        Ok(SigState::OtherSigned(signer)) => {
                            findings.push(Finding {
                                check: CheckId::Winlogon,
                                severity: Severity::Critical,
                                title: format!("Non-Microsoft Winlogon Notify DLL: {sub}"),
                                detail: format!(
                                    r"HKLM\{sub_path}\DllName = {} (signed by '{signer}')",
                                    dll.trim()
                                ),
                                value_fingerprint: fingerprint_value(&[
                                    "winlogon-notify",
                                    &sub,
                                    dll.trim(),
                                    &signer,
                                ]),
                                fix: Some(FixId::RestoreWinlogon),
                                target: Some(FixTarget::RegValue { key: sub_path.clone(), name: "DllName".to_string() }),
                                manual_steps: Some("Inspect and remove the untrusted Winlogon\\Notify subkey."),
                            });
                        }
                        Ok(SigState::MicrosoftSigned | SigState::Missing) => {}
                        Err(e) => {
                            read_error.get_or_insert_with(|| e.to_string());
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    read_error.get_or_insert_with(|| e.to_string());
                }
            }
        }
    }

    if !findings.is_empty() {
        Outcome::Findings(findings)
    } else if let Some(err) = read_error {
        Outcome::NotChecked(err)
    } else {
        Outcome::Clean
    }
}

/// Checks `AppInit_DLLs` (+ `LoadAppInit_DLLs`) and `Session Manager\AppCertDlls`.
pub fn check_appinit_dlls(provider: &dyn SystemProvider) -> Outcome {
    const WINDOWS_KEYS: &[&str] = &[
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows",
        r"SOFTWARE\WOW6432Node\Microsoft\Windows NT\CurrentVersion\Windows",
    ];
    const APPCERT_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\AppCertDlls";

    let mut findings = Vec::new();
    let mut saw_any_key = false;
    let mut read_error: Option<String> = None;

    for &key in WINDOWS_KEYS {
        let dlls = match provider.reg_read_string(key, "AppInit_DLLs") {
            Ok(v) => v,
            Err(e) => {
                read_error.get_or_insert_with(|| e.to_string());
                continue;
            }
        };
        let load = match provider.reg_read_dword(key, "LoadAppInit_DLLs") {
            Ok(v) => v,
            Err(e) => {
                read_error.get_or_insert_with(|| e.to_string());
                continue;
            }
        };
        if dlls.is_some() || load.is_some() {
            saw_any_key = true;
        }
        if let Some(val) = dlls {
            let trimmed = val.trim();
            if !trimmed.is_empty() && load == Some(1) {
                findings.push(Finding {
                    check: CheckId::AppInitDlls,
                    severity: Severity::Critical,
                    title: "AppInit_DLLs injection enabled".to_string(),
                    detail: format!(r"HKLM\{key}\AppInit_DLLs = {trimmed} (LoadAppInit_DLLs = 1)"),
                    value_fingerprint: fingerprint_value(&["appinit-dlls", key, trimmed, "1"]),
                    fix: Some(FixId::DisableAppInitDlls),
                    target: Some(FixTarget::RegValue { key: key.to_string(), name: "AppInit_DLLs".to_string() }),
                    manual_steps: Some("Clear AppInit_DLLs and set LoadAppInit_DLLs to 0."),
                });
            }
        }
    }

    match provider.reg_enum_values(APPCERT_KEY) {
        Ok(Some(values)) => {
            saw_any_key = true;
            for (name, val) in values {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    findings.push(Finding {
                        check: CheckId::AppInitDlls,
                        severity: Severity::Critical,
                        title: format!("AppCertDlls entry present: {name}"),
                        detail: format!(r"HKLM\{APPCERT_KEY}\{name} = {trimmed}"),
                        value_fingerprint: fingerprint_value(&["appcert-dlls", &name, trimmed]),
                        fix: Some(FixId::DisableAppInitDlls),
                        target: Some(FixTarget::RegValue { key: APPCERT_KEY.to_string(), name: name.clone() }),
                        manual_steps: Some(r"Remove unexpected values under HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\AppCertDlls."),
                    });
                }
            }
        }
        Ok(None) => {}
        Err(e) => {
            read_error.get_or_insert_with(|| e.to_string());
        }
    }

    if !findings.is_empty() {
        Outcome::Findings(findings)
    } else if let Some(err) = read_error {
        Outcome::NotChecked(err)
    } else if !saw_any_key {
        Outcome::NotPresent
    } else {
        Outcome::Clean
    }
}

/// Checks `Control\Lsa` Security, Authentication, and Notification packages for non-Microsoft DLLs.
pub fn check_lsa_packages(provider: &dyn SystemProvider) -> Outcome {
    const KEY: &str = r"SYSTEM\CurrentControlSet\Control\Lsa";
    const VALUES: &[&str] = &[
        "Security Packages",
        "Authentication Packages",
        "Notification Packages",
    ];

    let sys32 = match provider.system32_dir() {
        Ok(p) => p,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let windir = sys32.parent().unwrap_or(&sys32);

    let mut findings = Vec::new();
    let mut saw_any = false;
    let mut read_error: Option<String> = None;

    for &val_name in VALUES {
        let entries = match provider.reg_read_multi_string(KEY, val_name) {
            Ok(Some(v)) => {
                saw_any = true;
                v
            }
            Ok(None) => continue,
            Err(e) => {
                read_error.get_or_insert_with(|| e.to_string());
                continue;
            }
        };

        for raw in entries {
            let entry = raw.trim().trim_matches('"').trim();
            if entry.is_empty() {
                continue;
            }
            let dll_path = resolve_system_dll(entry, &sys32, windir);
            match provider.is_microsoft_signed(&dll_path) {
                Ok(SigState::MicrosoftSigned | SigState::Missing) => {}
                Ok(SigState::Unsigned) => {
                    findings.push(Finding {
                        check: CheckId::LsaPackages,
                        severity: Severity::Critical,
                        title: format!("Unsigned LSA package: {entry}"),
                        detail: format!(
                            r"HKLM\{KEY}\{val_name} lists '{entry}' ({}, unsigned)",
                            dll_path.display()
                        ),
                        value_fingerprint: fingerprint_value(&[
                            "lsa-package",
                            val_name,
                            entry,
                            "unsigned",
                        ]),
                        fix: Some(FixId::RemoveUnsignedLsaPackage),
                        target: Some(FixTarget::MultiSzEntry { key: KEY.to_string(), name: val_name.to_string(), entry: raw.clone() }),
                        manual_steps: Some("Remove the untrusted DLL name from the Control\\Lsa package list and restart Windows."),
                    });
                }
                Ok(SigState::OtherSigned(signer)) => {
                    findings.push(Finding {
                        check: CheckId::LsaPackages,
                        severity: Severity::Critical,
                        title: format!("Non-Microsoft LSA package: {entry}"),
                        detail: format!(
                            r"HKLM\{KEY}\{val_name} lists '{entry}' ({}, signed by '{signer}')",
                            dll_path.display()
                        ),
                        value_fingerprint: fingerprint_value(&[
                            "lsa-package",
                            val_name,
                            entry,
                            &signer,
                        ]),
                        fix: Some(FixId::RemoveUnsignedLsaPackage),
                        target: Some(FixTarget::MultiSzEntry { key: KEY.to_string(), name: val_name.to_string(), entry: raw.clone() }),
                        manual_steps: Some("Verify whether this third-party LSA package is expected; remove it from Control\\Lsa if not."),
                    });
                }
                Err(e) => {
                    read_error.get_or_insert_with(|| e.to_string());
                }
            }
        }
    }

    if !findings.is_empty() {
        Outcome::Findings(findings)
    } else if let Some(err) = read_error {
        Outcome::NotChecked(err)
    } else if !saw_any {
        Outcome::NotPresent
    } else {
        Outcome::Clean
    }
}

/// Checks LocalSystem services running `cmd.exe`, `powershell -enc`, or `rundll32`/binaries from user-writable folders.
pub fn check_system_shell_service(provider: &dyn SystemProvider) -> Outcome {
    let sys32 = match provider.system32_dir() {
        Ok(p) => p,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let windir = sys32.parent().unwrap_or(&sys32);

    let services = match provider.services() {
        Ok(s) => s,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    let mut findings = Vec::new();

    for svc in services {
        // Skip disabled services (SERVICE_DISABLED = 4) and kernel/filesystem drivers (Type 1 or 2).
        if svc.start_type == Some(4) {
            continue;
        }
        if matches!(svc.service_type, Some(1 | 2)) {
            continue;
        }
        if !is_local_system_account(&svc.account) {
            continue;
        }

        let cmdline = expand_system_root(svc.image_path.trim(), windir);
        let (exe_path, rest) = split_command_line(&cmdline);
        let exe_name = file_stem_or_name_lower(&exe_path);

        let is_cmd = exe_name == "cmd.exe" || exe_name == "cmd";
        let is_ps = matches!(
            exe_name.as_str(),
            "powershell.exe" | "powershell" | "pwsh.exe" | "pwsh"
        );
        let is_rundll = exe_name == "rundll32.exe" || exe_name == "rundll32";

        let encoded = is_ps && has_encoded_command_flag(&rest);
        let exe_writable = path_parent_is_user_writable(provider, &exe_path);
        let arg_writable = command_args_have_user_writable_path(provider, &rest);

        let suspicious = if is_cmd {
            true
        } else if is_ps {
            encoded || exe_writable || arg_writable
        } else if is_rundll {
            exe_writable || arg_writable
        } else {
            exe_writable
        };

        if suspicious {
            findings.push(Finding {
                check: CheckId::SystemShellService,
                severity: Severity::Critical,
                title: format!("Suspicious LocalSystem service: {}", svc.name),
                detail: format!(
                    "Service '{}' ({}) runs: {}",
                    svc.name,
                    svc.account.trim(),
                    svc.image_path.trim()
                ),
                value_fingerprint: fingerprint_value(&[
                    "system-shell-service",
                    &svc.name,
                    svc.image_path.trim(),
                ]),
                fix: Some(FixId::DisableSuspiciousService),
                target: Some(FixTarget::Service { name: svc.name.clone() }),
                manual_steps: Some("Inspect and disable the suspicious service in Services (services.msc)."),
            });
        }
    }

    if findings.is_empty() {
        Outcome::Clean
    } else {
        Outcome::Findings(findings)
    }
}

/// Checks readable SYSTEM scheduled tasks whose Exec action runs cmd/powershell with encoded commands or user-writable paths.
pub fn check_system_shell_task(provider: &dyn SystemProvider) -> Outcome {
    let sys32 = match provider.system32_dir() {
        Ok(p) => p,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let windir = sys32.parent().unwrap_or(&sys32);

    let tasks = match provider.system_scheduled_tasks() {
        Ok(t) => t,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    let mut findings = Vec::new();

    for task in tasks {
        if !task.enabled {
            continue;
        }
        let cmd_expanded = expand_system_root(task.command.trim(), windir);
        let args_expanded = expand_system_root(task.arguments.trim(), windir);
        let (exe_path, inline_rest) = split_command_line(&cmd_expanded);
        let combined_args = if inline_rest.is_empty() {
            args_expanded
        } else if args_expanded.is_empty() {
            inline_rest
        } else {
            format!("{inline_rest} {args_expanded}")
        };

        let exe_name = file_stem_or_name_lower(&exe_path);
        let is_shell = matches!(
            exe_name.as_str(),
            "cmd.exe" | "cmd" | "powershell.exe" | "powershell" | "pwsh.exe" | "pwsh"
        );
        if !is_shell {
            continue;
        }

        let is_ps = matches!(
            exe_name.as_str(),
            "powershell.exe" | "powershell" | "pwsh.exe" | "pwsh"
        );
        let encoded = is_ps && has_encoded_command_flag(&combined_args);
        let writable = path_parent_is_user_writable(provider, &exe_path)
            || command_args_have_user_writable_path(provider, &combined_args);

        if encoded || writable {
            let full_cmd = if task.arguments.trim().is_empty() {
                task.command.trim().to_string()
            } else {
                format!("{} {}", task.command.trim(), task.arguments.trim())
            };
            findings.push(Finding {
                check: CheckId::SystemShellTask,
                severity: Severity::Warning,
                title: format!("Suspicious SYSTEM scheduled task: {}", task.path),
                detail: format!("Task '{}' ({}) runs: {full_cmd}", task.path, task.principal),
                value_fingerprint: fingerprint_value(&["system-shell-task", &task.path, &full_cmd]),
                fix: Some(FixId::DisableSuspiciousTask),
                target: Some(FixTarget::Task { path: task.path.clone() }),
                manual_steps: Some("Inspect and disable the task in Task Scheduler (taskschd.msc)."),
            });
        }
    }

    if findings.is_empty() {
        Outcome::Clean
    } else {
        Outcome::Findings(findings)
    }
}

/// Checks WMI `root\subscription` for `CommandLineEventConsumer` entries.
pub fn check_wmi_persistence(provider: &dyn SystemProvider) -> Outcome {
    let consumers = match provider.wmi_command_line_consumers() {
        Ok(c) => c,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    if consumers.is_empty() {
        return Outcome::Clean;
    }

    let findings = consumers
        .into_iter()
        .map(|c| {
            let cmd = if !c.command_line_template.trim().is_empty() {
                c.command_line_template.trim().to_string()
            } else {
                c.executable_path.trim().to_string()
            };
            Finding {
                check: CheckId::WmiPersistence,
                severity: Severity::Critical,
                title: format!("WMI CommandLineEventConsumer present: {}", c.name),
                detail: format!(r"root\subscription CommandLineEventConsumer '{}' -> {cmd}", c.name),
                value_fingerprint: fingerprint_value(&[
                    "wmi-consumer",
                    &c.name,
                    &c.executable_path,
                    &c.command_line_template,
                ]),
                fix: None,
                target: None,
                manual_steps: Some("No automatic fix: a WMI consumer cannot be turned off without deleting it. In an elevated PowerShell, list consumers with `Get-CimInstance -Namespace root/subscription -ClassName CommandLineEventConsumer`, check the command, then remove the consumer, its `__FilterToConsumerBinding` and its `__EventFilter` with `Remove-CimInstance` if you do not know it."),
            }
        })
        .collect();

    Outcome::Findings(findings)
}

/// Checks `HKLM\SOFTWARE\Microsoft\NetSh` helper DLL signatures.
pub fn check_netsh_helper(provider: &dyn SystemProvider) -> Outcome {
    const KEY: &str = r"SOFTWARE\Microsoft\NetSh";

    let sys32 = match provider.system32_dir() {
        Ok(p) => p,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let windir = sys32.parent().unwrap_or(&sys32);

    let values = match provider.reg_enum_values(KEY) {
        Ok(Some(v)) => v,
        Ok(None) => return Outcome::NotPresent,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    let mut findings = Vec::new();
    let mut read_error: Option<String> = None;

    for (name, dll) in values {
        let trimmed = dll.trim();
        if trimmed.is_empty() {
            continue;
        }
        let dll_path = resolve_system_dll(trimmed, &sys32, windir);
        match provider.is_microsoft_signed(&dll_path) {
            Ok(SigState::MicrosoftSigned | SigState::Missing) => {}
            Ok(SigState::Unsigned) => {
                findings.push(Finding {
                    check: CheckId::NetshHelper,
                    severity: Severity::Warning,
                    title: format!("Unsigned NetSh helper DLL: {name}"),
                    detail: format!(r"HKLM\{KEY}\{name} = {trimmed} ({}, unsigned)", dll_path.display()),
                    value_fingerprint: fingerprint_value(&["netsh-helper", &name, trimmed, "unsigned"]),
                    fix: None,
                    target: None,
                    manual_steps: Some(r"Review HKLM\SOFTWARE\Microsoft\NetSh and remove unexpected helper entries."),
                });
            }
            Ok(SigState::OtherSigned(signer)) => {
                findings.push(Finding {
                    check: CheckId::NetshHelper,
                    severity: Severity::Warning,
                    title: format!("Non-Microsoft NetSh helper DLL: {name}"),
                    detail: format!(
                        r"HKLM\{KEY}\{name} = {trimmed} ({}, signed by '{signer}')",
                        dll_path.display()
                    ),
                    value_fingerprint: fingerprint_value(&["netsh-helper", &name, trimmed, &signer]),
                    fix: None,
                    target: None,
                    manual_steps: Some(r"Review HKLM\SOFTWARE\Microsoft\NetSh and remove unexpected helper entries."),
                });
            }
            Err(e) => {
                read_error.get_or_insert_with(|| e.to_string());
            }
        }
    }

    if !findings.is_empty() {
        Outcome::Findings(findings)
    } else if let Some(err) = read_error {
        Outcome::NotChecked(err)
    } else {
        Outcome::Clean
    }
}

/// Checks `HKLM\SYSTEM\CurrentControlSet\Control\Print\Monitors\*\Driver` DLL signatures.
pub fn check_port_monitor(provider: &dyn SystemProvider) -> Outcome {
    const ROOT: &str = r"SYSTEM\CurrentControlSet\Control\Print\Monitors";

    let sys32 = match provider.system32_dir() {
        Ok(p) => p,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let windir = sys32.parent().unwrap_or(&sys32);

    let subkeys = match provider.reg_enum_subkeys(ROOT) {
        Ok(Some(v)) => v,
        Ok(None) => return Outcome::NotPresent,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    let mut findings = Vec::new();
    let mut read_error: Option<String> = None;

    for monitor in subkeys {
        let key = format!(r"{ROOT}\{monitor}");
        let driver = match provider.reg_read_string(&key, "Driver") {
            Ok(Some(d)) if !d.trim().is_empty() => d,
            Ok(_) => continue,
            Err(e) => {
                read_error.get_or_insert_with(|| e.to_string());
                continue;
            }
        };
        let trimmed = driver.trim();
        let dll_path = resolve_system_dll(trimmed, &sys32, windir);
        match provider.is_microsoft_signed(&dll_path) {
            Ok(SigState::MicrosoftSigned | SigState::Missing) => {}
            Ok(SigState::Unsigned) => {
                findings.push(Finding {
                    check: CheckId::PortMonitor,
                    severity: Severity::Warning,
                    title: format!("Unsigned print port monitor: {monitor}"),
                    detail: format!(
                        r"HKLM\{key}\Driver = {trimmed} ({}, unsigned)",
                        dll_path.display()
                    ),
                    value_fingerprint: fingerprint_value(&[
                        "port-monitor",
                        &monitor,
                        trimmed,
                        "unsigned",
                    ]),
                    fix: None,
                    target: None,
                    manual_steps: Some("Verify whether this printer port monitor is from a trusted printer driver; remove if unknown."),
                });
            }
            Ok(SigState::OtherSigned(signer)) => {
                findings.push(Finding {
                    check: CheckId::PortMonitor,
                    severity: Severity::Warning,
                    title: format!("Non-Microsoft print port monitor: {monitor}"),
                    detail: format!(
                        r"HKLM\{key}\Driver = {trimmed} ({}, signed by '{signer}')",
                        dll_path.display()
                    ),
                    value_fingerprint: fingerprint_value(&[
                        "port-monitor",
                        &monitor,
                        trimmed,
                        &signer,
                    ]),
                    fix: None,
                    target: None,
                    manual_steps: Some("Verify whether this printer port monitor is from a trusted printer driver; remove if unknown."),
                });
            }
            Err(e) => {
                read_error.get_or_insert_with(|| e.to_string());
            }
        }
    }

    if !findings.is_empty() {
        Outcome::Findings(findings)
    } else if let Some(err) = read_error {
        Outcome::NotChecked(err)
    } else {
        Outcome::Clean
    }
}

/// Checks whether built-in Administrator (RID 500) or Guest (RID 501) is enabled.
pub fn check_builtin_admin(provider: &dyn SystemProvider) -> Outcome {
    let accounts = match provider.local_accounts() {
        Ok(a) => a,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    let mut findings = Vec::new();
    for acct in accounts {
        if (acct.rid == 500 || acct.rid == 501) && acct.enabled {
            let role = if acct.rid == 500 {
                "Built-in Administrator"
            } else {
                "Built-in Guest"
            };
            findings.push(Finding {
                check: CheckId::BuiltinAdmin,
                severity: Severity::Warning,
                title: format!("{role} account is enabled"),
                detail: format!("Local account '{}' (RID {}) is enabled", acct.name, acct.rid),
                value_fingerprint: fingerprint_value(&[
                    "builtin-account",
                    &acct.rid.to_string(),
                    &acct.name,
                    "enabled",
                ]),
                fix: Some(FixId::DisableBuiltinAccount),
                target: Some(FixTarget::Account { name: acct.name.clone() }),
                manual_steps: Some("Disable the built-in Administrator/Guest account in Local Users and Groups or `net user <name> /active:no`."),
            });
        }
    }

    if findings.is_empty() {
        Outcome::Clean
    } else {
        Outcome::Findings(findings)
    }
}

/// Checks enabled local administrator accounts for `UF_PASSWD_NOTREQD`.
pub fn check_admin_no_password(provider: &dyn SystemProvider) -> Outcome {
    let accounts = match provider.local_accounts() {
        Ok(a) => a,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    let mut findings = Vec::new();
    for acct in accounts {
        if acct.is_admin && acct.enabled && acct.password_not_required {
            findings.push(Finding {
                check: CheckId::AdminNoPassword,
                severity: Severity::Warning,
                title: format!("Admin account does not require a password: {}", acct.name),
                detail: format!(
                    "Enabled local administrator '{}' (RID {}) has UF_PASSWD_NOTREQD set",
                    acct.name, acct.rid
                ),
                value_fingerprint: fingerprint_value(&[
                    "admin-no-password",
                    &acct.rid.to_string(),
                    &acct.name,
                ]),
                fix: None,
                target: None,
                manual_steps: Some("Set a strong password on the account and run `net user <name> /passwordreq:yes` from an elevated prompt."),
            });
        }
    }

    if findings.is_empty() {
        Outcome::Clean
    } else {
        Outcome::Findings(findings)
    }
}

/// Checks `Policies\System` `EnableLUA` and `ConsentPromptBehaviorAdmin`.
pub fn check_uac_off(provider: &dyn SystemProvider) -> Outcome {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";

    let enable_lua = match provider.reg_read_dword(KEY, "EnableLUA") {
        Ok(v) => v,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let consent = match provider.reg_read_dword(KEY, "ConsentPromptBehaviorAdmin") {
        Ok(v) => v,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    if enable_lua.is_none() && consent.is_none() {
        return Outcome::NotPresent;
    }

    let mut findings = Vec::new();
    if enable_lua == Some(0) {
        findings.push(Finding {
            check: CheckId::UacOff,
            severity: Severity::Warning,
            title: "User Account Control (EnableLUA) is off".to_string(),
            detail: format!(r"HKLM\{KEY}\EnableLUA = 0"),
            value_fingerprint: fingerprint_value(&["uac-enable-lua", "0"]),
            fix: Some(FixId::EnableUac),
            target: Some(FixTarget::RegValue { key: KEY.to_string(), name: "EnableLUA".to_string() }),
            manual_steps: Some("Enable User Account Control in Control Panel (requires a restart)."),
        });
    }
    if consent == Some(0) {
        findings.push(Finding {
            check: CheckId::UacOff,
            severity: Severity::Warning,
            title: "UAC admin elevation prompt is off".to_string(),
            detail: format!(r"HKLM\{KEY}\ConsentPromptBehaviorAdmin = 0 (elevate without prompting)"),
            value_fingerprint: fingerprint_value(&["uac-consent-prompt", "0"]),
            fix: Some(FixId::EnableUac),
            target: Some(FixTarget::RegValue { key: KEY.to_string(), name: "ConsentPromptBehaviorAdmin".to_string() }),
            manual_steps: Some("Raise User Account Control settings so elevation always prompts for consent."),
        });
    }

    if findings.is_empty() {
        Outcome::Clean
    } else {
        Outcome::Findings(findings)
    }
}

/// Checks `SecurityProviders\WDigest\UseLogonCredential`.
pub fn check_wdigest(provider: &dyn SystemProvider) -> Outcome {
    const KEY: &str = r"SYSTEM\CurrentControlSet\Control\SecurityProviders\WDigest";

    match provider.reg_read_dword(KEY, "UseLogonCredential") {
        Ok(Some(1)) => Outcome::Findings(vec![Finding {
            check: CheckId::Wdigest,
            severity: Severity::Warning,
            title: "WDigest plaintext password caching is enabled".to_string(),
            detail: format!(r"HKLM\{KEY}\UseLogonCredential = 1"),
            value_fingerprint: fingerprint_value(&["wdigest-use-logon-credential", "1"]),
            fix: Some(FixId::DisableWdigest),
            target: Some(FixTarget::RegValue { key: KEY.to_string(), name: "UseLogonCredential".to_string() }),
            manual_steps: Some(r"Set HKLM\SYSTEM\CurrentControlSet\Control\SecurityProviders\WDigest\UseLogonCredential to 0."),
        }]),
        Ok(Some(_)) => Outcome::Clean,
        Ok(None) => Outcome::NotPresent,
        Err(e) => Outcome::NotChecked(e.to_string()),
    }
}

/// Checks `Control\Lsa\RunAsPPL` (LSA Protection).
pub fn check_lsa_protection(provider: &dyn SystemProvider) -> Outcome {
    const KEY: &str = r"SYSTEM\CurrentControlSet\Control\Lsa";

    match provider.reg_read_dword(KEY, "RunAsPPL") {
        Ok(Some(1 | 2)) => Outcome::Clean,
        Ok(val) => {
            let val_str = val.map(|v| v.to_string()).unwrap_or_else(|| "absent".to_string());
            Outcome::Findings(vec![Finding {
                check: CheckId::LsaProtection,
                severity: Severity::Info,
                title: "LSA Protection (RunAsPPL) is off".to_string(),
                detail: format!(r"HKLM\{KEY}\RunAsPPL = {val_str}"),
                value_fingerprint: fingerprint_value(&["lsa-runasppl", &val_str]),
                fix: None,
                target: None,
                manual_steps: Some("Enable Local Security Authority protection in Windows Security > Device security > Core isolation."),
            }])
        }
        Err(e) => Outcome::NotChecked(e.to_string()),
    }
}

/// Checks Microsoft Defender real-time and tamper protection when Defender is the active AV.
pub fn check_defender_off(provider: &dyn SystemProvider) -> Outcome {
    let status = match provider.defender_status() {
        Ok(Some(s)) => s,
        Ok(None) => return Outcome::NotPresent,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    if !status.is_active_av {
        return Outcome::Clean;
    }

    let mut findings = Vec::new();
    if status.real_time_protection_enabled == Some(false) {
        findings.push(Finding {
            check: CheckId::DefenderOff,
            severity: Severity::Warning,
            title: "Microsoft Defender real-time protection is off".to_string(),
            detail: "MSFT_MpComputerStatus.RealTimeProtectionEnabled = false".to_string(),
            value_fingerprint: fingerprint_value(&["defender-realtime", "false"]),
            fix: None,
            target: None,
            manual_steps: Some("Open Windows Security > Virus & threat protection > Manage settings and turn Real-time protection on."),
        });
    }
    if status.tamper_protection_enabled == Some(false) {
        findings.push(Finding {
            check: CheckId::DefenderOff,
            severity: Severity::Warning,
            title: "Microsoft Defender Tamper Protection is off".to_string(),
            detail: "MSFT_MpComputerStatus.IsTamperProtected = false".to_string(),
            value_fingerprint: fingerprint_value(&["defender-tamper", "false"]),
            fix: None,
            target: None,
            manual_steps: Some("Open Windows Security > Virus & threat protection > Manage settings and turn Tamper Protection on."),
        });
    }

    if findings.is_empty() {
        Outcome::Clean
    } else {
        Outcome::Findings(findings)
    }
}

/// Checks that Domain, Private, and Public Windows Firewall profiles are enabled.
pub fn check_firewall_off(provider: &dyn SystemProvider) -> Outcome {
    let profiles = match provider.firewall_profiles() {
        Ok(p) => p,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    let mut findings = Vec::new();
    for (name, enabled) in [
        ("Domain", profiles.domain),
        ("Private", profiles.private),
        ("Public", profiles.public),
    ] {
        if !enabled {
            findings.push(Finding {
                check: CheckId::FirewallOff,
                severity: Severity::Warning,
                title: format!("Windows Firewall {name} profile is off"),
                detail: format!("Firewall profile '{name}' is disabled"),
                value_fingerprint: fingerprint_value(&["firewall-profile", name, "off"]),
                fix: Some(FixId::EnableFirewallProfile),
                target: Some(FixTarget::FirewallProfile { profile: name.to_ascii_lowercase() }),
                manual_steps: Some("Turn on Windows Defender Firewall for all network profiles in Windows Security."),
            });
        }
    }

    if findings.is_empty() {
        Outcome::Clean
    } else {
        Outcome::Findings(findings)
    }
}

/// Checks whether Remote Desktop is enabled without Network Level Authentication.
pub fn check_rdp_no_nla(provider: &dyn SystemProvider) -> Outcome {
    const TS_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Terminal Server";
    const RDP_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp";

    let deny_ts = match provider.reg_read_dword(TS_KEY, "fDenyTSConnections") {
        Ok(Some(v)) => v,
        Ok(None) => return Outcome::NotPresent,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    if deny_ts != 0 {
        return Outcome::Clean;
    }

    let nla = match provider.reg_read_dword(RDP_KEY, "UserAuthentication") {
        Ok(v) => v,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    if nla == Some(1) {
        Outcome::Clean
    } else {
        let nla_str = nla.map(|v| v.to_string()).unwrap_or_else(|| "absent".to_string());
        Outcome::Findings(vec![Finding {
            check: CheckId::RdpNoNla,
            severity: Severity::Warning,
            title: "Remote Desktop enabled without Network Level Authentication".to_string(),
            detail: format!("fDenyTSConnections = 0 and RDP-Tcp\\UserAuthentication = {nla_str}"),
            value_fingerprint: fingerprint_value(&["rdp-no-nla", "0", &nla_str]),
            fix: Some(FixId::RequireRdpNla),
            target: Some(FixTarget::RegValue { key: RDP_KEY.to_string(), name: "UserAuthentication".to_string() }),
            manual_steps: Some("Require Network Level Authentication in Settings > System > Remote Desktop, or turn Remote Desktop off."),
        }])
    }
}

/// Checks whether SMBv1 server or client is enabled.
pub fn check_smb1(provider: &dyn SystemProvider) -> Outcome {
    const SERVER_KEY: &str = r"SYSTEM\CurrentControlSet\Services\LanmanServer\Parameters";
    const CLIENT_KEY: &str = r"SYSTEM\CurrentControlSet\Services\mrxsmb10";

    let server_smb1 = match provider.reg_read_dword(SERVER_KEY, "SMB1") {
        Ok(v) => v,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let client_start = match provider.reg_read_dword(CLIENT_KEY, "Start") {
        Ok(v) => v,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    if server_smb1.is_none() && client_start.is_none() {
        return Outcome::NotPresent;
    }

    let mut findings = Vec::new();
    if server_smb1 == Some(1) {
        findings.push(Finding {
            check: CheckId::Smb1,
            severity: Severity::Warning,
            title: "SMBv1 server protocol is enabled".to_string(),
            detail: format!(r"HKLM\{SERVER_KEY}\SMB1 = 1"),
            value_fingerprint: fingerprint_value(&["smb1-server", "1"]),
            fix: Some(FixId::DisableSmb1),
            target: Some(FixTarget::RegValue { key: SERVER_KEY.to_string(), name: "SMB1".to_string() }),
            manual_steps: Some("Disable the SMB 1.0/CIFS File Sharing Support Windows feature and set LanmanServer\\Parameters\\SMB1 to 0."),
        });
    }
    if let Some(start) = client_start
        && start < 4
    {
        let start_str = start.to_string();
        findings.push(Finding {
            check: CheckId::Smb1,
            severity: Severity::Warning,
            title: "SMBv1 client driver (mrxsmb10) is enabled".to_string(),
            detail: format!(r"HKLM\{CLIENT_KEY}\Start = {start}"),
            value_fingerprint: fingerprint_value(&["smb1-client", &start_str]),
            fix: None,
            target: None,
            manual_steps: Some("No automatic fix (the Workstation service depends on this driver). Turn off the SMB 1.0/CIFS Client Windows feature in Windows Features and restart."),
        });
    }

    if findings.is_empty() {
        Outcome::Clean
    } else {
        Outcome::Findings(findings)
    }
}

/// Checks UEFI Secure Boot state (UEFI PCs only).
pub fn check_secure_boot_off(provider: &dyn SystemProvider) -> Outcome {
    const KEY: &str = r"SYSTEM\CurrentControlSet\Control\SecureBoot\State";

    match provider.firmware_type() {
        Ok(FirmwareKind::Bios) => return Outcome::NotPresent,
        Ok(FirmwareKind::Unknown) => {
            return Outcome::NotChecked("firmware type unknown".to_string());
        }
        Ok(FirmwareKind::Uefi) => {}
        Err(e) => return Outcome::NotChecked(e.to_string()),
    }

    match provider.reg_read_dword(KEY, "UEFISecureBootEnabled") {
        Ok(Some(1)) => Outcome::Clean,
        Ok(Some(0)) => Outcome::Findings(vec![Finding {
            check: CheckId::SecureBootOff,
            severity: Severity::Info,
            title: "UEFI Secure Boot is disabled".to_string(),
            detail: format!(r"HKLM\{KEY}\UEFISecureBootEnabled = 0 on a UEFI system"),
            value_fingerprint: fingerprint_value(&["secure-boot", "0"]),
            fix: None,
            target: None,
            manual_steps: Some("Enable Secure Boot in your PC's UEFI firmware settings."),
        }]),
        Ok(Some(_)) => Outcome::Clean,
        Ok(None) => Outcome::NotPresent,
        Err(e) => Outcome::NotChecked(e.to_string()),
    }
}

/// Checks whether the Windows build is past end-of-support or has had no update in 60 days.
pub fn check_os_out_of_support(provider: &dyn SystemProvider) -> Outcome {
    let os = match provider.os_version() {
        Ok(v) => v,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };
    let today = provider.today();

    let mut findings = Vec::new();
    match check_build_support(&os, today) {
        SupportStatus::OutOfSupport { end_of_support } => {
            let build_str = os.build.to_string();
            let eos_str = end_of_support.to_string();
            findings.push(Finding {
                check: CheckId::OsOutOfSupport,
                severity: Severity::Warning,
                title: format!("Windows build {} is out of support", os.build),
                detail: format!(
                    "Windows build {} ({}, {}) reached end of support on {eos_str}",
                    os.build, os.display_version, os.edition_id
                ),
                value_fingerprint: fingerprint_value(&["os-eos", &build_str, &os.edition_id, &eos_str]),
                fix: None,
                target: None,
                manual_steps: Some("Upgrade to a supported Windows release through Windows Update."),
            });
        }
        SupportStatus::LegacyOutOfSupport => {
            let build_str = os.build.to_string();
            findings.push(Finding {
                check: CheckId::OsOutOfSupport,
                severity: Severity::Warning,
                title: format!("Windows build {} is out of support", os.build),
                detail: format!(
                    "Windows build {} ({}) is a legacy version no longer receiving security updates",
                    os.build, os.product_name
                ),
                value_fingerprint: fingerprint_value(&["os-legacy-eos", &build_str]),
                fix: None,
                target: None,
                manual_steps: Some("Upgrade to a supported Windows 10/11 release."),
            });
        }
        SupportStatus::Supported { .. } | SupportStatus::NewerThanTable => {}
    }

    let update_err: Option<String> = match provider.last_update_date() {
        Ok(Some(last)) => {
            if let Some(days) = overdue_update_days(last, today) {
                let last_str = last.to_string();
                findings.push(Finding {
                    check: CheckId::OsOutOfSupport,
                    severity: Severity::Warning,
                    title: format!("No Windows update installed in {days} days"),
                    detail: format!(
                        "Last installed Windows update was on {last_str} (over {MAX_DAYS_WITHOUT_UPDATE} days ago)"
                    ),
                    value_fingerprint: fingerprint_value(&["os-update-age", &last_str]),
                    fix: None,
                    target: None,
                    manual_steps: Some("Open Settings > Windows Update and install available security updates."),
                });
            }
            None
        }
        Ok(None) => Some("no Windows Update history found".to_string()),
        Err(e) => Some(e.to_string()),
    };

    if !findings.is_empty() {
        Outcome::Findings(findings)
    } else if let Some(reason) = update_err {
        Outcome::NotChecked(reason)
    } else {
        Outcome::Clean
    }
}

/// Checks `%SystemRoot%\System32\drivers\etc\hosts` for entries redirecting watched domains.
pub fn check_hosts_redirect(provider: &dyn SystemProvider) -> Outcome {
    let text = match provider.read_hosts_file() {
        Ok(Some(t)) => t,
        Ok(None) => return Outcome::NotPresent,
        Err(e) => return Outcome::NotChecked(e.to_string()),
    };

    let mut findings = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(ip) = parts.next() else {
            continue;
        };
        for host in parts {
            let norm = host.trim_end_matches('.').to_ascii_lowercase();
            if is_watched_host(&norm) {
                findings.push(Finding {
                    check: CheckId::HostsRedirect,
                    severity: Severity::Warning,
                    title: format!("Hosts file redirects {norm}"),
                    detail: format!("hosts maps '{norm}' to {ip}"),
                    value_fingerprint: fingerprint_value(&["hosts-redirect", &norm, ip]),
                    fix: Some(FixId::CleanHostsEntries),
                    target: Some(FixTarget::HostsEntry { host: norm.clone(), ip: ip.to_string() }),
                    manual_steps: Some(r"Remove the entry from C:\Windows\System32\drivers\etc\hosts using an elevated editor."),
                });
            }
        }
    }

    if findings.is_empty() {
        Outcome::Clean
    } else {
        Outcome::Findings(findings)
    }
}

// ---- Parsing and path helpers ----

fn is_watched_host(host_lower: &str) -> bool {
    WATCHED_HOST_DOMAINS.iter().any(|&domain| {
        host_lower == domain
            || (host_lower.len() > domain.len()
                && host_lower.ends_with(domain)
                && host_lower.as_bytes()[host_lower.len() - domain.len() - 1] == b'.')
    })
}

fn expand_system_root(input: &str, windir: &Path) -> String {
    let win = windir.to_string_lossy();
    let mut out = replace_ascii_case_insensitive(input, "%systemroot%", &win);
    out = replace_ascii_case_insensitive(&out, "%windir%", &win);
    if let Some(rest) = strip_prefix_ascii_case_insensitive(&out, r"\SystemRoot\") {
        out = format!(r"{win}\{rest}");
    } else if let Some(rest) = strip_prefix_ascii_case_insensitive(&out, r"System32\") {
        out = format!(r"{win}\System32\{rest}");
    }
    out
}

fn replace_ascii_case_insensitive(haystack: &str, needle_lower: &str, replacement: &str) -> String {
    let lower = haystack.to_ascii_lowercase();
    let mut result = String::with_capacity(haystack.len());
    let mut pos = 0;
    while let Some(idx) = lower[pos..].find(needle_lower) {
        let abs = pos + idx;
        result.push_str(&haystack[pos..abs]);
        result.push_str(replacement);
        pos = abs + needle_lower.len();
    }
    result.push_str(&haystack[pos..]);
    result
}

fn strip_prefix_ascii_case_insensitive<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn resolve_system_dll(entry: &str, sys32: &Path, windir: &Path) -> PathBuf {
    let expanded = expand_system_root(entry, windir);
    if expanded.contains('\\') || expanded.contains('/') || expanded.contains(':') {
        PathBuf::from(expanded)
    } else if expanded.to_ascii_lowercase().ends_with(".dll") {
        sys32.join(expanded)
    } else {
        sys32.join(format!("{expanded}.dll"))
    }
}

fn is_local_system_account(account: &str) -> bool {
    let a = account.trim().to_ascii_lowercase();
    a == "localsystem"
        || a == r"nt authority\localsystem"
        || a == r".\localsystem"
        || a == "system"
        || a == r"nt authority\system"
}

fn split_command_line(cmdline: &str) -> (String, String) {
    let s = cmdline.trim();
    if let Some(after_quote) = s.strip_prefix('"') {
        if let Some(end) = after_quote.find('"') {
            let exe = after_quote[..end].to_string();
            let rest = after_quote[end + 1..].trim().to_string();
            return (exe, rest);
        }
        return (after_quote.to_string(), String::new());
    }
    // Unquoted path: handle common ".exe " split when spaces appear in path.
    let lower = s.to_ascii_lowercase();
    if let Some(idx) = lower.find(".exe") {
        let end = idx + 4;
        if end == s.len() || s.as_bytes()[end].is_ascii_whitespace() {
            return (s[..end].to_string(), s[end..].trim().to_string());
        }
    }
    match s.find(char::is_whitespace) {
        Some(idx) => (s[..idx].to_string(), s[idx..].trim().to_string()),
        None => (s.to_string(), String::new()),
    }
}

fn file_stem_or_name_lower(path_str: &str) -> String {
    Path::new(path_str)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path_str)
        .to_ascii_lowercase()
}

fn has_encoded_command_flag(args: &str) -> bool {
    for tok in split_shell_tokens(args) {
        let t = tok.trim();
        let Some(flag) = t.strip_prefix('-').or_else(|| t.strip_prefix('/')) else {
            continue;
        };
        let fl = flag.to_ascii_lowercase();
        if fl == "e"
            || fl == "ec"
            || (fl.len() >= 2 && "encodedcommand".starts_with(&fl))
        {
            return true;
        }
    }
    false
}

fn split_shell_tokens(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in s.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
            }
            c if c.is_ascii_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn looks_like_windows_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn path_parent_is_user_writable(provider: &dyn SystemProvider, path_str: &str) -> bool {
    let trimmed = path_str.trim().trim_matches('"');
    if !looks_like_windows_path(trimmed) {
        return false;
    }
    let p = Path::new(trimmed);
    let dir = p.parent().unwrap_or(p);
    provider.is_user_writable_dir(dir).unwrap_or(false)
}

fn command_args_have_user_writable_path(provider: &dyn SystemProvider, args: &str) -> bool {
    for tok in split_shell_tokens(args) {
        // Handle rundll32 `C:\Users\Public\evil.dll,EntryPoint` and key=value `file=C:\Temp\a.ps1`.
        let candidate = tok.split(',').next().unwrap_or(&tok);
        let candidate = candidate
            .split_once('=')
            .map(|(_, rhs)| rhs)
            .unwrap_or(candidate);
        if path_parent_is_user_writable(provider, candidate) {
            return true;
        }
    }
    false
}
