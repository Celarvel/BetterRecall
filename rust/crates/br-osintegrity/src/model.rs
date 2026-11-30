// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Serializable report, finding, check identifier, and fix identifier models.

use std::fmt::{self, Write as _};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Severity of an OS Integrity finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

/// Stable identifier for each OS Integrity check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CheckId {
    #[serde(rename = "accessibility-binary")]
    AccessibilityBinary,
    #[serde(rename = "ifeo-debugger")]
    IfeoDebugger,
    #[serde(rename = "winlogon")]
    Winlogon,
    #[serde(rename = "appinit-dlls")]
    AppInitDlls,
    #[serde(rename = "lsa-packages")]
    LsaPackages,
    #[serde(rename = "system-shell-service")]
    SystemShellService,
    #[serde(rename = "system-shell-task")]
    SystemShellTask,
    #[serde(rename = "wmi-persistence")]
    WmiPersistence,
    #[serde(rename = "netsh-helper")]
    NetshHelper,
    #[serde(rename = "port-monitor")]
    PortMonitor,
    #[serde(rename = "builtin-admin")]
    BuiltinAdmin,
    #[serde(rename = "admin-no-password")]
    AdminNoPassword,
    #[serde(rename = "uac-off")]
    UacOff,
    #[serde(rename = "wdigest")]
    Wdigest,
    #[serde(rename = "lsa-protection")]
    LsaProtection,
    #[serde(rename = "defender-off")]
    DefenderOff,
    #[serde(rename = "firewall-off")]
    FirewallOff,
    #[serde(rename = "rdp-no-nla")]
    RdpNoNla,
    #[serde(rename = "smb1")]
    Smb1,
    #[serde(rename = "secure-boot-off")]
    SecureBootOff,
    #[serde(rename = "os-out-of-support")]
    OsOutOfSupport,
    #[serde(rename = "hosts-redirect")]
    HostsRedirect,
}

impl CheckId {
    /// Returns the wire/plan string identifier for this check.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AccessibilityBinary => "accessibility-binary",
            Self::IfeoDebugger => "ifeo-debugger",
            Self::Winlogon => "winlogon",
            Self::AppInitDlls => "appinit-dlls",
            Self::LsaPackages => "lsa-packages",
            Self::SystemShellService => "system-shell-service",
            Self::SystemShellTask => "system-shell-task",
            Self::WmiPersistence => "wmi-persistence",
            Self::NetshHelper => "netsh-helper",
            Self::PortMonitor => "port-monitor",
            Self::BuiltinAdmin => "builtin-admin",
            Self::AdminNoPassword => "admin-no-password",
            Self::UacOff => "uac-off",
            Self::Wdigest => "wdigest",
            Self::LsaProtection => "lsa-protection",
            Self::DefenderOff => "defender-off",
            Self::FirewallOff => "firewall-off",
            Self::RdpNoNla => "rdp-no-nla",
            Self::Smb1 => "smb1",
            Self::SecureBootOff => "secure-boot-off",
            Self::OsOutOfSupport => "os-out-of-support",
            Self::HostsRedirect => "hosts-redirect",
        }
    }
}

impl fmt::Display for CheckId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CheckId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "accessibility-binary" => Ok(Self::AccessibilityBinary),
            "ifeo-debugger" => Ok(Self::IfeoDebugger),
            "winlogon" => Ok(Self::Winlogon),
            "appinit-dlls" => Ok(Self::AppInitDlls),
            "lsa-packages" => Ok(Self::LsaPackages),
            "system-shell-service" => Ok(Self::SystemShellService),
            "system-shell-task" => Ok(Self::SystemShellTask),
            "wmi-persistence" => Ok(Self::WmiPersistence),
            "netsh-helper" => Ok(Self::NetshHelper),
            "port-monitor" => Ok(Self::PortMonitor),
            "builtin-admin" => Ok(Self::BuiltinAdmin),
            "admin-no-password" => Ok(Self::AdminNoPassword),
            "uac-off" => Ok(Self::UacOff),
            "wdigest" => Ok(Self::Wdigest),
            "lsa-protection" => Ok(Self::LsaProtection),
            "defender-off" => Ok(Self::DefenderOff),
            "firewall-off" => Ok(Self::FirewallOff),
            "rdp-no-nla" => Ok(Self::RdpNoNla),
            "smb1" => Ok(Self::Smb1),
            "secure-boot-off" => Ok(Self::SecureBootOff),
            "os-out-of-support" => Ok(Self::OsOutOfSupport),
            "hosts-redirect" => Ok(Self::HostsRedirect),
            _ => Err(format!("unknown check id: {s}")),
        }
    }
}

