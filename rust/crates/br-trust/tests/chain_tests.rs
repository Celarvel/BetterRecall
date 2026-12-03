// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Integration tests for `br-trust` (stage K1).
//!
//! All test keys are generated in-memory via `rand_core::OsRng`; no private keys are stored on disk.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use br_trust::{
    KeyEntry, KeyStatus, MAX_ACTIVE_RELEASE_KEYS, Purpose, RELEASE_THRESHOLD_V1, ReleasePolicy,
    RevokeReason, Role, RootSet, SigEntry, SigFile, TRUST_FORMAT, TrustError, TrustFile,
    add_signature, keyid, newer_of, parse_rfc3339_utc, sign_bytes, verify_chain, verify_next,
    verify_root,
};
use p256::ecdsa::SigningKey;
use p256::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
use rand_core::OsRng;

struct KeyPair {
    id: String,
    priv_pem: String,
    pub_pem: String,
}

impl KeyPair {
    fn generate() -> Self {
        let sk = SigningKey::random(&mut OsRng);
        let vk = sk.verifying_key();
        let priv_pem = sk
            .to_pkcs8_pem(LineEnding::LF)
            .expect("encode pkcs8 pem")
            .to_string();
        let pub_pem = vk.to_public_key_pem(LineEnding::LF).expect("encode spki pem");
        let id = keyid(&pub_pem).expect("keyid");
        Self {
            id,
            priv_pem,
            pub_pem,
        }
    }

    fn root_entry(&self) -> KeyEntry {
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

    fn release_entry(
        &self,
        owner: &str,
        status: KeyStatus,
        since: u64,
        channels: Option<Vec<String>>,
    ) -> KeyEntry {
        KeyEntry {
            role: Role::Release,
            public: self.pub_pem.clone(),
            status: Some(status),
            since: Some(since),
            retired: (status == KeyStatus::Retired).then_some(since),
            revoked: (status == KeyStatus::Revoked).then_some(since),
            reason: (status == KeyStatus::Revoked).then_some(RevokeReason::Compromised),
            owner: Some(owner.to_string()),
            added: Some(since),
            channels,
            mldsa65: None,
        }
    }
}

fn sign_with(bytes: &[u8], signers: &[&KeyPair]) -> SigFile {
    let mut sig = SigFile::default();
    for kp in signers {
        let entry = sign_bytes(bytes, &kp.priv_pem).expect("sign_bytes");
        add_signature(&mut sig, entry);
    }
    sig
}

fn make_v1(roots: &[&KeyPair; 3], release_a: &KeyPair, expires: &str) -> TrustFile {
    let mut keys = BTreeMap::new();
    for r in roots {
        keys.insert(r.id.clone(), r.root_entry());
    }
    keys.insert(
        release_a.id.clone(),
        release_a.release_entry("Alice Maintainer (@alice)", KeyStatus::Active, 1, None),
    );
    TrustFile {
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
    }
}

fn time_at(ts: &str) -> SystemTime {
    parse_rfc3339_utc(ts).expect("valid test timestamp")
}

// 1. Valid 3-root threshold-2 chain v1 -> v2 -> v3 with rotation, channels, retire, revoke.
#[test]
fn valid_three_root_threshold_two_chain_v1_to_v3() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let rel_a = KeyPair::generate();
    let rel_b = KeyPair::generate();
    let rel_c = KeyPair::generate();

    // v1: roots {r1, r2, r3}, release A active.
    let v1 = make_v1(&[&r1, &r2, &r3], &rel_a, "2027-01-01T00:00:00Z");
    let v1_bytes = v1.to_canonical_bytes().expect("v1 bytes");
    let v1_sig = sign_with(&v1_bytes, &[&r1, &r2]);

    // v2: add release B (dev-only) and C (active), renew expiry.
    let mut v2 = v1.clone();
    v2.version = 2;
    v2.expires = "2027-06-01T00:00:00Z".to_string();
    v2.keys.insert(
        rel_b.id.clone(),
        rel_b.release_entry(
            "Bob Dev (@bob)",
            KeyStatus::Active,
            2,
            Some(vec!["dev".to_string()]),
        ),
    );
    v2.keys.insert(
        rel_c.id.clone(),
        rel_c.release_entry("Carol Rel (@carol)", KeyStatus::Active, 2, None),
    );
    let v2_bytes = v2.to_canonical_bytes().expect("v2 bytes");
    let v2_sig = sign_with(&v2_bytes, &[&r2, &r3]);

