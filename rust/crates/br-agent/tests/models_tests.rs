// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Integration tests for `AgentHost` `models_list` and `models_download` (stage I4)
//! against a local loopback HTTP server.

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{DataPaths, ModelsProgress};
use br_core::{AgentControl, AgentError, CancelSource, CancelToken, CommandProcessor};
use br_fetch::{Catalog, CatalogFile, Component};
use br_integrity::{UPDATE_JSON, UPDATE_SIG_JSON, UpdateManifest, sign_update_manifest};
use br_trust::testkit::{KeyPair, TestChain};

use br_agent::host::UpdateTestConfig;
use common::{LocalHttpServer, TempDir, cancel_after, make_test_host, sha256_hex, until};

fn catalog_file(path: &str, data: &[u8]) -> CatalogFile {
    CatalogFile {
        path: path.to_string(),
        size: data.len() as u64,
        sha256: sha256_hex(data),
        backend: None,
    }
}

fn make_test_catalog(base_url: &str, components: Vec<Component>) -> Catalog {
    let rev = "0123456789abcdef0123456789abcdef01234567";
    let cat = Catalog {
        repo: "test/models".to_string(),
        revision: rev.to_string(),
        base_url: format!("https://huggingface.co/test/models/resolve/{rev}/"),
        components,
    };
    cat.validate().expect("test catalog must validate");
    cat.with_base_url_for_test(base_url)
}

#[test]
fn models_list_reports_missing_partial_and_complete_on_test_home() {
    let _why = br_testwhy::why!("I4 (0f66959, 0734de4, 52f412e): models_list must report missing, partial, and complete component states and current display titles (BetterRecall OCR, BetterRecall NER 1.0, Silero VAD)");
    let dir = TempDir::new("models-list");
    let host = make_test_host(&dir);

    let m_a = br#"{"id":"ocr"}"#.to_vec();
    let w_b = b"partial-weights".to_vec();
    let m_b = br#"{"id":"ner"}"#.to_vec();
    let m_c = br#"{"id":"silero-vad"}"#.to_vec();

    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            Component {
                id: "ocr".to_string(),
                sets: vec!["full".to_string(), "minimal".to_string()],
                bytes: m_a.len() as u64,
                files: vec![catalog_file("manifest.json", &m_a)],
            },
            Component {
                id: "ner".to_string(),
                sets: vec!["full".to_string(), "minimal".to_string()],
                bytes: (w_b.len() + m_b.len()) as u64,
                files: vec![
                    catalog_file("weights.bin", &w_b),
                    catalog_file("manifest.json", &m_b),
                ],
            },
            Component {
                id: "silero-vad".to_string(),
                sets: vec!["full".to_string()],
                bytes: m_c.len() as u64,
                files: vec![catalog_file("manifest.json", &m_c)],
            },
        ],
    );
    host.set_catalog_for_test(Some(catalog));

    let models_dir = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    fs::create_dir_all(models_dir.join("ner")).unwrap();
    fs::write(models_dir.join("ner").join("weights.bin"), &w_b).unwrap();
    fs::create_dir_all(models_dir.join("silero-vad")).unwrap();
    fs::write(models_dir.join("silero-vad").join("manifest.json"), &m_c).unwrap();

    let list = host.models_list().expect("models_list ok");
    assert_eq!(list.repo, "test/models");
    assert_eq!(list.revision, "0123456789abcdef0123456789abcdef01234567");
    assert!(!list.downloading);
    assert!(list.free_bytes > 0);
    assert_eq!(list.components.len(), 3);

    assert_eq!(list.components[0].id, "ocr");
    assert_eq!(list.components[0].title, "BetterRecall OCR");
    assert_eq!(list.components[0].state, "missing");

    assert_eq!(list.components[1].id, "ner");
    assert_eq!(list.components[1].title, "BetterRecall NER 1.0");
    assert_eq!(list.components[1].state, "partial");

    assert_eq!(list.components[2].id, "silero-vad");
    assert_eq!(list.components[2].title, "Silero VAD");
    assert_eq!(list.components[2].state, "complete");

    host.shutdown();
}

#[test]
fn models_download_writes_manifest_last_and_restarts_worker_only_when_fetched() {
    let _why = br_testwhy::why!("I4 (0f66959): models_download writes manifest.json last for atomic completion, restarts the worker only when files were fetched, rejects unknown targets, and emits cancelled (agents.md 3.2)");
    let dir = TempDir::new("models-dl");
    let host = make_test_host(&dir);

    let weights = vec![0xABu8; 4096];
    let manifest = br#"{"id":"silero-vad","version":1}"#.to_vec();

    let mut files = HashMap::new();
    files.insert("/silero-vad/silero_vad.onnx".to_string(), weights.clone());
    files.insert("/silero-vad/manifest.json".to_string(), manifest.clone());
    let server = LocalHttpServer::start(files);

    let catalog = make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "silero-vad".to_string(),
            sets: vec!["full".to_string()],
            bytes: (weights.len() + manifest.len()) as u64,
            files: vec![
                catalog_file("manifest.json", &manifest),
                catalog_file("silero_vad.onnx", &weights),
            ],
        }],
    );
    host.set_catalog_for_test(Some(catalog));

    let restarts = Arc::new(AtomicUsize::new(0));
    let restarts_cb = restarts.clone();
    host.set_on_worker_restart_for_test(Some(Arc::new(move |why| {
        assert_eq!(why, "models");
        restarts_cb.fetch_add(1, Ordering::AcqRel);
    })));

    let mut events: Vec<ModelsProgress> = Vec::new();
    host.models_download("silero-vad", &mut |p| events.push(p), &CancelToken::none())
        .expect("first download ok");

    assert_eq!(events.first().map(|e| e.phase.as_str()), Some("checking"));
    assert_eq!(events.last().map(|e| e.phase.as_str()), Some("done"));
    assert_eq!(restarts.load(Ordering::Acquire), 1);

    let reqs = server.request_paths();
    assert_eq!(
        reqs,
        vec![
            "/silero-vad/silero_vad.onnx".to_string(),
            "/silero-vad/manifest.json".to_string(),
        ]
    );

    let models_dir = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    assert_eq!(
        fs::read(models_dir.join("silero-vad").join("silero_vad.onnx")).unwrap(),
        weights
    );
    assert_eq!(
        fs::read(models_dir.join("silero-vad").join("manifest.json")).unwrap(),
        manifest
    );

    let mut events2: Vec<ModelsProgress> = Vec::new();
    host.models_download("silero-vad", &mut |p| events2.push(p), &CancelToken::none())
        .expect("second download ok");
    assert_eq!(events2.last().map(|e| e.phase.as_str()), Some("done"));
    assert_eq!(restarts.load(Ordering::Acquire), 1);

    let err = host
        .models_download("nonexistent", &mut |_| {}, &CancelToken::none())
        .unwrap_err();
    match err {
        AgentError::InvalidOperation(msg) => assert_eq!(msg, CommandProcessor::USAGE_MODELS),
        other => panic!("expected InvalidOperation usage error, got {other:?}"),
    }

    let cts = CancelSource::new();
    cts.cancel();
    let mut events3: Vec<ModelsProgress> = Vec::new();
    host.models_download("silero-vad", &mut |p| events3.push(p), &cts.token())
        .expect("cancelled download returns ok after emitting cancelled");
    assert_eq!(events3.last().map(|e| e.phase.as_str()), Some("cancelled"));
    assert_eq!(restarts.load(Ordering::Acquire), 1);

    host.shutdown();
}

#[test]
fn models_download_rejects_concurrent_download_with_busy_error() {
    let _why = br_testwhy::why!("B-5 (77a1eb7, 72e35b1): concurrent models_download must fail with ERR_MODELS_BUSY before touching models-used.json or selection state (agents.md 5)");
    let dir = TempDir::new("models-busy");
    let host = make_test_host(&dir);

    let weights = vec![0xCDu8; 8192];
    let manifest = br#"{"id":"silero-vad","version":1}"#.to_vec();
    let mut files = HashMap::new();
    files.insert("/silero-vad/silero_vad.onnx".to_string(), weights.clone());
    files.insert("/silero-vad/manifest.json".to_string(), manifest.clone());
    let server = LocalHttpServer::start(files);
    server.set_slow("/silero-vad/silero_vad.onnx", 512, Duration::from_millis(2000));

    let catalog = make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "silero-vad".to_string(),
            sets: vec!["full".to_string()],
            bytes: (weights.len() + manifest.len()) as u64,
            files: vec![
                catalog_file("manifest.json", &manifest),
                catalog_file("silero_vad.onnx", &weights),
            ],
        }],
    );
    host.set_catalog_for_test(Some(catalog));

    let cts = CancelSource::new();
    let tok = cts.token();
    let host_bg = host.clone();
    let first = thread::spawn(move || {
        let mut events = Vec::new();
        let res = host_bg.models_download("silero-vad", &mut |p| events.push(p), &tok);
        (res, events)
    });

    assert!(
        until(
            || server
                .request_paths()
                .iter()
                .any(|p| p == "/silero-vad/silero_vad.onnx"),
            Duration::from_secs(5),
        ),
        "first model download never started fetching"
    );
    assert!(host.is_busy_for_auto_update());

    let used_path = DataPaths::models_used(&dir.path().join("home"));
    let mut used = br_contracts::ModelFileList::default();
    used.add("silero-vad", &["silero_vad.onnx"]);
    used.save(&used_path).unwrap();
    let err = host
        .models_download("silero-vad", &mut |_| {}, &CancelToken::none())
        .expect_err("concurrent models_download must fail");
    match err {
        AgentError::InvalidOperation(msg) => assert_eq!(msg, CommandProcessor::ERR_MODELS_BUSY),
        other => panic!("expected InvalidOperation ERR_MODELS_BUSY, got {other:?}"),
    }
    assert!(
        br_contracts::ModelFileList::load(&used_path)
            .components
            .contains_key("silero-vad"),
        "a refused download must not touch models-used.json"
    );

    cts.cancel();
    let (res, events) = first.join().unwrap();
    res.expect("cancelled download returns Ok");
    assert_eq!(events.last().map(|e| e.phase.as_str()), Some("cancelled"));
    assert!(!host.is_busy_for_auto_update());

    host.shutdown();
}

#[test]
fn models_download_refuses_while_update_download_is_running() {
    let _why = br_testwhy::why!("documented: 77a1eb7 models_download must refuse with ERR_UPDATE_RUNNING_FOR_MODELS while an app update download is in progress (agents.md 3.2)");
    let dir = TempDir::new("models-vs-upd");
    let host = make_test_host(&dir);

    let kp = KeyPair::generate();
    let priv_pem = kp.priv_pem.clone();
    let chain = TestChain::new(&[(&kp, "Jane Doe (@jdoe)")], "2099-01-01T00:00:00Z");
    let (t, s) = chain.files(1);
    let pub_pem = br_integrity::TrustRoot::new(t.to_vec(), s.to_vec());

    let payload = vec![0x5Au8; 16384];
    let manifest = UpdateManifest {
        format: br_integrity::MANIFEST_FORMAT,
        version: "0.3.0".to_string(),
        installer: "Setup.exe".to_string(),
        size: payload.len() as u64,
        sha256: sha256_hex(&payload),
    };
    let (manifest_bytes, sig) = sign_update_manifest(&manifest, &priv_pem).unwrap();

    let server = LocalHttpServer::start(HashMap::new());
    let json_path = format!("/releases/download/v0.3.0/{UPDATE_JSON}");
    let sig_path = format!("/releases/download/v0.3.0/{UPDATE_SIG_JSON}");
    let exe_path = "/releases/download/v0.3.0/Setup.exe";
    server.set_file(&json_path, manifest_bytes.clone());
    server.set_file(&sig_path, sig.to_vec());
    server.set_file(exe_path, payload.clone());
    server.set_slow(exe_path, 512, Duration::from_millis(2000));

    let feed = vec![serde_json::json!({
        "tag_name": "v0.3.0",
        "draft": false,
        "prerelease": false,
        "html_url": format!("{}tag/v0.3.0", server.release_prefix()),
        "published_at": "2026-11-22T10:00:00Z",
        "assets": [
            { "name": UPDATE_JSON, "size": manifest_bytes.len(), "browser_download_url": server.asset_url(&json_path) },
            { "name": UPDATE_SIG_JSON, "size": sig.len(), "browser_download_url": server.asset_url(&sig_path) },
            { "name": "Setup.exe", "size": payload.len(), "browser_download_url": server.asset_url(exe_path) },
        ],
    })];
    server.set_file("/releases", serde_json::to_vec(&feed).unwrap());

    host.set_update_test_config(Some(UpdateTestConfig {
        feed_url: server.feed_url(),
        allowed_prefix: server.release_prefix(),
        trust_root: Some(pub_pem),
        current_version: Some("0.3.0-dev".to_string()),
        fast_retries: true,
        launcher: None,
        now_override: None,
    }));
    host.set_catalog_for_test(Some(make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "silero-vad".to_string(),
            sets: vec!["full".to_string()],
            bytes: 1,
            files: vec![catalog_file("manifest.json", b"{}")],
        }],
    )));

    let cts = CancelSource::new();
    let tok = cts.token();
    let host_bg = host.clone();
    let upd = thread::spawn(move || host_bg.update_download(&mut |_| {}, &tok));

    assert!(
        until(
            || server.request_paths().iter().any(|p| p == exe_path),
            Duration::from_secs(5),
        ),
        "update download never started fetching installer"
    );

    let err = host
        .models_download("silero-vad", &mut |_| {}, &cancel_after(Duration::from_secs(30)).token())
        .expect_err("models_download must refuse while update download runs");
    match err {
        AgentError::InvalidOperation(msg) => {
            assert_eq!(msg, CommandProcessor::ERR_UPDATE_RUNNING_FOR_MODELS);
        }
        other => panic!("expected InvalidOperation ERR_UPDATE_RUNNING_FOR_MODELS, got {other:?}"),
    }

    cts.cancel();
    upd.join().unwrap().expect("cancelled update returns Ok");
    host.shutdown();
}

#[test]
fn f2_ui_bytes_count_only_incomplete_components() {
    let _why = br_testwhy::why!("F2 (8bfca25): models_list minimal_bytes and full_bytes included already-installed components; totals must sum only incomplete components (agents.md 5)");
    let dir = TempDir::new("f2-ui-bytes");
    let host = make_test_host(&dir);

    let m_a = br#"{"id":"ocr"}"#.to_vec();
    let m_b = br#"{"id":"ner"}"#.to_vec();
    let m_c = br#"{"id":"silero-vad"}"#.to_vec();

    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            Component {
                id: "ocr".to_string(),
                sets: vec!["minimal".to_string(), "full".to_string()],
                bytes: 100,
                files: vec![catalog_file("manifest.json", &m_a)],
            },
            Component {
                id: "ner".to_string(),
                sets: vec!["minimal".to_string(), "full".to_string()],
                bytes: 200,
                files: vec![catalog_file("manifest.json", &m_b)],
            },
            Component {
                id: "silero-vad".to_string(),
                sets: vec!["full".to_string()],
                bytes: 400,
                files: vec![catalog_file("manifest.json", &m_c)],
            },
        ],
    );
    host.set_catalog_for_test(Some(catalog));

    let models_dir = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    fs::create_dir_all(models_dir.join("ocr")).unwrap();
    fs::write(models_dir.join("ocr").join("manifest.json"), &m_a).unwrap();

    let list = host.models_list().expect("models_list ok");
    assert_eq!(list.minimal_bytes, 200);
    assert_eq!(list.full_bytes, 600);

    host.shutdown();
}

#[test]
fn left_out_model_is_not_needed_and_installed_sets_have_nothing_left() {
    let _why = br_testwhy::why!("cc7929c: excluded components showed as missing and produced 0.0 MB set buttons; excluded models must report NOT_NEEDED with 0 remaining set bytes (agents.md 5)");
    let dir = TempDir::new("not-needed");
    let host = make_test_host(&dir);

    let m_a = br#"{"id":"ocr"}"#.to_vec();
    let m_s = br#"{"id":"siglip2-base"}"#.to_vec();
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            Component {
                id: "ocr".to_string(),
                sets: vec!["minimal".to_string(), "full".to_string()],
                bytes: 100,
                files: vec![catalog_file("manifest.json", &m_a)],
            },
            Component {
                id: "siglip2-base".to_string(),
                sets: vec!["full".to_string()],
                bytes: 400,
                files: vec![catalog_file("manifest.json", &m_s)],
            },
        ],
    );
    host.set_catalog_for_test(Some(catalog));

    let models_dir = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    fs::create_dir_all(models_dir.join("ocr")).unwrap();
    fs::write(models_dir.join("ocr").join("manifest.json"), &m_a).unwrap();
    let mut sel = br_fetch::Selection::default();
    sel.exclude("siglip2-base", None);
    sel.save(&models_dir).unwrap();

    let list = host.models_list().expect("models_list ok");
    assert_eq!(list.full_bytes, 0);
    assert_eq!(list.minimal_bytes, 0);
    let siglip = list
        .components
        .iter()
        .find(|c| c.id == "siglip2-base")
        .unwrap();
    assert_eq!(siglip.state, br_agent::host::models::NOT_NEEDED);
    assert_eq!(siglip.bytes, 400);
    let ocr = list.components.iter().find(|c| c.id == "ocr").unwrap();
    assert_eq!(ocr.state, "complete");

    host.shutdown();
}

