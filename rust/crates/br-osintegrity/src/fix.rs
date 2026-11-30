// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! OS Integrity fixes for the elevated helper (`betterrecall os-fix`): plan, apply with an undo
//! log, and undo.
//!
//! Only the elevated helper uses this module; the checks stay read-only. Every change goes through
//! [`SystemWriter`], so tests run on [`FakeWriter`]. Before each change the old state is appended to
//! `<backup>\undo.json` (written to a temp file, flushed, then renamed) and the log's SHA-256 is
//! sealed under `HKLM\SOFTWARE\BetterRecall\OsIntegrity\Undo`, which a normal user cannot write, so
//! a log edited after the fix is refused by [`undo`].

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::checks::run_check;
use crate::model::{CheckId, Finding, FixId, FixTarget, Outcome, format_utc_timestamp};
use crate::provider::SystemProvider;

pub use crate::fix_win::{WindowsWriter, process_is_elevated};

/// Undo log file inside a backup folder.
pub const UNDO_FILE: &str = "undo.json";
/// Per-plan outcome file inside a backup folder.
pub const RESULT_FILE: &str = "result.json";
/// Undo outcome file inside a backup folder.
pub const UNDO_RESULT_FILE: &str = "undo-result.json";
/// Suffix added to a backup folder once its undo has been replayed.
pub const UNDONE_SUFFIX: &str = "-undone";
/// Admin-only registry key holding the SHA-256 of each backup folder's undo log.
pub const SEAL_KEY: &str = r"SOFTWARE\BetterRecall\OsIntegrity\Undo";
/// Description of the System Restore point created before a fix.
pub const RESTORE_POINT_DESCRIPTION: &str = "BetterRecall OS Integrity fix";

const UNDO_TMP_FILE: &str = "undo.json.tmp";

/// A registry value as stored (64-bit view).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type", content = "value")]
pub enum RegData {
    Sz(String),
    ExpandSz(String),
    MultiSz(Vec<String>),
    Dword(u32),
    /// Any other value type, kept as raw bytes so Undo restores it exactly.
    Raw {
        #[serde(rename = "regType")]
        reg_type: u32,
        bytes: Vec<u8>,
    },
}

impl fmt::Display for RegData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sz(s) | Self::ExpandSz(s) => write!(f, "\"{s}\""),
            Self::MultiSz(v) => write!(f, "[{}]", v.join(", ")),
            Self::Dword(d) => write!(f, "{d}"),
            Self::Raw { reg_type, bytes } => write!(f, "type {reg_type}, {} bytes", bytes.len()),
        }
    }
}

/// One system change. Registry keys are under `HKLM`, 64-bit view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "op")]
pub enum Op {
    SetValue {
        key: String,
        name: String,
        data: RegData,
    },
    DeleteValue {
        key: String,
        name: String,
    },
    /// Removes one entry from a `REG_MULTI_SZ` list (read at apply time, so several fixes on the
    /// same list compose).
    RemoveMultiSzEntry {
        key: String,
        name: String,
        entry: String,
    },
    /// Runs a program; `undo_argv` is its inverse, `None` when the step cannot be undone.
    Run {
        argv: Vec<String>,
        #[serde(rename = "undoArgv")]
        undo_argv: Option<Vec<String>>,
    },
    /// Rewrites the hosts file without the `host` mapping to `ip` (read at apply time; the
    /// original file is copied into the backup folder first).
    RemoveHostsEntry {
        path: PathBuf,
        host: String,
        ip: String,
    },
}

/// What will change for one finding; `summary` is shown in the confirm dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedFix {
    pub check: CheckId,
    pub fingerprint: String,
    pub fix: FixId,
    pub summary: Vec<String>,
    pub restart_needed: bool,
    pub ops: Vec<Op>,
}

/// Outcome of one planned fix (written to `result.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanResult {
    pub check: CheckId,
    pub fingerprint: String,
    pub fix: FixId,
    pub summary: Vec<String>,
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub restart_needed: bool,
}

/// Outcome of [`apply`] (written to `result.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FixReport {
    /// `created`, `not needed`, or `not created: <why>`.
    pub restore_point: String,
    pub plans: Vec<PlanResult>,
}

impl FixReport {
    /// True when every plan was applied.
    pub fn all_applied(&self) -> bool {
        self.plans.iter().all(|p| p.applied)
    }

    /// True when an applied plan needs a restart to take effect.
    pub fn restart_needed(&self) -> bool {
        self.plans.iter().any(|p| p.applied && p.restart_needed)
    }
}

