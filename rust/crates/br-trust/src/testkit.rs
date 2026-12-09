// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Test helpers (feature `testkit`, dev-dependencies only): in-memory P-256 keys and signed trust
//! chains.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use p256::ecdsa::SigningKey;
use p256::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
use rand_core::OsRng;

use crate::{
    KeyEntry, KeyStatus, RELEASE_THRESHOLD_V1, ReleasePolicy, RevokeReason, Role, RootSet, SigFile,
    TRUST_FORMAT, TRUST_FORMAT_PQ, TrustFile, add_signature, keyid, pq, sign_bytes,
    sign_bytes_hybrid,
};
use rand_core::RngCore;

pub struct KeyPair {
    pub id: String,
    pub priv_pem: String,
    pub pub_pem: String,
    pub mldsa_seed: [u8; 32],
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
        let mut mldsa_seed = [0u8; 32];
        OsRng.fill_bytes(&mut mldsa_seed);
        Self {
            id,
            priv_pem,
            pub_pem,
            mldsa_seed,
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
            mldsa65: None,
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
            mldsa65: None,
        }
    }

    pub fn sign_json(&self, bytes: &[u8]) -> Vec<u8> {
        sign_with(bytes, &[self]).to_canonical_bytes().expect("sig bytes")
    }

    pub fn sign_json_pq(&self, bytes: &[u8]) -> Vec<u8> {
        sign_with_pq(bytes, &[self]).to_canonical_bytes().expect("sig bytes")
    }

    pub fn mldsa_public(&self) -> String {
        pq::public_from_seed(&self.mldsa_seed)
    }

    pub fn with_pq(&self, mut entry: KeyEntry) -> KeyEntry {
        entry.mldsa65 = Some(self.mldsa_public());
        entry
    }
}

pub fn sign_with_pq(bytes: &[u8], signers: &[&KeyPair]) -> SigFile {
    let mut sig = SigFile::default();
    for kp in signers {
        add_signature(
            &mut sig,
            sign_bytes_hybrid(bytes, &kp.priv_pem, &kp.mldsa_seed).expect("sign_bytes_hybrid"),
        );
    }
    sig
}

pub fn sign_with(bytes: &[u8], signers: &[&KeyPair]) -> SigFile {
    let mut sig = SigFile::default();
    for kp in signers {
        add_signature(&mut sig, sign_bytes(bytes, &kp.priv_pem).expect("sign_bytes"));
    }
    sig
}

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

pub struct TestChain {
    pub roots: [KeyPair; 3],
    pub versions: Vec<(Vec<u8>, Vec<u8>)>,
    pub current: TrustFile,
    pub pq: bool,
}

impl TestChain {
    pub fn new(release: &[(&KeyPair, &str)], expires: &str) -> Self {
        Self::build(release, expires, false)
    }

    pub fn new_pq(release: &[(&KeyPair, &str)], expires: &str) -> Self {
        Self::build(release, expires, true)
    }

    fn build(release: &[(&KeyPair, &str)], expires: &str, pq: bool) -> Self {
        let roots = [KeyPair::generate(), KeyPair::generate(), KeyPair::generate()];
        let mut keys = BTreeMap::new();
        for r in &roots {
            let e = r.root_entry();
            keys.insert(r.id.clone(), if pq { r.with_pq(e) } else { e });
        }
        for (kp, owner) in release {
            let e = kp.release_entry(owner, 1, None);
            keys.insert(kp.id.clone(), if pq { kp.with_pq(e) } else { e });
        }
        let current = TrustFile {
            format: if pq { TRUST_FORMAT_PQ } else { TRUST_FORMAT },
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
            pq,
        };
        chain.seal();
        chain
    }

    pub fn next(&mut self, expires: &str, edit: impl FnOnce(&mut TrustFile)) -> u64 {
        self.current.version += 1;
        self.current.expires = expires.to_string();
        edit(&mut self.current);
        self.seal();
        self.current.version
    }

    fn seal(&mut self) {
        let bytes = self.current.to_canonical_bytes().expect("trust bytes");
        let signers = [&self.roots[0], &self.roots[1]];
        let sig = if self.pq { sign_with_pq(&bytes, &signers) } else { sign_with(&bytes, &signers) };
        let sig = sig
            .to_canonical_bytes()
            .expect("sig bytes");
        self.versions.push((bytes, sig));
    }

    pub fn files(&self, ver: u64) -> (&[u8], &[u8]) {
        let (t, s) = &self.versions[(ver - 1) as usize];
        (t, s)
    }

    pub fn write(&self, dir: &Path, from: u64, to: u64) {
        fs::create_dir_all(dir).expect("create trust dir");
        for v in from..=to {
            let (t, s) = self.files(v);
            let stem = if self.pq { "trust-pq" } else { "trust" };
            fs::write(dir.join(format!("{stem}-{v}.json")), t).expect("write trust");
            fs::write(dir.join(format!("{stem}-{v}.sig.json")), s).expect("write trust sig");
        }
    }
}
