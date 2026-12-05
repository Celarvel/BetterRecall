// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Unit and golden fixture tests for `br-integrity` (stages I7 and K2: trust-chain signatures).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use br_contracts::DataPaths;
use br_integrity::{
    CheckOutcome, INSTALL_MARKER, INTEGRITY_JSON, INTEGRITY_SIG_JSON, IntegrityError,
    IntegrityManifest, KeyStatus, MANIFEST_FORMAT, ManifestFile, Purpose, TrustRoot,
    UpdateManifest, VerifiedTrust, build_manifest, check_dir, check_dir_with_exempt, check_install,
    check_install_in, check_single_file, load_trust_dir, load_trust_from_dir, sign_manifest,
    sign_update_manifest, verify_manifest_signature, verify_update_manifest,
};
use br_trust::testkit::{KeyPair, TestChain, set_status};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"K:\scratch\br-rust\test-tmp"));
        let path = base.join(format!("i7-{label}-{pid}-{id}"));
        fs::create_dir_all(&path).expect("create test temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

const FAR: &str = "2099-01-01T00:00:00Z";

/// Writes `files` into `dir`, then `integrity.json` + `integrity.sig.json` signed by `key`.
fn create_signed_layout(dir: &Path, version: &str, files: &[(&str, &[u8])], key: &KeyPair) {
    for (rel, data) in files {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&full, data).expect("write file");
    }
    let manifest = build_manifest(dir, version).expect("build_manifest");
    let bytes = manifest.to_bytes().expect("to_bytes");
    let sig = sign_manifest(&bytes, &key.priv_pem).expect("sign_manifest");
    fs::write(dir.join(INTEGRITY_JSON), &bytes).expect("write integrity.json");
    fs::write(dir.join(INTEGRITY_SIG_JSON), sig).expect("write integrity.sig.json");
}

fn root_of(chain: &TestChain) -> TrustRoot {
    let (t, s) = chain.files(1);
    TrustRoot::new(t.to_vec(), s.to_vec())
}

/// Chain v1 with one active release key `key`, verified at now.
fn single_key_trust(key: &KeyPair) -> (TestChain, VerifiedTrust) {
    let chain = TestChain::new(&[(key, "Jane Doe (@jdoe)")], FAR);
    let trust = root_of(&chain).verify_v1(SystemTime::now()).expect("v1 verifies");
    (chain, trust)
}

fn golden_fixture_root() -> PathBuf {
    // CARGO_MANIFEST_DIR = <repo>/rust/crates/br-integrity
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("integrity")
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dst");
    for entry in fs::read_dir(src).expect("read_dir") {
        let entry = entry.expect("entry");
        let dst_path = dst.join(entry.file_name());
        if entry.file_type().expect("ft").is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path);
        } else {
            fs::copy(entry.path(), dst_path).expect("copy");
        }
    }
}

