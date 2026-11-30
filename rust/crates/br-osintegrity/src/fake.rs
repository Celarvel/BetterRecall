// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! In-memory fake [`SystemProvider`] for deterministic unit and integration tests.
//!
//! Always compiled and publicly exported so downstream crates (`br-agent`, `br-cli`, `br-ui`) can
//! test OS Integrity wiring without requiring a separate Cargo feature flag.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::model::DateYmd;
use crate::provider::{
    DefenderStatus, FirewallProfiles, FirmwareKind, LocalAccount, OsVersionInfo, ProviderError,
    ScheduledTaskEntry, ServiceEntry, SigState, SystemProvider, WmiConsumer,
};

#[derive(Debug, Clone)]
enum RegVal {
    Str(String),
    MultiStr(Vec<String>),
    Dword(u32),
}

/// Configurable fake [`SystemProvider`] with a fluent builder API.
#[derive(Debug, Clone)]
pub struct FakeProvider {
    system32: PathBuf,
    today: DateYmd,
    reg_keys: BTreeSet<String>,
    reg_values: BTreeMap<(String, String), RegVal>,
    reg_errors: BTreeMap<String, ProviderError>,
    files: BTreeMap<String, (SigState, Option<String>)>,
    file_errors: BTreeMap<String, ProviderError>,
    user_writable_dirs: BTreeSet<String>,
    accounts: Result<Vec<LocalAccount>, ProviderError>,
    services: Result<Vec<ServiceEntry>, ProviderError>,
    tasks: Result<Vec<ScheduledTaskEntry>, ProviderError>,
    wmi_consumers: Result<Vec<WmiConsumer>, ProviderError>,
    defender: Result<Option<DefenderStatus>, ProviderError>,
    firewall: Result<FirewallProfiles, ProviderError>,
    firmware: Result<FirmwareKind, ProviderError>,
    os_version: Result<OsVersionInfo, ProviderError>,
    last_update: Result<Option<DateYmd>, ProviderError>,
    hosts: Result<Option<String>, ProviderError>,
    per_read_delay: Option<Duration>,
}

fn norm_key(k: &str) -> String {
    k.trim().trim_matches('\\').to_ascii_lowercase()
}