#[test]
fn c7_models_download_rechecks_update_downloading_and_clears_flag() {
    let _why = br_testwhy::why!("C7 (8bfca25): download_models raced with update download and left models_downloading stuck true; it must recheck update_downloading_flag and clear its own flag on refusal (agents.md 5)");
    let dir = TempDir::new("c7-models");
    let downloading_flag = std::sync::atomic::AtomicBool::new(false);
    let update_flag = std::sync::atomic::AtomicBool::new(true);

    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![Component {
            id: "silero-vad".to_string(),
            sets: vec!["full".to_string()],
            bytes: 10,
            files: vec![catalog_file("manifest.json", b"{}")],
        }],
    );

    let ctx = br_agent::host::DownloadContext {
        models_dir: dir.path(),
        catalog: &catalog,
        fast_retries: true,
        downloading_flag: &downloading_flag,
        update_downloading_flag: Some(&update_flag),
        update_applying: None,
        needed: None,
        audio: &[],
        worker: None,
    };

    let err = match br_agent::host::download_models(
        &ctx,
        "silero-vad",
        &mut |_| {},
        &CancelToken::none(),
        || {},
    ) {
        Err(e) => e,
        Ok(()) => panic!("must refuse when update is downloading"),
    };

    match err {
        AgentError::InvalidOperation(msg) => {
            assert_eq!(msg, CommandProcessor::ERR_UPDATE_RUNNING_FOR_MODELS);
        }
        other => panic!("expected InvalidOperation ERR_UPDATE_RUNNING_FOR_MODELS, got {other:?}"),
    }
    assert!(
        !downloading_flag.load(Ordering::Acquire),
        "models_downloading must be cleared when refused due to update download"
    );
}

#[test]
fn models_download_refused_while_update_applies_s2_9p3() {
    let _why = br_testwhy::why!("S2-9p3 (8d46ade): download_models must refuse with ERR_UPDATE_APPLYING_FOR_MODELS and clear models_downloading while an app update is applying (agents.md 5)");
    let dir = TempDir::new("s2-9p3-models");
    let downloading_flag = std::sync::atomic::AtomicBool::new(false);
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![Component {
            id: "silero-vad".to_string(),
            sets: vec!["full".to_string()],
            bytes: 10,
            files: vec![catalog_file("manifest.json", b"{}")],
        }],
    );
    let applying = || true;
    let ctx = br_agent::host::DownloadContext {
        models_dir: dir.path(),
        catalog: &catalog,
        fast_retries: true,
        downloading_flag: &downloading_flag,
        update_downloading_flag: None,
        update_applying: Some(&applying),
        needed: None,
        audio: &[],
        worker: None,
    };
    let res = br_agent::host::download_models(
        &ctx,
        "silero-vad",
        &mut |_| {},
        &CancelToken::none(),
        || {},
    );
    match res {
        Err(AgentError::InvalidOperation(msg)) => {
            assert_eq!(msg, CommandProcessor::ERR_UPDATE_APPLYING_FOR_MODELS);
        }
        other => panic!("expected ERR_UPDATE_APPLYING_FOR_MODELS, got {other:?}"),
    }
    assert!(!downloading_flag.load(Ordering::Acquire));
}

#[test]
fn models_download_restarts_worker_after_partial_failure_s2_10() {
    let _why = br_testwhy::why!("S2-10 (13f64ff): when a multi-component download finishes one component and fails on a later one, the worker must still restart so completed models load (agents.md 5)");
    let dir = TempDir::new("s2-10-models");
    let host = make_test_host(&dir);

    let vad_weights = vec![0x11u8; 512];
    let vad_manifest = br#"{"id":"silero-vad","version":1}"#.to_vec();
    let ocr_weights = vec![0x22u8; 512];
    let ocr_manifest = br#"{"id":"ocr","version":1}"#.to_vec();

    let mut files = HashMap::new();
    files.insert("/silero-vad/silero_vad.onnx".to_string(), vad_weights.clone());
    files.insert("/silero-vad/manifest.json".to_string(), vad_manifest.clone());
    let server = LocalHttpServer::start(files);

    let catalog = make_test_catalog(
        &server.base_url(),
        vec![
            Component {
                id: "silero-vad".to_string(),
                sets: vec!["full".to_string()],
                bytes: (vad_weights.len() + vad_manifest.len()) as u64,
                files: vec![
                    catalog_file("manifest.json", &vad_manifest),
                    catalog_file("silero_vad.onnx", &vad_weights),
                ],
            },
            Component {
                id: "ocr".to_string(),
                sets: vec!["full".to_string()],
                bytes: (ocr_weights.len() + ocr_manifest.len()) as u64,
                files: vec![
                    catalog_file("manifest.json", &ocr_manifest),
                    catalog_file("ocr.onnx", &ocr_weights),
                ],
            },
        ],
    );
    host.set_catalog_for_test(Some(catalog));

    let restarts = Arc::new(AtomicUsize::new(0));
    let restarts_cb = restarts.clone();
    host.set_on_worker_restart_for_test(Some(Arc::new(move |why| {
        assert_eq!(why, "models");
        restarts_cb.fetch_add(1, Ordering::AcqRel);
    })));

    let mut events: Vec<ModelsProgress> = Vec::new();
    host.models_download("full", &mut |p| events.push(p), &CancelToken::none())
        .expect("partial failure emits failed phase and returns Ok");

    assert_eq!(events.last().map(|e| e.phase.as_str()), Some("failed"));
    assert_eq!(
        1,
        restarts.load(Ordering::Acquire),
        "already-completed component must still trigger worker restart on later failure"
    );

    host.shutdown();
}

#[test]
fn edition_switch_keeps_one_embedder_until_the_other_is_complete() {
    let _why = br_testwhy::why!("4dbc43e: stale_components must keep the previous edition's embedder on disk until the target edition's embedder is fully installed (agents.md 3.2)");
    use br_agent::host::models::stale_components;
    use br_contracts::Edition;
    let dir = TempDir::new("edition-stale");
    let m = |id: &str| format!(r#"{{"id":"{id}"}}"#).into_bytes();
    let comp = |id: &str, sets: &[&str]| Component {
        id: id.to_string(),
        sets: sets.iter().map(|s| s.to_string()).collect(),
        bytes: 1,
        files: vec![catalog_file("manifest.json", &m(id))],
    };
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            comp("embeddinggemma-2", &["full", "minimal"]),
            comp("ocr", &["full", "minimal", "lite"]),
            comp("whisper-large-v3-turbo", &["full"]),
            comp("embeddinggemma-2-lite", &["lite"]),
        ],
    );
    let models = dir.path().join("models");
    let install = |id: &str| {
        fs::create_dir_all(models.join(id)).unwrap();
        fs::write(models.join(id).join("manifest.json"), m(id)).unwrap();
    };
    install("embeddinggemma-2");
    install("ocr");
    install("whisper-large-v3-turbo");
    assert!(stale_components(&models, &catalog, Edition::Lite).is_empty());
    assert!(stale_components(&models, &catalog, Edition::Full).is_empty());
    install("embeddinggemma-2-lite");
    assert_eq!(
        vec!["embeddinggemma-2".to_string(), "whisper-large-v3-turbo".to_string()],
        stale_components(&models, &catalog, Edition::Lite)
    );
    assert_eq!(
        vec!["embeddinggemma-2-lite".to_string()],
        stale_components(&models, &catalog, Edition::Full)
    );
    fs::remove_dir_all(models.join("embeddinggemma-2")).unwrap();
    assert!(stale_components(&models, &catalog, Edition::Full).is_empty(), "Full embedder not in yet");
}

#[test]
fn edition_switch_in_settings_file_queues_lite_download() {
    let _why = br_testwhy::why!("S8 (7099325): switching inference.edition marks edition_set_pending until the target embedder is installed, then marks the other edition's components stale (agents.md 5)");
    use br_agent::host::models::{edition_set_pending, stale_components};
    use br_contracts::Edition;
    let dir = TempDir::new("edition-pending");
    let m = |id: &str| format!(r#"{{"id":"{id}"}}"#).into_bytes();
    let comp = |id: &str, sets: &[&str]| Component {
        id: id.to_string(),
        sets: sets.iter().map(|s| s.to_string()).collect(),
        bytes: 1,
        files: vec![catalog_file("manifest.json", &m(id))],
    };
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            comp("embeddinggemma-2", &["full", "minimal"]),
            comp("ocr", &["full", "minimal", "lite"]),
            comp("siglip2-base", &["full"]),
            comp("embeddinggemma-2-lite", &["lite"]),
        ],
    );
    let models = dir.path().join("models");
    let install = |id: &str| {
        fs::create_dir_all(models.join(id)).unwrap();
        fs::write(models.join(id).join("manifest.json"), m(id)).unwrap();
    };
    assert!(!edition_set_pending(&models, &catalog, Edition::Lite));
    install("embeddinggemma-2");
    install("ocr");
    install("siglip2-base");
    assert!(edition_set_pending(&models, &catalog, Edition::Lite));
    assert!(!edition_set_pending(&models, &catalog, Edition::Full));
    install("embeddinggemma-2-lite");
    assert!(!edition_set_pending(&models, &catalog, Edition::Lite));
    assert_eq!(
        vec!["embeddinggemma-2".to_string(), "siglip2-base".to_string()],
        stale_components(&models, &catalog, Edition::Lite)
    );
    fs::remove_dir_all(models.join("embeddinggemma-2")).unwrap();
    assert!(edition_set_pending(&models, &catalog, Edition::Full));
}

#[test]
fn setup_edition_becomes_the_setting_and_junk_is_ignored() {
    let _why = br_testwhy::why!("4dbc43e: apply_setup_edition persists valid inference.edition values (lite/full) into settings.jsonc and ignores unknown strings (agents.md 3.2)");
    let dir = TempDir::new("setup-edition");
    let host = make_test_host(&dir);
    let file = DataPaths::settings_file(&dir.path().join("home"));
    host.apply_setup_edition("pro");
    let raw = fs::read_to_string(&file).unwrap_or_default();
    assert!(!raw.contains("\"edition\": \"pro\"") && !raw.contains("\"edition\":\"pro\""));
    host.apply_setup_edition("lite");
    let raw = fs::read_to_string(&file).unwrap();
    let v: serde_json::Value = serde_json::from_str(&br_contracts::strip_jsonc(&raw)).unwrap();
    assert_eq!("lite", v["inference"]["edition"]);
}

#[test]
fn setup_language_reaches_the_app_settings() {
    let _why = br_testwhy::why!("0.7.0 hand test round 1: the language picked in Setup is used by the app; unknown codes are dropped");
    let dir = TempDir::new("setup-edition");
    let host = make_test_host(&dir);
    let file = DataPaths::settings_file(&dir.path().join("home"));
    assert!(host.apply_setup_language("xx"));
    assert!(!fs::read_to_string(&file).unwrap_or_default().contains("xx"));
    assert!(host.apply_setup_language("de"));
    let raw = fs::read_to_string(&file).unwrap();
    let v: serde_json::Value = serde_json::from_str(&br_contracts::strip_jsonc(&raw)).unwrap();
    assert_eq!("de", v["ui"]["language"]);
}

#[test]
fn setup_theme_reaches_the_app_on_a_new_install_only() {
    let _why = br_testwhy::why!("D-8: the theme picked in Setup never reached the app; it is used when the app starts without a settings file, and an existing settings file keeps its theme");
    let dir = TempDir::new("setup-theme");
    let file = DataPaths::settings_file(&dir.path().join("home"));
    let theme = || {
        let raw = fs::read_to_string(&file).unwrap();
        let v: serde_json::Value = serde_json::from_str(&br_contracts::strip_jsonc(&raw)).unwrap();
        v["ui"]["theme"].as_str().unwrap().to_string()
    };
    let host = make_test_host(&dir);
    assert!(host.apply_setup_theme("purple"));
    assert_eq!("system", theme());
    assert!(host.apply_setup_edition("lite"));
    assert!(host.apply_setup_theme("dark"), "the edition written before it must not make the install old");
    assert_eq!("dark", theme());
    drop(host);

    let host = make_test_host(&dir);
    assert!(host.apply_setup_theme("light"), "the value is used up");
    assert_eq!("dark", theme());
}

#[test]
fn ocr_retry_keeps_the_warning_without_the_ocr_model_and_restarts_the_worker_with_it() {
    let _why = br_testwhy::why!("23b6c48: ocr_retry must report retried = false with models_missing = [ocr] when OCR is not installed, and restart the worker once OCR is present (agents.md 3.2)");
    let dir = TempDir::new("ocr-retry");
    let host = make_test_host(&dir);
    let m_ocr = br#"{"id":"ocr"}"#.to_vec();
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![Component {
            id: "ocr".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string(), "lite".to_string()],
            bytes: m_ocr.len() as u64,
            files: vec![catalog_file("manifest.json", &m_ocr)],
        }],
    );
    host.set_catalog_for_test(Some(catalog));
    let restarts = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let restarts_cb = restarts.clone();
    host.set_on_worker_restart_for_test(Some(Arc::new(move |why| {
        restarts_cb.lock().unwrap().push(why.to_string());
    })));

    let r = host.ocr_retry().expect("ocr retry");
    assert!(!r.retried);
    assert_eq!(vec!["ocr".to_string()], r.models_missing);
    assert!(restarts.lock().unwrap().is_empty());

    let models_dir = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    fs::create_dir_all(models_dir.join("ocr")).unwrap();
    fs::write(models_dir.join("ocr").join("manifest.json"), &m_ocr).unwrap();
    let r = host.ocr_retry().expect("ocr retry");
    assert!(r.retried);
    assert!(r.models_missing.is_empty());
    assert_eq!(vec!["ocr retry".to_string()], *restarts.lock().unwrap());

    host.shutdown();
}

#[test]
fn models_remove_deletes_one_component() {
    let _why = br_testwhy::why!("9a5943c: models_remove deletes a single complete or partial model component directory and refuses missing or unknown component IDs (agents.md 3.2)");
    let dir = TempDir::new("models-remove");
    let host = make_test_host(&dir);
    let m_a = br#"{"id":"ocr"}"#.to_vec();
    let m_b = br#"{"id":"silero-vad"}"#.to_vec();
    let w_c = b"partial-weights".to_vec();
    let m_c = br#"{"id":"ner"}"#.to_vec();
    let comp = |id: &str, files: Vec<CatalogFile>| Component {
        id: id.to_string(),
        sets: vec!["full".to_string()],
        bytes: 1,
        files,
    };
    host.set_catalog_for_test(Some(make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            comp("ocr", vec![catalog_file("manifest.json", &m_a)]),
            comp("silero-vad", vec![catalog_file("manifest.json", &m_b)]),
            comp(
                "ner",
                vec![catalog_file("weights.bin", &w_c), catalog_file("manifest.json", &m_c)],
            ),
        ],
    )));
    let models_dir = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    fs::create_dir_all(models_dir.join("silero-vad")).unwrap();
    fs::write(models_dir.join("silero-vad").join("manifest.json"), &m_b).unwrap();
    fs::create_dir_all(models_dir.join("ner")).unwrap();
    fs::write(models_dir.join("ner").join("weights.bin"), &w_c).unwrap();

    let list = host.models_remove("silero-vad").expect("remove complete");
    let state = |id: &str| list.components.iter().find(|c| c.id == id).unwrap().state.clone();
    assert_eq!("missing", state("silero-vad"));
    assert!(!models_dir.join("silero-vad").exists());
    let list = host.models_remove("ner").expect("remove partial");
    assert_eq!(
        "missing",
        list.components.iter().find(|c| c.id == "ner").unwrap().state
    );

    assert!(matches!(host.models_remove("ocr"), Err(AgentError::InvalidOperation(_))));
    assert!(matches!(host.models_remove("nope"), Err(AgentError::InvalidOperation(_))));
    host.shutdown();
}

#[test]
fn empty_component_folders_are_removed_but_partial_files_stay() {
    let _why = br_testwhy::why!("a5040fc: leftover empty component folders confused model status; remove_empty_dir_tree must delete empty trees while preserving .part download files (agents.md 5)");
    let dir = TempDir::new("models-empty-tree");
    let root = dir.path();
    let empty = root.join("embeddinggemma-2-lite");
    fs::create_dir_all(empty.join("onnx")).unwrap();
    let partial = root.join("ppocr");
    fs::create_dir_all(partial.join("det")).unwrap();
    fs::write(partial.join("det").join("model.onnx.part"), b"x").unwrap();

    assert!(br_agent::host::models::remove_empty_dir_tree(&empty));
    assert!(!empty.exists());
    assert!(!br_agent::host::models::remove_empty_dir_tree(&partial));
    assert!(partial.join("det").join("model.onnx.part").exists());
}

