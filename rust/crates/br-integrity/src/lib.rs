// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Install-folder integrity checking and update manifest signing/verification (R8/R9/R10, stages I7/K2).
//!
//! When built with `BR_TRUST_ROOT` pointing at a folder containing `trust-1.json` and
//! `trust-1.sig.json`, both files are embedded at compile time and `cfg(br_release)` is set.
//! Without it (dev and test builds), [`check_install`] returns [`CheckOutcome::Skipped`].

use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::SystemTime;

use br_contracts::DataPaths;
pub use br_trust::{
    KeyStatus, Purpose, SigFile, SignedBy, TrustError, TrustFile, VerifiedTrust,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::SystemInformation::GetSystemTime;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::PCWSTR;

/// Signed manifest filename at the install root.
pub const INTEGRITY_JSON: &str = "integrity.json";
/// JSON signature envelope (`SigFile`) over `integrity.json`.
pub const INTEGRITY_SIG_JSON: &str = "integrity.sig.json";
/// Installer marker file allowed at the install root without being listed.
pub const INSTALL_MARKER: &str = ".install";
/// Signed update manifest filename (R8).
pub const UPDATE_JSON: &str = "update.json";
/// JSON signature envelope (`SigFile`) over `update.json`.
pub const UPDATE_SIG_JSON: &str = "update.sig.json";
/// 0.4.5: hybrid (P-256 + ML-DSA-65) signature over `update.json`, a separate release asset
/// because 0.4.4 and older reject unknown fields in `update.sig.json`.
pub const UPDATE_PQ_SIG_JSON: &str = "update.pq.sig.json";
/// Current manifest format version.
pub const MANIFEST_FORMAT: u32 = 1;
/// Process exit code used by [`enforce_or_exit`] when an integrity check fails.
pub const INTEGRITY_EXIT_CODE: i32 = 86;
/// Process exit code used by [`enforce_or_exit`] when the check could not read a file (sharing
/// violation while an antivirus scans it, a read failing mid-update): not proof of damage, so a
/// supervisor retries instead of latching (sweep 9 review 1).
pub const INTEGRITY_IO_EXIT_CODE: i32 = 87;

/// Exit code [`enforce_or_exit`] uses for `err`: [`INTEGRITY_IO_EXIT_CODE`] for an I/O error,
/// [`INTEGRITY_EXIT_CODE`] for a real mismatch (missing, changed, unlisted, bad signature or
/// manifest).
pub fn exit_code_for(err: &IntegrityError) -> i32 {
    match err {
        IntegrityError::Io { .. } => INTEGRITY_IO_EXIT_CODE,
        _ => INTEGRITY_EXIT_CODE,
    }
}

const HASH_BUF_LEN: usize = 1024 * 1024;
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

#[cfg(br_release)]
const EMBEDDED_TRUST_ROOT: Option<(&[u8], &[u8])> = Some((
    include_bytes!(concat!(env!("OUT_DIR"), "/trust-1.json")),
    include_bytes!(concat!(env!("OUT_DIR"), "/trust-1.sig.json")),
));

#[cfg(not(br_release))]
const EMBEDDED_TRUST_ROOT: Option<(&[u8], &[u8])> = None;

static STARTUP_REVOKED_KEY: AtomicBool = AtomicBool::new(false);
static STARTUP_DEV_MODE_BYPASSED: AtomicBool = AtomicBool::new(false);
static STARTUP_SIGNED_BY: Mutex<Option<String>> = Mutex::new(None);

/// Embedded version-1 trust root bytes (`trust-1.json` and `trust-1.sig.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustRoot {
    pub trust_bytes: Vec<u8>,
    pub sig_bytes: Vec<u8>,
}

impl TrustRoot {
    /// Creates a [`TrustRoot`] from raw `trust-1.json` and `trust-1.sig.json` bytes.
    pub fn new(trust_bytes: Vec<u8>, sig_bytes: Vec<u8>) -> Self {
        Self {
            trust_bytes,
            sig_bytes,
        }
    }

    /// Reads `trust-1.json` and `trust-1.sig.json` from `dir`.
    pub fn from_dir(dir: &Path) -> Result<Self, IntegrityError> {
        let trust_bytes = read_required_file(&dir.join("trust-1.json"), "trust-1.json")?;
        let sig_bytes = read_required_file(&dir.join("trust-1.sig.json"), "trust-1.sig.json")?;
        Ok(Self {
            trust_bytes,
            sig_bytes,
        })
    }

    /// 0.4.5: true when this root is a hybrid (format 2) trust file: the build then follows the
    /// `trust-pq-N` chain and reads `update.pq.sig.json`.
    pub fn is_pq(&self) -> bool {
        TrustFile::from_bytes(&self.trust_bytes)
            .map(|t| t.format == br_trust::TRUST_FORMAT_PQ)
            .unwrap_or(false)
    }

    /// Folder of the stored trust chain that belongs to this root.
    pub fn local_trust_dir(&self, home: &Path) -> PathBuf {
        if self.is_pq() {
            DataPaths::trust_pq_dir(home)
        } else {
            DataPaths::trust_dir(home)
        }
    }

    /// File name stem of this root's chain among the `trust` release assets.
    pub fn remote_trust_stem(&self) -> &'static str {
        if self.is_pq() { "trust-pq" } else { "trust" }
    }

    /// Release asset holding the `update.json` signature this root checks.
    pub fn update_sig_asset(&self) -> &'static str {
        if self.is_pq() { UPDATE_PQ_SIG_JSON } else { UPDATE_SIG_JSON }
    }

    /// Verifies the embedded version-1 trust document alone at `now`.
    pub fn verify_v1(&self, now: SystemTime) -> Result<VerifiedTrust, IntegrityError> {
        let v1_sig = SigFile::from_bytes(&self.sig_bytes).map_err(|e| {
            IntegrityError::BadSignature(format!("trust-1.sig.json invalid: {e}"))
        })?;
        br_trust::verify_chain(&self.trust_bytes, &v1_sig, &[], now)
            .map_err(|e| IntegrityError::BadSignature(format!("trust-1.json invalid: {e}")))
    }
}

/// Returns the compile-time embedded `(trust-1.json, trust-1.sig.json)` bytes, or `None` in
/// dev/test builds.
pub fn embedded_trust_root_bytes() -> Option<(&'static [u8], &'static [u8])> {
    EMBEDDED_TRUST_ROOT
}

/// Returns the compile-time embedded version-1 [`TrustRoot`], or `None` in dev/test builds.
pub fn embedded_trust_root() -> Option<TrustRoot> {
    EMBEDDED_TRUST_ROOT.map(|(t, s)| TrustRoot::new(t.to_vec(), s.to_vec()))
}