fn norm_path(p: &Path) -> String {
    p.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

impl Default for FakeProvider {
    fn default() -> Self {
        Self::clean()
    }
}

impl FakeProvider {
    /// Returns a clean, up-to-date Windows 11 system where every OS Integrity check passes with
    /// zero findings.
    pub fn clean() -> Self {
        let mut p = Self {
            system32: PathBuf::from(r"C:\Windows\System32"),
            today: DateYmd::new(2026, 6, 15),
            reg_keys: BTreeSet::new(),
            reg_values: BTreeMap::new(),
            reg_errors: BTreeMap::new(),
            files: BTreeMap::new(),
            file_errors: BTreeMap::new(),
            user_writable_dirs: BTreeSet::new(),
            accounts: Ok(vec![
                LocalAccount {
                    name: "Administrator".to_string(),
                    rid: 500,
                    enabled: false,
                    password_not_required: true,
                    is_admin: true,
                },
                LocalAccount {
                    name: "Guest".to_string(),
                    rid: 501,
                    enabled: false,
                    password_not_required: true,
                    is_admin: false,
                },
                LocalAccount {
                    name: "Alice".to_string(),
                    rid: 1001,
                    enabled: true,
                    password_not_required: false,
                    is_admin: true,
                },
            ]),
            services: Ok(vec![ServiceEntry {
                name: "EventLog".to_string(),
                image_path: r"C:\Windows\System32\svchost.exe -k LocalServiceNetworkRestricted"
                    .to_string(),
                account: "LocalSystem".to_string(),
                start_type: Some(2),
                service_type: Some(0x20),
            }]),
            tasks: Ok(vec![ScheduledTaskEntry {
                path: r"\Microsoft\Windows\Defrag\ScheduledDefrag".to_string(),
                principal: r"NT AUTHORITY\SYSTEM".to_string(),
                command: r"C:\Windows\System32\defrag.exe".to_string(),
                arguments: "-c -h -o -$".to_string(),
                enabled: true,
            }]),
            wmi_consumers: Ok(Vec::new()),
            defender: Ok(Some(DefenderStatus {
                is_active_av: true,
                real_time_protection_enabled: Some(true),
                tamper_protection_enabled: Some(true),
            })),
            firewall: Ok(FirewallProfiles {
                domain: true,
                private: true,
                public: true,
            }),
            firmware: Ok(FirmwareKind::Uefi),
            os_version: Ok(OsVersionInfo {
                build: 26200,
                ubr: Some(1234),
                edition_id: "Professional".to_string(),
                display_version: "25H2".to_string(),
                product_name: "Windows 11 Pro".to_string(),
                is_server: false,
            }),
            last_update: Ok(Some(DateYmd::new(2026, 6, 1))),
            hosts: Ok(Some(
                "# Copyright (c) Microsoft Corp.\n127.0.0.1 localhost\n".to_string(),
            )),
            per_read_delay: None,
        };

        // Accessibility binaries: all 7 Microsoft-signed with matching OriginalFilename.
        for exe in [
            "sethc.exe",
            "utilman.exe",
            "osk.exe",
            "magnify.exe",
            "narrator.exe",
            "displayswitch.exe",
            "atbroker.exe",
        ] {
            let full = p.system32.join(exe);
            p = p.with_file(&full, SigState::MicrosoftSigned, Some(exe));
        }

        // Winlogon defaults.
        p = p
            .with_reg_string(
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon",
                "Shell",
                "explorer.exe",
            )
            .with_reg_string(
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon",
                "Userinit",
                r"C:\Windows\system32\userinit.exe,",
            );

        // AppInit_DLLs off.
        p = p
            .with_reg_string(
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows",
                "AppInit_DLLs",
                "",
            )
            .with_reg_dword(
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows",
                "LoadAppInit_DLLs",
                0,
            );

        // LSA packages (stock Microsoft-signed entries).
        p = p
            .with_reg_multi_string(
                r"SYSTEM\CurrentControlSet\Control\Lsa",
                "Security Packages",
                &["kerberos", "msv1_0", "schannel"],
            )
            .with_reg_multi_string(
                r"SYSTEM\CurrentControlSet\Control\Lsa",
                "Authentication Packages",
                &["msv1_0"],
            )
            .with_reg_multi_string(
                r"SYSTEM\CurrentControlSet\Control\Lsa",
                "Notification Packages",
                &["scecli"],
            )
            .with_reg_dword(r"SYSTEM\CurrentControlSet\Control\Lsa", "RunAsPPL", 1);

        for dll in ["kerberos.dll", "msv1_0.dll", "schannel.dll", "scecli.dll"] {
            let full = p.system32.join(dll);
            p = p.with_file(&full, SigState::MicrosoftSigned, Some(dll));
        }

        // NetSh helper and Print Monitor (stock MS-signed).
        p = p
            .with_reg_string(r"SOFTWARE\Microsoft\NetSh", "ifmon", "ifmon.dll")
            .with_file(
                PathBuf::from(r"C:\Windows\System32\ifmon.dll"),
                SigState::MicrosoftSigned,
                Some("ifmon.dll"),
            )
            .with_reg_string(
                r"SYSTEM\CurrentControlSet\Control\Print\Monitors\Local Port",
                "Driver",
                "localspl.dll",
            )
            .with_file(
                PathBuf::from(r"C:\Windows\System32\localspl.dll"),
                SigState::MicrosoftSigned,
                Some("localspl.dll"),
            );

        // UAC on, WDigest off, RDP off, SMB1 off, Secure Boot on.
        p = p
            .with_reg_dword(
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System",
                "EnableLUA",
                1,
            )
            .with_reg_dword(
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System",
                "ConsentPromptBehaviorAdmin",
                5,
            )
            .with_reg_dword(
                r"SYSTEM\CurrentControlSet\Control\SecurityProviders\WDigest",
                "UseLogonCredential",
                0,
            )
            .with_reg_dword(
                r"SYSTEM\CurrentControlSet\Control\Terminal Server",
                "fDenyTSConnections",
                1,
            )
            .with_reg_dword(
                r"SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp",
                "UserAuthentication",
                1,
            )
            .with_reg_dword(
                r"SYSTEM\CurrentControlSet\Services\LanmanServer\Parameters",
                "SMB1",
                0,
            )
            .with_reg_dword(
                r"SYSTEM\CurrentControlSet\Control\SecureBoot\State",
                "UEFISecureBootEnabled",
                1,
            );

        // Typical user-writable folders.
        p = p
            .with_user_writable_dir(r"C:\Users\Public")
            .with_user_writable_dir(r"C:\Users\Alice\AppData\Local\Temp")
            .with_user_writable_dir(r"C:\Temp");

        p
    }

    fn ensure_key_ancestors(&mut self, subkey: &str) {
        let norm = norm_key(subkey);
        let mut acc = String::new();
        for part in norm.split('\\') {
            if part.is_empty() {
                continue;
            }
            if !acc.is_empty() {
                acc.push('\\');
            }
            acc.push_str(part);
            self.reg_keys.insert(acc.clone());
        }
    }

    /// Sets the synthetic UTC date returned by [`SystemProvider::today`].
    pub fn with_today(mut self, today: DateYmd) -> Self {
        self.today = today;
        self
    }

    /// Sets a synthetic registry string value (`REG_SZ`).
    pub fn with_reg_string(mut self, subkey: &str, name: &str, value: &str) -> Self {
        self.ensure_key_ancestors(subkey);
        self.reg_values.insert(
            (norm_key(subkey), name.to_ascii_lowercase()),
            RegVal::Str(value.to_string()),
        );
        self
    }

    /// Sets a synthetic registry multi-string value (`REG_MULTI_SZ`).
    pub fn with_reg_multi_string(mut self, subkey: &str, name: &str, values: &[&str]) -> Self {
        self.ensure_key_ancestors(subkey);
        self.reg_values.insert(
            (norm_key(subkey), name.to_ascii_lowercase()),
            RegVal::MultiStr(values.iter().map(|s| (*s).to_string()).collect()),
        );
        self
    }

    /// Sets a synthetic registry DWORD value (`REG_DWORD`).
    pub fn with_reg_dword(mut self, subkey: &str, name: &str, value: u32) -> Self {
        self.ensure_key_ancestors(subkey);
        self.reg_values.insert(
            (norm_key(subkey), name.to_ascii_lowercase()),
            RegVal::Dword(value),
        );
        self
    }

    /// Removes a synthetic registry value.
    pub fn without_reg_value(mut self, subkey: &str, name: &str) -> Self {
        self.reg_values
            .remove(&(norm_key(subkey), name.to_ascii_lowercase()));
        self
    }

    /// Forces any registry read against `subkey` to return `err`.
    pub fn with_reg_error(mut self, subkey: &str, err: ProviderError) -> Self {
        self.reg_errors.insert(norm_key(subkey), err);
        self
    }

    /// Sets signature state and optional `OriginalFilename` for `path`.
    pub fn with_file(
        mut self,
        path: impl AsRef<Path>,
        sig: SigState,
        original_filename: Option<&str>,
    ) -> Self {
        self.files.insert(
            norm_path(path.as_ref()),
            (sig, original_filename.map(str::to_string)),
        );
        self
    }

    /// Marks `path` as missing on disk.
    pub fn without_file(mut self, path: impl AsRef<Path>) -> Self {
        self.files.remove(&norm_path(path.as_ref()));
        self
    }

    /// Forces file/signature reads for `path` to fail with `err`.
    pub fn with_file_error(mut self, path: impl AsRef<Path>, err: ProviderError) -> Self {
        self.file_errors.insert(norm_path(path.as_ref()), err);
        self
    }

    /// Marks `dir` (and any subdirectory under it) as user-writable.
    pub fn with_user_writable_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.user_writable_dirs.insert(norm_path(dir.as_ref()));
        self
    }

    /// Replaces the local accounts result.
    pub fn with_accounts(mut self, accounts: Result<Vec<LocalAccount>, ProviderError>) -> Self {
        self.accounts = accounts;
        self
    }

    /// Replaces the services result.
    pub fn with_services(mut self, services: Result<Vec<ServiceEntry>, ProviderError>) -> Self {
        self.services = services;
        self
    }

    /// Replaces the scheduled tasks result.
    pub fn with_tasks(mut self, tasks: Result<Vec<ScheduledTaskEntry>, ProviderError>) -> Self {
        self.tasks = tasks;
        self
    }

    /// Replaces the WMI `CommandLineEventConsumer` result.
    pub fn with_wmi_consumers(
        mut self,
        consumers: Result<Vec<WmiConsumer>, ProviderError>,
    ) -> Self {
        self.wmi_consumers = consumers;
        self
    }

    /// Replaces the Defender status result.
    pub fn with_defender(mut self, defender: Result<Option<DefenderStatus>, ProviderError>) -> Self {
        self.defender = defender;
        self
    }

    /// Replaces the Firewall profiles result.
    pub fn with_firewall(mut self, firewall: Result<FirewallProfiles, ProviderError>) -> Self {
        self.firewall = firewall;
        self
    }

    /// Replaces the firmware type result.
    pub fn with_firmware(mut self, firmware: Result<FirmwareKind, ProviderError>) -> Self {
        self.firmware = firmware;
        self
    }

    /// Replaces the OS version result.
    pub fn with_os_version(mut self, info: Result<OsVersionInfo, ProviderError>) -> Self {
        self.os_version = info;
        self
    }

    /// Replaces the last Windows Update date result.
    pub fn with_last_update(mut self, date: Result<Option<DateYmd>, ProviderError>) -> Self {
        self.last_update = date;
        self
    }

    /// Replaces the hosts file content result.
    pub fn with_hosts(mut self, hosts: Result<Option<String>, ProviderError>) -> Self {
        self.hosts = hosts;
        self
    }

    /// Sleeps `delay` on each provider read so tests can deterministically exercise time budgets.
    pub fn with_per_read_delay(mut self, delay: Duration) -> Self {
        self.per_read_delay = Some(delay);
        self
    }

    fn maybe_sleep(&self) {
        if let Some(d) = self.per_read_delay {
            std::thread::sleep(d);
        }
    }
}