#[test]
fn post_bench_prune_keeps_what_this_pc_uses_and_drops_old_models() {
    let _why = br_testwhy::why!("aa6adb8: post-benchmark pruning removes unused siglip2-base, legacy clip-vit, unreferenced OCR files, and unused NSFW precisions while keeping active files (agents.md 3.2)");
    let dir = TempDir::new("post-bench-prune");
    let host = make_test_host(&dir);
    let home = dir.path().join("home");
    let models = DataPaths::models_dir(&home, &Default::default());
    let file = |p: &str| catalog_file(p, p.as_bytes());
    let comp = |id: &str, files: &[&str]| Component {
        id: id.to_string(),
        sets: vec!["full".to_string()],
        bytes: 1,
        files: files.iter().map(|f| file(f)).collect(),
    };
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            comp("siglip2-base", &["manifest.json", "text.onnx"]),
            comp(
                "nsfw-filter",
                &[
                    "manifest.json",
                    "LICENSE",
                    "model.int8.onnx",
                    "model.fp32.onnx",
                ],
            ),
            comp(
                "ocr",
                &[
                    "manifest.json",
                    "det.onnx",
                    "rec-br.int8.onnx",
                    "dict-vi.txt",
                    "rec-th.onnx",
                    "dict-th.txt",
                ],
            ),
        ],
    );
    host.set_catalog_for_test(Some(catalog.clone()));
    for c in &catalog.components {
        for f in &c.files {
            fs::create_dir_all(models.join(&c.id)).unwrap();
            fs::write(models.join(&c.id).join(&f.path), f.path.as_bytes()).unwrap();
        }
    }
    fs::create_dir_all(models.join("clip-vit")).unwrap();
    fs::write(models.join("clip-vit").join("manifest.json"), b"{}").unwrap();
    fs::write(models.join("ocr").join("rec-v3.onnx"), b"old").unwrap();
    fs::create_dir_all(home.join("cache")).unwrap();
    fs::write(
        DataPaths::device_cache(&home),
        r#"{"chosen":{"device":"CPU","deviceId":"CPU","ep":"CPU","model":"embeddinggemma-2"}}"#,
    )
    .unwrap();
    let mut used = br_contracts::ModelFileList::default();
    used.set("nsfw-filter", &["model.int8.onnx"]);
    used.set("ocr", &["det.onnx", "rec-br.int8.onnx", "dict-vi.txt"]);
    used.save(&DataPaths::models_used(&home)).unwrap();

    mark_benchmarked(&home);
    host.prune_stale_models();

    assert!(!models.join("siglip2-base").exists());
    assert!(!models.join("clip-vit").exists());
    assert!(!models.join("ocr").join("rec-v3.onnx").exists());
    assert!(models.join("ocr").join("rec-th.onnx").is_file());
    assert!(models.join("ocr").join("dict-th.txt").is_file());
    assert!(
        !models
            .join("nsfw-filter")
            .join("model.fp32.onnx")
            .exists()
    );
    for keep in [
        "nsfw-filter/model.int8.onnx",
        "nsfw-filter/LICENSE",
        "ocr/rec-br.int8.onnx",
        "ocr/det.onnx",
        "ocr/manifest.json",
    ] {
        assert!(models.join(keep).is_file(), "{keep}");
    }
    let sel = br_fetch::Selection::load(&models);
    assert!(!sel.wants_component("siglip2-base"));
    let choices = br_contracts::ocr_models::choice_files();
    let ocr_out = sel.exclude_files.get("ocr").cloned().unwrap_or_default();
    assert!(ocr_out.iter().all(|f| choices.contains(&f.as_str())), "{ocr_out:?}");
    assert!(!ocr_out.contains("rec-br.int8.onnx"), "{ocr_out:?}");
    assert!(!ocr_out.contains("dict-vi.txt"), "{ocr_out:?}");
    host.shutdown();
}

#[test]
fn siglip_installed_after_the_benchmark_is_kept() {
    let _why = br_testwhy::why!("N1 (f2ce158): pruning deleted SigLIP 2 installed after an older device.json benchmark; prune_stale_models must keep SigLIP 2 until a newer benchmark excludes it (agents.md 5)");
    let dir = TempDir::new("siglip-after-bench");
    let host = make_test_host(&dir);
    let home = dir.path().join("home");
    let models = DataPaths::models_dir(&home, &Default::default());
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![Component {
            id: "siglip2-base".to_string(),
            sets: vec!["full".to_string()],
            bytes: 1,
            files: vec![
                catalog_file("manifest.json", b"manifest.json"),
                catalog_file("text.onnx", b"text.onnx"),
            ],
        }],
    );
    host.set_catalog_for_test(Some(catalog));
    fs::create_dir_all(home.join("cache")).unwrap();
    let device = DataPaths::device_cache(&home);
    fs::write(
        &device,
        r#"{"chosen":{"device":"CPU","deviceId":"CPU","ep":"CPU","model":"embeddinggemma-2"}}"#,
    )
    .unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(600);
    fs::File::options()
        .write(true)
        .open(&device)
        .unwrap()
        .set_modified(old)
        .unwrap();
    fs::create_dir_all(models.join("siglip2-base")).unwrap();
    for f in ["manifest.json", "text.onnx"] {
        fs::write(models.join("siglip2-base").join(f), f.as_bytes()).unwrap();
    }

    host.prune_stale_models();
    assert!(
        models.join("siglip2-base").join("manifest.json").is_file(),
        "a benchmark older than the SigLIP 2 install did not choose against it"
    );
    assert!(br_fetch::Selection::load(&models).wants_component("siglip2-base"));

    fs::write(
        &device,
        r#"{"chosen":{"device":"CPU","deviceId":"CPU","ep":"CPU","model":"embeddinggemma-2"}}"#,
    )
    .unwrap();
    fs::File::options()
        .write(true)
        .open(&device)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    mark_benchmarked(&home);
    host.prune_stale_models();
    assert!(!models.join("siglip2-base").exists());
    host.shutdown();
}

#[test]
fn lite_does_not_offer_or_download_full_only_needed_models() {
    let _why = br_testwhy::why!("N4 (7645c1c): Lite edition offered Full-only components from models-needed.json; models_list must filter needed models to Lite-set components (agents.md 5)");
    let dir = TempDir::new("needed-lite");
    let host = make_test_host(&dir);
    let home = dir.path().join("home");
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            Component {
                id: "siglip2-base".to_string(),
                sets: vec!["full".to_string()],
                bytes: 400,
                files: vec![catalog_file("manifest.json", b"s")],
            },
            Component {
                id: "ocr".to_string(),
                sets: vec!["lite".to_string(), "minimal".to_string(), "full".to_string()],
                bytes: 100,
                files: vec![catalog_file("manifest.json", b"o")],
            },
        ],
    );
    host.set_catalog_for_test(Some(catalog));
    host.apply_setup_edition("lite");
    let mut needed = br_contracts::ModelFileList::default();
    needed.add("siglip2-base", &[]);
    needed.add("ocr", &[]);
    needed.save(&DataPaths::models_needed(&home)).unwrap();

    let list = host.models_list().expect("models_list ok");
    let ids: Vec<&str> = list.needed.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, vec!["ocr"], "Lite offers only Lite models");
    host.shutdown();
}

#[test]
fn needed_files_are_listed_and_downloaded_on_request() {
    let _why = br_testwhy::why!("aa6adb8: models-needed.json lists missing script/variant files in models_list().needed, survives failed downloads, and clears needed + selection exclusions once downloaded (agents.md 3.2)");
    let dir = TempDir::new("needed-download");
    let host = make_test_host(&dir);
    let home = dir.path().join("home");
    let models = DataPaths::models_dir(&home, &Default::default());
    let manifest = br#"{"id":"ocr"}"#.to_vec();
    let main = b"rec-br".to_vec();
    let th = b"rec-th-graph".to_vec();
    let th_dict = b"th-dict".to_vec();
    let mut files = HashMap::new();
    files.insert("/ocr/manifest.json".to_string(), manifest.clone());
    files.insert("/ocr/rec-br.onnx".to_string(), main.clone());
    files.insert("/ocr/rec-th.onnx".to_string(), th.clone());
    files.insert("/ocr/dict-th.txt".to_string(), th_dict.clone());
    let server = LocalHttpServer::start(files);
    let catalog = make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "ocr".to_string(),
            sets: vec![
                "full".to_string(),
                "minimal".to_string(),
                "lite".to_string(),
            ],
            bytes: 0,
            files: vec![
                catalog_file("manifest.json", &manifest),
                catalog_file("rec-br.onnx", &main),
                catalog_file("rec-th.onnx", &th),
                catalog_file("dict-th.txt", &th_dict),
            ],
        }],
    );
    host.set_catalog_for_test(Some(catalog.clone()));
    fs::create_dir_all(models.join("ocr")).unwrap();
    fs::write(models.join("ocr").join("manifest.json"), &manifest).unwrap();
    fs::write(models.join("ocr").join("rec-br.onnx"), &main).unwrap();
    let mut sel = br_fetch::Selection::default();
    sel.exclude(
        "ocr",
        Some(&["rec-th.onnx".to_string(), "dict-th.txt".to_string()]),
    );
    sel.save(&models).unwrap();
    assert!(host.models_list().unwrap().needed.is_empty());

    br_contracts::ModelFileList::record(
        &DataPaths::models_needed(&home),
        "ocr",
        &["rec-th.onnx", "dict-th.txt"],
    )
    .unwrap();
    br_contracts::ModelFileList::record_set(
        &DataPaths::models_used(&home),
        "ocr",
        &["rec-br.onnx"],
    )
    .unwrap();
    host.set_catalog_for_test(Some(make_test_catalog("http://127.0.0.1:1/", catalog.components.clone())));
    let _ = host.models_download("needed", &mut |_| {}, &CancelToken::none());
    assert!(DataPaths::models_needed(&home).exists());
    host.set_catalog_for_test(Some(catalog.clone()));
    let list = host.models_list().unwrap();
    assert_eq!(list.needed.len(), 1);
    assert_eq!(list.needed[0].id, "ocr");
    assert_eq!(list.needed[0].bytes, (th.len() + th_dict.len()) as u64);

    host.models_download("needed", &mut |_| {}, &CancelToken::none())
        .expect("download needed");
    let got: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.contains(&"/ocr/rec-th.onnx".to_string()));
    assert!(got.contains(&"/ocr/dict-th.txt".to_string()));
    assert!(models.join("ocr").join("rec-th.onnx").is_file());
    assert!(!DataPaths::models_needed(&home).exists());
    assert!(host.models_list().unwrap().needed.is_empty());
    assert!(br_fetch::Selection::load(&models).exclude_files.is_empty());
    assert!(
        !br_contracts::ModelFileList::load(&DataPaths::models_used(&home))
            .components
            .contains_key("ocr")
    );

    let mut phases = Vec::new();
    host.models_download("needed", &mut |p| phases.push(p.phase), &CancelToken::none())
        .expect("nothing needed");
    assert_eq!(phases, vec!["done".to_string()]);
    host.shutdown();
}

#[test]
fn ocr_choice_and_download_serialize_and_prune_old_recogniser() {
    let _why = br_testwhy::why!("S7 (37076dd, 7ba708a): concurrent apply_ocr_choice and models_download(ocr) must serialize without file-lock races and keep the previous recogniser until the new one loads (agents.md 5)");
    let dir = TempDir::new("ocr-choice-race");
    let home = dir.path().join("home");
    let install = dir.path().join("install");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&install).unwrap();
    let core = br_core::CoreHost::create_with_hello_probe(
        br_contracts::CoreHostOptions {
            home: home.clone(),
            install_dir: install.clone(),
        },
        false,
    );
    let host = br_agent::host::AgentHost::new(
        Arc::clone(&core),
        br_agent::host::AgentOptions {
            install_dir: install,
            home: home.clone(),
            autostart: false,
        },
    );
    let models = DataPaths::models_dir(&home, &Default::default());
    let manifest = br#"{"id":"ocr"}"#.to_vec();
    let det = b"det-onnx".to_vec();
    let dict_vi = b"dict-vi".to_vec();
    let rec_med = b"rec-br-int8".to_vec();
    let rec_lite = b"rec-br-lite-int8".to_vec();
    let mut files = HashMap::new();
    files.insert("/ocr/manifest.json".to_string(), manifest.clone());
    files.insert("/ocr/det.onnx".to_string(), det.clone());
    files.insert("/ocr/dict-vi.txt".to_string(), dict_vi.clone());
    files.insert("/ocr/rec-br.int8.onnx".to_string(), rec_med.clone());
    files.insert("/ocr/rec-br-lite.int8.onnx".to_string(), rec_lite.clone());
    let server = LocalHttpServer::start(files);
    let catalog = make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "ocr".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string(), "lite".to_string()],
            bytes: 0,
            files: vec![
                catalog_file("manifest.json", &manifest),
                catalog_file("det.onnx", &det),
                catalog_file("dict-vi.txt", &dict_vi),
                catalog_file("rec-br.int8.onnx", &rec_med),
                catalog_file("rec-br-lite.int8.onnx", &rec_lite),
            ],
        }],
    );
    host.set_catalog_for_test(Some(catalog));
    mark_benchmarked(&home);

    fs::create_dir_all(models.join("ocr")).unwrap();
    fs::write(models.join("ocr").join("manifest.json"), &manifest).unwrap();
    fs::write(models.join("ocr").join("det.onnx"), &det).unwrap();
    fs::write(models.join("ocr").join("dict-vi.txt"), &dict_vi).unwrap();
    fs::write(models.join("ocr").join("rec-br.int8.onnx"), &rec_med).unwrap();

    assert!(
        core.settings()
            .try_update(&serde_json::json!({
                "ocr": { "model": "lite", "precision": "int8", "device": "cpu" }
            }))
            .is_none()
    );
    let h_choice = Arc::clone(&host);
    let choice_thread = thread::spawn(move || h_choice.apply_ocr_choice());
    let mut done_saw_pruned = false;
    host.models_download(
        "ocr",
        &mut |p| {
            if p.phase == "done" {
                done_saw_pruned = !models.join("ocr").join("rec-br.int8.onnx").exists();
            }
        },
        &CancelToken::none(),
    )
    .expect("download ocr must succeed without InUse race");
    choice_thread.join().unwrap();

    assert!(models.join("ocr").join("rec-br-lite.int8.onnx").is_file());
    assert!(
        models.join("ocr").join("rec-br.int8.onnx").exists(),
        "previous recogniser must stay until the new one is loaded"
    );
    let _ = done_saw_pruned;
    host.shutdown();
}

#[test]
fn ner_choice_downloads_only_active_variant_and_prunes_old_on_switch() {
    let _why = br_testwhy::why!("96a53d7: NER downloads only the variant for the active device (int8 on CPU, fp32 on iGPU) and prunes the replaced variant before emitting done (agents.md 3.2)");
    let dir = TempDir::new("ner-choice");
    let home = dir.path().join("home");
    let install = dir.path().join("install");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&install).unwrap();
    let core = br_core::CoreHost::create_with_hello_probe(
        br_contracts::CoreHostOptions {
            home: home.clone(),
            install_dir: install.clone(),
        },
        false,
    );
    let host = br_agent::host::AgentHost::new(
        Arc::clone(&core),
        br_agent::host::AgentOptions {
            install_dir: install,
            home: home.clone(),
            autostart: false,
        },
    );
    let models = DataPaths::models_dir(&home, &Default::default());
    let manifest = br#"{"id":"ner"}"#.to_vec();
    let full = b"ner-full-onnx".to_vec();
    let int8 = b"ner-int8-onnx".to_vec();
    let tok = b"tokenizer-json".to_vec();
    let mut files = HashMap::new();
    files.insert("/ner/manifest.json".to_string(), manifest.clone());
    files.insert("/ner/model.onnx".to_string(), full.clone());
    files.insert("/ner/model.int8.onnx".to_string(), int8.clone());
    files.insert("/ner/tokenizer.json".to_string(), tok.clone());
    let server = LocalHttpServer::start(files);
    let catalog = make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "ner".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string()],
            bytes: 0,
            files: vec![
                catalog_file("manifest.json", &manifest),
                catalog_file("model.onnx", &full),
                catalog_file("model.int8.onnx", &int8),
                catalog_file("tokenizer.json", &tok),
            ],
        }],
    );
    host.set_catalog_for_test(Some(catalog));
    mark_benchmarked(&home);

    fs::create_dir_all(models.join("ner")).unwrap();
    fs::write(models.join("ner").join("model.onnx"), b"old-stock-model-different-size").unwrap();
    host.apply_ocr_choice();
    let sel_upgrade = br_fetch::Selection::load(&models);
    let ner_ex = sel_upgrade.exclude_files.get("ner").cloned().unwrap_or_default();
    assert!(ner_ex.contains("model.onnx"), "old-size model.onnx must not be kept: {ner_ex:?}");
    assert!(!ner_ex.contains("model.int8.onnx"));

    host.models_download("ner", &mut |_| {}, &CancelToken::none())
        .expect("fresh ner download");
    assert!(models.join("ner").join("model.int8.onnx").is_file());
    assert!(!models.join("ner").join("model.onnx").exists());

    assert!(
        core.settings()
            .try_update(&serde_json::json!({ "ocr": { "device": "igpu" } }))
            .is_none()
    );
    host.apply_ocr_choice();
    assert!(models.join("ner").join("model.int8.onnx").is_file());

    let mut done_saw_pruned = false;
    host.models_download(
        "ner",
        &mut |p| {
            if p.phase == "done" {
                done_saw_pruned = !models.join("ner").join("model.int8.onnx").exists();
            }
        },
        &CancelToken::none(),
    )
    .expect("igpu ner download");
    assert!(models.join("ner").join("model.onnx").is_file());
    assert!(!models.join("ner").join("model.int8.onnx").exists());
    assert!(done_saw_pruned, "old NER variant must be pruned before 'done'");
    host.shutdown();
}