    // v3: retire A, revoke C with lost-possibly-stolen, keep B active.
    let mut v3 = v2.clone();
    v3.version = 3;
    v3.expires = "2028-01-01T00:00:00Z".to_string();
    let a_entry = v3.keys.get_mut(&rel_a.id).unwrap();
    a_entry.status = Some(KeyStatus::Retired);
    a_entry.retired = Some(3);
    let c_entry = v3.keys.get_mut(&rel_c.id).unwrap();
    c_entry.status = Some(KeyStatus::Revoked);
    c_entry.revoked = Some(3);
    c_entry.reason = Some(RevokeReason::LostPossiblyStolen);
    let v3_bytes = v3.to_canonical_bytes().expect("v3 bytes");
    let v3_sig = sign_with(&v3_bytes, &[&r1, &r3]);

    // Even when `now` is past v1's expiry, v3's expiry governs the chain result.
    let now = time_at("2027-08-01T00:00:00Z");
    let verified = verify_chain(
        &v1_bytes,
        &v1_sig,
        &[(&v2_bytes, &v2_sig), (&v3_bytes, &v3_sig)],
        now,
    )
    .expect("v1->v3 chain must verify");

    assert_eq!(verified.trust.version, 3);
    assert!(!verified.expired);
    assert_eq!(
        verified.release_key_status(&rel_a.id).map(|(s, _)| s),
        Some(KeyStatus::Retired)
    );
    assert_eq!(
        verified.release_key_status(&rel_b.id).map(|(s, _)| s),
        Some(KeyStatus::Active)
    );
    assert_eq!(
        verified.release_key_status(&rel_c.id).map(|(s, _)| s),
        Some(KeyStatus::Revoked)
    );
    // Root keys are not release keys.
    assert!(verified.release_key_status(&r1.id).is_none());
}

// 2. Too few signatures rejected on root and on next step; non-root signatures ignored.
#[test]
fn too_few_signatures_and_non_root_signatures_ignored() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let rel_a = KeyPair::generate();

    let v1 = make_v1(&[&r1, &r2, &r3], &rel_a, "2027-12-01T00:00:00Z");
    let v1_bytes = v1.to_canonical_bytes().unwrap();

    // Only 1 root signature -> rejected.
    let one_sig = sign_with(&v1_bytes, &[&r1]);
    assert_eq!(
        verify_root(&v1_bytes, &one_sig, &v1),
        Err(TrustError::TooFewSignatures { need: 2, got: 1 })
    );

    // 1 root signature + 1 release signature -> release sig ignored, still TooFewSignatures.
    let root_plus_release = sign_with(&v1_bytes, &[&r1, &rel_a]);
    assert_eq!(
        verify_root(&v1_bytes, &root_plus_release, &v1),
        Err(TrustError::TooFewSignatures { need: 2, got: 1 })
    );

    // Valid v1, then v2 with only 1 root signature -> rejected.
    let v1_sig = sign_with(&v1_bytes, &[&r1, &r2]);
    let mut v2 = v1.clone();
    v2.version = 2;
    let v2_bytes = v2.to_canonical_bytes().unwrap();
    let v2_one_sig = sign_with(&v2_bytes, &[&r3]);
    assert_eq!(
        verify_next(&v1, &v2_bytes, &v2_one_sig),
        Err(TrustError::TooFewSignatures { need: 2, got: 1 })
    );
    assert_eq!(
        verify_chain(
            &v1_bytes,
            &v1_sig,
            &[(&v2_bytes, &v2_one_sig)],
            time_at("2027-01-01T00:00:00Z"),
        ),
        Err(TrustError::TooFewSignatures { need: 2, got: 1 })
    );
}