impl SystemProvider for FakeProvider {
    fn reg_read_string(&self, subkey: &str, value: &str) -> Result<Option<String>, ProviderError> {
        self.maybe_sleep();
        let k = norm_key(subkey);
        if let Some(err) = self.reg_errors.get(&k) {
            return Err(err.clone());
        }
        match self.reg_values.get(&(k, value.to_ascii_lowercase())) {
            Some(RegVal::Str(s)) => Ok(Some(s.clone())),
            _ => Ok(None),
        }
    }

    fn reg_read_multi_string(
        &self,
        subkey: &str,
        value: &str,
    ) -> Result<Option<Vec<String>>, ProviderError> {
        self.maybe_sleep();
        let k = norm_key(subkey);
        if let Some(err) = self.reg_errors.get(&k) {
            return Err(err.clone());
        }
        match self.reg_values.get(&(k, value.to_ascii_lowercase())) {
            Some(RegVal::MultiStr(v)) => Ok(Some(v.clone())),
            Some(RegVal::Str(s)) => Ok(Some(if s.is_empty() { Vec::new() } else { vec![s.clone()] })),
            _ => Ok(None),
        }
    }

    fn reg_read_dword(&self, subkey: &str, value: &str) -> Result<Option<u32>, ProviderError> {
        self.maybe_sleep();
        let k = norm_key(subkey);
        if let Some(err) = self.reg_errors.get(&k) {
            return Err(err.clone());
        }
        match self.reg_values.get(&(k, value.to_ascii_lowercase())) {
            Some(RegVal::Dword(v)) => Ok(Some(*v)),
            _ => Ok(None),
        }
    }

