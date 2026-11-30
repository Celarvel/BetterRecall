// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Read-only system abstraction used by OS Integrity checks.

use std::path::{Path, PathBuf};

pub use crate::model::DateYmd;

/// Failure while reading a system source; checks map this to `Outcome::NotChecked`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    #[error("access denied: {0}")]
    AccessDenied(String),
    #[error("unavailable: {0}")]
    Unavailable(String),
    #[error("read error: {0}")]
    Io(String),
}

/// Result of Authenticode / Windows catalog signature verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigState {
    MicrosoftSigned,
    OtherSigned(String),
    Unsigned,
    Missing,
}

/// Local Windows user account metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalAccount {
    pub name: String,
    pub rid: u32,
    pub enabled: bool,
    pub password_not_required: bool,
    pub is_admin: bool,
}

/// Windows service registration read from `HKLM\SYSTEM\CurrentControlSet\Services`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceEntry {
    pub name: String,
    pub image_path: String,
    pub account: String,
    pub start_type: Option<u32>,
    pub service_type: Option<u32>,
}

/// Scheduled task Exec action running under a SYSTEM principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledTaskEntry {
    pub path: String,
    pub principal: String,
    pub command: String,
    pub arguments: String,
    pub enabled: bool,
}

/// WMI `root\subscription` `CommandLineEventConsumer` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WmiConsumer {
    pub name: String,
    pub executable_path: String,
    pub command_line_template: String,
}

/// Microsoft Defender status when Defender is installed on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefenderStatus {
    /// True when Defender is the active antivirus (false when a third-party AV is active).
    pub is_active_av: bool,
    pub real_time_protection_enabled: Option<bool>,
    pub tamper_protection_enabled: Option<bool>,
}

/// Enabled state of the three Windows Firewall profiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallProfiles {
    pub domain: bool,
    pub private: bool,
    pub public: bool,
}

/// Windows OS build and edition metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsVersionInfo {
    pub build: u32,
    pub ubr: Option<u32>,
    pub edition_id: String,
    pub display_version: String,
    pub product_name: String,
    pub is_server: bool,
}

/// System firmware type (UEFI vs legacy BIOS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareKind {
    Uefi,
    Bios,
    Unknown,
}

/// Read-only interface over Windows state used by all OS Integrity checks.
///
/// Every read returns `Result` so access denial or missing APIs become `Outcome::NotChecked`
/// instead of panicking. Missing registry keys or values return `Ok(None)`.
pub trait SystemProvider {
    /// Reads a `REG_SZ` or `REG_EXPAND_SZ` value under `HKLM` using the 64-bit view (`KEY_WOW64_64KEY`).
    fn reg_read_string(&self, subkey: &str, value: &str) -> Result<Option<String>, ProviderError>;

    /// Reads a `REG_MULTI_SZ` value under `HKLM` using the 64-bit view (`KEY_WOW64_64KEY`).
    fn reg_read_multi_string(
        &self,
        subkey: &str,
        value: &str,
    ) -> Result<Option<Vec<String>>, ProviderError>;

    /// Reads a `REG_DWORD` value under `HKLM` using the 64-bit view (`KEY_WOW64_64KEY`).
    fn reg_read_dword(&self, subkey: &str, value: &str) -> Result<Option<u32>, ProviderError>;

    /// Enumerates subkey names under `HKLM\<subkey>` (64-bit view). `Ok(None)` if the key does not exist.
    fn reg_enum_subkeys(&self, subkey: &str) -> Result<Option<Vec<String>>, ProviderError>;

    /// Enumerates string values `(name, value)` under `HKLM\<subkey>` (64-bit view). `Ok(None)` if missing.
    fn reg_enum_values(&self, subkey: &str) -> Result<Option<Vec<(String, String)>>, ProviderError>;

    /// Returns whether `path` exists on disk.
    fn file_exists(&self, path: &Path) -> Result<bool, ProviderError>;

    /// Checks embedded Authenticode and Windows catalog signatures without network access.
    fn is_microsoft_signed(&self, path: &Path) -> Result<SigState, ProviderError>;

    /// Reads the PE version resource `OriginalFilename`, if present.
    fn original_filename(&self, path: &Path) -> Result<Option<String>, ProviderError>;

    /// Enumerates local user accounts with RID, enabled flag, password-not-required flag, and admin membership.
    fn local_accounts(&self) -> Result<Vec<LocalAccount>, ProviderError>;

    /// Enumerates Windows service registrations.
    fn services(&self) -> Result<Vec<ServiceEntry>, ProviderError>;

    /// Enumerates readable scheduled tasks running as SYSTEM.
    fn system_scheduled_tasks(&self) -> Result<Vec<ScheduledTaskEntry>, ProviderError>;

    /// Enumerates `root\subscription` `CommandLineEventConsumer` objects, or returns `AccessDenied`.
    fn wmi_command_line_consumers(&self) -> Result<Vec<WmiConsumer>, ProviderError>;

    /// Returns Defender status when Defender WMI is available, or `Ok(None)` if not present on this SKU.
    fn defender_status(&self) -> Result<Option<DefenderStatus>, ProviderError>;

    /// Returns the enabled state of Domain, Private, and Public firewall profiles.
    fn firewall_profiles(&self) -> Result<FirewallProfiles, ProviderError>;

    /// Returns the system firmware type (UEFI vs BIOS).
    fn firmware_type(&self) -> Result<FirmwareKind, ProviderError>;

    /// Returns Windows build, UBR, and edition metadata.
    fn os_version(&self) -> Result<OsVersionInfo, ProviderError>;

    /// Returns the most recent successful Windows Update install date (via WUA COM), if known.
    fn last_update_date(&self) -> Result<Option<DateYmd>, ProviderError>;

    /// Reads `%SystemRoot%\System32\drivers\etc\hosts`, or `Ok(None)` if missing.
    fn read_hosts_file(&self) -> Result<Option<String>, ProviderError>;

    /// Returns the `System32` directory path (e.g. `C:\Windows\System32`).
    fn system32_dir(&self) -> Result<PathBuf, ProviderError>;

    /// Returns true when the current unprivileged user can write files into `path` (read-only ACL check).
    fn is_user_writable_dir(&self, path: &Path) -> Result<bool, ProviderError>;

    /// Current UTC calendar date used for build support and 60-day update checks.
    fn today(&self) -> DateYmd {
        DateYmd::today_utc()
    }
}