#[test]
fn auto_fetch_ocr_downloads_only_ocr_files_and_retries_at_most_once() {
    let _why = br_testwhy::why!("38df243: auto_fetch_ocr fetches only missing OCR files without touching other needed models, retries at most once per run on failure, and restarts worker on success (agents.md 5)");
    let dir = TempDir::new("auto-fetch-ocr");
    let host = make_test_host(&dir);
    let home = dir.path().join("home");
    let models = DataPaths::models_dir(&home, &Default::default());
    let manifest = br#"{"id":"ocr"}"#.to_vec();
    let rec_br = b"rec-br-onnx".to_vec();
    let rec_int8 = b"rec-br-int8-onnx".to_vec();
    let dict_vi = b"dict-vi-txt".to_vec();
    let siglip_manifest = br#"{"id":"siglip2-base"}"#.to_vec();
    let mut files = HashMap::new();
    files.insert("/ocr/manifest.json".to_string(), manifest.clone());
    files.insert("/ocr/rec-br.onnx".to_string(), rec_br.clone());
    files.insert("/ocr/rec-br.int8.onnx".to_string(), rec_int8.clone());
    files.insert("/ocr/dict-vi.txt".to_string(), dict_vi.clone());
    files.insert(
        "/siglip2-base/manifest.json".to_string(),
        siglip_manifest.clone(),
    );
    let server = LocalHttpServer::start(files);
    let catalog = make_test_catalog(
        &server.base_url(),
        vec![
            Component {
                id: "ocr".to_string(),
                sets: vec![
                    "full".to_string(),
                    "minimal".to_string(),
                    "lite".to_string(),
                ],
                bytes: 0,
                files: vec![
                    catalog_file("manifest.json", &manifest),
                    catalog_file("rec-br.onnx", &rec_br),
                    catalog_file("rec-br.int8.onnx", &rec_int8),
                    catalog_file("dict-vi.txt", &dict_vi),
                ],
            },
            Component {
                id: "siglip2-base".to_string(),
                sets: vec!["full".to_string()],
                bytes: 0,
                files: vec![catalog_file("manifest.json", &siglip_manifest)],
            },
        ],
    );
    fs::create_dir_all(models.join("ocr")).unwrap();
    fs::write(models.join("ocr").join("manifest.json"), &manifest).unwrap();
    fs::write(models.join("ocr").join("rec-br.onnx"), &rec_br).unwrap();
    let mut sel = br_fetch::Selection::default();
    sel.exclude(
        "ocr",
        Some(&["rec-br.int8.onnx".to_string(), "dict-vi.txt".to_string()]),
    );
    sel.exclude("siglip2-base", None);
    sel.save(&models).unwrap();

    br_contracts::ModelFileList::record(
        &DataPaths::models_needed(&home),
        "ocr",
        &["rec-br.int8.onnx", "dict-vi.txt"],
    )
    .unwrap();
    br_contracts::ModelFileList::record(&DataPaths::models_needed(&home), "siglip2-base", &[])
        .unwrap();
    br_contracts::ModelFileList::record_set(
        &DataPaths::models_used(&home),
        "ocr",
        &["rec-br.onnx"],
    )
    .unwrap();

    let restarts = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let restarts_cb = Arc::clone(&restarts);
    host.set_on_worker_restart_for_test(Some(Arc::new(move |why| {
        restarts_cb.lock().unwrap().push(why.to_string());
    })));

    host.set_catalog_for_test(Some(make_test_catalog(
        "http://127.0.0.1:1/",
        catalog.components.clone(),
    )));
    assert!(host.auto_fetch_ocr_now_for_test());
    assert!(restarts.lock().unwrap().is_empty());
    assert!(
        br_contracts::ModelFileList::load(&DataPaths::models_needed(&home))
            .components
            .contains_key("ocr")
    );
    assert!(
        !host.auto_fetch_ocr_now_for_test(),
        "same missing set must not be retried a second time in the same run"
    );

    host.shutdown();
    let host2 = make_test_host(&dir);
    host2.set_catalog_for_test(Some(catalog));
    let restarts2 = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let restarts2_cb = Arc::clone(&restarts2);
    host2.set_on_worker_restart_for_test(Some(Arc::new(move |why| {
        restarts2_cb.lock().unwrap().push(why.to_string());
    })));
    assert!(host2.auto_fetch_ocr_now_for_test());
    let got: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.contains(&"/ocr/rec-br.int8.onnx".to_string()));
    assert!(got.contains(&"/ocr/dict-vi.txt".to_string()));
    assert!(models.join("ocr").join("rec-br.int8.onnx").is_file());
    assert!(models.join("ocr").join("dict-vi.txt").is_file());
    assert!(!models.join("siglip2-base").exists());
    let remaining_needed = br_contracts::ModelFileList::load(&DataPaths::models_needed(&home));
    assert!(!remaining_needed.components.contains_key("ocr"));
    assert!(remaining_needed.components.contains_key("siglip2-base"));
    assert!(
        !br_fetch::Selection::load(&models)
            .exclude_files
            .contains_key("ocr")
    );
    assert!(
        !br_contracts::ModelFileList::load(&DataPaths::models_used(&home))
            .components
            .contains_key("ocr")
    );
    assert_eq!(*restarts2.lock().unwrap(), vec!["models".to_string()]);
    host2.shutdown();
}

#[test]
fn ensure_ner_choice_writes_the_cpu_variant_once_and_keeps_other_choices() {
    let _why = br_testwhy::why!("52f412e: ensure_ner_choice waits until benchmarked, excludes fp32 on CPU once while keeping other components' exclusions and any existing NER selection (agents.md 5)");
    let dir = TempDir::new("ner-choice-start");
    let home = dir.path().join("home");
    let install = dir.path().join("install");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&install).unwrap();
    let core = br_core::CoreHost::create_with_hello_probe(
        br_contracts::CoreHostOptions {
            home: home.clone(),
            install_dir: install.clone(),
        },
        false,
    );
    let host = br_agent::host::AgentHost::new(
        Arc::clone(&core),
        br_agent::host::AgentOptions {
            install_dir: install,
            home: home.clone(),
            autostart: false,
        },
    );
    let models = DataPaths::models_dir(&home, &Default::default());
    let manifest = br#"{"id":"ner"}"#.to_vec();
    let full = b"ner-full-onnx".to_vec();
    let int8 = b"ner-int8-onnx".to_vec();
    let catalog = make_test_catalog(
        "http://127.0.0.1:9/",
        vec![Component {
            id: "ner".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string()],
            bytes: 0,
            files: vec![
                catalog_file("manifest.json", &manifest),
                catalog_file("model.onnx", &full),
                catalog_file("model.int8.onnx", &int8),
            ],
        }],
    );
    host.set_catalog_for_test(Some(catalog));

    fs::create_dir_all(&models).unwrap();
    br_fetch::Selection::update(&models, |sel| {
        sel.keep_only_in("ocr", &["a.onnx", "b.onnx"], &["a.onnx"]);
    })
    .unwrap();

    host.ensure_ner_choice();
    assert!(
        !br_fetch::Selection::load(&models).exclude_files.contains_key("ner"),
        "before a benchmark both NER builds stay"
    );
    mark_benchmarked(&home);
    host.ensure_ner_choice();
    let sel = br_fetch::Selection::load(&models);
    let ner_ex = sel.exclude_files.get("ner").cloned().unwrap_or_default();
    assert!(ner_ex.contains("model.onnx"), "CPU keeps only the int8 variant: {ner_ex:?}");
    assert!(!ner_ex.contains("model.int8.onnx"));
    assert!(sel.exclude_files.get("ocr").is_some_and(|s| s.contains("b.onnx")));

    br_fetch::Selection::update(&models, |sel| {
        sel.keep_only_in("ner", &["model.onnx", "model.int8.onnx"], &["model.onnx"]);
    })
    .unwrap();
    host.ensure_ner_choice();
    let sel = br_fetch::Selection::load(&models);
    let ner_ex = sel.exclude_files.get("ner").cloned().unwrap_or_default();
    assert!(ner_ex.contains("model.int8.onnx"), "existing choice kept: {ner_ex:?}");
    host.shutdown();
}

#[test]
fn component_meta_for_nsfw_filter() {
    let _why = br_testwhy::why!("X1g (302987b): component_meta(nsfw-filter) returns the documented Models page title 'Celarvel NSFW Filter 1.0' and description (agents.md 3.2)");
    let (title, desc) = br_agent::host::models::component_meta("nsfw-filter");
    assert_eq!("Celarvel NSFW Filter 1.1", title);
    assert_eq!("Explicit-image filter", desc);
}

#[test]
fn fetch_nsfw_models_when_missing() {
    let _why = br_testwhy::why!("PRIVACY / X1g (302987b): fetch_nsfw_models skips download while privacy.nsfwFilter is off and auto-fetches nsfw-filter when enabled (agents.md 3.2)");
    let dir = TempDir::new("fetch-nsfw");
    let manifest_bytes = br#"{"id":"nsfw-filter"}"#.to_vec();
    let weights_bytes = b"nsfw-cnn-bytes".to_vec();
    let files: HashMap<String, Vec<u8>> = [
        ("/nsfw-filter/manifest.json".into(), manifest_bytes.clone()),
        ("/nsfw-filter/model.fp32.onnx".into(), weights_bytes.clone()),
    ]
    .into_iter()
    .collect();
    let server = LocalHttpServer::start(files);
    let (core, host) = host_with_core(&dir);
    let catalog = make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "nsfw-filter".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string(), "lite".to_string()],
            bytes: (manifest_bytes.len() + weights_bytes.len()) as u64,
            files: vec![
                catalog_file("manifest.json", &manifest_bytes),
                catalog_file("model.fp32.onnx", &weights_bytes),
            ],
        }],
    );
    host.set_catalog_for_test(Some(catalog));

    assert!(
        core.settings()
            .try_update(&serde_json::json!({ "privacy": { "nsfwFilter": false } }))
            .is_none()
    );
    assert!(host.fetch_nsfw_models());
    let models = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    assert!(!models.join("nsfw-filter").join("manifest.json").exists());

    assert!(
        core.settings()
            .try_update(&serde_json::json!({ "privacy": { "nsfwFilter": true, "nsfwLevel": "strongest" } }))
            .is_none()
    );
    assert!(host.fetch_nsfw_models());
    assert!(models.join("nsfw-filter").join("manifest.json").is_file());
    assert!(models.join("nsfw-filter").join("model.fp32.onnx").is_file());
    host.shutdown();
}

#[test]
fn a_search_model_of_another_index_version_is_offered_and_replaced() {
    let _why = br_testwhy::why!("review of U2, 1: files of a model of another index version have the same length, so Models showed 0 bytes and the download of the whole set stayed off");
    let dir = TempDir::new("models-unfit");
    let host = make_test_host(&dir);
    let manifest = |version: i32, graph: &[u8]| {
        serde_json::to_vec(&serde_json::json!({
            "id": "Celarvel/BetterRecall-Embedding-1.0",
            "indexVersion": version,
            "files": [{ "file": "text.fp16.onnx", "size": graph.len(), "sha256": sha256_hex(graph) }],
        }))
        .unwrap()
    };
    let (right, wrong) = (manifest(1, b"graph-one"), manifest(2, b"graph-two"));
    let id = "embeddinggemma-2";
    let server = LocalHttpServer::start(HashMap::from([
        (format!("/{id}/manifest.json"), right.clone()),
        (format!("/{id}/text.fp16.onnx"), b"graph-one".to_vec()),
    ]));
    host.set_catalog_for_test(Some(make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: id.to_string(),
            sets: vec!["full".to_string(), "minimal".to_string()],
            bytes: right.len() as u64 + 9,
            files: vec![catalog_file("manifest.json", &right), catalog_file("text.fp16.onnx", b"graph-one")],
        }],
    )));
    let models = DataPaths::models_dir(&dir.path().join("home"), &Default::default()).join(id);
    fs::create_dir_all(&models).unwrap();
    fs::write(models.join("manifest.json"), &wrong).unwrap();
    fs::write(models.join("text.fp16.onnx"), b"graph-two").unwrap();

    let list = host.models_list().unwrap();
    let all = i64::try_from(right.len()).unwrap() + 9;
    assert_eq!(("partial", all), (list.components[0].state.as_str(), i64::try_from(list.components[0].bytes).unwrap()));
    assert_eq!(all, i64::try_from(list.full_bytes).unwrap());

    host.models_download(id, &mut |_| {}, &CancelToken::none()).unwrap();
    let list = host.models_list().unwrap();
    assert_eq!(("complete", 0), (list.components[0].state.as_str(), i64::try_from(list.full_bytes).unwrap()));
    assert_eq!(right, fs::read(models.join("manifest.json")).unwrap());
    assert_eq!(b"graph-one".to_vec(), fs::read(models.join("text.fp16.onnx")).unwrap());
    host.shutdown();
}

#[test]
fn an_outdated_head_is_fetched_alone_and_the_graphs_stay() {
    let _why = br_testwhy::why!("R6 Embedding 1.2: a PC with Embedding 1.1 kept the old head for good, because the automatic fetch only looked for missing files, and a missing int8 build would have come along; only the manifest and the head are fetched, and the old ones stay in use offline");
    let dir = TempDir::new("fetch-head");
    let manifest = |release: &str, head: &[u8]| {
        serde_json::to_vec(&serde_json::json!({
            "id": "Celarvel/BetterRecall-Embedding-1.0",
            "release": release,
            "files": [
                { "file": "nsfw_head.fp32.onnx", "size": head.len(), "sha256": sha256_hex(head) },
                { "file": "text.fp16.onnx", "size": 4, "sha256": sha256_hex(b"text") },
            ],
        }))
        .unwrap()
    };
    let (old, new) = (manifest("1.1", b"head-one"), manifest("1.2", b"head-two"));
    assert_eq!(old.len(), new.len());
    let server = LocalHttpServer::start(HashMap::new());
    let (core, host) = host_with_core(&dir);
    host.set_catalog_for_test(Some(make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "embeddinggemma-2".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string()],
            bytes: 0,
            files: vec![
                catalog_file("manifest.json", &new),
                catalog_file("nsfw_head.fp32.onnx", b"head-two"),
                catalog_file("nsfw_head.int8.onnx", b"head-two-int8"),
                catalog_file("text.fp16.onnx", b"text"),
                catalog_file("text.int8.onnx", b"text-int8"),
                catalog_file("tokenizer.model", b"tok"),
                catalog_file("vision.fp16.onnx", b"vision"),
                catalog_file("vision.int8.onnx", b"vision-int8"),
            ],
        }],
    )));
    assert!(
        core.settings()
            .try_update(&serde_json::json!({ "privacy": { "nsfwFilter": true } }))
            .is_none()
    );
    let model = DataPaths::models_dir(&dir.path().join("home"), &Default::default()).join("embeddinggemma-2");
    fs::create_dir_all(&model).unwrap();
    for (name, data) in [
        ("manifest.json", old.as_slice()),
        ("nsfw_head.fp32.onnx", b"head-one"),
        ("text.fp16.onnx", b"text"),
        ("tokenizer.model", b"tok"),
        ("vision.fp16.onnx", b"vision"),
    ] {
        fs::write(model.join(name), data).unwrap();
    }

    assert!(!host.fetch_nsfw_models());
    assert_eq!(old, fs::read(model.join("manifest.json")).unwrap());
    assert_eq!(b"head-one".to_vec(), fs::read(model.join("nsfw_head.fp32.onnx")).unwrap());

    server.set_file("/embeddinggemma-2/manifest.json", new.clone());
    server.set_file("/embeddinggemma-2/nsfw_head.fp32.onnx", b"head-two".to_vec());
    let before = server.requests().len();
    assert!(host.fetch_nsfw_models());
    let asked: Vec<String> = server.requests()[before..].iter().map(|r| r.path.clone()).collect();
    assert_eq!(
        vec!["/embeddinggemma-2/nsfw_head.fp32.onnx", "/embeddinggemma-2/manifest.json"],
        asked
    );
    assert_eq!(new, fs::read(model.join("manifest.json")).unwrap());
    assert_eq!(b"head-two".to_vec(), fs::read(model.join("nsfw_head.fp32.onnx")).unwrap());
    assert!(!model.join("vision.int8.onnx").exists());
    assert!(host.fetch_nsfw_models());
    assert_eq!(before + 2, server.requests().len());
    host.shutdown();
}

