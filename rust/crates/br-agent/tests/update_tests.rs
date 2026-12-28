// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Integration tests for signed auto-update (`br-agent::host::update`, stage I5)
//! against a local loopback HTTP server and throwaway P-256 keys.

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use br_contracts::{DataPaths, UpdateProgress};
use br_core::{AgentControl, AgentError, CancelSource, CancelToken, CommandProcessor};
use br_fetch::{Catalog, CatalogFile, Component};
use br_integrity::{UPDATE_JSON, UPDATE_SIG_JSON, UpdateManifest, sign_manifest, sign_update_manifest};
use chrono::{TimeZone, Utc};
use br_integrity::TrustRoot;
use br_integrity::KeyStatus;
use br_trust::testkit::{KeyPair, TestChain, set_status};

use br_agent::host::{AutoStep, AutoStepOutcome, UpdateTestConfig};
use br_integrity::{EMERGENCY_JSON, EMERGENCY_SIG_JSON};
use common::{LocalHttpServer, TempDir, make_test_host, sha256_hex, until};

const FAR: &str = "2099-01-01T00:00:00Z";

fn gen_keypair() -> (String, TrustRoot) {
    let kp = KeyPair::generate();
    let chain = TestChain::new(&[(&kp, "Jane Doe (@jdoe)")], FAR);
    (kp.priv_pem.clone(), root_of(&chain))
}

fn root_of(chain: &TestChain) -> TrustRoot {
    let (t, s) = chain.files(1);
    TrustRoot::new(t.to_vec(), s.to_vec())
}

struct SignedReleaseFixture {
    installer_name: String,
    installer_bytes: Vec<u8>,
    manifest_bytes: Vec<u8>,
    sig_bytes: Vec<u8>,
}

fn make_signed_release(
    version: &str,
    installer_name: &str,
    payload: Vec<u8>,
    priv_pem: &str,
) -> SignedReleaseFixture {
    let manifest = UpdateManifest {
        format: br_integrity::MANIFEST_FORMAT,
        version: version.to_string(),
        installer: installer_name.to_string(),
        size: payload.len() as u64,
        sha256: sha256_hex(&payload),
    };
    let (manifest_bytes, sig) = sign_update_manifest(&manifest, priv_pem).expect("sign manifest");
    SignedReleaseFixture {
        installer_name: installer_name.to_string(),
        installer_bytes: payload,
        manifest_bytes,
        sig_bytes: sig.to_vec(),
    }
}

#[derive(Default)]
struct ReleaseOpts {
    draft: bool,
    prerelease: bool,
    include_sig: bool,
    asset_size_override: Option<u64>,
    installer_url_override: Option<String>,
}

impl ReleaseOpts {
    fn signed() -> Self {
        Self {
            include_sig: true,
            ..Default::default()
        }
    }
}

fn populate_release(
    server: &LocalHttpServer,
    tag: &str,
    rel: &SignedReleaseFixture,
    opts: ReleaseOpts,
) -> serde_json::Value {
    let ver_path = format!("/releases/download/{tag}");
    let json_path = format!("{ver_path}/{UPDATE_JSON}");
    let sig_path = format!("{ver_path}/{UPDATE_SIG_JSON}");
    let exe_path = format!("{ver_path}/{}", rel.installer_name);

    server.set_file(&json_path, rel.manifest_bytes.clone());
    if opts.include_sig {
        server.set_file(&sig_path, rel.sig_bytes.clone());
    }
    server.set_file(&exe_path, rel.installer_bytes.clone());

    let mut assets = vec![
        serde_json::json!({
            "name": UPDATE_JSON,
            "size": rel.manifest_bytes.len(),
            "browser_download_url": server.asset_url(&json_path),
        }),
        serde_json::json!({
            "name": rel.installer_name,
            "size": opts.asset_size_override.unwrap_or(rel.installer_bytes.len() as u64),
            "browser_download_url": opts.installer_url_override.unwrap_or_else(|| server.asset_url(&exe_path)),
        }),
    ];
    if opts.include_sig {
        assets.push(serde_json::json!({
            "name": UPDATE_SIG_JSON,
            "size": rel.sig_bytes.len(),
            "browser_download_url": server.asset_url(&sig_path),
        }));
    }

    serde_json::json!({
        "tag_name": tag,
        "draft": opts.draft,
        "prerelease": opts.prerelease,
        "html_url": format!("{}tag/{tag}", server.release_prefix()),
        "published_at": "2026-11-22T10:00:00Z",
        "assets": assets,
    })
}

type LaunchLog = Arc<Mutex<Vec<(PathBuf, Vec<String>)>>>;

fn make_launcher() -> (LaunchLog, br_agent::host::InstallerLauncher) {
    let log: LaunchLog = Arc::new(Mutex::new(Vec::new()));
    let log_c = log.clone();
    let hook: br_agent::host::InstallerLauncher = Arc::new(move |path, args| {
        log_c
            .lock()
            .unwrap()
            .push((path.to_path_buf(), args.to_vec()));
        Ok(None)
    });
    (log, hook)
}

#[test]
fn newer_signed_release_check_download_and_apply() {
    let _why = br_testwhy::why!("I5 (1425311, 20037dd): signed release check, download (clearing busy flag before emitting done so immediate apply succeeds), verify, and silent /S apply (agents.md 3.2, 5)");
    let dir = TempDir::new("upd-happy");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release(
        "0.3.0",
        "BetterRecall-Setup-0.3.0.exe",
        vec![0x5Au8; 8192],
        &priv_pem,
    );
    let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());

    let (launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.3.0-dev".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    let st = host.update_check(&CancelToken::none()).expect("check ok");
    assert!(st.available);
    assert!(st.can_install);
    assert_eq!(st.latest_version.as_deref(), Some("0.3.0"));
    assert_eq!(st.installer_bytes, Some(8192));
    assert!(st.notes_url.as_deref().unwrap().ends_with("/tag/v0.3.0"));
    assert_eq!(st.state, "idle");

    let mut events: Vec<UpdateProgress> = Vec::new();
    let mut busy_at_done = None;
    host.update_download(
        &mut |p| {
            if p.phase == "done" {
                busy_at_done = Some(host.update_downloading_for_test());
            }
            events.push(p)
        },
        &CancelToken::none(),
    )
    .expect("download ok");
    assert_eq!(busy_at_done, Some(false));
    assert_eq!(events.first().map(|e| e.phase.as_str()), Some("checking"));
    assert!(events.iter().any(|e| e.phase == "downloading"));
    assert!(events.iter().any(|e| e.phase == "verifying"));
    assert_eq!(events.last().map(|e| e.phase.as_str()), Some("done"));

    let ver_dir = DataPaths::updates_dir(&dir.path().join("home")).join("0.3.0");
    let expected_exe = ver_dir.join("BetterRecall-Setup-0.3.0.exe");
    assert!(ver_dir.join(UPDATE_JSON).exists());
    assert!(ver_dir.join(UPDATE_SIG_JSON).exists());
    assert!(expected_exe.exists());

    let applied = host.update_apply().expect("apply ok");
    assert_eq!(applied.state, "applying");
    let calls = launches.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, expected_exe);
    assert_eq!(calls[0].1, vec!["/S".to_string()]);

    host.shutdown();
}

#[test]
fn update_rejects_all_invalid_or_untrusted_releases() {
    let _why = br_testwhy::why!("documented: I5 (1425311) signed updater must reject missing/flipped sig, wrong key, equal/older replay, tag/size mismatch, bad URL, and path-traversal installer names (agents.md 3.2)");
    let (priv_pem, pub_pem) = gen_keypair();
    let (other_priv, _) = gen_keypair();

    let assert_rejected = |label: &str,
                           current_ver: &str,
                           build_feed: &dyn Fn(&LocalHttpServer)| {
        let dir = TempDir::new(&format!("upd-rej-{label}"));
        let host = make_test_host(&dir);
        let server = LocalHttpServer::start(HashMap::new());
        build_feed(&server);
        let (launches, hook) = make_launcher();
        host.set_update_test_config(Some(UpdateTestConfig {
            feed_url: server.feed_url(),
            allowed_prefix: server.release_prefix(),
            trust_root: Some(pub_pem.clone()),
            current_version: Some(current_ver.to_string()),
            fast_retries: true,
            launcher: Some(hook),
            now_override: None,
        }));

        let st = host
            .update_check(&CancelToken::none())
            .expect("check returns status");
        assert!(!st.available, "case={label}: available must be false");

        let mut events: Vec<UpdateProgress> = Vec::new();
        let _ = host.update_download(&mut |p| events.push(p), &CancelToken::none());
        assert_eq!(
            events.last().map(|e| e.phase.as_str()),
            Some("failed"),
            "case={label}: download must fail, got {events:?}"
        );
        assert!(host.update_apply().is_err(), "case={label}: apply must refuse");
        assert!(launches.lock().unwrap().is_empty(), "case={label}: no launch");
        host.shutdown();
    };

    assert_rejected("missing-sig", "0.3.0-dev", &|server| {
        let rel = make_signed_release("0.3.0", "Setup.exe", b"abc".to_vec(), &priv_pem);
        let entry = populate_release(
            server,
            "v0.3.0",
            &rel,
            ReleaseOpts {
                include_sig: false,
                ..ReleaseOpts::signed()
            },
        );
        server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    });

    assert_rejected("flipped-sig", "0.3.0-dev", &|server| {
        let mut rel = make_signed_release("0.3.0", "Setup.exe", b"abc".to_vec(), &priv_pem);
        rel.sig_bytes[0] ^= 0x01;
        let entry = populate_release(server, "v0.3.0", &rel, ReleaseOpts::signed());
        server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    });

    assert_rejected("wrong-key", "0.3.0-dev", &|server| {
        let rel = make_signed_release("0.3.0", "Setup.exe", b"abc".to_vec(), &other_priv);
        let entry = populate_release(server, "v0.3.0", &rel, ReleaseOpts::signed());
        server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    });

    assert_rejected("replay-equal", "0.3.0", &|server| {
        let rel = make_signed_release("0.3.0", "Setup.exe", b"abc".to_vec(), &priv_pem);
        let entry = populate_release(server, "v0.3.0", &rel, ReleaseOpts::signed());
        server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    });

    assert_rejected("replay-older", "0.4.0", &|server| {
        let rel = make_signed_release("0.3.0", "Setup.exe", b"abc".to_vec(), &priv_pem);
        let entry = populate_release(server, "v0.3.0", &rel, ReleaseOpts::signed());
        server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    });

    assert_rejected("tag-mismatch", "0.3.0-dev", &|server| {
        let rel = make_signed_release("0.3.0", "Setup.exe", b"abc".to_vec(), &priv_pem);
        let entry = populate_release(server, "v0.3.1", &rel, ReleaseOpts::signed());
        server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    });

    assert_rejected("size-mismatch", "0.3.0-dev", &|server| {
        let rel = make_signed_release("0.3.0", "Setup.exe", b"abcdef".to_vec(), &priv_pem);
        let entry = populate_release(
            server,
            "v0.3.0",
            &rel,
            ReleaseOpts {
                asset_size_override: Some(999),
                ..ReleaseOpts::signed()
            },
        );
        server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    });

    assert_rejected("bad-url", "0.3.0-dev", &|server| {
        let rel = make_signed_release("0.3.0", "Setup.exe", b"abcdef".to_vec(), &priv_pem);
        let entry = populate_release(
            server,
            "v0.3.0",
            &rel,
            ReleaseOpts {
                installer_url_override: Some(format!("{}other/Setup.exe", server.base_url())),
                ..ReleaseOpts::signed()
            },
        );
        server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    });

    assert_rejected("path-sep", "0.3.0-dev", &|server| {
        let payload = b"abcdef".to_vec();
        let bad_json = format!(
            r#"{{"format":1,"version":"0.3.0","installer":"..\\evil.exe","size":{},"sha256":"{}"}}"#,
            payload.len(),
            sha256_hex(&payload)
        )
        .into_bytes();
        let sig = sign_manifest(&bad_json, &priv_pem).unwrap().to_vec();
        let rel = SignedReleaseFixture {
            installer_name: "..\\evil.exe".to_string(),
            installer_bytes: payload,
            manifest_bytes: bad_json,
            sig_bytes: sig,
        };
        let entry = populate_release(server, "v0.3.0", &rel, ReleaseOpts::signed());
        server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    });
}

#[test]
fn corrupted_installer_bytes_fail_and_leave_no_completed_file() {
    let _why = br_testwhy::why!("documented: I5 (1425311) SHA-256 mismatch on downloaded installer must fail verification, leave no final exe on disk, and refuse apply (agents.md 3.2)");
    let dir = TempDir::new("upd-corrupt");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release(
        "0.3.0",
        "Setup.exe",
        b"good-installer-bytes".to_vec(),
        &priv_pem,
    );
    let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file(
        "/releases/download/v0.3.0/Setup.exe",
        b"BAD!-installer-bytes".to_vec(),
    );
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());

    let (launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.3.0-dev".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    let mut events = Vec::new();
    host.update_download(&mut |p| events.push(p), &CancelToken::none())
        .expect("stream ends cleanly");
    assert_eq!(events.last().map(|e| e.phase.as_str()), Some("failed"));
    let exe = DataPaths::updates_dir(&dir.path().join("home"))
        .join("0.3.0")
        .join("Setup.exe");
    assert!(!exe.exists(), "corrupted installer must not be left at final path");
    assert!(host.update_apply().is_err());
    assert!(launches.lock().unwrap().is_empty());

    host.shutdown();
}

#[test]
fn installer_tampered_after_download_is_refused_by_apply() {
    let _why = br_testwhy::why!("documented: I5 (1425311) update_apply must re-verify signature and SHA-256 before launching and refuse an installer tampered after download (agents.md 3.2)");
    let dir = TempDir::new("upd-tamper");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release(
        "0.3.0",
        "Setup.exe",
        b"clean-installer-data".to_vec(),
        &priv_pem,
    );
    let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());

    let (launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.3.0-dev".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    let mut events = Vec::new();
    host.update_download(&mut |p| events.push(p), &CancelToken::none())
        .unwrap();
    assert_eq!(events.last().map(|e| e.phase.as_str()), Some("done"));

    let exe = DataPaths::updates_dir(&dir.path().join("home"))
        .join("0.3.0")
        .join("Setup.exe");
    fs::write(&exe, b"TAMPERED-installer!!").unwrap();

    let err = host.update_apply().unwrap_err();
    assert!(matches!(err, AgentError::InvalidOperation(_)));
    assert!(launches.lock().unwrap().is_empty());

    host.shutdown();
}

#[test]
fn drafts_skipped_and_prerelease_only_for_prerelease_running_version() {
    let _why = br_testwhy::why!("documented: I5 (1425311) release feed skips drafts and offers prereleases only when the running version is itself a prerelease (agents.md 3.2)");
    let dir = TempDir::new("upd-pre");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());

    let draft_rel = make_signed_release("0.5.0", "Setup-0.5.0.exe", b"draft".to_vec(), &priv_pem);
    let pre_rel = make_signed_release("0.4.0-rc.1", "Setup-0.4.0-rc.1.exe", b"pre".to_vec(), &priv_pem);
    let stable_rel = make_signed_release("0.3.1", "Setup-0.3.1.exe", b"stable".to_vec(), &priv_pem);

    let feed = vec![
        populate_release(
            &server,
            "v0.5.0",
            &draft_rel,
            ReleaseOpts {
                draft: true,
                ..ReleaseOpts::signed()
            },
        ),
        populate_release(
            &server,
            "v0.4.0-rc.1",
            &pre_rel,
            ReleaseOpts {
                prerelease: true,
                ..ReleaseOpts::signed()
            },
        ),
        populate_release(&server, "v0.3.1", &stable_rel, ReleaseOpts::signed()),
    ];
    server.set_file("/releases", serde_json::to_vec(&feed).unwrap());

    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem.clone()),
        current_version: Some("0.3.0".to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    }));
    let st_stable = host.update_check(&CancelToken::none()).unwrap();
    assert!(st_stable.available);
    assert_eq!(st_stable.latest_version.as_deref(), Some("0.3.1"));

    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.3.0-dev".to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    }));
    let st_pre = host.update_check(&CancelToken::none()).unwrap();
    assert!(st_pre.available);
    assert_eq!(st_pre.latest_version.as_deref(), Some("0.4.0-rc.1"));

    host.shutdown();
}

#[test]
fn cancel_mid_download_keeps_part_and_second_download_resumes() {
    let _why = br_testwhy::why!("documented: I5 (1425311) cancelling an update download preserves the .part file and the next download resumes via HTTP Range (agents.md 3.2)");
    let dir = TempDir::new("upd-resume");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let payload: Vec<u8> = (0..65536u32).map(|i| (i % 251) as u8).collect();
    let rel = make_signed_release("0.3.0", "Setup.exe", payload.clone(), &priv_pem);
    let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    let exe_path = "/releases/download/v0.3.0/Setup.exe";
    server.set_slow(exe_path, 4096, Duration::from_millis(1500));

    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.3.0-dev".to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    }));

    let ver_dir = DataPaths::updates_dir(&dir.path().join("home")).join("0.3.0");
    let part = ver_dir.join("Setup.exe.part");

    let cts = CancelSource::new();
    let token = cts.token();
    let mut events1 = Vec::new();
    thread::scope(|s| {
        s.spawn(|| {
            assert!(
                until(
                    || server.requests().iter().any(|r| r.path == exe_path)
                        && fs::metadata(&part).is_ok_and(|m| m.len() > 0),
                    Duration::from_secs(5),
                ),
                "installer request or .part file never appeared before cancel"
            );
            cts.cancel();
        });
        host.update_download(&mut |p| events1.push(p), &token)
            .unwrap();
    });
    assert_eq!(events1.last().map(|e| e.phase.as_str()), Some("cancelled"));
    assert!(part.exists(), ".part file must remain after cancel");
    assert!(fs::metadata(&part).unwrap().len() > 0);

    server.clear_slow();
    let mut events2 = Vec::new();
    host.update_download(&mut |p| events2.push(p), &CancelToken::none())
        .unwrap();
    assert_eq!(events2.last().map(|e| e.phase.as_str()), Some("done"));
    assert_eq!(fs::read(ver_dir.join("Setup.exe")).unwrap(), payload);
    assert!(
        server
            .requests()
            .iter()
            .any(|r| r.path == exe_path && r.range.is_some()),
        "second download should have sent a Range header to resume"
    );

    host.shutdown();
}

#[test]
fn no_key_build_reports_available_but_refuses_download_and_apply() {
    let _why = br_testwhy::why!("documented: I5 (1425311) builds without an embedded trust root report updates available with can_install = false and refuse download and apply (agents.md 3.2)");
    let dir = TempDir::new("upd-nokey");
    let host = make_test_host(&dir);
    let (priv_pem, _) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release("0.3.0", "Setup.exe", b"payload".to_vec(), &priv_pem);
    let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());

    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: None,
        current_version: Some("0.3.0-dev".to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    }));

    let st = host.update_check(&CancelToken::none()).unwrap();
    assert!(st.available);
    assert!(!st.can_install);
    assert_eq!(st.latest_version.as_deref(), Some("0.3.0"));
    assert_eq!(
        st.reason.as_deref(),
        Some(br_agent::host::update::NO_KEY_REASON)
    );

    let dl_err = host
        .update_download(&mut |_| {}, &CancelToken::none())
        .unwrap_err();
    match dl_err {
        AgentError::InvalidOperation(msg) => assert_eq!(msg, br_agent::host::update::NO_KEY_REASON),
        other => panic!("expected InvalidOperation, got {other:?}"),
    }

    let apply_err = host.update_apply().unwrap_err();
    match apply_err {
        AgentError::InvalidOperation(msg) => assert_eq!(msg, br_agent::host::update::NO_KEY_REASON),
        other => panic!("expected InvalidOperation, got {other:?}"),
    }

    host.shutdown();
}

#[test]
fn auto_update_scheduler_respects_setting_and_idle_gate() {
    let _why = br_testwhy::why!("documented: I5 (1425311) auto-updater honors enabled setting, downloads in background, defers apply while active or busy, and applies once idle (agents.md 3.2)");
    let dir = TempDir::new("upd-auto");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release("0.3.0", "Setup.exe", b"auto-installer".to_vec(), &priv_pem);
    let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());

    let (launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.3.0-dev".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    let now = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();

    let out_off = host.updater().auto_step(
        now,
        br_agent::host::update::AUTO_IDLE_THRESHOLD_MS + 1000,
        false,
        false,
        &CancelToken::none(),
    );
    assert_eq!(out_off, AutoStepOutcome::Disabled);
    assert!(server.requests().is_empty());
    assert!(launches.lock().unwrap().is_empty());

    let out_active = host
        .updater()
        .auto_step(now, 60_000, false, true, &CancelToken::none());
    assert_eq!(out_active, AutoStepOutcome::Downloaded);
    assert!(!server.requests().is_empty());
    assert!(launches.lock().unwrap().is_empty());

    let out_busy = host.updater().auto_step(
        now + chrono::Duration::minutes(15),
        br_agent::host::update::AUTO_IDLE_THRESHOLD_MS,
        true,
        true,
        &CancelToken::none(),
    );
    assert_eq!(out_busy, AutoStepOutcome::Deferred);
    assert!(launches.lock().unwrap().is_empty());

    let out_idle = host.updater().auto_step(
        now + chrono::Duration::minutes(30),
        br_agent::host::update::AUTO_IDLE_THRESHOLD_MS,
        false,
        true,
        &CancelToken::none(),
    );
    assert_eq!(out_idle, AutoStepOutcome::Applied);
    assert_eq!(launches.lock().unwrap().len(), 1);

    host.shutdown();
}

