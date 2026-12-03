// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Release key trust chain verification, canonical trust/signature formats, and ECDSA P-256
//! signing helpers for BetterRecall (stage K1). Implements the offline root-of-trust model
//! (threshold root keys signing monotonic trust files that list active, retired, and revoked
//! release keys with per-maintainer owners and channel limits) without network or OS APIs;
//! see `docs\key-trust.md` and `docs\v0.4.2-plan.md` sections 5-6.

mod base64;
mod canonical;
pub mod pq;
mod time;

#[cfg(feature = "testkit")]
pub mod testkit;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::{self, Write as _};
use std::time::SystemTime;

use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use time::parse_rfc3339_utc;

/// Classical trust file format (ECDSA P-256 only), read by every version.
pub const TRUST_FORMAT: u32 = 1;
/// 0.4.5 hybrid trust file format (`trust-pq-N.json`): every key also has an ML-DSA-65 half and
/// every signature needs both halves.
pub const TRUST_FORMAT_PQ: u32 = 2;
/// Release signature threshold currently enforced (`release.threshold` exists for future multi-sig).
pub const RELEASE_THRESHOLD_V1: u32 = 1;
/// Maximum number of release keys that may be `active` at the same time.
pub const MAX_ACTIVE_RELEASE_KEYS: usize = 8;
/// Raw ECDSA P-256 IEEE P1363 signature length (`r || s`).
pub const SIGNATURE_LEN: usize = 64;

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Error returned by trust parsing, validation, chain verification, or signature checks.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TrustError {
    #[error("too few valid signatures: need {need}, got {got}")]
    TooFewSignatures { need: u32, got: u32 },

    #[error("trust file version is not the next version in sequence")]
    VersionNotNext,

    #[error("trust file has expired")]
    Expired,

    #[error("signing key is not known in the current trust file")]
    UnknownKey,

    #[error("signing key has been revoked")]
    RevokedKey,

    #[error("signing key has been retired")]
    RetiredKey,

    #[error("signing key is not allowed for this release channel")]
    ChannelNotAllowed,

    #[error("signature verification failed")]
    BadSignature,

    #[error("invalid trust format: {0}")]
    BadFormat(String),
}

/// Root key threshold and active root key IDs in a [`TrustFile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RootSet {
    pub threshold: u32,
    pub keys: Vec<String>,
}

/// Release signing policy in a [`TrustFile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleasePolicy {
    pub threshold: u32,
}

/// Key role inside [`TrustFile::keys`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Root,
    Release,
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Root => f.write_str("root"),
            Self::Release => f.write_str("release"),
        }
    }
}

/// Lifecycle state of a release key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyStatus {
    Active,
    Retired,
    Revoked,
}

impl fmt::Display for KeyStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Active => f.write_str("active"),
            Self::Retired => f.write_str("retired"),
            Self::Revoked => f.write_str("revoked"),
        }
    }
}

/// Required reason recorded when a release key is revoked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RevokeReason {
    Compromised,
    LostPossiblyStolen,
}

impl fmt::Display for RevokeReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compromised => f.write_str("compromised"),
            Self::LostPossiblyStolen => f.write_str("lost-possibly-stolen"),
        }
    }
}

/// One key entry inside [`TrustFile::keys`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeyEntry {
    pub role: Role,
    pub public: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<KeyStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<RevokeReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<Vec<String>>,
    /// 0.4.5: base64 ML-DSA-65 public key; required in format 2, absent in format 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mldsa65: Option<String>,
}

impl KeyEntry {
    /// Returns whether this release key may sign updates for `channel` (`"dev"` or `"stable"`).
    pub fn allows_channel(&self, channel: &str) -> bool {
        if channel != "dev" && channel != "stable" {
            return false;
        }
        match &self.channels {
            None => true,
            Some(allowed) => allowed.iter().any(|c| c == channel),
        }
    }
}

/// Signed trust document (`trust-N.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrustFile {
    pub format: u32,
    pub version: u64,
    pub expires: String,
    pub root: RootSet,
    pub release: ReleasePolicy,
    pub keys: BTreeMap<String, KeyEntry>,
}