#[test]
fn the_filter_model_is_wanted_only_where_the_level_uses_it() {
    let _why = br_testwhy::why!("D-58, D-63 (0.8.0): at Normal the filter model is in no download, size or notice; High, Strictest and Lite need it, and going back down never deletes it");
    let dir = TempDir::new("filter-level");
    let (m, w) = (br#"{"id":"nsfw-filter"}"#.to_vec(), b"weights".to_vec());
    let bytes = (m.len() + w.len()) as i64;
    let server = LocalHttpServer::start(
        [("/nsfw-filter/manifest.json".into(), m.clone()), ("/nsfw-filter/model.fp16.onnx".into(), w.clone())].into_iter().collect(),
    );
    let (core, host) = host_with_core(&dir);
    host.set_on_worker_restart_for_test(Some(Arc::new(|_| {})));
    host.set_catalog_for_test(Some(make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "nsfw-filter".to_string(),
            sets: ["full", "minimal", "lite"].map(str::to_string).to_vec(),
            bytes: bytes as u64,
            files: vec![catalog_file("manifest.json", &m), catalog_file("model.fp16.onnx", &w)],
        }],
    )));
    let models = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    fs::create_dir_all(&models).unwrap();
    let set = |v: serde_json::Value| assert!(core.settings().try_update(&v).is_none(), "{v}");
    let look = || {
        let l = host.models_list().unwrap();
        (l.components[0].state.clone(), l.full_bytes as i64, l.lite_bytes as i64, l.needed.len())
    };
    let level = |l: &str| set(serde_json::json!({ "privacy": { "nsfwLevel": l } }));

    level("balanced");
    host.sync_filter_selection_for_test();
    assert_eq!(("missing".to_string(), bytes, bytes, 1), look());
    level("fast");
    host.sync_filter_selection_for_test();
    assert_eq!(("not-needed".to_string(), 0, bytes, 0), look());
    assert!(host.fetch_nsfw_models());
    host.models_download("full", &mut |_| {}, &CancelToken::none()).unwrap();
    assert!(server.requests().is_empty(), "nothing is fetched at Normal");

    set(serde_json::json!({ "inference": { "embeddingModel": "text" } }));
    host.sync_filter_selection_for_test();
    assert_eq!(("missing".to_string(), 1), (look().0, look().3), "a Full PC without a head needs the model");
    set(serde_json::json!({ "inference": { "embeddingModel": "auto" } }));

    level("strongest");
    host.sync_filter_selection_for_test();
    assert!(host.fetch_nsfw_models());
    assert_eq!("complete", look().0);
    level("fast");
    host.sync_filter_selection_for_test();
    assert_eq!(("complete".to_string(), 0, 0, 0), look());
    assert!(models.join("nsfw-filter").join("model.fp16.onnx").is_file());
    host.shutdown();
}

#[test]
fn a_higher_filter_level_starts_only_when_its_model_is_there() {
    let _why = br_testwhy::why!("D-59 d (0.8.0): High or Strictest goes on when the model is downloaded and checked; after a failed download the old level stays, and a finished download never lowers a level");
    let dir = TempDir::new("filter-level-after");
    let (m, w) = (br#"{"id":"nsfw-filter"}"#.to_vec(), b"weights".to_vec());
    let component = Component {
        id: "nsfw-filter".to_string(),
        sets: ["full", "minimal", "lite"].map(str::to_string).to_vec(),
        bytes: (m.len() + w.len()) as u64,
        files: vec![catalog_file("manifest.json", &m), catalog_file("model.fp16.onnx", &w)],
    };
    let (core, host) = host_with_core(&dir);
    host.set_on_worker_restart_for_test(Some(Arc::new(|_| {})));
    let models = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    fs::create_dir_all(&models).unwrap();
    let state = || {
        let p = core.settings().current().privacy;
        (p.nsfw_filter, p.nsfw_level, host.models_list().unwrap().components[0].state.clone())
    };
    let is = |on: bool, level: &str, model: &str| (on, level.to_string(), model.to_string());
    let get = |target: &str| host.models_download(target, &mut |_| {}, &CancelToken::none());

    let empty = LocalHttpServer::start(HashMap::new());
    host.set_catalog_for_test(Some(make_test_catalog(&empty.base_url(), vec![component.clone()])));
    host.sync_filter_selection_for_test();
    let _ = get("nsfw-filter@strongest@fast");
    assert_eq!(is(true, "fast", "not-needed"), state());

    let server = LocalHttpServer::start(
        [("/nsfw-filter/manifest.json".into(), m.clone()), ("/nsfw-filter/model.fp16.onnx".into(), w.clone())].into_iter().collect(),
    );
    host.set_catalog_for_test(Some(make_test_catalog(&server.base_url(), vec![component])));
    get("nsfw-filter@strongest@fast").unwrap();
    assert_eq!(is(true, "strongest", "complete"), state());
    get("nsfw-filter@fast@strongest").unwrap();
    assert_eq!(is(true, "strongest", "complete"), state());
    host.shutdown();
}

struct FilterPc {
    core: Arc<br_core::CoreHost>,
    host: Arc<br_agent::host::AgentHost>,
    server: LocalHttpServer,
    models: PathBuf,
}

fn filter_pc(dir: &TempDir, installed: &[&str]) -> FilterPc {
    let ids = ["embeddinggemma-2", "nsfw-filter", "silero-vad"];
    let m = |id: &str| format!(r#"{{"id":"{id}"}}"#).into_bytes();
    let server = LocalHttpServer::start(ids.iter().map(|id| (format!("/{id}/manifest.json"), m(id))).collect());
    let (core, host) = host_with_core(dir);
    host.set_on_worker_restart_for_test(Some(Arc::new(|_| {})));
    let comp = |id: &str| Component {
        id: id.to_string(),
        sets: ["full", "minimal", "lite"].map(str::to_string).to_vec(),
        bytes: m(id).len() as u64,
        files: vec![catalog_file("manifest.json", &m(id))],
    };
    host.set_catalog_for_test(Some(make_test_catalog(&server.base_url(), ids.map(comp).to_vec())));
    let models = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    for id in installed {
        fs::create_dir_all(models.join(id)).unwrap();
        fs::write(models.join(id).join("manifest.json"), m(id)).unwrap();
    }
    fs::create_dir_all(&models).unwrap();
    host.settings_changed_for_test();
    host.sync_filter_selection_for_test();
    FilterPc { core, host, server, models }
}

impl FilterPc {
    fn choose(&self, on: bool, level: &str) {
        let p = serde_json::json!({ "privacy": { "nsfwFilter": on, "nsfwLevel": level } });
        assert!(self.core.settings().try_update(&p).is_none(), "{p}");
        self.host.settings_changed_for_test();
    }

    fn chosen(&self) -> String {
        br_contracts::nsfw::filter_state(&self.core.settings().current().privacy).to_string()
    }

    fn listed(&self) -> String {
        let list = self.host.models_list().unwrap();
        list.components.iter().find(|c| c.id == "nsfw-filter").unwrap().state.clone()
    }

    fn filter_arrives(&self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        while Instant::now() < until {
            if self.models.join("nsfw-filter").join("manifest.json").is_file() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

#[test]
fn a_search_model_without_its_check_gets_the_filter_model() {
    let _why = br_testwhy::why!("U6 review 1: at Normal on a PC whose search model has no check at run time the filter model was missing for good, new screens stayed hidden and the Models page said not needed");
    let dir = TempDir::new("filter-headless");
    let pc = filter_pc(&dir, &["embeddinggemma-2"]);
    assert_eq!("not-needed", pc.listed());
    pc.choose(false, "fast");
    pc.host.filter_model_lacking_for_test();
    assert_eq!("not-needed", pc.listed(), "nothing is needed while the filter is off");
    pc.choose(true, "fast");
    pc.server.set_file("/nsfw-filter/manifest.json", b"broken".to_vec());
    pc.host.filter_model_lacking_for_test();
    let until = Instant::now() + Duration::from_secs(20);
    while pc.server.requests().is_empty() && Instant::now() < until {
        thread::sleep(Duration::from_millis(20));
    }
    let list = pc.host.models_list().unwrap();
    assert!(list.needed.iter().any(|n| n.id == "nsfw-filter"), "the notice names it");
    assert_ne!("not-needed", pc.listed(), "the Models page agrees with the notice");
    pc.host.shutdown();

    let dir = TempDir::new("filter-headless-ok");
    let pc = filter_pc(&dir, &["embeddinggemma-2"]);
    pc.host.filter_model_lacking_for_test();
    assert!(pc.filter_arrives(Duration::from_secs(20)));
    assert_eq!("fast", pc.chosen());
    pc.host.shutdown();

    let dir = TempDir::new("filter-no-search-model");
    let pc = filter_pc(&dir, &["silero-vad"]);
    pc.host.filter_model_lacking_for_test();
    assert_eq!("not-needed", pc.listed(), "the search model itself comes first");
    pc.host.shutdown();
}

#[test]
fn the_last_filter_choice_wins_over_a_level_download() {
    let _why = br_testwhy::why!("U6 review 2: Off or a lower level chosen while a level download waited was undone when it finished");
    for back in [false, true] {
        let dir = TempDir::new("filter-last-choice");
        let pc = filter_pc(&dir, &["embeddinggemma-2"]);
        let mut changed = false;
        let _ = pc.host.models_download(
            "nsfw-filter@balanced@fast",
            &mut |_| {
                if !std::mem::replace(&mut changed, true) {
                    pc.choose(false, "fast");
                    if back {
                        pc.choose(true, "fast");
                    }
                }
            },
            &CancelToken::none(),
        );
        assert!(changed);
        assert_eq!(if back { "fast" } else { "off" }, pc.chosen());
        pc.host.shutdown();
    }
    let dir = TempDir::new("filter-late-start");
    let pc = filter_pc(&dir, &["embeddinggemma-2"]);
    pc.choose(false, "fast");
    let res = pc.host.models_download("nsfw-filter@balanced@fast", &mut |_| {}, &CancelToken::none());
    assert!(matches!(res, Err(br_core::AgentError::Cancelled)), "{res:?}");
    assert_eq!("off", pc.chosen());
    assert!(pc.server.requests().is_empty());
    pc.host.shutdown();
}

#[test]
fn a_cancelled_filter_download_does_not_come_back_by_itself() {
    let _why = br_testwhy::why!("U6 review N1: after the user cancelled the filter model, the next refused check or worker start downloaded it again");
    let dir = TempDir::new("filter-cancelled");
    let pc = filter_pc(&dir, &["embeddinggemma-2"]);
    let stop = CancelSource::new();
    stop.cancel();
    let _ = pc.host.models_download("nsfw-filter", &mut |_| {}, &stop.token());
    pc.host.filter_model_lacking_for_test();
    assert!(pc.host.fetch_nsfw_models());
    assert!(!pc.filter_arrives(Duration::from_millis(1500)));
    let list = pc.host.models_list().unwrap();
    assert!(list.needed.iter().any(|n| n.id == "nsfw-filter"), "the notice still offers it");

    pc.choose(true, "balanced");
    assert!(pc.filter_arrives(Duration::from_secs(20)), "a new filter setting counts again");
    pc.host.shutdown();
}

#[test]
fn a_filter_model_no_longer_needed_leaves_the_notice() {
    let _why = br_testwhy::why!("U6 review N2: when the search model could check images again, the filter model stayed listed as needed");
    let dir = TempDir::new("filter-spare");
    let pc = filter_pc(&dir, &["embeddinggemma-2"]);
    let needed = || pc.host.models_list().unwrap().needed.iter().any(|n| n.id == "nsfw-filter");
    let stop = CancelSource::new();
    stop.cancel();
    let _ = pc.host.models_download("nsfw-filter", &mut |_| {}, &stop.token());
    pc.host.filter_model_lacking_for_test();
    assert!(needed());
    pc.host.filter_model_spare_for_test();
    assert!(!needed());
    assert_eq!("not-needed", pc.listed());

    br_fetch::Selection::update(&pc.models, |s| {
        s.removed_components.insert("nsfw-filter".to_string());
    })
    .unwrap();
    pc.choose(true, "strongest");
    pc.host.filter_model_spare_for_test();
    assert!(needed(), "a level that uses the model keeps it");
    pc.host.shutdown();
}

#[test]
fn a_level_target_without_the_setting_it_was_chosen_at_is_refused() {
    let _why = br_testwhy::why!("U6 review N4: such a target raised the level without a check against the last choice");
    let dir = TempDir::new("filter-short-target");
    let pc = filter_pc(&dir, &["embeddinggemma-2"]);
    for target in ["nsfw-filter@strongest", "nsfw-filter@strongest@", "nsfw-filter@strongest@fast@fast"] {
        assert!(pc.host.models_download(target, &mut |_| {}, &CancelToken::none()).is_err(), "{target}");
    }
    assert_eq!("fast", pc.chosen());
    assert!(pc.server.requests().is_empty());
    pc.host.shutdown();
}

#[test]
fn a_level_raised_outside_settings_fetches_its_model() {
    let _why = br_testwhy::why!("U6 review 3: a level raised by the command line, MCP or a backup waited for the next start of the agent to get its model");
    let dir = TempDir::new("filter-raised");
    let pc = filter_pc(&dir, &["embeddinggemma-2"]);
    pc.choose(true, "balanced");
    assert!(pc.filter_arrives(Duration::from_secs(20)));
    pc.host.shutdown();
}

#[test]
fn a_removed_filter_model_does_not_stop_the_head_update() {
    let _why = br_testwhy::why!("U6 review 6: after the filter model was removed the search model's check was never updated on its own again");
    let dir = TempDir::new("filter-removed");
    let (_core, host) = host_with_core(&dir);
    host.set_on_worker_restart_for_test(Some(Arc::new(|_| {})));
    let manifest = |head: &[u8]| {
        serde_json::to_vec(&serde_json::json!({
            "id": "Celarvel/BetterRecall-Embedding-1.0",
            "files": [{ "file": "nsfw_head.fp32.onnx", "size": head.len(), "sha256": sha256_hex(head) }],
        }))
        .unwrap()
    };
    let new = manifest(b"head-two");
    let server = LocalHttpServer::start(
        [
            ("/embeddinggemma-2/manifest.json".to_string(), new.clone()),
            ("/embeddinggemma-2/nsfw_head.fp32.onnx".to_string(), b"head-two".to_vec()),
        ]
        .into_iter()
        .collect(),
    );
    let comp = |id: &str, files: Vec<CatalogFile>| Component { id: id.to_string(), sets: vec!["full".to_string()], bytes: 0, files };
    host.set_catalog_for_test(Some(make_test_catalog(
        &server.base_url(),
        vec![
            comp(
                "embeddinggemma-2",
                vec![
                    catalog_file("manifest.json", &new),
                    catalog_file("nsfw_head.fp32.onnx", b"head-two"),
                    catalog_file("text.fp16.onnx", b"text"),
                    catalog_file("tokenizer.model", b"tok"),
                    catalog_file("vision.fp16.onnx", b"vision"),
                ],
            ),
            comp("nsfw-filter", vec![catalog_file("manifest.json", b"{}")]),
        ],
    )));
    let models = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    let model = models.join("embeddinggemma-2");
    fs::create_dir_all(&model).unwrap();
    let old = manifest(b"head-one");
    for (name, data) in [
        ("manifest.json", old.as_slice()),
        ("nsfw_head.fp32.onnx", b"head-one"),
        ("text.fp16.onnx", b"text"),
        ("tokenizer.model", b"tok"),
        ("vision.fp16.onnx", b"vision"),
    ] {
        fs::write(model.join(name), data).unwrap();
    }
    br_fetch::Selection::update(&models, |s| {
        s.removed_components.insert("nsfw-filter".to_string());
    })
    .unwrap();
    assert!(host.nsfw_fetch_wanted());
    assert!(host.fetch_nsfw_models());
    assert_eq!(b"head-two".to_vec(), fs::read(model.join("nsfw_head.fp32.onnx")).unwrap());
    assert!(!models.join("nsfw-filter").join("manifest.json").exists(), "a removed filter model stays removed");
    assert!(!host.nsfw_fetch_wanted());
    host.shutdown();
}

#[test]
fn a_level_change_during_another_download_counts_when_it_ends() {
    let _why = br_testwhy::why!("U6 review 7: a level changed while models were downloading left the filter model in the download list until the next start");
    let dir = TempDir::new("filter-sync-later");
    let pc = filter_pc(&dir, &["embeddinggemma-2"]);
    br_fetch::Selection::update(&pc.models, |s| {
        s.removed_components.insert("nsfw-filter".to_string());
    })
    .unwrap();
    pc.choose(true, "strongest");
    assert_eq!("missing", pc.listed());
    let mut changed = false;
    pc.host
        .models_download(
            "silero-vad",
            &mut |_| {
                if !std::mem::replace(&mut changed, true) {
                    pc.choose(true, "fast");
                }
            },
            &CancelToken::none(),
        )
        .unwrap();
    assert!(changed);
    assert_eq!("not-needed", pc.listed());
    pc.host.shutdown();
}

#[test]
fn an_automatic_model_download_waits_for_an_unmetered_connection() {
    let _why = br_testwhy::why!("D-7 automatic model downloads ran on a metered connection; they wait, the model list says so, and they go on by themselves");
    let dir = TempDir::new("fetch-metered");
    let manifest_bytes = br#"{"id":"nsfw-filter"}"#.to_vec();
    let files: HashMap<String, Vec<u8>> =
        [("/nsfw-filter/manifest.json".into(), manifest_bytes.clone())].into_iter().collect();
    let server = LocalHttpServer::start(files);
    let (core, host) = host_with_core(&dir);
    host.set_catalog_for_test(Some(make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "nsfw-filter".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string(), "lite".to_string()],
            bytes: manifest_bytes.len() as u64,
            files: vec![catalog_file("manifest.json", &manifest_bytes)],
        }],
    )));
    assert!(
        core.settings()
            .try_update(&serde_json::json!({ "privacy": { "nsfwFilter": true, "nsfwLevel": "strongest" } }))
            .is_none()
    );
    let metered = Arc::new(AtomicBool::new(true));
    let probe = metered.clone();
    host.updater().metered().set_probe_for_test(
        Arc::new(move || {
            if probe.load(Ordering::SeqCst) {
                br_agent::host::metered::Connection::Metered
            } else {
                br_agent::host::metered::Connection::Free
            }
        }),
        Duration::from_millis(20),
    );
    let done = DataPaths::models_dir(&dir.path().join("home"), &Default::default())
        .join("nsfw-filter")
        .join("manifest.json");
    let h = host.clone();
    let fetch = thread::spawn(move || h.fetch_nsfw_models());
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while host.models_list().unwrap().waits_for_unmetered.is_empty() && std::time::Instant::now() < end {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(vec!["nsfw-filter".to_string()], host.models_list().unwrap().waits_for_unmetered);
    assert!(!done.exists());
    metered.store(false, Ordering::SeqCst);
    assert!(fetch.join().unwrap());
    assert!(done.is_file());
    assert!(host.models_list().unwrap().waits_for_unmetered.is_empty());
    host.shutdown();
}

#[test]
fn models_put_off_in_setup_count_only_the_files_for_this_pc() {
    let _why = br_testwhy::why!("0.8.0 round 5: after 'Install models later' the Models page showed 5.1 GB beside 'Download Full (2.9 GB)', loaded files for other hardware and said that this PC did not use them; the offer has the size and the files of the set");
    let dir = TempDir::new("later-bytes");
    let models = DataPaths::models_dir(&dir.path().join("home"), &br_contracts::Settings::default());
    let (m, a, b) = (br#"{"id":"ocr"}"#.to_vec(), vec![1u8; 100], vec![2u8; 900]);
    let server = LocalHttpServer::start(vec![
        ("/ocr/manifest.json".to_string(), m.clone()),
        ("/ocr/here.onnx".to_string(), a.clone()),
        ("/ocr/other-pc.onnx".to_string(), b.clone()),
    ].into_iter().collect());
    let comp = Component {
        id: "ocr".to_string(),
        sets: vec!["lite".to_string()],
        bytes: (m.len() + a.len() + b.len()) as u64,
        files: vec![catalog_file("manifest.json", &m), catalog_file("here.onnx", &a), catalog_file("other-pc.onnx", &b)],
    };
    let host = make_test_host(&dir);
    host.set_catalog_for_test(Some(make_test_catalog(&server.base_url(), vec![comp])));
    host.set_on_worker_restart_for_test(Some(Arc::new(|_| {})));
    br_fetch::Selection::update(&models, |s| {
        s.exclude_files.entry("ocr".to_string()).or_default().insert("other-pc.onnx".to_string());
    })
    .unwrap();
    let mut list = br_contracts::ModelFileList::default();
    list.add("ocr", &[]);
    list.later_added.insert("ocr".to_string());
    list.save(&DataPaths::models_needed(&dir.path().join("home"))).unwrap();
    let needed = host.models_list().unwrap().needed;
    assert_eq!(vec![((m.len() + a.len()) as u64, true)], needed.iter().map(|n| (n.bytes, n.later)).collect::<Vec<_>>());
    host.models_download("needed", &mut |_| {}, &CancelToken::none()).unwrap();
    assert!(models.join("ocr").join("here.onnx").is_file() && !models.join("ocr").join("other-pc.onnx").exists());
    assert!(host.models_list().unwrap().needed.is_empty());
    host.shutdown();
}

#[test]
fn an_edition_change_in_setup_with_models_later_downloads_nothing_by_itself() {
    let _why = br_testwhy::why!("F2 0.8.0 Lite sandbox: Setup Full -> Lite with 'Install models later' says that nothing is downloaded now, and the app loaded the whole Lite set 5 s after its start; the set is offered instead, also after a restart, and a change without 'later' still loads it; review L1 to L3: missing text recognition files were loaded 90 s after the start, and the offer outlived a change back or the download");
    let dir = TempDir::new("setup-later");
    let lite_embedder = br_fetch::LITE_EMBEDDER;
    let filter = br_contracts::nsfw::FILTER_COMPONENT;
    let m = |id: &str| format!(r#"{{"id":"{id}"}}"#).into_bytes();
    let parts = [("embeddinggemma-2", "full"), (lite_embedder, "lite"), (filter, "lite"), ("ocr", "lite")];
    let script = b"script";
    let server = LocalHttpServer::start(parts.iter().map(|(id, _)| (format!("/{id}/manifest.json"), m(id))).collect());
    server.set_file("/ocr/rec-th.onnx", script.to_vec());
    let models = DataPaths::models_dir(&dir.path().join("home"), &br_contracts::Settings::default());
    fs::create_dir_all(models.join("embeddinggemma-2")).unwrap();
    fs::write(models.join("embeddinggemma-2").join("manifest.json"), m("embeddinggemma-2")).unwrap();
    let start = || {
        let (core, host) = host_with_core(&dir);
        let comp = |(id, set): (&str, &str)| Component {
            id: id.to_string(),
            sets: vec![set.to_string()],
            bytes: m(id).len() as u64,
            files: vec![catalog_file("manifest.json", &m(id))],
        };
        let mut comps = parts.map(comp).to_vec();
        comps[3].bytes += script.len() as u64;
        comps[3].files.push(catalog_file("rec-th.onnx", script));
        host.set_catalog_for_test(Some(make_test_catalog(&server.base_url(), comps)));
        host.set_on_worker_restart_for_test(Some(Arc::new(|_| {})));
        assert!(core.settings().try_update(&serde_json::json!({ "privacy": { "nsfwFilter": true } })).is_none());
        host
    };
    let host = start();
    host.apply_setup_edition("lite");
    assert!(host.apply_setup_models_later(true));
    host.shutdown();
    drop(host);
    let host = start();
    host.apply_ocr_choice();
    assert!(host.fetch_nsfw_models());
    fs::create_dir_all(models.join("ocr")).unwrap();
    fs::write(models.join("ocr").join("manifest.json"), m("ocr")).unwrap();
    host.fetch_missing_ocr_scripts();
    assert!(server.requests().is_empty(), "{:?}", server.request_paths());
    let offered = || host.models_list().unwrap().needed.into_iter().map(|n| n.id).collect::<Vec<String>>();
    let lite_set = [lite_embedder, filter, "ocr"];
    assert!(lite_set.iter().all(|id| offered().iter().any(|o| o == id)), "{:?}", offered());
    host.apply_setup_edition("full");
    assert!(!offered().contains(&lite_embedder.to_string()), "back to Full: {:?}", offered());
    host.apply_setup_edition("lite");
    assert!(host.apply_setup_models_later(true));
    host.models_download("lite", &mut |_| {}, &CancelToken::none()).unwrap();
    fs::remove_dir_all(models.join(filter)).unwrap();
    assert!(offered().is_empty(), "removed later: {:?}", offered());
    fs::remove_dir_all(models.join(lite_embedder)).unwrap();
    fs::create_dir_all(models.join("embeddinggemma-2")).unwrap();
    fs::write(models.join("embeddinggemma-2").join("manifest.json"), m("embeddinggemma-2")).unwrap();
    assert!(host.apply_setup_models_later(true));
    host.models_download("needed", &mut |_| {}, &CancelToken::none()).unwrap();
    assert!(models.join(lite_embedder).join("manifest.json").is_file());
    assert!(host.models_list().unwrap().needed.is_empty());

    fs::remove_dir_all(models.join(lite_embedder)).unwrap();
    fs::create_dir_all(models.join("embeddinggemma-2")).unwrap();
    fs::write(models.join("embeddinggemma-2").join("manifest.json"), m("embeddinggemma-2")).unwrap();
    assert!(host.apply_setup_models_later(true));
    assert!(host.apply_setup_models_later(false), "Setup was run again without 'later'");
    host.apply_ocr_choice();
    assert!(models.join(lite_embedder).join("manifest.json").is_file(), "the agreed set is loaded");
    let needed = DataPaths::models_needed(&dir.path().join("home"));
    let mut left = br_contracts::ModelFileList::default();
    left.add(filter, &[]);
    left.later_added.insert(filter.to_string());
    left.save(&needed).unwrap();
    assert!(host.apply_setup_models_later(false));
    assert!(br_contracts::ModelFileList::load(&needed).is_empty(), "entries without a mark go too");
    host.shutdown();
}

#[test]
fn a_model_that_the_user_chooses_is_downloaded_on_a_metered_connection() {
    let _why = br_testwhy::why!("D-7 the files of a model that the user chose in the app waited on a metered connection like an automatic download; the user started this download, so it runs");
    let dir = TempDir::new("choice-metered");
    let (_core, host) = host_with_core(&dir);
    let models = DataPaths::models_dir(&dir.path().join("home"), &Default::default());
    let mut names = vec!["manifest.json"];
    names.extend(br_contracts::ocr_models::choice_files());
    let files: HashMap<String, Vec<u8>> =
        names.iter().map(|n| (format!("/ocr/{n}"), n.as_bytes().to_vec())).collect();
    let server = LocalHttpServer::start(files);
    host.set_catalog_for_test(Some(make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "ocr".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string(), "lite".to_string()],
            bytes: 0,
            files: names.iter().map(|n| catalog_file(n, n.as_bytes())).collect(),
        }],
    )));
    fs::create_dir_all(models.join("ocr")).unwrap();
    fs::write(models.join("ocr").join("manifest.json"), b"manifest.json").unwrap();
    host.updater()
        .metered()
        .set_probe_for_test(Arc::new(|| br_agent::host::metered::Connection::Metered), Duration::from_millis(10));
    let on_disk = || fs::read_dir(models.join("ocr")).unwrap().count();
    assert_eq!(1, on_disk());
    let h = host.clone();
    let choice = thread::spawn(move || h.apply_ocr_choice());
    until(|| choice.is_finished(), Duration::from_secs(30));
    assert!(choice.is_finished(), "the chosen model waits");
    assert!(on_disk() > 1);
    assert!(host.models_list().unwrap().waits_for_unmetered.is_empty());
    host.shutdown();
}