// 3. Signature from a removed root key does not count.
#[test]
fn signature_from_removed_root_key_is_rejected() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let r4 = KeyPair::generate();
    let rel_a = KeyPair::generate();

    let v1 = make_v1(&[&r1, &r2, &r3], &rel_a, "2027-12-01T00:00:00Z");
    let v1_bytes = v1.to_canonical_bytes().unwrap();
    let v1_sig = sign_with(&v1_bytes, &[&r1, &r2]);

    // v2 replaces r3 with r4, signed by r1, r2 (old set) and r4 (so new set {r1,r2,r4} has 3).
    let mut v2 = v1.clone();
    v2.version = 2;
    v2.root.keys = vec![r1.id.clone(), r2.id.clone(), r4.id.clone()];
    v2.keys.remove(&r3.id);
    v2.keys.insert(r4.id.clone(), r4.root_entry());
    let v2_bytes = v2.to_canonical_bytes().unwrap();
    let v2_sig = sign_with(&v2_bytes, &[&r1, &r2, &r4]);

    // v3 signed by r1 and the REMOVED r3 -> r3 ignored, only 1 valid sig -> rejected.
    let mut v3 = v2.clone();
    v3.version = 3;
    let v3_bytes = v3.to_canonical_bytes().unwrap();
    let v3_sig_removed = sign_with(&v3_bytes, &[&r1, &r3]);
    assert_eq!(
        verify_chain(
            &v1_bytes,
            &v1_sig,
            &[(&v2_bytes, &v2_sig), (&v3_bytes, &v3_sig_removed)],
            time_at("2027-01-01T00:00:00Z"),
        ),
        Err(TrustError::TooFewSignatures { need: 2, got: 1 })
    );

    // Signing v3 with r1 and r4 succeeds.
    let v3_sig_ok = sign_with(&v3_bytes, &[&r1, &r4]);
    let verified = verify_chain(
        &v1_bytes,
        &v1_sig,
        &[(&v2_bytes, &v2_sig), (&v3_bytes, &v3_sig_ok)],
        time_at("2027-01-01T00:00:00Z"),
    )
    .expect("v3 signed by active root keys succeeds");
    assert_eq!(verified.trust.version, 3);
}

// 4. Root-set change signed only by the old set is rejected; signed by both sets is accepted.
#[test]
fn root_set_change_requires_both_old_and_new_thresholds() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let r4 = KeyPair::generate();
    let r5 = KeyPair::generate();
    let r6 = KeyPair::generate();
    let rel_a = KeyPair::generate();

    let v1 = make_v1(&[&r1, &r2, &r3], &rel_a, "2027-12-01T00:00:00Z");

    // Partial replacement: {r1, r2, r3} -> {r1, r2, r4}.
    // Signed by {r2, r3}: satisfies old set (2), but only 1 (r2) of new set -> rejected.
    let mut v2_partial = v1.clone();
    v2_partial.version = 2;
    v2_partial.root.keys = vec![r1.id.clone(), r2.id.clone(), r4.id.clone()];
    v2_partial.keys.remove(&r3.id);
    v2_partial.keys.insert(r4.id.clone(), r4.root_entry());
    let v2_partial_bytes = v2_partial.to_canonical_bytes().unwrap();

    let old_only = sign_with(&v2_partial_bytes, &[&r2, &r3]);
    assert_eq!(
        verify_next(&v1, &v2_partial_bytes, &old_only),
        Err(TrustError::TooFewSignatures { need: 2, got: 1 })
    );

    // Adding r4 satisfies both old ({r2, r3}) and new ({r2, r4}) -> accepted.
    let both_sets = sign_with(&v2_partial_bytes, &[&r2, &r3, &r4]);
    let verified_v2 = verify_next(&v1, &v2_partial_bytes, &both_sets)
        .expect("root change signed by both sets must pass");
    assert_eq!(verified_v2.version, 2);

    // Full root-set replacement: {r1, r2, r3} -> {r4, r5, r6}.
    let mut v2_full = v1.clone();
    v2_full.version = 2;
    v2_full.root.keys = vec![r4.id.clone(), r5.id.clone(), r6.id.clone()];
    v2_full.keys.remove(&r1.id);
    v2_full.keys.remove(&r2.id);
    v2_full.keys.remove(&r3.id);
    v2_full.keys.insert(r4.id.clone(), r4.root_entry());
    v2_full.keys.insert(r5.id.clone(), r5.root_entry());
    v2_full.keys.insert(r6.id.clone(), r6.root_entry());
    let v2_full_bytes = v2_full.to_canonical_bytes().unwrap();

    let full_old_only = sign_with(&v2_full_bytes, &[&r1, &r2]);
    assert_eq!(
        verify_next(&v1, &v2_full_bytes, &full_old_only),
        Err(TrustError::TooFewSignatures { need: 2, got: 0 })
    );

    let full_both = sign_with(&v2_full_bytes, &[&r1, &r2, &r4, &r5]);
    verify_next(&v1, &v2_full_bytes, &full_both)
        .expect("full root replacement signed by both sets must pass");
}