/// Identifier of an automatic fix action executed by a later elevated helper stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FixId {
    /// Repair a replaced accessibility binary with `sfc /scanfile=<path>`.
    RepairAccessibilityBinary,
    /// Remove an IFEO `Debugger` or `SilentProcessExit\MonitorProcess` value.
    RemoveIfeoValue,
    /// Restore Winlogon `Shell` / `Userinit` and clear `TaskMan`.
    RestoreWinlogon,
    /// Clear `AppInit_DLLs` and set `LoadAppInit_DLLs=0` (or clear `AppCertDlls`).
    DisableAppInitDlls,
    /// Remove unsigned entries from `Control\Lsa` package lists.
    RemoveUnsignedLsaPackage,
    /// Disable (not delete) a suspicious LocalSystem service.
    DisableSuspiciousService,
    /// Disable (not delete) a suspicious SYSTEM scheduled task.
    DisableSuspiciousTask,
    /// Kept for the wire format; no check sets it (a WMI consumer cannot be disabled without
    /// deleting it, so `wmi-persistence` gives manual steps only).
    DisableWmiConsumer,
    /// Disable the built-in Administrator (RID 500) or Guest (RID 501) account.
    DisableBuiltinAccount,
    /// Turn UAC on (`EnableLUA=1` / prompt enabled; restart required).
    EnableUac,
    /// Set `WDigest\UseLogonCredential=0`.
    DisableWdigest,
    /// Turn Windows Firewall profiles on.
    EnableFirewallProfile,
    /// Require Network Level Authentication for Remote Desktop.
    RequireRdpNla,
    /// Disable SMB1 server/client.
    DisableSmb1,
    /// Remove hosts file entries for watched update/model/code hosts.
    CleanHostsEntries,
}

/// A single OS Integrity finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub check: CheckId,
    pub severity: Severity,
    pub title: String,
    /// What was found (path, key, or setting value; never user file contents).
    pub detail: String,
    /// Stable SHA-256 hex digest of the observed value, used later by Ignore.
    pub value_fingerprint: String,
    /// Automatic fix action if a safe fix exists.
    pub fix: Option<FixId>,
    /// Instructions shown when no automatic fix exists (or alongside a fix).
    #[serde(default, skip_deserializing)]
    pub manual_steps: Option<&'static str>,
    /// What the automatic fix acts on (set together with `fix`); read by the elevated fix helper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<FixTarget>,
}

/// Concrete object an automatic fix changes, filled by the check that produced the finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum FixTarget {
    /// One `HKLM` registry value (64-bit view).
    RegValue { key: String, name: String },
    /// One entry of an `HKLM` `REG_MULTI_SZ` list (as read, before trimming quotes).
    MultiSzEntry {
        key: String,
        name: String,
        entry: String,
    },
    /// A system file (full path).
    File { path: String },
    /// A service name under `SYSTEM\CurrentControlSet\Services`.
    Service { name: String },
    /// A Task Scheduler task path (`\Folder\Name`).
    Task { path: String },
    /// A local account name.
    Account { name: String },
    /// A firewall profile: `domain`, `private` or `public`.
    FirewallProfile { profile: String },
    /// One hosts-file mapping.
    HostsEntry { host: String, ip: String },
}

/// Result status of a single check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Clean,
    Findings(Vec<Finding>),
    NotChecked(String),
    NotPresent,
}

/// Outcome paired with its check identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub check: CheckId,
    pub outcome: Outcome,
}

/// Full OS Integrity scan report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub results: Vec<CheckResult>,
    /// UTC start timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
    pub started: String,
    /// Elapsed wall-clock time in milliseconds.
    pub elapsed_ms: u64,
}

/// Calendar date (UTC) without external time-crate dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DateYmd {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl DateYmd {
    /// Constructs a calendar date.
    pub const fn new(year: i32, month: u8, day: u8) -> Self {
        Self { year, month, day }
    }

    /// Days since 1970-01-01 (Howard Hinnant's civil calendar algorithm).
    pub const fn days_since_epoch(self) -> i64 {
        let y = self.year as i64 - if self.month <= 2 { 1 } else { 0 };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let m = self.month as i64;
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + self.day as i64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    /// Converts days since 1970-01-01 back to a UTC calendar date.
    pub const fn from_unix_days(days: i64) -> Self {
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = mp + if mp < 10 { 3 } else { -9 };
        let year = y + if m <= 2 { 1 } else { 0 };
        Self {
            year: year as i32,
            month: m as u8,
            day: d as u8,
        }
    }

    /// Current UTC calendar date from `SystemTime::now()`.
    pub fn today_utc() -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        Self::from_unix_days(secs.div_euclid(86_400))
    }
}

impl fmt::Display for DateYmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// Formats `time` as ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
pub(crate) fn format_utc_timestamp(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let date = DateYmd::from_unix_days(days);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        date.year, date.month, date.day, hour, min, sec
    )
}

/// Computes a stable SHA-256 hex fingerprint over ordered string parts.
///
/// Length-prefixed so `["ab", "c"]` and `["a", "bc"]` never collide.
pub fn fingerprint_value(parts: &[&str]) -> String {
    let mut buf = Vec::new();
    for part in parts {
        let bytes = part.as_bytes();
        buf.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
        buf.extend_from_slice(bytes);
    }
    let digest = Sha256::digest(&buf);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

