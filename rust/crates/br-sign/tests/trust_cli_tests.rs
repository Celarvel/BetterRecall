// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Integration tests for `br-sign keygen --role` and `br-sign trust` subcommands (stage K1).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use br_trust::{KeyStatus, RevokeReason, SigFile, TrustFile};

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
        let path = base.join(format!("k1-sign-{label}-{pid}-{id}"));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_br_sign(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_br-sign"))
        .args(args)
        .output()
        .expect("spawn br-sign")
}

fn keygen(dir: &Path, name: &str, role: Option<&str>) -> (PathBuf, PathBuf, String) {
    let priv_p = dir.join(format!("{name}.priv.pem"));
    let pub_p = dir.join(format!("{name}.pub.pem"));
    let mut args = vec!["keygen"];
    if let Some(r) = role {
        args.push("--role");
        args.push(r);
    }
    args.push("--private");
    args.push(priv_p.to_str().unwrap());
    args.push("--public");
    args.push(pub_p.to_str().unwrap());
    let out = run_br_sign(&args);
    assert!(
        out.status.success(),
        "keygen failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let fp = String::from_utf8(out.stdout).unwrap().trim().to_string();
    assert_eq!(fp.len(), 64);
    (priv_p, pub_p, fp)
}

#[test]
fn trust_cli_end_to_end_init_next_sign_verify() {
    let tmp = TempDir::new("e2e");
    let keys_dir = tmp.path.join("keys");
    let trust_dir = tmp.path.join("trust");
    fs::create_dir_all(&keys_dir).unwrap();

    // Generate 4 root keys and 3 release keys (also test keygen without --role).
    let (r1_priv, r1_pub, _r1_id) = keygen(&keys_dir, "r1", Some("root"));
    let (r2_priv, r2_pub, _r2_id) = keygen(&keys_dir, "r2", Some("root"));
    let (_r3_priv, r3_pub, r3_id) = keygen(&keys_dir, "r3", Some("root"));
    let (r4_priv, r4_pub, r4_id) = keygen(&keys_dir, "r4", Some("root"));
    let (_a_priv, a_pub, a_id) = keygen(&keys_dir, "rel-a", None);
    let (_b_priv, b_pub, b_id) = keygen(&keys_dir, "rel-b", Some("release"));
    let (_c_priv, c_pub, c_id) = keygen(&keys_dir, "rel-c", Some("release"));

    // Invalid --role rejected.
    let bad_role = run_br_sign(&[
        "keygen",
        "--role",
        "admin",
        "--private",
        keys_dir.join("bad.priv").to_str().unwrap(),
        "--public",
        keys_dir.join("bad.pub").to_str().unwrap(),
    ]);
    assert!(!bad_role.status.success());

    // trust init -> trust-1.json + empty trust-1.sig.json.
    let out = run_br_sign(&[
        "trust",
        "init",
        "--root",
        r1_pub.to_str().unwrap(),
        "--root",
        r2_pub.to_str().unwrap(),
        "--root",
        r3_pub.to_str().unwrap(),
        "--threshold",
        "2",
        "--release",
        a_pub.to_str().unwrap(),
        "--owner",
        "Alice (@alice)",
        "--expires",
        "2030-01-01T00:00:00Z",
        "--out",
        trust_dir.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "trust init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let t1_path = trust_dir.join("trust-1.json");
    let t1_sig_path = trust_dir.join("trust-1.sig.json");
    assert!(t1_path.is_file());
    assert!(t1_sig_path.is_file());
    let empty_sig = SigFile::from_bytes(&fs::read(&t1_sig_path).unwrap()).unwrap();
    assert!(empty_sig.signatures.is_empty());

    // Running trust init again refuses to overwrite trust-1.json.
    let dup_init = run_br_sign(&[
        "trust",
        "init",
        "--root",
        r1_pub.to_str().unwrap(),
        "--threshold",
        "1",
        "--release",
        a_pub.to_str().unwrap(),
        "--owner",
        "Alice (@alice)",
        "--expires",
        "2030-01-01T00:00:00Z",
        "--out",
        trust_dir.to_str().unwrap(),
    ]);
    assert!(!dup_init.status.success());

    // Verify before signing -> fails (exit 1).
    let unverified = run_br_sign(&["trust", "verify", trust_dir.to_str().unwrap()]);
    assert!(!unverified.status.success());

    // Sign trust-1 with r1 (re-sign with r1 to check replace), then r2.
    for key in [&r1_priv, &r1_priv, &r2_priv] {
        let s = run_br_sign(&[
            "trust",
            "sign",
            "--key",
            key.to_str().unwrap(),
            t1_path.to_str().unwrap(),
        ]);
        assert!(
            s.status.success(),
            "trust sign v1 failed: {}",
            String::from_utf8_lossy(&s.stderr)
        );
    }
    let sig1 = SigFile::from_bytes(&fs::read(&t1_sig_path).unwrap()).unwrap();
    assert_eq!(sig1.signatures.len(), 2);

    // trust next -> trust-2.json: add dev-only B, add C, replace root r3 with r4.
    let out = run_br_sign(&[
        "trust",
        "next",
        "--prev",
        t1_path.to_str().unwrap(),
        "--add-release",
        b_pub.to_str().unwrap(),
        "--owner",
        "Bob (@bob)",
        "--channels",
        "dev",
        "--add-release",
        c_pub.to_str().unwrap(),
        "--owner",
        "Carol (@carol)",
        "--channels",
        "dev,stable",
        "--replace-root",
        &r3_id,
        r4_pub.to_str().unwrap(),
        "--expires",
        "2031-01-01T00:00:00Z",
        "--out",
        trust_dir.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "trust next v2 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let t2_path = trust_dir.join("trust-2.json");
    assert!(t2_path.is_file());

    // Sign trust-2 with r1, r2, r4 (satisfies both old and new root sets).
    for key in [&r1_priv, &r2_priv, &r4_priv] {
        let s = run_br_sign(&[
            "trust",
            "sign",
            "--key",
            key.to_str().unwrap(),
            t2_path.to_str().unwrap(),
        ]);
        assert!(
            s.status.success(),
            "trust sign v2 failed: {}",
            String::from_utf8_lossy(&s.stderr)
        );
    }

    // trust next -> trust-3.json: retire A, revoke C.
    let out = run_br_sign(&[
        "trust",
        "next",
        "--prev",
        t2_path.to_str().unwrap(),
        "--retire",
        &a_id,
        "--revoke",
        &c_id,
        "--reason",
        "compromised",
        "--out",
        trust_dir.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "trust next v3 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let t3_path = trust_dir.join("trust-3.json");
    let t3 = TrustFile::from_bytes(&fs::read(&t3_path).unwrap()).unwrap();
    assert_eq!(t3.version, 3);
    assert_eq!(t3.keys[&a_id].status, Some(KeyStatus::Retired));
    assert_eq!(t3.keys[&c_id].status, Some(KeyStatus::Revoked));
    assert_eq!(t3.keys[&c_id].reason, Some(RevokeReason::Compromised));
    assert!(t3.root.keys.contains(&r4_id));

    // Sign trust-3 with r1 and r4.
    for key in [&r1_priv, &r4_priv] {
        let s = run_br_sign(&[
            "trust",
            "sign",
            "--key",
            key.to_str().unwrap(),
            t3_path.to_str().unwrap(),
        ]);
        assert!(
            s.status.success(),
            "trust sign v3 failed: {}",
            String::from_utf8_lossy(&s.stderr)
        );
    }

    // trust verify succeeds and prints versions, roles, statuses, owners, channels.
    let verify_out = run_br_sign(&["trust", "verify", trust_dir.to_str().unwrap()]);
    assert!(
        verify_out.status.success(),
        "trust verify failed: {}",
        String::from_utf8_lossy(&verify_out.stderr)
    );
    let stdout = String::from_utf8(verify_out.stdout).unwrap();
    assert!(stdout.contains("trust v1"));
    assert!(stdout.contains("trust v2"));
    assert!(stdout.contains("trust v3"));
    assert!(stdout.contains("role=root"));
    assert!(stdout.contains(&format!("{b_id} role=release status=active owner=\"Bob (@bob)\" channels=dev")));
    assert!(stdout.contains(&format!("{a_id} role=release status=retired owner=\"Alice (@alice)\" channels=dev,stable")));
    assert!(stdout.contains(&format!(
        "{c_id} role=release status=revoked reason=compromised owner=\"Carol (@carol)\" channels=dev,stable"
    )));
}

fn run_with_pass(args: &[&str], pass: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_br-sign"));
    cmd.args(args).env_remove("BR_SIGN_PASSPHRASE");
    if let Some(p) = pass {
        cmd.env("BR_SIGN_PASSPHRASE", p);
    }
    cmd.output().expect("spawn br-sign")
}

#[test]
fn key_check_reports_wrong_passphrase_without_signing() {
    let tmp = TempDir::new("keycheck");
    let d = &tmp.path;
    let p = |n: &str| d.join(n).to_str().unwrap().to_string();
    let pass = "correct horse battery";
    let out = run_with_pass(
        &["keygen", "--role", "release", "--encrypt", "--private", &p("rel.pem"), "--public", &p("rel.pub")],
        Some(pass),
    );
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let keyid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let ok = run_with_pass(&["key-check", "--key", &p("rel.pem")], Some(pass));
    assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
    assert_eq!(String::from_utf8_lossy(&ok.stdout).trim(), format!("ok: {keyid}"));
    let bad = run_with_pass(&["key-check", "--key", &p("rel.pem")], Some("wrong horse battery"));
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("wrong passphrase"));
}

#[test]
fn encrypted_keys_need_their_passphrase_to_sign() {
    let tmp = TempDir::new("enc");
    let d = &tmp.path;
    let p = |n: &str| d.join(n).to_str().unwrap().to_string();
    let pass = "correct horse battery";
    // Too short a passphrase is refused before any file is written.
    let short = run_with_pass(
        &["keygen", "--role", "root", "--encrypt", "--private", &p("s.pem"), "--public", &p("s.pub")],
        Some("short"),
    );
    assert!(!short.status.success());
    assert!(!d.join("s.pem").exists());
    for (name, role) in [("r1", "root"), ("rel", "release")] {
        let out = run_with_pass(
            &[
                "keygen", "--role", role, "--encrypt", "--private", &p(&format!("{name}.pem")),
                "--public", &p(&format!("{name}.pub")),
            ],
            Some(pass),
        );
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    let pem = fs::read_to_string(d.join("r1.pem")).unwrap();
    assert!(pem.contains("BEGIN ENCRYPTED PRIVATE KEY"), "stored encrypted");
    let trust = d.join("trust");
    let init = run_with_pass(
        &[
            "trust", "init", "--root", &p("r1.pub"), "--threshold", "1", "--release", &p("rel.pub"),
            "--owner", "Alice (@alice)", "--expires", "2030-01-01T00:00:00Z", "--out",
            trust.to_str().unwrap(),
        ],
        None,
    );
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    let t1 = trust.join("trust-1.json");
    let sign = |pw: Option<&str>| {
        run_with_pass(&["trust", "sign", "--key", &p("r1.pem"), t1.to_str().unwrap()], pw)
    };
    let none = sign(None);
    assert!(!none.status.success());
    assert!(String::from_utf8_lossy(&none.stderr).contains("BR_SIGN_PASSPHRASE"));
    let wrong = sign(Some("not the passphrase"));
    assert!(!wrong.status.success());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("wrong passphrase"));
    let ok = sign(Some(pass));
    assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
    let verify = run_with_pass(&["trust", "verify", trust.to_str().unwrap()], None);
    assert!(verify.status.success(), "{}", String::from_utf8_lossy(&verify.stderr));
}

/// Sweep 10 M16: a dev-only key is refused for a stable version before anything is signed.
#[test]
fn key_check_refuses_a_key_not_allowed_on_the_version_channel() {
    let tmp = TempDir::new("keychan");
    let d = &tmp.path;
    let p = |n: &str| d.join(n).to_str().unwrap().to_string();
    for (name, role) in [("r1", "root"), ("rel", "release")] {
        let out = run_with_pass(
            &["keygen", "--role", role, "--private", &p(&format!("{name}.pem")), "--public", &p(&format!("{name}.pub"))],
            None,
        );
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    let trust = d.join("trust");
    let init = run_with_pass(
        &[
            "trust", "init", "--root", &p("r1.pub"), "--threshold", "1", "--release", &p("rel.pub"),
            "--owner", "Dev (@dev)", "--channels", "dev", "--expires", "2030-01-01T00:00:00Z", "--out",
            trust.to_str().unwrap(),
        ],
        None,
    );
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    let t1 = trust.join("trust-1.json");
    let s = run_with_pass(&["trust", "sign", "--key", &p("r1.pem"), t1.to_str().unwrap()], None);
    assert!(s.status.success(), "{}", String::from_utf8_lossy(&s.stderr));
    let check = |v: &str| {
        run_with_pass(
            &["key-check", "--key", &p("rel.pem"), "--trust", trust.to_str().unwrap(), "--version", v],
            None,
        )
    };
    let dev = check("0.4.3-Prerelease");
    assert!(dev.status.success(), "{}", String::from_utf8_lossy(&dev.stderr));
    let stable = check("0.4.3");
    assert!(!stable.status.success());
    assert!(String::from_utf8_lossy(&stable.stderr).contains("stable channel"));
}