// 5. Version skip and rollback rejected; newer_of refuses lower or equal stored version.
#[test]
fn version_skip_and_rollback_rejected() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let rel_a = KeyPair::generate();

    let v1 = make_v1(&[&r1, &r2, &r3], &rel_a, "2027-12-01T00:00:00Z");
    let v1_bytes = v1.to_canonical_bytes().unwrap();
    let v1_sig = sign_with(&v1_bytes, &[&r1, &r2]);

    // Version skip: v1 -> v3.
    let mut v3 = v1.clone();
    v3.version = 3;
    let v3_bytes = v3.to_canonical_bytes().unwrap();
    let v3_sig = sign_with(&v3_bytes, &[&r1, &r2]);
    assert_eq!(
        verify_next(&v1, &v3_bytes, &v3_sig),
        Err(TrustError::VersionNotNext)
    );

    // Same version: v1 -> v1.
    assert_eq!(
        verify_next(&v1, &v1_bytes, &v1_sig),
        Err(TrustError::VersionNotNext)
    );

    // Rollback in chain: v1 -> v2 -> v1.
    let mut v2 = v1.clone();
    v2.version = 2;
    let v2_bytes = v2.to_canonical_bytes().unwrap();
    let v2_sig = sign_with(&v2_bytes, &[&r1, &r2]);
    assert_eq!(
        verify_next(&v2, &v1_bytes, &v1_sig),
        Err(TrustError::VersionNotNext)
    );
    assert_eq!(
        verify_chain(
            &v1_bytes,
            &v1_sig,
            &[(&v2_bytes, &v2_sig), (&v1_bytes, &v1_sig)],
            time_at("2027-01-01T00:00:00Z"),
        ),
        Err(TrustError::VersionNotNext)
    );

    // Rollback helper `newer_of`: stored must be strictly newer than embedded.
    let now = time_at("2027-01-01T00:00:00Z");
    let vt_v1 = verify_chain(&v1_bytes, &v1_sig, &[], now).unwrap();
    let vt_v2 = verify_chain(&v1_bytes, &v1_sig, &[(&v2_bytes, &v2_sig)], now).unwrap();

    assert_eq!(newer_of(None, vt_v1.clone()).trust.version, 1);
    assert_eq!(newer_of(Some(vt_v2.clone()), vt_v1.clone()).trust.version, 2);
    // Stored lower than embedded -> keeps embedded.
    assert_eq!(newer_of(Some(vt_v1.clone()), vt_v2.clone()).trust.version, 2);
    // Equal version -> keeps embedded (not stored).
    let mut stored_same = vt_v2.clone();
    stored_same.expired = true;
    let chosen = newer_of(Some(stored_same), vt_v2);
    assert_eq!(chosen.trust.version, 2);
    assert!(!chosen.expired);
}

// 6. Expiry is a flag on VerifiedTrust, not a chain error; Update rejects expired trust while
// Startup and Installer still accept active/retired keys.
#[test]
fn expired_flag_and_update_rejection() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let rel_a = KeyPair::generate();

    let v1 = make_v1(&[&r1, &r2, &r3], &rel_a, "2027-06-01T00:00:00Z");
    let v1_bytes = v1.to_canonical_bytes().unwrap();
    let v1_sig = sign_with(&v1_bytes, &[&r1, &r2]);

    let expires_at = time_at("2027-06-01T00:00:00Z");
    let one_sec_before = expires_at - Duration::from_secs(1);

    let fresh = verify_chain(&v1_bytes, &v1_sig, &[], one_sec_before).unwrap();
    assert!(!fresh.expired);

    let at_expiry = verify_chain(&v1_bytes, &v1_sig, &[], expires_at).unwrap();
    assert!(at_expiry.expired);

    let payload = b"update-or-integrity-bytes";
    let payload_sig = sign_with(payload, &[&rel_a]);

    // Startup and Installer still succeed when trust is expired.
    let s = at_expiry
        .check_release_signature(payload, &payload_sig, Purpose::Startup)
        .expect("startup succeeds even when trust is expired");
    assert!(!s.revoked_warning);
    at_expiry
        .check_release_signature(payload, &payload_sig, Purpose::Installer)
        .expect("installer succeeds even when trust is expired");

    // Update is rejected when trust is expired.
    assert_eq!(
        at_expiry.check_release_signature(
            payload,
            &payload_sig,
            Purpose::Update {
                channel: "stable".to_string()
            },
        ),
        Err(TrustError::Expired)
    );
}