// 1. Manifest round trip, deterministic bytes, strict validation.
#[test]
fn manifest_round_trip_deterministic_and_strict_validation() {
    let valid_hash = "a".repeat(64);
    let m = IntegrityManifest {
        format: MANIFEST_FORMAT,
        version: "0.3.0-dev".to_string(),
        files: vec![
            ManifestFile {
                path: "BetterRecall.Agent.exe".to_string(),
                size: 123,
                sha256: valid_hash.clone(),
            },
            ManifestFile {
                path: r"worker\BetterRecall.Worker.exe".to_string(),
                size: 456,
                sha256: valid_hash.clone(),
            },
        ],
    };

    let bytes1 = m.to_bytes().expect("to_bytes 1");
    let bytes2 = m.to_bytes().expect("to_bytes 2");
    assert_eq!(bytes1, bytes2);
    assert!(!bytes1.starts_with(&[0xEF, 0xBB, 0xBF]));
    assert!(!bytes1.contains(&b'\r'));
    assert!(bytes1.ends_with(b"\n"));

    let parsed = IntegrityManifest::from_bytes(&bytes1).expect("round trip");
    assert_eq!(parsed, m);

    // BOM rejected.
    let mut with_bom = vec![0xEF, 0xBB, 0xBF];
    with_bom.extend_from_slice(&bytes1);
    assert!(matches!(
        IntegrityManifest::from_bytes(&with_bom),
        Err(IntegrityError::BadManifest(_))
    ));

    // Bad paths: .., drive, absolute, forward slash, excluded name.
    for bad_path in [
        r"..\evil.dll",
        r"sub\..\evil.dll",
        r"C:\Windows\System32\cmd.exe",
        r"\leading.dll",
        "forward/slash.dll",
        "integrity.json",
        "integrity.sig.json",
        "trust-1.json",
        "trust-2.sig.json",
        ".install",
        "",
    ] {
        let bad = IntegrityManifest {
            format: MANIFEST_FORMAT,
            version: "0.3.0".to_string(),
            files: vec![ManifestFile {
                path: bad_path.to_string(),
                size: 1,
                sha256: valid_hash.clone(),
            }],
        };
        assert!(
            matches!(bad.validate(), Err(IntegrityError::BadManifest(_))),
            "expected BadManifest for path '{bad_path}'"
        );
    }

    // Bad hashes: wrong length, uppercase, non-hex.
    for bad_hash in ["abc", &"A".repeat(64), &"g".repeat(64)] {
        let bad = IntegrityManifest {
            format: MANIFEST_FORMAT,
            version: "0.3.0".to_string(),
            files: vec![ManifestFile {
                path: "ok.exe".to_string(),
                size: 1,
                sha256: bad_hash.to_string(),
            }],
        };
        assert!(
            matches!(bad.validate(), Err(IntegrityError::BadManifest(_))),
            "expected BadManifest for hash '{bad_hash}'"
        );
    }

    // Unsorted entries rejected.
    let unsorted = IntegrityManifest {
        format: MANIFEST_FORMAT,
        version: "0.3.0".to_string(),
        files: vec![
            ManifestFile {
                path: "z.exe".to_string(),
                size: 1,
                sha256: valid_hash.clone(),
            },
            ManifestFile {
                path: "a.exe".to_string(),
                size: 1,
                sha256: valid_hash.clone(),
            },
        ],
    };
    assert!(matches!(
        unsorted.validate(),
        Err(IntegrityError::BadManifest(_))
    ));

    // Case-insensitive duplicates rejected.
    let duplicate = IntegrityManifest {
        format: MANIFEST_FORMAT,
        version: "0.3.0".to_string(),
        files: vec![
            ManifestFile {
                path: "App.exe".to_string(),
                size: 1,
                sha256: valid_hash.clone(),
            },
            ManifestFile {
                path: "app.exe".to_string(),
                size: 1,
                sha256: valid_hash,
            },
        ],
    };
    assert!(matches!(
        duplicate.validate(),
        Err(IntegrityError::BadManifest(_))
    ));
}