/// Signature envelope (`trust-N.sig.json`, `integrity.sig.json`, `update.sig.json`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SigFile {
    pub signatures: Vec<SigEntry>,
}

/// One ECDSA P-256 signature entry inside [`SigFile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SigEntry {
    pub keyid: String,
    /// Base64-encoded raw 64-byte IEEE P1363 signature (`r || s`).
    pub sig: String,
    /// 0.4.5: base64 ML-DSA-65 signature over the same bytes (hybrid `*.pq.sig.json` and
    /// `trust-pq-N.sig.json` only; never in the classical files 0.4.4 and older read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mldsa65: Option<String>,
}

/// Verification context that decides which release key statuses, channels, and expiry rules apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// Startup install integrity check (`integrity.json`): accepts `active` and `retired`;
    /// accepts `revoked` with `revoked_warning: true`.
    Startup,
    /// Installer payload check: accepts `active` and `retired`; rejects `revoked`.
    Installer,
    /// Update feed check (`update.json`): accepts `active` only, rejects expired trust, and
    /// requires the key's `channels` to allow `channel`.
    Update { channel: String },
}

/// Signer metadata returned when [`VerifiedTrust::check_release_signature`] accepts a signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedBy {
    pub keyid: String,
    pub owner: String,
    pub status: KeyStatus,
    pub revoked_warning: bool,
}

/// Highest verified trust file from a chain together with its expiry status at check time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedTrust {
    pub trust: TrustFile,
    pub expired: bool,
}