// 7. Startup, Installer, and Update rules for active, retired, revoked, unknown, and tampered sigs.
#[test]
fn release_signature_rules_for_all_statuses_and_purposes() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let rel_active = KeyPair::generate();
    let rel_retired = KeyPair::generate();
    let rel_revoked = KeyPair::generate();
    let rel_unknown = KeyPair::generate();

    let mut v1 = make_v1(&[&r1, &r2, &r3], &rel_active, "2028-01-01T00:00:00Z");
    v1.keys.insert(
        rel_retired.id.clone(),
        rel_retired.release_entry("Retired Maintainer (@ret)", KeyStatus::Retired, 1, None),
    );
    v1.keys.insert(
        rel_revoked.id.clone(),
        rel_revoked.release_entry("Revoked Maintainer (@rev)", KeyStatus::Revoked, 1, None),
    );
    let v1_bytes = v1.to_canonical_bytes().unwrap();
    let v1_sig = sign_with(&v1_bytes, &[&r1, &r2]);
    let verified =
        verify_chain(&v1_bytes, &v1_sig, &[], time_at("2027-01-01T00:00:00Z")).unwrap();

    let data = b"{\"format\":1,\"version\":\"0.4.2\"}\n";

    // Active key: accepted for Startup, Installer, Update.
    let active_sig = sign_with(data, &[&rel_active]);
    let res = verified
        .check_release_signature(data, &active_sig, Purpose::Startup)
        .unwrap();
    assert_eq!(res.keyid, rel_active.id);
    assert_eq!(res.owner, "Alice Maintainer (@alice)");
    assert_eq!(res.status, KeyStatus::Active);
    assert!(!res.revoked_warning);

    let res = verified
        .check_release_signature(data, &active_sig, Purpose::Installer)
        .unwrap();
    assert_eq!(res.status, KeyStatus::Active);
    assert!(!res.revoked_warning);

    let res = verified
        .check_release_signature(
            data,
            &active_sig,
            Purpose::Update {
                channel: "stable".to_string(),
            },
        )
        .unwrap();
    assert_eq!(res.status, KeyStatus::Active);
    assert!(!res.revoked_warning);

    // Retired key: accepted for Startup and Installer, rejected for Update.
    let retired_sig = sign_with(data, &[&rel_retired]);
    let res = verified
        .check_release_signature(data, &retired_sig, Purpose::Startup)
        .unwrap();
    assert_eq!(res.status, KeyStatus::Retired);
    assert!(!res.revoked_warning);

    let res = verified
        .check_release_signature(data, &retired_sig, Purpose::Installer)
        .unwrap();
    assert_eq!(res.status, KeyStatus::Retired);
    assert!(!res.revoked_warning);

    assert_eq!(
        verified.check_release_signature(
            data,
            &retired_sig,
            Purpose::Update {
                channel: "dev".to_string(),
            },
        ),
        Err(TrustError::RetiredKey)
    );

    // Revoked key: Startup accepts with revoked_warning = true; Installer and Update reject.
    let revoked_sig = sign_with(data, &[&rel_revoked]);
    let res = verified
        .check_release_signature(data, &revoked_sig, Purpose::Startup)
        .unwrap();
    assert_eq!(res.keyid, rel_revoked.id);
    assert_eq!(res.owner, "Revoked Maintainer (@rev)");
    assert_eq!(res.status, KeyStatus::Revoked);
    assert!(res.revoked_warning);

    assert_eq!(
        verified.check_release_signature(data, &revoked_sig, Purpose::Installer),
        Err(TrustError::RevokedKey)
    );
    assert_eq!(
        verified.check_release_signature(
            data,
            &revoked_sig,
            Purpose::Update {
                channel: "dev".to_string(),
            },
        ),
        Err(TrustError::RevokedKey)
    );

    // Revoked key with tampered bytes must still fail with BadSignature (never warn-accept).
    assert_eq!(
        verified.check_release_signature(b"tampered", &revoked_sig, Purpose::Startup),
        Err(TrustError::BadSignature)
    );

    // Unknown key and root key used for release signing -> UnknownKey.
    let unknown_sig = sign_with(data, &[&rel_unknown]);
    assert_eq!(
        verified.check_release_signature(data, &unknown_sig, Purpose::Startup),
        Err(TrustError::UnknownKey)
    );
    let root_signed = sign_with(data, &[&r1]);
    assert_eq!(
        verified.check_release_signature(data, &root_signed, Purpose::Startup),
        Err(TrustError::UnknownKey)
    );

    // Tampered payload with active key -> BadSignature.
    assert_eq!(
        verified.check_release_signature(b"wrong-bytes", &active_sig, Purpose::Startup),
        Err(TrustError::BadSignature)
    );

    // Empty signature file -> TooFewSignatures.
    assert_eq!(
        verified.check_release_signature(data, &SigFile::default(), Purpose::Startup),
        Err(TrustError::TooFewSignatures { need: 1, got: 0 })
    );
}