#[test]
fn an_automatic_update_download_waits_for_an_unmetered_connection() {
    let _why = br_testwhy::why!("D-7 the automatic update download ran on a metered connection; the check still runs, the download waits, the status says so, and it goes on when the connection is not metered");
    let dir = TempDir::new("upd-metered");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release("0.3.0", "Setup.exe", b"metered-installer".to_vec(), &priv_pem);
    let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    let (_, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.3.0-dev".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));
    let metered = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let probe = metered.clone();
    host.updater().metered().set_probe_for_test(
        Arc::new(move || {
            if probe.load(std::sync::atomic::Ordering::SeqCst) {
                br_agent::host::metered::Connection::Metered
            } else {
                br_agent::host::metered::Connection::Free
            }
        }),
        std::time::Duration::from_secs(30),
    );
    let now = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();
    let step = || host.updater().auto_step(now, 60_000, false, true, &CancelToken::none());

    assert_eq!(step(), AutoStepOutcome::Deferred);
    let st = host.updater().status(true);
    assert!(st.available && st.last_check.is_some());
    assert!(st.waits_for_unmetered);
    assert_eq!(st.downloaded_version, None);
    assert!(!host.updater().status(false).waits_for_unmetered);

    metered.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(!host.updater().status(true).waits_for_unmetered);
    assert_eq!(step(), AutoStepOutcome::Downloaded);
    host.shutdown();
}

#[test]
fn an_update_for_a_withdrawn_key_downloads_on_a_metered_connection_with_one_notice() {
    let _why = br_testwhy::why!("D-18 an update that replaces a withdrawn signing key waited on a metered connection; it downloads, the user is told once per version, also after a restart, and a connection that becomes metered does not stop it; with automatic updates off nothing is downloaded");
    use br_agent::host::metered::Connection;
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = TempDir::new("upd-metered-revoked");
    let (a, b) = (KeyPair::generate(), KeyPair::generate());
    let install = dir.path().join("install");
    fs::create_dir_all(&install).unwrap();
    let files = br#"{"format":1,"version":"0.2.0","files":[]}"#;
    fs::write(install.join(br_integrity::INTEGRITY_JSON), files).unwrap();
    fs::write(install.join(br_integrity::INTEGRITY_SIG_JSON), sign_manifest(files, &a.priv_pem).unwrap()).unwrap();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)"), (&b, "Bob (@bob)")], FAR);
    let root = root_of(&chain);
    chain.next(FAR, |tf| set_status(tf, &a.id, KeyStatus::Revoked));
    let server = LocalHttpServer::start(HashMap::new());
    serve_trust(&server, &chain, 2, 2);
    serve_release(&server, "0.3.0", &b, false);
    let now = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();
    let metered = Arc::new(AtomicBool::new(true));
    let notices = Mutex::new(Vec::new());
    let start = || {
        let host = make_test_host(&dir);
        host.set_update_test_config(Some(k3_config(&server, &root, "0.2.0", None)));
        let probe = metered.clone();
        host.updater().metered().set_probe_for_test(
            Arc::new(move || if probe.load(Ordering::SeqCst) { Connection::Metered } else { Connection::Free }),
            Duration::from_millis(10),
        );
        host
    };
    let step = |host: &br_agent::host::AgentHost, auto: bool| {
        host.updater().auto_step_with(
            now,
            &|| (60_000, false),
            auto,
            &|v, bytes| {
                notices.lock().unwrap().push((v.to_string(), bytes));
                host.updater().metered_notice_told(v);
            },
            &CancelToken::none(),
        )
    };
    let state = DataPaths::updates_dir(&dir.path().join("home")).join("state.json");
    let forget_download = || {
        let mut v: serde_json::Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
        v["downloaded"] = serde_json::Value::Null;
        fs::write(&state, v.to_string()).unwrap();
        fs::remove_dir_all(state.parent().unwrap().join("0.3.0")).unwrap();
    };

    let host = start();
    assert_eq!(step(&host, false), AutoStepOutcome::Disabled);
    assert_eq!(step(&host, true), AutoStepOutcome::Downloaded);
    assert!(host.updater().installed_key_revoked());
    assert_eq!(vec![("0.3.0".to_string(), 12)], *notices.lock().unwrap());
    host.shutdown();
    drop(host);

    forget_download();
    let host = start();
    assert!(!host.updater().status(true).waits_for_unmetered);
    assert_eq!(step(&host, true), AutoStepOutcome::Downloaded);
    assert_eq!(1, notices.lock().unwrap().len());
    host.shutdown();
    drop(host);

    forget_download();
    metered.store(false, Ordering::SeqCst);
    let asset = "/releases/download/v0.3.0/Setup.exe";
    server.set_slow(asset, 4, Duration::from_millis(1500));
    let before = server.request_paths().iter().filter(|p| *p == asset).count();
    let host = start();
    thread::scope(|s| {
        s.spawn(|| {
            until(|| server.request_paths().iter().filter(|p| *p == asset).count() > before, Duration::from_secs(20));
            metered.store(true, Ordering::SeqCst);
        });
        assert_eq!(step(&host, true), AutoStepOutcome::Downloaded);
    });
    assert!(server.request_paths().iter().filter(|p| *p == asset).count() > before + 1);
    host.shutdown();
}

const REVOKED_ASSET: &str = "/releases/download/v0.3.0/Setup.exe";

struct RevokedRig {
    dir: TempDir,
    server: LocalHttpServer,
    root: TrustRoot,
    key: KeyPair,
    metered: Arc<std::sync::atomic::AtomicBool>,
    told: Mutex<Vec<String>>,
}

impl RevokedRig {
    fn new(name: &str) -> Self {
        let dir = TempDir::new(name);
        let (a, b) = (KeyPair::generate(), KeyPair::generate());
        let install = dir.path().join("install");
        fs::create_dir_all(&install).unwrap();
        let files = br#"{"format":1,"version":"0.2.0","files":[]}"#;
        fs::write(install.join(br_integrity::INTEGRITY_JSON), files).unwrap();
        fs::write(install.join(br_integrity::INTEGRITY_SIG_JSON), sign_manifest(files, &a.priv_pem).unwrap()).unwrap();
        let mut chain = TestChain::new(&[(&a, "Alice (@alice)"), (&b, "Bob (@bob)")], FAR);
        let root = root_of(&chain);
        chain.next(FAR, |tf| set_status(tf, &a.id, KeyStatus::Revoked));
        let server = LocalHttpServer::start(HashMap::new());
        serve_trust(&server, &chain, 2, 2);
        let metered = Arc::new(std::sync::atomic::AtomicBool::new(true));
        Self { dir, server, root, key: b, metered, told: Mutex::new(Vec::new()) }
    }

    fn serve(&self, ver: &str, size: usize) -> Vec<u8> {
        let payload: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        let rel = make_signed_release(ver, "Setup.exe", payload.clone(), &self.key.priv_pem);
        let entry = populate_release(&self.server, &format!("v{ver}"), &rel, ReleaseOpts::signed());
        self.server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
        payload
    }

    fn host(&self) -> Arc<br_agent::host::AgentHost> {
        use br_agent::host::metered::Connection;
        let host = make_test_host(&self.dir);
        host.set_update_test_config(Some(k3_config(&self.server, &self.root, "0.2.0", None)));
        let probe = self.metered.clone();
        host.updater().metered().set_probe_for_test(
            Arc::new(move || if probe.load(std::sync::atomic::Ordering::SeqCst) { Connection::Metered } else { Connection::Free }),
            Duration::from_secs(30),
        );
        host
    }

    fn step(&self, host: &br_agent::host::AgentHost, hours: i64) -> AutoStepOutcome {
        let now = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap() + chrono::Duration::hours(hours);
        let tell = |v: &str, _: u64| self.told.lock().unwrap().push(v.to_string());
        host.updater().auto_step_with(now, &|| (60_000, false), true, &tell, &CancelToken::none())
    }

    fn loads(&self) -> usize {
        self.server.request_paths().iter().filter(|p| *p == REVOKED_ASSET).count()
    }
}

#[test]
fn failed_downloads_on_a_metered_connection_stop_after_two() {
    let _why = br_testwhy::why!("D-18 M1 review: an update for a withdrawn key that failed its checksum was loaded in full five times on the first day of a metered connection and then daily; after two failures of a version, also across a restart, it waits for an unmetered connection and says so");
    let rig = RevokedRig::new("upd-metered-bad");
    let mut bad = rig.serve("0.3.0", 4096);
    bad[7] ^= 1;
    rig.server.set_file(REVOKED_ASSET, bad);
    let host = rig.host();
    assert_eq!(AutoStepOutcome::Failed, rig.step(&host, 0));
    assert!(!host.updater().status(true).waits_for_unmetered);
    host.shutdown();
    drop(host);
    let host = rig.host();
    assert_eq!(AutoStepOutcome::Failed, rig.step(&host, 25));
    assert_eq!(2, rig.loads());
    host.shutdown();
    drop(host);
    let host = rig.host();
    for day in 2..6 {
        assert_eq!(AutoStepOutcome::Deferred, rig.step(&host, 25 * day));
    }
    assert_eq!(2, rig.loads());
    assert!(host.updater().status(true).waits_for_unmetered);
    rig.metered.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(AutoStepOutcome::Failed, rig.step(&host, 200));
    assert_eq!(3, rig.loads(), "an unmetered connection tries again as before");
    host.shutdown();
}

#[test]
fn a_server_that_never_resumes_costs_little_on_a_metered_connection() {
    let _why = br_testwhy::why!("D-18 M1 review: a server that broke off and ignored the resume request was asked nine times every 15 minutes on a metered connection, each time from the start, and no failure was counted; one download loads at most twice its size and two of them end it");
    let rig = RevokedRig::new("upd-metered-cut");
    rig.serve("0.3.0", 200_000);
    rig.server.ignore_range(REVOKED_ASSET);
    rig.server.cut_at(REVOKED_ASSET, 120_000);
    let host = rig.host();
    assert_eq!(AutoStepOutcome::Failed, rig.step(&host, 0));
    let first = rig.loads();
    assert!((2..=4).contains(&first), "{first}");
    assert_eq!(AutoStepOutcome::Failed, rig.step(&host, 1));
    let both = rig.loads();
    assert!(both <= 8, "{both}");
    assert_eq!(AutoStepOutcome::Deferred, rig.step(&host, 2));
    assert_eq!(both, rig.loads());
    assert!(host.updater().status(true).waits_for_unmetered);
    host.shutdown();
}

#[test]
fn a_metered_download_that_resumes_goes_on() {
    let _why = br_testwhy::why!("D-18 M1 review: the limit of two failures must not stop a download that breaks off again and again but goes on from the partial file, because it loads nothing twice");
    let rig = RevokedRig::new("upd-metered-resume");
    rig.serve("0.3.0", 200_000);
    let host = rig.host();
    for part in 1..=4 {
        rig.server.cut_at(REVOKED_ASSET, part * 40_000);
        assert_eq!(AutoStepOutcome::Failed, rig.step(&host, part as i64), "part {part}");
    }
    assert!(!host.updater().status(true).waits_for_unmetered);
    rig.server.cut_at(REVOKED_ASSET, 200_000);
    assert_eq!(AutoStepOutcome::Downloaded, rig.step(&host, 6));
    host.shutdown();
}

#[test]
fn an_outage_of_the_download_server_does_not_use_up_the_metered_attempts() {
    let _why = br_testwhy::why!("D-18 N1 review: an attempt that loaded nothing counted as a failed metered download, so a server outage of 20 minutes made the security update wait for an unmetered connection");
    let rig = RevokedRig::new("upd-metered-outage");
    let payload = rig.serve("0.3.0", 4096);
    rig.server.remove_file(REVOKED_ASSET);
    let host = rig.host();
    for hour in 0..4 {
        assert_eq!(AutoStepOutcome::Failed, rig.step(&host, hour), "hour {hour}");
    }
    assert!(!host.updater().status(true).waits_for_unmetered);
    rig.server.set_file(REVOKED_ASSET, payload);
    assert_eq!(AutoStepOutcome::Downloaded, rig.step(&host, 5));
    host.shutdown();
}

#[test]
fn a_metered_download_that_ends_offline_counts_what_it_loaded_twice() {
    let _why = br_testwhy::why!("D-18 N3 review: a metered download that loaded the same bytes twice and then lost the connection was not counted, so the limit of two never applied to it");
    let rig = RevokedRig::new("upd-metered-offline");
    rig.serve("0.3.0", 200_000);
    rig.server.ignore_range(REVOKED_ASSET);
    rig.server.cut_at(REVOKED_ASSET, 120_000);
    rig.server.set_slow(REVOKED_ASSET, 0, Duration::from_millis(700));
    let host = rig.host();
    thread::scope(|s| {
        let h = s.spawn(|| rig.step(&host, 0));
        assert!(until(|| rig.loads() >= 2, Duration::from_secs(20)));
        rig.server.stop_listening();
        assert_eq!(AutoStepOutcome::Failed, h.join().unwrap());
    });
    assert_eq!(2, rig.loads());
    assert_eq!(Some("No internet connection."), host.updater().status(true).error.as_deref());
    let state = DataPaths::updates_dir(&rig.dir.path().join("home")).join("state.json");
    let v: serde_json::Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    assert_eq!(Some(1), v["meteredFailedCount"].as_u64());
    host.shutdown();
}

#[test]
fn a_held_metered_notice_is_dropped_when_a_free_connection_loads_the_update() {
    let _why = br_testwhy::why!("D-18 N2 review: a notification that full screen held back said later that the update was downloaded on a metered connection although an unmetered one had loaded it");
    let rig = RevokedRig::new("upd-metered-held");
    let payload = rig.serve("0.3.0", 4096);
    rig.server.remove_file(REVOKED_ASSET);
    let host = rig.host();
    assert_eq!(AutoStepOutcome::Failed, rig.step(&host, 0));
    host.notify_security_update("0.3.0", 4096);
    rig.metered.store(false, std::sync::atomic::Ordering::SeqCst);
    rig.server.set_file(REVOKED_ASSET, payload);
    assert_eq!(AutoStepOutcome::Downloaded, rig.step(&host, 1));
    let shown = Mutex::new(Vec::new());
    host.flush_security_notice_with(&|| false, &|_, body| {
        shown.lock().unwrap().push(body.to_string());
        true
    });
    assert!(shown.lock().unwrap().is_empty(), "{shown:?}");
    host.shutdown();
}

#[test]
fn the_metered_notice_names_the_loaded_version_and_waits_until_it_can_be_shown() {
    let _why = br_testwhy::why!("D-18 L1 L2 review: the notification named the version of the last check although a newer one was downloaded, and counted as given while full screen held it back or the tray was missing; it comes once, as soon as it can be shown, and not at all when it is turned off");
    let rig = RevokedRig::new("upd-metered-notice");
    let host = rig.host();
    let now = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();
    rig.serve("0.3.0", 1000);
    host.updater().check_at(now, true, &CancelToken::none()).unwrap();
    rig.serve("0.4.0", 1000);
    rig.server.set_slow("/releases/download/v0.4.0/Setup.exe", 100, Duration::from_millis(1500));
    thread::scope(|s| {
        let h = s.spawn(|| rig.step(&host, 1));
        let loads = || {
            let st = host.updater().status(true);
            (st.metered_download && st.state == "downloading").then_some(st.latest_version)
        };
        assert!(until(|| loads().is_some(), Duration::from_secs(20)));
        assert_eq!(Some(Some("0.4.0".to_string())), loads());
        assert_eq!(AutoStepOutcome::Downloaded, h.join().unwrap());
    });
    assert!(!host.updater().status(true).metered_download);
    assert_eq!(vec!["0.4.0".to_string()], *rig.told.lock().unwrap());

    let shown = Mutex::new(Vec::new());
    let show = |on: bool| {
        let shown = &shown;
        move |_: &str, body: &str| {
            if on {
                shown.lock().unwrap().push(body.to_string());
            }
            on
        }
    };
    let state = DataPaths::updates_dir(&rig.dir.path().join("home")).join("state.json");
    let told = || {
        let v: serde_json::Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
        v["meteredNoticeVersion"].as_str().map(str::to_string)
    };
    host.notify_security_update("0.4.0", 1000);
    assert_eq!(None, told(), "no tray icon yet");
    host.flush_security_notice_with(&|| true, &show(true));
    host.flush_security_notice_with(&|| false, &show(false));
    assert!(shown.lock().unwrap().is_empty() && told().is_none());
    host.flush_security_notice_with(&|| false, &show(true));
    host.flush_security_notice_with(&|| false, &show(true));
    assert_eq!(Some("0.4.0".to_string()), told());
    assert_eq!(1, shown.lock().unwrap().len());
    assert!(shown.lock().unwrap()[0].starts_with("BetterRecall 0.4.0 (1 MB) was downloaded on a metered connection"));

    host.updater().metered_notice_told("");
    host.shutdown();
    drop(host);
    fs::write(DataPaths::settings_file(&rig.dir.path().join("home")), r#"{"notifications":{"muted":["securityUpdate"]}}"#).unwrap();
    let host = rig.host();
    rig.serve("0.5.0", 1000);
    assert_eq!(AutoStepOutcome::Downloaded, rig.step(&host, 30));
    host.notify_security_update("0.5.0", 1000);
    assert_eq!(Some("0.5.0".to_string()), told(), "turned off counts as told");
    host.shutdown();
}

#[test]
fn an_update_download_that_the_user_starts_runs_on_a_metered_connection() {
    let _why = br_testwhy::why!("D-7 the automatic update download waits on a metered connection; the one that the user starts must not wait");
    let dir = TempDir::new("upd-metered-user");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release("0.3.0", "Setup.exe", b"metered-user".to_vec(), &priv_pem);
    let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.3.0-dev".to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    }));
    host.updater()
        .metered()
        .set_probe_for_test(Arc::new(|| br_agent::host::metered::Connection::Metered), std::time::Duration::from_millis(10));
    let mut last = String::new();
    host.updater()
        .download(&mut |p| last = p.phase, &CancelToken::none())
        .unwrap();
    assert_eq!("done", last);
    host.shutdown();
}

#[test]
fn cleanup_on_start_removes_stale_downloaded_folder() {
    let _why = br_testwhy::why!("documented: I5 (1425311) cleanup_on_start deletes stale downloaded update folders once the running version matches and resets state to idle (agents.md 3.2)");
    let dir = TempDir::new("upd-clean");
    let home = dir.path().join("home");
    let updates_dir = DataPaths::updates_dir(&home);
    let stale_dir = updates_dir.join("0.3.0");
    fs::create_dir_all(&stale_dir).unwrap();
    fs::write(stale_dir.join("Setup.exe"), b"old-installer").unwrap();
    fs::write(
        updates_dir.join("state.json"),
        r#"{"lastCheck":"2026-11-22T10:00:00Z","latest":null,"downloaded":"0.3.0"}"#,
    )
    .unwrap();

    let host = make_test_host(&dir);
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: "http://127.0.0.1:1/releases".to_string(),
        allowed_prefix: "http://127.0.0.1:1/releases/".to_string(),
        trust_root: None,
        current_version: Some("0.3.0".to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    }));

    host.updater().cleanup_on_start();
    assert!(!stale_dir.exists(), "stale downloaded folder must be deleted");
    let st = host.update_status().unwrap();
    assert_eq!(st.downloaded_version, None);
    assert_eq!(st.state, "idle");

    host.shutdown();
}

#[test]
fn update_download_rejects_concurrent_update_and_models_running() {
    let _why = br_testwhy::why!("documented: 77a1eb7 update_download must refuse concurrent updates with ERR_UPDATE_BUSY and refuse while models download with ERR_MODELS_RUNNING_FOR_UPDATE (agents.md 3.2)");
    let dir = TempDir::new("upd-busy");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let payload = vec![0x5Au8; 16384];
    let rel = make_signed_release("0.3.0", "Setup.exe", payload, &priv_pem);
    let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    let exe_path = "/releases/download/v0.3.0/Setup.exe";
    server.set_slow(exe_path, 512, Duration::from_millis(2000));

    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.3.0-dev".to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    }));

    let cts1 = CancelSource::new();
    let tok1 = cts1.token();
    let host_bg = host.clone();
    let upd = thread::spawn(move || host_bg.update_download(&mut |_| {}, &tok1));

    assert!(
        until(
            || server.request_paths().iter().any(|p| p == exe_path),
            Duration::from_secs(5),
        ),
        "first update download never reached server"
    );
    assert!(host.is_busy_for_auto_update());
    let busy_err = host
        .update_download(&mut |_| {}, &CancelToken::none())
        .expect_err("concurrent update_download must fail");
    match busy_err {
        AgentError::InvalidOperation(msg) => assert_eq!(msg, CommandProcessor::ERR_UPDATE_BUSY),
        other => panic!("expected InvalidOperation ERR_UPDATE_BUSY, got {other:?}"),
    }
    cts1.cancel();
    upd.join().unwrap().expect("cancelled update returns Ok");
    assert!(!host.is_busy_for_auto_update());

    let weights = vec![0xABu8; 8192];
    let manifest = br#"{"id":"silero-vad","version":1}"#.to_vec();
    server.set_file("/silero-vad/silero_vad.onnx", weights.clone());
    server.set_file("/silero-vad/manifest.json", manifest.clone());
    server.set_slow("/silero-vad/silero_vad.onnx", 512, Duration::from_millis(2000));
    let rev = "0123456789abcdef0123456789abcdef01234567";
    let cat = Catalog {
        repo: "test/models".to_string(),
        revision: rev.to_string(),
        base_url: format!("https://huggingface.co/test/models/resolve/{rev}/"),
        components: vec![Component {
            id: "silero-vad".to_string(),
            sets: vec!["full".to_string()],
            bytes: (weights.len() + manifest.len()) as u64,
            files: vec![
                CatalogFile {
                    path: "manifest.json".to_string(),
                    size: manifest.len() as u64,
                    sha256: sha256_hex(&manifest),
                    backend: None,
                },
                CatalogFile {
                    path: "silero_vad.onnx".to_string(),
                    size: weights.len() as u64,
                    sha256: sha256_hex(&weights),
                    backend: None,
                },
            ],
        }],
    };
    cat.validate().unwrap();
    host.set_catalog_for_test(Some(cat.with_base_url_for_test(server.base_url())));

    let cts2 = CancelSource::new();
    let tok2 = cts2.token();
    let host_bg2 = host.clone();
    let mdl = thread::spawn(move || {
        host_bg2.models_download("silero-vad", &mut |_| {}, &tok2)
    });

    assert!(
        until(
            || server
                .request_paths()
                .iter()
                .any(|p| p == "/silero-vad/silero_vad.onnx"),
            Duration::from_secs(5),
        ),
        "model download never reached server"
    );
    let excl_err = host
        .update_download(&mut |_| {}, &CancelToken::none())
        .expect_err("update_download must refuse while models_download runs");
    match excl_err {
        AgentError::InvalidOperation(msg) => {
            assert_eq!(msg, CommandProcessor::ERR_MODELS_RUNNING_FOR_UPDATE);
        }
        other => panic!("expected InvalidOperation ERR_MODELS_RUNNING_FOR_UPDATE, got {other:?}"),
    }

    cts2.cancel();
    mdl.join().unwrap().expect("cancelled models returns Ok");
    host.shutdown();
}

#[test]
fn apply_watcher_detects_exit_code_3_and_records_failure() {
    let _why = br_testwhy::why!("f7db10e: failed silent installer exits went unnoticed; apply watcher must detect exit code 3, transition to error, and persist failedVersion/failedCount/failedAt (agents.md 5)");
    use std::os::windows::io::IntoRawHandle;
    use windows::Win32::Foundation::HANDLE;

    let dir = TempDir::new("upd-watcher-exit3");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release(
        "0.3.0",
        "BetterRecall-Setup-0.3.0.exe",
        vec![0x42u8; 1024],
        &priv_pem,
    );
    let gh_rel = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![gh_rel]).unwrap());

    let hook: br_agent::host::InstallerLauncher = Arc::new(move |_path, _args| {
        let child = std::process::Command::new("cmd")
            .args(["/c", "exit", "3"])
            .spawn()?;
        let raw = child.into_raw_handle();
        Ok(Some(HANDLE(raw as *mut _)))
    });

    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    let status = host
        .update_check(&CancelToken::none())
        .expect("check ok");
    assert!(status.available);

    host.update_download(&mut |_| {}, &CancelToken::none())
        .expect("download ok");

    let applied = host.update_apply().expect("apply ok");
    assert_eq!(applied.state, "applying");

    assert!(
        until(
            || host.update_status().unwrap().state == "error",
            Duration::from_secs(5),
        ),
        "state never transitioned to error"
    );

    let final_status = host.update_status().unwrap();
    assert_eq!(final_status.state, "error");
    assert!(
        final_status
            .error
            .as_deref()
            .unwrap_or("")
            .contains("setup exit code 3"),
        "error was {:?}",
        final_status.error
    );

    let state_path = DataPaths::updates_dir(&dir.path().join("home")).join("state.json");
    let state_raw = fs::read_to_string(&state_path).expect("read state.json");
    let state_json: serde_json::Value = serde_json::from_str(&state_raw).expect("parse state.json");
    assert_eq!(state_json["failedVersion"], "0.3.0");
    assert_eq!(state_json["failedCount"], 1);
    assert!(state_json["failedAt"].is_string());
}