#[test]
fn no_connection_of_its_own_before_the_first_run_is_done() {
    let _why = br_testwhy::why!("s20 G1: the update check and the model downloads ran before consent; they wait for consent and the first-run pages, or one day of run time after consent");
    use br_agent::host::agent_host::{first_run_done, time_in_use};
    let day = Duration::from_secs(24 * 60 * 60);
    assert!(!first_run_done(false, "", day * 2));
    assert!(!first_run_done(false, "0.7.0-beta", day * 2));
    assert!(!first_run_done(true, "", Duration::from_secs(600)));
    assert!(first_run_done(true, "0.7.0-beta", Duration::ZERO));
    assert!(first_run_done(true, "", day));

    let now = chrono::Utc::now();
    let hour = Duration::from_secs(3600);
    assert_eq!(time_in_use(hour, None, now), hour);
    assert_eq!(time_in_use(hour, Some(now - chrono::Duration::days(3)), now), day * 3, "a PC that is shut down every night does not wait for ever");
    assert_eq!(time_in_use(hour, Some(now + chrono::Duration::days(3)), now), hour);
}

#[test]
fn the_filter_model_is_not_fetched_after_later_or_uninstall() {
    let _why = br_testwhy::why!("s20 G1: the explicit-image filter was downloaded at every start after Models later or an uninstall; both choices are kept");
    let dir = TempDir::new("nsfw-later");
    let (_core, host) = host_with_core(&dir);
    let home = dir.path().join("home");
    let models = DataPaths::models_dir(&home, &Default::default());
    let manifest = br#"{"id":"x"}"#.to_vec();
    let weights = b"weights".to_vec();
    let comp = |id: &str| Component {
        id: id.to_string(),
        sets: vec!["full".to_string(), "minimal".to_string(), "lite".to_string()],
        bytes: (manifest.len() + weights.len()) as u64,
        files: vec![
            catalog_file("manifest.json", &manifest),
            catalog_file("model.onnx", &weights),
        ],
    };
    host.set_catalog_for_test(Some(make_test_catalog(
        "http://127.0.0.1:9/",
        vec![comp("nsfw-filter"), comp("ner")],
    )));
    assert!(!host.nsfw_fetch_wanted(), "models were left for later");

    let install = |id: &str| {
        fs::create_dir_all(models.join(id)).unwrap();
        fs::write(models.join(id).join("manifest.json"), &manifest).unwrap();
        fs::write(models.join(id).join("model.onnx"), &weights).unwrap();
    };
    install("ner");
    assert!(host.nsfw_fetch_wanted(), "an older install without the filter gets it");
    install("nsfw-filter");
    host.models_remove("nsfw-filter").expect("remove");
    assert!(!host.nsfw_fetch_wanted(), "removed by the user");
    let list = host.models_list().expect("list");
    let state = |id: &str| list.components.iter().find(|c| c.id == id).unwrap().state.clone();
    assert_eq!("missing", state("nsfw-filter"));
    host.shutdown();
}

#[test]
fn prune_after_bench_keeps_used_nsfw_precision() {
    let _why = br_testwhy::why!("X1g (302987b): prune_stale_models respects explicit privacy.nsfwPrecision overrides and, on auto after benchmark, prunes unused NSFW precision files (agents.md 3.2)");
    let dir = TempDir::new("prune-nsfw-prec");
    let (core, host) = host_with_core(&dir);
    let home = dir.path().join("home");
    let models = DataPaths::models_dir(&home, &Default::default());
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![Component {
            id: "nsfw-filter".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string(), "lite".to_string()],
            bytes: 3,
            files: vec![
                catalog_file("manifest.json", b"{}"),
                catalog_file("model.int8.onnx", b"i8"),
                catalog_file("model.fp32.onnx", b"f32"),
            ],
        }],
    );
    host.set_catalog_for_test(Some(catalog.clone()));
    fs::create_dir_all(models.join("nsfw-filter")).unwrap();
    for f in ["manifest.json", "model.int8.onnx", "model.fp32.onnx"] {
        fs::write(models.join("nsfw-filter").join(f), f.as_bytes()).unwrap();
    }
    let mut used = br_contracts::ModelFileList::default();
    used.set("nsfw-filter", &["model.int8.onnx"]);
    fs::create_dir_all(home.join("cache")).unwrap();
    used.save(&DataPaths::models_used(&home)).unwrap();

    assert!(
        core.settings()
            .try_update(&serde_json::json!({ "privacy": { "nsfwPrecision": "fp16" } }))
            .is_none()
    );
    host.prune_stale_models();
    assert!(models.join("nsfw-filter").join("model.fp32.onnx").is_file());

    assert!(
        core.settings()
            .try_update(&serde_json::json!({ "privacy": { "nsfwPrecision": "auto" } }))
            .is_none()
    );
    mark_benchmarked(&home);
    host.prune_stale_models();
    assert!(models.join("nsfw-filter").join("model.int8.onnx").is_file());
    assert!(!models.join("nsfw-filter").join("model.fp32.onnx").exists());
    host.shutdown();
}

#[test]
fn every_model_choice_uses_the_benchmarked_embedding_precision() {
    let _why = br_testwhy::why!("F6: only prune_after_bench knew the embedding precision the benchmark picked, so applying the OCR choice or a download brought the other precision back into the selection; embedding_keep reads it from the device cache itself");
    let dir = TempDir::new("emb-precision");
    let (_core, host) = host_with_core(&dir);
    let home = dir.path().join("home");
    let models = DataPaths::models_dir(&home, &Default::default());
    let id = br_contracts::embedding_models::COMPONENT_FULL;
    let mut names = vec!["manifest.json"];
    names.extend(br_contracts::embedding_models::choice_files(false));
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![Component {
            id: id.to_string(),
            sets: vec!["full".to_string()],
            bytes: 1,
            files: names.iter().map(|p| catalog_file(p, p.as_bytes())).collect(),
        }],
    );
    host.set_catalog_for_test(Some(catalog));
    fs::create_dir_all(models.join(id)).unwrap();
    for n in &names {
        fs::write(models.join(id).join(n), n.as_bytes()).unwrap();
    }
    fs::create_dir_all(home.join("cache")).unwrap();
    let cache = DataPaths::device_cache(&home);
    fs::write(
        &cache,
        r#"{"chosen":{"device":"CPU","deviceId":"CPU","ep":"CPU","model":"embeddinggemma-2","precision":"int8"}}"#,
    )
    .unwrap();
    let set_age = |s: i64| {
        let now = std::time::SystemTime::now();
        let at = if s < 0 { now - Duration::from_secs(600) } else { now + Duration::from_secs(60) };
        fs::File::options().write(true).open(&cache).unwrap().set_modified(at).unwrap();
    };
    mark_benchmarked(&home);
    let excluded = || {
        br_fetch::Selection::load(&models)
            .exclude_files
            .get(id)
            .cloned()
            .unwrap_or_default()
    };

    set_age(-1);
    host.apply_ocr_choice();
    assert!(excluded().is_empty(), "a benchmark older than the install did not measure it");

    set_age(1);
    host.apply_ocr_choice();
    let out = excluded();
    assert!(out.contains("text.fp16.onnx") && out.contains("vision.fp16.onnx"), "{out:?}");
    assert!(!out.contains("text.int8.onnx"), "{out:?}");
    host.shutdown();
}