impl TrustFile {
    /// Parses UTF-8 JSON bytes (rejecting a UTF-8 BOM and unknown `format`) and runs [`Self::validate`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, TrustError> {
        let trust: Self = parse_json_no_bom(bytes, "trust file must not have a UTF-8 BOM")?;
        trust.validate()?;
        Ok(trust)
    }

    /// Validates all structural, key-ID, role, status, channel, and threshold invariants.
    pub fn validate(&self) -> Result<(), TrustError> {
        if self.format != TRUST_FORMAT && self.format != TRUST_FORMAT_PQ {
            return Err(TrustError::BadFormat(format!(
                "unsupported trust format {} (expected {TRUST_FORMAT} or {TRUST_FORMAT_PQ})",
                self.format
            )));
        }
        if self.version < 1 {
            return Err(TrustError::BadFormat(
                "trust version must be >= 1".to_string(),
            ));
        }
        parse_rfc3339_utc(&self.expires)?;

        if self.release.threshold != RELEASE_THRESHOLD_V1 {
            return Err(TrustError::BadFormat(format!(
                "unsupported release.threshold {} (only {RELEASE_THRESHOLD_V1} is currently supported)",
                self.release.threshold
            )));
        }

        if self.root.keys.is_empty() {
            return Err(TrustError::BadFormat(
                "root.keys must not be empty".to_string(),
            ));
        }
        let mut root_seen = HashSet::with_capacity(self.root.keys.len());
        for root_id in &self.root.keys {
            if !root_seen.insert(root_id.as_str()) {
                return Err(TrustError::BadFormat(format!(
                    "duplicate keyid '{root_id}' in root.keys"
                )));
            }
        }
        if self.root.threshold < 1 || (self.root.threshold as usize) > self.root.keys.len() {
            return Err(TrustError::BadFormat(format!(
                "root.threshold {} out of range for {} root keys",
                self.root.threshold,
                self.root.keys.len()
            )));
        }

        let mut active_release_count: usize = 0;

        for (map_id, entry) in &self.keys {
            let derived = keyid(&entry.public)?;
            if map_id != &derived {
                return Err(TrustError::BadFormat(format!(
                    "key map id '{map_id}' does not match public key id '{derived}'"
                )));
            }
            match (self.format, &entry.mldsa65) {
                (TRUST_FORMAT_PQ, Some(p)) => pq::check_public(p)?,
                (TRUST_FORMAT_PQ, None) => {
                    return Err(TrustError::BadFormat(format!(
                        "key '{map_id}' needs an mldsa65 public key in a format {TRUST_FORMAT_PQ} trust file"
                    )));
                }
                (_, Some(_)) => {
                    return Err(TrustError::BadFormat(format!(
                        "key '{map_id}' must not have mldsa65 in a format {TRUST_FORMAT} trust file"
                    )));
                }
                (_, None) => {}
            }

            match entry.role {
                Role::Root => {
                    if entry.status.is_some() {
                        return Err(TrustError::BadFormat(format!(
                            "root key '{map_id}' must not have a status field"
                        )));
                    }
                    if entry.retired.is_some()
                        || entry.revoked.is_some()
                        || entry.reason.is_some()
                        || entry.channels.is_some()
                    {
                        return Err(TrustError::BadFormat(format!(
                            "root key '{map_id}' must not have release-only fields"
                        )));
                    }
                }
                Role::Release => {
                    let status = entry.status.ok_or_else(|| {
                        TrustError::BadFormat(format!(
                            "release key '{map_id}' must have a status field"
                        ))
                    })?;
                    let owner = entry.owner.as_deref().unwrap_or("").trim();
                    if owner.is_empty() {
                        return Err(TrustError::BadFormat(format!(
                            "release key '{map_id}' must have a non-empty owner"
                        )));
                    }

                    match status {
                        KeyStatus::Active => {
                            if entry.revoked.is_some()
                                || entry.reason.is_some()
                                || entry.retired.is_some()
                            {
                                return Err(TrustError::BadFormat(format!(
                                    "active release key '{map_id}' must not have retired/revoked/reason fields"
                                )));
                            }
                            active_release_count += 1;
                        }
                        KeyStatus::Retired => {
                            if entry.revoked.is_some() || entry.reason.is_some() {
                                return Err(TrustError::BadFormat(format!(
                                    "retired release key '{map_id}' must not have revoked/reason fields"
                                )));
                            }
                        }
                        KeyStatus::Revoked => {
                            if entry.revoked.is_none() || entry.reason.is_none() {
                                return Err(TrustError::BadFormat(format!(
                                    "revoked release key '{map_id}' must specify both revoked version and reason"
                                )));
                            }
                        }
                    }

                    if let Some(channels) = &entry.channels {
                        if channels.is_empty() {
                            return Err(TrustError::BadFormat(format!(
                                "release key '{map_id}' has empty channels list"
                            )));
                        }
                        let mut ch_seen = HashSet::with_capacity(channels.len());
                        for ch in channels {
                            if ch != "dev" && ch != "stable" {
                                return Err(TrustError::BadFormat(format!(
                                    "release key '{map_id}' has unknown channel '{ch}' (expected 'dev' or 'stable')"
                                )));
                            }
                            if !ch_seen.insert(ch.as_str()) {
                                return Err(TrustError::BadFormat(format!(
                                    "release key '{map_id}' has duplicate channel '{ch}'"
                                )));
                            }
                        }
                    }
                }
            }
        }

        if active_release_count > MAX_ACTIVE_RELEASE_KEYS {
            return Err(TrustError::BadFormat(format!(
                "too many active release keys: {active_release_count} (max {MAX_ACTIVE_RELEASE_KEYS})"
            )));
        }

        for root_id in &self.root.keys {
            match self.keys.get(root_id) {
                Some(entry) if entry.role == Role::Root => {}
                Some(_) => {
                    return Err(TrustError::BadFormat(format!(
                        "root.keys entry '{root_id}' does not have role 'root'"
                    )));
                }
                None => {
                    return Err(TrustError::BadFormat(format!(
                        "root.keys entry '{root_id}' is missing from keys map"
                    )));
                }
            }
        }

        Ok(())
    }

    /// Serializes as canonical compact UTF-8 JSON with object keys sorted at every level,
    /// no BOM, and a single trailing `\n`.
    pub fn to_canonical_bytes(&self) -> Result<Vec<u8>, TrustError> {
        self.validate()?;
        canonical::to_canonical_json_bytes(self)
    }
}

impl SigFile {
    /// Parses a JSON signature file (UTF-8, no BOM).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, TrustError> {
        parse_json_no_bom(bytes, "signature file must not have a UTF-8 BOM")
    }

    /// Serializes as canonical compact UTF-8 JSON with sorted keys and a trailing `\n`.
    pub fn to_canonical_bytes(&self) -> Result<Vec<u8>, TrustError> {
        canonical::to_canonical_json_bytes(self)
    }
}