// 2. check_dir ok, flipped byte, missing file, unlisted root & subfolder, .install allowed, wrong key, flipped sig.
#[test]
fn check_dir_detects_all_tampering_and_allows_install_marker() {
    let tmp = TempDir::new("check-dir");
    let key = KeyPair::generate();
    let (_chain, trust) = single_key_trust(&key);
    create_signed_layout(
        &tmp.path,
        "0.3.0-dev",
        &[
            ("BetterRecall.Agent.exe", b"agent-bytes-1234"),
            (r"worker\BetterRecall.Worker.exe", b"worker-bytes-5678"),
            (r"ui\BetterRecall.UI.exe", b"ui-bytes-9012"),
        ],
        &key,
    );
    let st = Purpose::Startup;

    // Clean layout passes and names the signer.
    let by = check_dir(&tmp.path, &trust, st.clone()).expect("clean layout ok");
    assert_eq!(by.owner, "Jane Doe (@jdoe)");
    assert_eq!(by.status, KeyStatus::Active);
    assert!(!by.revoked_warning);

    // `.install` marker and root trust files are allowed without being listed.
    fs::write(tmp.path.join(INSTALL_MARKER), "0.3.0-dev\nabc\n3\n").expect("write .install");
    _chain.write(&tmp.path, 1, 1);
    check_dir(&tmp.path, &trust, st.clone()).expect(".install and trust files allowed");

    // Flipped byte -> Changed(path).
    let agent_path = tmp.path.join("BetterRecall.Agent.exe");
    let orig_agent = fs::read(&agent_path).expect("read agent");
    let mut flipped = orig_agent.clone();
    flipped[0] ^= 0x01;
    fs::write(&agent_path, &flipped).expect("write flipped");
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("flipped byte must fail");
    assert!(matches!(err, IntegrityError::Changed(ref p) if p == "BetterRecall.Agent.exe"));
    fs::write(&agent_path, &orig_agent).expect("restore agent");

    // Removed file -> Missing(path).
    let worker_rel = r"worker\BetterRecall.Worker.exe";
    let worker_path = tmp.path.join(worker_rel);
    let orig_worker = fs::read(&worker_path).expect("read worker");
    fs::remove_file(&worker_path).expect("remove worker");
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("missing file must fail");
    assert!(matches!(err, IntegrityError::Missing(ref p) if p == worker_rel));
    // Exempting the missing file lets staging check pass; check_single_file detects it missing.
    check_dir_with_exempt(&tmp.path, &trust, st.clone(), &[worker_rel])
        .expect("exempt missing file ok");
    assert!(matches!(
        check_single_file(&tmp.path, &trust, st.clone(), worker_rel),
        Err(IntegrityError::Missing(_))
    ));
    fs::write(&worker_path, &orig_worker).expect("restore worker");
    check_single_file(&tmp.path, &trust, st.clone(), worker_rel).expect("check_single_file ok");

    // Unlisted file at root -> Unlisted("evil.dll").
    let evil_root = tmp.path.join("evil.dll");
    fs::write(&evil_root, b"planted").expect("write evil.dll");
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("unlisted root file must fail");
    assert!(matches!(err, IntegrityError::Unlisted(ref p) if p == "evil.dll"));
    fs::remove_file(&evil_root).expect("remove evil.dll");

    // Unlisted file in subfolder -> Unlisted("worker\\evil.dll").
    let evil_sub = tmp.path.join(r"worker\evil.dll");
    fs::write(&evil_sub, b"planted-sub").expect("write sub evil.dll");
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("unlisted sub file must fail");
    assert!(matches!(err, IntegrityError::Unlisted(ref p) if p == r"worker\evil.dll"));
    fs::remove_file(&evil_sub).expect("remove sub evil.dll");

    // Key not in the trust file -> BadSignature.
    let (_other_chain, other_trust) = single_key_trust(&KeyPair::generate());
    let err = check_dir(&tmp.path, &other_trust, st.clone()).expect_err("unknown key must fail");
    assert!(matches!(err, IntegrityError::BadSignature(_)));

    // Signature over other bytes -> BadSignature.
    let sig_path = tmp.path.join(INTEGRITY_SIG_JSON);
    let orig_sig = fs::read(&sig_path).expect("read sig");
    fs::write(&sig_path, sign_manifest(b"other bytes\n", &key.priv_pem).unwrap()).unwrap();
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("wrong sig must fail");
    assert!(matches!(err, IntegrityError::BadSignature(_)));
    // Not JSON at all -> BadSignature.
    fs::write(&sig_path, [0u8; 64]).unwrap();
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("raw sig must fail");
    assert!(matches!(err, IntegrityError::BadSignature(_)));
    fs::write(&sig_path, &orig_sig).expect("restore sig");
    check_dir(&tmp.path, &trust, st).expect("restored ok");
}

// 3. check_install returns Skipped in the test build (no BR_TRUST_ROOT).
#[test]
fn check_install_skips_without_trust_root() {
    let tmp = TempDir::new("skip");
    assert!(matches!(check_install(&tmp.path), CheckOutcome::Skipped));
    assert!(br_integrity::embedded_trust_root().is_none());
}

