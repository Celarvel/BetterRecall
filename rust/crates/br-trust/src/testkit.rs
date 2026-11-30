// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Test helpers (feature `testkit`, dev-dependencies only): in-memory P-256 keys and signed trust
//! chains. Keys come from `OsRng` and live only in memory.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use p256::ecdsa::SigningKey;
use p256::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
use rand_core::OsRng;

use crate::{
    KeyEntry, KeyStatus, RELEASE_THRESHOLD_V1, ReleasePolicy, RevokeReason, Role, RootSet, SigFile,
    TRUST_FORMAT, TrustFile, add_signature, keyid, sign_bytes,
};

/// One generated P-256 key pair with its trust keyid.
pub struct KeyPair {
    pub id: String,
    pub priv_pem: String,
    pub pub_pem: String,
}

impl KeyPair {
    pub fn generate() -> Self {
        let sk = SigningKey::random(&mut OsRng);
        let priv_pem = sk
            .to_pkcs8_pem(LineEnding::LF)
            .expect("encode pkcs8 pem")
            .to_string();
        let pub_pem = sk
            .verifying_key()
            .to_public_key_pem(LineEnding::LF)
            .expect("encode spki pem");
        let id = keyid(&pub_pem).expect("keyid");
        Self {
            id,
            priv_pem,
            pub_pem,
        }
    }

    pub fn root_entry(&self) -> KeyEntry {
        KeyEntry {
            role: Role::Root,
            public: self.pub_pem.clone(),
            status: None,
            since: None,
            retired: None,
            revoked: None,
            reason: None,
            owner: None,
            added: None,
            channels: None,
        }
    }

    pub fn release_entry(&self, owner: &str, since: u64, channels: Option<Vec<String>>) -> KeyEntry {
        KeyEntry {
            role: Role::Release,
            public: self.pub_pem.clone(),
            status: Some(KeyStatus::Active),
            since: Some(since),
            retired: None,
            revoked: None,
            reason: None,
            owner: Some(owner.to_string()),
            added: Some(since),
            channels,
        }
    }

    /// Canonical `SigFile` JSON over `bytes` signed by this key alone.
    pub fn sign_json(&self, bytes: &[u8]) -> Vec<u8> {
        sign_with(bytes, &[self]).to_canonical_bytes().expect("sig bytes")
    }
}

/// `SigFile` over `bytes` signed by every key in `signers`.
pub fn sign_with(bytes: &[u8], signers: &[&KeyPair]) -> SigFile {
    let mut sig = SigFile::default();
    for kp in signers {
        add_signature(&mut sig, sign_bytes(bytes, &kp.priv_pem).expect("sign_bytes"));
    }
    sig
}

/// Sets a release key's status in `t` as of `t.version` (retired/revoked version and reason).
pub fn set_status(t: &mut TrustFile, keyid: &str, status: KeyStatus) {
    let ver = t.version;
    let e = t.keys.get_mut(keyid).expect("release key in trust file");
    e.status = Some(status);
    match status {
        KeyStatus::Active => {}
        KeyStatus::Retired => e.retired = Some(ver),
        KeyStatus::Revoked => {
            e.revoked = Some(ver);
            e.reason = Some(RevokeReason::Compromised);
        }
    }
}

/// A signed chain v1..vN: three root keys (threshold 2), each version signed by two roots.
pub struct TestChain {
    pub roots: [KeyPair; 3],
    /// `(trust-N.json, trust-N.sig.json)` bytes, index 0 = version 1.
    pub versions: Vec<(Vec<u8>, Vec<u8>)>,
    pub current: TrustFile,
}

impl TestChain {
    /// Version 1 with `release` keys active (`(key, owner)`), expiring at `expires` (RFC 3339 UTC).
    pub fn new(release: &[(&KeyPair, &str)], expires: &str) -> Self {
        let roots = [KeyPair::generate(), KeyPair::generate(), KeyPair::generate()];
        let mut keys = BTreeMap::new();
        for r in &roots {
            keys.insert(r.id.clone(), r.root_entry());
        }
        for (kp, owner) in release {
            keys.insert(kp.id.clone(), kp.release_entry(owner, 1, None));
        }
        let current = TrustFile {
            format: TRUST_FORMAT,
            version: 1,
            expires: expires.to_string(),
            root: RootSet {
                threshold: 2,
                keys: roots.iter().map(|r| r.id.clone()).collect(),
            },
            release: ReleasePolicy {
                threshold: RELEASE_THRESHOLD_V1,
            },
            keys,
        };
        let mut chain = Self {
            roots,
            versions: Vec::new(),
            current,
        };
        chain.seal();
        chain
    }

    /// Appends version N+1: copies the current file, sets `expires`, applies `edit`, signs it.
    pub fn next(&mut self, expires: &str, edit: impl FnOnce(&mut TrustFile)) -> u64 {
        self.current.version += 1;
        self.current.expires = expires.to_string();
        edit(&mut self.current);
        self.seal();
        self.current.version
    }

    fn seal(&mut self) {
        let bytes = self.current.to_canonical_bytes().expect("trust bytes");
        let sig = sign_with(&bytes, &[&self.roots[0], &self.roots[1]])
            .to_canonical_bytes()
            .expect("sig bytes");
        self.versions.push((bytes, sig));
    }

    /// `(trust-N.json, trust-N.sig.json)` bytes of version `ver`.
    pub fn files(&self, ver: u64) -> (&[u8], &[u8]) {
        let (t, s) = &self.versions[(ver - 1) as usize];
        (t, s)
    }

    /// Writes `trust-N.json` + `trust-N.sig.json` for every version in `from..=to` into `dir`.
    pub fn write(&self, dir: &Path, from: u64, to: u64) {
        fs::create_dir_all(dir).expect("create trust dir");
        for v in from..=to {
            let (t, s) = self.files(v);
            fs::write(dir.join(format!("trust-{v}.json")), t).expect("write trust");
            fs::write(dir.join(format!("trust-{v}.sig.json")), s).expect("write trust sig");
        }
    }
}