/// Old state saved before one change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum UndoStep {
    /// Registry value before the change; `None` = it did not exist.
    RegValue {
        key: String,
        name: String,
        old: Option<RegData>,
    },
    /// Inverse command.
    Command { argv: Vec<String> },
    /// A step with no inverse (for example `sfc /scanfile`).
    NoUndo { what: String },
    /// Original file copied into the backup folder as `copy` (plain file name) with its SHA-256.
    FileCopy {
        path: PathBuf,
        copy: String,
        sha256: String,
    },
}

/// One undo log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoEntry {
    pub check: CheckId,
    pub fingerprint: String,
    pub step: UndoStep,
}

/// `undo.json`: entries in the order the changes were made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoLog {
    pub version: u32,
    pub created: String,
    pub entries: Vec<UndoEntry>,
}

/// One replayed undo step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoStepResult {
    pub check: CheckId,
    pub what: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Outcome of [`undo`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoReport {
    pub steps: Vec<UndoStepResult>,
    /// New folder path after the rename to `<name>-undone`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renamed_to: Option<PathBuf>,
    /// Why the undo could not run or finish (log missing, tampered, rename failed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl UndoReport {
    /// True when every step was restored and the folder was renamed.
    pub fn ok(&self) -> bool {
        self.error.is_none() && self.steps.iter().all(|s| s.ok)
    }
}

/// Writes system state for the elevated helper. Registry access is `HKLM`, 64-bit view.
pub trait SystemWriter {
    /// Reads a value; `Ok(None)` when the key or value does not exist.
    fn reg_get(&self, key: &str, name: &str) -> Result<Option<RegData>, String>;
    /// Writes a value (creating the key when missing).
    fn reg_set(&self, key: &str, name: &str, data: &RegData) -> Result<(), String>;
    /// Deletes a value; a missing key or value is success.
    fn reg_delete(&self, key: &str, name: &str) -> Result<(), String>;
    /// Runs `argv[0]` with the remaining arguments and returns its exit code.
    fn run(&self, argv: &[String]) -> Result<i32, String>;
    /// Reads a file; `Ok(None)` when it does not exist.
    fn read_file(&self, path: &Path) -> Result<Option<Vec<u8>>, String>;
    /// Replaces a file's contents.
    fn write_file(&self, path: &Path, contents: &[u8]) -> Result<(), String>;
    /// Starts a System Restore point and returns its sequence number.
    fn begin_restore_point(&self, description: &str) -> Result<i64, String>;
    /// Closes the restore point started by [`SystemWriter::begin_restore_point`].
    fn end_restore_point(&self, sequence: i64) -> Result<(), String>;
}

// ---- Plan ----

/// Re-runs the checks named in `wanted` and plans a fix for each finding whose fingerprint is
/// wanted and that has an automatic fix. A finding whose value changed since (fingerprint no
/// longer present) is not planned.
pub fn plan(provider: &dyn SystemProvider, wanted: &[(CheckId, String)]) -> Vec<PlannedFix> {
    let sys32 = provider.system32_dir().ok();
    let mut checks: Vec<CheckId> = Vec::new();
    for (c, _) in wanted {
        if !checks.contains(c) {
            checks.push(*c);
        }
    }
    let mut out: Vec<PlannedFix> = Vec::new();
    for check in checks {
        let Outcome::Findings(findings) = run_check(check, provider).outcome else {
            continue;
        };
        for (_, fp) in wanted.iter().filter(|(c, _)| *c == check) {
            if out
                .iter()
                .any(|p| p.check == check && p.fingerprint.eq_ignore_ascii_case(fp))
            {
                continue;
            }
            let Some(f) = findings
                .iter()
                .find(|f| f.value_fingerprint.eq_ignore_ascii_case(fp))
            else {
                continue;
            };
            if let Some(p) = plan_finding(f, sys32.as_deref()) {
                out.push(p);
            }
        }
    }
    out
}

fn tool(sys32: &Path, exe: &str) -> String {
    sys32.join(exe).to_string_lossy().into_owned()
}

fn set_value(key: &str, name: &str, data: RegData) -> Op {
    Op::SetValue {
        key: key.to_string(),
        name: name.to_string(),
        data,
    }
}

fn delete_value(key: &str, name: &str) -> Op {
    Op::DeleteValue {
        key: key.to_string(),
        name: name.to_string(),
    }
}

/// Builds the ops for one finding from its [`FixTarget`]; `None` when it has no automatic fix.
pub fn plan_finding(f: &Finding, sys32: Option<&Path>) -> Option<PlannedFix> {
    let fix = f.fix?;
    let target = f.target.as_ref()?;
    let mut restart_needed = false;
    let (ops, summary) = match (fix, target) {
        (FixId::RepairAccessibilityBinary, FixTarget::File { path }) => (
            vec![Op::Run {
                argv: vec![tool(sys32?, "sfc.exe"), format!("/scanfile={path}")],
                undo_argv: None,
            }],
            vec![format!(
                "Repair {path} from Windows' own copy (sfc /scanfile). This step cannot be undone."
            )],
        ),
        (FixId::RemoveIfeoValue, FixTarget::RegValue { key, name }) => (
            vec![delete_value(key, name)],
            vec![format!(r"Delete HKLM\{key}\{name}")],
        ),
        (FixId::RestoreWinlogon, FixTarget::RegValue { key, name }) => {
            if name.eq_ignore_ascii_case("Shell") {
                (
                    vec![set_value(
                        key,
                        name,
                        RegData::Sz("explorer.exe".to_string()),
                    )],
                    vec![format!(
                        r"Set HKLM\{key} {name} to explorer.exe (applies at next sign-in)"
                    )],
                )
            } else if name.eq_ignore_ascii_case("Userinit") {
                let value = format!(r"{}\userinit.exe,", sys32?.display());
                (
                    vec![set_value(key, name, RegData::Sz(value.clone()))],
                    vec![format!(
                        r"Set HKLM\{key} {name} to {value} (applies at next sign-in)"
                    )],
                )
            } else {
                (
                    vec![delete_value(key, name)],
                    vec![format!(r"Delete HKLM\{key}\{name}")],
                )
            }
        }
        (FixId::DisableAppInitDlls, FixTarget::RegValue { key, name }) => {
            if name.eq_ignore_ascii_case("AppInit_DLLs") {
                (
                    vec![
                        set_value(key, "AppInit_DLLs", RegData::Sz(String::new())),
                        set_value(key, "LoadAppInit_DLLs", RegData::Dword(0)),
                    ],
                    vec![
                        format!(r"Clear HKLM\{key} AppInit_DLLs"),
                        format!(r"Set HKLM\{key} LoadAppInit_DLLs to 0"),
                    ],
                )
            } else {
                (
                    vec![delete_value(key, name)],
                    vec![format!(r"Delete HKLM\{key}\{name}")],
                )
            }
        }
        (FixId::RemoveUnsignedLsaPackage, FixTarget::MultiSzEntry { key, name, entry }) => {
            restart_needed = true;
            (
                vec![Op::RemoveMultiSzEntry {
                    key: key.clone(),
                    name: name.clone(),
                    entry: entry.clone(),
                }],
                vec![format!(
                    "Remove '{}' from HKLM\\{key} {name} (takes effect after a restart)",
                    entry.trim()
                )],
            )
        }
        (FixId::DisableSuspiciousService, FixTarget::Service { name }) => {
            restart_needed = true;
            let key = format!(r"SYSTEM\CurrentControlSet\Services\{name}");
            (
                vec![set_value(&key, "Start", RegData::Dword(4))],
                vec![format!(
                    "Disable service '{name}' (Start = 4; not deleted; a running copy stops at the next restart)"
                )],
            )
        }
        (FixId::DisableSuspiciousTask, FixTarget::Task { path }) => {
            let exe = tool(sys32?, "schtasks.exe");
            (
                vec![Op::Run {
                    argv: vec![
                        exe.clone(),
                        "/Change".to_string(),
                        "/TN".to_string(),
                        path.clone(),
                        "/Disable".to_string(),
                    ],
                    undo_argv: Some(vec![
                        exe,
                        "/Change".to_string(),
                        "/TN".to_string(),
                        path.clone(),
                        "/Enable".to_string(),
                    ]),
                }],
                vec![format!("Disable scheduled task {path} (not deleted)")],
            )
        }
        (FixId::DisableBuiltinAccount, FixTarget::Account { name }) => {
            let exe = tool(sys32?, "net.exe");
            (
                vec![Op::Run {
                    argv: vec![
                        exe.clone(),
                        "user".to_string(),
                        name.clone(),
                        "/active:no".to_string(),
                    ],
                    undo_argv: Some(vec![
                        exe,
                        "user".to_string(),
                        name.clone(),
                        "/active:yes".to_string(),
                    ]),
                }],
                vec![format!("Disable the local account '{name}'")],
            )
        }
        (FixId::EnableUac, FixTarget::RegValue { key, name }) => {
            if name.eq_ignore_ascii_case("EnableLUA") {
                restart_needed = true;
                (
                    vec![set_value(key, name, RegData::Dword(1))],
                    vec![format!(
                        r"Set HKLM\{key} {name} to 1 (turns UAC on; needs a restart)"
                    )],
                )
            } else if name.eq_ignore_ascii_case("ConsentPromptBehaviorAdmin") {
                (
                    vec![set_value(key, name, RegData::Dword(5))],
                    vec![format!(
                        r"Set HKLM\{key} {name} to 5 (ask for consent, the Windows default)"
                    )],
                )
            } else {
                return None;
            }
        }
        (FixId::DisableWdigest, FixTarget::RegValue { key, name }) => (
            vec![set_value(key, name, RegData::Dword(0))],
            vec![format!(r"Set HKLM\{key} {name} to 0")],
        ),
        (FixId::EnableFirewallProfile, FixTarget::FirewallProfile { profile }) => {
            let p = profile.to_ascii_lowercase();
            if !matches!(p.as_str(), "domain" | "private" | "public") {
                return None;
            }
            let exe = tool(sys32?, "netsh.exe");
            let argv = |state: &str| {
                vec![
                    exe.clone(),
                    "advfirewall".to_string(),
                    "set".to_string(),
                    format!("{p}profile"),
                    "state".to_string(),
                    state.to_string(),
                ]
            };
            (
                vec![Op::Run {
                    argv: argv("on"),
                    undo_argv: Some(argv("off")),
                }],
                vec![format!("Turn the Windows Firewall {p} profile on")],
            )
        }
        (FixId::RequireRdpNla, FixTarget::RegValue { key, name }) => (
            vec![set_value(key, name, RegData::Dword(1))],
            vec![format!(
                r"Set HKLM\{key} {name} to 1 (Remote Desktop requires Network Level Authentication)"
            )],
        ),
        (FixId::DisableSmb1, FixTarget::RegValue { key, name }) => {
            if !name.eq_ignore_ascii_case("SMB1") {
                return None;
            }
            restart_needed = true;
            (
                vec![set_value(key, name, RegData::Dword(0))],
                vec![format!(
                    r"Set HKLM\{key} {name} to 0 (turns the SMB1 server off after a restart)"
                )],
            )
        }
        (FixId::CleanHostsEntries, FixTarget::HostsEntry { host, ip }) => {
            let path = sys32?.join("drivers").join("etc").join("hosts");
            (
                vec![Op::RemoveHostsEntry {
                    path: path.clone(),
                    host: host.clone(),
                    ip: ip.clone(),
                }],
                vec![format!(
                    "Remove the hosts entry {ip} {host} from {} (a copy of the file is kept)",
                    path.display()
                )],
            )
        }
        _ => return None,
    };
    Some(PlannedFix {
        check: f.check,
        fingerprint: f.value_fingerprint.clone(),
        fix,
        summary,
        restart_needed,
        ops,
    })
}

// ---- Hosts ----

/// Returns the hosts file without the `host` → `ip` mapping. A line that maps other hosts too
/// keeps them; a line left without hosts is dropped. Every other line is kept byte for byte.
pub fn remove_hosts_entry(text: &[u8], host: &str, ip: &str) -> Vec<u8> {
    let want_host = host.trim_end_matches('.').to_ascii_lowercase();
    let mut out = Vec::with_capacity(text.len());
    for raw in text.split_inclusive(|&b| b == b'\n') {
        let (body, ending): (&[u8], &[u8]) = if raw.ends_with(b"\r\n") {
            (&raw[..raw.len() - 2], b"\r\n")
        } else if raw.ends_with(b"\n") {
            (&raw[..raw.len() - 1], b"\n")
        } else {
            (raw, b"")
        };
        let line = String::from_utf8_lossy(body);
        let (active, comment) = match line.find('#') {
            Some(i) => (&line[..i], Some(&line[i..])),
            None => (&line[..], None),
        };
        let mut tokens = active.split_whitespace();
        let Some(line_ip) = tokens.next() else {
            out.extend_from_slice(raw);
            continue;
        };
        if line_ip != ip {
            out.extend_from_slice(raw);
            continue;
        }
        let hosts: Vec<&str> = tokens.collect();
        let kept: Vec<&str> = hosts
            .iter()
            .copied()
            .filter(|h| h.trim_end_matches('.').to_ascii_lowercase() != want_host)
            .collect();
        if kept.len() == hosts.len() {
            out.extend_from_slice(raw);
            continue;
        }
        if kept.is_empty() {
            continue;
        }
        let mut rebuilt = format!("{line_ip} {}", kept.join(" "));
        if let Some(c) = comment {
            rebuilt.push(' ');
            rebuilt.push_str(c);
        }
        out.extend_from_slice(rebuilt.as_bytes());
        out.extend_from_slice(ending);
    }
    out
}

// ---- Backup folder names ----

/// `backup-YYYYMMDDTHHMMSSZ` for `time` (UTC).
pub fn backup_folder_name(time: SystemTime) -> String {
    // format_utc_timestamp gives YYYY-MM-DDTHH:MM:SSZ.
    let iso = format_utc_timestamp(time);
    let compact: String = iso.chars().filter(|c| *c != '-' && *c != ':').collect();
    format!("backup-{compact}")
}

/// True for `backup-YYYYMMDDTHHMMSSZ` (digits, `T`, `Z` in place).
pub fn is_backup_folder_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("backup-") else {
        return false;
    };
    let b = rest.as_bytes();
    b.len() == 16
        && b[..8].iter().all(u8::is_ascii_digit)
        && b[8] == b'T'
        && b[9..15].iter().all(u8::is_ascii_digit)
        && b[15] == b'Z'
}