// 4. Update manifest sign and verify; tampered size or version fails; channel rules.
#[test]
fn update_manifest_sign_verify_and_tamper_detection() {
    let tmp = TempDir::new("update");
    let installer_path = tmp.path.join("BetterRecall-Setup-0.3.1.exe");
    fs::write(&installer_path, b"MZ-FAKE-INSTALLER-PAYLOAD").expect("write installer");

    let key = KeyPair::generate();
    let (_chain, trust) = single_key_trust(&key);
    let manifest = UpdateManifest::from_installer(&installer_path, "0.3.1").expect("from_installer");
    let (bytes, sig) = sign_update_manifest(&manifest, &key.priv_pem).expect("sign_update");

    let (verified, by) = verify_update_manifest(&bytes, &sig, &trust, "stable").expect("verify ok");
    assert_eq!(verified, manifest);
    assert_eq!(by.owner, "Jane Doe (@jdoe)");

    let tampered_ver = String::from_utf8(bytes.clone())
        .unwrap()
        .replace("0.3.1", "0.3.2");
    assert!(matches!(
        verify_update_manifest(tampered_ver.as_bytes(), &sig, &trust, "stable"),
        Err(IntegrityError::BadSignature(_))
    ));

    let tampered_size = String::from_utf8(bytes)
        .unwrap()
        .replace(&manifest.size.to_string(), &(manifest.size + 1).to_string());
    assert!(matches!(
        verify_update_manifest(tampered_size.as_bytes(), &sig, &trust, "stable"),
        Err(IntegrityError::BadSignature(_))
    ));
}

/// K2: startup accepts active and retired keys, accepts a revoked key with the warning flag, and
/// refuses a key the trust never listed. Stored trust newer than the embedded v1 is used.
#[test]
fn startup_active_retired_revoked_unknown() {
    let t = TempDir::new("k2-startup");
    let home = t.path.join("home");
    let a = KeyPair::generate();
    let b = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)"), (&b, "Bob (@bob)")], FAR);
    let v1 = root_of(&chain);
    let now = SystemTime::now();

    let install_a = t.path.join("install-a");
    create_signed_layout(&install_a, "0.4.2", &[("app.exe", b"a")], &a);
    let install_b = t.path.join("install-b");
    create_signed_layout(&install_b, "0.4.2", &[("app.exe", b"b")], &b);

    // v1 only: both active.
    match check_install_in(&install_a, &home, Some(&v1), now) {
        CheckOutcome::Ok(by) => {
            assert_eq!(by.status, KeyStatus::Active);
            assert!(!by.revoked_warning);
            assert_eq!(by.owner, "Alice (@alice)");
        }
        o => panic!("expected Ok, got {o:?}"),
    }

    // v2 stored in <home>\cache\updates\trust: A retired, B revoked.
    chain.next(FAR, |tf| {
        set_status(tf, &a.id, KeyStatus::Retired);
        set_status(tf, &b.id, KeyStatus::Revoked);
    });
    chain.write(&DataPaths::trust_dir(&home), 2, 2);

    match check_install_in(&install_a, &home, Some(&v1), now) {
        CheckOutcome::Ok(by) => {
            assert_eq!(by.status, KeyStatus::Retired);
            assert!(!by.revoked_warning);
        }
        o => panic!("retired must start, got {o:?}"),
    }
    match check_install_in(&install_b, &home, Some(&v1), now) {
        CheckOutcome::Ok(by) => {
            assert_eq!(by.status, KeyStatus::Revoked);
            assert!(by.revoked_warning, "revoked key starts with the warning flag");
        }
        o => panic!("revoked must start with warning, got {o:?}"),
    }

    // Unknown key: stop.
    let install_x = t.path.join("install-x");
    create_signed_layout(&install_x, "0.4.2", &[("app.exe", b"x")], &KeyPair::generate());
    assert!(matches!(
        check_install_in(&install_x, &home, Some(&v1), now),
        CheckOutcome::Failed(IntegrityError::BadSignature(_))
    ));
    assert_eq!(br_integrity::exit_code_for(&IntegrityError::BadSignature(String::new())), 86);
}