    fn reg_enum_subkeys(&self, subkey: &str) -> Result<Option<Vec<String>>, ProviderError> {
        self.maybe_sleep();
        let k = norm_key(subkey);
        if let Some(err) = self.reg_errors.get(&k) {
            return Err(err.clone());
        }
        if !self.reg_keys.contains(&k) {
            return Ok(None);
        }
        let prefix = format!("{k}\\");
        let mut children = BTreeSet::new();
        for key in &self.reg_keys {
            if let Some(rest) = key.strip_prefix(&prefix)
                && let Some(first) = rest.split('\\').next()
                && !first.is_empty()
            {
                children.insert(first.to_string());
            }
        }
        Ok(Some(children.into_iter().collect()))
    }

    fn reg_enum_values(&self, subkey: &str) -> Result<Option<Vec<(String, String)>>, ProviderError> {
        self.maybe_sleep();
        let k = norm_key(subkey);
        if let Some(err) = self.reg_errors.get(&k) {
            return Err(err.clone());
        }
        if !self.reg_keys.contains(&k) {
            return Ok(None);
        }
        let mut out = Vec::new();
        for ((key, name), val) in &self.reg_values {
            if key == &k
                && let RegVal::Str(s) = val
            {
                out.push((name.clone(), s.clone()));
            }
        }
        Ok(Some(out))
    }