/// Creates a new, empty backup folder under `<home>\os-integrity` named after `now` (one second
/// later per try when the name is taken). Refuses a folder that turns out to be a link.
pub fn create_backup_folder(home: &Path, now: SystemTime) -> std::io::Result<PathBuf> {
    let parent = home.join("os-integrity");
    fs::create_dir_all(&parent)?;
    let mut last_err = None;
    for i in 0..60u64 {
        let dir = parent.join(backup_folder_name(now + std::time::Duration::from_secs(i)));
        match fs::create_dir(&dir) {
            Ok(()) => {
                let meta = fs::symlink_metadata(&dir)?;
                if !meta.is_dir() || meta.file_type().is_symlink() {
                    return Err(std::io::Error::other("backup folder is a link"));
                }
                return Ok(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last_err = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("no free backup folder name")))
}

// ---- Apply ----

fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = fs::File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

fn folder_name(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl UndoLog {
    fn new() -> Self {
        Self {
            version: 1,
            created: format_utc_timestamp(SystemTime::now()),
            entries: Vec::new(),
        }
    }

    /// Writes `undo.json.tmp`, flushes it, seals its hash, then renames it over `undo.json`.
    fn save(&self, writer: &dyn SystemWriter, dir: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let tmp = dir.join(UNDO_TMP_FILE);
        write_synced(&tmp, &bytes).map_err(|e| e.to_string())?;
        writer.reg_set(
            SEAL_KEY,
            &folder_name(dir),
            &RegData::Sz(sha256_hex(&bytes)),
        )?;
        fs::rename(&tmp, dir.join(UNDO_FILE)).map_err(|e| e.to_string())
    }
}

struct Applier<'a> {
    writer: &'a dyn SystemWriter,
    dir: &'a Path,
    log: UndoLog,
}

impl Applier<'_> {
    /// Saves the old state before a change; the change must not happen when this fails.
    fn record(&mut self, plan: &PlannedFix, step: UndoStep) -> Result<(), String> {
        self.log.entries.push(UndoEntry {
            check: plan.check,
            fingerprint: plan.fingerprint.clone(),
            step,
        });
        if let Err(e) = self.log.save(self.writer, self.dir) {
            self.log.entries.pop();
            return Err(format!(
                "undo log could not be written ({e}); nothing changed"
            ));
        }
        Ok(())
    }

    fn apply_op(&mut self, plan: &PlannedFix, op: &Op) -> Result<(), String> {
        let w = self.writer;
        match op {
            Op::SetValue { key, name, data } => {
                let old = w.reg_get(key, name)?;
                if old.as_ref() == Some(data) {
                    return Ok(());
                }
                self.record(
                    plan,
                    UndoStep::RegValue {
                        key: key.clone(),
                        name: name.clone(),
                        old,
                    },
                )?;
                w.reg_set(key, name, data)
            }
            Op::DeleteValue { key, name } => {
                let Some(old) = w.reg_get(key, name)? else {
                    return Ok(());
                };
                self.record(
                    plan,
                    UndoStep::RegValue {
                        key: key.clone(),
                        name: name.clone(),
                        old: Some(old),
                    },
                )?;
                w.reg_delete(key, name)
            }
            Op::RemoveMultiSzEntry { key, name, entry } => {
                let old = w.reg_get(key, name)?;
                let list = match &old {
                    None => return Ok(()),
                    Some(RegData::MultiSz(v)) => v.clone(),
                    Some(_) => {
                        return Err(format!(r"HKLM\{key}\{name} is not a multi-string value"));
                    }
                };
                let want = norm_list_entry(entry);
                let new: Vec<String> = list
                    .iter()
                    .filter(|e| norm_list_entry(e) != want)
                    .cloned()
                    .collect();
                if new.len() == list.len() {
                    return Ok(());
                }
                self.record(
                    plan,
                    UndoStep::RegValue {
                        key: key.clone(),
                        name: name.clone(),
                        old,
                    },
                )?;
                w.reg_set(key, name, &RegData::MultiSz(new))
            }
            Op::Run { argv, undo_argv } => {
                if argv.is_empty() {
                    return Err("empty command".to_string());
                }
                let step = match undo_argv {
                    Some(u) => UndoStep::Command { argv: u.clone() },
                    None => UndoStep::NoUndo {
                        what: argv.join(" "),
                    },
                };
                self.record(plan, step)?;
                let code = w.run(argv)?;
                if code == 0 {
                    Ok(())
                } else {
                    Err(format!(
                        "{} exited with code {code}",
                        program_name(&argv[0])
                    ))
                }
            }
            Op::RemoveHostsEntry { path, host, ip } => {
                let Some(old) = w.read_file(path)? else {
                    return Ok(());
                };
                let new = remove_hosts_entry(&old, host, ip);
                if new == old {
                    return Ok(());
                }
                let copy = format!("hosts-{}.orig", self.log.entries.len());
                write_synced(&self.dir.join(&copy), &old)
                    .map_err(|e| format!("hosts copy could not be saved ({e}); nothing changed"))?;
                self.record(
                    plan,
                    UndoStep::FileCopy {
                        path: path.clone(),
                        copy,
                        sha256: sha256_hex(&old),
                    },
                )?;
                w.write_file(path, &new)
            }
        }
    }
}

fn norm_list_entry(s: &str) -> String {
    s.trim().trim_matches('"').trim().to_ascii_lowercase()
}

fn program_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    write_synced(path, &bytes)
}

