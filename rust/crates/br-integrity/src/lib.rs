// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Install-folder integrity checking and update manifest signing/verification (R8/R9/R10, stages I7/K2).

use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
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

mod emergency;
mod eval;
pub use emergency::*;
pub use eval::EVAL_OWNER;

pub const INTEGRITY_JSON: &str = "integrity.json";
pub const INTEGRITY_SIG_JSON: &str = "integrity.sig.json";
pub const INSTALL_MARKER: &str = ".install";
pub const UPDATE_JSON: &str = "update.json";
pub const UPDATE_SIG_JSON: &str = "update.sig.json";
pub const UPDATE_PQ_SIG_JSON: &str = "update.pq.sig.json";
pub const MANIFEST_FORMAT: u32 = 1;
pub const INTEGRITY_EXIT_CODE: i32 = 86;
pub const INTEGRITY_IO_EXIT_CODE: i32 = 87;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustRoot {
    pub trust_bytes: Vec<u8>,
    pub sig_bytes: Vec<u8>,
}

impl TrustRoot {
    pub fn new(trust_bytes: Vec<u8>, sig_bytes: Vec<u8>) -> Self {
        Self {
            trust_bytes,
            sig_bytes,
        }
    }

    pub fn from_dir(dir: &Path) -> Result<Self, IntegrityError> {
        let trust_bytes = read_required_file(&dir.join("trust-1.json"), "trust-1.json")?;
        let sig_bytes = read_required_file(&dir.join("trust-1.sig.json"), "trust-1.sig.json")?;
        Ok(Self {
            trust_bytes,
            sig_bytes,
        })
    }

    pub fn is_pq(&self) -> bool {
        TrustFile::from_bytes(&self.trust_bytes)
            .map(|t| t.format == br_trust::TRUST_FORMAT_PQ)
            .unwrap_or(false)
    }

    pub fn is_eval(&self) -> bool {
        TrustFile::from_bytes(&self.trust_bytes)
            .is_ok_and(|t| t.keys.values().any(|k| k.owner.as_deref() == Some(EVAL_OWNER)))
    }

    pub fn local_trust_dir(&self, home: &Path) -> PathBuf {
        if self.is_eval() {
            DataPaths::trust_eval_dir(home)
        } else if self.is_pq() {
            DataPaths::trust_pq_dir(home)
        } else {
            DataPaths::trust_dir(home)
        }
    }

    pub fn remote_trust_stem(&self) -> &'static str {
        if self.is_pq() { "trust-pq" } else { "trust" }
    }

    pub fn update_sig_asset(&self) -> &'static str {
        if self.is_pq() { UPDATE_PQ_SIG_JSON } else { UPDATE_SIG_JSON }
    }

    pub fn verify_v1(&self, now: SystemTime) -> Result<VerifiedTrust, IntegrityError> {
        let v1_sig = SigFile::from_bytes(&self.sig_bytes).map_err(|e| {
            IntegrityError::BadSignature(format!("trust-1.sig.json invalid: {e}"))
        })?;
        br_trust::verify_chain(&self.trust_bytes, &v1_sig, &[], now)
            .map_err(|e| IntegrityError::BadSignature(format!("trust-1.json invalid: {e}")))
    }
}

pub fn embedded_trust_root_bytes() -> Option<(&'static [u8], &'static [u8])> {
    EMBEDDED_TRUST_ROOT
}

pub fn embedded_trust_root() -> Option<TrustRoot> {
    EMBEDDED_TRUST_ROOT.map(|(t, s)| TrustRoot::new(t.to_vec(), s.to_vec()))
}

pub fn is_release_build() -> bool {
    EMBEDDED_TRUST_ROOT.is_some()
}

pub fn is_eval_build() -> bool {
    static EVAL: OnceLock<bool> = OnceLock::new();
    *EVAL.get_or_init(|| embedded_trust_root().is_some_and(|r| r.is_eval()))
}

pub fn startup_key_revoked() -> bool {
    STARTUP_REVOKED_KEY.load(AtomicOrdering::Acquire)
}

pub fn startup_dev_mode_bypassed() -> bool {
    STARTUP_DEV_MODE_BYPASSED.load(AtomicOrdering::Acquire)
}