#[test]
fn manager_start_reads_last_install_json_error_and_records_failure() {
    let _why = br_testwhy::why!("f7db10e: UpdateManager start reads last-install.json failure once, transitions to error, and stores lastInstallHandledUtc so restarts do not double-count (agents.md 5)");
    let dir = TempDir::new("upd-last-install");
    let updates_dir = DataPaths::updates_dir(&dir.path().join("home"));
    fs::create_dir_all(&updates_dir).unwrap();

    let state_path = updates_dir.join("state.json");
    let state_data = serde_json::json!({
        "downloaded": "0.3.0",
        "lastCheck": "2026-11-23T10:00:00Z",
    });
    fs::write(&state_path, serde_json::to_vec(&state_data).unwrap()).unwrap();

    let last_install_path = updates_dir.join("last-install.json");
    let last_install_data = serde_json::json!({
        "version": "0.3.0",
        "exitCode": 3,
        "utc": "2026-11-23T11:00:00Z"
    });
    fs::write(&last_install_path, serde_json::to_vec(&last_install_data).unwrap()).unwrap();

    let host = make_test_host(&dir);
    let status = host.update_status().unwrap();
    assert_eq!(status.state, "error");
    assert!(
        status
            .error
            .as_deref()
            .unwrap_or("")
            .contains("setup exit code 3"),
        "error was {:?}",
        status.error
    );

    let state_raw = fs::read_to_string(&state_path).expect("read state.json");
    let state_json: serde_json::Value = serde_json::from_str(&state_raw).expect("parse state.json");
    assert_eq!(state_json["failedVersion"], "0.3.0");
    assert_eq!(state_json["failedCount"], 1);
    assert_eq!(state_json["lastInstallHandledUtc"], "2026-11-23T11:00:00Z");

    let _host2 = make_test_host(&dir);
    let state_raw2 = fs::read_to_string(&state_path).expect("read state.json");
    let state_json2: serde_json::Value = serde_json::from_str(&state_raw2).expect("parse state.json");
    assert_eq!(state_json2["failedCount"], 1);
}

#[test]
fn auto_step_skips_during_backoff_and_resumes_after() {
    let _why = br_testwhy::why!("f7db10e: failed updates looped apply retries; auto_step must defer during exponential failure backoff and resume once the backoff window elapses (agents.md 5)");
    let dir = TempDir::new("upd-backoff");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release(
        "0.3.0",
        "BetterRecall-Setup-0.3.0.exe",
        vec![0x42u8; 1024],
        &priv_pem,
    );
    let gh_rel = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![gh_rel]).unwrap());

    let (launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem.clone()),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    host.update_check(&CancelToken::none()).unwrap();
    host.update_download(&mut |_| {}, &CancelToken::none()).unwrap();

    let updates_dir = DataPaths::updates_dir(&dir.path().join("home"));
    let state_path = updates_dir.join("state.json");

    let t0 = Utc.with_ymd_and_hms(2026, 11, 23, 10, 0, 0).unwrap();
    let state_data = serde_json::json!({
        "downloaded": "0.3.0",
        "lastCheck": "2026-11-23T10:00:00Z",
        "latest": {
            "version": "0.3.0",
            "installerBytes": 1024
        },
        "failedVersion": "0.3.0",
        "failedCount": 1,
        "failedAt": "2026-11-23T10:00:00Z"
    });
    fs::write(&state_path, serde_json::to_vec(&state_data).unwrap()).unwrap();

    let host_new = make_test_host(&dir);
    let launches_clone = Arc::clone(&launches);
    host_new.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(Arc::new(move |_p, _a| {
            launches_clone.lock().unwrap().push((_p.to_path_buf(), _a.to_vec()));
            Ok(None)
        })),
        now_override: None,
    }));

    let idle_ms = 15 * 60 * 1000;

    let t_30m = t0 + chrono::Duration::minutes(30);
    let outcome = host_new.updater().auto_step(t_30m, idle_ms, false, true, &CancelToken::none());
    assert_eq!(outcome, AutoStepOutcome::Deferred);

    let t_65m = t0 + chrono::Duration::minutes(65);
    let outcome2 = host_new.updater().auto_step(t_65m, idle_ms, false, true, &CancelToken::none());
    assert_eq!(outcome2, AutoStepOutcome::Applied);
}

#[test]
fn state_json_without_new_c1_fields_loads_successfully() {
    let _why = br_testwhy::why!("f7db10e: legacy updates/state.json files missing the failure-backoff fields must still deserialize cleanly into ready state (agents.md 5)");
    let dir = TempDir::new("upd-compat");
    let updates_dir = DataPaths::updates_dir(&dir.path().join("home"));
    fs::create_dir_all(&updates_dir).unwrap();

    let state_path = updates_dir.join("state.json");
    let legacy_json = r#"{
        "lastCheck": "2026-11-22T10:00:00Z",
        "latest": {
            "version": "9.0.0",
            "installerBytes": 1024
        },
        "downloaded": "9.0.0"
    }"#;
    fs::write(&state_path, legacy_json).unwrap();

    let host = make_test_host(&dir);
    let status = host.update_status().unwrap();
    assert_eq!(status.state, "ready");
    assert_eq!(status.downloaded_version.as_deref(), Some("9.0.0"));
}

#[test]
fn apply_refuses_while_already_applying() {
    let _why = br_testwhy::why!("f7db10e: a second update_apply call while an installer is already applying must be refused with InvalidOperation (agents.md 5)");
    let dir = TempDir::new("upd-applying-refuse");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release(
        "0.3.0",
        "BetterRecall-Setup-0.3.0.exe",
        vec![0x42u8; 1024],
        &priv_pem,
    );
    let gh_rel = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![gh_rel]).unwrap());

    let (_launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    host.update_check(&CancelToken::none()).unwrap();
    host.update_download(&mut |_| {}, &CancelToken::none()).unwrap();

    let st = host.update_apply().expect("first apply ok");
    assert_eq!(st.state, "applying");

    let err = host.update_apply().expect_err("second apply while applying must refuse");
    assert!(matches!(err, AgentError::InvalidOperation(_)), "got {err:?}");
}

#[test]
fn apply_refuses_while_models_downloading() {
    let _why = br_testwhy::why!("f7db10e: update_apply must refuse with ERR_MODELS_RUNNING_FOR_UPDATE while a model download is in progress (agents.md 5)");
    let dir = TempDir::new("upd-c7-apply");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release(
        "0.3.0",
        "BetterRecall-Setup-0.3.0.exe",
        vec![0x42u8; 1024],
        &priv_pem,
    );
    let gh_rel = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![gh_rel]).unwrap());

    let (_launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    host.update_check(&CancelToken::none()).unwrap();
    host.update_download(&mut |_| {}, &CancelToken::none()).unwrap();

    let weights = vec![0xABu8; 8192];
    let manifest = br#"{"id":"silero-vad","version":1}"#.to_vec();
    server.set_file("/silero-vad/silero_vad.onnx", weights.clone());
    server.set_file("/silero-vad/manifest.json", manifest.clone());
    server.set_slow("/silero-vad/silero_vad.onnx", 512, Duration::from_millis(2000));
    let rev = "0123456789abcdef0123456789abcdef01234567";
    let cat = Catalog {
        repo: "test/models".to_string(),
        revision: rev.to_string(),
        base_url: format!("https://huggingface.co/test/models/resolve/{rev}/"),
        components: vec![Component {
            id: "silero-vad".to_string(),
            sets: vec!["full".to_string()],
            bytes: (weights.len() + manifest.len()) as u64,
            files: vec![
                CatalogFile {
                    path: "manifest.json".to_string(),
                    size: manifest.len() as u64,
                    sha256: sha256_hex(&manifest),
                    backend: None,
                },
                CatalogFile {
                    path: "silero_vad.onnx".to_string(),
                    size: weights.len() as u64,
                    sha256: sha256_hex(&weights),
                    backend: None,
                },
            ],
        }],
    };
    cat.validate().unwrap();
    host.set_catalog_for_test(Some(cat.with_base_url_for_test(server.base_url())));

    let cts = CancelSource::new();
    let tok = cts.token();
    let host_bg = host.clone();
    let mdl = thread::spawn(move || {
        host_bg.models_download("silero-vad", &mut |_| {}, &tok)
    });

    assert!(
        until(
            || server
                .request_paths()
                .iter()
                .any(|p| p == "/silero-vad/silero_vad.onnx"),
            Duration::from_secs(5),
        ),
        "model download never reached server"
    );

    let err = host.update_apply().expect_err("update_apply must refuse while models_download runs");
    match err {
        AgentError::InvalidOperation(msg) => {
            assert_eq!(msg, CommandProcessor::ERR_MODELS_RUNNING_FOR_UPDATE);
        }
        other => panic!("expected InvalidOperation ERR_MODELS_RUNNING_FOR_UPDATE, got {other:?}"),
    }

    cts.cancel();
    mdl.join().unwrap().expect("cancelled models returns Ok");
    host.shutdown();
}

#[test]
fn check_cancellation_leaves_state_as_before() {
    let _why = br_testwhy::why!("f7db10e: cancelling update_check must return AgentError::Cancelled without mutating update state or last_check (agents.md 5)");
    let dir = TempDir::new("upd-cancel-check");
    let host = make_test_host(&dir);
    let (_priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());

    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    }));

    let initial_status = host.update_status().unwrap();
    assert_eq!(initial_status.state, "idle");

    let cts = CancelSource::new();
    cts.cancel();
    let res = host.update_check(&cts.token());
    assert!(matches!(res, Err(AgentError::Cancelled)));

    let after_status = host.update_status().unwrap();
    assert_eq!(after_status.state, initial_status.state);
    assert_eq!(after_status.last_check, initial_status.last_check);
}

#[test]
fn c3_watcher_marks_last_install_handled_and_restart_does_not_double_count() {
    let _why = br_testwhy::why!("C3 (c5818f9): a failed install counted once by the live watcher was counted again on restart; watcher must stamp lastInstallHandledUtc so failedCount stays 1 (agents.md 5)");
    use std::os::windows::io::IntoRawHandle;
    use std::sync::atomic::AtomicBool;
    use windows::Win32::Foundation::HANDLE;

    let dir = TempDir::new("upd-c3-dedupe");
    let home = dir.path().join("home");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release(
        "0.3.0",
        "BetterRecall-Setup-0.3.0.exe",
        vec![0x42u8; 1024],
        &priv_pem,
    );
    let gh_rel = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![gh_rel]).unwrap());

    let report_utc = "2026-11-24T15:12:12.148Z";
    let updates_dir = DataPaths::updates_dir(&home);
    let updates_dir_c = updates_dir.clone();
    let hook: br_agent::host::InstallerLauncher = Arc::new(move |_path, _args| {
        let report = serde_json::json!({
            "version": "0.3.0",
            "exitCode": 5,
            "utc": report_utc,
        });
        fs::write(
            updates_dir_c.join("last-install.json"),
            serde_json::to_vec(&report).unwrap(),
        )?;
        let child = std::process::Command::new("cmd")
            .args(["/c", "exit", "5"])
            .spawn()?;
        let raw = child.into_raw_handle();
        Ok(Some(HANDLE(raw as *mut _)))
    });

    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    host.update_check(&CancelToken::none()).expect("check ok");
    host.update_download(&mut |_| {}, &CancelToken::none())
        .expect("download ok");
    host.update_apply().expect("apply ok");

    assert!(
        until(
            || host.update_status().unwrap().state == "error",
            Duration::from_secs(5),
        ),
        "watcher never transitioned state to error"
    );

    let state_path = updates_dir.join("state.json");
    let state_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(state_json["failedVersion"], "0.3.0");
    assert_eq!(state_json["failedCount"], 1);
    assert_eq!(state_json["lastInstallHandledUtc"], report_utc);

    let mgr2 = br_agent::host::UpdateManager::new_with_version(
        home,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
        "0.2.0",
    );
    let st2 = mgr2.status(false);
    assert_eq!(st2.state, "ready");
    assert!(st2.error.is_none());

    let state_json2: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(state_json2["failedCount"], 1);

    host.shutdown();
}

#[test]
fn c3_older_but_different_utc_report_is_handled_once() {
    let _why = br_testwhy::why!("C3 (c5818f9): a last-install.json with an older UTC timestamp (clock rollback) must still be processed once and not double-counted on restart (agents.md 5)");
    use std::sync::atomic::AtomicBool;

    let dir = TempDir::new("upd-c3-clock-back");
    let home = dir.path().join("home");
    let updates_dir = DataPaths::updates_dir(&home);
    fs::create_dir_all(&updates_dir).unwrap();

    let state_path = updates_dir.join("state.json");
    let state_data = serde_json::json!({
        "downloaded": "0.4.0",
        "failedVersion": "0.4.0",
        "failedCount": 1,
        "failedAt": "2026-11-24T15:00:00Z",
        "lastInstallHandledUtc": "2026-11-24T15:00:00Z"
    });
    fs::write(&state_path, serde_json::to_vec(&state_data).unwrap()).unwrap();

    let older_utc = "2026-11-24T14:00:00Z";
    let report = serde_json::json!({
        "version": "0.4.0",
        "exitCode": 6,
        "utc": older_utc
    });
    fs::write(
        updates_dir.join("last-install.json"),
        serde_json::to_vec(&report).unwrap(),
    )
    .unwrap();

    let mgr1 = br_agent::host::UpdateManager::new_with_version(
        home.clone(),
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
        "0.3.0",
    );
    let st1 = mgr1.status(false);
    assert_eq!(st1.state, "error");
    assert!(
        st1.error
            .as_deref()
            .unwrap_or("")
            .contains("setup exit code 6")
    );

    let state_json1: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(state_json1["failedCount"], 2);
    assert_eq!(state_json1["lastInstallHandledUtc"], older_utc);

    let mgr2 = br_agent::host::UpdateManager::new_with_version(
        home,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
        "0.3.0",
    );
    assert_eq!(mgr2.status(false).state, "ready");
    let state_json2: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(state_json2["failedCount"], 2);
}

#[test]
fn c4_post_swap_failure_matching_running_version_is_ignored_and_handled() {
    let _why = br_testwhy::why!("C4 (c5818f9): a post-swap installer exit error for the version already running must be ignored and marked handled instead of putting the updater in error state (agents.md 5)");
    use std::sync::atomic::AtomicBool;

    let dir = TempDir::new("upd-c4-post-swap");
    let home = dir.path().join("home");
    let updates_dir = DataPaths::updates_dir(&home);
    fs::create_dir_all(&updates_dir).unwrap();

    let state_path = updates_dir.join("state.json");
    let state_data = serde_json::json!({
        "downloaded": "0.3.0-dev"
    });
    fs::write(&state_path, serde_json::to_vec(&state_data).unwrap()).unwrap();

    let report_utc = "2026-11-24T15:20:00Z";
    let report = serde_json::json!({
        "version": "0.3.0-dev",
        "exitCode": 1,
        "utc": report_utc
    });
    fs::write(
        updates_dir.join("last-install.json"),
        serde_json::to_vec(&report).unwrap(),
    )
    .unwrap();

    let mgr = br_agent::host::UpdateManager::new_with_version(
        home,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
        "0.3.0-dev",
    );
    let st = mgr.status(false);
    assert_ne!(st.state, "error");
    assert!(st.error.is_none());

    let state_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert!(state_json["failedVersion"].is_null());
    assert_eq!(state_json["failedCount"], 0);
    assert_eq!(state_json["lastInstallHandledUtc"], report_utc);
}

#[test]
fn c4_cleanup_on_start_clears_install_error_when_running_reaches_failed_version() {
    let _why = br_testwhy::why!("C4 (c5818f9): cleanup_on_start must clear persisted install error and failedCount once the running version reaches the previously failed version (agents.md 5)");
    use std::sync::atomic::AtomicBool;

    let dir = TempDir::new("upd-c4-cleanup");
    let home = dir.path().join("home");
    let updates_dir = DataPaths::updates_dir(&home);
    fs::create_dir_all(&updates_dir).unwrap();

    let state_path = updates_dir.join("state.json");
    fs::write(
        &state_path,
        serde_json::to_vec(&serde_json::json!({ "downloaded": "0.3.0" })).unwrap(),
    )
    .unwrap();
    fs::write(
        updates_dir.join("last-install.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": "0.3.0",
            "exitCode": 5,
            "utc": "2026-11-24T15:25:00Z"
        }))
        .unwrap(),
    )
    .unwrap();

    let mgr = br_agent::host::UpdateManager::new_with_version(
        home,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
        "0.2.0",
    );
    assert_eq!(mgr.status(false).state, "error");
    assert!(mgr.status(false).error.is_some());

    mgr.set_test_config(Some(UpdateTestConfig {
        feed_url: "http://127.0.0.1:1/releases".to_string(),
        allowed_prefix: "http://127.0.0.1:1/releases/".to_string(),
        trust_root: None,
        current_version: Some("0.3.0".to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    }));
    mgr.cleanup_on_start();

    let st = mgr.status(false);
    assert_eq!(st.state, "idle");
    assert!(st.error.is_none());

    let state_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert!(state_json["failedVersion"].is_null());
    assert_eq!(state_json["failedCount"], 0);
}

#[test]
fn d3_check_at_keeps_install_error_until_newer_version_appears() {
    let _why = br_testwhy::why!("D3 (c5818f9): periodic update_check wiped install errors for the same version; error must persist across checks until a newer release appears (agents.md 5)");
    let dir = TempDir::new("upd-d3-error");
    let home = dir.path().join("home");
    let updates_dir = DataPaths::updates_dir(&home);
    fs::create_dir_all(&updates_dir).unwrap();

    fs::write(
        updates_dir.join("state.json"),
        serde_json::to_vec(&serde_json::json!({ "downloaded": "0.3.0" })).unwrap(),
    )
    .unwrap();
    fs::write(
        updates_dir.join("last-install.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": "0.3.0",
            "exitCode": 5,
            "utc": "2026-11-24T15:30:00Z"
        }))
        .unwrap(),
    )
    .unwrap();

    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel_030 = make_signed_release(
        "0.3.0",
        "BetterRecall-Setup-0.3.0.exe",
        vec![0x42u8; 1024],
        &priv_pem,
    );
    let entry_030 = populate_release(&server, "v0.3.0", &rel_030, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry_030]).unwrap());

    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    }));

    let before = host.update_status().unwrap();
    assert_eq!(before.state, "error");
    assert!(
        before
            .error
            .as_deref()
            .unwrap_or("")
            .contains("setup exit code 5")
    );

    let after_same = host.update_check(&CancelToken::none()).unwrap();
    assert_eq!(after_same.state, "error");
    assert_eq!(after_same.error, before.error);

    let rel_040 = make_signed_release(
        "0.4.0",
        "BetterRecall-Setup-0.4.0.exe",
        vec![0x43u8; 1024],
        &priv_pem,
    );
    let entry_040 = populate_release(&server, "v0.4.0", &rel_040, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry_040]).unwrap());

    let after_newer = host.update_check(&CancelToken::none()).unwrap();
    assert_eq!(after_newer.state, "idle");
    assert!(after_newer.error.is_none());

    host.shutdown();
}

#[test]
fn d3_check_at_keeps_applying_state() {
    let _why = br_testwhy::why!("D3 (c5818f9): update_check running while an update is applying clobbered state; state must remain applying across checks (agents.md 5)");
    let dir = TempDir::new("upd-d3-applying");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release(
        "0.3.0",
        "BetterRecall-Setup-0.3.0.exe",
        vec![0x42u8; 1024],
        &priv_pem,
    );
    let gh_rel = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![gh_rel]).unwrap());

    let (_launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    host.update_check(&CancelToken::none()).unwrap();
    host.update_download(&mut |_| {}, &CancelToken::none())
        .unwrap();
    let applied = host.update_apply().unwrap();
    assert_eq!(applied.state, "applying");

    let after_check = host.update_check(&CancelToken::none()).unwrap();
    assert_eq!(after_check.state, "applying");
    assert!(after_check.error.is_none());

    host.shutdown();
}

#[test]
fn cc5_download_during_apply_keeps_applying_state() {
    let _why = br_testwhy::why!("CC5 (f88a64a): refusing update_download while applying must preserve the applying state without overwriting it (agents.md 5)");
    let dir = TempDir::new("upd-cc5-applying");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release(
        "0.3.0",
        "BetterRecall-Setup-0.3.0.exe",
        vec![0x42u8; 1024],
        &priv_pem,
    );
    let gh_rel = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![gh_rel]).unwrap());

    let (_launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    host.update_check(&CancelToken::none()).unwrap();
    host.update_download(&mut |_| {}, &CancelToken::none())
        .unwrap();
    assert_eq!(host.update_apply().unwrap().state, "applying");

    assert!(
        host.update_download(&mut |_| {}, &CancelToken::none())
            .is_err()
    );
    let after = host.update_check(&CancelToken::none()).unwrap();
    assert_eq!(after.state, "applying");

    host.shutdown();
}

#[test]
fn d3_concurrent_apply_calls_launch_once() {
    let _why = br_testwhy::why!("D3 (c5818f9): concurrent update_apply calls could launch two installers; locking must let exactly one succeed and refuse the other with InvalidOperation (agents.md 5)");
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = TempDir::new("upd-d3-concurrent");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release(
        "0.3.0",
        "BetterRecall-Setup-0.3.0.exe",
        vec![0x42u8; 1024],
        &priv_pem,
    );
    let gh_rel = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![gh_rel]).unwrap());

    let launch_count = Arc::new(AtomicUsize::new(0));
    let launch_count_c = Arc::clone(&launch_count);
    let hook: br_agent::host::InstallerLauncher = Arc::new(move |_path, _args| {
        launch_count_c.fetch_add(1, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(150));
        Ok(None)
    });

    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));

    host.update_check(&CancelToken::none()).unwrap();
    host.update_download(&mut |_| {}, &CancelToken::none())
        .unwrap();

    let barrier = Arc::new(Barrier::new(2));
    let (r1, r2) = thread::scope(|s| {
        let b1 = Arc::clone(&barrier);
        let h1 = host.clone();
        let t1 = s.spawn(move || {
            b1.wait();
            h1.update_apply()
        });
        let b2 = Arc::clone(&barrier);
        let h2 = host.clone();
        let t2 = s.spawn(move || {
            b2.wait();
            h2.update_apply()
        });
        (t1.join().unwrap(), t2.join().unwrap())
    });

    let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
    let err_count = usize::from(matches!(r1, Err(AgentError::InvalidOperation(_))))
        + usize::from(matches!(r2, Err(AgentError::InvalidOperation(_))));
    assert_eq!(ok_count, 1, "expected exactly one Ok, got r1={r1:?} r2={r2:?}");
    assert_eq!(
        err_count, 1,
        "expected exactly one InvalidOperation, got r1={r1:?} r2={r2:?}"
    );
    assert_eq!(launch_count.load(Ordering::SeqCst), 1);

    host.shutdown();
}