/// True in release builds (compiled with `BR_TRUST_ROOT` embedded).
pub fn is_release_build() -> bool {
    EMBEDDED_TRUST_ROOT.is_some()
}

/// True when [`enforce_or_exit`] verified the install with a release key that has been revoked.
pub fn startup_key_revoked() -> bool {
    STARTUP_REVOKED_KEY.load(AtomicOrdering::Acquire)
}

/// True when [`enforce_or_exit`] saw an integrity failure that was not enforced because Developer
/// Mode was on.
pub fn startup_dev_mode_bypassed() -> bool {
    STARTUP_DEV_MODE_BYPASSED.load(AtomicOrdering::Acquire)
}

/// Owner of the release key that signed the installed `integrity.sig.json`, set by
/// [`enforce_or_exit`].
pub fn startup_signed_by() -> Option<String> {
    STARTUP_SIGNED_BY
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// Parses a trust document filename (`trust-<N>.json`, `N >= 1`, canonical decimal).
pub fn parse_trust_filename(name: &str) -> Option<u64> {
    let lower = name.to_ascii_lowercase();
    let rest = lower.strip_prefix("trust-")?.strip_suffix(".json")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v: u64 = rest.parse().ok()?;
    if v >= 1 && v.to_string() == rest {
        Some(v)
    } else {
        None
    }
}

/// Parses a trust signature filename (`trust-<N>.sig.json`, `N >= 1`, canonical decimal).
pub fn parse_trust_sig_filename(name: &str) -> Option<u64> {
    let lower = name.to_ascii_lowercase();
    let rest = lower.strip_prefix("trust-")?.strip_suffix(".sig.json")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v: u64 = rest.parse().ok()?;
    if v >= 1 && v.to_string() == rest {
        Some(v)
    } else {
        None
    }
}

/// True when `name` is a root-level trust chain file (`trust-N.json` or `trust-N.sig.json`).
pub fn is_trust_file_name(name: &str) -> bool {
    parse_trust_filename(name).is_some() || parse_trust_sig_filename(name).is_some()
}

/// One file entry inside [`IntegrityManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// Install-root integrity manifest (`integrity.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrityManifest {
    pub format: u32,
    pub version: String,
    pub files: Vec<ManifestFile>,
}

/// Signed release update manifest (`update.json`, R8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateManifest {
    pub format: u32,
    pub version: String,
    pub installer: String,
    pub size: u64,
    pub sha256: String,
}

/// Error returned by manifest parsing, signature verification, or directory checks.
#[derive(Debug, thiserror::Error)]
pub enum IntegrityError {
    #[error("missing file: {0}")]
    Missing(String),

    #[error("changed file: {0}")]
    Changed(String),

    #[error("unlisted file: {0}")]
    Unlisted(String),

    #[error("bad signature: {0}")]
    BadSignature(String),

    #[error("bad manifest: {0}")]
    BadManifest(String),

    #[error("I/O error on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: io::Error,
    },
}

impl IntegrityError {
    /// Returns the relative path or artifact name to report in user-facing messages.
    pub fn offending_path(&self) -> &str {
        match self {
            Self::Missing(p) | Self::Changed(p) | Self::Unlisted(p) => p,
            Self::BadSignature(_) => INTEGRITY_SIG_JSON,
            Self::BadManifest(_) => INTEGRITY_JSON,
            Self::Io { path, .. } => path,
        }
    }

    /// True when the failure is a revoked signing key; Developer Mode never relaxes revocation.
    pub fn is_revoked_key(&self) -> bool {
        matches!(self, Self::BadSignature(msg) if msg.contains(&TrustError::RevokedKey.to_string()))
    }
}

/// Decision returned by [`enforce_decision`] for an integrity check outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnforceAction {
    /// Check passed or skipped; continue normally.
    Allow,
    /// Check failed, but Developer Mode is on and the error is not a revoked signing key:
    /// log with `"dev mode: not enforced"` and continue.
    AllowDevModeNotEnforced,
    /// Check failed and must stop the process with the given exit code.
    Exit(i32),
}

/// Pure decision function for [`enforce_or_exit`]: Developer Mode relaxes file/manifest failures
/// (returning [`EnforceAction::AllowDevModeNotEnforced`]), but never relaxes a revoked signing key.
pub fn enforce_decision(outcome: &CheckOutcome, dev_mode: bool) -> EnforceAction {
    match outcome {
        CheckOutcome::Skipped | CheckOutcome::Ok(_) => EnforceAction::Allow,
        CheckOutcome::Failed(err) => {
            if dev_mode && !err.is_revoked_key() {
                EnforceAction::AllowDevModeNotEnforced
            } else {
                EnforceAction::Exit(exit_code_for(err))
            }
        }
    }
}

/// Outcome of [`check_install`] / [`check_install_in`].
#[derive(Debug)]
pub enum CheckOutcome {
    /// Compiled without `BR_TRUST_ROOT` (dev and test builds).
    Skipped,
    /// Release check passed; `signed_by.revoked_warning` is true when signed by a revoked key.
    Ok(SignedBy),
    /// Release check failed.
    Failed(IntegrityError),
}

/// How [`enforce_or_exit`] notifies the user before exiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramKind {
    Gui,
    Headless,
}

impl IntegrityManifest {
    /// Parses and strictly validates `integrity.json` bytes (UTF-8, no BOM).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, IntegrityError> {
        let manifest: Self = parse_manifest_json(bytes, "manifest must not have a UTF-8 BOM")?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validates all invariants on the manifest.
    pub fn validate(&self) -> Result<(), IntegrityError> {
        validate_header(self.format, &self.version)?;
        let mut prev_path: Option<&str> = None;
        for entry in &self.files {
            validate_relative_path(&entry.path)?;
            if is_allowed_root_file(&entry.path) {
                return Err(IntegrityError::BadManifest(format!(
                    "manifest must not list excluded file '{}'",
                    entry.path
                )));
            }
            if !is_valid_sha256_hex(&entry.sha256) {
                return Err(IntegrityError::BadManifest(format!(
                    "invalid sha256 for '{}'",
                    entry.path
                )));
            }
            if let Some(prev) = prev_path {
                match cmp_ordinal_ignore_case(prev, &entry.path) {
                    Ordering::Less => {}
                    Ordering::Equal => {
                        return Err(IntegrityError::BadManifest(format!(
                            "duplicate path '{}'",
                            entry.path
                        )));
                    }
                    Ordering::Greater => {
                        return Err(IntegrityError::BadManifest(format!(
                            "paths are not sorted: '{}' after '{prev}'",
                            entry.path
                        )));
                    }
                }
            }
            prev_path = Some(&entry.path);
        }
        Ok(())
    }