/// Applies `plans`, saving the old state to `backup_dir\undo.json` before each change and the
/// per-plan outcome to `backup_dir\result.json`. A restore point is attempted first (failure is
/// recorded, never fatal). A failing op stops its own plan only; later plans still run.
pub fn apply(writer: &dyn SystemWriter, plans: &[PlannedFix], backup_dir: &Path) -> FixReport {
    let mut results: Vec<PlanResult> = plans
        .iter()
        .map(|p| PlanResult {
            check: p.check,
            fingerprint: p.fingerprint.clone(),
            fix: p.fix,
            summary: p.summary.clone(),
            applied: false,
            message: None,
            restart_needed: p.restart_needed,
        })
        .collect();

    if let Err(e) = fs::create_dir_all(backup_dir) {
        for r in &mut results {
            r.message = Some(format!(
                "backup folder could not be created ({e}); nothing changed"
            ));
        }
        return FixReport {
            restore_point: "not created: nothing changed".to_string(),
            plans: results,
        };
    }

    let (restore_point, sequence) = if plans.is_empty() {
        ("not needed".to_string(), None)
    } else {
        match writer.begin_restore_point(RESTORE_POINT_DESCRIPTION) {
            Ok(seq) => ("created".to_string(), Some(seq)),
            Err(e) => (format!("not created: {e}"), None),
        }
    };
    let mut report = FixReport {
        restore_point,
        plans: Vec::new(),
    };

    let mut applier = Applier {
        writer,
        dir: backup_dir,
        log: UndoLog::new(),
    };
    for (plan, res) in plans.iter().zip(results.iter_mut()) {
        let mut outcome = Ok(());
        for op in &plan.ops {
            outcome = applier.apply_op(plan, op);
            if outcome.is_err() {
                break;
            }
        }
        match outcome {
            Ok(()) => res.applied = true,
            Err(e) => res.message = Some(e),
        }
    }

    if let Some(seq) = sequence
        && let Err(e) = writer.end_restore_point(seq)
    {
        report.restore_point = format!("created, but closing it failed: {e}");
    }
    report.plans = results;
    let _ = write_json(&backup_dir.join(RESULT_FILE), &report);
    report
}