impl VerifiedTrust {
    /// Looks up a release key by `keyid`, returning its status and entry (root keys return `None`).
    pub fn release_key_status(&self, keyid: &str) -> Option<(KeyStatus, &KeyEntry)> {
        let entry = self.trust.keys.get(keyid)?;
        if entry.role != Role::Release {
            return None;
        }
        entry.status.map(|status| (status, entry))
    }

    /// Checks a release signature (`integrity.sig.json` or `update.sig.json`) over `bytes`
    /// according to the accept/reject rules for `purpose`.
    pub fn check_release_signature(
        &self,
        bytes: &[u8],
        sig: &SigFile,
        purpose: Purpose,
    ) -> Result<SignedBy, TrustError> {
        if matches!(purpose, Purpose::Update { .. }) && self.expired {
            return Err(TrustError::Expired);
        }
        if sig.signatures.is_empty() {
            return Err(TrustError::TooFewSignatures {
                need: self.trust.release.threshold,
                got: 0,
            });
        }

        let mut seen = HashSet::new();
        let mut revoked_startup: Option<SignedBy> = None;
        let mut first_err: Option<TrustError> = None;

        for entry in &sig.signatures {
            if !seen.insert(entry.keyid.as_str()) {
                continue;
            }
            let Some((status, key_entry)) = self.release_key_status(&entry.keyid) else {
                if first_err.is_none() {
                    first_err = Some(TrustError::UnknownKey);
                }
                continue;
            };

            if verify_entry(bytes, entry, key_entry).is_err() {
                if matches!(first_err, None | Some(TrustError::UnknownKey)) {
                    first_err = Some(TrustError::BadSignature);
                }
                continue;
            }

            let owner = key_entry.owner.clone().unwrap_or_default();
            match (&purpose, status) {
                (Purpose::Startup, KeyStatus::Active | KeyStatus::Retired)
                | (Purpose::Installer, KeyStatus::Active | KeyStatus::Retired) => {
                    return Ok(SignedBy {
                        keyid: entry.keyid.clone(),
                        owner,
                        status,
                        revoked_warning: false,
                    });
                }
                (Purpose::Startup, KeyStatus::Revoked) => {
                    if revoked_startup.is_none() {
                        revoked_startup = Some(SignedBy {
                            keyid: entry.keyid.clone(),
                            owner,
                            status,
                            revoked_warning: true,
                        });
                    }
                }
                (Purpose::Installer, KeyStatus::Revoked)
                | (Purpose::Update { .. }, KeyStatus::Revoked) => {
                    if matches!(first_err, None | Some(TrustError::UnknownKey)) {
                        first_err = Some(TrustError::RevokedKey);
                    }
                }
                (Purpose::Update { .. }, KeyStatus::Retired) => {
                    if matches!(first_err, None | Some(TrustError::UnknownKey)) {
                        first_err = Some(TrustError::RetiredKey);
                    }
                }
                (Purpose::Update { channel }, KeyStatus::Active) => {
                    if !key_entry.allows_channel(channel) {
                        if matches!(first_err, None | Some(TrustError::UnknownKey)) {
                            first_err = Some(TrustError::ChannelNotAllowed);
                        }
                        continue;
                    }
                    return Ok(SignedBy {
                        keyid: entry.keyid.clone(),
                        owner,
                        status,
                        revoked_warning: false,
                    });
                }
            }
        }

        if let Some(signed_by) = revoked_startup {
            return Ok(signed_by);
        }
        Err(first_err.unwrap_or(TrustError::UnknownKey))
    }
}

/// Computes the lowercase hex SHA-256 key ID of a P-256 SubjectPublicKeyInfo PEM public key
/// (identical to `br-sign keygen`'s fingerprint).
pub fn keyid(spki_pem: &str) -> Result<String, TrustError> {
    let vk = VerifyingKey::from_public_key_pem(spki_pem.trim())
        .map_err(|e| TrustError::BadFormat(format!("invalid public key PEM: {e}")))?;
    let der = vk
        .to_public_key_der()
        .map_err(|e| TrustError::BadFormat(format!("encoding public key DER: {e}")))?;
    Ok(sha256_hex_lower(der.as_bytes()))
}

