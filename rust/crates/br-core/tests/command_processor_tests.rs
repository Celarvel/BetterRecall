// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Ported `CommandProcessorTests.cs` + deferred command/password/describe/sweep tests from
//! Batch4Tests, Sweep2Tests, Sweep3ICoreTests, Sweep3JCoreTests, Sweep3KTests, Sweep3LCoreTests,
//! Sweep4UCoreTests, Sweep5UTests.

mod common;

use std::fs;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

use br_contracts::{
    CaptureDetail, CaptureKind, Envelope, PipeNames, PurgeNotice, dotnet_base64,
};
use br_core::{
    AgentError, ApiKeyStore, CancelToken, ClientSession, CloudDescriber, CommandDeps,
    CommandProcessor, DescribeError, DescribeRedactor, EmbedError, KeyVault, OutgoingImage,
    PasswordCheck, PipeKind, SettingsStore, UnlockPassword,
};
use chrono::{Duration as ChronoDuration, Utc};
use serde_json::{Value, json};

use common::a3::{FakeAgent, FakeEmbedder, FakeHttpServer, FakeThumbs};
use common::{FAKE_WEBP, TempHome, TempStore, audio, screen, vec_info, vec_seeded};

#[allow(dead_code)]
struct CmdFixture {
    _t: TempStore,
    store: Arc<br_core::EncryptedStore>,
    home: TempHome,
    settings: Arc<SettingsStore>,
    vault: Arc<KeyVault>,
    agent: Arc<FakeAgent>,
    embedder: Arc<FakeEmbedder>,
    thumbs: Arc<FakeThumbs>,
    password: Arc<UnlockPassword>,
    ai_key: Arc<ApiKeyStore>,
    store_open: Arc<AtomicBool>,
    purge_all_calls: Arc<AtomicI32>,
    p: CommandProcessor,
}

impl CmdFixture {
    fn new() -> Self {
        Self::with_options("dpapi", true, None)
    }

    fn with_options(
        key_protection: &str,
        hello_available: bool,
        redactor: Option<Arc<dyn DescribeRedactor>>,
    ) -> Self {
        let mut t = TempStore::new();
        let store = Arc::new(t.store.take().unwrap());
        let home = TempHome::new(Some(key_protection));
        let settings = Arc::new(SettingsStore::load(home.path()));
        common::a3::let_test_programs_read(&settings);
        let s_for_vault = settings.clone();
        let vault = Arc::new(KeyVault::new(
            home.path(),
            move || s_for_vault.current(),
            None,
            false,
        ));
        vault.set_hello_available_for_test(hello_available);
        if key_protection == "dpapi" {
            let _ = vault.try_load_silent();
        }
        let agent = Arc::new(FakeAgent::new());
        let embedder = Arc::new(FakeEmbedder::new());
        let thumbs = Arc::new(FakeThumbs::new());
        let password = Arc::new(UnlockPassword::new(home.path()));
        let ai_key = Arc::new(ApiKeyStore::new(home.path()));
        let store_open = Arc::new(AtomicBool::new(true));
        let purge_all_calls = Arc::new(AtomicI32::new(0));

        let st_clone = store.clone();
        let open_clone = store_open.clone();
        let pa_clone = purge_all_calls.clone();
        let p = CommandProcessor::new(CommandDeps {
            settings: settings.clone(),
            store: Arc::new(move || {
                if open_clone.load(Ordering::Acquire) {
                    Some(st_clone.clone())
                } else {
                    None
                }
            }),
            keys: vault.clone(),
            agent: agent.clone(),
            embedder: embedder.clone(),
            thumbnailer: thumbs.clone(),
            purge_all: Arc::new(move |_| {
                pa_clone.fetch_add(1, Ordering::AcqRel);
                42
            }),
            purge_all_undeleted: None,
            blobs: None,
            home: Some(home.path().to_path_buf()),
            password: Some(password.clone()),
            ai_key: Some(ai_key.clone()),
            describer: Some(Arc::new(CloudDescriber::new())),
            redactor,
            chat_http: None,
            chat_providers: None,
        });

        Self {
            _t: t,
            store,
            home,
            settings,
            vault,
            agent,
            embedder,
            thumbs,
            password,
            ai_key,
            store_open,
            purge_all_calls,
            p,
        }
    }

    fn pub_sess() -> ClientSession {
        ClientSession::new(PipeKind::Public, 100, r"C:\tools\client.exe")
    }

    fn ui_sess() -> ClientSession {
        ClientSession::new(PipeKind::Ui, 101, r"C:\app\ui\BetterRecall.UI.exe")
    }

    fn mcp_sess() -> ClientSession {
        ClientSession::new(PipeKind::Mcp, 102, r"C:\app\betterrecall-mcp.exe")
    }

    fn set(&self, v: Value) {
        assert!(self.settings.try_update(&v).is_none());
    }

    fn call(&self, s: &mut ClientSession, line: &str) -> (bool, Option<Value>, Option<String>) {
        let r = self.p.handle(s, line, &CancelToken::none());
        assert!(!r.line.contains('\n'));
        Envelope::parse(&r.line).unwrap()
    }

    fn err(&self, s: &mut ClientSession, line: &str) -> Option<String> {
        self.call(s, line).2
    }
}