// ---- Undo ----

/// Reads and verifies the undo log against its admin-only seal.
fn read_sealed_log(writer: &dyn SystemWriter, dir: &Path) -> Result<UndoLog, String> {
    let seal = match writer.reg_get(SEAL_KEY, &folder_name(dir))? {
        Some(RegData::Sz(h)) => h,
        _ => return Err("no sealed undo record for this backup; refusing to undo".to_string()),
    };
    // A crash between sealing and the rename leaves the sealed log in undo.json.tmp.
    for file in [UNDO_FILE, UNDO_TMP_FILE] {
        let Ok(bytes) = fs::read(dir.join(file)) else {
            continue;
        };
        if sha256_hex(&bytes).eq_ignore_ascii_case(&seal) {
            return serde_json::from_slice(&bytes)
                .map_err(|e| format!("undo log is unreadable: {e}"));
        }
    }
    Err("undo log was changed after the fix; refusing to undo".to_string())
}

fn undo_step(
    writer: &dyn SystemWriter,
    dir: &Path,
    step: &UndoStep,
) -> (String, Result<(), String>) {
    match step {
        UndoStep::RegValue {
            key,
            name,
            old: Some(d),
        } => (
            format!(r"Restore HKLM\{key}\{name} to {d}"),
            writer.reg_set(key, name, d),
        ),
        UndoStep::RegValue {
            key,
            name,
            old: None,
        } => (
            format!(r"Delete HKLM\{key}\{name} (it did not exist before)"),
            writer.reg_delete(key, name),
        ),
        UndoStep::Command { argv } => {
            let what = format!("Run {}", argv.join(" "));
            let res = if argv.is_empty() {
                Err("empty command".to_string())
            } else {
                writer.run(argv).and_then(|code| {
                    if code == 0 {
                        Ok(())
                    } else {
                        Err(format!(
                            "{} exited with code {code}",
                            program_name(&argv[0])
                        ))
                    }
                })
            };
            (what, res)
        }
        UndoStep::NoUndo { what } => (format!("Cannot be undone, left as is: {what}"), Ok(())),
        UndoStep::FileCopy { path, copy, sha256 } => {
            let what = format!("Restore {} from the backup copy", path.display());
            let plain = Path::new(copy)
                .file_name()
                .is_some_and(|n| n.to_string_lossy() == copy.as_str());
            let res = if !plain {
                Err("backup copy name is not a plain file name".to_string())
            } else {
                match fs::read(dir.join(copy)) {
                    Ok(bytes) if sha256_hex(&bytes).eq_ignore_ascii_case(sha256) => {
                        writer.write_file(path, &bytes)
                    }
                    Ok(_) => Err("backup copy was changed after the fix".to_string()),
                    Err(e) => Err(format!("backup copy could not be read: {e}")),
                }
            };
            (what, res)
        }
    }
}