/// Verifies that `sig` contains at least `trusted.root.threshold` distinct valid signatures
/// over `file_bytes` from `trusted.root.keys`.
///
/// Duplicate `keyid`s in `sig` are counted once; signatures from keys outside `trusted.root.keys`
/// (including non-root keys or removed root keys) are ignored.
pub fn verify_root(
    file_bytes: &[u8],
    sig: &SigFile,
    trusted: &TrustFile,
) -> Result<(), TrustError> {
    trusted.validate()?;
    let root_ids: HashSet<&str> = trusted.root.keys.iter().map(String::as_str).collect();
    let mut valid_signers: HashSet<&str> = HashSet::new();

    for entry in &sig.signatures {
        if !root_ids.contains(entry.keyid.as_str()) {
            continue;
        }
        if valid_signers.contains(entry.keyid.as_str()) {
            continue;
        }
        let Some(key_entry) = trusted.keys.get(&entry.keyid) else {
            continue;
        };
        if key_entry.role != Role::Root {
            continue;
        }
        if verify_entry(file_bytes, entry, key_entry).is_ok() {
            valid_signers.insert(entry.keyid.as_str());
        }
    }

    let got = valid_signers.len() as u32;
    if got < trusted.root.threshold {
        return Err(TrustError::TooFewSignatures {
            need: trusted.root.threshold,
            got,
        });
    }
    Ok(())
}

/// Verifies the next trust file in a chain against `prev`.
///
/// Enforces `next.version == prev.version + 1`, valid format/invariants on `next`, threshold
/// signatures from `prev`'s root set, and — when the root set or threshold changed — also
/// threshold signatures from `next`'s root set.
pub fn verify_next(
    prev: &TrustFile,
    next_bytes: &[u8],
    next_sig: &SigFile,
) -> Result<TrustFile, TrustError> {
    let next = TrustFile::from_bytes(next_bytes)?;
    let expected = prev
        .version
        .checked_add(1)
        .ok_or(TrustError::VersionNotNext)?;
    if next.version != expected {
        return Err(TrustError::VersionNotNext);
    }
    if next.format != prev.format {
        return Err(TrustError::BadFormat(format!(
            "trust format changed from {} to {} inside one chain",
            prev.format, next.format
        )));
    }

    verify_root(next_bytes, next_sig, prev)?;
    if root_set_differs(&prev.root, &next.root) {
        verify_root(next_bytes, next_sig, &next)?;
    }

    Ok(next)
}

/// Walks a trust chain starting from the embedded version 1 trust file and its signature,
/// returning the newest verified trust file and whether it is expired at `now`.
pub fn verify_chain(
    embedded_v1_bytes: &[u8],
    embedded_v1_sig: &SigFile,
    steps: &[(&[u8], &SigFile)],
    now: SystemTime,
) -> Result<VerifiedTrust, TrustError> {
    let mut current = TrustFile::from_bytes(embedded_v1_bytes)?;
    if current.version != 1 {
        return Err(TrustError::BadFormat(format!(
            "embedded trust root must be version 1, got {}",
            current.version
        )));
    }
    verify_root(embedded_v1_bytes, embedded_v1_sig, &current)?;

    for &(next_bytes, next_sig) in steps {
        current = verify_next(&current, next_bytes, next_sig)?;
    }

    let expires_at = parse_rfc3339_utc(&current.expires)?;
    let expired = now >= expires_at;
    Ok(VerifiedTrust {
        trust: current,
        expired,
    })
}

/// Picks the newer of a verified stored trust file and the verified embedded trust file.
///
/// Never accepts a stored file whose version is lower than or equal to `embedded`'s version.
pub fn newer_of(stored: Option<VerifiedTrust>, embedded: VerifiedTrust) -> VerifiedTrust {
    match stored {
        Some(s) if s.trust.version > embedded.trust.version => s,
        _ => embedded,
    }
}