    /// Serializes the manifest deterministically as compact UTF-8 JSON (no BOM, trailing LF).
    pub fn to_bytes(&self) -> Result<Vec<u8>, IntegrityError> {
        self.validate()?;
        manifest_json_bytes(self)
    }
}

impl UpdateManifest {
    /// Parses and strictly validates `update.json` bytes (UTF-8, no BOM).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, IntegrityError> {
        let manifest: Self =
            parse_manifest_json(bytes, "update manifest must not have a UTF-8 BOM")?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validates all invariants on the update manifest.
    pub fn validate(&self) -> Result<(), IntegrityError> {
        validate_header(self.format, &self.version)?;
        validate_single_filename(&self.installer)?;
        if self.size == 0 {
            return Err(IntegrityError::BadManifest(
                "installer size must be non-zero".to_string(),
            ));
        }
        if !is_valid_sha256_hex(&self.sha256) {
            return Err(IntegrityError::BadManifest(
                "invalid installer sha256".to_string(),
            ));
        }
        Ok(())
    }

    /// Serializes the update manifest deterministically as compact UTF-8 JSON (no BOM, trailing LF).
    pub fn to_bytes(&self) -> Result<Vec<u8>, IntegrityError> {
        self.validate()?;
        manifest_json_bytes(self)
    }

    /// Builds an [`UpdateManifest`] by hashing `installer_path` on disk.
    pub fn from_installer(installer_path: &Path, version: &str) -> Result<Self, IntegrityError> {
        let name = installer_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                IntegrityError::BadManifest(format!(
                    "invalid installer filename '{}'",
                    installer_path.display()
                ))
            })?;
        validate_single_filename(name)?;
        let meta = fs::metadata(installer_path).map_err(|e| IntegrityError::Io {
            path: name.to_string(),
            source: e,
        })?;
        let mut buf = vec![0u8; HASH_BUF_LEN];
        let sha256 = hash_file(installer_path, name, &mut buf)?;
        let manifest = Self {
            format: MANIFEST_FORMAT,
            version: version.to_string(),
            installer: name.to_string(),
            size: meta.len(),
            sha256,
        };
        manifest.validate()?;
        Ok(manifest)
    }
}

/// Loads and verifies the trust chain anchored at `v1` plus any stored `trust-2..N.json` and
/// `.sig.json` files in `extra_dir`.
///
/// If the stored chain in `extra_dir` fails verification (missing signature, tampered file, bad
/// signature, or version gap), `on_stored_error` is called with the failing version and reason
/// (never key bytes), the stored chain is ignored, and the verified `v1` trust is returned.
pub fn load_trust_from_dir(
    v1: &TrustRoot,
    extra_dir: Option<&Path>,
    now: SystemTime,
    on_stored_error: &mut dyn FnMut(u64, &str),
) -> Result<VerifiedTrust, IntegrityError> {
    let v1_sig = SigFile::from_bytes(&v1.sig_bytes).map_err(|e| {
        IntegrityError::BadSignature(format!("embedded trust-1.sig.json invalid: {e}"))
    })?;
    let embedded = br_trust::verify_chain(&v1.trust_bytes, &v1_sig, &[], now)
        .map_err(|e| IntegrityError::BadSignature(format!("embedded trust-1.json invalid: {e}")))?;

    let stored = match extra_dir {
        Some(dir) if dir.is_dir() => {
            load_extra_chain(v1, &v1_sig, &embedded.trust, dir, now, on_stored_error)
        }
        _ => None,
    };

    Ok(br_trust::newer_of(stored, embedded))
}

/// Strictly loads and verifies all `trust-1..N.json` + `.sig.json` files in `dir`.
/// Any missing file, invalid signature, or version gap returns an error.
pub fn load_trust_dir(dir: &Path, now: SystemTime) -> Result<VerifiedTrust, IntegrityError> {
    let v1 = TrustRoot::from_dir(dir)?;
    let v1_sig = SigFile::from_bytes(&v1.sig_bytes)
        .map_err(|e| IntegrityError::BadSignature(format!("trust-1.sig.json invalid: {e}")))?;
    let mut versions = collect_trust_versions(dir, 2)?;
    versions.sort_by_key(|(v, _)| *v);

    let mut loaded: Vec<(u64, Vec<u8>, SigFile)> = Vec::with_capacity(versions.len());
    for (ver, path) in &versions {
        let trust_bytes = read_required_file(path, &format!("trust-{ver}.json"))?;
        let sig_name = format!("trust-{ver}.sig.json");
        let sig_bytes = read_required_file(&dir.join(&sig_name), &sig_name)?;
        let sig = SigFile::from_bytes(&sig_bytes)
            .map_err(|e| IntegrityError::BadSignature(format!("{sig_name} invalid: {e}")))?;
        loaded.push((*ver, trust_bytes, sig));
    }

    let steps: Vec<(&[u8], &SigFile)> = loaded
        .iter()
        .map(|(_, bytes, sig)| (bytes.as_slice(), sig))
        .collect();
    br_trust::verify_chain(&v1.trust_bytes, &v1_sig, &steps, now)
        .map_err(|e| IntegrityError::BadSignature(format!("trust chain invalid: {e}")))
}

/// Loads the effective startup trust from `v1` and `<home>\cache\updates\trust\`, logging any
/// ignored stored trust error to `<home>\logs\integrity.log`.
pub fn load_startup_trust(
    v1: &TrustRoot,
    home: &Path,
    now: SystemTime,
) -> Result<VerifiedTrust, IntegrityError> {
    let trust_dir = v1.local_trust_dir(home);
    load_trust_from_dir(v1, Some(&trust_dir), now, &mut |ver, reason| {
        append_trust_log(home, ver, reason);
    })
}

/// Loads the effective startup trust from `v1`, `<home>\cache\updates\trust\`, and any trust
/// chain shipped in `install_dir`, choosing the newest verified version.
pub fn load_startup_trust_with_root(
    v1: &TrustRoot,
    home: &Path,
    install_dir: &Path,
    now: SystemTime,
) -> Result<VerifiedTrust, IntegrityError> {
    let from_home = load_startup_trust(v1, home, now)?;
    let from_install = load_trust_from_dir(v1, Some(install_dir), now, &mut |ver, reason| {
        append_trust_log(home, ver, reason);
    })?;
    Ok(br_trust::newer_of(Some(from_home), from_install))
}

/// Loads startup trust using the compile-time embedded v1 root, returning `Ok(None)` in dev builds.
pub fn load_embedded_startup_trust(home: &Path) -> Result<Option<VerifiedTrust>, IntegrityError> {
    let Some(v1) = embedded_trust_root() else {
        return Ok(None);
    };
    load_startup_trust(&v1, home, SystemTime::now()).map(Some)
}