/// Replays `backup_dir\undo.json` in reverse (restores old values exactly, deletes values that did
/// not exist, runs inverse commands, restores file copies), writes `undo-result.json`, and renames
/// the folder to `<name>-undone`. When a step fails the folder keeps its name so Undo can be tried
/// again (every step is safe to replay).
pub fn undo(writer: &dyn SystemWriter, backup_dir: &Path) -> UndoReport {
    let mut report = UndoReport {
        steps: Vec::new(),
        renamed_to: None,
        error: None,
    };
    let log = match read_sealed_log(writer, backup_dir) {
        Ok(l) => l,
        Err(e) => {
            report.error = Some(e);
            return report;
        }
    };
    for entry in log.entries.iter().rev() {
        let (what, res) = undo_step(writer, backup_dir, &entry.step);
        report.steps.push(UndoStepResult {
            check: entry.check,
            what,
            ok: res.is_ok(),
            message: res.err(),
        });
    }
    let _ = write_json(&backup_dir.join(UNDO_RESULT_FILE), &report);
    if !report.ok() {
        return report;
    }
    let name = folder_name(backup_dir);
    let target = backup_dir.with_file_name(format!("{name}{UNDONE_SUFFIX}"));
    match fs::rename(backup_dir, &target) {
        Ok(()) => {
            let _ = writer.reg_delete(SEAL_KEY, &name);
            report.renamed_to = Some(target);
        }
        Err(e) => {
            report.error = Some(format!(
                "values restored, but the backup folder could not be renamed: {e}"
            ));
        }
    }
    report
}