// 8. Channel restrictions (key B dev-only: dev update accepted, stable refused).
#[test]
fn channel_restrictions_enforced_on_updates() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let rel_a = KeyPair::generate();
    let rel_b = KeyPair::generate();

    let mut v1 = make_v1(&[&r1, &r2, &r3], &rel_a, "2028-01-01T00:00:00Z");
    v1.keys.insert(
        rel_b.id.clone(),
        rel_b.release_entry(
            "Dev Maintainer (@devb)",
            KeyStatus::Active,
            1,
            Some(vec!["dev".to_string()]),
        ),
    );
    let v1_bytes = v1.to_canonical_bytes().unwrap();
    let v1_sig = sign_with(&v1_bytes, &[&r1, &r2]);
    let verified =
        verify_chain(&v1_bytes, &v1_sig, &[], time_at("2027-01-01T00:00:00Z")).unwrap();

    let payload = b"update-manifest";
    let sig_a = sign_with(payload, &[&rel_a]);
    let sig_b = sign_with(payload, &[&rel_b]);

    // Key A (channels: None) allows both dev and stable, refuses unknown channels.
    verified
        .check_release_signature(
            payload,
            &sig_a,
            Purpose::Update {
                channel: "dev".to_string(),
            },
        )
        .expect("key A dev ok");
    verified
        .check_release_signature(
            payload,
            &sig_a,
            Purpose::Update {
                channel: "stable".to_string(),
            },
        )
        .expect("key A stable ok");
    assert_eq!(
        verified.check_release_signature(
            payload,
            &sig_a,
            Purpose::Update {
                channel: "nightly".to_string(),
            },
        ),
        Err(TrustError::ChannelNotAllowed)
    );

    // Key B (channels: ["dev"]): dev accepted, stable refused.
    verified
        .check_release_signature(
            payload,
            &sig_b,
            Purpose::Update {
                channel: "dev".to_string(),
            },
        )
        .expect("key B dev ok");
    assert_eq!(
        verified.check_release_signature(
            payload,
            &sig_b,
            Purpose::Update {
                channel: "stable".to_string(),
            },
        ),
        Err(TrustError::ChannelNotAllowed)
    );
}

// 9. Nine active release keys rejected; eight active plus retired keys accepted.
#[test]
fn max_eight_active_release_keys_enforced() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let first = KeyPair::generate();

    let mut trust = make_v1(&[&r1, &r2, &r3], &first, "2028-01-01T00:00:00Z");
    for i in 2..=MAX_ACTIVE_RELEASE_KEYS {
        let k = KeyPair::generate();
        trust.keys.insert(
            k.id.clone(),
            k.release_entry(&format!("Maintainer {i} (@m{i})"), KeyStatus::Active, 1, None),
        );
    }
    // Adding a retired 9th key is still valid (only 8 active).
    let retired = KeyPair::generate();
    trust.keys.insert(
        retired.id.clone(),
        retired.release_entry("Former (@old)", KeyStatus::Retired, 1, None),
    );
    trust.validate().expect("8 active + 1 retired must be valid");

    // Adding a 9th active release key fails validation.
    let ninth_active = KeyPair::generate();
    trust.keys.insert(
        ninth_active.id.clone(),
        ninth_active.release_entry("Ninth (@m9)", KeyStatus::Active, 1, None),
    );
    assert!(matches!(trust.validate(), Err(TrustError::BadFormat(_))));
}