/// K2: a trust chain shipped in the install root counts too (installer copies it there).
#[test]
fn startup_uses_trust_shipped_in_install_root() {
    let t = TempDir::new("k2-root-trust");
    let home = t.path.join("home");
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let v1 = root_of(&chain);
    chain.next(FAR, |tf| set_status(tf, &a.id, KeyStatus::Retired));
    let install = t.path.join("install");
    create_signed_layout(&install, "0.4.2", &[("app.exe", b"a")], &a);
    chain.write(&install, 1, 2);
    match check_install_in(&install, &home, Some(&v1), SystemTime::now()) {
        CheckOutcome::Ok(by) => assert_eq!(by.status, KeyStatus::Retired),
        o => panic!("expected Ok, got {o:?}"),
    }
}

/// K2: tampered stored trust is ignored (logged by version) and v1 stays in force.
#[test]
fn tampered_stored_trust_is_ignored() {
    let t = TempDir::new("k2-tamper");
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let v1 = root_of(&chain);
    chain.next(FAR, |tf| set_status(tf, &a.id, KeyStatus::Retired));
    let dir = t.path.join("trust");
    chain.write(&dir, 2, 2);
    let path = dir.join("trust-2.json");
    let text = fs::read_to_string(&path).unwrap().replace("2099-01-01", "2098-01-01");
    fs::write(&path, text).unwrap();

    let mut log = Vec::new();
    let vt = load_trust_from_dir(&v1, Some(&dir), SystemTime::now(), &mut |v, r| {
        log.push((v, r.to_string()))
    })
    .expect("v1 still verifies");
    assert_eq!(vt.trust.version, 1);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].0, 2);
    assert!(!log[0].1.contains("BEGIN"), "log must never carry key bytes");
}

/// K2: a stored chain with a gap (v3 without v2) is ignored.
#[test]
fn stored_chain_with_gap_is_ignored() {
    let t = TempDir::new("k2-gap");
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let v1 = root_of(&chain);
    chain.next(FAR, |_| {});
    chain.next(FAR, |_| {});
    let dir = t.path.join("trust");
    chain.write(&dir, 3, 3);
    let mut logged = 0;
    let vt = load_trust_from_dir(&v1, Some(&dir), SystemTime::now(), &mut |_, _| logged += 1)
        .expect("v1 verifies");
    assert_eq!(vt.trust.version, 1);
    assert_eq!(logged, 1);

    // With v2 present the full chain is used.
    chain.write(&dir, 2, 2);
    let vt = load_trust_from_dir(&v1, Some(&dir), SystemTime::now(), &mut |_, _| {}).unwrap();
    assert_eq!(vt.trust.version, 3);
}

/// Strict loader used for the installer payload: everything must verify.
#[test]
fn load_trust_dir_is_strict() {
    let t = TempDir::new("k2-strict");
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    chain.next(FAR, |_| {});
    chain.write(&t.path, 1, 2);
    assert_eq!(load_trust_dir(&t.path, SystemTime::now()).unwrap().trust.version, 2);
    fs::remove_file(t.path.join("trust-2.sig.json")).unwrap();
    assert!(load_trust_dir(&t.path, SystemTime::now()).is_err());
}

