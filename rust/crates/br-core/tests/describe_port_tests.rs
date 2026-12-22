// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Sweep 6 G3 ported tests for `ApiKeyStore`, `CloudDescriber`, and `describe preview`/`send`.

mod common;

use std::fs;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use br_contracts::{AiDefaults, DataPaths};
use br_core::{ApiKeyStore, CancelToken, CloudDescriber, CommandProcessor, TransportError};
use chrono::{Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use common::a3::{FakeHttpServer, MockTransport};
use common::ports::{FixedRedactor, PortFixture, PortFixtureOpts};
use common::{audio, screen, vec_info, vec_seeded};

#[test]
fn api_key_encrypted_never_returned_and_legacy_provider_binding() {
    let _why = br_testwhy::why!("1617602, cf515a5: ai setkey stores DPAPI-encrypted BRA2 key bound to provider+endpoint, never returns the key, and enforces legacy BRA1 prefixes (agents.md 2.2, 3.4, 5)");
    let f = PortFixture::new();
    let mut ui_s = PortFixture::ui();

    assert_eq!(
        Some(AiDefaults::CLAUDE),
        ApiKeyStore::legacy_provider("sk-ant-api03-abcdef")
    );
    assert_eq!(
        Some(AiDefaults::OPEN_AI),
        ApiKeyStore::legacy_provider("sk-proj-abcdef123456")
    );
    assert_eq!(
        Some(AiDefaults::GEMINI),
        ApiKeyStore::legacy_provider("AIzaSyDummyKey123456")
    );
    assert_eq!(None, ApiKeyStore::legacy_provider("unknown-shape-key"));

    assert_ne!(
        Some(AiDefaults::OPEN_AI),
        ApiKeyStore::legacy_provider("sk-ant-12345")
    );

    let (ok, _, err) = f.call(&mut ui_s, "ai setkey has space");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_API_KEY_RULE, err.unwrap());

    let secret = "AIzaSy-SUPER-SECRET-KEY-98765";
    let (ok, st, _) = f.call(&mut ui_s, &format!("ai setkey {secret}"));
    assert!(ok);
    let st = st.unwrap();
    assert_eq!(true, st["keySet"]);
    assert!(!st.to_string().contains(secret));

    let raw_key_file = fs::read(DataPaths::ai_key_file(f.home.path())).unwrap();
    assert!(
        !raw_key_file
            .windows(secret.len())
            .any(|w| w == secret.as_bytes()),
        "key file must not store plaintext secret"
    );

    let (ok, settings_json, _) = f.call(&mut ui_s, "settings get");
    assert!(ok);
    assert!(!settings_json.unwrap().to_string().contains(secret));

    let settings_file_raw =
        fs::read_to_string(DataPaths::settings_file(f.home.path())).unwrap_or_default();
    assert!(!settings_file_raw.contains(secret));

    let audit = f.store.read_audit(20).unwrap();
    assert!(audit.iter().any(|a| a.verb == "ai setkey"));
    assert!(!serde_json::to_string(&audit).unwrap().contains(secret));

    let ai_gemini = f.current_settings().ai;
    assert_eq!(Some(secret.to_string()), f.ai_key.read(&ai_gemini));
    let mut ai_claude = ai_gemini.clone();
    ai_claude.provider = AiDefaults::CLAUDE.to_string();
    assert!(f.ai_key.read(&ai_claude).is_none());
    let mut ai_other_ep = ai_gemini.clone();
    ai_other_ep.endpoint = "http://127.0.0.1:9999".to_string();
    assert!(f.ai_key.read(&ai_other_ep).is_none());

    let (ok, st, _) = f.call(&mut ui_s, "ai clearkey");
    assert!(ok);
    assert_eq!(false, st.unwrap()["keySet"]);
    assert!(!DataPaths::ai_key_file(f.home.path()).exists());

    let write_legacy_bra1 = |raw: &str| {
        let blob = br_core::win32::dpapi_protect(raw.as_bytes(), "legacy key").expect("dpapi protect");
        let mut file = Vec::with_capacity(4 + blob.len());
        file.extend_from_slice(b"BRA1");
        file.extend_from_slice(&blob);
        let p = DataPaths::ai_key_file(f.home.path());
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, file).unwrap();
    };
    let mut ai_g = f.current_settings().ai;
    ai_g.provider = AiDefaults::GEMINI.to_string();
    ai_g.endpoint.clear();
    let mut ai_c = ai_g.clone();
    ai_c.provider = AiDefaults::CLAUDE.to_string();
    let mut ai_o = ai_g.clone();
    ai_o.provider = AiDefaults::OPEN_AI.to_string();

    write_legacy_bra1("sk-ant-api03-legacy-claude-key");
    assert_eq!(
        Some("sk-ant-api03-legacy-claude-key".to_string()),
        f.ai_key.read(&ai_c)
    );
    assert!(f.ai_key.read(&ai_o).is_none(), "Claude legacy key must never read for OpenAI");
    assert!(f.ai_key.read(&ai_g).is_none(), "Claude legacy key must never read for Gemini");

    write_legacy_bra1("mystery-unrecognized-key-shape");
    assert!(f.ai_key.read(&ai_c).is_none());
    assert!(f.ai_key.read(&ai_o).is_none());
    assert!(f.ai_key.read(&ai_g).is_none());
}

