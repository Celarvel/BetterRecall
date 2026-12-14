// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5 hybrid trust (format 2, `trust-pq-N`): every signature needs its P-256 and its
//! ML-DSA-65 half; classical files keep their exact shape for 0.4.4 and older.

use std::time::{Duration, SystemTime};

use br_trust::testkit::{KeyPair, TestChain, sign_with, sign_with_pq};
use br_trust::{
    Purpose, SigFile, TRUST_FORMAT, TRUST_FORMAT_PQ, TrustError, TrustFile, verify_chain,
};

const FAR: &str = "2099-01-01T00:00:00Z";

fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn sig(bytes: &[u8]) -> SigFile {
    SigFile::from_bytes(bytes).unwrap()
}

#[test]
fn hybrid_chain_verifies_and_needs_both_halves_for_releases() {
    let _why = br_testwhy::why!("d0ff35b: format-2 hybrid release verification requires both valid P-256 and ML-DSA-65 signature halves (agents.md 3.14)");
    let rel = KeyPair::generate();
    let mut chain = TestChain::new_pq(&[(&rel, "maintainer")], FAR);
    chain.next(FAR, |_| {});
    let (t1, s1) = chain.files(1);
    let (t2, s2) = chain.files(2);
    let v = verify_chain(t1, &sig(s1), &[(t2, &sig(s2))], now()).unwrap();
    assert_eq!(TRUST_FORMAT_PQ, v.trust.format);
    assert_eq!(2, v.trust.version);

    let data = b"integrity.json bytes";
    let hybrid = sign_with_pq(data, &[&rel]);
    let by = v.check_release_signature(data, &hybrid, Purpose::Startup).unwrap();
    assert_eq!(rel.id, by.keyid);
    v.check_release_signature(data, &hybrid, Purpose::Update { channel: "dev".into() })
        .unwrap();

    let classical = sign_with(data, &[&rel]);
    assert_eq!(
        Err(TrustError::BadSignature),
        v.check_release_signature(data, &classical, Purpose::Startup)
    );

    let mut broken = hybrid.clone();
    let other = sign_with_pq(b"other bytes", &[&rel]);
    broken.signatures[0].mldsa65 = other.signatures[0].mldsa65.clone();
    assert_eq!(
        Err(TrustError::BadSignature),
        v.check_release_signature(data, &broken, Purpose::Startup)
    );
}

#[test]
fn hybrid_trust_step_signed_only_with_p256_is_refused() {
    let _why = br_testwhy::why!("d0ff35b: format-2 trust rotation signed only with P-256 must not count toward root threshold (agents.md 3.14)");
    let rel = KeyPair::generate();
    let mut chain = TestChain::new_pq(&[(&rel, "maintainer")], FAR);
    chain.next(FAR, |_| {});
    let (t1, s1) = chain.files(1);
    let (t2, _) = chain.files(2);
    let p256_only = sign_with(t2, &[&chain.roots[0], &chain.roots[1]]);
    assert!(matches!(
        verify_chain(t1, &sig(s1), &[(t2, &p256_only)], now()),
        Err(TrustError::TooFewSignatures { need: 2, got: 0 })
    ));
}

#[test]
fn key_halves_must_match_the_format() {
    let _why = br_testwhy::why!("d0ff35b: format-2 keys must include valid mldsa65 and format-1 keys must omit it so 0.4.4 parsers stay compatible (agents.md 3.14)");
    let rel = KeyPair::generate();
    let chain = TestChain::new_pq(&[(&rel, "maintainer")], FAR);
    let mut t: TrustFile = chain.current.clone();
    t.keys.get_mut(&rel.id).unwrap().mldsa65 = None;
    assert!(matches!(t.validate(), Err(TrustError::BadFormat(_))));

    let classical = TestChain::new(&[(&rel, "maintainer")], FAR);
    let mut c = classical.current.clone();
    assert_eq!(TRUST_FORMAT, c.format);
    c.keys.get_mut(&rel.id).unwrap().mldsa65 = Some(rel.mldsa_public());
    assert!(matches!(c.validate(), Err(TrustError::BadFormat(_))));

    let mut bad = chain.current.clone();
    bad.keys.get_mut(&rel.id).unwrap().mldsa65 = Some("AAAA".to_string());
    assert!(matches!(bad.validate(), Err(TrustError::BadFormat(_))));
}

#[test]
fn a_chain_cannot_switch_format() {
    let _why = br_testwhy::why!("d0ff35b: trust chain cannot switch between format 1 and format 2 across versions (agents.md 3.14)");
    let rel = KeyPair::generate();
    let chain = TestChain::new(&[(&rel, "maintainer")], FAR);
    let mut t2 = chain.current.clone();
    t2.version = 2;
    t2.format = TRUST_FORMAT_PQ;
    for kp in chain.roots.iter().chain(std::iter::once(&rel)) {
        let e = t2.keys.remove(&kp.id).unwrap();
        t2.keys.insert(kp.id.clone(), kp.with_pq(e));
    }
    let t2_bytes = t2.to_canonical_bytes().unwrap();
    let s2 = sign_with_pq(&t2_bytes, &[&chain.roots[0], &chain.roots[1]]);
    let (t1, s1) = chain.files(1);
    assert!(matches!(
        verify_chain(t1, &sig(s1), &[(&t2_bytes, &s2)], now()),
        Err(TrustError::BadFormat(_))
    ));
}

#[test]
fn classical_signature_files_keep_their_old_shape() {
    let _why = br_testwhy::why!("d0ff35b: format-1 trust and sig files omit mldsa65 for 0.4.4 compatibility while format-1 verification ignores extra mldsa65 (agents.md 3.14)");
    let rel = KeyPair::generate();
    let classical = rel.sign_json(b"update.json");
    let text = String::from_utf8(classical).unwrap();
    assert!(!text.contains("mldsa65"), "0.4.4 parsers reject unknown fields: {text}");
    let chain = TestChain::new(&[(&rel, "maintainer")], FAR);
    let (t1, s1) = chain.files(1);
    assert!(!String::from_utf8_lossy(t1).contains("mldsa65"));
    assert!(!String::from_utf8_lossy(s1).contains("mldsa65"));

    let v = verify_chain(t1, &sig(s1), &[], now()).unwrap();
    let hybrid = sign_with_pq(b"x", &[&rel]);
    v.check_release_signature(b"x", &hybrid, Purpose::Startup).unwrap();
}