// 10. Canonical bytes are stable regardless of input JSON key order and sort every object level.
#[test]
fn canonical_bytes_stable_regardless_of_input_key_order() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let rel_a = KeyPair::generate();

    let r1_pub = serde_json::to_string(&r1.pub_pem).unwrap();
    let r2_pub = serde_json::to_string(&r2.pub_pem).unwrap();
    let r3_pub = serde_json::to_string(&r3.pub_pem).unwrap();
    let rel_pub = serde_json::to_string(&rel_a.pub_pem).unwrap();

    // JSON input A: keys in reverse/scrambled order at top level and nested objects.
    let json_a = format!(
        r#"{{
  "version": 1,
  "root": {{ "keys": ["{r1}", "{r2}", "{r3}"], "threshold": 2 }},
  "release": {{ "threshold": 1 }},
  "keys": {{
    "{rel}": {{ "owner": "Alice (@alice)", "status": "active", "public": {rel_pub}, "role": "release", "since": 1 }},
    "{r3}": {{ "public": {r3_pub}, "role": "root" }},
    "{r1}": {{ "public": {r1_pub}, "role": "root" }},
    "{r2}": {{ "public": {r2_pub}, "role": "root" }}
  }},
  "format": 1,
  "expires": "2028-01-01T00:00:00Z"
}}"#,
        r1 = r1.id,
        r2 = r2.id,
        r3 = r3.id,
        rel = rel_a.id,
    );

    // JSON input B: completely different field ordering and whitespace.
    let json_b = format!(
        r#"{{"format":1,"expires":"2028-01-01T00:00:00Z","keys":{{"{r2}":{{"role":"root","public":{r2_pub}}},"{r1}":{{"role":"root","public":{r1_pub}}},"{rel}":{{"role":"release","since":1,"status":"active","owner":"Alice (@alice)","public":{rel_pub}}},"{r3}":{{"role":"root","public":{r3_pub}}}}},"release":{{"threshold":1}},"root":{{"threshold":2,"keys":["{r1}","{r2}","{r3}"]}},"version":1}}"#,
        r1 = r1.id,
        r2 = r2.id,
        r3 = r3.id,
        rel = rel_a.id,
    );

    let parsed_a = TrustFile::from_bytes(json_a.as_bytes()).expect("parse A");
    let parsed_b = TrustFile::from_bytes(json_b.as_bytes()).expect("parse B");
    assert_eq!(parsed_a, parsed_b);

    let canon_a = parsed_a.to_canonical_bytes().unwrap();
    let canon_b = parsed_b.to_canonical_bytes().unwrap();
    assert_eq!(canon_a, canon_b);
    assert!(!canon_a.starts_with(&[0xEF, 0xBB, 0xBF]));
    assert!(canon_a.ends_with(b"\n"));
    assert!(!canon_a.contains(&b'\r'));

    let text = std::str::from_utf8(&canon_a).unwrap();
    // Top-level keys sorted alphabetically: expires < format < keys < release < root < version.
    let pos_expires = text.find("\"expires\":").unwrap();
    let pos_format = text.find("\"format\":").unwrap();
    let pos_keys = text.find("\"keys\":").unwrap();
    let pos_release = text.find("\"release\":").unwrap();
    let pos_root = text.find("\"root\":").unwrap();
    let pos_version = text.find("\"version\":").unwrap();
    assert!(pos_expires < pos_format);
    assert!(pos_format < pos_keys);
    assert!(pos_keys < pos_release);
    assert!(pos_release < pos_root);
    assert!(pos_root < pos_version);

    // Nested `root` keys sorted: keys < threshold.
    let root_slice = &text[pos_root..pos_version];
    assert!(root_slice.find("\"keys\":").unwrap() < root_slice.find("\"threshold\":").unwrap());
}

// 11. UTF-8 BOM rejected for both TrustFile and SigFile.
#[test]
fn bom_rejected() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let rel_a = KeyPair::generate();

    let v1 = make_v1(&[&r1, &r2, &r3], &rel_a, "2028-01-01T00:00:00Z");
    let v1_bytes = v1.to_canonical_bytes().unwrap();

    let mut bom_trust = vec![0xEF, 0xBB, 0xBF];
    bom_trust.extend_from_slice(&v1_bytes);
    assert!(matches!(
        TrustFile::from_bytes(&bom_trust),
        Err(TrustError::BadFormat(_))
    ));

    let sig = sign_with(&v1_bytes, &[&r1]);
    let sig_bytes = sig.to_canonical_bytes().unwrap();
    let mut bom_sig = vec![0xEF, 0xBB, 0xBF];
    bom_sig.extend_from_slice(&sig_bytes);
    assert!(matches!(
        SigFile::from_bytes(&bom_sig),
        Err(TrustError::BadFormat(_))
    ));
}