#[test]
fn each_edition_uses_its_own_benchmarked_precision() {
    let _why = br_testwhy::why!("F6 review: the precision came from the newest device cache entry whatever model it measured, so after a Lite benchmark the Full edition was pruned to the Lite precision; embedding_keep takes the entry of the edition it judges, from others too");
    let dir = TempDir::new("emb-precision-edition");
    let (_core, host) = host_with_core(&dir);
    let home = dir.path().join("home");
    let models = DataPaths::models_dir(&home, &Default::default());
    let id = br_contracts::embedding_models::COMPONENT_FULL;
    let mut names = vec!["manifest.json"];
    names.extend(br_contracts::embedding_models::choice_files(false));
    host.set_catalog_for_test(Some(make_test_catalog(
        "http://127.0.0.1:1/",
        vec![Component {
            id: id.to_string(),
            sets: vec!["full".to_string()],
            bytes: 1,
            files: names.iter().map(|p| catalog_file(p, p.as_bytes())).collect(),
        }],
    )));
    fs::create_dir_all(models.join(id)).unwrap();
    for n in &names {
        fs::write(models.join(id).join(n), n.as_bytes()).unwrap();
    }
    fs::create_dir_all(home.join("cache")).unwrap();
    let at = |min: i64| (chrono::Utc::now() + chrono::Duration::minutes(min)).to_rfc3339();
    let entry = |model: &str, precision: &str, written: String| {
        serde_json::json!({
            "chosen": { "device": "CPU", "deviceId": "CPU", "ep": "CPU", "model": model, "precision": precision },
            "writtenUtc": written,
        })
    };
    let excluded = |others: Vec<serde_json::Value>| {
        let mut top = entry(br_contracts::embedding_models::COMPONENT_LITE, "fp16", at(2));
        top["others"] = others.into();
        fs::write(DataPaths::device_cache(&home), top.to_string()).unwrap();
        host.apply_ocr_choice();
        br_fetch::Selection::load(&models)
            .exclude_files
            .get(id)
            .cloned()
            .unwrap_or_default()
    };
    mark_benchmarked(&home);

    assert!(excluded(vec![]).is_empty(), "Full was not measured");
    assert!(
        excluded(vec![entry(id, "int8", at(-10))]).is_empty(),
        "Full was installed again after its benchmark"
    );
    let out = excluded(vec![entry(id, "int8", at(1))]);
    assert!(out.contains("text.fp16.onnx") && !out.contains("text.int8.onnx"), "{out:?}");
    host.shutdown();
}

#[test]
fn prune_after_bench_keeps_the_files_the_pick_caches_name() {
    let _why = br_testwhy::why!("edaf4e3: post-bench pruning deleted files chosen in ner-device.json and ocr-device.json pick caches; prune_stale_models must retain picked NER and OCR files (agents.md 5)");
    let dir = TempDir::new("prune-picks");
    let (_core, host) = host_with_core(&dir);
    let home = dir.path().join("home");
    let models = DataPaths::models_dir(&home, &Default::default());
    let file = |p: &str| catalog_file(p, p.as_bytes());
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            Component {
                id: "ner".to_string(),
                sets: vec!["full".to_string()],
                bytes: 1,
                files: vec![file("manifest.json"), file("model.onnx"), file("model.int8.onnx")],
            },
            Component {
                id: "ocr".to_string(),
                sets: vec!["full".to_string()],
                bytes: 1,
                files: vec![
                    file("manifest.json"),
                    file("dict-vi.txt"),
                    file("rec-br.onnx"),
                    file("rec-br.fp16.onnx"),
                    file("rec-br.int8.onnx"),
                ],
            },
        ],
    );
    host.set_catalog_for_test(Some(catalog.clone()));
    for c in &catalog.components {
        fs::create_dir_all(models.join(&c.id)).unwrap();
        for f in &c.files {
            fs::write(models.join(&c.id).join(&f.path), f.path.as_bytes()).unwrap();
        }
    }
    let key = br_contracts::model_pick::PickKey::default();
    let cand = |class: &str, precision: &str, device: &str| br_contracts::model_pick::PickCandidate {
        class: class.into(),
        precision: Some(precision.into()),
        device: device.into(),
        class_rank: 2,
        cost: 50.0,
        mem_mb: None,
        ok: true,
        headroom_ok: true,
        capped: false,
    };
    let ner = br_contracts::model_pick::ModelPick::of("ner", &cand("ner", "fp32", "cpu"), 150.0, key.clone(), "t".into());
    br_contracts::model_pick::write_pick(&DataPaths::ner_cache(&home), &ner).unwrap();
    let ocr = br_contracts::model_pick::ModelPick::of("ocr", &cand("medium", "fp16", "gpu"), 900.0, key, "t".into());
    br_contracts::model_pick::write_pick(&DataPaths::ocr_cache(&home), &ocr).unwrap();
    host.prune_stale_models();
    assert!(models.join("ner").join("model.onnx").is_file(), "NER pick kept");
    assert!(models.join("ocr").join("rec-br.fp16.onnx").is_file(), "OCR pick kept");
    assert!(models.join("ocr").join("dict-vi.txt").is_file());
    host.shutdown();
}

#[test]
fn prune_keeps_the_bench_picks_even_when_settings_name_other_files() {
    let _why = br_testwhy::why!("3c478fd: pruning deleted benchmark-picked OCR and NSFW files when settings named another override; prune_stale_models must keep both benchmark picks and settings-named files");
    let dir = TempDir::new("prune-picks-explicit");
    let (core, host) = host_with_core(&dir);
    let home = dir.path().join("home");
    let models = DataPaths::models_dir(&home, &Default::default());
    let file = |p: &str| catalog_file(p, p.as_bytes());
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            Component {
                id: "ocr".to_string(),
                sets: vec!["full".to_string()],
                bytes: 1,
                files: [
                    "manifest.json",
                    "dict-vi.txt",
                    "dict-2.txt",
                    "rec-br.onnx",
                    "rec-br.fp16.onnx",
                    "rec-br.int8.onnx",
                    "rec-br-lite.onnx",
                    "rec-br-lite.fp16.onnx",
                    "rec-br-lite.int8.onnx",
                ]
                .iter()
                .map(|f| file(f))
                .collect(),
            },
            Component {
                id: "nsfw-filter".to_string(),
                sets: vec!["full".to_string()],
                bytes: 1,
                files: ["manifest.json", "model.fp32.onnx", "model.fp16.onnx", "model.int8.onnx"]
                    .iter()
                    .map(|f| file(f))
                    .collect(),
            },
        ],
    );
    host.set_catalog_for_test(Some(catalog.clone()));
    for c in &catalog.components {
        fs::create_dir_all(models.join(&c.id)).unwrap();
        for f in &c.files {
            fs::write(models.join(&c.id).join(&f.path), f.path.as_bytes()).unwrap();
        }
    }
    assert!(
        core.settings()
            .try_update(&serde_json::json!({ "ocr": { "model": "medium", "precision": "fp32", "device": "cpu" } }))
            .is_none()
    );
    let mut used = br_contracts::ModelFileList::default();
    used.add("nsfw-filter", &["model.fp32.onnx"]);
    used.add("ocr", &["rec-br.onnx", "dict-vi.txt"]);
    used.save(&DataPaths::models_used(&home)).unwrap();
    let cand = br_contracts::model_pick::PickCandidate {
        class: "lite".into(),
        precision: Some("fp32".into()),
        device: "gpu".into(),
        class_rank: 1,
        cost: 50.0,
        mem_mb: None,
        ok: true,
        headroom_ok: true,
        capped: false,
    };
    let ocr = br_contracts::model_pick::ModelPick::of("ocr", &cand, 900.0, Default::default(), "t".into());
    br_contracts::model_pick::write_pick(&DataPaths::ocr_cache(&home), &ocr).unwrap();
    fs::write(DataPaths::nsfw_cache(&home), r#"{"chosen":{"deviceId":"GPU","ep":"OV","precision":"fp16","ms":197.0},"rows":[]}"#).unwrap();
    mark_benchmarked(&home);
    host.prune_stale_models();
    let ocr_dir = models.join("ocr");
    assert!(ocr_dir.join("rec-br-lite.onnx").is_file(), "OCR pick kept");
    assert!(ocr_dir.join("dict-vi.txt").is_file(), "the pick's dictionary kept");
    assert!(ocr_dir.join("rec-br.onnx").is_file(), "the file the settings name kept");
    assert!(!ocr_dir.join("rec-br-lite.int8.onnx").is_file(), "unpicked versions go");
    let nsfw = models.join("nsfw-filter");
    assert!(nsfw.join("model.fp16.onnx").is_file(), "NSFW pick kept");
    assert!(!nsfw.join("model.int8.onnx").is_file());
    host.shutdown();
}

#[test]
fn siglip_not_pruned_when_chosen() {
    let _why = br_testwhy::why!("X3a (1a19709): setting inference.embeddingModel to siglip2 must prevent prune_stale_models from deleting siglip2-base even when device.json names embeddinggemma-2 (agents.md 3.2)");
    let dir = TempDir::new("siglip-keep-x3a");
    let (core, host) = host_with_core(&dir);
    let home = dir.path().join("home");
    let models = DataPaths::models_dir(&home, &Default::default());
    let file = |p: &str| catalog_file(p, p.as_bytes());
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            Component {
                id: "embeddinggemma-2".to_string(),
                sets: vec!["full".to_string()],
                bytes: 1,
                files: vec![file("manifest.json")],
            },
            Component {
                id: "siglip2-base".to_string(),
                sets: vec!["full".to_string()],
                bytes: 1,
                files: vec![file("manifest.json"), file("text.onnx")],
            },
        ],
    );
    host.set_catalog_for_test(Some(catalog.clone()));
    for c in &catalog.components {
        fs::create_dir_all(models.join(&c.id)).unwrap();
        for f in &c.files {
            fs::write(models.join(&c.id).join(&f.path), f.path.as_bytes()).unwrap();
        }
    }
    fs::create_dir_all(home.join("cache")).unwrap();
    fs::write(
        DataPaths::device_cache(&home),
        r#"{"chosen":{"device":"CPU","deviceId":"CPU","ep":"CPU","model":"embeddinggemma-2"}}"#,
    )
    .unwrap();

    assert!(
        core.settings()
            .try_update(&serde_json::json!({ "inference": { "embeddingModel": "siglip2" } }))
            .is_none()
    );
    host.prune_stale_models();

    assert!(models.join("siglip2-base").is_dir());
    assert!(models.join("siglip2-base").join("text.onnx").is_file());
    host.shutdown();
}

fn host_with_core(
    dir: &TempDir,
) -> (Arc<br_core::CoreHost>, Arc<br_agent::host::AgentHost>) {
    let home = dir.path().join("home");
    let install = dir.path().join("install");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&install).unwrap();
    let core = br_core::CoreHost::create_with_hello_probe(
        br_contracts::CoreHostOptions {
            home: home.clone(),
            install_dir: install.clone(),
        },
        false,
    );
    let host = br_agent::host::AgentHost::new(
        Arc::clone(&core),
        br_agent::host::AgentOptions {
            install_dir: install,
            home,
            autostart: false,
        },
    );
    (core, host)
}

#[test]
fn saved_settings_record_the_files_they_need_at_once() {
    let _why = br_testwhy::why!("C-5/D-1 (94a0082): saving settings that select an uninstalled variant did not surface needed downloads until restart; record_settings_needs must write models-needed.json at once");
    use br_agent::host::{AgentHost, AgentOptions};
    use br_contracts::CoreHostOptions;
    use br_core::CoreHost;
    let dir = TempDir::new("settings-needs-on-save");
    let home = dir.path().join("home");
    let install = dir.path().join("install");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&install).unwrap();
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: home.clone(),
            install_dir: install.clone(),
        },
        false,
    );
    let patch = serde_json::json!({
        "ocr": { "enabled": true },
        "inference": { "nerPrecision": "int8" }
    });
    assert!(core.settings().try_update(&patch).is_none());
    let host = AgentHost::new(
        core,
        AgentOptions {
            install_dir: install,
            home: home.clone(),
            autostart: false,
        },
    );
    let manifest = br#"{"id":"ner"}"#.to_vec();
    let full = b"ner-full".to_vec();
    let int8 = b"ner-int8".to_vec();
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![Component {
            id: "ner".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string(), "lite".to_string()],
            bytes: 0,
            files: vec![
                catalog_file("manifest.json", &manifest),
                catalog_file("model.onnx", &full),
                catalog_file("model.int8.onnx", &int8),
            ],
        }],
    );
    host.set_catalog_for_test(Some(catalog));
    let models = DataPaths::models_dir(&home, &Default::default());
    fs::create_dir_all(models.join("ner")).unwrap();
    fs::write(models.join("ner").join("manifest.json"), &manifest).unwrap();
    fs::write(models.join("ner").join("model.onnx"), &full).unwrap();
    assert!(host.models_list().unwrap().needed.is_empty());

    host.record_settings_needs_for_test();
    let recorded = br_contracts::ModelFileList::load(&DataPaths::models_needed(&home));
    let ner: Vec<&str> = recorded.components["ner"].iter().map(String::as_str).collect();
    assert_eq!(vec!["model.int8.onnx"], ner);
    let list = host.models_list().unwrap();
    assert_eq!(1, list.needed.len());
    assert_eq!("ner", list.needed[0].id);
    assert_eq!(int8.len() as u64, list.needed[0].bytes);
    host.shutdown();
}

fn mark_benchmarked(home: &std::path::Path) {
    let path = DataPaths::balance_cache(home);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let rows: Vec<serde_json::Value> = ["embedder", "ocr", "ner", "nsfw", "whisper"]
        .iter()
        .map(|k| serde_json::json!({ "kind": k }))
        .collect();
    fs::write(&path, serde_json::json!({ "key": "test", "rows": rows }).to_string()).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(120))
        .unwrap();
}

#[test]
fn variants_stay_until_a_benchmark_measured_them() {
    let _why = br_testwhy::why!("6d3b2ed: benchmarked_kinds returns empty before benchmarking and skips any kind whose manifest is newer than balance-cache so new variants are not pruned before measurement");
    use br_agent::host::models::benchmarked_kinds;
    let dir = TempDir::new("bench-gate");
    let home = dir.path().join("home");
    let models = home.join("models");
    for id in ["ocr", "whisper-base"] {
        fs::create_dir_all(models.join(id)).unwrap();
        fs::write(models.join(id).join("manifest.json"), b"{}").unwrap();
    }
    assert!(benchmarked_kinds(&home, &models).is_empty(), "no benchmark yet: nothing is pruned");

    mark_benchmarked(&home);
    let kinds = benchmarked_kinds(&home, &models);
    assert!(kinds.iter().any(|k| k == "ocr") && kinds.iter().any(|k| k == "whisper"));

    let later = std::time::SystemTime::now() + Duration::from_secs(600);
    fs::File::options()
        .write(true)
        .open(models.join("ocr").join("manifest.json"))
        .unwrap()
        .set_modified(later)
        .unwrap();
    let kinds = benchmarked_kinds(&home, &models);
    assert!(!kinds.iter().any(|k| k == "ocr"), "OCR installed after the benchmark waits for the next one");
    assert!(kinds.iter().any(|k| k == "whisper"));
}

#[test]
fn rows_from_a_model_load_do_not_count_as_a_benchmark() {
    let _why = br_testwhy::why!("B4b after a cancelled benchmark the next start deleted versions of the search model, because rows that the worker measured while it loaded the model counted as a finished benchmark; the worker marks them and they do not count");
    use br_agent::host::models::benchmarked_kinds;
    let dir = TempDir::new("bench-at-load");
    let home = dir.path().join("home");
    let models = home.join("models");
    mark_benchmarked(&home);
    assert_eq!(5, benchmarked_kinds(&home, &models).len());
    let path = DataPaths::balance_cache(&home);
    let mut v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    v["atLoad"] = serde_json::json!(["embedder"]);
    fs::write(&path, v.to_string()).unwrap();
    let kinds = benchmarked_kinds(&home, &models);
    assert_eq!(4, kinds.len());
    assert!(!kinds.iter().any(|k| k == "embedder"));
}

#[test]
fn rebenchmark_brings_back_every_version_of_installed_models_but_not_siglip() {
    let _why = br_testwhy::why!("6c8cfd4: variant_components includes every variant of installed models (including sibling Whisper models) while excluding siglip2-base, uninstalled models, and Full-only sets in Lite");
    use br_agent::host::models::{variant_components, variant_missing_bytes};
    let dir = TempDir::new("variants");
    let models = dir.path().join("models");
    let comp = |id: &str, sets: &[&str], files: &[(&str, &[u8])]| Component {
        id: id.to_string(),
        sets: sets.iter().map(|s| s.to_string()).collect(),
        bytes: files.iter().map(|(_, d)| d.len() as u64).sum(),
        files: files.iter().map(|(p, d)| catalog_file(p, d)).collect(),
    };
    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            comp("ocr", &["full", "lite"], &[("manifest.json", b"{}"), ("rec.onnx", b"fp32-rec"), ("rec.int8.onnx", b"int8")]),
            comp("whisper-large-v3-turbo", &["full"], &[("manifest.json", b"{}"), ("w.onnx", b"large")]),
            comp("whisper-base", &["full"], &[("manifest.json", b"{}"), ("w.onnx", b"base-model")]),
            comp("siglip2-base", &["full"], &[("manifest.json", b"{}"), ("s.onnx", b"siglip")]),
            comp("ner", &["full"], &[("manifest.json", b"{}"), ("model.onnx", b"ner")]),
        ],
    );
    for (id, files) in [("ocr", vec![("manifest.json", &b"{}"[..]), ("rec.int8.onnx", b"int8")]), ("whisper-large-v3-turbo", vec![("manifest.json", b"{}"), ("w.onnx", b"large")])] {
        fs::create_dir_all(models.join(id)).unwrap();
        for (f, d) in files {
            fs::write(models.join(id).join(f), d).unwrap();
        }
    }
    let ids: Vec<&str> = variant_components(&models, &catalog, false).iter().map(|c| c.id.as_str()).collect();
    assert!(ids.contains(&"ocr") && ids.contains(&"whisper-large-v3-turbo") && ids.contains(&"whisper-base"));
    assert!(!ids.contains(&"siglip2-base"), "SigLIP only when the search model cannot run");
    assert!(!ids.contains(&"ner"), "models the user never installed are not added");
    assert_eq!(
        (b"fp32-rec".len() + b"{}".len() + b"base-model".len()) as u64,
        variant_missing_bytes(&models, &catalog, false)
    );
    let lite: Vec<&str> = variant_components(&models, &catalog, true).iter().map(|c| c.id.as_str()).collect();
    assert_eq!(vec!["ocr"], lite);
}