#[test]
fn describe_gates_preview_expiry_settings_changed_locked_purged_and_cross_connection() {
    let _why = br_testwhy::why!("cf515a5: describe send ignored preview binding; enforces ai.enabled, keySet, 120 s per-connection one-use ticket, provider/endpoint/model binding, lock and purge (agents.md 2.2, 5)");
    let srv = FakeHttpServer::start();
    let srv2 = FakeHttpServer::start();
    srv.set_response_body(
        json!({"candidates": [{"content": {"parts": [{"text": "Unchanged ok"}]}}]}).to_string(),
    );
    let f = PortFixture::new();
    let mut ui_s = PortFixture::ui();
    let mut ui_other = PortFixture::ui();
    let id = f
        .store
        .add_screen_capture(&screen(Utc::now(), "chrome.exe", "invoice", true))
        .unwrap();
    f.store.set_embedding(&id, &vec_seeded(1), &vec_info()).unwrap();
    let id_no_img = f
        .store
        .add_audio_capture(&audio(Utc::now(), "speech without image", "teams.exe"))
        .unwrap();

    f.set_settings(json!({
        "ai": {
            "enabled": false,
            "provider": "gemini",
            "endpoint": srv.base_url(),
            "model": "gemini-2.5-flash"
        }
    }));

    let (ok, _, err) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_AI_OFF, err.unwrap());

    f.set_settings(json!({
        "ai": {
            "enabled": true,
            "provider": "gemini",
            "endpoint": srv.base_url(),
            "model": "gemini-2.5-flash"
        }
    }));
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_NO_API_KEY, err.unwrap());

    let (ok, _, _) = f.call(&mut ui_s, "ai setkey AIzaSy-test-key");
    assert!(ok);
    let (ok, _, err) = f.call(&mut ui_s, "describe send unknown-tok");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOKEN, err.unwrap());

    let (ok, _, err) = f.call(&mut ui_s, &format!("describe preview {id_no_img}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_NO_IMAGE, err.unwrap());

    let (ok, prev, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let tok_exp = prev.unwrap()["token"].as_str().unwrap().to_string();
    f.advance(ChronoDuration::seconds(121));
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok_exp}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOKEN, err.unwrap());

    let (ok, prev2, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let tok_sess = prev2.unwrap()["token"].as_str().unwrap().to_string();
    let (ok, _, err) = f.call(&mut ui_other, &format!("describe send {tok_sess}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOKEN, err.unwrap());

    f.set_settings(json!({"ai": {"model": "gemini-2.5-pro"}}));
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok_sess}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_DESCRIBE_CHANGED, err.unwrap());
    f.set_settings(json!({"ai": {"model": "gemini-2.5-flash"}}));
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok_sess}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOKEN, err.unwrap());

    let (ok, prev_p, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let tok_prov = prev_p.unwrap()["token"].as_str().unwrap().to_string();
    f.set_settings(json!({"ai": {"provider": "claude", "endpoint": srv.base_url()}}));
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok_prov}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_DESCRIBE_CHANGED, err.unwrap());
    f.set_settings(json!({"ai": {"provider": "gemini", "endpoint": srv.base_url()}}));
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok_prov}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOKEN, err.unwrap());

    let (ok, prev_e, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let tok_ep = prev_e.unwrap()["token"].as_str().unwrap().to_string();
    f.set_settings(json!({"ai": {"endpoint": srv2.base_url()}}));
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok_ep}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_DESCRIBE_CHANGED, err.unwrap());
    f.set_settings(json!({"ai": {"endpoint": srv.base_url()}}));
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok_ep}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOKEN, err.unwrap());

    let (ok, prev3, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let tok_lock = prev3.unwrap()["token"].as_str().unwrap().to_string();
    f.agent.unlocked.store(false, Ordering::Release);
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_LOCKED, err.unwrap());
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok_lock}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_LOCKED, err.unwrap());
    f.agent.unlocked.store(true, Ordering::Release);

    let (ok, prev4, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let tok_purge = prev4.unwrap()["token"].as_str().unwrap().to_string();
    f.store
        .purge(&br_contracts::PurgeScope::for_id(&id))
        .unwrap();
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok_purge}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_NOT_FOUND, err.unwrap());

    assert!(srv.requests().is_empty(), "refusals must not send any HTTP request");
    assert!(srv2.requests().is_empty(), "refusals must not send any HTTP request to srv2");

    let id_ok = f
        .store
        .add_screen_capture(&screen(Utc::now(), "chrome.exe", "ok", true))
        .unwrap();
    f.store.set_embedding(&id_ok, &vec_seeded(9), &vec_info()).unwrap();
    let (ok, prev_ok, _) = f.call(&mut ui_s, &format!("describe preview {id_ok}"));
    assert!(ok);
    let tok_ok = prev_ok.unwrap()["token"].as_str().unwrap().to_string();
    let (ok, res_ok, _) = f.call(&mut ui_s, &format!("describe send {tok_ok}"));
    assert!(ok);
    assert_eq!("Unchanged ok", res_ok.unwrap()["text"]);
    assert_eq!(1, srv.requests().len());
    assert!(srv2.requests().is_empty());
}