fn load_extra_chain(
    v1: &TrustRoot,
    v1_sig: &SigFile,
    v1_trust: &TrustFile,
    dir: &Path,
    now: SystemTime,
    on_stored_error: &mut dyn FnMut(u64, &str),
) -> Option<VerifiedTrust> {
    let mut versions = match collect_trust_versions(dir, 2) {
        Ok(v) => v,
        Err(e) => {
            on_stored_error(0, &e.to_string());
            return None;
        }
    };
    if versions.is_empty() {
        return None;
    }
    versions.sort_by_key(|(v, _)| *v);

    // Sweep 10 M18: keep the longest verified prefix. One junk, unreadable or out-of-sequence
    // file stops the walk there; the versions that verified before it are still used.
    let mut loaded: Vec<(u64, Vec<u8>, SigFile)> = Vec::with_capacity(versions.len());
    let mut prev = v1_trust.clone();
    for (ver, path) in &versions {
        if *ver != prev.version + 1 {
            on_stored_error(*ver, "trust file version is not the next version in sequence");
            break;
        }
        let trust_bytes = match fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                on_stored_error(*ver, &format!("could not read trust-{ver}.json: {e}"));
                break;
            }
        };
        let sig_name = format!("trust-{ver}.sig.json");
        let sig = match fs::read(dir.join(&sig_name))
            .map_err(|e| format!("could not read {sig_name}: {e}"))
            .and_then(|b| SigFile::from_bytes(&b).map_err(|e| e.to_string()))
        {
            Ok(s) => s,
            Err(e) => {
                on_stored_error(*ver, &e);
                break;
            }
        };
        match br_trust::verify_next(&prev, &trust_bytes, &sig) {
            Ok(next) => prev = next,
            Err(step_err) => {
                on_stored_error(*ver, &step_err.to_string());
                break;
            }
        }
        loaded.push((*ver, trust_bytes, sig));
    }
    if loaded.is_empty() {
        return None;
    }

    let steps: Vec<(&[u8], &SigFile)> = loaded
        .iter()
        .map(|(_, bytes, sig)| (bytes.as_slice(), sig))
        .collect();
    match br_trust::verify_chain(&v1.trust_bytes, v1_sig, &steps, now) {
        Ok(vt) => Some(vt),
        Err(chain_err) => {
            on_stored_error(loaded[0].0, &chain_err.to_string());
            None
        }
    }
}

fn collect_trust_versions(dir: &Path, min_ver: u64) -> Result<Vec<(u64, PathBuf)>, IntegrityError> {
    let entries = fs::read_dir(dir).map_err(|e| IntegrityError::Io {
        path: dir.display().to_string(),
        source: e,
    })?;
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| IntegrityError::Io {
            path: dir.display().to_string(),
            source: e,
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(ver) = parse_trust_filename(&name)
            && ver >= min_ver
        {
            out.push((ver, entry.path()));
        }
    }
    Ok(out)
}

/// Signs `manifest_bytes` with a PKCS#8 P-256 private key PEM, returning canonical `SigFile` JSON
/// bytes (`integrity.sig.json` / `update.sig.json`).
pub fn sign_manifest(
    manifest_bytes: &[u8],
    private_key_pem: &str,
) -> Result<Vec<u8>, IntegrityError> {
    let entry = br_trust::sign_bytes(manifest_bytes, private_key_pem)
        .map_err(|e| IntegrityError::BadSignature(e.to_string()))?;
    let mut sig = SigFile::default();
    br_trust::add_signature(&mut sig, entry);
    sig.to_canonical_bytes()
        .map_err(|e| IntegrityError::BadSignature(e.to_string()))
}

/// Verifies a JSON [`SigFile`] over `manifest_bytes` against `trust` for `purpose`.
pub fn verify_manifest_signature(
    manifest_bytes: &[u8],
    sig_bytes: &[u8],
    trust: &VerifiedTrust,
    purpose: Purpose,
) -> Result<SignedBy, IntegrityError> {
    let sig = SigFile::from_bytes(sig_bytes)
        .map_err(|e| IntegrityError::BadSignature(format!("invalid signature file: {e}")))?;
    trust
        .check_release_signature(manifest_bytes, &sig, purpose)
        .map_err(|e| IntegrityError::BadSignature(e.to_string()))
}

/// Signs an [`UpdateManifest`], returning `(update.json bytes, update.sig.json bytes)`.
pub fn sign_update_manifest(
    manifest: &UpdateManifest,
    private_key_pem: &str,
) -> Result<(Vec<u8>, Vec<u8>), IntegrityError> {
    let bytes = manifest.to_bytes()?;
    let sig = sign_manifest(&bytes, private_key_pem)?;
    Ok((bytes, sig))
}

/// Verifies `update.sig.json` over `update.json` for `channel` (`"dev"` or `"stable"`) under
/// `trust`, then parses and validates the [`UpdateManifest`].
pub fn verify_update_manifest(
    manifest_bytes: &[u8],
    sig_bytes: &[u8],
    trust: &VerifiedTrust,
    channel: &str,
) -> Result<(UpdateManifest, SignedBy), IntegrityError> {
    let signed_by = verify_manifest_signature(
        manifest_bytes,
        sig_bytes,
        trust,
        Purpose::Update {
            channel: channel.to_string(),
        },
    )?;
    let manifest = UpdateManifest::from_bytes(manifest_bytes)?;
    Ok((manifest, signed_by))
}

/// Walks `root`, hashing every file except `integrity.json`, `integrity.sig.json`, `.install`,
/// and root-level `trust-N.json` / `trust-N.sig.json`.
pub fn build_manifest(root: &Path, version: &str) -> Result<IntegrityManifest, IntegrityError> {
    let mut rel_paths = Vec::new();
    collect_files(root, "", &mut rel_paths)?;
    rel_paths.sort_by(|a, b| cmp_ordinal_ignore_case(a, b));

    let mut buf = vec![0u8; HASH_BUF_LEN];
    let mut files = Vec::with_capacity(rel_paths.len());
    for rel in rel_paths {
        let full = root.join(&rel);
        let meta = fs::metadata(&full).map_err(|e| IntegrityError::Io {
            path: rel.clone(),
            source: e,
        })?;
        let sha256 = hash_file(&full, &rel, &mut buf)?;
        files.push(ManifestFile {
            path: rel,
            size: meta.len(),
            sha256,
        });
    }

    let manifest = IntegrityManifest {
        format: MANIFEST_FORMAT,
        version: version.to_string(),
        files,
    };
    manifest.validate()?;
    Ok(manifest)
}