fn k3_config(
    server: &LocalHttpServer,
    root: &TrustRoot,
    current: &str,
    now: Option<chrono::DateTime<Utc>>,
) -> UpdateTestConfig {
    UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(root.clone()),
        current_version: Some(current.to_string()),
        fast_retries: true,
        launcher: None,
        now_override: now,
    }
}

fn serve_trust(server: &LocalHttpServer, chain: &TestChain, from: u64, to: u64) {
    for v in from..=to {
        let (t, s) = chain.files(v);
        server.set_file(&format!("/releases/download/trust/trust-{v}.json"), t.to_vec());
        server.set_file(&format!("/releases/download/trust/trust-{v}.sig.json"), s.to_vec());
    }
}

fn serve_release(server: &LocalHttpServer, ver: &str, key: &KeyPair, prerelease: bool) {
    let rel = make_signed_release(ver, "Setup.exe", b"k3-installer".to_vec(), &key.priv_pem);
    let entry = populate_release(
        server,
        &format!("v{ver}"),
        &rel,
        ReleaseOpts {
            prerelease,
            ..ReleaseOpts::signed()
        },
    );
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
}

fn trust_dir(dir: &TempDir) -> PathBuf {
    DataPaths::trust_dir(&dir.path().join("home"))
}

#[test]
fn k3_rotation_picked_up_then_next_update_accepted() {
    let _why = br_testwhy::why!("documented: K3 (2ab5289) update_check fetches trust-N.json before the release feed, verifies and saves a key rotation, and accepts releases signed by the new key (agents.md 3.2)");
    let dir = TempDir::new("k3-rotate");
    let host = make_test_host(&dir);
    let a = KeyPair::generate();
    let b = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let root = root_of(&chain);
    chain.next(FAR, |tf| {
        set_status(tf, &a.id, KeyStatus::Retired);
        tf.keys.insert(b.id.clone(), b.release_entry("Bob (@bob)", 2, None));
    });
    let server = LocalHttpServer::start(HashMap::new());
    serve_release(&server, "0.3.0", &b, false);
    host.set_update_test_config(Some(k3_config(&server, &root, "0.2.0", None)));

    let st = host.update_status().unwrap();
    assert!(server.requests().is_empty(), "status must not touch the network");
    assert_eq!(st.trust_version, Some(1));

    let st = host.update_check(&CancelToken::none()).unwrap();
    assert!(!st.available, "B is unknown under v1");
    let paths = server.request_paths();
    let trust_at = paths
        .iter()
        .position(|p| p.ends_with("/trust/trust-2.json"))
        .expect("trust asked");
    let feed_at = paths.iter().position(|p| p == "/releases").expect("feed asked");
    assert!(trust_at < feed_at, "trust chain is fetched before the feed: {paths:?}");

    serve_trust(&server, &chain, 2, 2);
    let st = host.update_check(&CancelToken::none()).unwrap();
    assert!(st.available, "v2 lists B: {st:?}");
    assert_eq!(st.trust_version, Some(2));
    assert_eq!(st.trust_expires.as_deref(), Some(FAR));
    assert!(!st.trust_expiring_soon);
    assert_eq!(st.latest_signed_by.as_deref(), Some("Bob (@bob)"));
    assert!(trust_dir(&dir).join("trust-2.json").is_file());
    assert!(trust_dir(&dir).join("trust-2.sig.json").is_file());
    host.shutdown();
}

#[test]
fn k3_revocation_picked_up_then_revoked_signer_refused() {
    let _why = br_testwhy::why!("documented: K3 (2ab5289) a signed trust update revoking a release signer immediately rejects updates signed by that revoked key (agents.md 3.2)");
    let dir = TempDir::new("k3-revoke");
    let host = make_test_host(&dir);
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let root = root_of(&chain);
    let server = LocalHttpServer::start(HashMap::new());
    serve_release(&server, "0.3.0", &a, false);
    host.set_update_test_config(Some(k3_config(&server, &root, "0.2.0", None)));
    assert!(host.update_check(&CancelToken::none()).unwrap().available);

    chain.next(FAR, |tf| set_status(tf, &a.id, KeyStatus::Revoked));
    serve_trust(&server, &chain, 2, 2);
    let st = host.update_check(&CancelToken::none()).unwrap();
    assert_eq!(st.state, "error");
    assert!(st.error.as_deref().unwrap_or("").contains("revoked"), "{st:?}");
    assert_eq!(st.trust_version, Some(2));
    let mut events: Vec<UpdateProgress> = Vec::new();
    let _ = host.update_download(&mut |p| events.push(p), &CancelToken::none());
    assert_eq!(events.last().map(|e| e.phase.as_str()), Some("failed"));
    host.shutdown();
}

#[test]
fn k3_rollback_trust_refused() {
    let _why = br_testwhy::why!("documented: K3 (2ab5289) serving an older v1 trust file at trust-3.json must be refused as a trust rollback so revoked signers stay rejected (agents.md 3.2)");
    let dir = TempDir::new("k3-rollback");
    let host = make_test_host(&dir);
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let root = root_of(&chain);
    chain.next(FAR, |tf| set_status(tf, &a.id, KeyStatus::Revoked));
    chain.write(&trust_dir(&dir), 2, 2);
    let server = LocalHttpServer::start(HashMap::new());
    let (t1, s1) = chain.files(1);
    server.set_file("/releases/download/trust/trust-3.json", t1.to_vec());
    server.set_file("/releases/download/trust/trust-3.sig.json", s1.to_vec());
    serve_release(&server, "0.3.0", &a, false);
    host.set_update_test_config(Some(k3_config(&server, &root, "0.2.0", None)));
    let st = host.update_check(&CancelToken::none()).unwrap();
    assert!(!st.available);
    assert_eq!(st.trust_version, Some(2));
    assert!(!trust_dir(&dir).join("trust-3.json").exists());
    host.shutdown();
}

#[test]
fn k3_expired_trust_refuses_updates() {
    let _why = br_testwhy::why!("documented: K3 (2ab5289) expiring trust sets trust_expiring_soon and expired trust refuses update checks and apply (agents.md 3.2)");
    let dir = TempDir::new("k3-expired");
    let host = make_test_host(&dir);
    let a = KeyPair::generate();
    let chain = TestChain::new(&[(&a, "Alice (@alice)")], "2027-01-01T00:00:00Z");
    let root = root_of(&chain);
    let server = LocalHttpServer::start(HashMap::new());
    serve_release(&server, "0.3.0", &a, false);

    let soon = Utc.with_ymd_and_hms(2026, 12, 15, 0, 0, 0).unwrap();
    host.set_update_test_config(Some(k3_config(&server, &root, "0.2.0", Some(soon))));
    let st = host.update_check(&CancelToken::none()).unwrap();
    assert!(st.available);
    assert!(st.trust_expiring_soon);

    let late = Utc.with_ymd_and_hms(2027, 2, 1, 0, 0, 0).unwrap();
    host.set_update_test_config(Some(k3_config(&server, &root, "0.2.0", Some(late))));
    let st = host.update_check(&CancelToken::none()).unwrap();
    assert_eq!(st.state, "error", "expired trust must refuse updates");
    assert!(st.error.as_deref().unwrap_or("").contains("expired"), "{st:?}");
    assert!(host.update_apply().is_err());
    host.shutdown();
}

#[test]
fn k3_dev_only_key_refused_for_stable() {
    let _why = br_testwhy::why!("documented: K3 (2ab5289) a release key restricted to the dev channel must be refused for stable releases while still accepted for prereleases (agents.md 3.2)");
    let dir = TempDir::new("k3-channel");
    let host = make_test_host(&dir);
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let root = root_of(&chain);
    chain.next(FAR, |tf| {
        tf.keys.get_mut(&a.id).unwrap().channels = Some(vec!["dev".to_string()]);
    });
    chain.write(&trust_dir(&dir), 2, 2);
    let server = LocalHttpServer::start(HashMap::new());

    serve_release(&server, "0.3.0", &a, false);
    host.set_update_test_config(Some(k3_config(&server, &root, "0.3.0-dev", None)));
    assert!(!host.update_check(&CancelToken::none()).unwrap().available);

    serve_release(&server, "0.4.0-rc.1", &a, true);
    assert!(host.update_check(&CancelToken::none()).unwrap().available);
    host.shutdown();
}

#[test]
fn k3_expired_next_trust_is_not_adopted() {
    let _why = br_testwhy::why!("283a808: an already-expired trust-2.json offered by the server must not replace a valid v1 trust chain on disk (agents.md 5)");
    let dir = TempDir::new("k3-expired-next");
    let host = make_test_host(&dir);
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let root = root_of(&chain);
    chain.next("2026-01-01T00:00:00Z", |_| {});
    let server = LocalHttpServer::start(HashMap::new());
    serve_trust(&server, &chain, 2, 2);
    serve_release(&server, "0.3.0", &a, false);
    let now = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();
    host.set_update_test_config(Some(k3_config(&server, &root, "0.2.0", Some(now))));
    let st = host.update_check(&CancelToken::none()).unwrap();
    assert!(
        server.request_paths().iter().any(|p| p.ends_with("/trust/trust-2.json")),
        "trust v2 was offered"
    );
    assert_eq!(st.trust_version, Some(1), "{st:?}");
    assert!(st.available, "updates still accepted under v1: {st:?}");
    assert!(!trust_dir(&dir).join("trust-2.json").exists());
    host.shutdown();
}

mod resume {
    use super::*;
    use std::time::Instant;

    use br_agent::host::AgentHost;

    const EXE: &str = "/releases/download/v0.3.0/Setup.exe";

    struct Fixture {
        dir: TempDir,
        host: Arc<AgentHost>,
        server: LocalHttpServer,
        payload: Vec<u8>,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let dir = TempDir::new(label);
            let host = make_test_host(&dir);
            let (priv_pem, pub_pem) = gen_keypair();
            let server = LocalHttpServer::start(HashMap::new());
            let payload: Vec<u8> = (0..262_144u32).map(|i| (i % 253) as u8).collect();
            let rel = make_signed_release("0.3.0", "Setup.exe", payload.clone(), &priv_pem);
            let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
            server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
            host.set_update_test_config(Some(UpdateTestConfig {
                feed_url: server.feed_url(),
                allowed_prefix: server.release_prefix(),
                trust_root: Some(pub_pem),
                current_version: Some("0.3.0-dev".to_string()),
                fast_retries: true,
                launcher: None,
                now_override: None,
            }));
            Self {
                dir,
                host,
                server,
                payload,
            }
        }

        fn ver_dir(&self) -> PathBuf {
            DataPaths::updates_dir(&self.dir.path().join("home")).join("0.3.0")
        }

        fn part(&self) -> PathBuf {
            self.ver_dir().join("Setup.exe.part")
        }

        fn meta(&self) -> PathBuf {
            self.ver_dir().join("Setup.exe.part.json")
        }

        fn installer(&self) -> PathBuf {
            self.ver_dir().join("Setup.exe")
        }

        fn exe_requests(&self) -> Vec<common::RecordedReq> {
            self.server
                .requests()
                .into_iter()
                .filter(|r| r.path == EXE)
                .collect()
        }

        fn leave_partial(&self, first: usize) -> u64 {
            self.server.stall_once(EXE, first, Duration::from_secs(8));
            let cts = CancelSource::new();
            let token = cts.token();
            let part = self.part();
            let mut events = Vec::new();
            thread::scope(|s| {
                s.spawn(|| {
                    assert!(
                        until(
                            || fs::metadata(&part).is_ok_and(|m| m.len() >= first as u64),
                            Duration::from_secs(5),
                        ),
                        "partial installer never reached {first} bytes"
                    );
                    cts.cancel();
                });
                self.host
                    .update_download(&mut |p| events.push(p), &token)
                    .unwrap();
            });
            assert_eq!(events.last().map(|e| e.phase.as_str()), Some("cancelled"));
            assert!(self.meta().is_file(), "resume info must stay with the partial");
            fs::metadata(&part).unwrap().len()
        }

        fn download(&self) -> Vec<UpdateProgress> {
            let mut events = Vec::new();
            self.host
                .update_download(&mut |p| events.push(p), &CancelToken::none())
                .unwrap();
            events
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.host.shutdown();
        }
    }

    fn assert_monotonic(events: &[UpdateProgress]) {
        let mut last = 0u64;
        for e in events
            .iter()
            .filter(|e| matches!(e.phase.as_str(), "downloading" | "verifying" | "done"))
        {
            assert!(
                e.done_bytes >= last,
                "done_bytes went back from {last} to {} ({events:?})",
                e.done_bytes
            );
            last = e.done_bytes;
        }
    }

    #[test]
    fn kept_partial_resumes_with_range_and_206() {
        let _why = br_testwhy::why!("aebd9e8: kept .part + .part.json must resume from exact byte offset with HTTP 206, monotonic progress, and delete partial metadata on success (agents.md 5)");
        let fx = Fixture::new("upd-resume206");
        let have = fx.leave_partial(65_536);
        assert!(have >= 65_536);

        let events = fx.download();
        assert_eq!(events.last().map(|e| e.phase.as_str()), Some("done"), "{events:?}");
        assert_eq!(fs::read(fx.installer()).unwrap(), fx.payload);
        assert!(!fx.part().exists());
        assert!(!fx.meta().exists(), "resume info is removed after success");

        let reqs = fx.exe_requests();
        let last = reqs.last().unwrap();
        assert_eq!(last.range.as_deref(), Some(format!("bytes={have}-").as_str()));
        assert_eq!(last.status, 206);
        let first_dl = events.iter().find(|e| e.phase == "downloading").unwrap();
        assert_eq!(first_dl.done_bytes, have, "progress starts from the kept bytes");
        assert_monotonic(&events);
    }

    #[test]
    fn stalled_connection_reconnects_with_range_and_completes() {
        let _why = br_testwhy::why!("aebd9e8: stalled update downloads hung forever; updater must detect stalls early and reconnect with HTTP Range to finish (agents.md 5)");
        let fx = Fixture::new("upd-stall");
        fx.server.stall_once(EXE, 32_768, Duration::from_secs(20));

        let started = Instant::now();
        let events = fx.download();
        let took = started.elapsed();
        assert_eq!(events.last().map(|e| e.phase.as_str()), Some("done"), "{events:?}");
        assert_eq!(fs::read(fx.installer()).unwrap(), fx.payload);
        assert!(took < Duration::from_secs(15), "stall was not detected early: {took:?}");

        let reqs = fx.exe_requests();
        assert_eq!(reqs.len(), 2, "{reqs:?}");
        assert!(reqs[0].range.is_none());
        assert_eq!(reqs[1].range.as_deref(), Some("bytes=32768-"));
        assert_eq!(reqs[1].status, 206);
        assert_monotonic(&events);
    }

    #[test]
    fn server_ignoring_range_falls_back_to_fresh_download() {
        let _why = br_testwhy::why!("aebd9e8: when the server ignores HTTP Range and returns 200, downloader must fall back to a fresh download with monotonic progress (agents.md 5)");
        let fx = Fixture::new("upd-norange");
        let have = fx.leave_partial(65_536);
        fx.server.ignore_range(EXE);

        let events = fx.download();
        assert_eq!(events.last().map(|e| e.phase.as_str()), Some("done"), "{events:?}");
        assert_eq!(fs::read(fx.installer()).unwrap(), fx.payload);
        let last = fx.exe_requests().pop().unwrap();
        assert_eq!(last.range.as_deref(), Some(format!("bytes={have}-").as_str()));
        assert_eq!(last.status, 200);
        assert_monotonic(&events);
    }

    #[test]
    fn mismatched_content_range_restarts_from_zero() {
        let _why = br_testwhy::why!("aebd9e8: a 206 reply with a mismatched Content-Range must restart cleanly from byte 0 instead of corrupting the installer (agents.md 5)");
        let fx = Fixture::new("upd-badrange");
        fx.leave_partial(65_536);
        fx.server.bad_content_range(EXE);

        let events = fx.download();
        assert_eq!(events.last().map(|e| e.phase.as_str()), Some("done"), "{events:?}");
        assert_eq!(fs::read(fx.installer()).unwrap(), fx.payload);
        let reqs = fx.exe_requests();
        let n = reqs.len();
        assert!(reqs[n - 2].range.is_some() && reqs[n - 2].status == 206, "{reqs:?}");
        assert!(reqs[n - 1].range.is_none() && reqs[n - 1].status == 200, "{reqs:?}");
        assert_monotonic(&events);
    }

    #[test]
    fn sha_mismatch_after_resume_is_rejected_and_partial_deleted() {
        let _why = br_testwhy::why!("aebd9e8: a tampered or corrupted .part file that fails SHA-256 after resume must be rejected and both .part and .part.json deleted (agents.md 5)");
        let fx = Fixture::new("upd-badsha");
        let have = fx.leave_partial(65_536) as usize;
        fs::write(fx.part(), vec![0xEEu8; have]).unwrap();

        let events = fx.download();
        let last = events.last().unwrap();
        assert_eq!(last.phase, "failed", "{events:?}");
        assert!(!fx.part().exists(), "bad partial must be deleted");
        assert!(!fx.meta().exists(), "resume info must be deleted with it");
        assert!(!fx.installer().exists());
        assert!(fx.exe_requests().last().unwrap().range.is_some());
        let st = fx.host.update_status().unwrap();
        assert_ne!(st.state, "ready", "{st:?}");
    }

    #[test]
    fn partial_for_other_installer_is_discarded() {
        let _why = br_testwhy::why!("aebd9e8: a .part whose .part.json SHA-256 differs from the signed manifest must be discarded and downloaded fresh without Range (agents.md 5)");
        let fx = Fixture::new("upd-othermeta");
        fx.leave_partial(65_536);
        let raw = fs::read_to_string(fx.meta()).unwrap();
        let mut meta: serde_json::Value = serde_json::from_str(&raw).unwrap();
        meta["sha256"] = serde_json::Value::String("00".repeat(32));
        fs::write(fx.meta(), serde_json::to_vec(&meta).unwrap()).unwrap();

        let events = fx.download();
        assert_eq!(events.last().map(|e| e.phase.as_str()), Some("done"), "{events:?}");
        assert_eq!(fs::read(fx.installer()).unwrap(), fx.payload);
        let last = fx.exe_requests().pop().unwrap();
        assert!(last.range.is_none(), "{last:?}");
    }

    #[test]
    fn cancel_during_stall_returns_promptly() {
        let _why = br_testwhy::why!("aebd9e8: cancelling a stalled update download must abort promptly (< 2 s) without reconnecting while keeping .part and .part.json (agents.md 5)");
        let fx = Fixture::new("upd-cancelstall");
        fx.server.stall_once(EXE, 16_384, Duration::from_secs(20));
        let cts = CancelSource::new();
        let token = cts.token();
        let part = fx.part();
        let mut events = Vec::new();
        let mut lag = None;
        thread::scope(|s| {
            let h = s.spawn(|| {
                assert!(until(
                    || fs::metadata(&part).is_ok_and(|m| m.len() >= 16_384),
                    Duration::from_secs(5),
                ));
                thread::sleep(Duration::from_millis(500));
                let at = Instant::now();
                cts.cancel();
                at
            });
            fx.host
                .update_download(&mut |p| events.push(p), &token)
                .unwrap();
            let returned = Instant::now();
            lag = Some(returned - h.join().unwrap());
        });
        let lag = lag.unwrap();
        assert!(lag < Duration::from_secs(2), "cancel took {lag:?}");
        assert_eq!(events.last().map(|e| e.phase.as_str()), Some("cancelled"));
        assert_eq!(fs::metadata(fx.part()).unwrap().len(), 16_384);
        assert!(fx.meta().is_file());
        assert_eq!(fx.exe_requests().len(), 1, "no reconnect before cancel");
    }
}

#[test]
fn installed_report_for_a_version_that_did_not_arrive_records_a_failure() {
    let _why = br_testwhy::why!("M19 (5a91b12): when last-install.json reports exit code 0 for a version that did not replace the running binary, updater must record a failure and back off (agents.md 5)");
    let dir = TempDir::new("upd-same-version");
    let updates_dir = DataPaths::updates_dir(&dir.path().join("home"));
    fs::create_dir_all(&updates_dir).unwrap();
    let state_path = updates_dir.join("state.json");
    fs::write(
        &state_path,
        serde_json::to_vec(&serde_json::json!({ "downloaded": "99.0.0" })).unwrap(),
    )
    .unwrap();
    fs::write(
        updates_dir.join("last-install.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": "99.0.0",
            "exitCode": 0,
            "utc": "2026-12-01T01:00:00Z"
        }))
        .unwrap(),
    )
    .unwrap();
    let host = make_test_host(&dir);
    let status = host.update_status().unwrap();
    assert_eq!(status.state, "error");
    assert!(status.error.as_deref().unwrap_or("").contains("did not change"), "{:?}", status.error);
    let st: serde_json::Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(st["failedVersion"], "99.0.0");
    assert_eq!(st["failedCount"], 1);
}

#[test]
fn pq_root_uses_pq_chain_and_pq_update_signature() {
    let _why = br_testwhy::why!("documented: d0ff35b hybrid ECDSA P-256 + ML-DSA-65 trust root fetches trust-pq-N.json into trust-pq, rejects classical-only signatures, and accepts hybrid signatures (agents.md 3.2)");
    let dir = TempDir::new("pq-upd");
    let host = make_test_host(&dir);
    let a = KeyPair::generate();
    let mut chain = TestChain::new_pq(&[(&a, "Alice (@alice)")], FAR);
    let root = root_of(&chain);
    assert!(root.is_pq());
    chain.next(FAR, |_| {});
    let server = LocalHttpServer::start(HashMap::new());
    for v in 2..=2u64 {
        let (t, s) = chain.files(v);
        server.set_file(&format!("/releases/download/trust/trust-pq-{v}.json"), t.to_vec());
        server.set_file(&format!("/releases/download/trust/trust-pq-{v}.sig.json"), s.to_vec());
    }
    serve_release(&server, "0.3.0", &a, false);
    host.set_update_test_config(Some(k3_config(&server, &root, "0.2.0", None)));
    let st = host.update_check(&CancelToken::none()).unwrap();
    assert!(!st.available, "classical signature alone: {st:?}");
    assert_eq!(st.trust_version, Some(2));
    let paths = server.request_paths();
    assert!(paths.iter().any(|p| p.ends_with("/trust/trust-pq-2.json")), "{paths:?}");
    assert!(!paths.iter().any(|p| p.ends_with("/trust/trust-2.json")), "{paths:?}");
    let home = dir.path().join("home");
    assert!(DataPaths::trust_pq_dir(&home).join("trust-2.json").is_file());
    assert!(!DataPaths::trust_dir(&home).join("trust-2.json").exists());

    let payload = b"pq-installer".to_vec();
    let manifest = UpdateManifest {
        format: br_integrity::MANIFEST_FORMAT,
        version: "0.3.0".to_string(),
        installer: "Setup.exe".to_string(),
        size: payload.len() as u64,
        sha256: sha256_hex(&payload),
    };
    let manifest_bytes = manifest.to_bytes().unwrap();
    let classic = a.sign_json(&manifest_bytes);
    let hybrid = a.sign_json_pq(&manifest_bytes);
    let base = "/releases/download/v0.3.0";
    server.set_file(&format!("{base}/{UPDATE_JSON}"), manifest_bytes.clone());
    server.set_file(&format!("{base}/{UPDATE_SIG_JSON}"), classic.clone());
    server.set_file(&format!("{base}/{}", br_integrity::UPDATE_PQ_SIG_JSON), hybrid.clone());
    server.set_file(&format!("{base}/Setup.exe"), payload.clone());
    let asset = |name: &str, len: usize| {
        serde_json::json!({"name": name, "size": len,
            "browser_download_url": server.asset_url(&format!("{base}/{name}"))})
    };
    let entry = serde_json::json!({
        "tag_name": "v0.3.0", "draft": false, "prerelease": false,
        "html_url": format!("{}tag/v0.3.0", server.release_prefix()),
        "published_at": "2026-11-22T10:00:00Z",
        "assets": [asset(UPDATE_JSON, manifest_bytes.len()), asset(UPDATE_SIG_JSON, classic.len()),
                   asset(br_integrity::UPDATE_PQ_SIG_JSON, hybrid.len()), asset("Setup.exe", payload.len())],
    });
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    let st = host.update_check(&CancelToken::none()).unwrap();
    assert!(st.available, "hybrid signature: {st:?}");
    assert_eq!(st.latest_signed_by.as_deref(), Some("Alice (@alice)"));
    host.update_download(&mut |_| {}, &CancelToken::none()).expect("download ok");

    host.shutdown();
}