#[test]
fn lock_panic_and_ai_off_stop_a_describe_upload_s20_b7() {
    let _why = br_testwhy::why!("s20 B7: cloud describe had no link to Lock, panic or turning AI off, so the screenshot kept uploading for up to 90 s; each of them now cancels the request in flight");
    for how in ["lock", "panic", "ai off"] {
        let (up_tx, up_rx) = std::sync::mpsc::channel::<()>();
        let transport = Arc::new(MockTransport::new(move |_, _, ct: &CancelToken| {
            let _ = up_tx.send(());
            if ct.wait_timeout(Duration::from_secs(10)) {
                Err(TransportError::Cancelled)
            } else {
                Err(TransportError::Timeout)
            }
        }));
        let f = PortFixture::with_opts(PortFixtureOpts {
            describer: Some(Arc::new(CloudDescriber::with_transport(transport))),
            ..PortFixtureOpts::default()
        });
        let mut ui = PortFixture::ui();
        let id = f
            .store
            .add_screen_capture(&screen(Utc::now(), "chrome.exe", "invoice", true))
            .unwrap();
        f.store.set_embedding(&id, &vec_seeded(1), &vec_info()).unwrap();
        f.set_settings(json!({ "ai": { "enabled": true, "provider": "gemini" } }));
        assert!(f.call(&mut ui, "ai setkey AIzaSy-test-key").0);
        let (ok, prev, err) = f.call(&mut ui, &format!("describe preview {id}"));
        assert!(ok, "{how}: {err:?}");
        let tok = prev.unwrap()["token"].as_str().unwrap().to_string();

        let p = f.p.clone();
        let agent = f.agent.clone();
        let settings = f.settings.clone();
        let stopper = std::thread::spawn(move || {
            up_rx.recv_timeout(Duration::from_secs(10)).expect("upload started");
            match how {
                "lock" => {
                    p.handle(&mut PortFixture::ui(), "lock", &CancelToken::none());
                }
                "panic" => agent.raise_panic(),
                _ => assert!(settings.try_update(&json!({ "ai": { "enabled": false } })).is_none()),
            }
        });
        let (ok, _, err) = f.call(&mut ui, &format!("describe send {tok}"));
        stopper.join().unwrap();
        assert!(!ok, "{how}");
        let want = if how == "ai off" { CommandProcessor::ERR_AI_OFF } else { CommandProcessor::ERR_LOCKED };
        assert_eq!(want, err.unwrap(), "{how}");
    }
}