#[test]
fn ping_version_and_case_insensitive_verbs() {
    let _why = br_testwhy::why!("documented: line-protocol verbs are case-insensitive and ping/version return exact wire payloads with protocol 1 (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let (ok, d, _) = f.call(&mut pub_s, "PING");
    assert!(ok);
    assert!(d.unwrap()["pong"].as_bool().unwrap());

    let (ok, d, _) = f.call(&mut pub_s, "version");
    assert!(ok);
    assert_eq!(1, d.unwrap()["protocol"].as_i64().unwrap());
}

#[test]
fn unknown_verbs_per_pipe() {
    let _why = br_testwhy::why!("documented: UI-only and unsupported verbs return exact Unknown command error on public and MCP pipes (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let mut mcp_s = CmdFixture::mcp_sess();
    assert_eq!(
        Some("Unknown command 'unlock'.".to_string()),
        f.err(&mut pub_s, "unlock")
    );
    assert_eq!(
        Some("Unknown command 'settings'.".to_string()),
        f.err(&mut pub_s, "settings get")
    );
    assert_eq!(
        Some("Unknown command 'purge'.".to_string()),
        f.err(&mut mcp_s, "purge last 60")
    );
    assert_eq!(
        Some("Unknown command 'pause'.".to_string()),
        f.err(&mut mcp_s, "pause")
    );
    assert_eq!(
        Some("Unknown command 'help'.".to_string()),
        f.err(&mut mcp_s, "help")
    );
}

#[test]
fn help_lists_only_enabled_verbs() {
    let _why = br_testwhy::why!("documented: help returns only verbs enabled on the calling pipe under active settings (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let mut ui_s = CmdFixture::ui_sess();
    let verbs = |d: Value| -> Vec<String> {
        d["verbs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    };
    let pub_v = verbs(f.call(&mut pub_s, "help").1.unwrap());
    assert!(!pub_v.contains(&"pause".to_string()));
    assert!(!pub_v.contains(&"purge".to_string()));
    assert!(!pub_v.contains(&"thumb".to_string()));

    f.set(json!({"ipc": {"allowControl": true, "allowPurge": true, "allowThumbnails": true}}));
    let pub_v2 = verbs(f.call(&mut pub_s, "help").1.unwrap());
    assert!(pub_v2.contains(&"pause".to_string()));
    assert!(pub_v2.contains(&"purge".to_string()));
    assert!(pub_v2.contains(&"thumb".to_string()));

    let ui_v = verbs(f.call(&mut ui_s, "help").1.unwrap());
    assert!(ui_v.contains(&"unlock".to_string()));
    assert!(ui_v.contains(&"settings".to_string()));
    assert!(ui_v.contains(&"chat".to_string()));
    assert!(ui_v.contains(&"describe".to_string()));
    assert!(!ui_v.iter().any(|v| v.starts_with("bench")));
}

#[test]
fn status_comes_from_agent() {
    let _why = br_testwhy::why!("documented: status verb returns AgentStatus JSON including capturing state on public pipe (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let (ok, d, _) = f.call(&mut pub_s, "status");
    assert!(ok);
    assert!(d.unwrap()["capturing"].as_bool().unwrap());
}

#[test]
fn search_free_text_and_json_and_result_shape() {
    let _why = br_testwhy::why!("documented: search verb accepts free text or JSON query and returns SearchResponse with count and results (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let id = f
        .store
        .add_audio_capture(&audio(Utc::now(), "Acme invoice quarterly report", "teams.exe"))
        .unwrap();
    f.store.set_embedding(&id, &vec_seeded(1), &vec_info()).unwrap();
    f.embedder
        .map
        .lock()
        .unwrap()
        .insert("Acme".to_string(), vec_seeded(1));

    let (ok, d, _) = f.call(&mut pub_s, "search Acme");
    assert!(ok);
    let data = d.unwrap();
    assert_eq!(1, data["count"].as_i64().unwrap());
    assert_eq!(id, data["results"][0]["id"].as_str().unwrap());

    let (ok2, d2, _) = f.call(
        &mut pub_s,
        "search {\"q\":\"Acme\",\"mode\":\"text\",\"limit\":5}",
    );
    assert!(ok2);
    assert_eq!(1, d2.unwrap()["count"].as_i64().unwrap());
}

#[test]
fn public_errors_and_long_query() {
    let _why = br_testwhy::why!("documented: public pipe rejects malformed JSON, invalid search params, and queries exceeding 1024 chars with exact wire errors (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let cases = [
        ("search", CommandProcessor::USAGE_SEARCH),
        ("search {bad", CommandProcessor::ERR_JSON),
        ("search {}", "Invalid q."),
        ("search {\"q\":\"a\",\"limit\":0}", "Invalid limit."),
        ("search {\"q\":\"a\",\"mode\":\"nope\"}", "Invalid mode."),
        ("search {\"q\":\"a\",\"kind\":[\"nope\"]}", "Invalid kind."),
        ("get", CommandProcessor::USAGE_GET),
        ("subscribe bad", CommandProcessor::USAGE_SUBSCRIBE),
    ];
    for (line, expected) in cases {
        assert_eq!(Some(expected.to_string()), f.err(&mut pub_s, line), "line={line}");
    }
    let long_q = format!("search {}", "a".repeat(1025));
    assert_eq!(Some("Invalid q.".to_string()), f.err(&mut pub_s, &long_q));
}

#[test]
fn read_gate_closes_data_verbs_and_ipc_work_while_locked_opens_ipc_only() {
    let _why = br_testwhy::why!("Fc1 (34a400d): with ipc.workWhileLocked on, MCP/public kept reading after user Lock; user lock must close every pipe until unlock (agents.md 2.2, 5)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let mut ui_s = CmdFixture::ui_sess();
    f.set(json!({"ipc": {"workWhileLocked": false}}));
    f.agent.unlocked.store(false, Ordering::Release);

    assert_eq!(Some(CommandProcessor::ERR_LOCKED.to_string()), f.err(&mut pub_s, "search hello"));
    assert_eq!(Some(CommandProcessor::ERR_LOCKED.to_string()), f.err(&mut pub_s, "get s_1"));
    assert_eq!(Some(CommandProcessor::ERR_LOCKED.to_string()), f.err(&mut ui_s, "search hello"));

    f.set(json!({"ipc": {"workWhileLocked": true}}));
    assert!(f.call(&mut pub_s, "search hello").0);
    assert_eq!(Some(CommandProcessor::ERR_LOCKED.to_string()), f.err(&mut ui_s, "search hello"));

    f.agent.user_locked.store(true, Ordering::Release);
    assert_eq!(Some(CommandProcessor::ERR_LOCKED.to_string()), f.err(&mut pub_s, "search hello"));
    let mut mcp_s = CmdFixture::mcp_sess();
    assert!(!f.call(&mut mcp_s, r#"search {"q":"hello"}"#).0, "MCP refused after Lock");
}

#[test]
fn rate_limit_per_pipe_survives_reconnects() {
    let _why = br_testwhy::why!("d2ac660: reconnecting reset public search rate limit; ipc.maxSearchPerMinute must be tracked per pipe across reconnects (agents.md 3.10, 5)");
    let f = CmdFixture::new();
    f.set(json!({"ipc": {"maxSearchPerMinute": 2}}));
    let mut s1 = CmdFixture::pub_sess();
    let mut s2 = CmdFixture::pub_sess();
    assert!(f.call(&mut s1, "search a").0);
    assert!(f.call(&mut s2, "search b").0);
    assert_eq!(
        Some(CommandProcessor::ERR_RATE.to_string()),
        f.err(&mut s2, "search c")
    );
}

#[test]
fn embedder_failure_falls_back_to_text_in_hybrid_and_degrades_in_vector() {
    let _why = br_testwhy::why!("5726e65: embedder failure returned Internal error in vector mode; hybrid falls back to text and vector degrades with vector-unavailable (agents.md 2.2, 5)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let id = f
        .store
        .add_audio_capture(&audio(Utc::now(), "unique_keyword_xyz", "teams.exe"))
        .unwrap();
    f.store.set_embedding(&id, &vec_seeded(1), &vec_info()).unwrap();
    f.embedder.fail.store(true, Ordering::Release);

    let (ok, d, _) = f.call(&mut pub_s, "search unique_keyword_xyz");
    assert!(ok);
    let data = d.unwrap();
    assert_eq!(1, data["count"].as_i64().unwrap());
    assert_eq!(Some("vector-unavailable"), data["degraded"].as_str());

    let (ok_v, d_v, _) = f.call(&mut pub_s, "search {\"q\":\"unique_keyword_xyz\",\"mode\":\"vector\"}");
    assert!(ok_v);
    let dv = d_v.unwrap();
    assert_eq!(0, dv["count"].as_i64().unwrap());
    assert_eq!(Some("vector-unavailable"), dv["degraded"].as_str());
}

#[test]
fn get_returns_text_and_fit_detail_cuts_to_budget() {
    let _why = br_testwhy::why!("documented: get verb returns capture text and fit_detail trims responses to ipc.maxResponseBytes (agents.md 2.2, 3.10)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let id = f
        .store
        .add_audio_capture(&audio(Utc::now(), "full transcript body", "teams.exe"))
        .unwrap();
    let (ok, d, _) = f.call(&mut pub_s, &format!("get {id}"));
    assert!(ok);
    assert_eq!("full transcript body", d.unwrap()["text"].as_str().unwrap());

    let big = CaptureDetail {
        places: Vec::new(),
        id: "s_1".to_string(),
        ts: Utc::now(),
        kind: CaptureKind::Audio,
        app: "teams.exe".to_string(),
        title: "t".to_string(),
        text: "x".repeat(50_000),
        has_thumb: false,
        duration_s: None,
        site: String::new(),
        replay_id: None,
        replay_offset_ms: None,
        fg_app: String::new(),
    };
    let fitted = CommandProcessor::fit_detail(&big, 4096);
    assert!(fitted.len() <= 4096);
}

#[test]
fn thumb_needs_allow_thumbnails_on_public_and_validates_width() {
    let _why = br_testwhy::why!("documented: thumb requires ipc.allowThumbnails on public pipe, enforces 64-1280 width bounds, and audits public reads only (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let mut ui_s = CmdFixture::ui_sess();
    assert_eq!(
        Some(CommandProcessor::ERR_THUMBS_OFF.to_string()),
        f.err(&mut pub_s, "thumb s_1")
    );
    f.set(json!({"ipc": {"allowThumbnails": true}}));
    assert_eq!(Some("Invalid width.".to_string()), f.err(&mut pub_s, "thumb s_1 32"));
    assert_eq!(Some("Invalid width.".to_string()), f.err(&mut pub_s, "thumb s_1 2000"));
    assert!(f.call(&mut pub_s, "thumb s_1 320").0);
    assert_eq!(
        Some(CommandProcessor::ERR_NOT_FOUND.to_string()),
        f.err(&mut ui_s, "thumb missing")
    );

    let before = f.store.read_audit(50).unwrap().len();
    assert!(f.call(&mut ui_s, "thumb s_1 320").0);
    assert_eq!(before, f.store.read_audit(50).unwrap().len());
    assert!(f.call(&mut pub_s, "thumb s_1 320").0);
    assert!(f.store.read_audit(50).unwrap().iter().any(|a| a.verb == "thumb" && a.pipe == "ipc"));
}

#[test]
fn pause_resume_need_allow_control_and_s10_public_resume_is_ipc() {
    let _why = br_testwhy::why!("D5 (5726e65): public resume cleared user pause; public pause/resume require ipc.allowControl and public resume clears IPC pause only (agents.md 2.2, 5)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    assert_eq!(Some(CommandProcessor::ERR_CONTROL_OFF.to_string()), f.err(&mut pub_s, "pause"));
    assert_eq!(Some(CommandProcessor::ERR_CONTROL_OFF.to_string()), f.err(&mut pub_s, "resume"));

    f.set(json!({"ipc": {"allowControl": true}}));
    assert!(f.call(&mut pub_s, "pause 120").0);
    assert!(f.call(&mut pub_s, "resume").0);
    let calls = f.agent.calls.lock().unwrap().clone();
    assert!(calls.contains(&"pause 120 ipc".to_string()));
    assert!(calls.contains(&"resume ipc".to_string()));
}

#[test]
fn addon_verbs_045_gpu_lock_replay_pauses_on_public_pipe() {
    let _why = br_testwhy::why!("documented: public pipe exposes gpu, lock, replay save/list and pauses with allowControl and read-gate checks (agents.md 2.1, 2.2)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let (ok, d, _) = f.call(&mut pub_s, "gpu");
    assert!(ok);
    let d = d.unwrap();
    assert_eq!(false, d["yielding"]);
    assert_eq!("cpu", d["mode"]);
    let off = Some(CommandProcessor::ERR_CONTROL_OFF.to_string());
    assert_eq!(off, f.err(&mut pub_s, "gpu yield 600 ComfyUI"));
    assert_eq!(off, f.err(&mut pub_s, "gpu release"));
    assert_eq!(off, f.err(&mut pub_s, "replay save"));

    f.set(json!({"ipc": {"allowControl": true}}));
    assert!(f.call(&mut pub_s, "gpu yield 600 ComfyUI").0);
    assert!(f.call(&mut pub_s, "gpu yield 30").0);
    assert!(f.call(&mut pub_s, "gpu release").0);
    let calls = f.agent.calls.lock().unwrap().clone();
    assert!(calls.contains(&"gpu 600 ComfyUI".to_string()), "{calls:?}");
    assert!(calls.contains(&"gpu 30 IPC client".to_string()), "{calls:?}");
    assert!(calls.contains(&"gpu release ".to_string()), "{calls:?}");
    for bad in ["gpu yield", "gpu yield 0", "gpu yield 86401", "gpu yield -5", "gpu nap"] {
        assert!(!f.call(&mut pub_s, bad).0, "{bad}");
    }

    assert!(f.call(&mut pub_s, "lock").0);
    assert_eq!(
        Some(CommandProcessor::USAGE_REPLAY_PUBLIC.to_string()),
        f.err(&mut pub_s, "replay delete r_1")
    );
    assert_eq!(
        Some(CommandProcessor::USAGE_REPLAY_PUBLIC.to_string()),
        f.err(&mut pub_s, "replay export r_1 C:/x.mp4")
    );
    assert_eq!(Some("Usage: pauses <from> <to>".to_string()), f.err(&mut pub_s, "pauses"));

    let verbs: Vec<String> = f.call(&mut pub_s, "help").1.unwrap()["verbs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    for v in ["gpu", "lock", "replay", "pauses"] {
        assert!(verbs.contains(&v.to_string()), "{v} in {verbs:?}");
    }
}

#[test]
fn purge_two_step_tokens_and_purge_all_recent_unlock() {
    let _why = br_testwhy::why!("documented: purge requires two-step confirm token and purge all requires fresh unlock within 60 s on UI pipe (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    let mut ui_s = CmdFixture::ui_sess();
    f.set(json!({"ipc": {"allowControl": true, "allowPurge": true}}));

    let id = f
        .store
        .add_audio_capture(&audio(Utc::now(), "to delete", "teams.exe"))
        .unwrap();
    let (ok, d, _) = f.call(&mut pub_s, &format!("purge id {id}"));
    assert!(ok);
    let tok = d.unwrap()["confirm"].as_str().unwrap().to_string();

    assert_eq!(
        Some(CommandProcessor::ERR_TOKEN.to_string()),
        f.err(&mut ui_s, &format!("purge confirm {tok}"))
    );
    let (ok2, d2, _) = f.call(&mut pub_s, &format!("purge confirm {tok}"));
    assert!(ok2);
    assert_eq!(1, d2.unwrap()["purged"].as_i64().unwrap());

    assert_eq!(
        Some(CommandProcessor::ERR_UNLOCK_REQUIRED.to_string()),
        f.err(&mut ui_s, "purge all")
    );
    assert!(f.call(&mut ui_s, "unlock").0);
    let (ok3, d3, _) = f.call(&mut ui_s, "purge all");
    assert!(ok3);
    let all_tok = d3.unwrap()["confirm"].as_str().unwrap().to_string();
    let (ok4, d4, _) = f.call(&mut ui_s, &format!("purge confirm {all_tok}"));
    assert!(ok4);
    assert_eq!(42, d4.unwrap()["purged"].as_i64().unwrap());
    assert_eq!(1, f.purge_all_calls.load(Ordering::Acquire));
}

#[test]
fn public_pipe_may_not_take_a_reserved_name() {
    let _why = br_testwhy::why!("d2ac660: ipc.pipeName may not use reserved UI, MCP or worker pipe prefixes (agents.md 3.10, 5)");
    let f = CmdFixture::new();
    for name in ["BetterRecall.ui", "BetterRecall.mcp", "BetterRecall.worker"] {
        assert!(PipeNames::reserved(name));
        assert_eq!(
            Some("Invalid ipc.pipeName.".to_string()),
            f.settings.try_update(&json!({"ipc": {"pipeName": name}})),
            "name={name}"
        );
    }
}

#[test]
fn a_program_is_told_that_the_benchmark_is_gone() {
    let _why = br_testwhy::why!("hand-check round 1 of 0.8.0, check 180: 'betterrecall ipc bench' answered 'Unknown command' because the answer was kept for the app itself; every caller gets it now");
    let f = CmdFixture::new();
    let mut s = CmdFixture::pub_sess();
    let (ok, _, error) = f.call(&mut s, "bench");
    assert!(!ok);
    assert_eq!(Some(br_contracts::BENCH_REMOVED), error.as_deref());
}

#[test]
fn unlock_lock_consent_and_panic_verbs() {
    let _why = br_testwhy::why!("documented: UI-only unlock, lock, consent and panic verbs dispatch to AgentControl and update gate state; the removed bench verb gets a clear answer (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    assert!(f.call(&mut ui_s, "lock").0);
    assert!(!f.agent.unlocked.load(Ordering::Acquire));
    assert!(f.call(&mut ui_s, "unlock").0);
    assert!(f.agent.unlocked.load(Ordering::Acquire));
    assert!(f.call(&mut ui_s, "consent").0);
    assert!(f.call(&mut ui_s, "panic").0);
    let (ok, _, error) = f.call(&mut ui_s, "bench last");
    assert!(!ok);
    assert_eq!(Some(br_contracts::BENCH_REMOVED), error.as_deref());

    let calls = f.agent.calls.lock().unwrap().clone();
    assert!(calls.contains(&"lock".to_string()));
    assert!(calls.contains(&"unlock".to_string()));
    assert!(calls.contains(&"consent".to_string()));
    assert!(calls.contains(&"panic".to_string()));
}

#[test]
fn timeline_keyframe_audit_and_replay_verbs() {
    let _why = br_testwhy::why!("documented: UI-only keyframe, timeline, audit and replay save/list verbs return documented wire JSON shapes (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    let now = Utc::now();
    let mut sc = screen(now, "chrome.exe", "page", true);
    sc.image_mime = "image/avif".to_string();
    let id = f.store.add_screen_capture(&sc).unwrap();
    f.store.set_embedding(&id, &vec_seeded(2), &vec_info()).unwrap();
    let (ok, d, _) = f.call(&mut ui_s, &format!("keyframe {id}"));
    assert!(ok);
    assert_eq!("image/webp", d.unwrap()["mime"].as_str().unwrap());

    let from = (now - ChronoDuration::minutes(5)).to_rfc3339();
    let to = (now + ChronoDuration::minutes(5)).to_rfc3339();
    let (ok_tl, d_tl, _) = f.call(&mut ui_s, &format!("timeline {from} {to}"));
    assert!(ok_tl);
    assert!(
        d_tl.unwrap()["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"].as_str() == Some(id.as_str()))
    );
    let (ok_au, d_au, _) = f.call(&mut ui_s, "audit 10");
    assert!(ok_au);
    assert!(d_au.unwrap()["items"].is_array());

    let (ok_rs, d_rs, _) = f.call(&mut ui_s, "replay save");
    assert!(ok_rs);
    assert_eq!(Some("r1"), d_rs.unwrap()["id"].as_str());
    let (ok_rl, d_rl, _) = f.call(&mut ui_s, "replay list");
    assert!(ok_rl);
    assert_eq!(1, d_rl.unwrap()["items"].as_array().unwrap().len());
    let export_path = f.home.path().join("clip.mp4");
    assert!(
        f.call(&mut ui_s, &format!("replay export r1 {}", export_path.display()))
            .0
    );
    assert!(
        f.agent
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == &format!("export r1 {}", export_path.display()))
    );
    assert!(f.call(&mut ui_s, "replay delete r1").0);
    assert!(f.agent.replays.lock().unwrap().is_empty());
}

#[test]
fn history_and_facets_and_export_verbs() {
    let _why = br_testwhy::why!("documented: UI-only history CRUD, facets and export verbs enforce wire contracts and storage updates (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    assert!(f.call(&mut ui_s, "history add hello world").0);
    let (ok, d, _) = f.call(&mut ui_s, "history");
    assert!(ok);
    assert_eq!(1, d.unwrap()["items"].as_array().unwrap().len());
    assert!(f.call(&mut ui_s, "history delete hello world").0);
    let (ok_after_del, d_after_del, _) = f.call(&mut ui_s, "history");
    assert!(ok_after_del);
    assert!(d_after_del.unwrap()["items"].as_array().unwrap().is_empty());

    assert!(f.call(&mut ui_s, "history add second query").0);
    assert!(f.call(&mut ui_s, "history clear").0);
    let (ok_after_clr, d_after_clr, _) = f.call(&mut ui_s, "history");
    assert!(ok_after_clr);
    assert!(d_after_clr.unwrap()["items"].as_array().unwrap().is_empty());

    let now = Utc::now();
    let id = f
        .store
        .add_screen_capture(&screen(now, "chrome.exe", "t", true))
        .unwrap();
    f.store.set_embedding(&id, &vec_seeded(3), &vec_info()).unwrap();

    let (ok_f, d_f, _) = f.call(&mut ui_s, "facets");
    assert!(ok_f);
    let fd = d_f.unwrap();
    assert!(
        fd["apps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"].as_str() == Some("chrome.exe"))
    );

    let req = json!({
        "from": (now - ChronoDuration::minutes(5)).to_rfc3339(),
        "to": (now + ChronoDuration::minutes(5)).to_rfc3339(),
        "path": f.home.path().join("out.zip").to_string_lossy(),
        "dryRun": true
    });
    let (ok, d, _) = f.call(&mut ui_s, &format!("export {req}"));
    assert!(ok);
    assert_eq!(1, d.unwrap()["count"].as_i64().unwrap());
}

#[test]
fn password_method_and_unlock_flow() {
    let _why = br_testwhy::why!("documented: security.unlockMethod=password requires password set first, rejects wrong password, and unlocks with valid password (agents.md 2.2, 3.10)");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    assert_eq!(
        Some(CommandProcessor::ERR_NO_PASSWORD.to_string()),
        f.err(&mut ui_s, "settings set {\"security\":{\"unlockMethod\":\"password\"}}")
    );
    assert!(f.call(&mut ui_s, "password set {\"new\":\"secret123\"}").0);
    assert!(f.call(&mut ui_s, "confirm-presence").0);
    assert!(f.call(&mut ui_s, "settings set {\"security\":{\"unlockMethod\":\"password\"}}").0);
    assert!(f.call(&mut ui_s, "lock").0);

    assert_eq!(
        Some(CommandProcessor::ERR_WRONG_PASSWORD.to_string()),
        f.err(&mut ui_s, "unlock wrongpass")
    );
    assert!(f.call(&mut ui_s, "unlock secret123").0);
    assert!(f.agent.unlocked.load(Ordering::Acquire));

    assert_eq!(
        Some(CommandProcessor::ERR_PASSWORD_IN_USE.to_string()),
        f.err(&mut ui_s, "password clear {\"current\":\"secret123\"}")
    );
}

struct StubRedactor;
impl DescribeRedactor for StubRedactor {
    fn redact(
        &self,
        _capture_id: &str,
        mut image: OutgoingImage,
        _ct: &CancelToken,
    ) -> Result<OutgoingImage, DescribeError> {
        image.bytes = b"REDACTED-IMAGE".to_vec();
        image.redacted = true;
        Ok(image)
    }
    fn redacts_images(&self) -> bool {
        true
    }
}

#[test]
fn check_connection_needs_proof_that_a_model_runs_here_h2() {
    let _why = br_testwhy::why!("H2 review: Check connection counted a cloud model behind LiteLLM (owner openai) or an Ollama remote model as running on this PC, so the guarantee said On; only a known local engine, or Ollama without a remote host, proves it");
    use br_contracts::AiDefaults;
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let answers = std::sync::Arc::new(std::sync::Mutex::new((String::new(), None::<String>)));
    let seen = answers.clone();
    std::thread::spawn(move || {
        for c in listener.incoming() {
            let Ok(mut c) = c else { return };
            let mut buf = [0u8; 4096];
            let n = c.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let (models, tags) = seen.lock().unwrap().clone();
            let body = match (&tags, req.split(' ').nth(1).unwrap_or("")) {
                (_, "/v1/models") => models,
                (Some(_), "/api/version") => r#"{"version":"0.12.3"}"#.to_string(),
                (Some(t), "/api/tags") => t.clone(),
                _ => String::new(),
            };
            let status = if body.is_empty() { "404 Not Found" } else { "200 OK" };
            let _ = write!(c, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    f.set(json!({"ai": {"enabled": true, "provider": "local", "model": "my-alias", "endpoint": format!("http://127.0.0.1:{port}/v1")}}));
    let owned = |o: serde_json::Value| json!({"data": [{"id": "my-alias", "owned_by": o}]}).to_string();
    let tag = |host: &str| Some(json!({"models": [{"name": "my-alias", "remote_host": host}]}).to_string());
    let other = Some(json!({"models": [{"name": "other"}]}).to_string());
    for (models, tags, here, asked) in [
        (owned(json!("openai")), None, false, true),
        (owned(json!(null)), None, false, true),
        (owned(json!("llamacpp")), None, true, false),
        (owned(json!("library")), None, false, true),
        (owned(json!("litellm")), None, false, false),
        (owned(json!("library")), tag(""), true, false),
        (owned(json!("library")), tag("https://ollama.com:443"), false, false),
        (owned(json!("library")), other, false, true),
        (String::new(), tag(""), true, false),
        (json!({"data": [{"id": "other", "owned_by": "llamacpp"}]}).to_string(), None, false, true),
    ] {
        *answers.lock().unwrap() = (models.clone(), tags.clone());
        assert!(f.call(&mut ui_s, "ai probe").0);
        let ai = f.settings.current().ai.clone();
        assert_eq!((here, asked), (!AiDefaults::unchecked(&ai), AiDefaults::unconfirmed(&ai)), "{models} {tags:?}");
    }

    let mark = |m: &str| AiDefaults::checked_mark(m, &format!("http://127.0.0.1:{port}/v1"));
    let set = |m: &str| format!("settings set {}", json!({"ai": {"model": m, "localCheckedModel": mark(m)}}));
    let err = f.err(&mut ui_s, &set("my-alias")).expect("not proven any more");
    assert!(err.contains("ai.localCheckedModel"), "{err}");
    assert!(f.call(&mut ui_s, &set("other")).0, "the agent's own check needs no Hello");
    assert!(!AiDefaults::unchecked(&f.settings.current().ai));
}

#[test]
fn an_ollama_model_without_its_tag_is_confirmed_r5_4() {
    let _why = br_testwhy::why!("r5 4 (0.8.0): an Ollama model typed without its tag showed 'Not confirmed', because Ollama lists it with :latest; the short name counts as that model, on Ollama only");
    use br_contracts::AiDefaults;
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let ollama = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let is_ollama = ollama.clone();
    std::thread::spawn(move || {
        for c in listener.incoming() {
            let Ok(mut c) = c else { return };
            let mut buf = [0u8; 4096];
            let n = c.read(&mut buf).unwrap_or(0);
            let body = match String::from_utf8_lossy(&buf[..n]).split(' ').nth(1).unwrap_or("") {
                "/v1/models" => r#"{"data":[{"id":"here:latest"},{"id":"away:latest"},{"id":"small:3b"}]}"#,
                "/api/version" if is_ollama.load(Ordering::Acquire) => r#"{"version":"0.12.3"}"#,
                "/api/tags" => r#"{"models":[{"name":"here:latest"},{"name":"away:latest","remote_host":"https://ollama.com:443"},{"name":"small:3b"}]}"#,
                _ => "",
            };
            let status = if body.is_empty() { "404 Not Found" } else { "200 OK" };
            let _ = write!(c, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    let mut confirmed = |model: &str| {
        f.set(json!({"ai": {"enabled": true, "provider": "local", "model": model, "endpoint": format!("http://127.0.0.1:{port}/v1")}}));
        assert!(f.call(&mut ui_s, "ai probe").0);
        !AiDefaults::unchecked(&f.settings.current().ai)
    };
    let got = ["here", "here:latest", "away", "small", "her", "small:3b"].map(&mut confirmed);
    assert_eq!([true, true, false, false, false, true], got);
    ollama.store(false, Ordering::Release);
    assert!(!confirmed("here"), "another server may mean another model");
}

#[test]
fn describe_preview_send_redactor_and_fake_http_server() {
    let _why = br_testwhy::why!("documented: describe requires ai.enabled, runs describe redactor on preview, and sends exact redacted image via one-use token (agents.md 2.2, 3.4)");
    let srv = FakeHttpServer::start();
    srv.set_response_body(r#"{"candidates":[{"content":{"parts":[{"text":"A browser window."}]}}]}"#);

    let f = CmdFixture::with_options("dpapi", true, Some(Arc::new(StubRedactor)));
    let mut ui_s = CmdFixture::ui_sess();
    let id = f
        .store
        .add_screen_capture(&screen(Utc::now(), "chrome.exe", "title", true))
        .unwrap();
    f.store.set_embedding(&id, &vec_seeded(4), &vec_info()).unwrap();

    assert_eq!(
        Some(CommandProcessor::ERR_AI_OFF.to_string()),
        f.err(&mut ui_s, &format!("describe preview {id}"))
    );

    f.set(json!({"ai": {"enabled": true, "provider": "gemini", "endpoint": srv.base_url()}}));
    assert!(f.call(&mut ui_s, "ai setkey FAKE-GEMINI-KEY").0);

    let (ok, d, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok);
    let prev = d.unwrap();
    assert!(prev["redacted"].as_bool().unwrap());
    let tok = prev["token"].as_str().unwrap().to_string();

    let (ok2, d2, _) = f.call(&mut ui_s, &format!("describe send {tok}"));
    assert!(ok2);
    assert_eq!("A browser window.", d2.unwrap()["text"].as_str().unwrap());

    let reqs = srv.requests();
    assert_eq!(1, reqs.len());
    assert_eq!(Some("FAKE-GEMINI-KEY"), reqs[0].header("x-goog-api-key"));
    assert!(reqs[0].path.contains(":generateContent"));
    assert!(
        reqs[0].body.contains(&dotnet_base64::encode(b"REDACTED-IMAGE")),
        "describe send did not send redacted image bytes"
    );
    assert!(
        !reqs[0].body.contains(&dotnet_base64::encode(FAKE_WEBP)),
        "describe send leaked unredacted original image bytes"
    );
}

#[test]
fn describe_ticket_dropped_on_lock() {
    let _why = br_testwhy::why!("A4 (8d46ade): Describe preview tickets survived Lock; lock must clear all pending describe tickets and reject subsequent send (agents.md 2.2, 5)");
    let srv = FakeHttpServer::start();
    let f = CmdFixture::with_options("dpapi", true, Some(Arc::new(StubRedactor)));
    let mut ui_s = CmdFixture::ui_sess();
    let id = f
        .store
        .add_screen_capture(&screen(Utc::now(), "chrome.exe", "title", true))
        .unwrap();
    f.store.set_embedding(&id, &vec_seeded(4), &vec_info()).unwrap();
    f.set(json!({"ai": {"enabled": true, "provider": "gemini", "endpoint": srv.base_url()}}));
    assert!(f.call(&mut ui_s, "ai setkey FAKE-GEMINI-KEY").0);

    let (ok, d, err) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok, "preview failed: {err:?}");
    let tok = d.unwrap()["token"].as_str().unwrap().to_string();
    assert_eq!(1, f.p.describe_ticket_count());

    assert!(f.call(&mut ui_s, "lock").0);
    assert_eq!(0, f.p.describe_ticket_count(), "Lock must drop describe tickets");
    f.agent.unlocked.store(true, Ordering::Release);
    assert_eq!(
        Some(CommandProcessor::ERR_TOKEN.to_string()),
        f.err(&mut ui_s, &format!("describe send {tok}"))
    );
    assert!(srv.requests().is_empty());
}

type PreviewHook = Arc<Mutex<Option<Box<dyn Fn() + Send>>>>;

struct HookRedactor(PreviewHook);
impl DescribeRedactor for HookRedactor {
    fn redact(
        &self,
        _capture_id: &str,
        mut image: OutgoingImage,
        _ct: &CancelToken,
    ) -> Result<OutgoingImage, DescribeError> {
        if let Some(ref hook) = *self.0.lock().unwrap() {
            hook();
        }
        image.bytes = b"REDACTED-IMAGE".to_vec();
        image.redacted = true;
        Ok(image)
    }
    fn redacts_images(&self) -> bool {
        true
    }
}

fn describe_fixture_with_hook() -> (CmdFixture, PreviewHook, String) {
    let hook: PreviewHook = Arc::new(Mutex::new(None));
    let f = CmdFixture::with_options("dpapi", true, Some(Arc::new(HookRedactor(hook.clone()))));
    let id = f
        .store
        .add_screen_capture(&screen(Utc::now(), "chrome.exe", "title", true))
        .unwrap();
    f.store.set_embedding(&id, &vec_seeded(4), &vec_info()).unwrap();
    f.set(json!({"ai": {"enabled": true, "provider": "gemini", "endpoint": "http://127.0.0.1:9"}}));
    let mut ui_s = CmdFixture::ui_sess();
    assert!(f.call(&mut ui_s, "ai setkey FAKE-GEMINI-KEY").0);
    (f, hook, id)
}

#[test]
fn describe_preview_refused_when_locked_during_redaction() {
    let _why = br_testwhy::why!("A4 (8d46ade): Describe preview finished after Lock occurred during OCR redaction; describe epoch must refuse overtaken preview and leave no ticket (agents.md 5)");
    let (f, hook, id) = describe_fixture_with_hook();
    let agent = f.agent.clone();
    *hook.lock().unwrap() = Some(Box::new(move || {
        agent.unlocked.store(false, Ordering::Release);
        agent.status.lock().unwrap().locked = true;
        agent.raise_status();
    }));
    let mut ui_s = CmdFixture::ui_sess();
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(!ok, "preview must be refused after a Lock during redaction");
    assert!(err.is_some());
    assert_eq!(0, f.p.describe_ticket_count(), "no ticket may survive the Lock");
}

#[test]
fn describe_preview_refused_when_panic_clears_during_redaction() {
    let _why = br_testwhy::why!("A4 (8d46ade): Describe preview finished after Panic occurred during OCR redaction; describe epoch must refuse overtaken preview (agents.md 5)");
    let (f, hook, id) = describe_fixture_with_hook();
    let agent = f.agent.clone();
    *hook.lock().unwrap() = Some(Box::new(move || agent.raise_panic()));
    let mut ui_s = CmdFixture::ui_sess();
    let (ok, _, _) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(!ok, "preview must be refused after a Panic clear during redaction");
    assert_eq!(0, f.p.describe_ticket_count());

    *hook.lock().unwrap() = None;
    let (ok, _, err) = f.call(&mut ui_s, &format!("describe preview {id}"));
    assert!(ok, "preview failed: {err:?}");
    assert_eq!(1, f.p.describe_ticket_count());
}

#[test]
fn purge_app_name_and_site_host() {
    let _why = br_testwhy::why!("X1 (7ca50f3): purge app panicked on multi-byte names; purge_app_name strips path/.exe safely and purge_site_host extracts normalized host (agents.md 2.2, 5)");
    assert_eq!("claude", CommandProcessor::purge_app_name(r"C:\Apps\claude.exe"));
    assert_eq!("CHROME", CommandProcessor::purge_app_name("CHROME.EXE"));
    assert_eq!("日日", CommandProcessor::purge_app_name("日日"));
    assert_eq!("日本語", CommandProcessor::purge_app_name(r"D:\日本語.exe"));
    assert_eq!("é", CommandProcessor::purge_app_name("é"));
    assert_eq!(
        "www.google.com",
        CommandProcessor::purge_site_host("https://www.google.com/path?a=1")
    );
    assert_eq!("github.com", CommandProcessor::purge_site_host("github.com/org/repo"));
    assert_eq!("example.org", CommandProcessor::purge_site_host("example.org:8080"));
}

#[test]
fn guarded_settings_refused_while_locked() {
    let _why = br_testwhy::why!("d2ac660: security and AI settings were changeable while locked; guarded settings groups must fail with Store is locked. (agents.md 2.2, 5)");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    f.agent.unlocked.store(false, Ordering::Release);

    assert_eq!(
        Some(CommandProcessor::ERR_LOCKED.to_string()),
        f.err(&mut ui_s, "settings set {\"retention\":{\"days\":7}}")
    );
    assert_eq!(
        Some(CommandProcessor::ERR_LOCKED.to_string()),
        f.err(&mut ui_s, "settings set {\"inference\":{\"modelDir\":\"C:\\\\Models\"}}")
    );
}

#[test]
fn public_status_hides_store_stats_while_locked() {
    let _why = br_testwhy::why!("5726e65: public status/heartbeat leaked store row counts while locked; public status must zero store stats and queue counts when locked (agents.md 2.2, 5)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    f.set(json!({"ipc": {"workWhileLocked": false}}));
    f.agent.unlocked.store(false, Ordering::Release);
    f.agent.status.lock().unwrap().store.rows = 999;
    f.agent.status.lock().unwrap().queue.pending = 12;
    let (ok, d, _) = f.call(&mut pub_s, "status");
    assert!(ok);
    let data = d.unwrap();
    assert_eq!(0, data["store"]["rows"].as_i64().unwrap());
    assert_eq!(0, data["queue"]["pending"].as_i64().unwrap());
}

#[test]
fn replay_purge_refusal_becomes_err_purged_during() {
    let _why = br_testwhy::why!("dfe4d72: replay save cut by purge all must map to exact wire error ERR_PURGED_DURING (agents.md 2.2, 5)");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    *f.agent.on_save_replay.lock().unwrap() = Some(Box::new(|_| {
        Err(AgentError::InvalidOperation(
            "Purge all is running.".to_string(),
        ))
    }));
    assert_eq!(
        Some(CommandProcessor::ERR_PURGED_DURING.to_string()),
        f.err(&mut ui_s, "replay save")
    );
}

#[test]
fn removed_event_caps_ids_at_max_removed_ids() {
    let _why = br_testwhy::why!("documented: subscribe removed event clears ids and sets truncated=true when more than 500 capture IDs are removed (agents.md 2.2)");
    let notice = PurgeNotice {
        reason: "purge".to_string(),
        ids: (0..600).map(|i| format!("s_{i}")).collect(),
        from: None,
        to: None,
        newest: None,
        scope: None,
    };
    let ev = CommandProcessor::removed_event_for(&notice);
    assert!(ev.truncated);
    assert!(ev.ids.is_empty());
}

#[test]
fn cold_worker_gives_text_results_quickly_and_flags_them() {
    let _why = br_testwhy::why!("a875bbe: hybrid search against a cold worker must fall back to text after the short cold wait and flag degraded=vector (agents.md 2.2, 5)");
    let f = CmdFixture::new();
    f.p.set_cold_embed_wait_for_test(Duration::from_millis(200));
    let mut pub_s = CmdFixture::pub_sess();
    let _ = f
        .store
        .add_audio_capture(&audio(Utc::now(), "cold_worker_token", "teams.exe"))
        .unwrap();
    f.embedder.warm.store(false, Ordering::Release);
    *f.embedder.on_embed.lock().unwrap() = Some(Box::new(|_, ct| {
        ct.wait_timeout(Duration::from_secs(10));
        Err(EmbedError::Cancelled)
    }));
    let started = Instant::now();
    let (ok, d, _) = f.call(&mut pub_s, "search cold_worker_token");
    let elapsed = started.elapsed();
    assert!(ok);
    let data = d.unwrap();
    assert_eq!(1, data["count"].as_i64().unwrap());
    assert_eq!(Some(true), data["results"][0]["textMatch"].as_bool());
    assert_eq!(Some("vector"), data["degraded"].as_str());
    assert!(
        elapsed < Duration::from_secs(2),
        "cold worker search took {elapsed:?} (expected bounded by injected 200 ms wait)"
    );
}

#[test]
fn hello_missing_refuses_passphrase_protection_and_inline_verify() {
    let _why = br_testwhy::why!("D2/D3 (5bdf397): passphrase+hello without Hello locked users out and password unlock lacked inline passphrase verify (agents.md 2.2, 5)");
    let f = CmdFixture::with_options("dpapi", false, None);
    let mut ui_s = CmdFixture::ui_sess();
    assert_eq!(
        Some(CommandProcessor::ERR_PASSPHRASE_NEEDS_HELLO.to_string()),
        f.err(&mut ui_s, "settings set {\"security\":{\"keyProtection\":\"passphrase\"}}")
    );

    assert!(f.call(&mut ui_s, "passphrase verify {\"passphrase\":\"anything\"}").0);

    let fp = CmdFixture::with_options("passphrase", true, None);
    assert!(fp.vault.unlock_with_passphrase("correct-passphrase-123"));
    let mut ui_p = CmdFixture::ui_sess();
    assert!(
        !fp.call(&mut ui_p, "passphrase verify {\"passphrase\":\"wrong-passphrase\"}")
            .0
    );
    assert!(
        fp.call(
            &mut ui_p,
            "passphrase verify {\"passphrase\":\"correct-passphrase-123\"}"
        )
        .0
    );
}

#[test]
fn password_set_and_clear_report_error_when_io_fails_e2() {
    let _why = br_testwhy::why!("E2 (eae89fb): password set and clear reported ok when file I/O failed; must return exact save/remove error and leave state intact (agents.md 5)");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();

    assert!(f.call(&mut ui_s, "password set {\"current\":\"\",\"new\":\"oldpass1\"}").0);
    assert_eq!(PasswordCheck::Ok, f.password.verify(Some("oldpass1")));

    let tmp_path = f.home.path().join("keys").join("unlock.bin.tmp");
    if let Some(parent) = tmp_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    let locked_tmp = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(0)
        .open(&tmp_path)
        .expect("open locked tmp");

    let (ok, _, err) = f.call(&mut ui_s, "password set {\"current\":\"oldpass1\",\"new\":\"newpass22\"}");
    assert!(!ok);
    assert_eq!(Some(CommandProcessor::ERR_PASSWORD_SAVE.to_string()), err);

    assert_eq!(PasswordCheck::Ok, f.password.verify(Some("oldpass1")));
    assert_eq!(PasswordCheck::Wrong, f.password.verify(Some("newpass22")));

    drop(locked_tmp);
    let _ = fs::remove_file(&tmp_path);

    let bin_path = f.home.path().join("keys").join("unlock.bin");
    let locked_bin = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&bin_path)
        .expect("open locked bin");

    let (ok_clear, _, err_clear) = f.call(&mut ui_s, "password clear {\"current\":\"oldpass1\"}");
    assert!(!ok_clear);
    assert_eq!(Some(CommandProcessor::ERR_PASSWORD_REMOVE.to_string()), err_clear);

    drop(locked_bin);
    assert_eq!(PasswordCheck::Ok, f.password.verify(Some("oldpass1")));
}

#[test]
fn backward_clock_step_does_not_pin_search_rate_limit_b3() {
    let _why = br_testwhy::why!("B3 (eae89fb): setting system clock back pinned search rate limit indefinitely; limiter must use monotonic clock (agents.md 5)");
    let f = CmdFixture::new();
    let mut pub_s = CmdFixture::pub_sess();
    f.settings.try_update(&json!({
        "ipc": {
            "maxSearchPerMinute": 5
        }
    }));

    let base_instant = std::time::Instant::now();
    let now_instant = Arc::new(Mutex::new(base_instant));
    let now_instant_clone = now_instant.clone();
    f.p.set_monotonic_now_for_test(move || *now_instant_clone.lock().unwrap());

    for _ in 0..5 {
        assert!(f.call(&mut pub_s, "search test").0);
    }
    let (ok, _, err) = f.call(&mut pub_s, "search test");
    assert!(!ok);
    assert_eq!(Some("Rate limit exceeded.".to_string()), err);

    let wall_now = Arc::new(Mutex::new(Utc::now() - ChronoDuration::minutes(30)));
    let wall_clone = wall_now.clone();
    f.p.set_now_for_test(move || *wall_clone.lock().unwrap());

    let (ok2, _, err2) = f.call(&mut pub_s, "search test");
    assert!(!ok2);
    assert_eq!(Some("Rate limit exceeded.".to_string()), err2);

    *now_instant.lock().unwrap() = base_instant + Duration::from_secs(61);

    let (ok3, _, _) = f.call(&mut pub_s, "search test");
    assert!(ok3);
}

#[test]
fn replay_save_when_replay_off_returns_exact_error_b2() {
    let _why = br_testwhy::why!("B2 (175c6aa): replay save while replay was off returned Internal error.; must return exact ERR_REPLAY_OFF message (agents.md 5)");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    *f.agent.on_save_replay.lock().unwrap() = Some(Box::new(|_| {
        Err(br_core::AgentError::InvalidOperation(
            CommandProcessor::ERR_REPLAY_OFF.to_string(),
        ))
    }));
    let (ok, _, err) = f.call(&mut ui_s, "replay save");
    assert!(!ok);
    assert_eq!(Some(CommandProcessor::ERR_REPLAY_OFF), err.as_deref());
}

#[test]
fn replay_save_in_lite_names_the_edition_f15() {
    let _why = br_testwhy::why!("F15: replay save in BetterRecall Lite answered that instant replay is off, as if it could be turned on; the reply names the edition");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    *f.agent.on_save_replay.lock().unwrap() = Some(Box::new(|_| {
        Err(br_core::AgentError::InvalidOperation(
            CommandProcessor::ERR_NOT_IN_LITE.to_string(),
        ))
    }));
    let (ok, _, err) = f.call(&mut ui_s, "replay save");
    assert!(!ok);
    assert_eq!(Some("Not in BetterRecall Lite."), err.as_deref());
}

#[test]
fn replay_export_marks_export_running_for_auto_update_s3_10() {
    let _why = br_testwhy::why!("S3-10 (13f64ff): replay export did not block silent auto-update; ActiveExportGuard must set is_export_running while exporting (agents.md 5)");
    let f = Arc::new(CmdFixture::new());
    let mut ui_s = CmdFixture::ui_sess();
    let saw_running = Arc::new(AtomicBool::new(false));
    let saw_cb = saw_running.clone();
    let f_cb = f.clone();
    *f.agent.on_export_replay.lock().unwrap() = Some(Box::new(move |_, _, _| {
        saw_cb.store(f_cb.p.is_export_running(), Ordering::Release);
        Ok(())
    }));

    assert!(!f.p.is_export_running());
    let out = f.home.path().join("out.mp4");
    let cmd = format!("replay export clip1 {}", out.display());
    let (ok, _, err) = f.call(&mut ui_s, &cmd);
    assert!(ok, "expected replay export ok, got err={err:?}");
    assert!(
        saw_running.load(Ordering::Acquire),
        "is_export_running must be true while replay export executes"
    );
    assert!(
        !f.p.is_export_running(),
        "is_export_running must reset to false once replay export finishes"
    );
}

#[test]
fn password_setup_unlocks_a_pc_with_no_hello_and_no_password() {
    let _why = br_testwhy::why!("17d36d9: PCs without Hello or password could not unlock after lock; password setup sets password, switches method and unlocks (agents.md 2.2, 5)");
    use br_core::AgentControl;
    let f = CmdFixture::with_options("dpapi", false, None);
    let mut ui_s = CmdFixture::ui_sess();
    f.set(json!({"security": {"requireUnlock": true}}));
    f.agent.lock();
    assert!(!f.agent.is_unlocked());

    let (ok, _, err) = f.call(&mut ui_s, "password setup {\"new\":\"short\"}");
    assert!(!ok);
    assert_eq!(Some(CommandProcessor::ERR_PASSWORD_RULE.to_string()), err);

    let (ok, _, err) = f.call(&mut ui_s, "password setup {\"new\":\"firstpw1\"}");
    assert!(ok, "{err:?}");
    assert_eq!(PasswordCheck::Ok, f.password.verify(Some("firstpw1")));
    assert_eq!("password", f.settings.current().security.unlock_method);
    assert!(f.agent.is_unlocked());

    assert_eq!(
        Some(CommandProcessor::ERR_PASSWORD_ALREADY_SET.to_string()),
        f.err(&mut ui_s, "password setup {\"new\":\"secondpw2\"}")
    );
    assert_eq!(PasswordCheck::Ok, f.password.verify(Some("firstpw1")));
}

#[test]
fn password_setup_is_refused_while_hello_works() {
    let _why = br_testwhy::why!("documented: password setup is refused with ERR_SETUP_NOT_NEEDED when Windows Hello is available (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    assert_eq!(
        Some(CommandProcessor::ERR_SETUP_NOT_NEEDED.to_string()),
        f.err(&mut ui_s, "password setup {\"new\":\"firstpw1\"}")
    );
    assert!(!f.password.is_set());
}

#[test]
fn password_reset_with_recovery_code_or_hello() {
    let _why = br_testwhy::why!("17d36d9: password reset (Forgot password) verifies recovery code or Windows Hello without touching the key file, then sets password and unlocks (agents.md 2.2, 5)");
    use br_core::AgentControl;
    let f = CmdFixture::with_options("dpapi", false, None);
    let mut ui_s = CmdFixture::ui_sess();
    f.set(json!({"security": {"requireUnlock": true}}));
    assert!(
        f.call(&mut ui_s, "password setup {\"new\":\"forgotten1\"}")
            .0
    );
    let code = f.vault.create_recovery_code().expect("recovery code");
    f.agent.lock();

    assert_eq!(
        Some(CommandProcessor::ERR_WRONG_RECOVERY_CODE.to_string()),
        f.err(
            &mut ui_s,
            "password reset {\"code\":\"AAAA-BBBB-CCCC-DDDD\",\"new\":\"newpass22\"}"
        )
    );
    assert_eq!(PasswordCheck::Ok, f.password.verify(Some("forgotten1")));
    assert!(!f.agent.is_unlocked());

    let line = format!(
        "password reset {}",
        json!({"code": code, "new": "newpass22"})
    );
    let (ok, _, err) = f.call(&mut ui_s, &line);
    assert!(ok, "{err:?}");
    assert_eq!(PasswordCheck::Ok, f.password.verify(Some("newpass22")));
    assert!(f.agent.is_unlocked());

    assert_eq!(
        Some(CommandProcessor::ERR_HELLO_NOT_CONFIGURED.to_string()),
        f.err(&mut ui_s, "password reset {\"new\":\"third333\"}")
    );
    assert_eq!(PasswordCheck::Ok, f.password.verify(Some("newpass22")));
}

#[test]
fn password_clear_without_hello_resets_method_to_hello() {
    let _why = br_testwhy::why!("V2 (159fd02): unlock password could not be removed without Hello; password clear without Hello verifies current password and resets method to hello (agents.md 5)");
    use br_core::AgentControl;
    let f = CmdFixture::with_options("dpapi", false, None);
    let mut ui_s = CmdFixture::ui_sess();
    f.set(json!({"security": {"requireUnlock": true}}));
    assert!(f.call(&mut ui_s, "password setup {\"new\":\"firstpw1\"}").0);
    assert_eq!("password", f.settings.current().security.unlock_method);

    assert_eq!(
        Some(CommandProcessor::ERR_WRONG_PASSWORD.to_string()),
        f.err(&mut ui_s, "password clear {\"current\":\"wrongpw9\"}")
    );
    assert!(f.password.is_set());

    let (ok, _, err) = f.call(&mut ui_s, "password clear {\"current\":\"firstpw1\"}");
    assert!(ok, "{err:?}");
    assert!(!f.password.is_set());
    assert_eq!("hello", f.settings.current().security.unlock_method);

    f.agent.lock();
    let (ok, status, _) = f.call(&mut ui_s, "status");
    assert!(ok);
    assert_eq!("hello", status.unwrap()["unlockNeeds"]);
    let (ok, _, err) = f.call(&mut ui_s, "password setup {\"new\":\"secondpw2\"}");
    assert!(ok, "{err:?}");
    assert!(f.agent.is_unlocked());
}

#[test]
fn password_clear_with_hello_still_needs_method_switch() {
    let _why = br_testwhy::why!("V2 (159fd02): when Windows Hello is available, password clear must still refuse while security.unlockMethod is password (agents.md 2.2, 5)");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    assert!(f.call(&mut ui_s, "password set {\"new\":\"secret123\"}").0);
    assert!(f.call(&mut ui_s, "confirm-presence").0);
    assert!(
        f.call(
            &mut ui_s,
            "settings set {\"security\":{\"unlockMethod\":\"password\"}}"
        )
        .0
    );
    assert_eq!(
        Some(CommandProcessor::ERR_PASSWORD_IN_USE.to_string()),
        f.err(&mut ui_s, "password clear {\"current\":\"secret123\"}")
    );
    assert!(f.password.is_set());
    assert_eq!("password", f.settings.current().security.unlock_method);
}

fn no_hello_passphrase_setting_fixture() -> CmdFixture {
    use br_core::AgentControl;
    let f = CmdFixture::with_options("dpapi", false, None);
    f.set(json!({"security": {"requireUnlock": true, "keyProtection": "passphrase"}}));
    assert_eq!(KeyVault::MODE_DPAPI, f.vault.protection());
    *f.agent.unlock_detailed_result.lock().unwrap() =
        Some(br_core::HelloVerifyResult::NotConfiguredForUser);
    f.agent.lock();
    f
}

#[test]
fn a_lock_while_the_store_opens_is_not_undone_by_the_passphrase() {
    let _why = br_testwhy::why!("0.7.1 S1: the unlock with the passphrase waits until the store is open, and a lock during that wait (Win+L, Lock now) was undone when the unlock finished; the lock stays and the answer is not unlocked");
    for method in ["hello", "password"] {
        for (locked_meanwhile, unlocked) in [(true, false), (false, true)] {
            let f = CmdFixture::with_options("passphrase", true, None);
            f.set(json!({"security": {"keyProtection": "passphrase", "unlockMethod": method}}));
            f.agent.unlocked.store(false, Ordering::Release);
            f.agent.lock_while_store_opens.store(locked_meanwhile, Ordering::Release);
            let mut ui_s = CmdFixture::ui_sess();
            let (ok, data, err) = f.call(&mut ui_s, "unlock correct-passphrase-123");
            assert!(ok, "{method}: {err:?}");
            assert_eq!(unlocked, data.unwrap()["unlocked"], "{method}, locked meanwhile {locked_meanwhile}");
            assert_eq!(unlocked, f.agent.unlocked.load(Ordering::Acquire), "{method}, locked meanwhile {locked_meanwhile}");
        }
    }
}

#[test]
fn passphrase_setting_without_passphrase_key_and_no_hello() {
    let _why = br_testwhy::why!("V30 (159fd02): keyProtection=passphrase over an unwrapped key prompted for a nonexistent passphrase; key file decides unlockNeeds=newpassphrase (agents.md 5)");
    use br_core::AgentControl;
    let f = no_hello_passphrase_setting_fixture();
    let mut ui_s = CmdFixture::ui_sess();

    let (ok, status, _) = f.call(&mut ui_s, "status");
    assert!(ok);
    assert_eq!("newpassphrase", status.unwrap()["unlockNeeds"]);

    assert_eq!(
        Some(CommandProcessor::ERR_UNLOCK_REQUIRED.to_string()),
        f.err(&mut ui_s, "purge all DELETE")
    );
    let (ok, _, _) = f.call(&mut ui_s, "unlock");
    assert!(!ok);
    assert!(!f.agent.is_unlocked());
    assert_eq!(
        Some(CommandProcessor::ERR_PURGE_CONFIRM_DELETE.to_string()),
        f.err(&mut ui_s, "purge all")
    );
    let (ok, data, err) = f.call(&mut ui_s, "purge all DELETE");
    assert!(ok, "{err:?}");
    assert_eq!(0, f.purge_all_calls.load(Ordering::Acquire));
    let tok = data.unwrap()["confirm"].as_str().unwrap().to_string();
    let (ok, _, err) = f.call(&mut ui_s, &format!("purge confirm {tok}"));
    assert!(ok, "{err:?}");
    assert_eq!(1, f.purge_all_calls.load(Ordering::Acquire));
}

#[test]
fn new_passphrase_without_hello_wraps_the_key_and_unlocks() {
    let _why = br_testwhy::why!("66f6326: in newpassphrase state without Hello, unlock with a valid new passphrase wraps the key and unlocks the gate (agents.md 2.2, 5)");
    use br_core::AgentControl;
    let f = no_hello_passphrase_setting_fixture();
    let mut ui_s = CmdFixture::ui_sess();
    assert_eq!(
        Some(CommandProcessor::ERR_PASSPHRASE_RULE.to_string()),
        f.err(&mut ui_s, "unlock short")
    );
    assert!(!f.agent.is_unlocked());
    let (ok, _, err) = f.call(&mut ui_s, "unlock chosen-passphrase-1");
    assert!(ok, "{err:?}");
    assert!(f.agent.is_unlocked());
    assert_eq!(KeyVault::MODE_PASSPHRASE, f.vault.protection());

    let f = no_hello_passphrase_setting_fixture();
    assert!(f.call(&mut ui_s, "password setup {\"new\":\"firstpw1\"}").0);
    f.agent.lock();
    let (ok, status, _) = f.call(&mut ui_s, "status");
    assert!(ok);
    assert_eq!("password", status.unwrap()["unlockNeeds"]);
}

#[test]
fn info_is_ui_only_audited_and_reads_stored_facts() {
    let _why = br_testwhy::why!("documented: info <id> verb is UI-only, audited, returns CaptureInfo metadata and rejects public/MCP pipes (agents.md 2.2)");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    let mut pub_s = CmdFixture::pub_sess();
    let mut mcp_s = CmdFixture::mcp_sess();
    let id = f
        .store
        .add_screen_capture(&screen(Utc::now(), "chrome.exe", "info verb", true))
        .unwrap();
    let _ = f.store.take_pending_embeddings(10).unwrap();
    f.store.set_embedding(&id, &vec_seeded(2), &vec_info()).unwrap();

    for s in [&mut pub_s, &mut mcp_s] {
        let err = f.err(s, &format!("info {id}")).unwrap();
        assert!(err.starts_with("Unknown command"), "{err}");
    }
    assert_eq!(Some(CommandProcessor::USAGE_INFO.to_string()), f.err(&mut ui_s, "info"));
    assert_eq!(
        Some(CommandProcessor::ERR_NOT_FOUND.to_string()),
        f.err(&mut ui_s, "info s_missing")
    );

    let before = f.store.read_audit(50).unwrap().iter().filter(|a| a.verb == "info").count();
    let (ok, d, _) = f.call(&mut ui_s, &format!("info {id}"));
    assert!(ok);
    let info: br_contracts::CaptureInfo = serde_json::from_value(d.unwrap()).unwrap();
    assert_eq!("chrome.exe", info.exe);
    assert_eq!((1280, 720), (info.width, info.height));
    let after = f.store.read_audit(50).unwrap().iter().filter(|a| a.verb == "info").count();
    assert_eq!(before + 1, after);
}

#[test]
fn developer_mode_unlocks_an_empty_password_field() {
    let _why = br_testwhy::why!("0fa32b4: Developer Mode rejected an empty unlock password field; active Developer Mode must skip the password check on empty unlock");
    let f = CmdFixture::new();
    let mut ui_s = CmdFixture::ui_sess();
    assert!(f.call(&mut ui_s, "password set {\"new\":\"secret123\"}").0);
    assert!(f.call(&mut ui_s, "confirm-presence").0);
    assert!(f.call(&mut ui_s, "settings set {\"security\":{\"unlockMethod\":\"password\"}}").0);
    assert!(f.call(&mut ui_s, "lock").0);
    assert_eq!(
        Some(CommandProcessor::ERR_WRONG_PASSWORD.to_string()),
        f.err(&mut ui_s, "unlock"),
        "the password is needed outside Developer Mode"
    );
    f.set(json!({"developer": {"mode": true}}));
    br_contracts::developer::with_machine_flag_override(true, || {
        assert!(f.call(&mut ui_s, "unlock").0);
    });
    assert!(f.agent.unlocked.load(Ordering::Acquire));
}

#[test]
fn the_users_own_rule_needs_no_control_switch() {
    let _why = br_testwhy::why!("M6 (0.8.0): pause, resume, replay save and gpu yield in a saved rule failed with 'Control is off' until every script was allowed to pause; only a session marked as the user's own rule passes, and purge stays closed");
    let f = CmdFixture::new();
    let mut rule = CmdFixture::pub_sess();
    let off = Some(CommandProcessor::ERR_CONTROL_OFF.to_string());
    let lines = ["pause 60", "resume", "replay save", "gpu yield 60", "gpu release"];
    for line in lines {
        assert_eq!(off, f.err(&mut rule, line), "{line}");
    }
    rule.set_own_rule(true);
    for line in lines {
        assert_ne!(off, f.err(&mut rule, line), "{line}");
    }
    assert!(f.call(&mut rule, "pause 60").0);
    assert_eq!(off, f.err(&mut rule, "purge last 60"));
}

#[test]
fn u4_new_work_is_refused_while_an_urgent_update_installs_and_running_work_is_seen() {
    let _why = br_testwhy::why!("U4 (D-55 c) verified 2026-12-25: a replay export counts as running work, and while an urgent update holds work no save, export, backup or delete starts that the restart would cut off; reading goes on");
    let f = Arc::new(CmdFixture::new());
    let mut ui_s = CmdFixture::ui_sess();
    let saw = Arc::new(AtomicBool::new(false));
    let (saw_cb, f_cb) = (saw.clone(), f.clone());
    *f.agent.on_export_replay.lock().unwrap() = Some(Box::new(move |_, _, _| {
        saw_cb.store(f_cb.p.is_work_running(), Ordering::Release);
        Ok(())
    }));
    let export = format!("replay export clip1 {}", f.home.path().join("out.mp4").display());
    assert!(f.call(&mut ui_s, &export).0);
    assert!(saw.load(Ordering::Acquire) && !f.p.is_work_running());

    f.p.hold_work(true);
    for line in [export.as_str(), "replay save", "replay delete clip1", "purge {}", "backup now {}", "export {}", "logs-export {}"] {
        let (ok, _, err) = f.call(&mut ui_s, line);
        assert!(!ok && err.as_deref() == Some(br_core::CommandProcessor::ERR_UPDATE_INSTALLING), "{line}: {err:?}");
    }
    assert!(f.call(&mut ui_s, "status").0);
    for line in ["backup", "backup cancel"] {
        let (_, _, err) = f.call(&mut ui_s, line);
        assert_ne!(err.as_deref(), Some(br_core::CommandProcessor::ERR_UPDATE_INSTALLING), "sweep 24 F3: {line}");
    }
    assert!(!f.p.is_work_running());
    f.p.hold_work(false);
    assert!(f.call(&mut ui_s, &export).0);
}