const IDLE: i64 = br_agent::host::update::AUTO_IDLE_THRESHOLD_MS;

#[test]
fn a_lost_or_damaged_download_is_reported_and_fetched_again() {
    let _why = br_testwhy::why!("S21-B1: a downloaded installer that antivirus removed or that changed on disk blocked updates for that version for good, auto-update and the Update button alike, with state 'ready' and no error; apply forgets the broken download, shows the error and the next try after the backoff downloads again");
    for damage in ["gone", "changed", "folder"] {
        let dir = TempDir::new("upd-lost");
        let host = make_test_host(&dir);
        let (priv_pem, pub_pem) = gen_keypair();
        let server = LocalHttpServer::start(HashMap::new());
        let good = b"good-installer".to_vec();
        let rel = make_signed_release("0.3.0", "Setup.exe", good.clone(), &priv_pem);
        let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
        server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
        let (launches, hook) = make_launcher();
        host.set_update_test_config(Some(UpdateTestConfig {
            feed_url: server.feed_url(),
            allowed_prefix: server.release_prefix(),
            trust_root: Some(pub_pem),
            current_version: Some("0.2.0".to_string()),
            fast_retries: true,
            launcher: Some(hook),
            now_override: None,
        }));
        let t0 = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();
        let step = |minutes: i64, idle: i64| {
            host.updater().auto_step(
                t0 + chrono::Duration::minutes(minutes),
                idle,
                false,
                true,
                &CancelToken::none(),
            )
        };
        assert_eq!(step(0, 0), AutoStepOutcome::Downloaded, "{damage}");

        let updates = DataPaths::updates_dir(&dir.path().join("home"));
        let exe = updates.join("0.3.0").join("Setup.exe");
        match damage {
            "gone" => fs::remove_file(&exe).unwrap(),
            "changed" => fs::write(&exe, vec![b'x'; good.len()]).unwrap(),
            _ => fs::remove_dir_all(updates.join("0.3.0")).unwrap(),
        }

        assert_eq!(step(15, IDLE), AutoStepOutcome::Failed, "{damage}");
        let st = host.update_status().unwrap();
        assert_eq!(st.downloaded_version, None, "{damage}: the UI skips the download while this names the version");
        assert_eq!(st.state, "error", "{damage}");
        assert!(st.error.is_some(), "{damage}");
        assert!(st.available, "{damage}");
        assert_eq!(step(30, IDLE), AutoStepOutcome::Deferred, "{damage}: backoff");
        assert!(launches.lock().unwrap().is_empty(), "{damage}");

        assert_eq!(step(80, IDLE), AutoStepOutcome::Applied, "{damage}");
        assert_eq!(launches.lock().unwrap().len(), 1, "{damage}");
        assert_eq!(fs::read(&exe).unwrap(), good, "{damage}");
        host.shutdown();
    }
}

#[test]
fn an_installer_that_is_only_in_use_stays_downloaded() {
    let _why = br_testwhy::why!("S21-B1: only files that are gone or damaged are downloaded again; an installer another program holds open for a moment (antivirus scan) keeps its download and installs at the next try");
    use std::os::windows::fs::OpenOptionsExt;
    let dir = TempDir::new("upd-in-use");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release("0.3.0", "Setup.exe", b"in-use".to_vec(), &priv_pem);
    let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    let (launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));
    host.update_check(&CancelToken::none()).unwrap();
    host.update_download(&mut |_| {}, &CancelToken::none()).unwrap();
    let exe = DataPaths::updates_dir(&dir.path().join("home")).join("0.3.0").join("Setup.exe");
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(&exe).unwrap();
    host.update_apply().unwrap_err();
    drop(held);
    let st = host.update_status().unwrap();
    assert_eq!(st.state, "ready");
    assert_eq!(st.downloaded_version.as_deref(), Some("0.3.0"));
    host.update_apply().unwrap();
    assert_eq!(launches.lock().unwrap().len(), 1);
    host.shutdown();
}

#[test]
fn a_pause_during_the_download_stops_the_silent_install() {
    let _why = br_testwhy::why!("S21-B2: idle time, busy and the user's pause or lock were read once before a download of minutes, so Setup restarted BetterRecall although the user came back and paused meanwhile; auto_step asks again right before the install");
    let dir = TempDir::new("upd-pause-late");
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    let rel = make_signed_release("0.3.0", "Setup.exe", b"late-pause".to_vec(), &priv_pem);
    let entry = populate_release(&server, "v0.3.0", &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    let (launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));
    let exe = DataPaths::updates_dir(&dir.path().join("home")).join("0.3.0").join("Setup.exe");
    let measure = || {
        if exe.exists() {
            host.pause(None, "user");
        }
        host.idle_and_busy_for_auto_update(IDLE)
    };
    assert_eq!(measure(), (IDLE, false));
    let t0 = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();
    let out = host.updater().auto_step_with(t0, &measure, true, &|_, _| {}, &CancelToken::none());
    assert_eq!(out, AutoStepOutcome::Downloaded);
    assert!(launches.lock().unwrap().is_empty(), "no install while paused");

    host.resume("user");
    let resumed = || host.idle_and_busy_for_auto_update(IDLE);
    let later = t0 + chrono::Duration::minutes(15);
    let out = host.updater().auto_step_with(later, &resumed, true, &|_, _| {}, &CancelToken::none());
    assert_eq!(out, AutoStepOutcome::Applied);
    assert_eq!(launches.lock().unwrap().len(), 1);
    host.shutdown();
}

fn ready_updater(name: &str, bytes: &[u8]) -> (TempDir, Arc<br_agent::host::AgentHost>, LocalHttpServer, String, LaunchLog) {
    let dir = TempDir::new(name);
    let host = make_test_host(&dir);
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    serve_version(&server, "0.3.0", bytes, &priv_pem);
    let (launches, hook) = make_launcher();
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(hook),
        now_override: None,
    }));
    (dir, host, server, priv_pem, launches)
}

fn serve_version(server: &LocalHttpServer, version: &str, bytes: &[u8], priv_pem: &str) {
    let rel = make_signed_release(version, "Setup.exe", bytes.to_vec(), priv_pem);
    let entry = populate_release(server, &format!("v{version}"), &rel, ReleaseOpts::signed());
    server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
}

#[test]
fn a_download_that_fails_its_check_waits_before_the_next_try() {
    let _why = br_testwhy::why!("S21-B3: an installer that did not match its hash (proxy, damaged file on the server) was downloaded in full again every 15 minutes; a failed check now counts as a failure of that version, 1 h doubling to 24 h");
    let (_dir, host, server, _key, launches) = ready_updater("upd-hash-backoff", b"right-bytes");
    let exe = "/releases/download/v0.3.0/Setup.exe";
    server.set_file(exe, b"wrong-bytes".to_vec());
    let fetched = || server.requests().iter().filter(|r| r.path == exe).count();
    let t0 = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();
    let step = |minutes: i64| {
        let now = t0 + chrono::Duration::minutes(minutes);
        host.updater().auto_step(now, IDLE, false, true, &CancelToken::none())
    };
    assert_eq!(step(0), AutoStepOutcome::Failed);
    assert_eq!(fetched(), 1);
    assert_eq!(step(15), AutoStepOutcome::Deferred);
    assert_eq!(step(45), AutoStepOutcome::Deferred);
    assert_eq!(fetched(), 1);
    server.set_file(exe, b"right-bytes".to_vec());
    assert_eq!(step(61), AutoStepOutcome::Applied);
    assert_eq!(launches.lock().unwrap().len(), 1);
    host.shutdown();
}

#[test]
fn a_check_during_a_download_keeps_the_downloading_state() {
    let _why = br_testwhy::why!("S21-B5: Check for updates while an automatic download ran set the state to idle, so the page offered Download and that click failed with 'already running'");
    let (_dir, host, _server, _key, _launches) = ready_updater("upd-check-during", b"check-during");
    let mut seen = None;
    host.update_download(
        &mut |p| {
            if p.phase == "downloading" && seen.is_none() {
                seen = Some(host.update_check(&CancelToken::none()).unwrap().state);
            }
        },
        &CancelToken::none(),
    )
    .unwrap();
    assert_eq!(seen.as_deref(), Some("downloading"));
    assert_eq!(host.update_status().unwrap().state, "ready");
    host.shutdown();
}

#[test]
fn a_newer_download_forgets_the_older_one_it_deletes() {
    let _why = br_testwhy::why!("S21-B6: starting the download of a newer version deletes the folder of the older ready one, but the state still named it after a cancel, so the install failed with a missing manifest");
    let (dir, host, server, key, _launches) = ready_updater("upd-newer-cancel", b"older");
    host.update_download(&mut |_| {}, &CancelToken::none()).unwrap();
    assert_eq!(host.update_status().unwrap().downloaded_version.as_deref(), Some("0.3.0"));

    serve_version(&server, "0.3.1", b"newer", &key);
    let cancel = CancelSource::new();
    host.update_download(
        &mut |p| {
            if p.phase == "downloading" {
                cancel.cancel();
            }
        },
        &cancel.token(),
    )
    .unwrap();
    assert!(!DataPaths::updates_dir(&dir.path().join("home")).join("0.3.0").exists());
    assert_eq!(host.update_status().unwrap().downloaded_version, None);
    host.shutdown();
}

#[test]
fn a_clock_that_was_ahead_does_not_stop_updates() {
    let _why = br_testwhy::why!("S21-B7: a check or failure stored while the clock was a year ahead stopped automatic checks, and with them key revocations, until that date; a stored time in the future counts as due");
    let (dir, host, server, _key, launches) = ready_updater("upd-clock", b"clock");
    let now = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();
    let ahead = now + chrono::Duration::days(365);
    let step = |at, idle| host.updater().auto_step(at, idle, false, true, &CancelToken::none());
    assert_eq!(step(ahead, 0), AutoStepOutcome::Downloaded);
    let checks = || server.requests().iter().filter(|r| r.path.starts_with("/releases") && !r.path.contains("download")).count();
    let before = checks();
    assert_eq!(step(now, 0), AutoStepOutcome::Deferred);
    assert_eq!(checks(), before + 1);
    assert_eq!(step(now + chrono::Duration::minutes(15), 0), AutoStepOutcome::Deferred);
    assert_eq!(checks(), before + 1, "checked once, then every 12 h again");

    let exe = DataPaths::updates_dir(&dir.path().join("home")).join("0.3.0").join("Setup.exe");
    fs::remove_file(exe).unwrap();
    assert_eq!(step(ahead, IDLE), AutoStepOutcome::Failed);
    assert_eq!(step(now, IDLE), AutoStepOutcome::Applied, "a failure in the future is no backoff");
    assert_eq!(launches.lock().unwrap().len(), 1);
    host.shutdown();
}

#[test]
fn start_removes_the_folders_of_versions_that_are_not_newer() {
    let _why = br_testwhy::why!("S21-B8: a cancelled download left its partial installer of hundreds of MB on disk after the user updated by hand; cleanup_on_start removed only the finished download");
    let (dir, host, _server, _key, _launches) = ready_updater("upd-old-dirs", b"old-dirs");
    let root = DataPaths::updates_dir(&dir.path().join("home"));
    for name in ["0.1.9", "0.2.0", "0.3.0", "trust"] {
        fs::create_dir_all(root.join(name)).unwrap();
        fs::write(root.join(name).join("Setup.exe.part"), b"part").unwrap();
    }
    host.updater().cleanup_on_start();
    let left = |n: &str| root.join(n).join("Setup.exe.part").exists();
    assert_eq!(
        (left("0.1.9"), left("0.2.0"), left("0.3.0"), left("trust")),
        (false, false, true, true),
        "a newer partial download resumes, the trust files stay"
    );
    host.shutdown();
}