// ---- Fake writer ----

#[derive(Debug)]
struct FakeState {
    reg: BTreeMap<(String, String), RegData>,
    files: BTreeMap<String, Vec<u8>>,
    exit_codes: BTreeMap<String, i32>,
    failing: Vec<(String, String)>,
    restore_point: Result<i64, String>,
    calls: Vec<String>,
    undo_probe: Option<PathBuf>,
    probe_counts: Vec<usize>,
}

/// In-memory [`SystemWriter`] for tests: a registry map, files, scripted exit codes, and a call log.
#[derive(Debug)]
pub struct FakeWriter {
    state: Mutex<FakeState>,
}

impl Default for FakeWriter {
    fn default() -> Self {
        Self::new()
    }
}

fn reg_id(key: &str, name: &str) -> (String, String) {
    (
        key.trim().trim_matches('\\').to_ascii_lowercase(),
        name.to_ascii_lowercase(),
    )
}

fn file_id(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase()
}

impl FakeWriter {
    /// Empty registry and files; every command exits 0; restore points succeed.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(FakeState {
                reg: BTreeMap::new(),
                files: BTreeMap::new(),
                exit_codes: BTreeMap::new(),
                failing: Vec::new(),
                restore_point: Ok(1),
                calls: Vec::new(),
                undo_probe: None,
                probe_counts: Vec::new(),
            }),
        }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sets a registry value.
    pub fn with_reg(self, key: &str, name: &str, data: RegData) -> Self {
        self.st().reg.insert(reg_id(key, name), data);
        self
    }

    /// Sets a file's contents.
    pub fn with_file(self, path: impl AsRef<Path>, contents: &[u8]) -> Self {
        self.st()
            .files
            .insert(file_id(path.as_ref()), contents.to_vec());
        self
    }

    /// Makes the command with exactly this `argv` exit with `code`.
    pub fn with_exit_code(self, argv: &[&str], code: i32) -> Self {
        self.st()
            .exit_codes
            .insert(argv.join(" ").to_ascii_lowercase(), code);
        self
    }

    /// Makes writes and deletes of this value fail.
    pub fn with_failing_value(self, key: &str, name: &str) -> Self {
        self.st().failing.push(reg_id(key, name));
        self
    }

    /// Sets the result of [`SystemWriter::begin_restore_point`].
    pub fn with_restore_point(self, result: Result<i64, String>) -> Self {
        self.st().restore_point = result;
        self
    }

    /// Before every change (seal writes excluded), counts the entries in this `undo.json`.
    pub fn with_undo_probe(self, undo_json: impl Into<PathBuf>) -> Self {
        self.st().undo_probe = Some(undo_json.into());
        self
    }

    /// Current value, if any.
    pub fn reg(&self, key: &str, name: &str) -> Option<RegData> {
        self.st().reg.get(&reg_id(key, name)).cloned()
    }

    /// Every registry value except the undo seals.
    pub fn reg_snapshot(&self) -> BTreeMap<(String, String), RegData> {
        let seal = SEAL_KEY.to_ascii_lowercase();
        self.st()
            .reg
            .iter()
            .filter(|((k, _), _)| *k != seal)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Current file contents, if any.
    pub fn file(&self, path: impl AsRef<Path>) -> Option<Vec<u8>> {
        self.st().files.get(&file_id(path.as_ref())).cloned()
    }

    /// Calls made so far (`set`, `delete`, `run`, `write`, `restore-begin`, `restore-end`).
    pub fn calls(&self) -> Vec<String> {
        self.st().calls.clone()
    }

    /// Undo log entry counts seen at each change (see [`FakeWriter::with_undo_probe`]).
    pub fn undo_probe_counts(&self) -> Vec<usize> {
        self.st().probe_counts.clone()
    }

    fn probe(st: &mut FakeState) {
        if let Some(p) = &st.undo_probe {
            let n = fs::read(p)
                .ok()
                .and_then(|b| serde_json::from_slice::<UndoLog>(&b).ok())
                .map_or(0, |l| l.entries.len());
            st.probe_counts.push(n);
        }
    }

    fn is_seal(key: &str) -> bool {
        reg_id(key, "").0 == SEAL_KEY.to_ascii_lowercase()
    }
}

