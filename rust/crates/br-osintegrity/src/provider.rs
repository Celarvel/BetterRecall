// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Read-only system abstraction used by OS Integrity checks.

use std::path::{Path, PathBuf};

pub use crate::model::DateYmd;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    #[error("access denied: {0}")]
    AccessDenied(String),
    #[error("unavailable: {0}")]
    Unavailable(String),
    #[error("read error: {0}")]
    Io(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigState {
    MicrosoftSigned,
    OtherSigned(String),
    Unsigned,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalAccount {
    pub name: String,
    pub rid: u32,
    pub enabled: bool,
    pub password_not_required: bool,
    pub is_admin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceEntry {
    pub name: String,
    pub image_path: String,
    pub account: String,
    pub start_type: Option<u32>,
    pub service_type: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledTaskEntry {
    pub path: String,
    pub principal: String,
    pub command: String,
    pub arguments: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WmiConsumer {
    pub name: String,
    pub executable_path: String,
    pub command_line_template: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefenderStatus {
    pub is_active_av: bool,
    pub real_time_protection_enabled: Option<bool>,
    pub tamper_protection_enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallProfiles {
    pub domain: bool,
    pub private: bool,
    pub public: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsVersionInfo {
    pub build: u32,
    pub ubr: Option<u32>,
    pub edition_id: String,
    pub display_version: String,
    pub product_name: String,
    pub is_server: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareKind {
    Uefi,
    Bios,
    Unknown,
}

pub trait SystemProvider {
    fn reg_read_string(&self, subkey: &str, value: &str) -> Result<Option<String>, ProviderError>;

    fn reg_read_multi_string(
        &self,
        subkey: &str,
        value: &str,
    ) -> Result<Option<Vec<String>>, ProviderError>;

    fn reg_read_dword(&self, subkey: &str, value: &str) -> Result<Option<u32>, ProviderError>;

    fn reg_enum_subkeys(&self, subkey: &str) -> Result<Option<Vec<String>>, ProviderError>;

    fn reg_enum_values(&self, subkey: &str) -> Result<Option<Vec<(String, String)>>, ProviderError>;

    fn file_exists(&self, path: &Path) -> Result<bool, ProviderError>;

    fn is_microsoft_signed(&self, path: &Path) -> Result<SigState, ProviderError>;

    fn original_filename(&self, path: &Path) -> Result<Option<String>, ProviderError>;

    fn local_accounts(&self) -> Result<Vec<LocalAccount>, ProviderError>;

    fn services(&self) -> Result<Vec<ServiceEntry>, ProviderError>;

    fn system_scheduled_tasks(&self) -> Result<Vec<ScheduledTaskEntry>, ProviderError>;

    fn wmi_command_line_consumers(&self) -> Result<Vec<WmiConsumer>, ProviderError>;

    fn defender_status(&self) -> Result<Option<DefenderStatus>, ProviderError>;

    fn firewall_profiles(&self) -> Result<FirewallProfiles, ProviderError>;

    fn firmware_type(&self) -> Result<FirmwareKind, ProviderError>;

    fn os_version(&self) -> Result<OsVersionInfo, ProviderError>;

    fn last_update_date(&self) -> Result<Option<DateYmd>, ProviderError>;

    fn read_hosts_file(&self) -> Result<Option<String>, ProviderError>;

    fn system32_dir(&self) -> Result<PathBuf, ProviderError>;

    fn is_user_writable_dir(&self, path: &Path) -> Result<bool, ProviderError>;

    fn today(&self) -> DateYmd {
        DateYmd::today_utc()
    }
}