/// Verifies `integrity.sig.json`, `integrity.json`, every listed file's size and SHA-256, and
/// that no unlisted files exist.
pub fn check_dir(
    root: &Path,
    trust: &VerifiedTrust,
    purpose: Purpose,
) -> Result<SignedBy, IntegrityError> {
    check_dir_with_exempt(root, trust, purpose, &[])
}

/// Same as [`check_dir`], except relative paths in `allow_missing` are permitted to be absent.
/// If an exempt path is present on disk, its size and SHA-256 are still verified.
pub fn check_dir_with_exempt(
    root: &Path,
    trust: &VerifiedTrust,
    purpose: Purpose,
    allow_missing: &[&str],
) -> Result<SignedBy, IntegrityError> {
    let (manifest, signed_by) = read_and_verify_manifest(root, trust, purpose)?;

    let is_exempt = |path: &str| {
        allow_missing
            .iter()
            .any(|ex| ex.eq_ignore_ascii_case(path))
    };

    // Pass 1: check existence and size of every listed file first so missing/resized files fail fast.
    let mut present_indices = Vec::with_capacity(manifest.files.len());
    for (idx, entry) in manifest.files.iter().enumerate() {
        let full = root.join(&entry.path);
        match fs::metadata(&full) {
            Ok(meta) => {
                if !meta.is_file() || meta.len() != entry.size {
                    return Err(IntegrityError::Changed(entry.path.clone()));
                }
                present_indices.push(idx);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !is_exempt(&entry.path) {
                    return Err(IntegrityError::Missing(entry.path.clone()));
                }
            }
            Err(e) => {
                return Err(IntegrityError::Io {
                    path: entry.path.clone(),
                    source: e,
                });
            }
        }
    }

    // Pass 2: streamed SHA-256 check (1 MiB buffer) of every present listed file.
    let mut buf = vec![0u8; HASH_BUF_LEN];
    for idx in present_indices {
        let entry = &manifest.files[idx];
        let full = root.join(&entry.path);
        let actual = hash_file(&full, &entry.path, &mut buf)?;
        if actual != entry.sha256 {
            return Err(IntegrityError::Changed(entry.path.clone()));
        }
    }

    // Pass 3: walk the install root and reject any unlisted file.
    let listed: HashSet<String> = manifest
        .files
        .iter()
        .map(|f| f.path.to_ascii_lowercase())
        .collect();
    check_unlisted(root, "", &listed)?;

    Ok(signed_by)
}

/// Verifies `integrity.sig.json` / `integrity.json` in `root` and checks the size and SHA-256 of
/// one listed file.
pub fn check_single_file(
    root: &Path,
    trust: &VerifiedTrust,
    purpose: Purpose,
    rel_path: &str,
) -> Result<SignedBy, IntegrityError> {
    let (manifest, signed_by) = read_and_verify_manifest(root, trust, purpose)?;
    let entry = find_entry(&manifest, rel_path)?;
    check_file_matches(&root.join(&entry.path), &entry.path, entry)?;
    Ok(signed_by)
}

/// Sweep 9 F4: verifies the signed manifest in `root` and that `copy` (a file outside `root`,
/// such as the MCP relay `<home>\app\bin\betterrecall-mcp.exe`) has the size and SHA-256 that
/// the manifest lists for `rel_path`.
pub fn check_copy_of(
    root: &Path,
    trust: &VerifiedTrust,
    purpose: Purpose,
    rel_path: &str,
    copy: &Path,
) -> Result<SignedBy, IntegrityError> {
    let (manifest, signed_by) = read_and_verify_manifest(root, trust, purpose)?;
    let entry = find_entry(&manifest, rel_path)?;
    check_file_matches(copy, &copy.display().to_string(), entry)?;
    Ok(signed_by)
}

/// Verifies `integrity.sig.json` over `integrity.json` in `root` for [`Purpose::Startup`]
/// without re-hashing the directory, returning signer metadata (owner and revoked flag).
pub fn read_install_signer(
    root: &Path,
    trust: &VerifiedTrust,
) -> Result<SignedBy, IntegrityError> {
    let (_manifest, signed_by) = read_and_verify_manifest(root, trust, Purpose::Startup)?;
    Ok(signed_by)
}

/// Testable core of [`check_install`]: checks `root` using `v1` merged with stored trust under
/// `home\cache\updates\trust` (and any trust chain in `root`), or returns [`CheckOutcome::Skipped`]
/// when `v1` is `None`.
pub fn check_install_in(
    root: &Path,
    home: &Path,
    v1: Option<&TrustRoot>,
    now: SystemTime,
) -> CheckOutcome {
    let Some(root_trust) = v1 else {
        return CheckOutcome::Skipped;
    };
    let trust = match load_startup_trust_with_root(root_trust, home, root, now) {
        Ok(t) => t,
        Err(e) => return CheckOutcome::Failed(e),
    };
    match check_dir(root, &trust, Purpose::Startup) {
        Ok(signed_by) => CheckOutcome::Ok(signed_by),
        Err(e) => CheckOutcome::Failed(e),
    }
}

/// Checks `root` using the compile-time embedded trust root + stored trust, or returns
/// [`CheckOutcome::Skipped`] in dev/test builds.
pub fn check_install(root: &Path) -> CheckOutcome {
    let v1 = embedded_trust_root();
    check_install_in(root, &DataPaths::home(), v1.as_ref(), SystemTime::now())
}

/// Appends one failure line to `<home>\logs\integrity.log` (ignoring log I/O errors).
pub fn log_failure(root: &Path, kind: ProgramKind, err: &IntegrityError) {
    let home = DataPaths::home();
    log_failure_in(&home, root, kind, err);
}

/// Appends one failure line to `home\logs\integrity.log` (ignoring log I/O errors).
pub fn log_failure_in(home: &Path, root: &Path, kind: ProgramKind, err: &IntegrityError) {
    append_integrity_log(home, root, kind, err, false);
}

/// Appends one failure line to `<home>\logs\integrity.log` with the `"dev mode: not enforced"`
/// marker (ignoring log I/O errors).
pub fn log_failure_dev_mode(root: &Path, kind: ProgramKind, err: &IntegrityError) {
    let home = DataPaths::home();
    log_failure_dev_mode_in(&home, root, kind, err);
}

/// Appends one failure line to `home\logs\integrity.log` with the `"dev mode: not enforced"`
/// marker (ignoring log I/O errors).
pub fn log_failure_dev_mode_in(home: &Path, root: &Path, kind: ProgramKind, err: &IntegrityError) {
    append_integrity_log(home, root, kind, err, true);
}

