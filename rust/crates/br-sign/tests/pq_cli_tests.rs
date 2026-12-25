// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5 hybrid signing with the real br-sign binary: ML-DSA halves, a format-2 trust chain,
//! hybrid integrity and update signatures next to the classical update.sig.json.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use br_trust::{SigFile, TRUST_FORMAT, TRUST_FORMAT_PQ, TrustFile};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
const PW: &str = "correct horse battery staple";

struct Tmp(PathBuf);

impl Tmp {
    fn new(label: &str) -> Self {
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"K:\scratch\br-rust\test-tmp"));
        let p = base.join(format!(
            "pq-sign-{label}-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn br_sign(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_br-sign"))
        .args(args)
        .env("BR_SIGN_PASSPHRASE", PW)
        .output()
        .expect("spawn br-sign")
}

fn ok(args: &[&str]) -> String {
    let out = br_sign(args);
    assert!(
        out.status.success(),
        "br-sign {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn key(dir: &Path, name: &str, role: &str, pq: bool) -> (PathBuf, PathBuf) {
    let (k, p) = (dir.join(format!("{name}.pem")), dir.join(format!("{name}.pub")));
    let mut args = vec!["keygen", "--role", role, "--encrypt", "--private", s(&k), "--public", s(&p)];
    if pq {
        args.push("--pq");
    }
    ok(&args);
    (k, p)
}

const EXPIRES: &str = "2099-01-01T00:00:00Z";

fn init(out: &Path, roots: &[(PathBuf, PathBuf)], rel: &Path, pq: bool) {
    let mut args = vec!["trust", "init"];
    if pq {
        args.push("--pq");
    }
    for (_, p) in roots {
        args.extend(["--root", s(p)]);
    }
    args.extend([
        "--threshold", "2", "--release", s(rel), "--owner", "Maintainer (@m)", "--channels",
        "dev,stable", "--expires", EXPIRES, "--out", s(out),
    ]);
    ok(&args);
    let t1 = out.join("trust-1.json");
    ok(&["trust", "sign", "--key", s(&roots[0].0), s(&t1)]);
    ok(&["trust", "sign", "--key", s(&roots[1].0), s(&t1)]);
    ok(&["trust", "verify", s(out)]);
}

#[test]
fn hybrid_ceremony_manifest_and_update() {
    let _why = br_testwhy::why!("d0ff35b: format-2 hybrid signing requires ML-DSA-65 halves and dual update.sig.json without mldsa65 for 0.4.4 compatibility (agents.md 3.14)");
    let t = Tmp::new("flow");
    let keys = t.0.join("keys");
    let r1 = key(&keys, "root1", "root", true);
    let r2 = key(&keys, "root2", "root", true);
    let r3 = key(&keys, "root3", "root", false);
    let rel = key(&keys, "release", "release", false);
    for (k, p) in [&r3, &rel] {
        ok(&["pq-keygen", "--encrypt", "--private", s(k), "--public", s(p)]);
    }
    for f in ["root1.pem.mldsa65", "root1.pub.mldsa65", "release.pem.mldsa65", "release.pub.mldsa65"] {
        assert!(keys.join(f).is_file(), "{f}");
    }
    let enc = fs::read_to_string(keys.join("release.pem.mldsa65")).unwrap();
    assert!(enc.contains("ENCRYPTED PRIVATE KEY"));

    let roots = [r1, r2, r3];
    let pq_dir = t.0.join("trust-pq");
    let classic_dir = t.0.join("trust");
    init(&pq_dir, &roots, &rel.1, true);
    init(&classic_dir, &roots, &rel.1, false);
    let t_pq = TrustFile::from_bytes(&fs::read(pq_dir.join("trust-1.json")).unwrap()).unwrap();
    assert_eq!(TRUST_FORMAT_PQ, t_pq.format);
    assert!(t_pq.keys.values().all(|k| k.mldsa65.is_some()));
    let t_cl = TrustFile::from_bytes(&fs::read(classic_dir.join("trust-1.json")).unwrap()).unwrap();
    assert_eq!(TRUST_FORMAT, t_cl.format);
    let sig_pq = fs::read_to_string(pq_dir.join("trust-1.sig.json")).unwrap();
    assert!(sig_pq.contains("mldsa65"));
    assert!(!fs::read_to_string(classic_dir.join("trust-1.sig.json")).unwrap().contains("mldsa65"));

    ok(&["key-check", "--key", s(&rel.0), "--trust", s(&pq_dir), "--version", "0.4.5-beta"]);
    let moved = keys.join("release.pem.mldsa65.off");
    fs::rename(keys.join("release.pem.mldsa65"), &moved).unwrap();
    let out = br_sign(&["key-check", "--key", s(&rel.0), "--trust", s(&pq_dir), "--version", "0.4.5-beta"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("ML-DSA-65 half"));
    fs::rename(&moved, keys.join("release.pem.mldsa65")).unwrap();

    let layout = t.0.join("layout");
    fs::create_dir_all(&layout).unwrap();
    fs::write(layout.join("app.exe"), b"app-bytes").unwrap();
    ok(&["manifest", s(&layout), "--key", s(&rel.0), "--trust", s(&pq_dir), "--version", "0.4.5-beta"]);
    let isig = SigFile::from_bytes(&fs::read(layout.join("integrity.sig.json")).unwrap()).unwrap();
    assert!(isig.signatures[0].mldsa65.is_some());
    ok(&["verify", s(&layout), "--trust", s(&pq_dir)]);

    ok(&["manifest", s(&layout), "--key", s(&rel.0), "--trust", s(&classic_dir), "--version", "0.4.5-beta"]);
    assert!(!br_sign(&["verify", s(&layout), "--trust", s(&pq_dir)]).status.success());

    let inst = t.0.join("BetterRecall-Setup-0.4.5-beta.exe");
    fs::write(&inst, b"installer bytes").unwrap();
    let out = t.0.join("update");
    ok(&[
        "update", "--installer", s(&inst), "--version", "0.4.5-beta", "--key", s(&rel.0), "--trust",
        s(&pq_dir), "--classic-trust", s(&classic_dir), "--out", s(&out),
    ]);
    let classic = fs::read_to_string(out.join("update.sig.json")).unwrap();
    assert!(!classic.contains("mldsa65"), "0.4.4 rejects unknown fields: {classic}");
    let hybrid = SigFile::from_bytes(&fs::read(out.join("update.pq.sig.json")).unwrap()).unwrap();
    assert!(hybrid.signatures[0].mldsa65.is_some());
    assert!(
        !br_sign(&[
            "update", "--installer", s(&inst), "--version", "0.4.5-beta", "--key", s(&rel.0),
            "--trust", s(&pq_dir), "--classic-trust", s(&pq_dir), "--out", s(&t.0.join("u2")),
        ])
        .status
        .success()
    );
}

#[test]
fn hybrid_trust_needs_every_half() {
    let _why = br_testwhy::why!("documented: format-2 trust init --pq requires ML-DSA-65 halves on all keys and pq-keygen checks key pair match (agents.md 3.14)");
    let t = Tmp::new("halves");
    let keys = t.0.join("keys");
    let r1 = key(&keys, "root1", "root", true);
    let r2 = key(&keys, "root2", "root", true);
    let r3 = key(&keys, "root3", "root", false);
    let rel = key(&keys, "release", "release", true);
    let out = br_sign(&[
        "trust", "init", "--pq", "--root", s(&r1.1), "--root", s(&r2.1), "--root", s(&r3.1),
        "--threshold", "2", "--release", s(&rel.1), "--owner", "M", "--expires", EXPIRES, "--out",
        s(&t.0.join("trust-pq")),
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("pq-keygen"));

    let other = key(&keys, "other", "root", false);
    assert!(!br_sign(&["pq-keygen", "--private", s(&r3.0), "--public", s(&other.1)]).status.success());
}

#[test]
fn u4_the_emergency_mark_is_signed_only_for_the_update_beside_it() {
    let _why = br_testwhy::why!("U4 (D-55 a, g) verified 2026-12-25 with throwaway keys: emergency.json is made, signed and verified next to its update.json with both signature forms, and refused for another update.json, a changed mark, an unknown class, an empty reason or another minor version");
    let t = Tmp::new("urgent");
    let keys = t.0.join("keys");
    let roots = [key(&keys, "root1", "root", true), key(&keys, "root2", "root", true)];
    let rel = key(&keys, "release", "release", true);
    let (pq, classic) = (t.0.join("trust-pq"), t.0.join("trust"));
    init(&pq, &roots, &rel.1, true);
    init(&classic, &roots, &rel.1, false);
    let out = t.0.join("out");
    let setup = t.0.join("Setup.exe");
    fs::write(&setup, b"installer").unwrap();
    ok(&["update", "--installer", s(&setup), "--version", "0.8.2", "--out", s(&out), "--unsigned"]);
    let (update, mark) = (out.join("update.json"), out.join("emergency.json"));
    let make = |class: &str, reason: &str, since: &str| {
        br_sign(&["emergency", "--update", s(&update), "--class", class, "--reason", reason, "--since", since, "--out", s(&out)])
    };
    for (class, reason, since) in [("speed", "Why", "0.8.1"), ("privacy", "", "0.8.1"), ("privacy", "Why", "0.7.9"), ("privacy", "Why", "0.8.3"), ("privacy", "Two\nlines", "0.8.1")] {
        assert!(!make(class, reason, since).status.success(), "{class} {reason:?} {since}");
        assert!(!mark.exists());
    }
    assert!(make("privacy", "Hidden programs were saved", "0.8.1").status.success());
    let common = ["--kind", "emergency", "--trust", s(&pq), "--classic-trust", s(&classic), "--version", "0.8.2"];
    let sign = [&["sign-file", s(&mark)][..], &common, &["--key", s(&rel.0)]].concat();
    let verify = [&["verify-file", s(&mark)][..], &common].concat();
    ok(&sign);
    ok(&verify);
    for (dir, sig) in [(&pq, "emergency.pq.sig.json"), (&classic, "emergency.sig.json")] {
        let root = br_integrity::TrustRoot::from_dir(dir).unwrap();
        assert_eq!(root.emergency_sig_asset(), sig);
        let trust = root.verify_v1(std::time::SystemTime::now()).unwrap();
        let read = |n: &str| fs::read(out.join(n)).unwrap();
        let (m, _) = br_integrity::verify_emergency_manifest(&read("emergency.json"), &read(sig), &read("update.json"), &trust, "stable").unwrap();
        assert_eq!((m.class.as_str(), m.emergency_since.as_str()), ("privacy", "0.8.1"));
        assert!(br_integrity::verify_update_manifest(&read("emergency.json"), &read(sig), &trust, "stable").is_err());
    }

    let good = fs::read_to_string(&mark).unwrap();
    fs::write(&mark, good.replace("Hidden", "Secret")).unwrap();
    assert!(!br_sign(&verify).status.success(), "changed mark");
    fs::write(&mark, &good).unwrap();
    ok(&verify);
    fs::write(&setup, b"another installer").unwrap();
    ok(&["update", "--installer", s(&setup), "--version", "0.8.2", "--out", s(&out), "--unsigned"]);
    assert!(!br_sign(&verify).status.success(), "another update.json");
    assert!(!br_sign(&sign).status.success(), "another update.json");
}