// 12. Duplicate signatures from the same root key count once; add_signature replaces in place.
#[test]
fn duplicate_signatures_counted_once_and_add_signature_replaces() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let rel_a = KeyPair::generate();

    let v1 = make_v1(&[&r1, &r2, &r3], &rel_a, "2028-01-01T00:00:00Z");
    let v1_bytes = v1.to_canonical_bytes().unwrap();

    let entry_1a = sign_bytes(&v1_bytes, &r1.priv_pem).unwrap();
    let entry_1b = sign_bytes(&v1_bytes, &r1.priv_pem).unwrap();
    let dup_sig = SigFile {
        signatures: vec![entry_1a.clone(), entry_1b.clone()],
    };
    assert_eq!(
        verify_root(&v1_bytes, &dup_sig, &v1),
        Err(TrustError::TooFewSignatures { need: 2, got: 1 })
    );

    // `add_signature` replaces an existing entry with the same keyid.
    let mut sig_file = SigFile::default();
    add_signature(&mut sig_file, entry_1a);
    let replacement = sign_bytes(b"different-message-for-distinct-sig", &r1.priv_pem).unwrap();
    assert_ne!(sig_file.signatures[0].sig, replacement.sig);
    add_signature(
        &mut sig_file,
        SigEntry {
            keyid: r1.id.clone(),
            sig: replacement.sig.clone(),
            mldsa65: None,
        },
    );
    assert_eq!(sig_file.signatures.len(), 1);
    assert_eq!(sig_file.signatures[0].sig, replacement.sig);
}

// 13. Validation rejects bad format, bad release threshold, bad channels, missing revoke fields, etc.
#[test]
fn validation_rejects_malformed_fields() {
    let r1 = KeyPair::generate();
    let r2 = KeyPair::generate();
    let r3 = KeyPair::generate();
    let rel_a = KeyPair::generate();

    let base = make_v1(&[&r1, &r2, &r3], &rel_a, "2028-01-01T00:00:00Z");

    // Unknown format.
    let mut bad = base.clone();
    bad.format = 2;
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));

    // Version 0.
    let mut bad = base.clone();
    bad.version = 0;
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));

    // Unsupported release.threshold (0 and 2).
    for t in [0, 2] {
        let mut bad = base.clone();
        bad.release.threshold = t;
        assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));
    }

    // Root threshold out of bounds.
    let mut bad = base.clone();
    bad.root.threshold = 0;
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));
    bad.root.threshold = 4;
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));

    // Revoked key missing reason.
    let mut bad = base.clone();
    let e = bad.keys.get_mut(&rel_a.id).unwrap();
    e.status = Some(KeyStatus::Revoked);
    e.revoked = Some(1);
    e.reason = None;
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));

    // Revoked key missing revoked version.
    let mut bad = base.clone();
    let e = bad.keys.get_mut(&rel_a.id).unwrap();
    e.status = Some(KeyStatus::Revoked);
    e.revoked = None;
    e.reason = Some(RevokeReason::Compromised);
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));

    // Unknown channel name.
    let mut bad = base.clone();
    bad.keys.get_mut(&rel_a.id).unwrap().channels = Some(vec!["beta".to_string()]);
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));

    // Empty channels list.
    let mut bad = base.clone();
    bad.keys.get_mut(&rel_a.id).unwrap().channels = Some(vec![]);
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));

    // Root key carrying a status field.
    let mut bad = base.clone();
    bad.keys.get_mut(&r1.id).unwrap().status = Some(KeyStatus::Active);
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));

    // Mismatched map keyid.
    let mut bad = base.clone();
    let moved = bad.keys.remove(&rel_a.id).unwrap();
    bad.keys.insert("0".repeat(64), moved);
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));

    // Release key missing owner.
    let mut bad = base;
    bad.keys.get_mut(&rel_a.id).unwrap().owner = None;
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));
}