// 6. Golden fixture: on-disk format (trust-1 + integrity.sig.json) verifies; tamper detected.
#[test]
fn golden_fixture_verifies_and_detects_modified_copy() {
    let fixture_root = golden_fixture_root();
    let trust = load_trust_dir(&fixture_root.join("trust"), SystemTime::now())
        .expect("golden trust must verify");
    let layout_dir = fixture_root.join("layout");

    check_dir(&layout_dir, &trust, Purpose::Startup).expect("golden fixture must verify");

    let tmp = TempDir::new("golden-copy");
    copy_dir_recursive(&layout_dir, &tmp.path);
    check_dir(&tmp.path, &trust, Purpose::Startup).expect("copied golden fixture must verify");

    let target = tmp.path.join(r"sub\nested.txt");
    let mut data = fs::read(&target).expect("read nested");
    data[0] ^= 0x01;
    fs::write(&target, &data).expect("tamper nested");
    let err = check_dir(&tmp.path, &trust, Purpose::Startup).expect_err("tampered copy must fail");
    assert!(matches!(err, IntegrityError::Changed(ref p) if p == r"sub\nested.txt"));
}

/// Maintainer helper to regenerate `tests\fixtures\integrity\` (ignored in normal test runs).
/// Writes public trust files and the signed layout only; the throwaway private keys stay in memory.
#[test]
#[ignore]
fn regenerate_golden_fixture() {
    let fixture_root = golden_fixture_root();
    for sub in ["layout", "trust"] {
        let d = fixture_root.join(sub);
        if d.exists() {
            fs::remove_dir_all(&d).expect("clean fixture");
        }
    }
    let _ = fs::remove_file(fixture_root.join("public.pem"));
    let layout_dir = fixture_root.join("layout");
    fs::create_dir_all(layout_dir.join("sub")).expect("create layout");

    let key = KeyPair::generate();
    let chain = TestChain::new(&[(&key, "Fixture Key (@fixture)")], FAR);
    chain.write(&fixture_root.join("trust"), 1, 1);
    create_signed_layout(
        &layout_dir,
        "0.3.0-fixture",
        &[
            ("app.txt", b"BetterRecall golden fixture file 1\n"),
            ("data.bin", b"\x00\x01\x02\x03\x04\x05\x06\x07betterrecall"),
            (r"sub\nested.txt", b"Nested file inside subfolder\n"),
        ],
        &key,
    );

    let trust = load_trust_dir(&fixture_root.join("trust"), SystemTime::now()).expect("trust");
    let manifest_bytes = fs::read(layout_dir.join(INTEGRITY_JSON)).expect("read manifest");
    let sig_bytes = fs::read(layout_dir.join(INTEGRITY_SIG_JSON)).expect("read sig");
    verify_manifest_signature(&manifest_bytes, &sig_bytes, &trust, Purpose::Startup)
        .expect("verify sig");
    check_dir(&layout_dir, &trust, Purpose::Startup).expect("verify layout");
}

// Sweep 9 F4: a copy outside the install folder (the MCP relay in <home>\app\bin) is checked
// against the signed manifest entry of the file it copies.
#[test]
fn copy_outside_root_checked_against_manifest_f4() {
    let t = TempDir::new("f4-copy");
    let root = t.path.join("install");
    fs::create_dir_all(&root).unwrap();
    let key = KeyPair::generate();
    let (_chain, trust) = single_key_trust(&key);
    create_signed_layout(&root, "0.4.1", &[("betterrecall-mcp.exe", b"relay-bytes")], &key);
    let copy = t.path.join("betterrecall-mcp.exe");
    let st = Purpose::Startup;
    fs::write(&copy, b"relay-bytes").unwrap();
    br_integrity::check_copy_of(&root, &trust, st.clone(), "betterrecall-mcp.exe", &copy)
        .expect("same bytes");
    fs::write(&copy, b"relay-bytez").unwrap();
    assert!(matches!(
        br_integrity::check_copy_of(&root, &trust, st.clone(), "betterrecall-mcp.exe", &copy),
        Err(IntegrityError::Changed(_))
    ));
    fs::remove_file(&copy).unwrap();
    assert!(matches!(
        br_integrity::check_copy_of(&root, &trust, st, "betterrecall-mcp.exe", &copy),
        Err(IntegrityError::Missing(_))
    ));
}