    fn file_exists(&self, path: &Path) -> Result<bool, ProviderError> {
        self.maybe_sleep();
        let p = norm_path(path);
        if let Some(err) = self.file_errors.get(&p) {
            return Err(err.clone());
        }
        Ok(self
            .files
            .get(&p)
            .is_some_and(|(sig, _)| *sig != SigState::Missing))
    }

    fn is_microsoft_signed(&self, path: &Path) -> Result<SigState, ProviderError> {
        self.maybe_sleep();
        let p = norm_path(path);
        if let Some(err) = self.file_errors.get(&p) {
            return Err(err.clone());
        }
        Ok(self
            .files
            .get(&p)
            .map(|(sig, _)| sig.clone())
            .unwrap_or(SigState::Missing))
    }

    fn original_filename(&self, path: &Path) -> Result<Option<String>, ProviderError> {
        self.maybe_sleep();
        let p = norm_path(path);
        if let Some(err) = self.file_errors.get(&p) {
            return Err(err.clone());
        }
        Ok(self.files.get(&p).and_then(|(_, orig)| orig.clone()))
    }

    fn local_accounts(&self) -> Result<Vec<LocalAccount>, ProviderError> {
        self.maybe_sleep();
        self.accounts.clone()
    }

    fn services(&self) -> Result<Vec<ServiceEntry>, ProviderError> {
        self.maybe_sleep();
        self.services.clone()
    }

    fn system_scheduled_tasks(&self) -> Result<Vec<ScheduledTaskEntry>, ProviderError> {
        self.maybe_sleep();
        self.tasks.clone()
    }

    fn wmi_command_line_consumers(&self) -> Result<Vec<WmiConsumer>, ProviderError> {
        self.maybe_sleep();
        self.wmi_consumers.clone()
    }

    fn defender_status(&self) -> Result<Option<DefenderStatus>, ProviderError> {
        self.maybe_sleep();
        self.defender.clone()
    }

    fn firewall_profiles(&self) -> Result<FirewallProfiles, ProviderError> {
        self.maybe_sleep();
        self.firewall.clone()
    }

    fn firmware_type(&self) -> Result<FirmwareKind, ProviderError> {
        self.maybe_sleep();
        self.firmware.clone()
    }

    fn os_version(&self) -> Result<OsVersionInfo, ProviderError> {
        self.maybe_sleep();
        self.os_version.clone()
    }

    fn last_update_date(&self) -> Result<Option<DateYmd>, ProviderError> {
        self.maybe_sleep();
        self.last_update.clone()
    }

    fn read_hosts_file(&self) -> Result<Option<String>, ProviderError> {
        self.maybe_sleep();
        self.hosts.clone()
    }

    fn system32_dir(&self) -> Result<PathBuf, ProviderError> {
        self.maybe_sleep();
        Ok(self.system32.clone())
    }

    fn is_user_writable_dir(&self, path: &Path) -> Result<bool, ProviderError> {
        self.maybe_sleep();
        let target = norm_path(path);
        Ok(self.user_writable_dirs.iter().any(|dir| {
            target == *dir || target.starts_with(&format!("{dir}\\"))
        }))
    }

    fn today(&self) -> DateYmd {
        self.today
    }
}
