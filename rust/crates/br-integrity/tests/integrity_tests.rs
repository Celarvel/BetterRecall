// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Unit and golden fixture tests for `br-integrity` (stages I7 and K2: trust-chain signatures).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use br_contracts::DataPaths;
use br_integrity::{
    CheckOutcome, EVAL_OWNER, INSTALL_MARKER, INTEGRITY_JSON, INTEGRITY_SIG_JSON, IntegrityError,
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

fn single_key_trust(key: &KeyPair) -> (TestChain, VerifiedTrust) {
    let chain = TestChain::new(&[(key, "Jane Doe (@jdoe)")], FAR);
    let trust = root_of(&chain).verify_v1(SystemTime::now()).expect("v1 verifies");
    (chain, trust)
}

fn golden_fixture_root() -> PathBuf {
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

#[test]
fn manifest_round_trip_deterministic_and_strict_validation() {
    let _why = br_testwhy::why!("documented: integrity.json is format 1, ASCII-ci sorted backslash paths, no BOM, LF, rejecting traversal and unlisted special files (agents.md 3.9)");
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

    let mut with_bom = vec![0xEF, 0xBB, 0xBF];
    with_bom.extend_from_slice(&bytes1);
    assert!(matches!(
        IntegrityManifest::from_bytes(&with_bom),
        Err(IntegrityError::BadManifest(_))
    ));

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

#[test]
fn check_dir_detects_all_tampering_and_allows_install_marker() {
    let _why = br_testwhy::why!("documented: check_dir detects changed, missing, unlisted files and bad signatures while allowing .install and trust-N.* (agents.md 3.9)");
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

    let by = check_dir(&tmp.path, &trust, st.clone()).expect("clean layout ok");
    assert_eq!(by.owner, "Jane Doe (@jdoe)");
    assert_eq!(by.status, KeyStatus::Active);
    assert!(!by.revoked_warning);

    fs::write(tmp.path.join(INSTALL_MARKER), "0.3.0-dev\nabc\n3\n").expect("write .install");
    _chain.write(&tmp.path, 1, 1);
    check_dir(&tmp.path, &trust, st.clone()).expect(".install and trust files allowed");

    let agent_path = tmp.path.join("BetterRecall.Agent.exe");
    let orig_agent = fs::read(&agent_path).expect("read agent");
    let mut flipped = orig_agent.clone();
    flipped[0] ^= 0x01;
    fs::write(&agent_path, &flipped).expect("write flipped");
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("flipped byte must fail");
    assert!(matches!(err, IntegrityError::Changed(ref p) if p == "BetterRecall.Agent.exe"));
    fs::write(&agent_path, &orig_agent).expect("restore agent");

    let worker_rel = r"worker\BetterRecall.Worker.exe";
    let worker_path = tmp.path.join(worker_rel);
    let orig_worker = fs::read(&worker_path).expect("read worker");
    fs::remove_file(&worker_path).expect("remove worker");
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("missing file must fail");
    assert!(matches!(err, IntegrityError::Missing(ref p) if p == worker_rel));
    check_dir_with_exempt(&tmp.path, &trust, st.clone(), &[worker_rel])
        .expect("exempt missing file ok");
    assert!(matches!(
        check_single_file(&tmp.path, &trust, st.clone(), worker_rel),
        Err(IntegrityError::Missing(_))
    ));
    fs::write(&worker_path, &orig_worker).expect("restore worker");
    check_single_file(&tmp.path, &trust, st.clone(), worker_rel).expect("check_single_file ok");

    let evil_root = tmp.path.join("evil.dll");
    fs::write(&evil_root, b"planted").expect("write evil.dll");
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("unlisted root file must fail");
    assert!(matches!(err, IntegrityError::Unlisted(ref p) if p == "evil.dll"));
    fs::remove_file(&evil_root).expect("remove evil.dll");

    let evil_sub = tmp.path.join(r"worker\evil.dll");
    fs::write(&evil_sub, b"planted-sub").expect("write sub evil.dll");
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("unlisted sub file must fail");
    assert!(matches!(err, IntegrityError::Unlisted(ref p) if p == r"worker\evil.dll"));
    fs::remove_file(&evil_sub).expect("remove sub evil.dll");

    let (_other_chain, other_trust) = single_key_trust(&KeyPair::generate());
    let err = check_dir(&tmp.path, &other_trust, st.clone()).expect_err("unknown key must fail");
    assert!(matches!(err, IntegrityError::BadSignature(_)));

    let sig_path = tmp.path.join(INTEGRITY_SIG_JSON);
    let orig_sig = fs::read(&sig_path).expect("read sig");
    fs::write(&sig_path, sign_manifest(b"other bytes\n", &key.priv_pem).unwrap()).unwrap();
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("wrong sig must fail");
    assert!(matches!(err, IntegrityError::BadSignature(_)));
    fs::write(&sig_path, [0u8; 64]).unwrap();
    let err = check_dir(&tmp.path, &trust, st.clone()).expect_err("raw sig must fail");
    assert!(matches!(err, IntegrityError::BadSignature(_)));
    fs::write(&sig_path, &orig_sig).expect("restore sig");
    check_dir(&tmp.path, &trust, st).expect("restored ok");
}

#[test]
fn check_install_skips_without_trust_root() {
    let _why = br_testwhy::why!("documented: dev and test builds without an embedded trust root skip startup integrity checks (agents.md 2.5, 3.9)");
    let tmp = TempDir::new("skip");
    assert!(matches!(check_install(&tmp.path), CheckOutcome::Skipped));
    assert!(br_integrity::embedded_trust_root().is_none());
}

#[test]
fn enforce_without_trust_root_does_not_walk_the_folder() {
    let _why = br_testwhy::why!("5298e8f: dev/test builds walked the directory tree for driver dumps and timed out; enforce_or_exit returns immediately without an embedded trust root");
    assert!(br_integrity::embedded_trust_root().is_none());
    let tmp = TempDir::new("enforce-skip");
    let dump = tmp.path.join("worker").join("kernel.errors.txt");
    fs::create_dir_all(dump.parent().unwrap()).unwrap();
    fs::write(&dump, b"dump").unwrap();
    br_integrity::enforce_or_exit(&tmp.path, br_integrity::ProgramKind::Headless);
    assert!(dump.exists());
}

#[test]
fn update_manifest_sign_verify_and_tamper_detection() {
    let _why = br_testwhy::why!("documented: update.json and update.sig.json verification rejects tampered version or size fields (agents.md 3.9)");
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

#[test]
fn startup_active_retired_revoked_unknown() {
    let _why = br_testwhy::why!("documented: Startup allows active and retired keys, flags revoked keys with revoked_warning, and exits 86 on unknown keys (agents.md 3.9, 3.14)");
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

    match check_install_in(&install_a, &home, Some(&v1), now) {
        CheckOutcome::Ok(by) => {
            assert_eq!(by.status, KeyStatus::Active);
            assert!(!by.revoked_warning);
            assert_eq!(by.owner, "Alice (@alice)");
        }
        o => panic!("expected Ok, got {o:?}"),
    }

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

    let install_x = t.path.join("install-x");
    create_signed_layout(&install_x, "0.4.2", &[("app.exe", b"x")], &KeyPair::generate());
    assert!(matches!(
        check_install_in(&install_x, &home, Some(&v1), now),
        CheckOutcome::Failed(IntegrityError::BadSignature(_))
    ));
    assert_eq!(br_integrity::exit_code_for(&IntegrityError::BadSignature(String::new())), 86);
}

#[test]
fn startup_uses_trust_shipped_in_install_root() {
    let _why = br_testwhy::why!("documented: startup integrity loads trust files shipped in the install root alongside embedded v1 (agents.md 3.14)");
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

#[test]
fn tampered_stored_trust_is_ignored() {
    let _why = br_testwhy::why!("documented: tampered stored trust files are ignored and logged without key bytes while keeping verified v1 (agents.md 3.14)");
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

#[test]
fn stored_chain_with_gap_is_ignored() {
    let _why = br_testwhy::why!("documented: stored trust chain with a version gap is ignored until the missing step is present (agents.md 3.14)");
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

    chain.write(&dir, 2, 2);
    let vt = load_trust_from_dir(&v1, Some(&dir), SystemTime::now(), &mut |_, _| {}).unwrap();
    assert_eq!(vt.trust.version, 3);
}

#[test]
fn load_trust_dir_is_strict() {
    let _why = br_testwhy::why!("documented: load_trust_dir rejects a trust directory with missing signature files instead of silently falling back (agents.md 3.14)");
    let t = TempDir::new("k2-strict");
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    chain.next(FAR, |_| {});
    chain.write(&t.path, 1, 2);
    assert_eq!(load_trust_dir(&t.path, SystemTime::now()).unwrap().trust.version, 2);
    fs::remove_file(t.path.join("trust-2.sig.json")).unwrap();
    assert!(load_trust_dir(&t.path, SystemTime::now()).is_err());
}

#[test]
fn golden_fixture_verifies_and_detects_modified_copy() {
    let _why = br_testwhy::why!("32ca43e: git autocrlf broke golden integrity fixtures; byte-exact golden fixture must verify and catch any modified byte");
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

#[test]
#[ignore]
fn regenerate_golden_fixture() {
    let _why = br_testwhy::why!("tool: rebuilds the golden layout/trust fixture after an intended format change (test rule 1); never run in CI");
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

#[test]
fn copy_outside_root_checked_against_manifest_f4() {
    let _why = br_testwhy::why!("8d46ade (F4): MCP relay copy outside install dir was never verified; check_copy_of checks copy bytes against signed manifest");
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

#[test]
fn io_error_has_its_own_exit_code() {
    let _why = br_testwhy::why!("8d46ade (F2): integrity tamper exits 86 (stop retries) while transient I/O errors exit 87 (allow retry) (agents.md 3.9)");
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

#[test]
fn junk_above_a_good_stored_chain_keeps_the_verified_prefix() {
    let _why = br_testwhy::why!("5a91b12 (M18): one bad stored trust file dropped the whole chain; load_trust_from_dir must keep the longest verified prefix");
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
    let _why = br_testwhy::why!("5cecacf: Intel GPU compiler kernel.errors.txt triggered exit 86; remove_known_driver_dumps deletes only kernel.errors.txt");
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

    assert!(matches!(
        check_dir(&tmp.path, &trust, Purpose::Startup),
        Err(IntegrityError::Unlisted(_))
    ));

    let removed = br_integrity::remove_known_driver_dumps(&tmp.path);
    assert_eq!(removed.len(), 3);
    assert!(!root_dump.exists());
    assert!(!nested_dump.exists());
    assert!(!deep_dump.exists());

    check_dir(&tmp.path, &trust, Purpose::Startup).expect("tree verifies clean after cleanup");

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

#[test]
fn check_dir_finds_a_change_in_every_file_with_parallel_hashing() {
    let _why = br_testwhy::why!("F9: files are hashed on several threads; every file must still be hashed and the first bad path in the list reported");
    let dir = TempDir::new("parallel-hash");
    let key = KeyPair::generate();
    let names: Vec<String> = (0..24).map(|i| format!("f{i:02}.bin")).collect();
    let data: Vec<Vec<u8>> = (0..24usize).map(|i| vec![i as u8; 1 + (i * 7919) % 50_000]).collect();
    let files: Vec<(&str, &[u8])> = names.iter().map(String::as_str).zip(data.iter().map(Vec::as_slice)).collect();
    create_signed_layout(&dir.path, "1.0.0", &files, &key);
    let (_chain, trust) = single_key_trust(&key);
    assert!(check_dir(&dir.path, &trust, Purpose::Startup).is_ok());
    for (name, bytes) in names.iter().zip(&data) {
        let mut bad = bytes.clone();
        *bad.last_mut().unwrap() ^= 1;
        fs::write(dir.path.join(name), &bad).unwrap();
        match check_dir(&dir.path, &trust, Purpose::Startup) {
            Err(IntegrityError::Changed(p)) => assert_eq!(&p, name),
            other => panic!("{name}: {other:?}"),
        }
        fs::write(dir.path.join(name), bytes).unwrap();
    }
    for i in [20, 3, 11] {
        let mut bad = data[i].clone();
        bad[0] ^= 1;
        fs::write(dir.path.join(&names[i]), &bad).unwrap();
    }
    assert!(matches!(
        check_dir(&dir.path, &trust, Purpose::Startup),
        Err(IntegrityError::Changed(p)) if p == names[3]
    ));
}

#[test]
fn trust_gap_is_closed_by_files_of_the_install_folder() {
    let _why = br_testwhy::why!("s21 I4: after the cache was cleared the agent stored only the fetched trust-3, the shipped trust-2 was read as a separate chain, and a revoked key stayed accepted; both folders now make one verified chain");
    let t = TempDir::new("i4-gap");
    let home = t.path.join("home");
    let install = t.path.join("install");
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let v1 = root_of(&chain);
    chain.next(FAR, |_| {});
    chain.next(FAR, |tf| set_status(tf, &a.id, KeyStatus::Revoked));
    create_signed_layout(&install, "0.4.2", &[("app.exe", b"a")], &a);
    chain.write(&install, 1, 2);
    let stored = br_contracts::DataPaths::trust_dir(&home);
    chain.write(&stored, 3, 3);
    let version = || {
        br_integrity::load_startup_trust_with_root(&v1, &home, &install, SystemTime::now())
            .expect("v1 verifies")
            .trust
            .version
    };
    assert_eq!(version(), 3);
    match check_install_in(&install, &home, Some(&v1), SystemTime::now()) {
        CheckOutcome::Ok(by) => assert!(by.revoked_warning),
        o => panic!("expected Ok, got {o:?}"),
    }

    fs::write(stored.join("trust-2.json"), b"{}").unwrap();
    assert_eq!(version(), 3, "a damaged copy in one folder does not hide the good one in the other");

    let forged = fs::read_to_string(stored.join("trust-3.json")).unwrap().replace("2099-01-01", "2098-01-01");
    fs::write(stored.join("trust-3.json"), forged).unwrap();
    assert_eq!(version(), 2, "a file that fails verification is never used");
}

#[test]
fn a_release_refuses_the_evaluation_chain_and_keeps_its_own_trust_state() {
    let _why = br_testwhy::why!("D-21: hand-check builds are signed by a chain of their own; a release must refuse its files, updates and trust files, and an evaluation build must not see or write the folder that keeps a stored revocation");
    let t = TempDir::new("d21-chains");
    let home = t.path.join("home");
    let now = SystemTime::now();
    let (release, eval) = (KeyPair::generate(), KeyPair::generate());
    let mut release_chain = TestChain::new(&[(&release, "Alice (@alice)")], FAR);
    let mut eval_chain = TestChain::new(&[(&eval, EVAL_OWNER)], FAR);
    let (release_root, eval_root) = (root_of(&release_chain), root_of(&eval_chain));
    assert!(eval_root.is_eval() && !release_root.is_eval());

    let app = t.path.join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("a.exe"), b"program").unwrap();
    let bytes = build_manifest(&app, "1.0.0").unwrap().to_bytes().unwrap();
    fs::write(app.join(INTEGRITY_JSON), &bytes).unwrap();
    fs::write(app.join(INTEGRITY_SIG_JSON), eval.sign_json(&bytes)).unwrap();
    assert!(matches!(check_install_in(&app, &home, Some(&eval_root), now), CheckOutcome::Ok(s) if s.owner == EVAL_OWNER));
    assert!(matches!(
        check_install_in(&app, &home, Some(&release_root), now),
        CheckOutcome::Failed(IntegrityError::BadSignature(_))
    ));
    let release_trust = release_root.verify_v1(now).unwrap();
    assert!(check_dir(&app, &release_trust, Purpose::Installer).is_err());
    let sig = eval.sign_json(&bytes);
    assert!(verify_manifest_signature(&bytes, &sig, &release_trust, Purpose::Update { channel: "stable".into() }).is_err());

    eval_chain.next(FAR, |_| {});
    let shared = release_root.local_trust_dir(&home);
    eval_chain.write(&shared, 2, 2);
    let mut ignored = 0;
    let trust = load_trust_from_dir(&release_root, Some(&shared), now, &mut |_, _| ignored += 1).unwrap();
    assert_eq!((trust.trust.version, ignored), (1, 1));

    release_chain.next(FAR, |tf| set_status(tf, &release.id, KeyStatus::Revoked));
    release_chain.write(&shared, 2, 2);
    assert_ne!(eval_root.local_trust_dir(&home), shared);
    assert!(matches!(check_install_in(&app, &home, Some(&eval_root), now), CheckOutcome::Ok(_)));
    let trust = load_trust_from_dir(&release_root, Some(&shared), now, &mut |_, r| panic!("{r}")).unwrap();
    assert_eq!(trust.trust.keys[&release.id].status, Some(KeyStatus::Revoked));
}

fn urgent_mark(version: &str, since: &str, reason: &str) -> br_integrity::EmergencyManifest {
    br_integrity::EmergencyManifest {
        format: MANIFEST_FORMAT,
        version: version.to_string(),
        update_sha256: "0".repeat(64),
        class: "privacy".to_string(),
        reason: reason.to_string(),
        emergency_since: since.to_string(),
    }
}

#[test]
fn u4_an_emergency_reason_holds_no_address_and_nothing_invisible_and_fits_the_notification() {
    let _why = br_testwhy::why!("U4 review 10: web addresses, most invisible characters and 120 emoji (240 UTF-16 units, cut off in a notification) passed the reason check; Rust and Scripts/release_emergency.py now refuse the same examples");
    let ok = |reason: &str| urgent_mark("0.8.1", "0.8.1", reason).validate().is_ok();
    let (x121, locks) = ("x".repeat(121), "\u{1F512}".repeat(61));
    for bad in [
        "", " x", "a\nb", &x121, &locks, "See https://example.com", "Go to WWW.example.com", "a\u{200b}b", "a\u{202e}b",
        "a\u{2060}b", "a\u{ad}b", "a\u{61c}b", "a\u{E0041}b", "a\u{7f}b", "a\u{fff9}b",
    ] {
        assert!(!ok(bad), "{bad:?}");
    }
    for good in ["x".repeat(120), "\u{1F512}".repeat(60), "Größe, 日本語, e.g. a \"quoted\" word".to_string()] {
        assert!(ok(&good), "{good:?}");
    }
}

#[test]
fn u4_only_a_higher_patch_number_is_urgent() {
    let _why = br_testwhy::why!("U4 review 6: 0.8.0-beta took a marked 0.8.0 as urgent although no patch number was raised; the patch number of the repair must be higher than the installed one");
    let applies = |installed: &str, version: &str, since: &str| {
        urgent_mark(version, since, "Why").applies_to(&semver::Version::parse(installed).unwrap())
    };
    for (installed, version, since, want) in [
        ("0.8.0-beta", "0.8.0", "0.8.0", false),
        ("0.8.1-beta", "0.8.1", "0.8.1", false),
        ("0.8.1-beta", "0.8.2", "0.8.1", false),
        ("0.8.0-beta", "0.8.1-beta", "0.8.1-beta", true),
        ("0.8.0", "0.8.2", "0.8.1-beta", true),
        ("0.8.1", "0.8.2", "0.8.1", false),
        ("0.7.1", "0.8.1", "0.8.1", false),
    ] {
        assert_eq!(applies(installed, version, since), want, "{installed} -> {version} since {since}");
    }
}
