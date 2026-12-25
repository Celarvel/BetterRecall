// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! `emergency.json`: the signed mark that a release repairs a critical fault and is installed at once.

use std::path::Path;

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    IntegrityError, MANIFEST_FORMAT, Purpose, SignedBy, TrustRoot, UpdateManifest, VerifiedTrust, encode_hex_lower,
    is_valid_sha256_hex, manifest_json_bytes, parse_manifest_json, validate_header, verify_manifest_signature,
};

pub const EMERGENCY_JSON: &str = "emergency.json";
pub const EMERGENCY_SIG_JSON: &str = "emergency.sig.json";
pub const EMERGENCY_PQ_SIG_JSON: &str = "emergency.pq.sig.json";
pub const EMERGENCY_CLASSES: &[&str] = &["privacy", "data-loss", "security", "other-critical"];
pub const MAX_EMERGENCY_REASON: usize = 120;

const HIDDEN: &[(u32, u32)] = &[
    (0x00, 0x1F), (0x7F, 0x9F), (0xAD, 0xAD), (0x600, 0x605), (0x61C, 0x61C), (0x6DD, 0x6DD), (0x70F, 0x70F),
    (0x890, 0x891), (0x8E2, 0x8E2), (0x180E, 0x180E), (0x200B, 0x200F), (0x2028, 0x202E), (0x2060, 0x206F),
    (0xFEFF, 0xFEFF), (0xFFF0, 0xFFFB), (0x110BD, 0x110BD), (0x110CD, 0x110CD), (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3), (0x1D173, 0x1D17A), (0xE0000, 0xE0FFF),
];

const DOMAIN: &[u8] = b"BetterRecall emergency.json v1\0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmergencyManifest {
    pub format: u32,
    pub version: String,
    pub update_sha256: String,
    pub class: String,
    pub reason: String,
    pub emergency_since: String,
}

impl TrustRoot {
    pub fn emergency_sig_asset(&self) -> &'static str {
        if self.is_pq() { EMERGENCY_PQ_SIG_JSON } else { EMERGENCY_SIG_JSON }
    }
}

impl EmergencyManifest {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, IntegrityError> {
        let m: Self = parse_manifest_json(bytes, "emergency manifest must not have a UTF-8 BOM")?;
        m.validate()?;
        Ok(m)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, IntegrityError> {
        self.validate()?;
        manifest_json_bytes(self)
    }

    pub fn validate(&self) -> Result<(), IntegrityError> {
        let bad = |m: &str| Err(IntegrityError::BadManifest(m.to_string()));
        validate_header(self.format, &self.version)?;
        if !is_valid_sha256_hex(&self.update_sha256) {
            return bad("invalid update.json sha256");
        }
        if !EMERGENCY_CLASSES.contains(&self.class.as_str()) {
            return bad("unknown emergency class");
        }
        let hidden = |c: char| HIDDEN.iter().any(|&(lo, hi)| (lo..=hi).contains(&u32::from(c)));
        if self.reason.trim() != self.reason
            || self.reason.is_empty()
            || self.reason.encode_utf16().count() > MAX_EMERGENCY_REASON
            || self.reason.chars().any(hidden)
        {
            return bad("the emergency reason must be one plain line of 1 to 120 characters (an emoji counts as 2 or more)");
        }
        if self.reason.contains("://") || self.reason.to_lowercase().contains("www.") {
            return bad("the emergency reason must not hold a web address");
        }
        let (Ok(version), Ok(since)) = (Version::parse(&self.version), Version::parse(&self.emergency_since)) else {
            return bad("an emergency version is not valid semver");
        };
        if since > version || !same_line(&since, &version) {
            return bad("emergencySince must be this version or an earlier one with the same major and minor number");
        }
        Ok(())
    }

    pub fn applies_to(&self, installed: &Version) -> bool {
        let (Ok(version), Ok(since)) = (Version::parse(&self.version), Version::parse(&self.emergency_since)) else {
            return false;
        };
        same_line(installed, &version) && same_line(&since, &version) && installed.patch < since.patch && since <= version
    }

    pub fn is_for(&self, update_json: &[u8]) -> Result<(), IntegrityError> {
        let update = UpdateManifest::from_bytes(update_json)?;
        if update.version != self.version || encode_hex_lower(&Sha256::digest(update_json)) != self.update_sha256 {
            return Err(IntegrityError::BadManifest("emergency.json belongs to another update.json".to_string()));
        }
        Ok(())
    }

    pub fn from_update(update_json: &Path, class: &str, reason: &str, since: &str) -> Result<Self, IntegrityError> {
        let bytes = std::fs::read(update_json)
            .map_err(|e| IntegrityError::Io { path: update_json.display().to_string(), source: e })?;
        let update = UpdateManifest::from_bytes(&bytes)?;
        let m = Self {
            format: MANIFEST_FORMAT,
            version: update.version,
            update_sha256: encode_hex_lower(&Sha256::digest(&bytes)),
            class: class.to_string(),
            reason: reason.to_string(),
            emergency_since: since.to_string(),
        };
        m.validate()?;
        Ok(m)
    }
}

pub fn same_line(a: &Version, b: &Version) -> bool {
    a.major == b.major && a.minor == b.minor
}

// PRIVACY: the signature covers these leading bytes too, so no other file signed with the release key counts as an emergency mark, and this one never counts as another file.
pub fn emergency_signed_bytes(manifest_bytes: &[u8]) -> Vec<u8> {
    [DOMAIN, manifest_bytes].concat()
}

pub fn verify_emergency_manifest(
    manifest_bytes: &[u8],
    sig_bytes: &[u8],
    update_json: &[u8],
    trust: &VerifiedTrust,
    channel: &str,
) -> Result<(EmergencyManifest, SignedBy), IntegrityError> {
    let signed_by = verify_manifest_signature(
        &emergency_signed_bytes(manifest_bytes),
        sig_bytes,
        trust,
        Purpose::Update { channel: channel.to_string() },
    )?;
    let m = EmergencyManifest::from_bytes(manifest_bytes)?;
    m.is_for(update_json)?;
    Ok((m, signed_by))
}