#[test]
fn describe_provider_request_shapes_redactor_error_and_unreachable() {
    let _why = br_testwhy::why!("documented: describe sends redacted image to Gemini/OpenAI/Claude wire formats, fails closed on OCR/redactor failure, and maps unreachable errors (agents.md 2.2, 3.4)");
    let srv = FakeHttpServer::start();
    let f = PortFixture::with_opts(PortFixtureOpts {
        redactor: Some(Arc::new(FixedRedactor::ok())),
        ..Default::default()
    });
    let mut ui_s = PortFixture::ui();
    let id = f
        .store
        .add_screen_capture(&screen(Utc::now(), "chrome.exe", "page", true))
        .unwrap();
    f.store.set_embedding(&id, &vec_seeded(2), &vec_info()).unwrap();

    f.set_settings(json!({
        "ai": {
            "enabled": true,
            "provider": "gemini",
            "endpoint": srv.base_url(),
            "model": "gemini-2.5-flash"
        }
    }));
    let (ok, _, _) = f.call(&mut ui_s, "ai setkey AIzaSy-gem-1");
    assert!(ok);
    srv.set_response_body(
        json!({"candidates": [{"content": {"parts": [{"text": "A browser window"}]}}]}).to_string(),
    );
    let (ok, prev, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let prev = prev.unwrap();
    assert_eq!(true, prev["redacted"]);
    let tok = prev["token"].as_str().unwrap().to_string();

    let (ok, res, _) = f.call(&mut ui_s, &format!("describe send {tok}"));
    assert!(ok);
    assert_eq!("A browser window", res.unwrap()["text"]);

    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOKEN, err.unwrap());

    let reqs = srv.requests();
    assert_eq!(1, reqs.len());
    assert!(reqs[0].path.contains("/v1beta/models/gemini-2.5-flash:generateContent"));
    assert_eq!(Some("AIzaSy-gem-1"), reqs[0].header("x-goog-api-key"));
    assert!(reqs[0].body.contains(CloudDescriber::PROMPT));
    assert!(reqs[0].body.contains("inlineData"));
    let expected_sha: String = Sha256::digest(FixedRedactor::REDACTED_BYTES)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let audit = f.store.read_audit(20).unwrap();
    assert!(
        audit
            .iter()
            .any(|a| a.verb == "describe gemini" && a.result_count == 1 && a.query_sha256 == expected_sha)
    );

    f.set_settings(json!({
        "ai": {
            "enabled": true,
            "provider": "openai-compatible",
            "endpoint": format!("{}/v1", srv.base_url()),
            "model": "gpt-4o-mini"
        }
    }));
    let (ok, _, _) = f.call(&mut ui_s, "ai clearkey");
    assert!(ok);
    srv.set_response_body(
        json!({"choices": [{"message": {"content": "Local OpenAI reply"}}]}).to_string(),
    );
    let (ok, prev, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let tok = prev.unwrap()["token"].as_str().unwrap().to_string();
    let (ok, res, _) = f.call(&mut ui_s, &format!("describe send {tok}"));
    assert!(ok);
    assert_eq!("Local OpenAI reply", res.unwrap()["text"]);
    assert!(srv.requests().last().unwrap().header("authorization").is_none());

    let (ok, _, _) = f.call(&mut ui_s, "ai setkey sk-openai-test");
    assert!(ok);
    let (ok, prev, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let tok = prev.unwrap()["token"].as_str().unwrap().to_string();
    let (ok, _, _) = f.call(&mut ui_s, &format!("describe send {tok}"));
    assert!(ok);
    assert_eq!(
        Some("Bearer sk-openai-test"),
        srv.requests().last().unwrap().header("authorization")
    );

    f.set_settings(json!({
        "ai": {
            "enabled": true,
            "provider": "claude",
            "endpoint": srv.base_url(),
            "model": "claude-sonnet-4-5"
        }
    }));
    let (ok, _, _) = f.call(&mut ui_s, "ai setkey sk-ant-test-key");
    assert!(ok);
    srv.set_response_body(
        json!({"content": [{"type": "text", "text": "Claude description"}]}).to_string(),
    );
    let (ok, prev, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let tok = prev.unwrap()["token"].as_str().unwrap().to_string();
    let (ok, res, _) = f.call(&mut ui_s, &format!("describe send {tok}"));
    assert!(ok);
    assert_eq!("Claude description", res.unwrap()["text"]);
    let claude_req = srv.requests().last().unwrap().clone();
    assert_eq!(Some("sk-ant-test-key"), claude_req.header("x-api-key"));
    assert_eq!(
        Some(CloudDescriber::CLAUDE_VERSION),
        claude_req.header("anthropic-version")
    );
    let body: Value = serde_json::from_str(&claude_req.body).unwrap();
    assert!(body["max_tokens"].as_i64().unwrap() > 0);
    let content = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!("image", content[0]["type"]);
    assert_eq!("text", content[1]["type"]);

    srv.set_status(401);
    srv.set_response_body(
        json!({"error": {"message": "bad key sk-ant-test-key rejected"}}).to_string(),
    );
    let (ok, prev, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let tok = prev.unwrap()["token"].as_str().unwrap().to_string();
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok}"));
    assert!(!ok);
    let err = err.unwrap();
    assert!(err.contains("HTTP 401"));
    assert!(!err.contains("sk-ant-test-key"));
    let audit = f.store.read_audit(20).unwrap();
    assert!(audit.iter().any(|a| a.verb == "describe claude" && a.result_count == 0));

    let held_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = held_listener.local_addr().unwrap().port();
    let _closer = std::thread::spawn(move || {
        while let Ok((stream, _)) = held_listener.accept() {
            drop(stream);
        }
    });
    f.set_settings(json!({
        "ai": {
            "enabled": true,
            "provider": "openai-compatible",
            "endpoint": format!("http://127.0.0.1:{closed_port}/v1"),
            "model": "local"
        }
    }));
    let (ok, prev, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let tok = prev.unwrap()["token"].as_str().unwrap().to_string();
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe send {tok}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_PROVIDER_UNREACHABLE, err.unwrap());
}

#[test]
fn cloud_describer_parse_text_and_error_text_shapes() {
    let _why = br_testwhy::why!("documented: CloudDescriber extracts text from Gemini/OpenAI/Claude JSON responses and scrubs API key to *** before 200-char error truncation (agents.md 3.4)");
    assert_eq!(
        Some("Hello world".to_string()),
        CloudDescriber::parse_text(
            AiDefaults::GEMINI,
            r#"{"candidates":[{"content":{"parts":[{"text":"Hello "},{"text":"world"}]}}]}"#
        )
    );
    assert_eq!(
        Some("Simple".to_string()),
        CloudDescriber::parse_text(
            AiDefaults::OPEN_AI,
            r#"{"choices":[{"message":{"content":"Simple"}}]}"#
        )
    );
    assert_eq!(
        Some("Part1Part2".to_string()),
        CloudDescriber::parse_text(
            AiDefaults::OPEN_AI,
            r#"{"choices":[{"message":{"content":[{"type":"text","text":"Part1"},{"type":"text","text":"Part2"}]}}]}"#
        )
    );
    assert_eq!(
        Some("Shown".to_string()),
        CloudDescriber::parse_text(
            AiDefaults::CLAUDE,
            r#"{"content":[{"type":"thinking","text":"hidden"},{"type":"text","text":"Shown"}]}"#
        )
    );
    assert_eq!(None, CloudDescriber::parse_text(AiDefaults::GEMINI, "{}"));
    assert_eq!(None, CloudDescriber::parse_text(AiDefaults::OPEN_AI, "not json"));

    let scrubbed = CloudDescriber::error_text(
        401,
        r#"[{"error":{"message":"invalid key SECRET123\n\tbad"}}]"#,
        Some("SECRET123"),
    );
    assert_eq!("Provider error (HTTP 401): invalid key ***bad", scrubbed);
    assert!(!scrubbed.contains("SECRET123"));
    assert_eq!(
        "Provider error (HTTP 500)",
        CloudDescriber::error_text(500, "plain text", None)
    );
}

#[test]
fn api_key_clear_reports_error_and_audits_zero_when_locked_s4_18() {
    let _why = br_testwhy::why!("S4-18 (2086149, 641a0f8): ai clearkey returned ok when ai-key.bin could not be deleted; must return ERR_API_KEY_REMOVE and audit count 0 (agents.md 5)");
    let f = PortFixture::new();
    let mut ui_s = PortFixture::ui();
    let (ok, _, _) = f.call(&mut ui_s, "ai setkey AIza-s4-18-test-key");
    assert!(ok);
    let key_file = DataPaths::ai_key_file(f.home.path());
    assert!(key_file.exists());

    let hold = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new().read(true).share_mode(0x1).open(&key_file).unwrap()
    };

    let (ok, _, err) = f.call(&mut ui_s, "ai clearkey");
    assert!(!ok, "clearkey must fail when ai-key.bin cannot be deleted");
    assert_eq!(Some(CommandProcessor::ERR_API_KEY_REMOVE.to_string()), err);
    assert!(key_file.exists());
    let audit = f.store.read_audit(20).unwrap();
    assert!(
        audit
            .iter()
            .any(|a| a.verb == "ai clearkey" && a.result_count == 0)
    );

    drop(hold);
    let (ok, _, _) = f.call(&mut ui_s, "ai clearkey");
    assert!(ok);
    assert!(!key_file.exists());
}