/// Sweep 9 review 1: an I/O error exits with its own code so the agent retries the worker; only a
/// real mismatch uses 86 (which latches the worker off).
#[test]
fn io_error_has_its_own_exit_code() {
    use br_integrity::{INTEGRITY_EXIT_CODE, INTEGRITY_IO_EXIT_CODE, exit_code_for};
    let io = IntegrityError::Io {
        path: "onnxruntime.dll".to_string(),
        source: std::io::Error::from_raw_os_error(32),
    };
    assert_eq!(INTEGRITY_IO_EXIT_CODE, exit_code_for(&io));
    assert_ne!(INTEGRITY_EXIT_CODE, INTEGRITY_IO_EXIT_CODE);
    for e in [
        IntegrityError::Missing("a".into()),
        IntegrityError::Changed("a".into()),
        IntegrityError::Unlisted("a".into()),
        IntegrityError::BadSignature("a".into()),
        IntegrityError::BadManifest("a".into()),
    ] {
        assert_eq!(INTEGRITY_EXIT_CODE, exit_code_for(&e), "{e}");
    }
}

/// Sweep 10 M18: a junk file above a good stored chain keeps the verified prefix.
#[test]
fn junk_above_a_good_stored_chain_keeps_the_verified_prefix() {
    let t = TempDir::new("m18-prefix");
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let v1 = root_of(&chain);
    chain.next(FAR, |_| {});
    chain.next(FAR, |_| {});
    let dir = t.path.join("trust");
    chain.write(&dir, 2, 3);
    fs::write(dir.join("trust-9.json"), b"{ junk").unwrap();
    let mut log = Vec::new();
    let vt = load_trust_from_dir(&v1, Some(&dir), SystemTime::now(), &mut |v, r| {
        log.push((v, r.to_string()))
    })
    .unwrap();
    assert_eq!(vt.trust.version, 3, "v2 and v3 verified, kept");
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].0, 9);
}

#[test]
fn remove_known_driver_dumps_cleans_only_kernel_errors_txt() {
    let tmp = TempDir::new("driver-dumps");
    let key = KeyPair::generate();
    let (_chain, trust) = single_key_trust(&key);
    create_signed_layout(
        &tmp.path,
        "0.4.5",
        &[
            ("BetterRecall.Agent.exe", b"agent"),
            ("worker\\BetterRecall.Worker.exe", b"worker"),
        ],
        &key,
    );

    let root_dump = tmp.path.join("KERNEL.ERRORS.TXT");
    let nested_dump = tmp.path.join("worker").join("Kernel.Errors.txt");
    let deep_dir = tmp.path.join("worker").join("sub");
    fs::create_dir_all(&deep_dir).unwrap();
    let deep_dump = deep_dir.join("kernel.errors.txt");
    fs::write(&root_dump, b"intel compiler dump").unwrap();
    fs::write(&nested_dump, b"intel compiler dump").unwrap();
    fs::write(&deep_dump, b"intel compiler dump").unwrap();

    // Before cleanup, check_dir stays strict and rejects the dump file.
    assert!(matches!(
        check_dir(&tmp.path, &trust, Purpose::Startup),
        Err(IntegrityError::Unlisted(_))
    ));

    let removed = br_integrity::remove_known_driver_dumps(&tmp.path);
    assert_eq!(removed.len(), 3);
    assert!(!root_dump.exists());
    assert!(!nested_dump.exists());
    assert!(!deep_dump.exists());

    // After cleanup, a tree that only had the dump files verifies clean.
    check_dir(&tmp.path, &trust, Purpose::Startup).expect("tree verifies clean after cleanup");

    // Any other unlisted file is left untouched and still fails verification.
    let other = tmp.path.join("worker").join("other.errors.txt");
    fs::write(&other, b"unexpected").unwrap();
    let removed_again = br_integrity::remove_known_driver_dumps(&tmp.path);
    assert!(removed_again.is_empty());
    assert!(other.exists());
    assert!(matches!(
        check_dir(&tmp.path, &trust, Purpose::Startup),
        Err(IntegrityError::Unlisted(ref p)) if p.eq_ignore_ascii_case("worker\\other.errors.txt")
    ));
}