impl SystemWriter for FakeWriter {
    fn reg_get(&self, key: &str, name: &str) -> Result<Option<RegData>, String> {
        Ok(self.st().reg.get(&reg_id(key, name)).cloned())
    }

    fn reg_set(&self, key: &str, name: &str, data: &RegData) -> Result<(), String> {
        let mut st = self.st();
        let id = reg_id(key, name);
        if !Self::is_seal(key) {
            Self::probe(&mut st);
            st.calls.push(format!(r"set HKLM\{key}\{name} = {data}"));
        }
        if st.failing.contains(&id) {
            return Err(format!(r"HKLM\{key}\{name}: access denied (fake)"));
        }
        st.reg.insert(id, data.clone());
        Ok(())
    }

    fn reg_delete(&self, key: &str, name: &str) -> Result<(), String> {
        let mut st = self.st();
        let id = reg_id(key, name);
        if !Self::is_seal(key) {
            Self::probe(&mut st);
            st.calls.push(format!(r"delete HKLM\{key}\{name}"));
        }
        if st.failing.contains(&id) {
            return Err(format!(r"HKLM\{key}\{name}: access denied (fake)"));
        }
        st.reg.remove(&id);
        Ok(())
    }

    fn run(&self, argv: &[String]) -> Result<i32, String> {
        let mut st = self.st();
        Self::probe(&mut st);
        let line = argv.join(" ");
        st.calls.push(format!("run {line}"));
        Ok(st
            .exit_codes
            .get(&line.to_ascii_lowercase())
            .copied()
            .unwrap_or(0))
    }

    fn read_file(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        Ok(self.st().files.get(&file_id(path)).cloned())
    }

    fn write_file(&self, path: &Path, contents: &[u8]) -> Result<(), String> {
        let mut st = self.st();
        Self::probe(&mut st);
        st.calls.push(format!("write {}", path.display()));
        st.files.insert(file_id(path), contents.to_vec());
        Ok(())
    }

    fn begin_restore_point(&self, _description: &str) -> Result<i64, String> {
        let mut st = self.st();
        st.calls.push("restore-begin".to_string());
        st.restore_point.clone()
    }

    fn end_restore_point(&self, sequence: i64) -> Result<(), String> {
        self.st().calls.push(format!("restore-end {sequence}"));
        Ok(())
    }
}