pub fn startup_signed_by() -> Option<String> {
    STARTUP_SIGNED_BY
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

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

pub fn is_trust_file_name(name: &str) -> bool {
    parse_trust_filename(name).is_some() || parse_trust_sig_filename(name).is_some()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrityManifest {
    pub format: u32,
    pub version: String,
    pub files: Vec<ManifestFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateManifest {
    pub format: u32,
    pub version: String,
    pub installer: String,
    pub size: u64,
    pub sha256: String,
}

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
    pub fn offending_path(&self) -> &str {
        match self {
            Self::Missing(p) | Self::Changed(p) | Self::Unlisted(p) => p,
            Self::BadSignature(_) => INTEGRITY_SIG_JSON,
            Self::BadManifest(_) => INTEGRITY_JSON,
            Self::Io { path, .. } => path,
        }
    }

    pub fn is_revoked_key(&self) -> bool {
        matches!(self, Self::BadSignature(msg) if msg.contains(&TrustError::RevokedKey.to_string()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnforceAction {
    Allow,
    AllowDevModeNotEnforced,
    Exit(i32),
}

// PRIVACY: developer mode cannot bypass a revoked signing key; only non-revoked integrity failures are relaxed.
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

#[derive(Debug)]
pub enum CheckOutcome {
    Skipped,
    Ok(SignedBy),
    Failed(IntegrityError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramKind {
    Gui,
    Headless,
}

impl IntegrityManifest {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, IntegrityError> {
        let manifest: Self = parse_manifest_json(bytes, "manifest must not have a UTF-8 BOM")?;
        manifest.validate()?;
        Ok(manifest)
    }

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

    pub fn to_bytes(&self) -> Result<Vec<u8>, IntegrityError> {
        self.validate()?;
        manifest_json_bytes(self)
    }
}

impl UpdateManifest {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, IntegrityError> {
        let manifest: Self =
            parse_manifest_json(bytes, "update manifest must not have a UTF-8 BOM")?;
        manifest.validate()?;
        Ok(manifest)
    }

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

    pub fn to_bytes(&self) -> Result<Vec<u8>, IntegrityError> {
        self.validate()?;
        manifest_json_bytes(self)
    }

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
            load_extra_chain(v1, &v1_sig, &embedded.trust, &[dir], now, on_stored_error)
        }
        _ => None,
    };

    Ok(br_trust::newer_of(stored, embedded))
}

pub fn load_trust_from_dirs(
    v1: &TrustRoot,
    home_dir: &Path,
    install_dir: &Path,
    now: SystemTime,
    on_stored_error: &mut dyn FnMut(u64, &str),
) -> Result<VerifiedTrust, IntegrityError> {
    let from_home = load_trust_from_dir(v1, Some(home_dir), now, on_stored_error)?;
    let from_install = load_trust_from_dir(v1, Some(install_dir), now, on_stored_error)?;
    let best = br_trust::newer_of(Some(from_home), from_install);

    let dirs: Vec<&Path> = [home_dir, install_dir].into_iter().filter(|d| d.is_dir()).collect();
    let newer_on_disk = dirs
        .iter()
        .filter_map(|d| collect_trust_versions(d, 2).ok())
        .flatten()
        .any(|(ver, _)| ver > best.trust.version);
    if !newer_on_disk {
        return Ok(best);
    }
    let v1_sig = SigFile::from_bytes(&v1.sig_bytes).map_err(|e| {
        IntegrityError::BadSignature(format!("embedded trust-1.sig.json invalid: {e}"))
    })?;
    let v1_trust = br_trust::verify_chain(&v1.trust_bytes, &v1_sig, &[], now)
        .map_err(|e| IntegrityError::BadSignature(format!("embedded trust-1.json invalid: {e}")))?;
    let merged = load_extra_chain(v1, &v1_sig, &v1_trust.trust, &dirs, now, &mut |_, _| {});
    Ok(br_trust::newer_of(merged, best))
}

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

pub fn load_startup_trust_with_root(
    v1: &TrustRoot,
    home: &Path,
    install_dir: &Path,
    now: SystemTime,
) -> Result<VerifiedTrust, IntegrityError> {
    load_trust_from_dirs(v1, &v1.local_trust_dir(home), install_dir, now, &mut |ver, reason| {
        append_trust_log(home, ver, reason);
    })
}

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
    dirs: &[&Path],
    now: SystemTime,
    on_stored_error: &mut dyn FnMut(u64, &str),
) -> Option<VerifiedTrust> {
    let mut versions = Vec::new();
    for dir in dirs {
        match collect_trust_versions(dir, 2) {
            Ok(found) => versions.extend(found),
            Err(e) => on_stored_error(0, &e.to_string()),
        }
    }
    if versions.is_empty() {
        return None;
    }
    versions.sort_by_key(|(v, _)| *v);

    let mut loaded: Vec<(u64, Vec<u8>, SigFile)> = Vec::with_capacity(versions.len());
    let mut prev = v1_trust.clone();
    let mut failed = false;
    for (ver, path) in &versions {
        if *ver == prev.version {
            continue;
        }
        if *ver != prev.version + 1 {
            if failed {
                break;
            }
            on_stored_error(*ver, "trust file version is not the next version in sequence");
            break;
        }
        let trust_bytes = match fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                on_stored_error(*ver, &format!("could not read trust-{ver}.json: {e}"));
                failed = true;
                continue;
            }
        };
        let sig_name = format!("trust-{ver}.sig.json");
        let sig = match fs::read(path.with_file_name(&sig_name))
            .map_err(|e| format!("could not read {sig_name}: {e}"))
            .and_then(|b| SigFile::from_bytes(&b).map_err(|e| e.to_string()))
        {
            Ok(s) => s,
            Err(e) => {
                on_stored_error(*ver, &e);
                failed = true;
                continue;
            }
        };
        match br_trust::verify_next(&prev, &trust_bytes, &sig) {
            Ok(next) => prev = next,
            Err(step_err) => {
                on_stored_error(*ver, &step_err.to_string());
                failed = true;
                continue;
            }
        }
        failed = false;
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

pub fn sign_update_manifest(
    manifest: &UpdateManifest,
    private_key_pem: &str,
) -> Result<(Vec<u8>, Vec<u8>), IntegrityError> {
    let bytes = manifest.to_bytes()?;
    let sig = sign_manifest(&bytes, private_key_pem)?;
    Ok((bytes, sig))
}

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

pub fn check_dir(
    root: &Path,
    trust: &VerifiedTrust,
    purpose: Purpose,
) -> Result<SignedBy, IntegrityError> {
    check_dir_with_exempt(root, trust, purpose, &[])
}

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

    let mut buf = vec![0u8; HASH_BUF_LEN];
    for idx in present_indices {
        let entry = &manifest.files[idx];
        let full = root.join(&entry.path);
        let actual = hash_file(&full, &entry.path, &mut buf)?;
        if actual != entry.sha256 {
            return Err(IntegrityError::Changed(entry.path.clone()));
        }
    }

    let listed: HashSet<String> = manifest
        .files
        .iter()
        .map(|f| f.path.to_ascii_lowercase())
        .collect();
    check_unlisted(root, "", &listed)?;

    Ok(signed_by)
}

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

pub fn read_install_signer(
    root: &Path,
    trust: &VerifiedTrust,
) -> Result<SignedBy, IntegrityError> {
    let (_manifest, signed_by) = read_and_verify_manifest(root, trust, Purpose::Startup)?;
    Ok(signed_by)
}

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

pub fn check_install(root: &Path) -> CheckOutcome {
    let v1 = embedded_trust_root();
    check_install_in(root, &DataPaths::home(), v1.as_ref(), SystemTime::now())
}

pub fn log_failure(root: &Path, kind: ProgramKind, err: &IntegrityError) {
    let home = DataPaths::home();
    log_failure_in(&home, root, kind, err);
}

pub fn log_failure_in(home: &Path, root: &Path, kind: ProgramKind, err: &IntegrityError) {
    append_integrity_log(home, root, kind, err, false);
}

pub fn log_failure_dev_mode(root: &Path, kind: ProgramKind, err: &IntegrityError) {
    let home = DataPaths::home();
    log_failure_dev_mode_in(&home, root, kind, err);
}

pub fn log_failure_dev_mode_in(home: &Path, root: &Path, kind: ProgramKind, err: &IntegrityError) {
    append_integrity_log(home, root, kind, err, true);
}

pub fn log_driver_dump_removed_in(home: &Path, root: &Path, path: &Path) {
    append_driver_dump_removed_log(home, root, path);
}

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

pub fn enforce_or_exit(root: &Path, kind: ProgramKind) {
    let Some(v1) = embedded_trust_root() else {
        return;
    };
    let home = DataPaths::home();
    let removed = remove_known_driver_dumps(root);
    if !removed.is_empty() {
        for path in &removed {
            append_driver_dump_removed_log(&home, root, path);
        }
    }
    let outcome = check_install_in(root, &home, Some(&v1), SystemTime::now());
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

pub fn failure_message(err: &IntegrityError) -> String {
    format!(
        "BetterRecall's files were changed or are damaged ({}). Reinstall BetterRecall.",
        err.offending_path()
    )
}

pub fn failure_message_for(rel_path: &str) -> String {
    format!("BetterRecall's files were changed or are damaged ({rel_path}). Reinstall BetterRecall.")
}

pub fn show_failure_dialog(msg: &str) {
    show_error_dialog(msg);
}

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

fn manifest_json_bytes<T: serde::Serialize>(manifest: &T) -> Result<Vec<u8>, IntegrityError> {
    let mut bytes = serde_json::to_vec(manifest)
        .map_err(|e| IntegrityError::BadManifest(format!("serialize failed: {e}")))?;
    bytes.push(b'\n');
    Ok(bytes)
}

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
    // SAFETY: GetSystemTime has no preconditions and returns a plain SYSTEMTIME value.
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
    // SAFETY: body and title are NUL-terminated UTF-16 strings that outlive the modal MessageBoxW call.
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
        let _why = br_testwhy::why!("caab73c: Developer Mode relaxes non-revoked integrity failures but must never bypass a revoked signing key (PRIVACY lib.rs:248, agents.md 3.9)");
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
        let _why = br_testwhy::why!("f5fa109: Developer Mode integrity bypass needs both developer.mode and HKLM flag, logs marker, and never bypasses RevokedKey (PRIVACY lib.rs:248)");
        let home = temp_home("enforce");
        let root = home.join("install");
        fs::create_dir_all(&root).unwrap();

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