#[test]
fn a_clock_far_ahead_keeps_the_download_and_does_not_block_updates() {
    let _why = br_testwhy::why!("S21-B R1/B7: with the clock a year ahead the trust file counted as expired, the good installer was deleted as damaged and the failure stored for that date blocked auto-update for a year; expired trust keeps the download, and a stored check or failure in the future counts as due");
    let dir = TempDir::new("upd-clock-ahead");
    let host = make_test_host(&dir);
    let a = KeyPair::generate();
    let root = root_of(&TestChain::new(&[(&a, "Alice (@alice)")], "2027-06-01T00:00:00Z"));
    let server = LocalHttpServer::start(HashMap::new());
    serve_release(&server, "0.3.0", &a, false);
    let (launches, hook) = make_launcher();
    let mut cfg = k3_config(&server, &root, "0.2.0", None);
    cfg.launcher = Some(hook);
    host.set_update_test_config(Some(cfg));
    let now = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();
    let ahead = now + chrono::Duration::days(365);
    let step = |at, idle| host.updater().auto_step(at, idle, false, true, &CancelToken::none());
    assert_eq!(step(now, 0), AutoStepOutcome::Downloaded);
    let exe = DataPaths::updates_dir(&dir.path().join("home")).join("0.3.0").join("Setup.exe");

    host.updater().apply_at(ahead, true).unwrap_err();
    assert!(exe.exists(), "expired trust is no damaged download");
    assert_eq!(host.update_status().unwrap().downloaded_version.as_deref(), Some("0.3.0"));

    let state = DataPaths::updates_dir(&dir.path().join("home")).join("state.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    json["lastCheck"] = "2027-11-22T12:00:00Z".into();
    json["failedVersion"] = "0.3.0".into();
    json["failedCount"] = 1.into();
    json["failedAt"] = "2027-11-22T12:00:00Z".into();
    host.shutdown();
    fs::write(&state, serde_json::to_vec(&json).unwrap()).unwrap();

    let host = make_test_host(&dir);
    let (_, hook) = make_launcher();
    let mut cfg = k3_config(&server, &root, "0.2.0", None);
    cfg.launcher = Some(hook);
    host.set_update_test_config(Some(cfg));
    let checks = || server.request_paths().iter().filter(|p| p.starts_with("/releases") && !p.contains("download")).count();
    let before = checks();
    let out = host.updater().auto_step(now, IDLE, false, true, &CancelToken::none());
    assert_eq!(checks(), before + 1, "a check stored in the future is due");
    assert_eq!(out, AutoStepOutcome::Applied, "a failure stored in the future is no backoff");
    assert!(launches.lock().unwrap().is_empty());
    host.shutdown();
}

#[test]
fn a_complete_download_that_cannot_be_kept_waits_before_the_next_try() {
    let _why = br_testwhy::why!("S21-B R3: when antivirus blocked the finished partial file, the rename failed with a disk error that counted as no failure, so the whole installer was downloaded again every 15 minutes; every error after the last byte starts the backoff");
    let (dir, host, _server, _key, launches) = ready_updater("upd-rename-backoff", b"complete-bytes");
    let blocked = DataPaths::updates_dir(&dir.path().join("home")).join("0.3.0").join("Setup.exe");
    fs::create_dir_all(blocked.join("in-the-way")).unwrap();
    let t0 = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();
    let step = |minutes: i64| {
        let now = t0 + chrono::Duration::minutes(minutes);
        host.updater().auto_step(now, IDLE, false, true, &CancelToken::none())
    };
    assert_eq!(step(0), AutoStepOutcome::Failed);
    assert_eq!(step(15), AutoStepOutcome::Deferred);
    fs::remove_dir_all(&blocked).unwrap();
    assert_eq!(step(61), AutoStepOutcome::Applied);
    assert_eq!(launches.lock().unwrap().len(), 1);
    host.shutdown();
}

#[test]
fn an_installer_that_stays_blocked_is_reported_and_then_downloaded_again() {
    let _why = br_testwhy::why!("S21-B R4: an installer Windows keeps answering with access denied blocked that version for good, with state 'ready' and no error; the error is shown at once and the third refusal in a row discards the download");
    let (dir, host, _server, _key, launches) = ready_updater("upd-denied", b"denied");
    let t0 = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();
    let step = |minutes: i64, idle: i64| {
        let now = t0 + chrono::Duration::minutes(minutes);
        host.updater().auto_step(now, idle, false, true, &CancelToken::none())
    };
    assert_eq!(step(0, 0), AutoStepOutcome::Downloaded);
    let exe = DataPaths::updates_dir(&dir.path().join("home")).join("0.3.0").join("Setup.exe");
    fs::remove_file(&exe).unwrap();
    fs::create_dir(&exe).unwrap();
    assert_eq!(
        fs::File::open(&exe).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied,
        "a folder stands in for a blocked file"
    );
    for minutes in [15, 30] {
        assert_eq!(step(minutes, IDLE), AutoStepOutcome::Failed);
        let st = host.update_status().unwrap();
        assert_eq!((st.state.as_str(), st.error.is_some()), ("error", true));
        assert_eq!(st.downloaded_version.as_deref(), Some("0.3.0"), "kept at first");
    }
    assert_eq!(step(45, IDLE), AutoStepOutcome::Failed);
    assert_eq!(host.update_status().unwrap().downloaded_version, None);
    assert_eq!(step(120, IDLE), AutoStepOutcome::Applied);
    assert_eq!(launches.lock().unwrap().len(), 1);
    host.shutdown();
}

#[test]
fn an_evaluation_build_never_checks_downloads_or_applies() {
    let _why = br_testwhy::why!("D-21: hand-check builds must stay what was built; no update request, download or install, also not of an update that a release downloaded before, and that state is left for the release");
    let dir = TempDir::new("d21-eval");
    let updates = DataPaths::updates_dir(&dir.path().join("home"));
    fs::create_dir_all(updates.join("0.3.0")).unwrap();
    fs::write(updates.join("0.3.0").join("Setup.exe"), b"staged").unwrap();
    let state = br#"{"lastCheck":"2026-12-01T00:00:00Z","latest":{"version":"0.3.0"},"downloaded":"0.3.0"}"#;
    fs::write(updates.join("state.json"), state).unwrap();
    let host = make_test_host(&dir);
    let key = KeyPair::generate();
    let chain = TestChain::new(&[(&key, br_integrity::EVAL_OWNER)], FAR);
    let server = LocalHttpServer::start(HashMap::new());
    serve_release(&server, "0.3.0", &key, false);
    let (launches, hook) = make_launcher();
    let mut config = k3_config(&server, &root_of(&chain), "0.2.0", None);
    config.launcher = Some(hook);
    host.set_update_test_config(Some(config));
    host.updater().cleanup_on_start();

    let st = host.update_status().unwrap();
    assert_eq!(st.reason.as_deref(), Some(br_agent::host::update::EVAL_BUILD_REASON));
    assert!(!st.can_install && !st.available && st.downloaded_version.is_none() && st.latest_version.is_none());
    assert_eq!(st.state, "idle");
    let refused = |r: Result<(), AgentError>| {
        assert!(matches!(r, Err(AgentError::InvalidOperation(m)) if m == br_agent::host::update::EVAL_BUILD_REASON));
    };
    refused(host.update_check(&CancelToken::none()).map(|_| ()));
    refused(host.update_download(&mut |p| panic!("{p:?}"), &CancelToken::none()));
    refused(host.update_apply().map(|_| ()));
    let step = host.updater().auto_step(Utc::now(), i64::MAX, false, true, &CancelToken::none());
    assert_eq!(step, AutoStepOutcome::Disabled);

    assert!(server.requests().is_empty(), "{:?}", server.request_paths());
    assert!(launches.lock().unwrap().is_empty());
    assert_eq!(fs::read(updates.join("state.json")).unwrap(), state);
    assert!(updates.join("0.3.0").join("Setup.exe").is_file());
    assert!(!updates.join("trust").exists() && !updates.join("trust-eval").exists());
    host.shutdown();
}

#[test]
fn a_release_refuses_an_update_and_trust_file_of_the_evaluation_chain() {
    let _why = br_testwhy::why!("D-21: a leaked evaluation key must give no control over release installs; its update.json and trust-2.json on the release feed are refused");
    let dir = TempDir::new("d21-release");
    let host = make_test_host(&dir);
    let (release, eval) = (KeyPair::generate(), KeyPair::generate());
    let release_chain = TestChain::new(&[(&release, "Alice (@alice)")], FAR);
    let mut eval_chain = TestChain::new(&[(&eval, br_integrity::EVAL_OWNER)], FAR);
    eval_chain.next(FAR, |_| {});
    let server = LocalHttpServer::start(HashMap::new());
    serve_trust(&server, &eval_chain, 2, 2);
    serve_release(&server, "0.3.0", &eval, false);
    host.set_update_test_config(Some(k3_config(&server, &root_of(&release_chain), "0.2.0", None)));

    let st = host.update_check(&CancelToken::none()).unwrap();
    assert!(!st.available && st.latest_version.is_none(), "{st:?}");
    assert_eq!((st.state.as_str(), st.trust_version), ("error", Some(1)));
    assert!(!trust_dir(&dir).join("trust-2.json").exists());
    let _ = host.update_download(&mut |_| {}, &CancelToken::none());
    assert!(!server.request_paths().iter().any(|p| p.ends_with("Setup.exe")), "{:?}", server.request_paths());
    assert!(host.update_apply().is_err());
    host.shutdown();
}

const U1_FILES: [(&str, &[u8], &[u8]); 2] =
    [("weights.bin", b"old weights", b"the new weights"), ("manifest.json", br#"{"id":"m-1.0"}"#, br#"{"id":"m-1.1"}"#)];

struct U1 {
    id: &'static str,
    server: LocalHttpServer,
    models: PathBuf,
    catalog: Catalog,
    root: TrustRoot,
}

impl U1 {
    fn new(dir: &TempDir) -> Self {
        Self::with_model(dir, "m")
    }

    fn with_model(dir: &TempDir, id: &'static str) -> Self {
        let (priv_pem, root) = gen_keypair();
        let server = LocalHttpServer::start(HashMap::new());
        let rel = make_signed_release("0.8.0", "Setup.exe", vec![0x5A; 8192], &priv_pem);
        let entry = populate_release(&server, "v0.8.0", &rel, ReleaseOpts::signed());
        server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
        let models = DataPaths::models_dir(&dir.path().join("home"), &br_contracts::Settings::default());
        fs::create_dir_all(models.join(id)).unwrap();
        for (name, old, new) in U1_FILES {
            fs::write(models.join(id).join(name), old).unwrap();
            server.set_file(&format!("/{id}/{name}"), new.to_vec());
        }
        let rev = "0123456789abcdef0123456789abcdef01234567";
        let file = |(name, _, new): &(&str, &[u8], &[u8])| CatalogFile {
            path: name.to_string(),
            size: new.len() as u64,
            sha256: sha256_hex(new),
            backend: None,
        };
        let catalog = Catalog {
            repo: "test/models".to_string(),
            revision: rev.to_string(),
            base_url: format!("https://huggingface.co/test/models/resolve/{rev}/"),
            components: vec![Component {
                id: id.to_string(),
                sets: vec!["full".to_string()],
                bytes: 0,
                files: U1_FILES.iter().map(file).collect(),
            }],
        };
        Self { id, server, models, catalog, root }
    }

    fn plan(&self, version: &str) -> br_fetch::ModelPlan {
        let sel = br_fetch::Selection::default();
        let mut p =
            br_fetch::plan_for_installed(&self.models, &self.catalog, br_fetch::ModelSet::Full, &sel, version).unwrap();
        p.models_dir = Some(self.models.clone());
        p
    }

    fn host(&self, dir: &TempDir, version: &str) -> Arc<br_agent::host::AgentHost> {
        let host = make_test_host(dir);
        host.set_update_test_config(Some(UpdateTestConfig {
            feed_url: self.server.feed_url(),
            allowed_prefix: self.server.release_prefix(),
            trust_root: Some(self.root.clone()),
            current_version: Some(version.to_string()),
            fast_retries: true,
            launcher: Some(make_launcher().1),
            now_override: None,
        }));
        let plan = self.plan("0.8.0");
        host.updater().set_model_hooks_for_test(Some(br_agent::host::ModelTestHooks {
            planner: Arc::new(move |_| Ok(Some(plan.clone()))),
            base_url: self.server.base_url(),
            time_limit: Duration::from_secs(60),
        }));
        host.set_catalog_for_test(Some(self.catalog.clone().with_base_url_for_test(self.server.base_url())));
        host
    }

    fn loads(&self, part: &str) -> usize {
        self.server.requests().iter().filter(|r| r.path.contains(part)).count()
    }

    fn model_is(&self, new: bool) -> bool {
        U1_FILES
            .iter()
            .all(|(n, o, w)| fs::read(self.models.join(self.id).join(n)).is_ok_and(|b| b == if new { *w } else { *o }))
    }
}

#[test]
fn u1_automatic_update_tells_first_then_loads_the_new_models() {
    let _why = br_testwhy::why!("U1 (D-52/D-53) verified 2026-12-25: an automatic update loads new models only after the notification with both sizes was shown, once per version; while it can't be shown nothing is loaded (24 h at most) and Setup is not loaded twice");
    let dir = TempDir::new("u1-auto");
    let u = U1::new(&dir);
    let host = u.host(&dir, "0.7.1");
    let bytes: u64 = U1_FILES.iter().map(|f| f.2.len() as u64).sum();
    let step = |now, shown: bool, told: &Mutex<Vec<(String, u64, u64, usize)>>| {
        host.updater().auto_step_telling(
            now,
            &|| (60_000, false),
            true,
            &|_, _| {},
            &|v, app, models| {
                told.lock().unwrap().push((v.to_string(), app, models, u.loads("/m/")));
                shown
            },
            &CancelToken::none(),
        )
    };
    let t0 = Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap();
    let told = Mutex::new(Vec::new());
    assert_eq!(AutoStepOutcome::Deferred, step(t0, false, &told));
    assert_eq!(vec![("0.8.0".to_string(), 8192, bytes, 0)], *told.lock().unwrap());
    assert_eq!(0, u.loads("/m/"));
    assert_eq!(AutoStepOutcome::Downloaded, step(t0 + chrono::Duration::minutes(15), true, &told));
    assert_eq!(2, u.loads("/m/"));
    assert_eq!(1, u.loads("Setup.exe"));
    assert_eq!(0, told.lock().unwrap()[1].3, "told before the first model byte");
    let st = host.updater().status(true);
    assert_eq!((Some(bytes), "ready"), (st.model_bytes, st.state.as_str()));
    assert!(u.model_is(false));
    assert!(br_fetch::staged_plan(&u.models).unwrap().1);
    host.settle_update_models();
    assert!(br_fetch::staged_plan(&u.models).unwrap().1, "kept for the offered update");
    host.shutdown();

    let dir = TempDir::new("u1-auto-wait");
    let u = U1::new(&dir);
    let host = u.host(&dir, "0.7.1");
    let silent = |now| host.updater().auto_step_telling(now, &|| (60_000, false), true, &|_, _| {}, &|_, _, _| false, &CancelToken::none());
    assert_eq!(AutoStepOutcome::Deferred, silent(t0));
    assert_eq!(AutoStepOutcome::Downloaded, silent(t0 + chrono::Duration::hours(25)));
    host.shutdown();
}

#[test]
fn u1_held_notice_does_not_run_setup_again() {
    let _why = br_testwhy::why!("U1 review 5: while full screen held the notice, every 15 min step hashed Setup and ran it for its models again; the known sizes are used until the notice was shown");
    let dir = TempDir::new("u1-held");
    let u = U1::new(&dir);
    let host = u.host(&dir, "0.7.1");
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (plan, count) = (u.plan("0.8.0"), asked.clone());
    host.updater().set_model_hooks_for_test(Some(br_agent::host::ModelTestHooks {
        planner: Arc::new(move |_| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Some(plan.clone()))
        }),
        base_url: u.server.base_url(),
        time_limit: Duration::from_secs(60),
    }));
    let t0 = Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap();
    let step = |minutes, shown: bool| {
        let now = t0 + chrono::Duration::minutes(minutes);
        host.updater().auto_step_telling(now, &|| (60_000, false), true, &|_, _| {}, &|_, _, _| shown, &CancelToken::none())
    };
    for minutes in [0, 15, 30, 45] {
        assert_eq!(AutoStepOutcome::Deferred, step(minutes, false));
    }
    assert_eq!(1, asked.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(AutoStepOutcome::Downloaded, step(60, true));
    assert_eq!(2, asked.load(std::sync::atomic::Ordering::SeqCst));
    host.shutdown();
}

#[test]
fn u1_slow_model_download_ends_at_the_time_limit_and_the_update_goes_on() {
    let _why = br_testwhy::why!("U1 review 2: a slow model download held the update back for hours, by hand with no way around it; at the time limit the update goes on and the new version loads the rest from where it stopped");
    let dir = TempDir::new("u1-slow");
    let u = U1::new(&dir);
    let host = u.host(&dir, "0.7.1");
    u.server.set_slow("/m/weights.bin", 1, Duration::from_secs(3));
    let plan = u.plan("0.8.0");
    host.updater().set_model_hooks_for_test(Some(br_agent::host::ModelTestHooks {
        planner: Arc::new(move |_| Ok(Some(plan.clone()))),
        base_url: u.server.base_url(),
        time_limit: Duration::from_secs(1),
    }));
    let mut last = String::new();
    host.update_download(&mut |p| last = p.phase, &CancelToken::none()).unwrap();
    assert_eq!("done", last);
    assert_eq!(Some("0.8.0"), host.updater().status(true).downloaded_version.as_deref());
    assert!(!br_fetch::staged_plan(&u.models).expect("the plan stays").1);
    assert!(u.model_is(false));
    host.shutdown();
    drop(host);

    u.server.clear_slow();
    let host = u.host(&dir, "0.8.0");
    host.settle_update_models();
    let (plan, _) = br_fetch::staged_plan(&u.models).unwrap();
    host.finish_update_models(plan);
    assert!(u.model_is(true));
    host.shutdown();
}

#[test]
fn u1_model_time_limit_adds_up_the_loading_time_of_all_tries() {
    let _why = br_testwhy::why!("U1 re-check A and port review 3 (04ec7242): the 30 min limit started again on every try, then it counted clock time, so a try stopped after a minute left no time the next day; only the time spent loading counts, also after a restart");
    let t0 = Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap();
    let dir = TempDir::new("u1-limit");
    let u = U1::new(&dir);
    let step = |days: i64, ct: &CancelToken| {
        let host = u.host(&dir, "0.7.1");
        let plan = u.plan("0.8.0");
        host.updater().set_model_hooks_for_test(Some(br_agent::host::ModelTestHooks {
            planner: Arc::new(move |_| Ok(Some(plan.clone()))),
            base_url: u.server.base_url(),
            time_limit: Duration::from_secs(30 * 60),
        }));
        let now = t0 + chrono::Duration::days(days);
        let out = host.updater().auto_step_telling(now, &|| (60_000, false), true, &|_, _| {}, &|_, _, _| true, ct);
        host.shutdown();
        out
    };
    let state = DataPaths::updates_dir(&dir.path().join("home")).join("state.json");
    let spent = || {
        let v: serde_json::Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
        v["modelsTryMs"].as_u64().unwrap()
    };
    let mut before = 0;
    for days in [0, 1] {
        let cts = CancelSource::new();
        u.server.set_slow("/m/weights.bin", 1, Duration::from_secs(3));
        let loads = u.loads("/m/");
        thread::scope(|s| {
            s.spawn(|| {
                assert!(until(|| u.loads("/m/") > loads, Duration::from_secs(20)));
                thread::sleep(Duration::from_millis(300));
                cts.cancel();
            });
            assert_ne!(AutoStepOutcome::Downloaded, step(days, &cts.token()));
        });
        assert!((before + 300..before + 60_000).contains(&spent()), "day {days}: {} after {before}", spent());
        before = spent();
    }
    u.server.clear_slow();
    let used_up = fs::read_to_string(&state).unwrap().replace(&format!("\"modelsTryMs\":{before}"), "\"modelsTryMs\":1800000");
    let kept = fs::read(&state).unwrap();
    assert_ne!(kept, used_up.as_bytes());
    fs::write(&state, used_up).unwrap();
    let loads = u.loads("/m/");
    assert_eq!(AutoStepOutcome::Downloaded, step(2, &CancelToken::none()));
    assert_eq!(loads, u.loads("/m/"), "the time is used up");
    assert!(!br_fetch::staged_plan(&u.models).expect("the plan stays").1);
    assert!(u.model_is(false));
}

#[test]
fn a_short_try_leaves_time_for_the_new_models_a_year_later_r3() {
    let _why = br_testwhy::why!("U1 port review 3 (04ec7242): the time limit for the new models counted clock time from the first try, so the next day none was left and they came only after the update");
    let dir = TempDir::new("r3-later");
    let u = U1::new(&dir);
    let t0 = Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap();
    let host = u.host(&dir, "0.7.1");
    let step = |now, ct: &CancelToken| {
        host.updater().auto_step_telling(now, &|| (60_000, false), true, &|_, _| {}, &|_, _, _| true, ct)
    };
    let cts = CancelSource::new();
    u.server.set_slow("/m/weights.bin", 1, Duration::from_secs(3));
    thread::scope(|s| {
        s.spawn(|| {
            assert!(until(|| u.loads("/m/") > 0, Duration::from_secs(20)));
            cts.cancel();
        });
        assert_ne!(AutoStepOutcome::Downloaded, step(t0, &cts.token()));
    });
    u.server.clear_slow();
    assert_eq!(AutoStepOutcome::Downloaded, step(t0 + chrono::Duration::days(365), &CancelToken::none()));
    assert!(br_fetch::staged_plan(&u.models).expect("the plan stays").1, "the new models are ready");
    host.shutdown();
}

#[test]
fn stopping_the_models_of_an_update_stops_the_other_model_downloads_too_r2() {
    let _why = br_testwhy::why!("U1 port review 2 (04ec7242): after Stop on the update's new models the next automatic download started at once and loaded the same outdated model; nothing is loaded by itself until the next start");
    let dir = TempDir::new("r2-stop");
    let u = U1::with_model(&dir, "nsfw-filter");
    fs::write(dir.path().join("home/settings.json"), br#"{"privacy":{"nsfwFilter":true,"nsfwLevel":"strongest"}}"#).unwrap();
    let host = u.host(&dir, "0.7.1");
    host.updater().metered().set_probe_for_test(Arc::new(|| br_agent::host::metered::Connection::Metered), Duration::from_millis(10));
    host.update_download(&mut |_| {}, &CancelToken::none()).unwrap();
    host.shutdown();
    drop(host);

    let host = u.host(&dir, "0.8.0");
    host.settle_update_models();
    u.server.set_slow("/nsfw-filter/weights.bin", 1, Duration::from_secs(1));
    host.start_model_fetches_for_test();
    let running = || host.models_list().unwrap().agent_download.is_some();
    assert!(until(|| running() && u.loads("/nsfw-filter/") > 0, Duration::from_secs(20)));
    host.models_cancel().unwrap();
    assert!(until(|| !running(), Duration::from_secs(20)));
    let loads = u.loads("/nsfw-filter/");
    assert!(!until(|| running() || u.loads("/nsfw-filter/") > loads, Duration::from_secs(3)), "nothing starts by itself");
    assert!(u.model_is(false));
    host.shutdown();
}

#[test]
fn u1_update_for_a_withdrawn_key_does_not_wait_for_its_models() {
    let _why = br_testwhy::why!("U1 review 1: an update that replaces a withdrawn signing key waited up to 24 h for the model notice while an app was full screen; it is ready at once and the new version loads the models");
    let dir = TempDir::new("u1-revoked");
    let u = U1::new(&dir);
    let (a, b) = (KeyPair::generate(), KeyPair::generate());
    let install = dir.path().join("install");
    fs::create_dir_all(&install).unwrap();
    let files = br#"{"format":1,"version":"0.2.0","files":[]}"#;
    fs::write(install.join(br_integrity::INTEGRITY_JSON), files).unwrap();
    fs::write(install.join(br_integrity::INTEGRITY_SIG_JSON), sign_manifest(files, &a.priv_pem).unwrap()).unwrap();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)"), (&b, "Bob (@bob)")], FAR);
    let root = root_of(&chain);
    chain.next(FAR, |tf| set_status(tf, &a.id, KeyStatus::Revoked));
    let server = LocalHttpServer::start(HashMap::new());
    serve_trust(&server, &chain, 2, 2);
    serve_release(&server, "0.3.0", &b, false);
    let now = Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap();
    for by_hand in [false, true] {
        let host = make_test_host(&dir);
        host.set_update_test_config(Some(k3_config(&server, &root, "0.2.0", None)));
        let plan = u.plan("0.3.0");
        host.updater().set_model_hooks_for_test(Some(br_agent::host::ModelTestHooks {
            planner: Arc::new(move |_| Ok(Some(plan.clone()))),
            base_url: u.server.base_url(),
            time_limit: Duration::from_secs(60),
        }));
        if by_hand {
            host.update_download(&mut |_| {}, &CancelToken::none()).unwrap();
        } else {
            let out = host.updater().auto_step_telling(now, &|| (60_000, false), true, &|_, _| {}, &|_, _, _| false, &CancelToken::none());
            assert_eq!(AutoStepOutcome::Downloaded, out);
        }
        assert!(host.updater().installed_key_revoked());
        assert_eq!(Some("0.3.0"), host.updater().status(true).downloaded_version.as_deref(), "by_hand={by_hand}");
        assert_eq!(0, u.loads("/m/"));
        assert!(!br_fetch::staged_plan(&u.models).expect("planned for the new version").1);
        host.shutdown();
        fs::remove_dir_all(DataPaths::updates_dir(&dir.path().join("home"))).unwrap();
    }
}

#[test]
fn u1_models_wait_on_a_metered_connection_and_are_loaded_by_the_new_version() {
    use br_agent::host::metered::Connection;
    let _why = br_testwhy::why!("U1 (D-52/D-53) verified 2026-12-25: on a metered connection the update comes without models; the new version loads the planned ones on a free connection and switches them in");
    let dir = TempDir::new("u1-metered");
    let u = U1::new(&dir);
    let host = u.host(&dir, "0.7.1");
    host.updater().metered().set_probe_for_test(Arc::new(|| Connection::Metered), Duration::from_millis(10));
    let mut last = String::new();
    host.update_download(&mut |p| last = p.phase, &CancelToken::none()).unwrap();
    assert_eq!("done", last);
    assert_eq!(0, u.loads("/m/"));
    assert!(!br_fetch::staged_plan(&u.models).unwrap().1);
    host.shutdown();
    drop(host);

    let host = u.host(&dir, "0.8.0");
    host.settle_update_models();
    let (plan, _) = br_fetch::staged_plan(&u.models).expect("the rest is still planned");
    host.finish_update_models(plan);
    assert!(u.model_is(true));
    assert!(!u.models.join(br_fetch::STAGED_DIR).exists());
    host.shutdown();
}

#[test]
fn an_update_goes_on_when_the_connection_becomes_metered_while_models_load_s24_d3() {
    use br_agent::host::metered::Connection;
    let _why = br_testwhy::why!("sweep 24 D3: the installer was loaded completely, but when the connection became metered while the new models loaded, the whole update waited for Wi-Fi");
    let dir = TempDir::new("s24-metered");
    let u = U1::new(&dir);
    let host = u.host(&dir, "0.7.1");
    u.server.set_slow("/m/weights.bin", 1, Duration::from_secs(3));
    let metered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let probe = metered.clone();
    host.updater().metered().set_probe_for_test(
        Arc::new(move || if probe.load(std::sync::atomic::Ordering::SeqCst) { Connection::Metered } else { Connection::Free }),
        Duration::from_millis(10),
    );
    let out = std::thread::scope(|s| {
        s.spawn(|| {
            let end = std::time::Instant::now() + Duration::from_secs(20);
            while u.loads("/m/") == 0 && std::time::Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            metered.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        host.updater().auto_step(Utc::now(), 60_000, false, true, &CancelToken::none())
    });
    assert_eq!(out, AutoStepOutcome::Downloaded);
    assert!(!br_fetch::staged_plan(&u.models).expect("the rest is planned").1);
    u.server.clear_slow();
    host.shutdown();
}

#[test]
fn u1_cancel_or_failure_while_models_load_keeps_the_old_model() {
    let _why = br_testwhy::why!("U1 (D-52/D-53) verified 2026-12-25, U1 review 4: Cancel, a closed window or a lost pipe while models load deleted what was loaded; it stays with Setup for the next try and goes with the update; models that can't be loaded don't stop the update; a plan for another folder is not used");
    let dir = TempDir::new("u1-cancel");
    let u = U1::new(&dir);
    let host = u.host(&dir, "0.7.1");
    let cts = CancelSource::new();
    let mut phases = Vec::new();
    host.update_download(
        &mut |p| {
            if p.phase == "models" {
                cts.cancel();
            }
            phases.push(p.phase);
        },
        &cts.token(),
    )
    .unwrap();
    assert_eq!(Some("cancelled"), phases.last().map(String::as_str), "{phases:?}");
    assert!(!br_fetch::staged_plan(&u.models).expect("kept for the next try").1);
    assert!(host.updater().status(true).downloaded_version.is_none());
    host.settle_update_models();
    assert!(br_fetch::staged_plan(&u.models).is_some(), "the update is still offered");
    fs::remove_dir_all(DataPaths::updates_dir(&dir.path().join("home")).join("0.8.0")).unwrap();
    host.settle_update_models();
    assert!(!u.models.join(br_fetch::STAGED_DIR).exists(), "gone with the update");

    let cts = CancelSource::new();
    u.server.set_slow("/m/manifest.json", 1, Duration::from_secs(3));
    let mut seen = 0;
    host.update_download(
        &mut |p| {
            if p.phase == "models" && p.done_bytes > 0 {
                seen = p.done_bytes;
                cts.cancel();
            }
        },
        &cts.token(),
    )
    .unwrap();
    assert!(seen > 0);
    u.server.clear_slow();
    let mut last = String::new();
    host.update_download(&mut |p| last = p.phase, &CancelToken::none()).unwrap();
    assert_eq!("done", last);
    assert!(br_fetch::staged_plan(&u.models).unwrap().1);
    assert_eq!(1, u.loads("/m/weights.bin"), "the loaded file is used again");
    host.shutdown();

    let dir = TempDir::new("u1-bad-file");
    let u = U1::new(&dir);
    let host = u.host(&dir, "0.7.1");
    u.server.set_file("/m/weights.bin", b"bad new weights".to_vec());
    host.update_download(&mut |p| last = p.phase, &CancelToken::none()).unwrap();
    assert_eq!("done", last);
    assert_eq!(1, u.loads("Setup.exe"));
    assert!(!u.models.join(br_fetch::STAGED_DIR).exists());
    assert!(u.model_is(false));
    host.shutdown();

    let dir = TempDir::new("u1-other-folder");
    let u = U1::new(&dir);
    let host = u.host(&dir, "0.7.1");
    let mut plan = u.plan("0.8.0");
    plan.models_dir = Some(dir.path().to_path_buf());
    host.updater().set_model_hooks_for_test(Some(br_agent::host::ModelTestHooks {
        planner: Arc::new(move |_| Ok(Some(plan.clone()))),
        base_url: u.server.base_url(),
        time_limit: Duration::from_secs(60),
    }));
    host.update_download(&mut |p| last = p.phase, &CancelToken::none()).unwrap();
    assert_eq!(("done", 0), (last.as_str(), u.loads("/m/")));
    host.shutdown();
}

#[test]
fn u1_new_version_needs_no_room_for_an_app_it_already_has() {
    let _why = br_testwhy::why!("U1 review 6: the new version still counted the size of its own Setup when it loaded the rest of the models, so a nearly full drive kept the old models");
    let dir = TempDir::new("u1-room");
    let u = U1::new(&dir);
    let mut plan = u.plan("0.8.0");
    plan.install_bytes = u64::MAX / 2;
    let lock = br_fetch::ModelsDirLock::try_acquire(&u.models).unwrap().unwrap();
    br_fetch::stage_later(&u.models, &plan, &lock).unwrap();
    drop(lock);
    let host = u.host(&dir, "0.8.0");
    host.settle_update_models();
    let (plan, _) = br_fetch::staged_plan(&u.models).unwrap();
    let me = host.clone();
    let done = thread::spawn(move || me.finish_update_models(plan));
    let loaded = until(|| u.model_is(true), Duration::from_secs(20));
    host.shutdown();
    done.join().unwrap();
    assert!(loaded);
}

#[test]
fn u1_another_models_folder_leaves_no_staged_models_in_the_old_one() {
    let _why = br_testwhy::why!("U1 review 10: after the models folder was changed while an update waited, the loaded files stayed in the old folder for good");
    let dir = TempDir::new("u1-moved");
    let u = U1::new(&dir);
    let (home, install_dir) = (dir.path().join("home"), dir.path().join("install"));
    fs::create_dir_all(&install_dir).unwrap();
    let core = br_core::CoreHost::create_with_hello_probe(
        br_contracts::CoreHostOptions { home: home.clone(), install_dir: install_dir.clone() },
        false,
    );
    let host = br_agent::host::AgentHost::new(
        core.clone(),
        br_agent::host::AgentOptions { install_dir, home, autostart: false },
    );
    let lock = br_fetch::ModelsDirLock::try_acquire(&u.models).unwrap().unwrap();
    br_fetch::stage_later(&u.models, &u.plan("0.8.0"), &lock).unwrap();
    drop(lock);
    host.leave_models_dir(&u.models);
    assert!(br_fetch::staged_plan(&u.models).is_some(), "still the folder in use");
    let other = dir.path().join("other models");
    fs::create_dir_all(&other).unwrap();
    assert!(core.settings().try_update(&serde_json::json!({"inference": {"modelDir": other}})).is_none());
    host.leave_models_dir(&u.models);
    assert!(!u.models.join(br_fetch::STAGED_DIR).exists());
    assert!(u.model_is(false));
    host.shutdown();
}

#[test]
fn u1_model_notice_names_both_sizes_and_follows_the_notification_rules() {
    let _why = br_testwhy::why!("U1 (D-52/D-53) verified 2026-12-25: the notice names app and model size; full screen holds it, a muted one lets the download go on");
    let dir = TempDir::new("u1-notice");
    let host = make_test_host(&dir);
    let shown = Mutex::new(Vec::new());
    let tell = |full: bool| {
        host.notify_model_update_with("0.8.0", 1_100_000_000, 57_000_000, &|| full, &|_, body| {
            shown.lock().unwrap().push(body.to_string());
            true
        })
    };
    assert!(!tell(true));
    assert!(shown.lock().unwrap().is_empty());
    assert!(tell(false));
    let text = shown.lock().unwrap()[0].clone();
    assert!(text.contains("0.8.0") && text.contains("1100 MB") && text.contains("57 MB") && text.contains("replace the old ones"), "{text}");
    assert!(text.encode_utf16().count() < 256);
    host.shutdown();
}

fn host_in_use(dir: &TempDir, notifications: serde_json::Value) -> (Arc<br_agent::host::AgentHost>, LocalHttpServer) {
    let (home, install_dir) = (dir.path().join("home"), dir.path().join("install"));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&install_dir).unwrap();
    let core = br_core::CoreHost::create_with_hello_probe(
        br_contracts::CoreHostOptions { home: home.clone(), install_dir: install_dir.clone() },
        false,
    );
    let used = serde_json::json!({"capture": {"consented": true}, "ui": {"onboarded": "0.2.0"}, "notifications": notifications});
    assert!(core.settings().try_update(&used).is_none());
    let host = br_agent::host::AgentHost::new(core, br_agent::host::AgentOptions { install_dir, home, autostart: false });
    let (priv_pem, pub_pem) = gen_keypair();
    let server = LocalHttpServer::start(HashMap::new());
    serve_version(&server, "0.3.0", b"payload", &priv_pem);
    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.2.0".to_string()),
        fast_retries: true,
        launcher: Some(make_launcher().1),
        now_override: None,
    }));
    (host, server)
}