#[test]
fn the_automatic_edition_download_leaves_a_removed_model_out() {
    let _why = br_testwhy::why!("R4 finishing an interrupted edition switch on its own brought back a model the user had removed; the automatic download skips removed models");
    let dir = TempDir::new("edition-removed");
    let (core, host) = host_with_core(&dir);
    assert!(core.settings().try_update(&serde_json::json!({ "privacy": { "nsfwLevel": "strongest" } })).is_none());
    let filter = br_contracts::nsfw::FILTER_COMPONENT;
    let m = |id: &str| format!(r#"{{"id":"{id}"}}"#).into_bytes();
    let ids = ["silero-vad", filter];
    let server = LocalHttpServer::start(ids.iter().map(|id| (format!("/{id}/manifest.json"), m(id))).collect());
    let comp = |id: &str| Component {
        id: id.to_string(),
        sets: vec!["full".to_string()],
        bytes: m(id).len() as u64,
        files: vec![catalog_file("manifest.json", &m(id))],
    };
    host.set_catalog_for_test(Some(make_test_catalog(&server.base_url(), ids.map(comp).to_vec())));
    host.set_on_worker_restart_for_test(Some(Arc::new(|_| {})));
    let models = DataPaths::models_dir(&dir.path().join("home"), &br_contracts::Settings::default());
    br_fetch::Selection::update(&models, |s| {
        s.removed_components.insert(filter.to_string());
    })
    .unwrap();
    let has = |id: &str| models.join(id).join("manifest.json").is_file();

    host.models_download("edition", &mut |_| {}, &CancelToken::none()).unwrap();
    assert!(has("silero-vad") && !has(filter));
    assert!(br_fetch::Selection::load(&models).removed_components.contains(filter));

    host.models_download("full", &mut |_| {}, &CancelToken::none()).unwrap();
    assert!(has(filter), "a download the user starts brings it back");
    host.shutdown();
}

#[test]
fn a_removed_lite_model_does_not_keep_the_full_only_models() {
    let _why = br_testwhy::why!("R4 after an automatic Lite download that left a removed model out, the Full-only models stayed on disk for good; a removed model counts as done when stale models are looked for");
    let dir = TempDir::new("edition-removed-prune");
    let host = make_test_host(&dir);
    host.apply_setup_edition("lite");
    let filter = br_contracts::nsfw::FILTER_COMPONENT;
    let lite_embedder = br_fetch::LITE_EMBEDDER;
    let m = |id: &str| format!(r#"{{"id":"{id}"}}"#).into_bytes();
    let parts = [
        ("embeddinggemma-2", "full"),
        ("siglip2-base", "full"),
        (filter, "lite"),
        (lite_embedder, "lite"),
    ];
    let server =
        LocalHttpServer::start(parts.iter().map(|(id, _)| (format!("/{id}/manifest.json"), m(id))).collect());
    let comp = |(id, set): (&str, &str)| Component {
        id: id.to_string(),
        sets: vec![set.to_string()],
        bytes: m(id).len() as u64,
        files: vec![catalog_file("manifest.json", &m(id))],
    };
    let catalog = make_test_catalog(&server.base_url(), parts.map(comp).to_vec());
    host.set_catalog_for_test(Some(catalog.clone()));
    host.set_on_worker_restart_for_test(Some(Arc::new(|_| {})));
    let models = DataPaths::models_dir(&dir.path().join("home"), &br_contracts::Settings::default());
    for id in ["embeddinggemma-2", "siglip2-base"] {
        fs::create_dir_all(models.join(id)).unwrap();
        fs::write(models.join(id).join("manifest.json"), m(id)).unwrap();
    }
    let remove = |id: &str| {
        br_fetch::Selection::update(&models, |s| {
            s.removed_components.insert(id.to_string());
        })
        .unwrap();
    };
    let has = |id: &str| models.join(id).join("manifest.json").is_file();
    remove(filter);
    remove(lite_embedder);
    assert_eq!(
        vec!["siglip2-base".to_string()],
        br_agent::host::models::stale_components(&models, &catalog, br_contracts::Edition::Lite),
        "the Full search model stays until the Lite one is there"
    );
    br_fetch::Selection::update(&models, |s| {
        s.removed_components.remove(lite_embedder);
    })
    .unwrap();

    host.models_download("edition", &mut |_| {}, &CancelToken::none()).unwrap();
    assert!(has(lite_embedder) && !has(filter));
    assert!(!has("siglip2-base") && !has("embeddinggemma-2"));
    host.shutdown();
}

#[test]
fn a_download_the_agent_started_shows_its_progress_and_can_be_stopped_h22() {
    let _why = br_testwhy::why!("sweep21 H22: while the agent fetched models on its own the Models page was grey without a reason, a progress or a way to stop it; models list names the download and models cancel ends it, without another try until the next start");
    let dir = TempDir::new("agent-download");
    let manifest = br#"{"id":"nsfw-filter"}"#.to_vec();
    let weights = vec![7u8; 8192];
    let mut files = HashMap::new();
    files.insert("/nsfw-filter/manifest.json".to_string(), manifest.clone());
    files.insert("/nsfw-filter/model.fp32.onnx".to_string(), weights.clone());
    let server = LocalHttpServer::start(files);
    server.set_slow("/nsfw-filter/model.fp32.onnx", 512, Duration::from_millis(1000));
    let (core, host) = host_with_core(&dir);
    host.set_catalog_for_test(Some(make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "nsfw-filter".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string(), "lite".to_string()],
            bytes: (manifest.len() + weights.len()) as u64,
            files: vec![
                catalog_file("manifest.json", &manifest),
                catalog_file("model.fp32.onnx", &weights),
            ],
        }],
    )));
    assert!(
        core.settings()
            .try_update(&serde_json::json!({ "privacy": { "nsfwFilter": true, "nsfwLevel": "strongest" } }))
            .is_none()
    );
    assert!(host.models_list().unwrap().agent_download.is_none());
    assert!(host.models_cancel().unwrap().agent_download.is_none(), "nothing to stop");
    let h = host.clone();
    let fetch = thread::spawn(move || h.fetch_nsfw_models());
    let running = || host.models_list().unwrap().agent_download;
    assert!(until(
        || running().is_some_and(|d| d.progress.phase == "downloading"),
        Duration::from_secs(20)
    ));
    let d = running().unwrap();
    assert_eq!("nsfw-filter", d.target);
    assert_eq!((manifest.len() + weights.len()) as u64, d.progress.total_bytes);
    host.models_cancel().unwrap();
    assert!(until(|| fetch.is_finished(), Duration::from_secs(15)));
    assert!(fetch.join().unwrap(), "a download the user stopped is not tried again");
    let list = host.models_list().unwrap();
    assert!(list.agent_download.is_none() && !list.downloading);
    assert_ne!("installed", list.components[0].state);
    host.shutdown();
}

#[test]
fn a_cancelled_edition_download_stays_cancelled_until_the_edition_changes_h22() {
    let _why = br_testwhy::why!("H22 review L5: an edition download that the user had cancelled came back as soon as the OCR model, a device or a precision changed; only another edition starts it again");
    let dir = TempDir::new("edition-cancel");
    let (core, host) = host_with_core(&dir);
    let m = |id: &str| format!(r#"{{"id":"{id}"}}"#).into_bytes();
    let ids = ["embeddinggemma-2", br_fetch::LITE_EMBEDDER];
    let server = LocalHttpServer::start(ids.iter().map(|id| (format!("/{id}/manifest.json"), m(id))).collect());
    server.set_slow("/embeddinggemma-2/manifest.json", 4, Duration::from_millis(1500));
    let comp = |id: &str| Component {
        id: id.to_string(),
        sets: vec![if id == br_fetch::LITE_EMBEDDER { "lite" } else { "full" }.to_string()],
        bytes: m(id).len() as u64,
        files: vec![catalog_file("manifest.json", &m(id))],
    };
    host.set_catalog_for_test(Some(make_test_catalog(&server.base_url(), ids.map(comp).to_vec())));
    host.set_on_worker_restart_for_test(Some(Arc::new(|_| {})));
    host.updater()
        .metered()
        .set_probe_for_test(Arc::new(|| br_agent::host::metered::Connection::Free), Duration::from_millis(50));
    let models = DataPaths::models_dir(&dir.path().join("home"), &br_contracts::Settings::default());
    fs::create_dir_all(models.join(br_fetch::LITE_EMBEDDER)).unwrap();
    fs::write(models.join(br_fetch::LITE_EMBEDDER).join("manifest.json"), m(br_fetch::LITE_EMBEDDER)).unwrap();
    let full = models.join("embeddinggemma-2").join("manifest.json");

    let h = host.clone();
    let choice = thread::spawn(move || h.apply_ocr_choice());
    let running = || host.models_list().unwrap().agent_download.is_some_and(|d| d.progress.phase == "downloading");
    assert!(until(running, Duration::from_secs(20)));
    host.models_cancel().unwrap();
    assert!(until(|| choice.is_finished(), Duration::from_secs(20)));
    let asked = server.request_paths().len();
    host.apply_ocr_choice();
    assert_eq!(asked, server.request_paths().len(), "another choice does not start it again");
    assert!(!full.exists());

    for edition in ["lite", "full"] {
        assert!(core.settings().try_update(&serde_json::json!({ "inference": { "edition": edition } })).is_none());
        host.apply_ocr_choice();
    }
    assert!(full.is_file(), "another edition starts it");
    host.shutdown();
}

#[test]
fn an_edition_set_waits_for_a_running_download_b12() {
    let _why = br_testwhy::why!("S21-B12: the models of a changed edition were not fetched until the next start when another model download was running at that moment; the edition download waits for it");
    let dir = TempDir::new("edition-busy");
    let host = make_test_host(&dir);
    let m = |id: &str| format!(r#"{{"id":"{id}"}}"#).into_bytes();
    let ids = ["embeddinggemma-2", br_fetch::LITE_EMBEDDER, "silero-vad"];
    let server = LocalHttpServer::start(ids.iter().map(|id| (format!("/{id}/manifest.json"), m(id))).collect());
    server.set_slow("/silero-vad/manifest.json", 4, Duration::from_millis(300));
    let comp = |id: &str| Component {
        id: id.to_string(),
        sets: vec![if id == br_fetch::LITE_EMBEDDER { "lite" } else { "full" }.to_string()],
        bytes: m(id).len() as u64,
        files: vec![catalog_file("manifest.json", &m(id))],
    };
    host.set_catalog_for_test(Some(make_test_catalog(&server.base_url(), ids.map(comp).to_vec())));
    host.set_on_worker_restart_for_test(Some(Arc::new(|_| {})));
    host.updater()
        .metered()
        .set_probe_for_test(Arc::new(|| br_agent::host::metered::Connection::Free), Duration::from_millis(50));
    let models = DataPaths::models_dir(&dir.path().join("home"), &br_contracts::Settings::default());
    fs::create_dir_all(models.join(br_fetch::LITE_EMBEDDER)).unwrap();
    fs::write(models.join(br_fetch::LITE_EMBEDDER).join("manifest.json"), m(br_fetch::LITE_EMBEDDER)).unwrap();

    let h = host.clone();
    let by_user = thread::spawn(move || h.models_download("silero-vad", &mut |_| {}, &CancelToken::none()));
    assert!(until(|| host.is_busy_for_auto_update(), Duration::from_secs(10)));
    let h = host.clone();
    let choice = thread::spawn(move || h.apply_ocr_choice());
    assert!(until(|| choice.is_finished(), Duration::from_secs(60)));
    by_user.join().unwrap().unwrap();
    assert!(models.join("embeddinggemma-2").join("manifest.json").is_file());
    host.shutdown();
}

#[test]
fn an_automatic_model_download_that_failed_is_tried_again() {
    let _why = br_testwhy::why!("S21-B12: an automatic download of the explicit-image filter that ended offline or failed was logged as fetched and never tried again until the next start, because models_download reports the end only through its progress events");
    let dir = TempDir::new("fetch-nsfw-fail");
    let manifest = br#"{"id":"nsfw-filter"}"#.to_vec();
    let weights = b"nsfw-cnn-bytes".to_vec();
    let server = LocalHttpServer::start(HashMap::new());
    let (core, host) = host_with_core(&dir);
    host.set_catalog_for_test(Some(make_test_catalog(
        &server.base_url(),
        vec![Component {
            id: "nsfw-filter".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string(), "lite".to_string()],
            bytes: (manifest.len() + weights.len()) as u64,
            files: vec![
                catalog_file("manifest.json", &manifest),
                catalog_file("model.fp32.onnx", &weights),
            ],
        }],
    )));
    assert!(
        core.settings()
            .try_update(&serde_json::json!({ "privacy": { "nsfwFilter": true, "nsfwLevel": "strongest" } }))
            .is_none()
    );
    assert!(!host.fetch_nsfw_models(), "a failed download is no success");
    server.set_file("/nsfw-filter/manifest.json", manifest);
    server.set_file("/nsfw-filter/model.fp32.onnx", weights);
    assert!(host.fetch_nsfw_models());
    host.shutdown();
}

#[test]
fn the_edition_question_names_the_bytes_the_switch_downloads() {
    let _why = br_testwhy::why!("L80-31: the question Lite -> Full said Download: 0.0 MB and then 547 MB came, because a model with one of its two versions counted as nothing left; the set sizes count every file the download fetches, with the selection the switch makes");
    for (name, on_disk, measured) in [("fp16-only", true, false), ("left-out-version", false, true)] {
        let dir = TempDir::new(&format!("edition-size-{name}"));
        let home = dir.path().join("home");
        let host = make_test_host(&dir);
        host.apply_setup_edition("lite");
        let manifest = br#"{"id":"embeddinggemma-2"}"#.to_vec();
        let data: Vec<(&str, Vec<u8>)> = vec![
            ("text.fp16.onnx", vec![1; 700]),
            ("text.int8.onnx", vec![2; 500]),
            ("vision.fp16.onnx", vec![3; 900]),
            ("vision.int8.onnx", vec![4; 600]),
            ("nsfw_head.fp32.onnx", vec![5; 40]),
            ("nsfw_head.int8.onnx", vec![6; 30]),
            ("manifest.json", manifest),
        ];
        let server = LocalHttpServer::start(
            data.iter().map(|(f, d)| (format!("/embeddinggemma-2/{f}"), d.clone())).collect(),
        );
        host.set_catalog_for_test(Some(make_test_catalog(
            &server.base_url(),
            vec![Component {
                id: "embeddinggemma-2".to_string(),
                sets: vec!["full".to_string()],
                bytes: data.iter().map(|(_, d)| d.len() as u64).sum(),
                files: data.iter().map(|(f, d)| catalog_file(f, d)).collect(),
            }],
        )));
        host.set_on_worker_restart_for_test(Some(Arc::new(|_| {})));
        let models = DataPaths::models_dir(&home, &br_contracts::Settings::default());
        let int8 = |f: &str| f.contains(".int8.");
        let mut expected: usize = data.iter().map(|(_, d)| d.len()).sum();
        if on_disk {
            fs::create_dir_all(models.join("embeddinggemma-2")).unwrap();
            for (f, d) in data.iter().filter(|(f, _)| !int8(f)) {
                fs::write(models.join("embeddinggemma-2").join(f), d).unwrap();
                expected -= d.len();
            }
        }
        if measured {
            mark_benchmarked(&home);
            let left_out: Vec<String> =
                data.iter().filter(|(f, _)| int8(f)).map(|(f, _)| f.to_string()).collect();
            br_fetch::Selection::update(&models, |s| s.exclude("embeddinggemma-2", Some(&left_out))).unwrap();
        }
        let list = host.models_list().unwrap();
        if on_disk {
            assert_eq!("complete", list.components[0].state, "one version is enough to run");
        }
        assert_eq!(expected as u64, list.full_bytes, "{name}: size in the question");

        host.apply_setup_edition("full");
        let mut total = 0;
        host.models_download("full", &mut |p| total = total.max(p.total_bytes), &CancelToken::none()).unwrap();
        assert_eq!(list.full_bytes, total, "{name}: size of the download");
        assert_eq!(0, host.models_list().unwrap().full_bytes, "{name}: nothing left");
        host.shutdown();
    }
}
