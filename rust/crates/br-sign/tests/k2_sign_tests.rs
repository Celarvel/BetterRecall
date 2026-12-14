// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! K2: `manifest` / `update` / `pack` write and ship `*.sig.json` under the trust chain, and refuse a
//! signing key that is not `active` in the newest trust file.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use br_integrity::{
    INTEGRITY_SIG_JSON, KeyStatus, Purpose, UPDATE_JSON, UPDATE_SIG_JSON, check_dir,
    load_trust_dir, verify_update_manifest,
};
use br_trust::testkit::{KeyPair, TestChain, set_status};

const FAR: &str = "2099-01-01T00:00:00Z";
static NEXT: AtomicU64 = AtomicU64::new(1);

struct Tmp(PathBuf);

impl Tmp {
    fn new(label: &str) -> Self {
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"K:\scratch\br-rust\test-tmp"));
        let p = base.join(format!(
            "k2sign-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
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
        .output()
        .expect("run br-sign")
}

fn setup(t: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let a = KeyPair::generate();
    let r = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)"), (&r, "Rita (@rita)")], FAR);
    chain.next(FAR, |tf| set_status(tf, &r.id, KeyStatus::Retired));
    let trust = t.join("trust");
    chain.write(&trust, 1, 2);
    let a_pem = t.join("a.pem");
    let r_pem = t.join("r.pem");
    fs::write(&a_pem, &a.priv_pem).unwrap();
    fs::write(&r_pem, &r.priv_pem).unwrap();
    (trust, a_pem, r_pem)
}

fn layout(t: &Path) -> PathBuf {
    let l = t.join("layout");
    fs::create_dir_all(&l).unwrap();
    fs::write(l.join("app.exe"), b"app-bytes").unwrap();
    l
}

#[test]
fn manifest_writes_sig_json_verifiable_by_trust() {
    let _why = br_testwhy::why!("documented: br-sign manifest writes integrity.sig.json (no raw .sig) verifiable under the trust chain (agents.md 3.14)");
    let t = Tmp::new("manifest");
    let (trust, a_pem, _) = setup(&t.0);
    let l = layout(&t.0);
    let out = br_sign(&[
        "manifest",
        l.to_str().unwrap(),
        "--key",
        a_pem.to_str().unwrap(),
        "--trust",
        trust.to_str().unwrap(),
        "--version",
        "0.4.2",
    ]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(l.join(INTEGRITY_SIG_JSON).is_file());
    assert!(!l.join("integrity.sig").exists(), "raw signatures are no longer written");
    let vt = load_trust_dir(&trust, SystemTime::now()).unwrap();
    let by = check_dir(&l, &vt, Purpose::Startup).expect("layout verifies");
    assert_eq!(by.owner, "Alice (@alice)");

    let out = br_sign(&["verify", l.to_str().unwrap(), "--trust", trust.to_str().unwrap()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn signing_with_retired_key_is_refused() {
    let _why = br_testwhy::why!("5a91b12 (M16): br-sign manifest and update must refuse non-active release keys and leave no signature file (agents.md 3.14)");
    let t = Tmp::new("retired");
    let (trust, _, r_pem) = setup(&t.0);
    let l = layout(&t.0);
    let out = br_sign(&[
        "manifest",
        l.to_str().unwrap(),
        "--key",
        r_pem.to_str().unwrap(),
        "--trust",
        trust.to_str().unwrap(),
        "--version",
        "0.4.2",
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("refusing to sign"));
    assert!(!l.join(INTEGRITY_SIG_JSON).exists());

    let inst = t.0.join("Setup.exe");
    fs::write(&inst, b"MZ-setup").unwrap();
    let outdir = t.0.join("out");
    let out = br_sign(&[
        "update",
        "--installer",
        inst.to_str().unwrap(),
        "--version",
        "0.4.2",
        "--key",
        r_pem.to_str().unwrap(),
        "--trust",
        trust.to_str().unwrap(),
        "--out",
        outdir.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    assert!(!outdir.join(UPDATE_SIG_JSON).exists());
}

#[test]
fn update_writes_sig_json_verifiable_by_trust() {
    let _why = br_testwhy::why!("documented: br-sign update writes update.json and update.sig.json verifiable under the trust chain (agents.md 3.14)");
    let t = Tmp::new("update");
    let (trust, a_pem, _) = setup(&t.0);
    let inst = t.0.join("BetterRecall-Setup-0.4.2.exe");
    fs::write(&inst, b"MZ-setup-bytes").unwrap();
    let outdir = t.0.join("out");
    let out = br_sign(&[
        "update",
        "--installer",
        inst.to_str().unwrap(),
        "--version",
        "0.4.2",
        "--key",
        a_pem.to_str().unwrap(),
        "--trust",
        trust.to_str().unwrap(),
        "--out",
        outdir.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let vt = load_trust_dir(&trust, SystemTime::now()).unwrap();
    let (m, by) = verify_update_manifest(
        &fs::read(outdir.join(UPDATE_JSON)).unwrap(),
        &fs::read(outdir.join(UPDATE_SIG_JSON)).unwrap(),
        &vt,
        "stable",
    )
    .expect("update.json verifies");
    assert_eq!(m.version, "0.4.2");
    assert_eq!(by.owner, "Alice (@alice)");
}

#[test]
fn pack_ships_trust_files_and_refuses_signed_layout_without_trust() {
    let _why = br_testwhy::why!("documented: br-sign pack refuses a signed layout without --trust and ships trust chain files so installer verifies (agents.md 2.5, 3.14)");
    let t = Tmp::new("pack");
    let (trust, a_pem, _) = setup(&t.0);
    let l = layout(&t.0);
    let out = br_sign(&[
        "manifest",
        l.to_str().unwrap(),
        "--key",
        a_pem.to_str().unwrap(),
        "--trust",
        trust.to_str().unwrap(),
        "--version",
        "0.4.2",
    ]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let stub = PathBuf::from(env!("CARGO_BIN_EXE_br-sign"));
    let packed = t.0.join("packed.exe");
    let base = [
        "pack",
        "--stub",
        stub.to_str().unwrap(),
        "--layout",
        l.to_str().unwrap(),
        "--version",
        "0.4.2",
        "--out",
        packed.to_str().unwrap(),
    ];
    let out = br_sign(&base);
    assert!(!out.status.success(), "signed layout without --trust must be refused");

    let mut with_trust = base.to_vec();
    with_trust.extend(["--trust", trust.to_str().unwrap()]);
    let out = br_sign(&with_trust);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    for name in ["trust-1.json", "trust-1.sig.json", "trust-2.json", "trust-2.sig.json"] {
        assert!(l.join(name).is_file(), "{name} shipped in the layout");
    }
    let vt = load_trust_dir(&trust, SystemTime::now()).unwrap();
    check_dir(&l, &vt, Purpose::Installer).expect("layout with trust files verifies");
}