/// Appends one line to `home\logs\integrity.log` when a known driver dump is removed (ignoring
/// log I/O errors).
pub fn log_driver_dump_removed_in(home: &Path, root: &Path, path: &Path) {
    append_driver_dump_removed_log(home, root, path);
}

/// Removes known GPU driver dump files (`kernel.errors.txt`, case-insensitive) anywhere under
/// `root`, returning the removed file paths. Never touches any other unlisted file or follows
/// symlinks.
pub fn remove_known_driver_dumps(root: &Path) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    remove_known_driver_dumps_in(root, &mut removed);
    removed
}

fn remove_known_driver_dumps_in(dir: &Path, removed: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        children.push((name, entry.path(), ft));
    }
    children.sort_by(|a, b| cmp_ordinal_ignore_case(&a.0, &b.0));

    for (name, path, ft) in children {
        if ft.is_dir() {
            remove_known_driver_dumps_in(&path, removed);
        } else if ft.is_file() && is_known_driver_dump(&name) && fs::remove_file(&path).is_ok() {
            removed.push(path);
        }
    }
}

fn is_known_driver_dump(name: &str) -> bool {
    name.eq_ignore_ascii_case("kernel.errors.txt")
}

/// Testable core of [`enforce_or_exit`] without process exit or UI dialog: reads `developer.mode`
/// leniently from `home\settings.json`, logs failures to `home\logs\integrity.log`, and returns the
/// [`EnforceAction`].
pub fn enforce_outcome_in(
    home: &Path,
    root: &Path,
    kind: ProgramKind,
    outcome: CheckOutcome,
) -> (EnforceAction, Option<IntegrityError>) {
    let dev_mode = br_contracts::developer::read_mode_from_home(home)
        && br_contracts::developer::machine_flag_present();
    let action = enforce_decision(&outcome, dev_mode);
    match outcome {
        CheckOutcome::Skipped => (action, None),
        CheckOutcome::Ok(signed_by) => {
            STARTUP_REVOKED_KEY.store(signed_by.revoked_warning, AtomicOrdering::Release);
            if !signed_by.owner.is_empty() {
                *STARTUP_SIGNED_BY
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Some(signed_by.owner.clone());
            }
            if signed_by.revoked_warning {
                append_revoked_startup_log(home, root, kind, &signed_by.keyid);
            }
            (action, None)
        }
        CheckOutcome::Failed(err) => match action {
            EnforceAction::AllowDevModeNotEnforced => {
                STARTUP_DEV_MODE_BYPASSED.store(true, AtomicOrdering::Release);
                log_failure_dev_mode_in(home, root, kind, &err);
                (action, Some(err))
            }
            EnforceAction::Exit(_) => {
                log_failure_in(home, root, kind, &err);
                (action, Some(err))
            }
            EnforceAction::Allow => (action, Some(err)),
        },
    }
}

/// Enforces install integrity at program start.
///
/// In dev/test builds (no `BR_TRUST_ROOT`), returns immediately. If signed by a revoked release
/// key, records [`startup_key_revoked`] = true, logs a warning, and allows startup. When Developer
/// Mode is on in `<home>\settings.json`, a non-revocation failure logs with `"dev mode: not
/// enforced"`, records [`startup_dev_mode_bypassed`] = true, and returns instead of exiting.
/// On any other failure in a release build: appends one line to `<home>\logs\integrity.log`
/// (ignoring log errors), shows one `MessageBoxW` for [`ProgramKind::Gui`] or writes to stderr
/// for [`ProgramKind::Headless`], and exits with code 86 (or 87 on I/O error).
pub fn enforce_or_exit(root: &Path, kind: ProgramKind) {
    let home = DataPaths::home();
    let removed = remove_known_driver_dumps(root);
    if !removed.is_empty() {
        for path in &removed {
            append_driver_dump_removed_log(&home, root, path);
        }
    }
    let outcome = check_install(root);
    let (action, err) = enforce_outcome_in(&home, root, kind, outcome);
    if let (EnforceAction::Exit(code), Some(err)) = (action, err) {
        let msg = failure_message(&err);
        match kind {
            ProgramKind::Gui => show_error_dialog(&msg),
            ProgramKind::Headless => eprintln!("{msg}"),
        }
        std::process::exit(code);
    }
}

/// The user-facing text every program shows when the install check fails.
pub fn failure_message(err: &IntegrityError) -> String {
    format!(
        "BetterRecall's files were changed or are damaged ({}). Reinstall BetterRecall.",
        err.offending_path()
    )
}

/// Same text as [`failure_message`] when only the program that refused is known (sweep 9 F2:
/// the agent learns from the worker's exit code 86, not from the error itself).
pub fn failure_message_for(rel_path: &str) -> String {
    format!("BetterRecall's files were changed or are damaged ({rel_path}). Reinstall BetterRecall.")
}

/// Shows the integrity error box (`MB_OK | MB_ICONERROR`, title "BetterRecall"); blocks until closed.
pub fn show_failure_dialog(msg: &str) {
    show_error_dialog(msg);
}

/// Parses manifest JSON: no UTF-8 BOM (`bom_msg` names which manifest), valid UTF-8, valid JSON.
fn parse_manifest_json<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    bom_msg: &str,
) -> Result<T, IntegrityError> {
    if bytes.starts_with(&UTF8_BOM) {
        return Err(IntegrityError::BadManifest(bom_msg.to_string()));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|e| IntegrityError::BadManifest(format!("invalid UTF-8: {e}")))?;
    serde_json::from_str(text)
        .map_err(|e| IntegrityError::BadManifest(format!("invalid JSON: {e}")))
}

/// Compact UTF-8 JSON with a trailing LF.
fn manifest_json_bytes<T: serde::Serialize>(manifest: &T) -> Result<Vec<u8>, IntegrityError> {
    let mut bytes = serde_json::to_vec(manifest)
        .map_err(|e| IntegrityError::BadManifest(format!("serialize failed: {e}")))?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Format and version checks shared by both manifests.
fn validate_header(format: u32, version: &str) -> Result<(), IntegrityError> {
    if format != MANIFEST_FORMAT {
        return Err(IntegrityError::BadManifest(format!(
            "unsupported format {format} (expected {MANIFEST_FORMAT})"
        )));
    }
    if version.trim().is_empty() {
        return Err(IntegrityError::BadManifest(
            "version must not be empty".to_string(),
        ));
    }
    Ok(())
}

/// The manifest entry for `rel_path` (case-insensitive), or `Unlisted`.
fn find_entry<'a>(
    manifest: &'a IntegrityManifest,
    rel_path: &str,
) -> Result<&'a ManifestFile, IntegrityError> {
    manifest
        .files
        .iter()
        .find(|f| f.path.eq_ignore_ascii_case(rel_path))
        .ok_or_else(|| IntegrityError::Unlisted(rel_path.to_string()))
}