/// Signs `bytes` with a PKCS#8 P-256 private key PEM, returning a [`SigEntry`] with key ID and
/// base64-encoded 64-byte IEEE P1363 signature.
pub fn sign_bytes(bytes: &[u8], private_pkcs8_pem: &str) -> Result<SigEntry, TrustError> {
    let signing_key = SigningKey::from_pkcs8_pem(private_pkcs8_pem.trim())
        .map_err(|e| TrustError::BadFormat(format!("invalid private key PEM: {e}")))?;
    let der = signing_key
        .verifying_key()
        .to_public_key_der()
        .map_err(|e| TrustError::BadFormat(format!("encoding public key DER: {e}")))?;
    let id = sha256_hex_lower(der.as_bytes());
    let sig: Signature = signing_key.sign(bytes);
    let sig_b64 = base64::encode(sig.to_bytes().as_slice());
    Ok(SigEntry {
        keyid: id,
        sig: sig_b64,
        mldsa65: None,
    })
}

/// 0.4.5: hybrid signature entry: the P-256 signature of [`sign_bytes`] plus the ML-DSA-65
/// signature of the key whose seed is `mldsa_seed`.
pub fn sign_bytes_hybrid(
    bytes: &[u8],
    private_pkcs8_pem: &str,
    mldsa_seed: &[u8; pq::SEED_LEN],
) -> Result<SigEntry, TrustError> {
    let mut entry = sign_bytes(bytes, private_pkcs8_pem)?;
    entry.mldsa65 = Some(pq::sign(bytes, mldsa_seed)?);
    Ok(entry)
}

/// Adds `entry` to `sig`, replacing any existing signature entry with the same `keyid`.
pub fn add_signature(sig: &mut SigFile, entry: SigEntry) {
    let mut replaced = false;
    sig.signatures.retain_mut(|existing| {
        if existing.keyid == entry.keyid {
            if !replaced {
                existing.sig = entry.sig.clone();
                existing.mldsa65 = entry.mldsa65.clone();
                replaced = true;
                true
            } else {
                false
            }
        } else {
            true
        }
    });
    if !replaced {
        sig.signatures.push(entry);
    }
}

fn root_set_differs(a: &RootSet, b: &RootSet) -> bool {
    if a.threshold != b.threshold {
        return true;
    }
    let set_a: BTreeSet<&str> = a.keys.iter().map(String::as_str).collect();
    let set_b: BTreeSet<&str> = b.keys.iter().map(String::as_str).collect();
    set_a != set_b
}

/// One signature entry against one key: the P-256 part always; the ML-DSA-65 part too when the
/// key has one (format 2), so a hybrid key never accepts a P-256-only signature.
fn verify_entry(bytes: &[u8], entry: &SigEntry, key: &KeyEntry) -> Result<(), TrustError> {
    verify_p256_sig(bytes, &entry.sig, &key.public)?;
    if let Some(public) = &key.mldsa65 {
        let sig = entry.mldsa65.as_deref().ok_or(TrustError::BadSignature)?;
        pq::verify(bytes, sig, public)?;
    }
    Ok(())
}

fn verify_p256_sig(bytes: &[u8], sig_b64: &str, public_pem: &str) -> Result<(), TrustError> {
    let raw = base64::decode(sig_b64).map_err(|_| TrustError::BadSignature)?;
    if raw.len() != SIGNATURE_LEN {
        return Err(TrustError::BadSignature);
    }
    let vk = VerifyingKey::from_public_key_pem(public_pem.trim())
        .map_err(|_| TrustError::BadSignature)?;
    let sig = Signature::from_slice(&raw).map_err(|_| TrustError::BadSignature)?;
    vk.verify(bytes, &sig).map_err(|_| TrustError::BadSignature)
}

fn parse_json_no_bom<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    bom_msg: &str,
) -> Result<T, TrustError> {
    if bytes.starts_with(&UTF8_BOM) {
        return Err(TrustError::BadFormat(bom_msg.to_string()));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|e| TrustError::BadFormat(format!("invalid UTF-8: {e}")))?;
    serde_json::from_str(text).map_err(|e| TrustError::BadFormat(format!("invalid JSON: {e}")))
}

fn sha256_hex_lower(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}