#[test]
fn u3_an_offered_update_is_told_once_per_start_and_waits_for_full_screen_and_the_download() {
    let _why = br_testwhy::why!("U3 (D-54) verified 2026-12-25: one notification per start while an update is offered; full screen and a running download hold it, a muted kind stays quiet, and the offer ends with the installed version");
    let dir = TempDir::new("u3-notice");
    let (host, _server) = host_in_use(&dir, serde_json::json!({}));
    let shown = Mutex::new(Vec::new());
    let tick = |full: bool| {
        let offer = host.updater().offer(true);
        host.update_notice_tick_with(offer.as_ref(), &|| full, &|title, body| {
            shown.lock().unwrap().push(format!("{title}: {body}"));
            true
        });
    };
    tick(false);
    tick(false);
    assert!(shown.lock().unwrap().is_empty(), "nothing is offered yet");
    assert!(host.get_status().update_offer.is_none());

    host.updater().check(true, &CancelToken::none()).unwrap();
    assert_eq!(host.updater().offer(true).unwrap().version, "0.3.0");
    assert_eq!(host.get_status().update_offer.unwrap().version, "0.3.0");
    tick(false);
    assert!(shown.lock().unwrap().is_empty(), "the first look waits, a download may start right after the check");
    tick(true);
    assert!(shown.lock().unwrap().is_empty(), "full screen");
    tick(false);
    tick(false);
    assert_eq!(shown.lock().unwrap().as_slice(), ["Update available: BetterRecall 0.3.0 is available. Click to open the update page."]);

    let cfg = |current: &str, trust: bool| UpdateTestConfig {
        feed_url: String::new(),
        allowed_prefix: String::new(),
        trust_root: trust.then(|| gen_keypair().1),
        current_version: Some(current.to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    };
    host.set_update_test_config(Some(cfg("0.3.0", true)));
    assert!(host.updater().offer(true).is_none(), "installed");
    host.set_update_test_config(Some(cfg("0.2.0", false)));
    assert!(host.updater().offer(true).is_none(), "this build cannot install updates");
    host.shutdown();
}

#[test]
fn u3_a_muted_update_notification_stays_quiet_and_the_model_notice_counts_as_the_one() {
    let _why = br_testwhy::why!("U3 (D-54) verified 2026-12-25: a muted update notification is not sent, and a start that already showed the notice about new models does not show a second one");
    for models_first in [false, true] {
        let dir = TempDir::new("u3-muted");
        let muted: &[&str] = if models_first { &[] } else { &["updateAvailable"] };
        let (host, _server) = host_in_use(&dir, serde_json::json!({"muted": muted}));
        if models_first {
            assert!(host.notify_model_update_with("0.3.0", 1, 1, &|| false, &|_, _| true));
        }
        host.updater().check(true, &CancelToken::none()).unwrap();
        let shown = Mutex::new(0);
        for _ in 0..3 {
            host.update_notice_tick_with(host.updater().offer(true).as_ref(), &|| false, &|_, _| {
                *shown.lock().unwrap() += 1;
                true
            });
        }
        assert_eq!(*shown.lock().unwrap(), 0, "models_first {models_first}");
        host.shutdown();
    }
}

const URGENT_REASON: &str = "Screens of hidden programs were saved";

struct U4 {
    dir: TempDir,
    server: LocalHttpServer,
    root: TrustRoot,
    key: KeyPair,
    revoked: KeyPair,
    launches: LaunchLog,
    hook: br_agent::host::InstallerLauncher,
    told: Mutex<Vec<String>>,
    is_shown: std::sync::atomic::AtomicBool,
}

impl U4 {
    fn new(name: &str) -> Self {
        let (revoked, key) = (KeyPair::generate(), KeyPair::generate());
        let mut chain = TestChain::new(&[(&revoked, "Alice (@alice)"), (&key, "Bob (@bob)")], FAR);
        let root = root_of(&chain);
        chain.next(FAR, |tf| set_status(tf, &revoked.id, KeyStatus::Revoked));
        let server = LocalHttpServer::start(HashMap::new());
        serve_trust(&server, &chain, 2, 2);
        let (launches, hook) = make_launcher();
        Self { dir: TempDir::new(name), server, root, key, revoked, launches, hook, told: Mutex::new(Vec::new()), is_shown: true.into() }
    }

    fn host(&self, version: &str) -> Arc<br_agent::host::AgentHost> {
        let host = make_test_host(&self.dir);
        let launcher = Some(self.hook.clone());
        host.set_update_test_config(Some(UpdateTestConfig { launcher, ..k3_config(&self.server, &self.root, version, None) }));
        host
    }

    fn release(version: &str, key: &KeyPair) -> SignedReleaseFixture {
        make_signed_release(version, "Setup.exe", format!("payload of {version}").into_bytes(), &key.priv_pem)
    }

    fn mark(update_json: &[u8], version: &str, since: &str) -> Vec<u8> {
        br_integrity::EmergencyManifest {
            format: 1,
            version: version.to_string(),
            update_sha256: sha256_hex(update_json),
            class: "privacy".to_string(),
            reason: URGENT_REASON.to_string(),
            emergency_since: since.to_string(),
        }
        .to_bytes()
        .unwrap()
    }

    fn sign(mark: &[u8], key: &KeyPair) -> Vec<u8> {
        sign_manifest(&br_integrity::emergency_signed_bytes(mark), &key.priv_pem).unwrap()
    }

    fn serve(&self, rel: &SignedReleaseFixture, version: &str, files: &[(&str, Vec<u8>)]) {
        let mut entry = populate_release(&self.server, &format!("v{version}"), rel, ReleaseOpts::signed());
        for (name, bytes) in files {
            let path = format!("/releases/download/v{version}/{name}");
            self.server.set_file(&path, bytes.clone());
            entry["assets"].as_array_mut().unwrap().push(serde_json::json!({
                "name": name,
                "size": bytes.len(),
                "browser_download_url": self.server.asset_url(&path),
            }));
        }
        self.server.set_file("/releases", serde_json::to_vec(&vec![entry]).unwrap());
    }

    fn serve_urgent(&self, version: &str, since: &str) {
        let rel = Self::release(version, &self.key);
        let mark = Self::mark(&rel.manifest_bytes, version, since);
        let sig = Self::sign(&mark, &self.key);
        self.serve(&rel, version, &[(EMERGENCY_JSON, mark), (EMERGENCY_SIG_JSON, sig)]);
    }

    fn step(&self, host: &br_agent::host::AgentHost, minutes: i64, may_cut_in: bool, auto: bool) -> AutoStepOutcome {
        let now = Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap() + chrono::Duration::minutes(minutes);
        let step = AutoStep {
            idle_and_busy: &|| (0, true),
            on_metered_download: &|_, _| panic!("an urgent update has its own notification"),
            on_new_models: &|_, _, _| panic!("an urgent update does not ask for models"),
            may_cut_in: &|| may_cut_in,
            tell_urgent: &|version, reason| {
                self.told.lock().unwrap().push(format!("{version}: {reason}"));
                self.is_shown.load(std::sync::atomic::Ordering::Acquire)
            },
        };
        host.updater().auto_step_as(now, auto, &step, &CancelToken::none())
    }

    fn launched(&self) -> usize {
        self.launches.lock().unwrap().len()
    }
}

#[test]
fn u4_an_urgent_update_installs_at_once_and_says_why_before_and_after() {
    let _why = br_testwhy::why!("U4 (D-55 b, f) verified 2026-12-25: a signed urgent mark installs without waiting for idle, tells the reason once before, once after the restart, and a PC that skipped the first repaired version still gets the next one at once");
    let u = U4::new("u4-now");
    u.serve_urgent("0.8.2", "0.8.1");
    let host = u.host("0.8.0");
    assert_eq!(u.step(&host, 0, true, true), AutoStepOutcome::Applied);
    assert_eq!(u.launched(), 1);
    assert_eq!(u.told.lock().unwrap().as_slice(), [format!("0.8.2: {URGENT_REASON}")]);
    let offer = host.updater().offer(true).unwrap();
    assert_eq!(offer.urgent.unwrap().class, "privacy");
    assert!(host.updater().offer(false).unwrap().urgent.is_none(), "automatic updates off: a normal offer");
    host.shutdown();
    drop(host);

    let after = u.host("0.8.2");
    let shown = Mutex::new(Vec::new());
    let tick = |full: bool| {
        after.update_told_tick_with(&|| full, &|_, body| {
            shown.lock().unwrap().push(body.to_string());
            true
        });
    };
    after.updater().cleanup_on_start();
    tick(false);
    assert!(shown.lock().unwrap().is_empty(), "nothing is recorded yet");
    after.updater().note_works(true, Utc::now());
    tick(true);
    assert!(shown.lock().unwrap().is_empty(), "full screen");
    tick(false);
    tick(false);
    assert_eq!(shown.lock().unwrap().len(), 1);
    assert!(shown.lock().unwrap()[0].contains(URGENT_REASON) && shown.lock().unwrap()[0].contains("0.8.2"));
    after.shutdown();
}

#[test]
fn an_update_result_is_told_once_per_version_and_success_waits_for_a_recorded_screen() {
    let _why = br_testwhy::why!("0.8.0 update result, verified 2026-12-28: a failed update names both versions once, however often it is tried; 'installed' waits until a screen is saved; a switched-off notification stays silent, and the result is still in the status");
    let u = U4::new("update-result");
    u.serve_urgent("0.8.1", "0.8.1");
    let shown = Mutex::new(Vec::new());
    let tick = |host: &br_agent::host::AgentHost| {
        host.update_told_tick_with(&|| false, &|title, body| {
            shown.lock().unwrap().push(format!("{title}: {body}"));
            true
        });
    };
    let host = u.host("0.8.0");
    assert_eq!(u.step(&host, 0, true, true), AutoStepOutcome::Applied);
    host.shutdown();
    drop(host);
    let path = DataPaths::updates_dir(&u.dir.path().join("home")).join("state.json");
    let mut state = update_state_of(&u.dir);
    state["urgentInstall"] = serde_json::Value::Null;
    state["latest"] = serde_json::Value::Null;
    fs::write(&path, state.to_string()).unwrap();

    for _ in 0..2 {
        let host = u.host("0.8.0");
        host.updater().cleanup_on_start();
        tick(&host);
        tick(&host);
        let last = host.updater().status(true).last_result.unwrap();
        assert_eq!((last.version.as_str(), last.running.as_str(), last.successful), ("0.8.1", "0.8.0", false));
        assert!(host.updater().result_for_gate().is_some());
        host.shutdown();
        drop(host);
        let mut state = update_state_of(&u.dir);
        state["installStarted"] = serde_json::json!({ "version": "0.8.1", "at": "2026-12-25T12:00:00Z" });
        fs::write(&path, state.to_string()).unwrap();
    }
    let texts = shown.lock().unwrap().clone();
    assert_eq!(texts, ["Update failed: BetterRecall 0.8.1 could not be installed. You still have 0.8.0. Click to see why."]);

    let own = |version: &str| {
        let off = || Arc::new(std::sync::atomic::AtomicBool::new(false));
        br_agent::host::UpdateManager::new_with_version(u.dir.path().join("home"), off(), off(), version).is_own_update()
    };
    assert!(own("0.8.1") && !own("0.8.0"), "only the version the app installed itself starts without its window");
    let host = u.host("0.8.1");
    host.updater().cleanup_on_start();
    assert!(host.updater().waits_for_proof());
    tick(&host);
    assert_eq!(shown.lock().unwrap().len(), 1, "not recording yet");
    assert!(host.updater().status(true).last_result.is_none(), "the failure of the version that runs now is over");
    host.updater().note_not_recording("The screen could not be captured.", Utc::now());
    tick(&host);
    tick(&host);
    assert!(shown.lock().unwrap()[1].starts_with("BetterRecall is not recording: BetterRecall 0.8.1 is installed"));
    host.updater().note_works(true, Utc::now());
    tick(&host);
    tick(&host);
    assert_eq!(shown.lock().unwrap()[2..], ["Update installed: BetterRecall 0.8.1 is installed and recording."]);
    assert!(!host.updater().waits_for_proof());
    host.shutdown();
}

#[test]
fn u4_no_file_but_the_right_signed_one_makes_an_update_urgent() {
    let _why = br_testwhy::why!("U4 (D-55 a, d) security cases verified 2026-12-25: a mark that is missing, stripped of its signature, changed, signed for another file or release, signed with a revoked or unknown key, or outside this major.minor leaves a normal update that still downloads");
    let rel = |u: &U4| U4::release("0.8.1", &u.key);
    let good = |r: &SignedReleaseFixture| U4::mark(&r.manifest_bytes, "0.8.1", "0.8.1");
    type Case = (&'static str, &'static str, Box<dyn Fn(&U4, &SignedReleaseFixture) -> Vec<(&'static str, Vec<u8>)>>);
    let cases: Vec<Case> = vec![
        ("no mark", "0.8.0", Box::new(|_, _| vec![])),
        ("signature stripped", "0.8.0", Box::new(move |_, r| vec![(EMERGENCY_JSON, good(r))])),
        ("signature without the leading bytes", "0.8.0", Box::new(move |u, r| {
            let m = good(r);
            let sig = sign_manifest(&m, &u.key.priv_pem).unwrap();
            vec![(EMERGENCY_JSON, m), (EMERGENCY_SIG_JSON, sig)]
        })),
        ("signature of update.json", "0.8.0", Box::new(move |_, r| vec![(EMERGENCY_JSON, good(r)), (EMERGENCY_SIG_JSON, r.sig_bytes.clone())])),
        ("reason changed", "0.8.0", Box::new(move |u, r| {
            let m = good(r);
            let sig = U4::sign(&m, &u.key);
            let other = String::from_utf8(m).unwrap().replace("hidden", "secret").into_bytes();
            vec![(EMERGENCY_JSON, other), (EMERGENCY_SIG_JSON, sig)]
        })),
        ("mark of another release replayed", "0.8.0", Box::new(|u, _| {
            let old = U4::release("0.8.1", &u.revoked);
            let m = U4::mark(&[&old.manifest_bytes[..], b" "].concat(), "0.8.1", "0.8.1");
            let sig = U4::sign(&m, &u.key);
            vec![(EMERGENCY_JSON, m), (EMERGENCY_SIG_JSON, sig)]
        })),
        ("mark for another version", "0.8.0", Box::new(|u, r| {
            let m = U4::mark(&r.manifest_bytes, "0.8.2", "0.8.1");
            let sig = U4::sign(&m, &u.key);
            vec![(EMERGENCY_JSON, m), (EMERGENCY_SIG_JSON, sig)]
        })),
        ("revoked key", "0.8.0", Box::new(move |u, r| {
            let m = good(r);
            let sig = U4::sign(&m, &u.revoked);
            vec![(EMERGENCY_JSON, m), (EMERGENCY_SIG_JSON, sig)]
        })),
        ("unknown key", "0.8.0", Box::new(move |_, r| {
            let m = good(r);
            let sig = U4::sign(&m, &KeyPair::generate());
            vec![(EMERGENCY_JSON, m), (EMERGENCY_SIG_JSON, sig)]
        })),
        ("damaged", "0.8.0", Box::new(|u, _| {
            let m = b"{".to_vec();
            let sig = U4::sign(&m, &u.key);
            vec![(EMERGENCY_JSON, m), (EMERGENCY_SIG_JSON, sig)]
        })),
        ("too large", "0.8.0", Box::new(move |u, r| {
            let m = [good(r), vec![b' '; 20_000]].concat();
            let sig = U4::sign(&m, &u.key);
            vec![(EMERGENCY_JSON, m), (EMERGENCY_SIG_JSON, sig)]
        })),
        ("another minor version", "0.7.1", Box::new(move |u, r| {
            let m = good(r);
            let sig = U4::sign(&m, &u.key);
            vec![(EMERGENCY_JSON, m), (EMERGENCY_SIG_JSON, sig)]
        })),
    ];
    for (n, (name, installed, files)) in cases.iter().enumerate() {
        let u = U4::new(&format!("u4-case-{n}"));
        let r = rel(&u);
        u.serve(&r, "0.8.1", &files(&u, &r));
        let host = u.host(installed);
        let st = host.updater().check(true, &CancelToken::none()).unwrap();
        assert!(st.available && st.error.is_none(), "{name}: {:?}", st.error);
        assert!(host.updater().offer(true).unwrap().urgent.is_none(), "{name}");
        let normal = Utc::now() + chrono::Duration::hours(1);
        assert_eq!(host.updater().auto_step(normal, 0, false, true, &CancelToken::none()), AutoStepOutcome::Downloaded, "{name}");
        assert_eq!(u.launched(), 0, "{name}");
        host.shutdown();
    }
}

#[test]
fn u4_a_repaired_version_is_not_urgent_again_and_an_old_release_never_downgrades() {
    let _why = br_testwhy::why!("U4 security cases verified 2026-12-25: with the repair installed a later release is a normal update, an old marked release does nothing, and the state file cannot make an update urgent");
    let u = U4::new("u4-old");
    u.serve_urgent("0.8.3", "0.8.1");
    let host = u.host("0.8.1");
    host.updater().check(true, &CancelToken::none()).unwrap();
    assert!(host.updater().offer(true).unwrap().urgent.is_none());

    u.serve_urgent("0.8.1", "0.8.1");
    let host2 = u.host("0.8.2");
    host2.updater().check(true, &CancelToken::none()).unwrap();
    assert!(host2.updater().offer(true).is_none());
    assert_eq!(u.step(&host2, 0, true, true), AutoStepOutcome::NoUpdate);
    assert_eq!(u.launched(), 0);

    let plain = U4::release("0.8.4", &u.key);
    u.serve(&plain, "0.8.4", &[]);
    host2.updater().check(true, &CancelToken::none()).unwrap();
    let state = br_contracts::DataPaths::updates_dir(&u.dir.path().join("home")).join("state.json");
    let mut v: serde_json::Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    v["latest"]["emergency"] = serde_json::from_slice(&U4::mark(&plain.manifest_bytes, "0.8.4", "0.8.4")).unwrap();
    fs::write(&state, v.to_string()).unwrap();
    let host3 = u.host("0.8.2");
    let offer = host3.updater().offer(true).unwrap();
    assert_eq!((offer.version.as_str(), offer.urgent), ("0.8.4", None));
    for h in [host, host2, host3] {
        h.shutdown();
    }
}

#[test]
fn u4_an_urgent_update_waits_for_running_work_and_a_restart_or_clock_change_keeps_it_urgent() {
    let _why = br_testwhy::why!("U4 (D-55 c) verified 2026-12-25: running work holds the install, not the download; after a restart the mark comes back with a new check although the last one is recent; a clock set back does not stop it; off means off");
    let u = U4::new("u4-waits");
    u.serve_urgent("0.8.1", "0.8.1");
    let host = u.host("0.8.0");
    assert_eq!(u.step(&host, 0, true, false), AutoStepOutcome::Disabled);
    assert_eq!(u.step(&host, 0, false, true), AutoStepOutcome::WaitsForWork);
    assert_eq!(u.step(&host, 1, false, true), AutoStepOutcome::WaitsForWork);
    assert_eq!(u.told.lock().unwrap().len(), 1, "told once");
    host.shutdown();
    drop(host);

    let host = u.host("0.8.0");
    assert!(host.updater().offer(true).unwrap().urgent.is_none(), "nothing unsigned is trusted after a start");
    assert_eq!(u.step(&host, -600, false, true), AutoStepOutcome::WaitsForWork);
    assert!(host.updater().offer(true).unwrap().urgent.is_some());
    assert_eq!(u.step(&host, -599, true, true), AutoStepOutcome::Applied);
    assert_eq!((u.launched(), u.told.lock().unwrap().len()), (1, 1));
    host.shutdown();
}

#[test]
fn u4_a_failed_urgent_update_waits_before_the_next_try_and_says_why() {
    let _why = br_testwhy::why!("U4 verified 2026-12-25: an urgent update that fails is tried again after 1 h, then 2 h, never in a loop, and the offer carries the reason for the banner");
    let u = U4::new("u4-fails");
    u.serve_urgent("0.8.1", "0.8.1");
    let exe = "/releases/download/v0.8.1/Setup.exe";
    u.server.set_file(exe, b"damaged on the way".to_vec());
    let host = u.host("0.8.0");
    let loads = || u.server.request_paths().iter().filter(|p| *p == exe).count();
    assert_eq!(u.step(&host, 0, true, true), AutoStepOutcome::Failed);
    let first = loads();
    assert!(host.updater().offer(true).unwrap().urgent.unwrap().error.is_some());
    assert_eq!(u.step(&host, 15, true, true), AutoStepOutcome::Deferred);
    assert_eq!(u.step(&host, 59, true, true), AutoStepOutcome::Deferred);
    assert_eq!(loads(), first);
    assert_eq!(u.step(&host, 61, true, true), AutoStepOutcome::Failed);
    assert_eq!(u.step(&host, 122, true, true), AutoStepOutcome::Deferred);
    u.server.set_file(exe, b"payload of 0.8.1".to_vec());
    assert_eq!(u.step(&host, 182, true, true), AutoStepOutcome::Applied);
    host.shutdown();
}

#[test]
fn u4_an_urgent_update_does_not_wait_for_an_unmetered_connection() {
    use br_agent::host::metered::Connection;
    let _why = br_testwhy::why!("U4 (D-55 b) verified 2026-12-25: a metered connection does not hold an urgent update");
    let u = U4::new("u4-metered");
    let host = u.host("0.8.0");
    host.updater().metered().set_probe_for_test(Arc::new(|| Connection::Metered), Duration::from_secs(30));
    u.serve(&U4::release("0.8.1", &u.key), "0.8.1", &[]);
    assert_eq!(host.updater().auto_step(Utc::now(), IDLE, false, true, &CancelToken::none()), AutoStepOutcome::Deferred);
    u.serve_urgent("0.8.1", "0.8.1");
    host.updater().check(true, &CancelToken::none()).unwrap();
    assert!(!host.updater().status(true).waits_for_unmetered);
    assert_eq!(u.step(&host, 60 * 24 * 365, true, true), AutoStepOutcome::Applied);
    host.shutdown();
}

struct HeldSetup(windows::Win32::Foundation::HANDLE);

impl HeldSetup {
    fn new(dir: &TempDir) -> Self {
        let name = br_contracts::PipeNames::setup_mutex_for(&dir.path().join("home"));
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 name that lives through the call.
        Self(unsafe { windows::Win32::System::Threading::CreateMutexW(None, false, windows::core::PCWSTR(wide.as_ptr())) }.unwrap())
    }
}

impl Drop for HeldSetup {
    fn drop(&mut self) {
        // SAFETY: the handle comes from CreateMutexW above and is closed once.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

fn update_state_of(dir: &TempDir) -> serde_json::Value {
    let path = DataPaths::updates_dir(&dir.path().join("home")).join("state.json");
    fs::read(path).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or_default()
}

#[test]
fn u4_a_setup_that_ends_without_a_result_is_a_failure_with_a_waiting_time() {
    let _why = br_testwhy::why!("U4 review 1: a Setup that died without a report (power cut, antivirus) left no trace, so every start of the agent installed again, 6 times in 55 minutes; the start is saved first, and the old version still running at the next start counts as a failure with the normal waiting time");
    for urgent in [true, false] {
        let u = U4::new("u4-no-report");
        if urgent {
            u.serve_urgent("0.8.1", "0.8.1");
        } else {
            u.serve(&U4::release("0.8.1", &u.key), "0.8.1", &[]);
        }
        let start_and_step = |minutes: i64| {
            let host = u.host("0.8.0");
            let out = if urgent {
                u.step(&host, minutes, true, true)
            } else {
                let now = Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap() + chrono::Duration::minutes(minutes);
                host.updater().auto_step(now, IDLE, false, true, &CancelToken::none())
            };
            let status = host.updater().status(true);
            host.shutdown();
            (out, status)
        };
        assert_eq!(start_and_step(0).0, AutoStepOutcome::Applied, "urgent {urgent}");
        assert_eq!(update_state_of(&u.dir)["installStarted"]["version"], "0.8.1");
        for minutes in [11, 22, 33, 44, 55] {
            let (out, status) = start_and_step(minutes);
            assert_eq!(out, AutoStepOutcome::Deferred, "urgent {urgent}, minute {minutes}");
            if minutes == 11 {
                assert!(status.error.unwrap().contains("ended before"));
            }
        }
        assert_eq!(u.launched(), 1, "urgent {urgent}");
        assert_eq!(start_and_step(72).0, AutoStepOutcome::Applied, "urgent {urgent}: tried again after an hour");
        assert_eq!(start_and_step(73).0, AutoStepOutcome::Deferred);
        assert_eq!(start_and_step(73 + 119).0, AutoStepOutcome::Deferred, "then after two hours");
        assert_eq!((u.launched(), update_state_of(&u.dir)["failedCount"].as_u64()), (2, Some(2)), "urgent {urgent}");
    }
}

#[test]
fn u4_a_setup_that_says_ok_and_changes_nothing_is_a_failure() {
    use std::os::windows::io::IntoRawHandle;
    let _why = br_testwhy::why!("U4 review 1: a Setup that ended with code 0 without changing the version went back to ready, so the next step 15 minutes later installed again; code 0 while the old version still runs counts as a failure, but not while another Setup process still works");
    let u = U4::new("u4-exit-0");
    u.serve_urgent("0.8.1", "0.8.1");
    let mut u = u;
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = runs.clone();
    u.hook = Arc::new(move |_, _| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let child = std::process::Command::new("cmd").args(["/c", "exit", "0"]).spawn()?;
        Ok(Some(windows::Win32::Foundation::HANDLE(child.into_raw_handle() as *mut _)))
    });
    let host = u.host("0.8.0");
    let base = Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap();
    let minutes_now = || Utc::now().signed_duration_since(base).num_minutes();
    let setup = HeldSetup::new(&u.dir);
    assert_eq!(u.step(&host, minutes_now(), true, true), AutoStepOutcome::Applied);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(host.updater().status(true).state, "applying", "Setup still works");
    assert!(update_state_of(&u.dir)["failedCount"].as_u64().unwrap_or(0) == 0);
    drop(setup);
    assert!(until(|| host.updater().status(true).state == "error", Duration::from_secs(10)));
    assert!(host.updater().status(true).error.unwrap().contains("did not change"));
    assert_eq!(u.step(&host, minutes_now() + 16, true, true), AutoStepOutcome::Deferred);
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(update_state_of(&u.dir)["installStarted"].is_null());
    host.shutdown();
}

#[test]
fn u4_a_running_setup_is_no_failure_and_a_finished_one_clears_its_start() {
    let _why = br_testwhy::why!("U4 review 1: the saved start of an installation must not count as a failure while Setup still runs, and a new version that starts clears it");
    let u = U4::new("u4-still-runs");
    u.serve_urgent("0.8.1", "0.8.1");
    let host = u.host("0.8.0");
    assert_eq!(u.step(&host, 0, true, true), AutoStepOutcome::Applied);
    host.shutdown();
    drop(host);

    let setup = HeldSetup::new(&u.dir);
    let host = u.host("0.8.0");
    host.updater().cleanup_on_start();
    assert_eq!(host.updater().status(true).state, "applying");
    assert_eq!(u.step(&host, 5, true, true), AutoStepOutcome::Deferred);
    assert!(host.update_apply().is_err());
    assert_eq!(update_state_of(&u.dir)["failedCount"], 0);
    host.shutdown();
    drop(host);
    drop(setup);

    let host = u.host("0.8.1");
    host.updater().cleanup_on_start();
    let state = update_state_of(&u.dir);
    assert!(state["installStarted"].is_null() && state["failedVersion"].is_null() && state["failedCount"] == 0, "{state}");
    assert!(host.updater().status(true).error.is_none());
    assert_eq!(u.launched(), 1);
    host.shutdown();
}

#[test]
fn u4_an_urgent_update_that_keeps_failing_says_so_once_and_then_waits_until_the_user_is_away() {
    let _why = br_testwhy::why!("U4 review 1: an urgent update that never succeeds closed the app again and again; after 3 failures the user is told once to install it himself, and from then on it waits for idle like a normal update");
    let u = U4::new("u4-gives-up");
    u.serve_urgent("0.8.1", "0.8.1");
    let shown = Mutex::new(Vec::new());
    let start = |minutes: i64| {
        let host = u.host("0.8.0");
        let out = u.step(&host, minutes, true, true);
        for full in [true, false, false] {
            host.update_told_tick_with(&|| full, &|title, body| {
                assert!(!full, "full screen");
                shown.lock().unwrap().push(format!("{title}: {body}"));
                true
            });
        }
        (host, out)
    };
    let mut at = 0;
    for hours in [1, 2, 4] {
        assert!(shown.lock().unwrap().is_empty(), "{hours}");
        let (host, out) = start(at);
        assert_eq!(out, AutoStepOutcome::Applied, "{hours}");
        host.shutdown();
        let (host, out) = start(at + 1);
        assert_eq!(out, AutoStepOutcome::Deferred, "{hours}");
        let offer = host.updater().offer(true).unwrap().urgent.unwrap();
        assert!(offer.error.unwrap().contains("ended before"), "the banner says why");
        host.shutdown();
        at += 1 + hours * 60 + 1;
    }
    let (host, out) = start(at);
    assert_eq!((out, u.launched()), (AutoStepOutcome::Deferred, 3), "the user is at the PC");
    let texts = shown.lock().unwrap().clone();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].starts_with("Urgent update not installed") && texts[0].contains("0.8.1") && texts[0].contains("yourself"));
    let away = Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap() + chrono::Duration::minutes(at + 15);
    assert_eq!(host.updater().auto_step(away, IDLE, false, true, &CancelToken::none()), AutoStepOutcome::Applied);
    host.shutdown();
}

#[test]
fn u4_an_urgent_update_stays_urgent_when_a_later_check_cannot_read_its_mark() {
    let _why = br_testwhy::why!("U4 review 7: a check that could not read emergency.json turned a known urgent update into a normal one; the mark that was verified before stays while version and update.json are the same and its key is still good");
    let u = U4::new("u4-remembers");
    u.serve_urgent("0.8.1", "0.8.1");
    let host = u.host("0.8.0");
    let is_urgent = || {
        host.updater().check(true, &CancelToken::none()).unwrap();
        host.updater().offer(true).unwrap().urgent.is_some()
    };
    assert!(is_urgent());
    u.serve(&U4::release("0.8.1", &u.key), "0.8.1", &[]);
    assert!(is_urgent(), "same update.json, the mark is gone");
    u.serve(&make_signed_release("0.8.1", "Setup.exe", b"other bytes".to_vec(), &u.key.priv_pem), "0.8.1", &[]);
    assert!(!is_urgent(), "another update.json");
    host.shutdown();
}

#[test]
fn u4_a_version_published_again_is_downloaded_again() {
    let _why = br_testwhy::why!("U4 review 9: 0.8.1 was downloaded, then published again with other files and an urgent mark, and the old files were installed as the urgent ones; the stored update.json is compared with the published one");
    let u = U4::new("u4-again");
    u.serve(&make_signed_release("0.8.1", "Setup.exe", b"first files".to_vec(), &u.key.priv_pem), "0.8.1", &[]);
    let host = u.host("0.8.0");
    host.update_check(&CancelToken::none()).unwrap();
    host.update_download(&mut |_| {}, &CancelToken::none()).unwrap();
    assert_eq!(host.updater().status(true).downloaded_version.as_deref(), Some("0.8.1"));
    u.serve_urgent("0.8.1", "0.8.1");
    host.updater().check(true, &CancelToken::none()).unwrap();
    assert_eq!(host.updater().status(true).downloaded_version, None);
    assert_eq!(u.step(&host, 0, true, true), AutoStepOutcome::Applied);
    let setup = u.launches.lock().unwrap()[0].0.clone();
    assert_eq!(fs::read(setup).unwrap(), b"payload of 0.8.1");
    host.shutdown();
}

#[test]
fn u4_the_notice_before_an_urgent_update_counts_only_when_it_was_shown() {
    let _why = br_testwhy::why!("U4 review 11: the notice before an urgent update was marked as told although the tray icon was not there yet, so the user never saw it");
    let u = U4::new("u4-not-shown");
    u.serve_urgent("0.8.1", "0.8.1");
    let host = u.host("0.8.0");
    u.is_shown.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(u.step(&host, 0, false, true), AutoStepOutcome::WaitsForWork);
    let before = u.told.lock().unwrap().len();
    u.is_shown.store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(u.step(&host, 1, false, true), AutoStepOutcome::WaitsForWork);
    assert_eq!(u.told.lock().unwrap().len(), before + 1, "shown now");
    assert_eq!(u.step(&host, 2, true, true), AutoStepOutcome::Applied);
    assert_eq!(u.told.lock().unwrap().len(), before + 1, "and only once");
    host.shutdown();
}

#[test]
fn u1_the_loading_time_of_new_models_is_saved_while_they_load() {
    let _why = br_testwhy::why!("U1 review 13: the time spent on new models was saved only when loading ended, so a PC that was switched off in the middle started with the full time again; it is saved every minute");
    let dir = TempDir::new("u1-save-time");
    let u = U1::new(&dir);
    let host = u.host(&dir, "0.7.1");
    u.server.set_slow("/m/weights.bin", 1, Duration::from_secs(2));
    let plan = u.plan("0.8.0");
    host.updater().set_model_hooks_for_test(Some(br_agent::host::ModelTestHooks {
        planner: Arc::new(move |_| Ok(Some(plan.clone()))),
        base_url: u.server.base_url(),
        time_limit: Duration::from_secs(5),
    }));
    let cts = CancelSource::new();
    thread::scope(|s| {
        s.spawn(|| {
            let saved = until(|| update_state_of(&dir)["modelsTryMs"].as_u64().unwrap_or(0) >= 500, Duration::from_secs(4));
            let is_loading = host.update_downloading_for_test();
            cts.cancel();
            assert!(saved && is_loading, "saved {saved}, loading {is_loading}");
        });
        host.update_download(&mut |_| {}, &cts.token()).unwrap();
    });
    host.shutdown();
}

#[test]
fn u4_only_the_user_can_install_while_the_start_cannot_be_saved() {
    let _why = br_testwhy::why!("U4 re-check 3: with a state.json that can't be written every installation was refused, also one the user started; his goes on with a warning, automatic and urgent ones wait, because without the saved start they could repeat without end");
    let u = U4::new("u4-no-state");
    u.serve_urgent("0.8.1", "0.8.1");
    let host = u.host("0.8.0");
    host.update_check(&CancelToken::none()).unwrap();
    host.update_download(&mut |_| {}, &CancelToken::none()).unwrap();
    let state = DataPaths::updates_dir(&u.dir.path().join("home")).join("state.json");
    fs::remove_file(&state).unwrap();
    fs::create_dir_all(state.join("blocked")).unwrap();
    assert_eq!(u.step(&host, 0, true, true), AutoStepOutcome::Failed);
    let away = Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap();
    assert!(host.updater().apply_at(away, true).unwrap_err().to_string().contains("could not be saved"));
    assert_eq!(u.launched(), 0);
    assert_eq!(host.update_apply().unwrap().state, "applying");
    assert_eq!(u.launched(), 1);
    host.shutdown();
}

#[test]
fn u4_a_late_report_of_a_counted_start_is_no_second_failure() {
    let _why = br_testwhy::why!("U4 re-check 4: a Setup report that came after its start was counted as ended without a result counted as a second failure; it only brings its better error text, and the next start counts again");
    for restart in [false, true] {
        let u = U4::new("u4-late-report");
        u.serve_urgent("0.8.1", "0.8.1");
        let host = u.host("0.8.0");
        assert_eq!(u.step(&host, 0, true, true), AutoStepOutcome::Applied);
        host.shutdown();
        let mut host = u.host("0.8.0");
        assert_eq!(u.step(&host, 1, true, true), AutoStepOutcome::Deferred);
        let report = |utc: &str| {
            let json = serde_json::json!({"version": "0.8.1", "exitCode": 5, "utc": utc});
            fs::write(DataPaths::updates_dir(&u.dir.path().join("home")).join("last-install.json"), json.to_string()).unwrap();
        };
        report("2026-12-25T12:01:30Z");
        if restart {
            host.shutdown();
            host = u.host("0.8.0");
        }
        assert_eq!(u.step(&host, 2, true, true), AutoStepOutcome::Deferred);
        assert_eq!(update_state_of(&u.dir)["failedCount"], 1, "restart {restart}");
        assert!(host.updater().status(true).error.unwrap().contains("setup exit code 5"), "restart {restart}");
        assert_eq!(u.step(&host, 62, true, true), AutoStepOutcome::Applied);
        host.shutdown();
        report("2026-12-25T13:03:00Z");
        let host = u.host("0.8.0");
        assert_eq!(update_state_of(&u.dir)["failedCount"], 2, "restart {restart}");
        host.shutdown();
    }
}

struct NoEmbedder;
impl br_core::QueryEmbedder for NoEmbedder {
    fn embed_query(&self, _: &str, _: &CancelToken) -> Result<Vec<f32>, br_core::EmbedError> {
        Err(br_core::EmbedError::Failed("unused".to_string()))
    }
}

struct NoThumbs;
impl br_core::Thumbnailer for NoThumbs {
    fn get_thumb(&self, _: &str, _: i32, _: &CancelToken) -> Option<br_contracts::ThumbData> {
        None
    }
    fn clear_cache(&self) {}
}

#[test]
fn u4_a_setup_that_hangs_gives_the_work_back_and_can_not_cut_it_off_later() {
    let _why = br_testwhy::why!("U4 re-check 2: a Setup that hung kept saving, export, backup and delete refused without an end; after 10 minutes they work again. While such work runs the agent owns the mutex Setup needs to close BetterRecall, so Setup gives up instead, and once Setup has it no new work starts");
    let u = U4::new("u4-hangs");
    u.serve_urgent("0.8.1", "0.8.1");
    let (home, install_dir) = (u.dir.path().join("home"), u.dir.path().join("install"));
    fs::create_dir_all(&install_dir).unwrap();
    let core = br_core::CoreHost::create_with_hello_probe(
        br_contracts::CoreHostOptions { home: home.clone(), install_dir: install_dir.clone() },
        false,
    );
    let options = br_agent::host::AgentOptions { install_dir, home: home.clone(), autostart: false };
    let host = br_agent::host::AgentHost::new(core.clone(), options);
    host.set_update_test_config(Some(UpdateTestConfig { launcher: Some(u.hook.clone()), ..k3_config(&u.server, &u.root, "0.8.0", None) }));
    let id = std::process::id();
    core.set_pipe_name_override(Some(Arc::new(move |kind, _| format!("br-test-hang-{kind:?}-{id}"))));
    core.start_pipes(host.clone(), Arc::new(NoEmbedder), Arc::new(NoThumbs));
    let mutex_taken = || br_agent::setup_running(&home);

    assert_eq!(u.step(&host, 0, true, true), AutoStepOutcome::Applied);
    core.hold_work(true);
    host.urgent_tick();
    assert!(core.enter_work().is_err(), "Setup just started");
    {
        let _closing = HeldSetup::new(&u.dir);
        host.late_setup_tick(Duration::ZERO);
        assert!(core.is_work_held(), "Setup closes BetterRecall now");
    }
    host.late_setup_tick(Duration::ZERO);
    assert!(!core.is_work_held() && !mutex_taken());

    let work = core.enter_work().unwrap().expect("behind the fence");
    host.late_setup_tick(Duration::ZERO);
    assert!(mutex_taken(), "Setup can't close BetterRecall while work starts");
    drop(work);
    host.late_setup_tick(Duration::ZERO);
    assert!(!mutex_taken(), "a slow Setup may still finish");

    let closing = HeldSetup::new(&u.dir);
    assert!(core.enter_work().is_err(), "Setup was first");
    drop(closing);
    assert!(core.enter_work().is_ok());
    assert!(host.update_apply().is_err(), "no second Setup");
    assert_eq!((u.launched(), host.updater().status(true).state.as_str()), (1, "applying"));
    host.shutdown();
    core.shutdown();
}

#[test]
fn a_version_that_was_put_back_is_told_once_and_only_the_user_installs_it_again() {
    let _why = br_testwhy::why!("0.8.0 way back, verified 2026-12-28: without its own record the version that Setup had just taken away again was installed by itself each night; the user is told once, may still install it, and a newer version comes by itself");
    let u = U4::new("way-back-told");
    u.serve(&U4::release("0.8.1", &u.key), "0.8.1", &[]);
    let auto = |host: &br_agent::host::AgentHost, days: i64| {
        host.updater().auto_step(Utc::now() + chrono::Duration::days(days), IDLE, false, true, &CancelToken::none())
    };
    let host = u.host("0.8.0");
    assert_eq!(auto(&host, 0), AutoStepOutcome::Applied);
    host.shutdown();
    drop(host);
    let report = serde_json::json!({ "version": "0.8.1", "exitCode": 13, "utc": Utc::now().to_rfc3339() });
    let updates = DataPaths::updates_dir(&u.dir.path().join("home"));
    fs::write(updates.join("last-install.json"), report.to_string()).unwrap();

    let shown = Mutex::new(Vec::new());
    for _ in 0..2 {
        let host = u.host("0.8.0");
        for _ in 0..70 {
            host.update_told_tick_with(&|| false, &|title, body| {
                shown.lock().unwrap().push(format!("{title}: {body}"));
                true
            });
        }
        assert_eq!(update_state_of(&u.dir)["putBackVersion"], "0.8.1");
        for days in [1, 3, 30] {
            assert_eq!(auto(&host, days), AutoStepOutcome::Deferred, "{days}");
        }
        host.shutdown();
    }
    let shown = shown.into_inner().unwrap();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(shown[0].starts_with("Update failed: BetterRecall 0.8.1 did not start, so 0.8.0"), "{shown:?}");
    assert!(shown[0].contains("was put back") && !shown[0].contains("It is recording again"), "nothing records here: {shown:?}");
    assert_eq!(u.launched(), 1);

    let host = u.host("0.8.0");
    host.update_apply().expect("the user may try it again");
    assert_eq!(u.launched(), 2);
    host.shutdown();
    drop(host);
    fs::write(updates.join("last-install.json"), report.to_string().replace("202", "203")).unwrap();
    u.serve(&U4::release("0.8.2", &u.key), "0.8.2", &[]);
    let host = u.host("0.8.0");
    assert_eq!(auto(&host, 60), AutoStepOutcome::Applied);
    assert_eq!(u.launched(), 3);
    host.shutdown();
}

#[test]
fn the_kept_old_version_is_given_up_once_the_new_one_runs_steadily() {
    let _why = br_testwhy::why!("0.8.0 way back, verified 2026-12-28: a Setup killed during its start check left the record of the old folder, so a later stop could bring an old version back over one that had run for weeks");
    let u = U4::new("way-back-steady");
    let host = u.host("0.8.1");
    let record = DataPaths::updates_dir(&u.dir.path().join("home")).join("kept-program.json");
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    fs::write(&record, "{}").unwrap();
    host.updater().note_steady(Duration::from_secs(60));
    assert!(record.is_file(), "too early");
    host.updater().note_steady(Duration::ZERO);
    assert!(!record.exists());
    host.shutdown();
}