/// Size and SHA-256 check of `path` against `entry`; every error names `label`.
fn check_file_matches(path: &Path, label: &str, entry: &ManifestFile) -> Result<(), IntegrityError> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(IntegrityError::Missing(label.to_string()));
        }
        Err(e) => {
            return Err(IntegrityError::Io {
                path: label.to_string(),
                source: e,
            });
        }
    };
    if !meta.is_file() || meta.len() != entry.size {
        return Err(IntegrityError::Changed(label.to_string()));
    }
    let mut buf = vec![0u8; HASH_BUF_LEN];
    if hash_file(path, label, &mut buf)? != entry.sha256 {
        return Err(IntegrityError::Changed(label.to_string()));
    }
    Ok(())
}

fn read_and_verify_manifest(
    root: &Path,
    trust: &VerifiedTrust,
    purpose: Purpose,
) -> Result<(IntegrityManifest, SignedBy), IntegrityError> {
    let manifest_bytes = read_required_file(&root.join(INTEGRITY_JSON), INTEGRITY_JSON)?;
    let sig_bytes = read_required_file(&root.join(INTEGRITY_SIG_JSON), INTEGRITY_SIG_JSON)?;
    let signed_by = verify_manifest_signature(&manifest_bytes, &sig_bytes, trust, purpose)?;
    let manifest = IntegrityManifest::from_bytes(&manifest_bytes)?;
    Ok((manifest, signed_by))
}

fn read_required_file(path: &Path, label: &str) -> Result<Vec<u8>, IntegrityError> {
    match fs::read(path) {
        Ok(b) => Ok(b),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Err(IntegrityError::Missing(label.to_string()))
        }
        Err(e) => Err(IntegrityError::Io {
            path: label.to_string(),
            source: e,
        }),
    }
}

fn hash_file(path: &Path, rel: &str, buf: &mut [u8]) -> Result<String, IntegrityError> {
    let mut file = File::open(path).map_err(|e| IntegrityError::Io {
        path: rel.to_string(),
        source: e,
    })?;
    let mut hasher = Sha256::new();
    loop {
        let n = file.read(buf).map_err(|e| IntegrityError::Io {
            path: rel.to_string(),
            source: e,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_hex_lower(&hasher.finalize()))
}

fn collect_files(root: &Path, prefix: &str, out: &mut Vec<String>) -> Result<(), IntegrityError> {
    let dir = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(prefix)
    };
    let entries = fs::read_dir(&dir).map_err(|e| IntegrityError::Io {
        path: if prefix.is_empty() {
            ".".to_string()
        } else {
            prefix.to_string()
        },
        source: e,
    })?;

    let mut children = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| IntegrityError::Io {
            path: if prefix.is_empty() {
                ".".to_string()
            } else {
                prefix.to_string()
            },
            source: e,
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}\\{name}")
        };
        let ft = entry.file_type().map_err(|e| IntegrityError::Io {
            path: rel.clone(),
            source: e,
        })?;
        children.push((rel, ft));
    }
    children.sort_by(|a, b| cmp_ordinal_ignore_case(&a.0, &b.0));

    for (rel, ft) in children {
        if ft.is_dir() {
            collect_files(root, &rel, out)?;
        } else {
            if prefix.is_empty() && is_allowed_root_file(&rel) {
                continue;
            }
            out.push(rel);
        }
    }
    Ok(())
}

fn check_unlisted(
    root: &Path,
    prefix: &str,
    listed: &HashSet<String>,
) -> Result<(), IntegrityError> {
    let dir = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(prefix)
    };
    let entries = fs::read_dir(&dir).map_err(|e| IntegrityError::Io {
        path: if prefix.is_empty() {
            ".".to_string()
        } else {
            prefix.to_string()
        },
        source: e,
    })?;

    let mut children = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| IntegrityError::Io {
            path: if prefix.is_empty() {
                ".".to_string()
            } else {
                prefix.to_string()
            },
            source: e,
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}\\{name}")
        };
        let ft = entry.file_type().map_err(|e| IntegrityError::Io {
            path: rel.clone(),
            source: e,
        })?;
        children.push((rel, ft));
    }
    children.sort_by(|a, b| cmp_ordinal_ignore_case(&a.0, &b.0));

    for (rel, ft) in children {
        if ft.is_dir() {
            check_unlisted(root, &rel, listed)?;
        } else {
            if prefix.is_empty() && is_allowed_root_file(&rel) {
                continue;
            }
            if !listed.contains(&rel.to_ascii_lowercase()) {
                return Err(IntegrityError::Unlisted(rel));
            }
        }
    }
    Ok(())
}

fn is_allowed_root_file(rel: &str) -> bool {
    rel.eq_ignore_ascii_case(INTEGRITY_JSON)
        || rel.eq_ignore_ascii_case(INTEGRITY_SIG_JSON)
        || rel.eq_ignore_ascii_case(INSTALL_MARKER)
        || is_trust_file_name(rel)
}

fn validate_relative_path(path: &str) -> Result<(), IntegrityError> {
    if path.is_empty() {
        return Err(IntegrityError::BadManifest(
            "file path must not be empty".to_string(),
        ));
    }
    if path.contains('\0') {
        return Err(IntegrityError::BadManifest(
            "file path must not contain NUL".to_string(),
        ));
    }
    if path.contains('/') {
        return Err(IntegrityError::BadManifest(format!(
            "file path must use '\\' separators: '{path}'"
        )));
    }
    if path.starts_with('\\') || path.ends_with('\\') {
        return Err(IntegrityError::BadManifest(format!(
            "file path must not start or end with '\\': '{path}'"
        )));
    }
    if path.contains(':') {
        return Err(IntegrityError::BadManifest(format!(
            "file path must not contain drive or ':' : '{path}'"
        )));
    }
    for seg in path.split('\\') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(IntegrityError::BadManifest(format!(
                "invalid path segment in '{path}'"
            )));
        }
    }
    Ok(())
}

fn validate_single_filename(name: &str) -> Result<(), IntegrityError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('\0')
        || name.contains('\\')
        || name.contains('/')
        || name.contains(':')
    {
        return Err(IntegrityError::BadManifest(format!(
            "invalid installer filename '{name}'"
        )));
    }
    Ok(())
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn cmp_ordinal_ignore_case(a: &str, b: &str) -> Ordering {
    let mut ia = a.chars().map(|c| c.to_ascii_lowercase());
    let mut ib = b.chars().map(|c| c.to_ascii_lowercase());
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) => {
                let ord = ca.cmp(&cb);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn append_integrity_log(
    home: &Path,
    root: &Path,
    kind: ProgramKind,
    err: &IntegrityError,
    dev_mode_not_enforced: bool,
) {
    let logs_dir = DataPaths::logs_dir(home);
    let _ = fs::create_dir_all(&logs_dir);
    let log_path = logs_dir.join("integrity.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let kind_str = match kind {
            ProgramKind::Gui => "gui",
            ProgramKind::Headless => "headless",
        };
        if dev_mode_not_enforced {
            let _ = writeln!(
                f,
                "{} [{kind_str}] root={} error={err} (dev mode: not enforced)",
                utc_now(),
                root.display()
            );
        } else {
            let _ = writeln!(
                f,
                "{} [{kind_str}] root={} error={err}",
                utc_now(),
                root.display()
            );
        }
    }
}

fn append_revoked_startup_log(home: &Path, root: &Path, kind: ProgramKind, keyid: &str) {
    let logs_dir = DataPaths::logs_dir(home);
    let _ = fs::create_dir_all(&logs_dir);
    let log_path = logs_dir.join("integrity.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let kind_str = match kind {
            ProgramKind::Gui => "gui",
            ProgramKind::Headless => "headless",
        };
        let _ = writeln!(
            f,
            "{} [{kind_str}] root={} warning=release-key-revoked keyid={keyid}",
            utc_now(),
            root.display()
        );
    }
}

fn append_trust_log(home: &Path, version: u64, reason: &str) {
    let logs_dir = DataPaths::logs_dir(home);
    let _ = fs::create_dir_all(&logs_dir);
    let log_path = logs_dir.join("integrity.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(
            f,
            "{} [trust] ignored stored trust v{version}: {reason}",
            utc_now()
        );
    }
}

fn append_driver_dump_removed_log(home: &Path, root: &Path, path: &Path) {
    let logs_dir = DataPaths::logs_dir(home);
    let _ = fs::create_dir_all(&logs_dir);
    let log_path = logs_dir.join("integrity.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let rel = path.strip_prefix(root).unwrap_or(path);
        let _ = writeln!(
            f,
            "{} [cleanup] root={} removed known driver dump {}",
            utc_now(),
            root.display(),
            rel.display()
        );
    }
}

fn utc_now() -> String {
    let st = unsafe { GetSystemTime() };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

fn show_error_dialog(msg: &str) {
    let title: Vec<u16> = OsString::from("BetterRecall")
        .encode_wide()
        .chain(Some(0))
        .collect();
    let body: Vec<u16> = OsString::from(msg).encode_wide().chain(Some(0)).collect();
    unsafe {
        let _ = MessageBoxW(
            Some(HWND::default()),
            PCWSTR(body.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(test)]
mod dev_mode_tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("br-int-devmode-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn dev_mode_relaxes_changed_file_and_logs_marker_but_not_revoked_key() {
        let changed = CheckOutcome::Failed(IntegrityError::Changed("BetterRecall.Agent.exe".into()));
        assert_eq!(enforce_decision(&changed, false), EnforceAction::Exit(INTEGRITY_EXIT_CODE));
        assert_eq!(enforce_decision(&changed, true), EnforceAction::AllowDevModeNotEnforced);

        let revoked = CheckOutcome::Failed(IntegrityError::BadSignature(
            TrustError::RevokedKey.to_string(),
        ));
        assert_eq!(enforce_decision(&revoked, false), EnforceAction::Exit(INTEGRITY_EXIT_CODE));
        assert_eq!(enforce_decision(&revoked, true), EnforceAction::Exit(INTEGRITY_EXIT_CODE));

        assert_eq!(enforce_decision(&CheckOutcome::Skipped, false), EnforceAction::Allow);
        assert_eq!(enforce_decision(&CheckOutcome::Skipped, true), EnforceAction::Allow);
    }

    #[test]
    fn enforce_outcome_reads_settings_json_and_logs_dev_mode_not_enforced() {
        let home = temp_home("enforce");
        let root = home.join("install");
        fs::create_dir_all(&root).unwrap();

        // Without developer.mode: exits (regardless of machine flag).
        fs::write(DataPaths::settings_file(&home), r#"{"developer":{"mode":false}}"#).unwrap();
        let (action_off, _) = br_contracts::developer::with_machine_flag_override(false, || {
            enforce_outcome_in(
                &home,
                &root,
                ProgramKind::Headless,
                CheckOutcome::Failed(IntegrityError::Changed("foo.exe".into())),
            )
        });
        assert_eq!(action_off, EnforceAction::Exit(INTEGRITY_EXIT_CODE));

        let (action_flag_only, _) = br_contracts::developer::with_machine_flag_override(true, || {
            enforce_outcome_in(
                &home,
                &root,
                ProgramKind::Headless,
                CheckOutcome::Failed(IntegrityError::Changed("foo.exe".into())),
            )
        });
        assert_eq!(action_flag_only, EnforceAction::Exit(INTEGRITY_EXIT_CODE));

        // With developer.mode = true but machine flag absent: still exits (normal enforcement).
        fs::write(DataPaths::settings_file(&home), r#"{"developer":{"mode":true}}"#).unwrap();
        let (action_mode_only, _) =
            br_contracts::developer::with_machine_flag_override(false, || {
                enforce_outcome_in(
                    &home,
                    &root,
                    ProgramKind::Headless,
                    CheckOutcome::Failed(IntegrityError::Changed("foo.exe".into())),
                )
            });
        assert_eq!(action_mode_only, EnforceAction::Exit(INTEGRITY_EXIT_CODE));

        // With developer.mode = true AND machine flag present: returns AllowDevModeNotEnforced and logs marker.
        let (action_on, _) = br_contracts::developer::with_machine_flag_override(true, || {
            enforce_outcome_in(
                &home,
                &root,
                ProgramKind::Headless,
                CheckOutcome::Failed(IntegrityError::Changed("foo.exe".into())),
            )
        });
        assert_eq!(action_on, EnforceAction::AllowDevModeNotEnforced);
        let log = fs::read_to_string(DataPaths::logs_dir(&home).join("integrity.log")).unwrap();
        assert!(
            log.contains("dev mode: not enforced"),
            "expected dev mode marker in integrity.log, got: {log}"
        );

        // Revoked key still exits even when Developer Mode is active.
        let (action_revoked, _) = br_contracts::developer::with_machine_flag_override(true, || {
            enforce_outcome_in(
                &home,
                &root,
                ProgramKind::Headless,
                CheckOutcome::Failed(IntegrityError::BadSignature(
                    TrustError::RevokedKey.to_string(),
                )),
            )
        });
        assert_eq!(action_revoked, EnforceAction::Exit(INTEGRITY_EXIT_CODE));

        let _ = fs::remove_dir_all(&home);
    }
}
