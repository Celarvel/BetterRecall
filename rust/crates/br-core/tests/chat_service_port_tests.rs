// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Sweep 6 G3 ported tests for `ChatShareGate`, `ProviderErrors`, `ProviderHttp`,
//! `AiBudget`, `ChatService`, and `CommandProcessor` `chat` verbs.

mod common;

use std::collections::HashSet;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use br_contracts::{
    AiDefaults, AiShare, AiUsage, CaptureDetail, CaptureKind, ChatEvent, PurgeScope, SearchHit,
    Settings, ThumbData,
};
use br_core::{
    AiBudget, BasicTextRedactor, CancelToken, ChatDeps, ChatFailure, ChatProvider, ChatService,
    ChatShareGate, CommandProcessor, DescribeError, DescribeRedactor, OutgoingImage,
    PassThroughRedactor, ProviderErrors, ProviderHttp, ProviderStreamError, ProviderTurn, ShareGateInput,
    SseReadError, TransportError,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::json;

use common::a3::{FakeEmbedder, FakeHttpServer, FakeThumbs};
use common::ports::{FixedRedactor, PortFixture, PortFixtureOpts, RecordingTransport, ScriptProvider};
use common::{TempStore, screen, vec_info, vec_seeded};

fn sample_hit(id: &str, kind: CaptureKind) -> SearchHit {
    SearchHit {
        id: id.to_string(),
        ts: DateTime::parse_from_rfc3339("2026-11-10T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc),
        kind,
        app: "chrome.exe".to_string(),
        title: "Inbox alice@example.com".to_string(),
        score: 1.0,
        snippet: "password: secret123".to_string(),
        has_thumb: true,
        duration_s: None,
        cosine: Some(0.9),
        text_match: true,
        weak: false,
        site: "mail.example.com".to_string(),
        replay_id: None,
        replay_offset_ms: None,
    }
}

struct ChatHarness {
    _t: TempStore,
    store: Arc<br_core::EncryptedStore>,
    settings: Arc<Mutex<Settings>>,
    embedder: Arc<FakeEmbedder>,
    _thumbs: Arc<FakeThumbs>,
    transport: Arc<RecordingTransport>,
    provider: Arc<ScriptProvider>,
    now: Arc<Mutex<DateTime<Utc>>>,
    _api_key: Arc<Mutex<Option<String>>>,
    service: Arc<ChatService>,
}

impl ChatHarness {
    fn new(redactor: Option<Arc<dyn DescribeRedactor>>) -> Self {
        let mut t = TempStore::new();
        let store = Arc::new(t.store.take().unwrap());
        let mut s = Settings::default();
        s.ai.enabled = true;
        s.ai.provider = AiDefaults::GEMINI.to_string();
        s.ai.endpoint = "https://example.invalid".to_string();
        s.ai.model = "gemini-2.5-flash".to_string();
        s.ai.share = AiShare::TEXT.to_string();
        s.ai.chat_max_hits = 5;
        s.ai.chat_max_images = 3;
        s.ai.chat_history = true;
        let settings = Arc::new(Mutex::new(s));
        let embedder = Arc::new(FakeEmbedder::new());
        let thumbs = Arc::new(FakeThumbs::new());
        let transport = Arc::new(RecordingTransport::new());
        let provider = Arc::new(ScriptProvider::new());
        let now = Arc::new(Mutex::new(
            DateTime::parse_from_rfc3339("2026-11-10T12:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        ));
        let api_key = Arc::new(Mutex::new(Some("AIzaSy-test".to_string())));

        let now_http = now.clone();
        let http = Arc::new(ProviderHttp::with_transport(
            transport.clone(),
            Some(Arc::new(move || *now_http.lock().unwrap())),
            Some(Arc::new(|_, ct| !ct.is_cancelled())),
        ));
        let s_fn = settings.clone();
        let st_fn = store.clone();
        let key_fn = api_key.clone();
        let prov_arc: Arc<dyn ChatProvider> = provider.clone();
        let service = Arc::new(ChatService::new(ChatDeps {
            settings: Arc::new(move || s_fn.lock().unwrap().clone()),
            store: Arc::new(move || Some(st_fn.clone())),
            embedder: embedder.clone(),
            thumbnailer: thumbs.clone(),
            api_key: Arc::new(move || key_fn.lock().unwrap().clone()),
            http,
            providers: Arc::new(move |_| Ok(prov_arc.clone())),
            image_redactor: redactor,
            text_redactor: ChatDeps::default_text_redactor(),
            audit: ChatDeps::noop_audit(),
            bypass: Default::default(),
        }));

        Self {
            _t: t,
            store,
            settings,
            embedder,
            _thumbs: thumbs,
            transport,
            provider,
            now,
            _api_key: api_key,
            service,
        }
    }

    fn send(&self, chat_id: Option<&str>, q: &str) -> Vec<ChatEvent> {
        let mut evs = Vec::new();
        self.service
            .send(chat_id, q, &mut |e| evs.push(e), &CancelToken::none(), None);
        evs
    }

    fn approve(&self, token: &str, remove: &[&str]) -> Vec<ChatEvent> {
        let rem: HashSet<String> = remove.iter().map(|s| (*s).to_string()).collect();
        let mut evs = Vec::new();
        self.service
            .approve(token, &rem, &mut |e| evs.push(e), &CancelToken::none(), None);
        evs
    }

    fn deny(&self, token: &str) -> Vec<ChatEvent> {
        let mut evs = Vec::new();
        self.service
            .deny(token, &mut |e| evs.push(e), &CancelToken::none(), None);
        evs
    }
}

#[test]
fn chat_share_gate_caps_period_tools_at_20() {
    let _why = br_testwhy::why!("C-5 (7d2be83): period tools shared up to 40 items instead of gate cap 20; ChatShareGate::MAX_HITS must cap shared items at 20 (agents.md 3.4, 5)");
    let hits: Vec<_> = (0..45)
        .map(|i| sample_hit(&format!("s_{i}"), CaptureKind::Screen))
        .collect();
    let build = |max_hits: i32| {
        ChatShareGate::build(ShareGateInput {
            hits: &hits,
            share: AiShare::METADATA,
            max_hits,
            max_images: 0,
            detail: &|_| None,
            thumb: &|_, _, _| None,
            image_redactor: None,
            text_redactor: &BasicTextRedactor,
            ct: &CancelToken::none(),
        })
        .hits
        .len()
    };
    assert_eq!(20, build(ChatShareGate::MAX_HITS));
    assert_eq!(20, build(100));
    assert_eq!(8, build(8));
}

#[test]
fn chat_share_gate_metadata_text_redactor_mix_and_stored_text() {
    let _why = br_testwhy::why!("414460f: OCR-off redactor passed unchecked images to cloud AI; ChatShareGate must fail closed on unchecked images, never attach images to audio, and redact text");
    struct AlternatingRedactor(AtomicI32);
    impl DescribeRedactor for AlternatingRedactor {
        fn redact(
            &self,
            _id: &str,
            mut image: OutgoingImage,
            _ct: &CancelToken,
        ) -> Result<OutgoingImage, DescribeError> {
            let n = self.0.fetch_add(1, Ordering::AcqRel);
            image.redacted = n == 0;
            image.bytes = FixedRedactor::REDACTED_BYTES.to_vec();
            Ok(image)
        }
        fn redacts_images(&self) -> bool {
            true
        }
    }

    let h1 = sample_hit("s_1", CaptureKind::Screen);
    let h2 = sample_hit("s_2", CaptureKind::Screen);
    let h_audio = sample_hit("a_1", CaptureKind::Audio);
    let red = AlternatingRedactor(AtomicI32::new(0));
    let plan = ChatShareGate::build(ShareGateInput {
        hits: &[h1.clone(), h2.clone(), h_audio],
        share: AiShare::TEXT_IMAGES,
        max_hits: 5,
        max_images: 3,
        detail: &|id| {
            Some(CaptureDetail {
                places: Vec::new(),
                id: id.to_string(),
                ts: Utc::now(),
                kind: CaptureKind::Screen,
                app: "chrome.exe".into(),
                title: "Page".into(),
                text: "OCR text secret: mypass123".into(),
                has_thumb: true,
                duration_s: None,
                site: "example.com".into(),
                replay_id: None,
                replay_offset_ms: None,
                fg_app: String::new(),
            })
        },
        thumb: &|id, w, _| {
            Some(ThumbData {
                id: id.into(),
                mime: "image/webp".into(),
                width: w,
                height: w * 9 / 16,
                bytes: vec![1, 2, 3],
            })
        },
        image_redactor: Some(&red),
        text_redactor: &BasicTextRedactor,
        ct: &CancelToken::none(),
    });
    assert_eq!(AiShare::TEXT_IMAGES, plan.share);
    assert!(plan.hits[0].image.is_some());
    assert!(plan.hits[1].image.is_none());
    assert!(plan.hits[2].image.is_none(), "audio never gets an image");
    assert!(plan.images_unavailable);
    assert!(!plan.hits[0].text.contains("mypass123"));
    assert!(plan.hits[0].text.contains("[redacted]"));

    let red_count = AlternatingRedactor(AtomicI32::new(0));
    let plan_txt = ChatShareGate::build(ShareGateInput {
        hits: std::slice::from_ref(&h1),
        share: AiShare::TEXT,
        max_hits: 5,
        max_images: 3,
        detail: &|id| {
            Some(CaptureDetail {
                places: Vec::new(),
                id: id.to_string(),
                ts: Utc::now(),
                kind: CaptureKind::Screen,
                app: "chrome.exe".into(),
                title: "Page".into(),
                text: "Stored OCR text only".into(),
                has_thumb: true,
                duration_s: None,
                site: "example.com".into(),
                replay_id: None,
                replay_offset_ms: None,
                fg_app: String::new(),
            })
        },
        thumb: &|id, w, _| {
            Some(ThumbData {
                id: id.into(),
                mime: "image/webp".into(),
                width: w,
                height: 432,
                bytes: vec![1, 2, 3],
            })
        },
        image_redactor: Some(&red_count),
        text_redactor: &BasicTextRedactor,
        ct: &CancelToken::none(),
    });
    assert_eq!(0, red_count.0.load(Ordering::Acquire));
    assert!(plan_txt.hits[0].text.contains("Stored OCR text only"));
    assert!(plan_txt.hits[0].image.is_none());

    let plan_pt = ChatShareGate::build(ShareGateInput {
        hits: &[h1],
        share: AiShare::TEXT_IMAGES,
        max_hits: 5,
        max_images: 3,
        detail: &|_| None,
        thumb: &|id, w, _| {
            Some(ThumbData {
                id: id.into(),
                mime: "image/webp".into(),
                width: w,
                height: 432,
                bytes: vec![1, 2, 3],
            })
        },
        image_redactor: Some(&PassThroughRedactor),
        text_redactor: &BasicTextRedactor,
        ct: &CancelToken::none(),
    });
    assert!(plan_pt.hits[0].image.is_none());
    assert!(plan_pt.images_unavailable);
}

#[test]
fn provider_errors_16_row_table_billing_retry_after_stream_policy_low_quota_and_budget() {
    let _why = br_testwhy::why!("documented: cloud provider error/billing classification, 20 s retry ceiling, <10% low-quota warning and 80%/100% daily budget rules (agents.md 3.4)");
    let now = DateTime::parse_from_rfc3339("2026-11-10T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let cases: &[(u16, &str, &str)] = &[
        (401, r#"{"error":{"type":"authentication_error","message":"bad key"}}"#, "auth"),
        (400, r#"{"error":{"details":[{"reason":"API_KEY_INVALID"}]}}"#, "auth"),
        (402, r#"{"error":{"message":"billing"}}"#, "quota"),
        (429, r#"{"error":{"type":"insufficient_quota","message":"no credit"}}"#, "quota"),
        (400, r#"{"error":{"type":"billing_error","message":"card declined"}}"#, "quota"),
        (400, r#"{"error":{"code":"credit_balance_exhausted"}}"#, "quota"),
        (400, r#"{"error":{"code":"organization_spend_limit_exceeded"}}"#, "quota"),
        (429, r#"{"error":{"status":"RESOURCE_EXHAUSTED","message":"quota exceeded"}}"#, "quota"),
        (413, r#"{"error":{"message":"too big"}}"#, "context"),
        (400, r#"{"error":{"code":"context_length_exceeded"}}"#, "context"),
        (400, r#"{"error":{"message":"prompt is too long"}}"#, "context"),
        (403, r#"{"error":{"type":"permission_error"}}"#, "forbidden"),
        (404, r#"{"error":{"code":"model_not_found"}}"#, "model"),
        (429, r#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#, "rate"),
        (529, r#"{"error":{"type":"overloaded_error"}}"#, "overloaded"),
        (500, r#"{"error":{"message":"boom"}}"#, "server"),
    ];
    for &(status, body, want_code) in cases {
        let f = ProviderErrors::from_http(status, body, &[], "m", now, Some("SECRET"));
        assert_eq!(want_code, f.code, "status={status} body={body}");
    }

    let f_ra = ProviderErrors::from_http(
        429,
        "{}",
        &[("Retry-After".to_string(), "12".to_string())],
        "m",
        now,
        None,
    );
    assert_eq!(Some(now + ChronoDuration::seconds(12)), f_ra.retry_at);
    assert_eq!(
        Some(Duration::from_secs(12)),
        ProviderErrors::retry_delay(&f_ra, 0, now)
    );
    let f_long = ChatFailure::new("rate", "wait", Some(now + ChronoDuration::seconds(60)));
    assert!(ProviderErrors::retry_delay(&f_long, 0, now).is_none());
    assert!(ProviderErrors::retry_delay(&f_ra, ProviderErrors::MAX_RETRIES, now).is_none());

    assert_eq!(
        "overloaded",
        ProviderErrors::from_stream(&ProviderStreamError::new("overloaded_error", "busy"), "m", now, None).code
    );
    assert_eq!(
        "rate",
        ProviderErrors::from_stream(&ProviderStreamError::new("RESOURCE_EXHAUSTED", "limit"), "m", now, None).code
    );
    assert_eq!(
        "auth",
        ProviderErrors::from_stream(&ProviderStreamError::new("authentication_error", "bad"), "m", now, None).code
    );

    let low_hdrs = vec![
        ("x-ratelimit-limit-requests".to_string(), "100".to_string()),
        ("x-ratelimit-remaining-requests".to_string(), "5".to_string()),
    ];
    assert!(ProviderErrors::low_quota_warning(&low_hdrs).is_some());
    let ok_hdrs = vec![
        ("x-ratelimit-limit-requests".to_string(), "100".to_string()),
        ("x-ratelimit-remaining-requests".to_string(), "50".to_string()),
    ];
    assert!(ProviderErrors::low_quota_warning(&ok_hdrs).is_none());

    let u_ok = AiUsage {
        day: "2026-11-10".into(),
        requests: 7,
        tokens: 500,
        request_limit: 10,
        token_limit: 1000,
    };
    assert!(AiBudget::check(&u_ok).is_none());
    assert!(AiBudget::warning(&u_ok).is_none());

    let u_warn = AiUsage {
        requests: 8,
        ..u_ok.clone()
    };
    assert!(AiBudget::check(&u_warn).is_none());
    assert!(AiBudget::warning(&u_warn).is_some());

    let u_over_req = AiUsage {
        requests: 10,
        ..u_ok.clone()
    };
    assert_eq!("budget", AiBudget::check(&u_over_req).unwrap().code);

    let u_over_tok = AiUsage {
        requests: 1,
        tokens: 1000,
        ..u_ok
    };
    assert_eq!("budget", AiBudget::check(&u_over_tok).unwrap().code);
}

#[test]
fn provider_http_retries_server_error_recovery_and_no_retry_cases() {
    let _why = br_testwhy::why!("documented: ProviderHttp retries 5xx server errors up to 2 times and never retries 401 auth errors (agents.md 3.4)");
    let now = DateTime::parse_from_rfc3339("2026-11-10T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let tr = Arc::new(RecordingTransport::new());
    tr.push_status(503, r#"{"error":{"message":"busy"}}"#, Vec::new());
    tr.push_ok("recovered", Vec::new());

    let http = ProviderHttp::with_transport(
        tr.clone(),
        Some(Arc::new(move || now)),
        Some(Arc::new(|_, _| true)),
    );
    let mut retries = 0;
    let mut hook = |_: &ChatFailure, _: Duration| retries += 1;
    let resp = http
        .send(
            || br_core::HttpRequest::post_json("https://example.invalid/x", b"{}".to_vec()),
            "https://example.invalid",
            "m",
            None,
            Some(&mut hook),
            &CancelToken::none(),
        )
        .expect("should recover on retry");
    assert_eq!(200, resp.status);
    assert_eq!(1, retries);
    assert_eq!(2, tr.recorded().len());

    tr.push_status(401, r#"{"error":{"message":"bad key"}}"#, Vec::new());
    let mut retries2 = 0;
    let mut hook2 = |_: &ChatFailure, _: Duration| retries2 += 1;
    let err = http
        .send(
            || br_core::HttpRequest::post_json("https://example.invalid/x", b"{}".to_vec()),
            "https://example.invalid",
            "m",
            None,
            Some(&mut hook2),
            &CancelToken::none(),
        )
        .unwrap_err();
    assert_eq!("auth", err.0.code);
    assert_eq!(0, retries2);
}

#[test]
fn chat_tells_the_share_level_of_the_content_it_still_sends_d2() {
    let _why = br_testwhy::why!("D-2: after lowering ai.share a chat kept sending older content and nothing told the window; ChatDetail.shared and the start and done events carry the level of the kept transcript");
    let h = ChatHarness::new(Some(Arc::new(FixedRedactor::ok())));
    let t = *h.now.lock().unwrap() - ChronoDuration::minutes(10);
    let id = h
        .store
        .add_screen_capture(&screen(t, "chrome.exe", "Acme invoice", true))
        .unwrap();
    h.store.set_embedding(&id, &vec_seeded(1), &vec_info()).unwrap();
    h.embedder.map.lock().unwrap().insert("invoice".to_string(), vec_seeded(1));

    h.settings.lock().unwrap().ai.share = AiShare::TEXT.to_string();
    h.provider.push(ScriptProvider::search("invoice", 1));
    h.provider.push(ScriptProvider::answer("Found Acme invoice", "end"));
    let evs = h.send(None, "find my invoice");
    let start = evs.iter().find(|e| e.event_type == "start").unwrap();
    assert_eq!(None, start.share);
    let chat_id = start.chat_id.clone().unwrap();
    let token = evs.iter().find(|e| e.event_type == "approval").unwrap().token.clone().unwrap();
    let done = h.approve(&token, &[]);
    let done = done.iter().find(|e| e.event_type == "done").unwrap();
    assert_eq!(Some(AiShare::TEXT), done.share.as_deref());

    h.settings.lock().unwrap().ai.share = AiShare::METADATA.to_string();
    assert_eq!(Some(AiShare::TEXT), h.service.get(&chat_id).unwrap().shared.as_deref());
    h.provider.push(ScriptProvider::answer("Again", "end"));
    let evs = h.send(Some(&chat_id), "and now?");
    let start = evs.iter().find(|e| e.event_type == "start").unwrap();
    assert_eq!(Some(AiShare::TEXT), start.share.as_deref());

    h.settings.lock().unwrap().ai.model = "another-model".to_string();
    assert_eq!(None, h.service.get(&chat_id).unwrap().shared, "another model starts without the old content");
}

#[test]
fn shared_level_reads_every_provider_format_d2() {
    let _why = br_testwhy::why!("D-2: the kept transcript has the shape of its provider; shared_level finds the highest level in each, and counts images only when one was sent");
    let text = |level: &str| format!("Captures from the user's history (share level {level}). Cite them as [S1], [S2]:\n[S1] 2026-12-23 | screen | app: a.exe");
    let claude = |level: &str, image: bool| {
        let mut inner = vec![serde_json::json!({ "type": "text", "text": text(level) })];
        if image {
            inner.push(serde_json::json!({ "type": "image", "source": { "type": "base64", "data": "AA==" } }));
        }
        serde_json::json!({ "role": "user", "content": [{ "type": "tool_result", "content": inner }] })
    };
    let gemini = serde_json::json!({ "role": "user", "parts": [{ "functionResponse": { "response": { "result": text("text") } } }] });
    let openai = serde_json::json!({ "role": "tool", "content": text("metadata") });
    let level = |v: &[serde_json::Value]| ChatShareGate::shared_level(v);
    assert_eq!(Some("text"), level(std::slice::from_ref(&gemini)));
    assert_eq!(Some("metadata"), level(std::slice::from_ref(&openai)));
    assert_eq!(Some("text"), level(&[openai.clone(), gemini, openai]));
    assert_eq!(Some("textImages"), level(&[claude("textImages", true)]));
    assert_eq!(Some("text"), level(&[claude("textImages", false)]));
    let none = "Captures from the user's history (share level text). Cite them as [S1], [S2]:\nThe dates could not be read.";
    assert_eq!(None, level(&[serde_json::json!({ "role": "tool", "content": none })]));
    assert_eq!(None, level(&[]));
}

#[test]
fn chat_service_first_share_same_chat_new_chat_deny_and_share_levels() {
    let _why = br_testwhy::why!("documented: chat approval asks on first share, hides titles at metadata tier, and asks again when raising ai.share or starting a new chat (agents.md 3.4)");
    let h = ChatHarness::new(Some(Arc::new(FixedRedactor::ok())));
    let t = *h.now.lock().unwrap() - ChronoDuration::minutes(10);
    let id = h
        .store
        .add_screen_capture(&screen(t, "chrome.exe", "Acme invoice", true))
        .unwrap();
    h.store
        .set_embedding(&id, &vec_seeded(1), &vec_info())
        .unwrap();
    h.embedder
        .map
        .lock()
        .unwrap()
        .insert("invoice".to_string(), vec_seeded(1));

    h.settings.lock().unwrap().ai.share = AiShare::METADATA.to_string();
    h.provider.push(ScriptProvider::search("invoice", 1));
    h.provider.push(ScriptProvider::answer("Metadata answer", "end"));
    let evs_meta = h.send(None, "find my invoice");
    let chat_id = evs_meta
        .iter()
        .find(|e| e.event_type == "start")
        .unwrap()
        .chat_id
        .clone()
        .unwrap();
    let app_meta = evs_meta
        .iter()
        .find(|e| e.event_type == "approval")
        .expect("approval event");
    let meta_item = &app_meta.items.as_ref().unwrap()[0];
    assert_eq!("", meta_item.title, "metadata card must hide capture title");
    assert!(!meta_item.text.contains("Acme invoice"));
    assert_eq!(1, h.transport.recorded().len());
    let tok_meta = app_meta.token.clone().unwrap();
    let evs_meta_ok = h.approve(&tok_meta, &[]);
    assert!(evs_meta_ok.iter().any(|e| e.event_type == "done"));
    assert_eq!(2, h.transport.recorded().len());

    h.settings.lock().unwrap().ai.share = AiShare::TEXT.to_string();
    h.provider.push(ScriptProvider::search("invoice", 1));
    h.provider.push(ScriptProvider::answer("Found Acme invoice", "end"));
    let evs_up = h.send(Some(&chat_id), "show text now");
    let app_text = evs_up
        .iter()
        .find(|e| e.event_type == "approval")
        .expect("raising share level must ask approval again");
    assert!(app_text.items.as_ref().unwrap()[0].title.contains("Acme invoice"));
    let tok_text = app_text.token.clone().unwrap();
    let evs_text_ok = h.approve(&tok_text, &[]);
    assert!(evs_text_ok.iter().any(|e| e.event_type == "text" && e.text.as_deref() == Some("Found Acme invoice")));
    assert!(evs_text_ok.iter().any(|e| e.event_type == "done"));

    h.provider.push(ScriptProvider::search("invoice", 1));
    h.provider.push(ScriptProvider::answer("Same invoice again", "end"));
    let evs3 = h.send(Some(&chat_id), "check again");
    assert!(!evs3.iter().any(|e| e.event_type == "approval"));
    assert!(evs3.iter().any(|e| e.event_type == "done"));

    h.provider.push(ScriptProvider::search("invoice", 1));
    let evs_new = h.send(None, "new chat invoice");
    let tok_deny = evs_new
        .iter()
        .find(|e| e.event_type == "approval")
        .expect("new chat needs approval")
        .token
        .clone()
        .unwrap();

    h.provider.push(ScriptProvider::answer("Okay, skipped.", "end"));
    let evs_denied = h.deny(&tok_deny);
    assert!(evs_denied.iter().any(|e| e.event_type == "done"));
    let last_tool = h.provider.tool_outputs.lock().unwrap().last().unwrap().clone();
    assert!(!last_tool.text.contains("Acme invoice"));
}

#[test]
fn chat_service_images_redactor_and_stored_redacted_text() {
    let _why = br_testwhy::why!("414460f: textImages chat share must send only redacted image bytes from the describe redactor and redacted stored text (agents.md 3.4)");
    let h = ChatHarness::new(Some(Arc::new(FixedRedactor::ok())));
    h.settings.lock().unwrap().ai.share = AiShare::TEXT_IMAGES.to_string();
    let t = *h.now.lock().unwrap() - ChronoDuration::minutes(5);
    let mut s = screen(t, "chrome.exe", "Bank email alice@example.com", true);
    s.text = Some("password: secret123".to_string());
    let id = h.store.add_screen_capture(&s).unwrap();
    h.store
        .set_embedding(&id, &vec_seeded(3), &vec_info())
        .unwrap();
    h.embedder
        .map
        .lock()
        .unwrap()
        .insert("Bank".to_string(), vec_seeded(3));

    h.provider.push(ScriptProvider::search("Bank", 1));
    h.provider.push(ScriptProvider::answer("Reviewed", "end"));
    let evs = h.send(None, "check bank");
    let app = evs.iter().find(|e| e.event_type == "approval").unwrap();
    let item = &app.items.as_ref().unwrap()[0];
    assert!(!item.text.contains("alice@example.com"));
    assert!(!item.text.contains("secret123"));
    assert_eq!(Some(FixedRedactor::REDACTED_BYTES.to_vec()), item.image);

    let tok = app.token.as_deref().unwrap();
    let evs_app = h.approve(tok, &[]);
    assert!(evs_app.iter().any(|e| e.event_type == "done"));
    let out = h.provider.tool_outputs.lock().unwrap().last().unwrap().clone();
    assert_eq!(1, out.images.len());
    assert_eq!(FixedRedactor::REDACTED_BYTES, out.images[0].bytes.as_slice());
}

#[test]
fn a_local_model_without_images_gets_text_only() {
    let _why = br_testwhy::why!("0.7.1 hand check x-local-images: with Local AI and ai.localVision off, AI Ask still sent the pictures and then said that more had been shared than now; the level that may be sent decides what the chat sends");
    let run = |vision: bool| {
        let h = ChatHarness::new(Some(Arc::new(FixedRedactor::ok())));
        {
            let mut s = h.settings.lock().unwrap();
            s.ai.share = AiShare::TEXT_IMAGES.to_string();
            s.ai.provider = AiDefaults::LOCAL.to_string();
            s.ai.endpoint = "http://127.0.0.1:11434".to_string();
            s.ai.model = "m".to_string();
            s.ai.local_vision = vision;
        }
        let t = *h.now.lock().unwrap() - ChronoDuration::minutes(5);
        let id = h.store.add_screen_capture(&screen(t, "chrome.exe", "Bank", true)).unwrap();
        h.store.set_embedding(&id, &vec_seeded(3), &vec_info()).unwrap();
        h.embedder.map.lock().unwrap().insert("Bank".to_string(), vec_seeded(3));
        h.provider.push(ScriptProvider::search("Bank", 1));
        h.provider.push(ScriptProvider::answer("Reviewed", "end"));
        let evs = h.send(None, "check bank");
        let app = evs.iter().find(|e| e.event_type == "approval").unwrap();
        let shown = app.items.as_ref().unwrap().iter().filter(|i| i.image.is_some()).count();
        h.approve(app.token.as_deref().unwrap(), &[]);
        let out = h.provider.tool_outputs.lock().unwrap().last().unwrap().clone();
        (shown, out.images.len())
    };
    assert_eq!((0, 0), run(false));
    assert_eq!((1, 1), run(true));
}

#[test]
fn chat_service_budget_retries_auth_offline_low_quota_order_and_rollback() {
    let _why = br_testwhy::why!("documented: chat emits low-quota warning before text, caps retries at MAX_RETRIES, never retries auth, and rolls back failed turns (agents.md 3.4)");
    let h = ChatHarness::new(None);
    h.settings.lock().unwrap().ai.daily_requests = 5;

    h.transport.push_ok(
        "",
        vec![
            ("x-ratelimit-limit-requests".into(), "100".into()),
            ("x-ratelimit-remaining-requests".into(), "2".into()),
        ],
    );
    h.provider.push(ScriptProvider::answer("Low quota answer", "end"));
    let evs = h.send(None, "hello quota");
    let warn_idx = evs
        .iter()
        .position(|e| e.event_type == "warning" && e.code.as_deref() == Some("ratelimit"))
        .expect("ratelimit warning event");
    let text_idx = evs
        .iter()
        .position(|e| e.event_type == "text")
        .expect("text event");
    assert!(
        warn_idx < text_idx,
        "ratelimit warning ({warn_idx}) must precede text ({text_idx})"
    );

    h.transport
        .push_status(503, r#"{"error":{"message":"temp"}}"#, Vec::new());
    h.transport.push_ok("", Vec::new());
    h.provider.push(ScriptProvider::answer("After retry", "end"));
    let evs = h.send(None, "retry please");
    assert!(evs.iter().any(|e| e.event_type == "warning" && e.code.as_deref() == Some("retry")));
    assert!(evs.iter().any(|e| e.event_type == "done"));

    let chats_before_rate = h.service.list(50).len();
    for _ in 0..=ProviderErrors::MAX_RETRIES {
        h.transport.push_status(
            429,
            r#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#,
            vec![("Retry-After".into(), "5".into())],
        );
    }
    let evs_rate = h.send(None, "rate limited");
    let retry_warns = evs_rate
        .iter()
        .filter(|e| e.event_type == "warning" && e.code.as_deref() == Some("retry"))
        .count();
    assert_eq!(ProviderErrors::MAX_RETRIES as usize, retry_warns);
    let rate_err = evs_rate
        .iter()
        .find(|e| e.event_type == "error" && e.code.as_deref() == Some("rate"))
        .expect("final rate error");
    let now = *h.now.lock().unwrap();
    assert_eq!(Some(now + ChronoDuration::seconds(5)), rate_err.retry_at);
    assert_eq!(chats_before_rate, h.service.list(50).len());

    let chats_before = h.service.list(50).len();
    let reqs_before_auth = h.transport.recorded().len();
    h.transport.push_status(
        401,
        r#"{"error":{"message":"invalid key AIzaSy-test rejected"}}"#,
        Vec::new(),
    );
    let evs = h.send(None, "will fail auth");
    let auth_ev = evs
        .iter()
        .find(|e| e.event_type == "error" && e.code.as_deref() == Some("auth"))
        .expect("auth error");
    assert!(
        !auth_ev.text.as_deref().unwrap_or("").contains("AIzaSy-test"),
        "API key must be scrubbed from error event: {:?}",
        auth_ev.text
    );
    assert_eq!(reqs_before_auth + 1, h.transport.recorded().len(), "auth must not retry");
    assert_eq!(chats_before, h.service.list(50).len());

    h.transport.push_err(|| TransportError::Offline("down".into()));
    let evs = h.send(None, "offline test");
    assert!(evs.iter().any(|e| e.event_type == "error" && e.code.as_deref() == Some("offline")));

    let today = AiBudget::today(*h.now.lock().unwrap());
    h.store.add_ai_usage(&today, 5, 0).unwrap();
    let reqs_before = h.transport.recorded().len();
    let evs = h.send(None, "over budget");
    assert!(evs.iter().any(|e| e.event_type == "error" && e.code.as_deref() == Some("budget")));
    assert_eq!(reqs_before, h.transport.recorded().len());
}

#[test]
fn chat_service_refusal_truncation_rounds_too_many_calls_locked_and_validation() {
    let _why = br_testwhy::why!("documented: chat enforces 1-4000 char input, 10-min 1-use approval tokens, max 3 searches/round, max 5 model calls and lock checks (agents.md 2.2, 3.4)");
    let h = ChatHarness::new(None);
    let t = *h.now.lock().unwrap() - ChronoDuration::minutes(5);
    let id = h
        .store
        .add_screen_capture(&screen(t, "app.exe", "token-expiry-doc", false))
        .unwrap();
    h.store.set_embedding(&id, &vec_seeded(77), &vec_info()).unwrap();
    h.embedder
        .map
        .lock()
        .unwrap()
        .insert("token-expiry-doc".into(), vec_seeded(77));

    let evs = h.send(None, "   ");
    assert!(evs.iter().any(|e| e.event_type == "error" && e.code.as_deref() == Some("bad_request")));
    let big = "a".repeat(ChatService::MAX_QUESTION_CHARS + 1);
    let evs = h.send(None, &big);
    assert!(evs.iter().any(|e| e.event_type == "error" && e.code.as_deref() == Some("bad_request")));
    let evs_unk = h.send(Some("no-such-chat"), "hello");
    assert!(evs_unk.iter().any(|e| e.event_type == "error" && e.code.as_deref() == Some("not_found")));
    let evs_bad_tok = h.approve("no-such-token", &[]);
    assert!(evs_bad_tok.iter().any(|e| e.event_type == "error" && e.code.as_deref() == Some("token")));

    let reqs_before_exp = h.transport.recorded().len();
    h.provider.push(ScriptProvider::search("token-expiry-doc", 1));
    let evs_exp = h.send(None, "find expiry doc");
    let tok_exp = evs_exp
        .iter()
        .find(|e| e.event_type == "approval")
        .unwrap()
        .token
        .clone()
        .unwrap();
    assert_eq!(reqs_before_exp + 1, h.transport.recorded().len());
    *h.now.lock().unwrap() += ChronoDuration::seconds(ChatService::APPROVAL_LIFETIME_SECS + 1);
    let evs_exp_res = h.approve(&tok_exp, &[]);
    assert!(evs_exp_res.iter().any(|e| e.event_type == "error" && e.code.as_deref() == Some("token")));
    assert_eq!(reqs_before_exp + 1, h.transport.recorded().len());

    h.provider.push(ScriptProvider::answer("", "refusal"));
    let evs = h.send(None, "refuse me");
    assert!(evs.iter().any(|e| e.event_type == "error" && e.code.as_deref() == Some("refused")));

    h.provider.push(ScriptProvider::answer("Cut off", "max_tokens"));
    let evs = h.send(None, "truncate me");
    assert!(evs.iter().any(|e| e.event_type == "warning" && e.code.as_deref() == Some("truncated")));

    let h_calls = ChatHarness::new(None);
    h_calls
        .provider
        .push(ScriptProvider::search("nonexistent-term-xyz", ChatService::MAX_CALLS_PER_ROUND + 2));
    h_calls.provider.push(ScriptProvider::answer("done after cap", "end"));
    let evs_cap = h_calls.send(None, "too many calls");
    let search_count = evs_cap.iter().filter(|e| e.event_type == "search").count();
    assert_eq!(ChatService::MAX_CALLS_PER_ROUND, search_count);
    let outputs = h_calls.provider.tool_outputs.lock().unwrap().clone();
    assert_eq!(ChatService::MAX_CALLS_PER_ROUND + 2, outputs.len());
    assert!(
        outputs.last().unwrap().text.contains("Too many searches"),
        "expected excess tool output to mention 'Too many searches', got {:?}",
        outputs.last().unwrap().text
    );
    assert_eq!("done", evs_cap.last().unwrap().event_type);

    let h_rounds = ChatHarness::new(None);
    for _ in 0..ChatService::MAX_ROUNDS {
        h_rounds
            .provider
            .push(ScriptProvider::search("nonexistent-term-xyz", 1));
    }
    let evs_rounds = h_rounds.send(None, "loop forever");
    assert!(
        evs_rounds
            .iter()
            .any(|e| e.event_type == "warning" && e.code.as_deref() == Some("rounds")),
        "expected warning code='rounds': {evs_rounds:?}"
    );
    assert_eq!("done", evs_rounds.last().unwrap().event_type);

    let h_err = ChatHarness::new(None);
    h_err
        .provider
        .push_err(SseReadError::Stream(ProviderStreamError::new(
            "overloaded_error",
            "stream overloaded",
        )));
    let evs = h_err.send(None, "stream fail");
    assert!(evs.iter().any(|e| e.event_type == "error" && e.code.as_deref() == Some("overloaded")));
}

#[test]
fn chat_service_later_searches_removed_capture_history_off_and_model_change() {
    let _why = br_testwhy::why!("cf515a5, bbb4259: later searches shared unseen captures and endpoint changes sent unapproved recaps; must re-approve unseen hits and drop recaps (agents.md 5)");
    let h = ChatHarness::new(None);
    let t = *h.now.lock().unwrap() - ChronoDuration::minutes(10);
    let id1 = h
        .store
        .add_screen_capture(&screen(t, "app1.exe", "alpha project", false))
        .unwrap();
    let id2 = h
        .store
        .add_screen_capture(&screen(t + ChronoDuration::minutes(1), "app2.exe", "beta project", false))
        .unwrap();
    h.store.set_embedding(&id1, &vec_seeded(1), &vec_info()).unwrap();
    h.store.set_embedding(&id2, &vec_seeded(2), &vec_info()).unwrap();
    h.embedder.map.lock().unwrap().insert("alpha".into(), vec_seeded(1));
    h.embedder.map.lock().unwrap().insert("beta".into(), vec_seeded(2));

    h.provider.push(ScriptProvider::search_in("alpha", "app1.exe"));
    h.provider.push(ScriptProvider::answer("Saw alpha", "end"));
    let evs = h.send(None, "alpha?");
    let chat_id = evs.iter().find(|e| e.event_type == "start").unwrap().chat_id.clone().unwrap();
    let tok = evs.iter().find(|e| e.event_type == "approval").unwrap().token.clone().unwrap();
    let evs_a0 = h.approve(&tok, &[]);
    assert!(evs_a0.iter().any(|e| e.event_type == "done"));

    h.provider.push(ScriptProvider::search_in("alpha", "app1.exe"));
    h.provider.push(ScriptProvider::search_in("beta", "app2.exe"));
    h.provider.push(ScriptProvider::answer("Declined beta", "end"));
    let evs_b19_deny = h.send(Some(&chat_id), "check alpha then beta (decline)");
    let app_b19 = evs_b19_deny
        .iter()
        .find(|e| e.event_type == "approval")
        .expect("round-2 unreviewed capture must ask approval");
    assert_eq!(Some(ChatService::MORE_CAPTURES_NOTE), app_b19.text.as_deref());
    let b19_ids: Vec<&str> = app_b19
        .items
        .as_ref()
        .unwrap()
        .iter()
        .map(|i| i.id.as_str())
        .collect();
    assert_eq!(vec![id2.as_str()], b19_ids);
    assert!(
        h.transport
            .recorded()
            .iter()
            .all(|r| !r.body.contains("beta project")),
        "unapproved beta project leaked before approval"
    );
    let evs_declined = h.deny(app_b19.token.as_deref().unwrap());
    assert!(evs_declined.iter().any(|e| e.event_type == "done"));
    assert!(
        h.transport
            .recorded()
            .iter()
            .all(|r| !r.body.contains("beta project")),
        "declined beta project leaked into request body"
    );

    let h_b19 = ChatHarness::new(None);
    let b_id1 = h_b19.store.add_screen_capture(&screen(t, "app1.exe", "alpha project", false)).unwrap();
    let b_id2 = h_b19.store.add_screen_capture(&screen(t, "app2.exe", "beta project", false)).unwrap();
    h_b19.store.set_embedding(&b_id1, &vec_seeded(1), &vec_info()).unwrap();
    h_b19.store.set_embedding(&b_id2, &vec_seeded(2), &vec_info()).unwrap();
    h_b19.embedder.map.lock().unwrap().insert("alpha".into(), vec_seeded(1));
    h_b19.embedder.map.lock().unwrap().insert("beta".into(), vec_seeded(2));

    h_b19.provider.push(ScriptProvider::search_in("alpha", "app1.exe"));
    h_b19.provider.push(ScriptProvider::answer("Saw alpha", "end"));
    let evs1 = h_b19.send(None, "alpha?");
    let cid_b19 = evs1.iter().find(|e| e.event_type == "start").unwrap().chat_id.clone().unwrap();
    let tok1 = evs1.iter().find(|e| e.event_type == "approval").unwrap().token.clone().unwrap();
    let evs_a1 = h_b19.approve(&tok1, &[]);
    assert!(evs_a1.iter().any(|e| e.event_type == "done"));

    h_b19.provider.push(ScriptProvider::search_in("alpha", "app1.exe"));
    h_b19.provider.push(ScriptProvider::search_in("beta", "app2.exe"));
    h_b19.provider.push(ScriptProvider::answer("Approved beta answer", "end"));
    let evs2_b = h_b19.send(Some(&cid_b19), "check alpha then beta (approve)");
    let app_b2 = evs2_b
        .iter()
        .find(|e| e.event_type == "approval")
        .expect("round-2 unreviewed capture must ask approval");
    let tok_r2 = app_b2.token.as_ref().unwrap();
    let evs_a2 = h_b19.approve(tok_r2, &[]);
    assert_eq!("done", evs_a2.last().unwrap().event_type);
    assert!(
        h_b19.transport.recorded().last().unwrap().body.contains("beta project"),
        "approved beta project must be in last request body"
    );

    h_b19.provider.push(ScriptProvider::search_in("alpha", "app1.exe"));
    h_b19.provider.push(ScriptProvider::search_in("beta", "app2.exe"));
    h_b19.provider.push(ScriptProvider::answer("Both already approved", "end"));
    let evs3_b = h_b19.send(Some(&cid_b19), "both again");
    assert!(!evs3_b.iter().any(|e| e.event_type == "approval"));
    assert_eq!("done", evs3_b.last().unwrap().event_type);

    h.provider.push(ScriptProvider::search_in("beta", "app2.exe"));
    h.provider.push(ScriptProvider::answer("Beta removed", "end"));
    let evs2 = h.send(Some(&chat_id), "now beta?");
    let app2 = evs2
        .iter()
        .find(|e| e.event_type == "approval")
        .expect("later turn unreviewed capture must ask approval");
    assert_eq!(Some(ChatService::MORE_CAPTURES_NOTE), app2.text.as_deref());
    let tok2 = app2.token.clone().unwrap();
    let evs_app2 = h.approve(&tok2, &[&id2]);
    assert!(evs_app2.iter().any(|e| e.event_type == "done"));
    assert!(
        h.transport
            .recorded()
            .iter()
            .all(|r| !r.body.contains("beta project")),
        "removed id2 must not be sent"
    );
    assert!(
        h.transport
            .recorded()
            .iter()
            .any(|r| r.body.contains("alpha project")),
        "approved alpha project must still be present in transcript"
    );

    for turn_i in 0..2 {
        h.provider.push(ScriptProvider::search_in("beta", "app2.exe"));
        h.provider.push(ScriptProvider::answer("Still no beta", "end"));
        let evs_later = h.send(Some(&chat_id), &format!("beta again {turn_i}"));
        assert!(
            !evs_later.iter().any(|e| e.event_type == "approval"),
            "removed capture must not re-prompt on later turn {turn_i}"
        );
        assert!(
            h.transport
                .recorded()
                .iter()
                .all(|r| !r.body.contains("beta project")),
            "removed capture must stay out on later turn {turn_i}"
        );
    }

    h.service.forget_approvals();
    h.provider.push(ScriptProvider::search_in("beta", "app2.exe"));
    let evs_reoffer = h.send(Some(&chat_id), "beta after forget");
    let app_reoffer = evs_reoffer
        .iter()
        .find(|e| e.event_type == "approval")
        .expect("forget_approvals must re-offer id2 on a fresh card");
    assert!(app_reoffer.items.as_ref().unwrap().iter().any(|i| i.id == id2));

    h.settings.lock().unwrap().ai.model = "gemini-2.5-pro".to_string();
    h.provider.push(ScriptProvider::answer("Fresh model reply", "end"));
    let evs_fresh = h.send(Some(&chat_id), "after model change");
    let fresh_warn = evs_fresh
        .iter()
        .find(|e| e.event_type == "warning" && e.code.as_deref() == Some("fresh"))
        .expect("fresh warning");
    assert_eq!(Some(ChatService::FRESH_NOTE), fresh_warn.text.as_deref());
    let recorded = h.transport.recorded();
    assert!(
        recorded[..recorded.len() - 1].iter().any(|r| r.body.contains("alpha?")),
        "the old transcript carried the first question before the model change"
    );
    let last_body = &recorded.last().unwrap().body;
    assert!(!last_body.contains("alpha?"), "fresh transcript leaked old question");
    assert!(!last_body.contains("alpha project"), "fresh transcript leaked old capture");
    assert!(last_body.contains("after model change"), "fresh transcript must contain current prompt");

    h.settings.lock().unwrap().ai.chat_history = false;
    h.provider.push(ScriptProvider::answer("Ephemeral", "end"));
    let evs_mem = h.send(None, "in memory only");
    let mem_id = evs_mem.iter().find(|e| e.event_type == "start").unwrap().chat_id.clone().unwrap();
    assert!(h.store.get_chat(&mem_id).unwrap().is_none(), "not in DB");
    assert!(h.service.get(&mem_id).is_some(), "visible in RAM");
    assert!(h.service.rename(&mem_id, "Renamed"));
    assert_eq!("Renamed", h.service.get(&mem_id).unwrap().chat.title);
    assert_eq!(1, h.service.delete(Some(&mem_id)));
    assert!(h.service.get(&mem_id).is_none());
}

#[test]
fn chat_service_purge_drops_pending_resume_rechecks_unsaved_and_running_turn() {
    let _why = br_testwhy::why!("bbb4259: purges missed RAM chats, pending approvals and running turns; ForgetCaptures must drop citing RAM chats/approvals and stop turns (agents.md 5)");
    let h = ChatHarness::new(None);
    let t = *h.now.lock().unwrap() - ChronoDuration::minutes(10);
    let id = h
        .store
        .add_screen_capture(&screen(t, "app.exe", "purge-target", false))
        .unwrap();
    h.store.set_embedding(&id, &vec_seeded(10), &vec_info()).unwrap();
    h.embedder.map.lock().unwrap().insert("purge-target".into(), vec_seeded(10));

    h.provider.push(ScriptProvider::search("purge-target", 1));
    let evs = h.send(None, "find purge-target");
    let tok = evs.iter().find(|e| e.event_type == "approval").unwrap().token.clone().unwrap();
    let reqs_before = h.transport.recorded().len();
    h.service.forget_captures(|cid| cid == id, None, None);
    let evs_after = h.approve(&tok, &[]);
    assert!(evs_after.iter().any(|e| e.event_type == "error" && e.code.as_deref() == Some("token")));
    assert_eq!(reqs_before, h.transport.recorded().len(), "refused approve must not send HTTP");

    h.settings.lock().unwrap().ai.chat_history = false;
    h.provider.push(ScriptProvider::answer("Unrelated chat", "end"));
    let evs_other = h.send(None, "unrelated");
    let other_id = evs_other.iter().find(|e| e.event_type == "start").unwrap().chat_id.clone().unwrap();

    h.provider.push(ScriptProvider::search("purge-target", 1));
    h.provider.push(ScriptProvider::answer("Cited it", "end"));
    let evs = h.send(None, "unsaved cite");
    let mem_id = evs.iter().find(|e| e.event_type == "start").unwrap().chat_id.clone().unwrap();
    let tok2 = evs.iter().find(|e| e.event_type == "approval").unwrap().token.clone().unwrap();
    let evs_a2 = h.approve(&tok2, &[]);
    assert!(evs_a2.iter().any(|e| e.event_type == "done"));
    assert!(h.service.get(&mem_id).is_some());
    h.service.forget_captures(|cid| cid == id, None, None);
    assert!(h.service.get(&mem_id).is_none());
    assert!(h.service.get(&other_id).is_some(), "unrelated in-memory chat must be kept");

    *h.now.lock().unwrap() += ChronoDuration::hours(2);
    let win_t = *h.now.lock().unwrap();
    h.provider.push(ScriptProvider::answer("In window", "end"));
    let evs_win = h.send(None, "window chat");
    let win_id = evs_win.iter().find(|e| e.event_type == "start").unwrap().chat_id.clone().unwrap();
    h.service.forget_captures(
        |_| false,
        Some(win_t - ChronoDuration::minutes(1)),
        Some(win_t + ChronoDuration::minutes(1)),
    );
    assert!(h.service.get(&win_id).is_none(), "in-window unsaved chat must be dropped");
    assert!(h.service.get(&other_id).is_some(), "out-of-window unsaved chat must stay");

    h.settings.lock().unwrap().ai.chat_history = true;
    h.provider.push(ScriptProvider::search("purge-target", 1));
    h.provider.push(ScriptProvider::answer("Approved once", "end"));
    let evs_c1 = h.send(None, "approve then clear");
    let cid_c = evs_c1.iter().find(|e| e.event_type == "start").unwrap().chat_id.clone().unwrap();
    let tok_c = evs_c1.iter().find(|e| e.event_type == "approval").unwrap().token.clone().unwrap();
    let evs_ac = h.approve(&tok_c, &[]);
    assert!(evs_ac.iter().any(|e| e.event_type == "done"));
    assert!(h.service.get(&cid_c).unwrap().approved);
    h.provider.push(ScriptProvider::search("purge-target", 1));
    let evs_pend = h.send(None, "pending before clear");
    let tok_pend = evs_pend.iter().find(|e| e.event_type == "approval").unwrap().token.clone().unwrap();
    h.service.clear();
    assert!(!h.service.get(&cid_c).unwrap().approved, "clear must drop approval");
    let evs_cleared_tok = h.approve(&tok_pend, &[]);
    assert!(evs_cleared_tok.iter().any(|e| e.event_type == "error" && e.code.as_deref() == Some("token")));
    h.provider.push(ScriptProvider::search("purge-target", 1));
    let evs_reask = h.send(Some(&cid_c), "after clear");
    assert!(evs_reask.iter().any(|e| e.event_type == "approval"), "after clear, chat must ask again");

    h.provider.push(ScriptProvider::search("purge-target", 1));
    let evs = h.send(None, "running cite");
    let run_chat_id = evs.iter().find(|e| e.event_type == "start").unwrap().chat_id.clone().unwrap();
    let tok3 = evs.iter().find(|e| e.event_type == "approval").unwrap().token.clone().unwrap();

    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let entered_bg = entered.clone();
    *h.provider.on_stream.lock().unwrap() = Some(Arc::new(move |ct| {
        {
            let (m, cv) = &*entered_bg;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
        ct.wait_timeout(Duration::from_secs(5));
    }));
    h.provider.push(ScriptProvider::answer("Should be cancelled", "end"));
    let svc_bg = h.service.clone();
    let run_h = thread::spawn(move || {
        let mut out = Vec::new();
        svc_bg.approve(&tok3, &HashSet::new(), &mut |e| out.push(e), &CancelToken::none(), None);
        out
    });
    {
        let (m, cv) = &*entered;
        let g = m.lock().unwrap();
        let (g, _) = cv
            .wait_timeout_while(g, Duration::from_secs(5), |v| !*v)
            .unwrap();
        assert!(*g);
    }
    h.service.forget_captures(|cid| cid == id, None, None);
    let evs_run = run_h.join().unwrap();
    assert!(!evs_run.iter().any(|e| e.event_type == "done"));
    let stopped = evs_run
        .iter()
        .find(|e| e.event_type == "error" && e.code.as_deref() == Some("stopped"))
        .expect("expected error code='stopped'");
    assert_eq!(
        Some("The answer was stopped: captures this chat quotes were deleted."),
        stopped.text.as_deref()
    );
    assert!(
        h.store.get_chat(&run_chat_id).unwrap().is_none(),
        "stopped turn must not save the chat"
    );
    *h.provider.on_stream.lock().unwrap() = None;

    let h5 = ChatHarness::new(None);
    let id_recheck = h5
        .store
        .add_screen_capture(&screen(t, "app.exe", "SECRET-RECHECK-TITLE", false))
        .unwrap();
    h5.store
        .set_embedding(&id_recheck, &vec_seeded(11), &vec_info())
        .unwrap();
    h5.embedder
        .map
        .lock()
        .unwrap()
        .insert("recheck".into(), vec_seeded(11));
    h5.provider.push(ScriptProvider::search("recheck", 1));
    h5.provider.push(ScriptProvider::answer("Checked", "end"));
    let evs_rc = h5.send(None, "find recheck");
    let tok_rc = evs_rc
        .iter()
        .find(|e| e.event_type == "approval")
        .unwrap()
        .token
        .clone()
        .unwrap();
    h5.store.purge(&PurgeScope::for_id(&id_recheck)).unwrap();
    let evs_rc_app = h5.approve(&tok_rc, &[]);
    assert!(evs_rc_app.iter().any(|e| e.event_type == "done"));
    let recorded5 = h5.transport.recorded();
    assert_eq!(2, recorded5.len(), "the approve must resume the turn with one more request");
    assert!(
        recorded5.iter().all(|r| !r.body.contains("SECRET-RECHECK-TITLE")),
        "no request may carry the purged capture"
    );
    let last_req = recorded5.last().unwrap();
    assert!(
        !last_req.body.contains("SECRET-RECHECK-TITLE"),
        "resume must recheck store and omit purged capture: {}",
        last_req.body
    );
}

#[test]
fn a_chat_deleted_during_its_answer_stays_deleted_s20_b17() {
    let _why = br_testwhy::why!("s20 B17: deleting a chat did not stop its running answer, and the end of the answer saved the whole chat again; delete now stops the answer and the chat stays gone");
    for all in [false, true] {
        let h = ChatHarness::new(None);
        h.provider.push(ScriptProvider::answer("First answer", "end"));
        let evs = h.send(None, "first question");
        let id = evs.iter().find(|e| e.event_type == "start").unwrap().chat_id.clone().unwrap();
        assert!(h.store.get_chat(&id).unwrap().is_some());
        h.provider.push(ScriptProvider::answer("Other chat", "end"));
        let evs = h.send(None, "other question");
        let other = evs.iter().find(|e| e.event_type == "start").unwrap().chat_id.clone().unwrap();

        let (in_tx, in_rx) = std::sync::mpsc::channel::<()>();
        *h.provider.on_stream.lock().unwrap() = Some(Arc::new(move |ct| {
            let _ = in_tx.send(());
            ct.wait_timeout(Duration::from_secs(5));
        }));
        h.provider.push(ScriptProvider::answer("Late answer", "end"));
        let svc = h.service.clone();
        let run_id = id.clone();
        let run = thread::spawn(move || {
            let mut out = Vec::new();
            svc.send(Some(&run_id), "second question", &mut |e| out.push(e), &CancelToken::none(), None);
            out
        });
        in_rx.recv_timeout(Duration::from_secs(5)).expect("the answer is running");
        assert!(h.service.delete(if all { None } else { Some(id.as_str()) }) > 0);
        let evs = run.join().unwrap();
        assert!(!evs.iter().any(|e| e.event_type == "done"));
        let stopped = evs.iter().find(|e| e.code.as_deref() == Some("stopped")).expect("stopped");
        assert_eq!(Some("The answer was stopped: this chat was deleted."), stopped.text.as_deref());
        assert!(h.store.get_chat(&id).unwrap().is_none(), "the deleted chat came back");
        assert!(h.service.get(&id).is_none());
        assert_eq!(!all, h.service.get(&other).is_some());

        *h.provider.on_stream.lock().unwrap() = None;
        let evs = h.send(Some(&id), "third question");
        assert_eq!(Some("not_found"), evs[0].code.as_deref());
    }
}

#[test]
fn chat_verb_gates_gemini_e2e_lock_endpoint_ai_off_and_panic() {
    let _why = br_testwhy::why!("1617602, cf515a5, 33affe2: chat ran past lock/panic/AI off and kept approvals; verifies ai.enabled gate, key scrubbing, and StopAll/ForgetApprovals (agents.md 5)");
    let srv = FakeHttpServer::start();
    let srv2 = FakeHttpServer::start();
    let f = PortFixture::with_opts(PortFixtureOpts::default());
    let mut ui_s = PortFixture::ui();

    let cap_id = f
        .store
        .add_screen_capture(&screen(
            Utc::now() - ChronoDuration::minutes(5),
            "chrome.exe",
            "Gemini Invoice 42",
            false,
        ))
        .unwrap();
    f.store
        .set_embedding(&cap_id, &vec_seeded(42), &vec_info())
        .unwrap();
    f.embedder
        .map
        .lock()
        .unwrap()
        .insert("invoice".into(), vec_seeded(42));

    f.set_settings(json!({
        "ai": {
            "enabled": false,
            "provider": "gemini",
            "endpoint": srv.base_url(),
            "model": "gemini-2.5-flash"
        }
    }));

    let evs = f.call_stream(&mut ui_s, r#"chat send {"text":"hi"}"#, &CancelToken::none());
    assert!(!evs[0].0);
    assert_eq!(CommandProcessor::ERR_AI_OFF, evs[0].2.as_deref().unwrap());

    let api_key = "AIzaSy-e2e-SECRET-KEY";
    f.set_settings(json!({
        "ai": {
            "enabled": true,
            "provider": "gemini",
            "endpoint": srv.base_url(),
            "model": "gemini-2.5-flash",
            "chatHistory": true
        }
    }));
    let (ok, _, _) = f.call(&mut ui_s, &format!("ai setkey {api_key}"));
    assert!(ok);

    let sse_call = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"search_history\",\"args\":{\"query\":\"invoice\"}},\"thoughtSignature\":\"sig1\"}]},\"finishReason\":\"STOP\"}]}\n\n";
    let sse_ans = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Found Invoice 42\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":5}}\n\n";
    srv.push_response(200, "text/event-stream", Vec::new(), sse_call);
    srv.push_response(200, "text/event-stream", Vec::new(), sse_ans);

    let evs = f.call_stream(&mut ui_s, r#"chat send {"text":"find invoice"}"#, &CancelToken::none());
    assert!(evs.iter().all(|(ok, _, _)| *ok));
    let ev_types: Vec<&str> = evs
        .iter()
        .filter_map(|(_, d, _)| d.as_ref().and_then(|v| v["type"].as_str()))
        .collect();
    assert_eq!(vec!["start", "search", "found", "approval"], ev_types);
    let chat_id = evs
        .iter()
        .find_map(|(_, d, _)| {
            d.as_ref()
                .filter(|v| v["type"] == "start")
                .and_then(|v| v["chatId"].as_str())
                .map(String::from)
        })
        .expect("start event with chatId");
    let tok = evs
        .iter()
        .find_map(|(_, d, _)| {
            d.as_ref()
                .filter(|v| v["type"] == "approval")
                .and_then(|v| v["token"].as_str())
                .map(String::from)
        })
        .expect("approval token");

    let evs_app = f.call_stream(
        &mut ui_s,
        &format!("chat approve {}", json!({"token": tok})),
        &CancelToken::none(),
    );
    assert_eq!(
        "done",
        evs_app.last().unwrap().1.as_ref().unwrap()["type"],
        "done must be last event"
    );
    assert!(evs_app.iter().any(|(_, d, _)| {
        d.as_ref()
            .is_some_and(|v| v["type"] == "text" && v["text"] == "Found Invoice 42")
    }));
    for (_, d, e) in evs.iter().chain(evs_app.iter()) {
        assert!(!d.as_ref().map(|v| v.to_string()).unwrap_or_default().contains(api_key));
        assert!(!e.as_deref().unwrap_or_default().contains(api_key));
    }
    let reqs = srv.requests();
    assert_eq!(2, reqs.len());
    for req in &reqs {
        assert_eq!(Some(api_key), req.header("x-goog-api-key"));
        assert!(!req.path.contains(api_key), "API key must never appear in URL: {}", req.path);
    }
    assert!(reqs[1].body.contains("sig1"), "Gemini thoughtSignature must round-trip");
    assert!(reqs[1].body.contains("functionResponse"), "reqs[1] must contain functionResponse");
    assert!(reqs[1].body.contains("Gemini Invoice 42"), "reqs[1] must contain capture title");
    let audit_entries = f.store.read_audit(50).unwrap();
    assert!(audit_entries.iter().any(|a| a.verb == "chat gemini" && a.result_count == 1));
    let audit_str = serde_json::to_string(&audit_entries).unwrap();
    assert!(!audit_str.contains(api_key));

    let (ok, detail, _) = f.call(&mut ui_s, &format!("chat get {chat_id}"));
    assert!(ok);
    let detail = detail.unwrap();
    assert_eq!(true, detail["approved"]);
    assert_eq!(2, detail["messages"].as_array().unwrap().len());
    let (ok, _, _) = f.call(
        &mut ui_s,
        &format!("chat rename {}", json!({"id": chat_id, "title": "My Chat"})),
    );
    assert!(ok);
    let (ok, detail2, _) = f.call(&mut ui_s, &format!("chat get {chat_id}"));
    assert!(ok);
    assert_eq!("My Chat", detail2.unwrap()["chat"]["title"]);

    let (ok, ai_st, _) = f.call(&mut ui_s, "ai");
    assert!(ok);
    assert_eq!(2, ai_st.unwrap()["usage"]["requests"].as_i64().unwrap());

    f.agent.status.lock().unwrap().locked = true;
    f.agent.raise_status();
    let (ok, d_after_lock, _) = f.call(&mut ui_s, &format!("chat get {chat_id}"));
    assert!(ok);
    assert_eq!(false, d_after_lock.unwrap()["approved"]);
    f.agent.status.lock().unwrap().locked = false;
    srv.push_response(200, "text/event-stream", Vec::new(), sse_call);
    srv.push_response(200, "text/event-stream", Vec::new(), sse_ans);
    let evs_reask = f.call_stream(
        &mut ui_s,
        &format!("chat send {}", json!({"chat": chat_id, "text": "again after lock"})),
        &CancelToken::none(),
    );
    let tok_reask = evs_reask
        .iter()
        .find_map(|(_, d, _)| {
            d.as_ref()
                .filter(|v| v["type"] == "approval")
                .and_then(|v| v["token"].as_str())
                .map(String::from)
        })
        .expect("lock status event must force fresh approval");
    let evs_reapp = f.call_stream(
        &mut ui_s,
        &format!("chat approve {}", json!({"token": tok_reask})),
        &CancelToken::none(),
    );
    assert!(evs_reapp.iter().any(|(_, d, _)| d.as_ref().is_some_and(|v| v["type"] == "done")));
    let (ok, d_reapp, _) = f.call(&mut ui_s, &format!("chat get {chat_id}"));
    assert!(ok);
    assert_eq!(true, d_reapp.unwrap()["approved"]);

    let reqs_before_ep = srv.requests().len();
    f.set_settings(json!({"ai": {"endpoint": srv2.base_url()}}));
    let (ok, d_ep, _) = f.call(&mut ui_s, &format!("chat get {chat_id}"));
    assert!(ok);
    assert_eq!(false, d_ep.unwrap()["approved"]);
    let evs_no_key = f.call_stream(
        &mut ui_s,
        &format!("chat send {}", json!({"chat": chat_id, "text": "after ep change"})),
        &CancelToken::none(),
    );
    assert!(!evs_no_key[0].0);
    assert_eq!(CommandProcessor::ERR_NO_API_KEY, evs_no_key[0].2.as_deref().unwrap());
    assert_eq!(reqs_before_ep, srv.requests().len());
    assert!(srv2.requests().is_empty());

    f.set_settings(json!({"ai": {"endpoint": srv.base_url()}}));
    f.agent.unlocked.store(false, Ordering::Release);
    let (ok, _, err) = f.call(&mut ui_s, "chat list");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_LOCKED, err.unwrap());
    let evs_lock = f.call_stream(&mut ui_s, r#"chat send {"text":"locked"}"#, &CancelToken::none());
    assert!(!evs_lock[0].0);
    assert_eq!(CommandProcessor::ERR_LOCKED, evs_lock[0].2.as_deref().unwrap());
    f.agent.unlocked.store(true, Ordering::Release);

    assert!(!f.store.chats(50).unwrap().is_empty());
    f.agent.unlocked.store(false, Ordering::Release);
    let saved_before = f.store.chats(50).unwrap().len();
    f.agent.raise_panic();
    assert_eq!(saved_before, f.store.chats(50).unwrap().len(), "hand check 143: the first press keeps the saved chats");
    f.agent.unlocked.store(true, Ordering::Release);
    let (ok, d_panic, _) = f.call(&mut ui_s, &format!("chat get {chat_id}"));
    assert!(ok);
    assert_eq!(false, d_panic.unwrap()["approved"], "a panic ends the approval of a kept chat");
    f.store.purge(&PurgeScope::last(ChronoDuration::minutes(5))).unwrap();
    assert!(f.store.chats(50).unwrap().is_empty(), "the delete of the second press takes the chats of those minutes");

    let reqs_before_off = srv.requests().len();
    srv.push_response(200, "text/event-stream", Vec::new(), sse_call);
    let evs_wait = f.call_stream(&mut ui_s, r#"chat send {"text":"pending turn"}"#, &CancelToken::none());
    let tok_wait = evs_wait
        .iter()
        .find_map(|(_, d, _)| {
            d.as_ref()
                .filter(|v| v["type"] == "approval")
                .and_then(|v| v["token"].as_str())
                .map(String::from)
        })
        .expect("pending approval token");
    assert_eq!(reqs_before_off + 1, srv.requests().len());
    let chats_before_off = f.store.chats(50).unwrap().len();
    f.set_settings(json!({"ai": {"enabled": false}}));
    f.set_settings(json!({"ai": {"enabled": true}}));
    let evs_dropped = f.call_stream(
        &mut ui_s,
        &format!("chat approve {}", json!({"token": tok_wait})),
        &CancelToken::none(),
    );
    assert!(evs_dropped.iter().any(|(_, d, _)| {
        d.as_ref().is_some_and(|v| v["type"] == "error" && v["code"] == "token")
    }));
    assert_eq!(reqs_before_off + 1, srv.requests().len());
    assert_eq!(chats_before_off, f.store.chats(50).unwrap().len());
    assert!(f.store.chats(50).unwrap().is_empty());

    srv.push_response(200, "text/event-stream", Vec::new(), sse_ans);
    let evs_del = f.call_stream(&mut ui_s, r#"chat send {"text":"for delete"}"#, &CancelToken::none());
    let del_chat_id = evs_del
        .iter()
        .find_map(|(_, d, _)| d.as_ref().and_then(|v| v["chatId"].as_str()))
        .expect("chatId");
    let (ok, _, _) = f.call(&mut ui_s, &format!("chat delete {del_chat_id}"));
    assert!(ok);
    let (ok, _, err) = f.call(&mut ui_s, &format!("chat get {del_chat_id}"));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_NOT_FOUND, err.unwrap());
    let audit_after_del = f.store.read_audit(50).unwrap();
    assert!(audit_after_del.iter().any(|a| a.verb == "chat delete"));

    srv.push_response(
        401,
        "application/json",
        Vec::new(),
        r#"{"error":{"message":"invalid API key"}}"#,
    );
    let evs_401 = f.call_stream(&mut ui_s, r#"chat send {"text":"will 401"}"#, &CancelToken::none());
    assert!(evs_401.iter().any(|(_, d, _)| d.as_ref().is_some_and(|v| v["type"] == "error")));
    let audit_after_401 = f.store.read_audit(50).unwrap();
    assert!(audit_after_401.iter().any(|a| a.verb == "chat gemini" && a.result_count == 0));
}

#[test]
fn switching_the_local_server_api_starts_a_fresh_transcript_s21_e9() {
    let _why = br_testwhy::why!("s21 E9: after ai.localApi changed at the same address the saved messages were sent in the other API's format, which the server refuses; the chat goes on with a fresh transcript");
    let h = ChatHarness::new(None);
    {
        let mut s = h.settings.lock().unwrap();
        s.ai.provider = AiDefaults::LOCAL.to_string();
        s.ai.endpoint = "http://127.0.0.1:11434".to_string();
        s.ai.model = "m".to_string();
    }
    let evs = h.send(None, "first question");
    let chat = evs[0].chat_id.clone().unwrap();
    let fresh = |evs: &[ChatEvent]| evs.iter().any(|e| e.code.as_deref() == Some("fresh"));
    assert!(!fresh(&h.send(Some(&chat), "second question")));

    h.settings.lock().unwrap().ai.local_api = "ollama".to_string();
    assert!(fresh(&h.send(Some(&chat), "third question")));
    assert!(!h.transport.recorded().last().unwrap().body.contains("first question"));
    assert!(!fresh(&h.send(Some(&chat), "fourth question")));
}

#[test]
fn a_broken_answer_counts_against_the_daily_budget_s21_e10() {
    let _why = br_testwhy::why!("s21 E10: answers that broke off or stalled cost money at the provider but did not count in ai.dailyRequests");
    let h = ChatHarness::new(None);
    let used = || h.store.ai_usage(&AiBudget::today(*h.now.lock().unwrap())).unwrap().0;
    let broken: [fn() -> SseReadError; 5] = [
        || SseReadError::Io(std::io::ErrorKind::UnexpectedEof.into()),
        || SseReadError::IdleTimeout,
        || SseReadError::Cancelled,
        || SseReadError::InvalidData("x".into()),
        || SseReadError::Stream(ProviderStreamError::new("overloaded_error", "busy")),
    ];
    for (i, err) in broken.iter().enumerate() {
        h.provider.push_err(err());
        h.send(None, "question");
        assert_eq!(i as i32 + 1, used());
    }
    h.provider.push_err(SseReadError::IdleTimeout);
    assert!(h.service.complete_once("s", "m", &CancelToken::none()).is_err());
    assert_eq!(6, used());
}

fn tool_turn(calls: &[(&str, serde_json::Value)]) -> ProviderTurn {
    let mut t = ScriptProvider::search("", calls.len());
    for (c, (name, args)) in t.calls.iter_mut().zip(calls) {
        c.name = (*name).to_string();
        c.args = args.as_object().unwrap().clone();
    }
    t
}

fn card(evs: &[ChatEvent]) -> Option<&ChatEvent> {
    evs.iter().find(|e| e.event_type == "approval")
}

fn add_shot(h: &ChatHarness, min_ago: i64, app: &str, title: &str, text: &str, seed: i32) -> String {
    let t = *h.now.lock().unwrap() - ChronoDuration::minutes(min_ago);
    let mut s = screen(t, app, title, true);
    s.text = Some(text.to_string());
    let id = h.store.add_screen_capture(&s).unwrap();
    h.store.set_embedding(&id, &vec_seeded(seed), &vec_info()).unwrap();
    h.embedder.map.lock().unwrap().insert(title.to_string(), vec_seeded(seed));
    id
}

fn period() -> serde_json::Value {
    json!({ "from": "2026-11-10T11:00:00Z" })
}

#[test]
fn a_timeline_card_does_not_allow_text_and_images_later_s21_e1() {
    let _why = br_testwhy::why!("s21 E1: a card that showed only time and title let a later search send the text and image of the same capture without asking; the card's title, text and image are remembered per capture");
    let h = ChatHarness::new(Some(Arc::new(FixedRedactor::ok())));
    h.settings.lock().unwrap().ai.share = AiShare::TEXT_IMAGES.to_string();
    let id = add_shot(&h, 10, "chrome.exe", "invoice", "amount due forty", 1);

    h.provider.push(tool_turn(&[("app_timeline", period())]));
    h.provider.push(ScriptProvider::search("invoice", 1));
    let evs = h.send(None, "what did I do?");
    let first = card(&evs).expect("timeline card");
    let item = &first.items.as_ref().unwrap()[0];
    assert!(item.image.is_none() && !item.text.contains("amount due"));

    let evs = h.approve(first.token.as_deref().unwrap(), &[]);
    let second = card(&evs).expect("text and image of an approved title need a new card");
    let item = &second.items.as_ref().unwrap()[0];
    assert_eq!(id, item.id);
    assert!(item.image.is_some() && item.text.contains("amount due"));
    assert!(h.transport.recorded().iter().all(|r| !r.body.contains("amount due")));

    h.provider.push(tool_turn(&[
        ("app_timeline", period()),
        ("search_history", json!({ "query": "invoice" })),
        ("get_images", period()),
    ]));
    h.provider.push(ScriptProvider::answer("Forty", "end"));
    let evs = h.approve(second.token.as_deref().unwrap(), &[]);
    assert!(card(&evs).is_none(), "everything here was on a card already");
    assert_eq!("done", evs.last().unwrap().event_type);
}

#[test]
fn images_over_the_card_limit_ask_again_s21_e1() {
    let _why = br_testwhy::why!("s21 E1: with ai.chatMaxImages 1 a card showed one image of two captures and get_images then sent the other one without asking; only the capture with the new image is asked again");
    let h = ChatHarness::new(Some(Arc::new(FixedRedactor::ok())));
    {
        let mut s = h.settings.lock().unwrap();
        s.ai.share = AiShare::TEXT_IMAGES.to_string();
        s.ai.chat_max_images = 1;
    }
    add_shot(&h, 20, "chrome.exe", "invoice", "first page", 1);
    add_shot(&h, 10, "chrome.exe", "invoice", "second page", 1);

    h.provider.push(ScriptProvider::search("invoice", 1));
    let evs = h.send(None, "invoice?");
    let first = card(&evs).expect("card");
    let items = first.items.as_ref().unwrap();
    assert_eq!(2, items.len());
    let plain = items.iter().find(|i| i.image.is_none()).expect("one item without image").clone();

    let at = |m: i64| (plain.ts + ChronoDuration::minutes(m)).to_rfc3339();
    h.provider.push(tool_turn(&[("get_images", json!({ "from": at(-2), "to": at(2) }))]));
    let evs = h.approve(first.token.as_deref().unwrap(), &[]);
    let second = card(&evs).expect("an image no card showed needs a card");
    let items = second.items.as_ref().unwrap();
    assert_eq!(vec![plain.id.as_str()], items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>());
    assert!(items[0].image.is_some());
}

#[test]
fn raising_the_share_level_covers_only_what_a_card_showed_s21_e1() {
    let _why = br_testwhy::why!("s21 E1: after raising ai.share one approved card for another capture let the text of captures approved at metadata go out without asking");
    let h = ChatHarness::new(None);
    h.settings.lock().unwrap().ai.share = AiShare::METADATA.to_string();
    let a = add_shot(&h, 20, "a.exe", "alpha", "alpha secret plan", 1);
    let b = add_shot(&h, 10, "b.exe", "beta", "beta body", 2);

    h.provider.push(ScriptProvider::search_in("alpha", "a.exe"));
    h.provider.push(ScriptProvider::answer("ok", "end"));
    let evs = h.send(None, "alpha?");
    let chat = evs[0].chat_id.clone().unwrap();
    h.approve(card(&evs).unwrap().token.as_deref().unwrap(), &[]);

    h.settings.lock().unwrap().ai.share = AiShare::TEXT.to_string();
    h.provider.push(ScriptProvider::search_in("beta", "b.exe"));
    h.provider.push(ScriptProvider::answer("ok", "end"));
    let evs = h.send(Some(&chat), "beta?");
    let c = card(&evs).unwrap();
    assert_eq!(b, c.items.as_ref().unwrap()[0].id);
    h.approve(c.token.as_deref().unwrap(), &[]);

    h.provider.push(ScriptProvider::search_in("alpha", "a.exe"));
    let evs = h.send(Some(&chat), "alpha again?");
    let c = card(&evs).expect("alpha was approved without its text");
    assert_eq!(a, c.items.as_ref().unwrap()[0].id);
    assert!(h.transport.recorded().iter().all(|r| !r.body.contains("alpha secret plan")));
}

#[test]
fn one_card_row_lists_all_a_step_sends_of_a_capture_s21_e1() {
    let _why = br_testwhy::why!("s21 E1: when two tools of one step returned the same capture, its card row showed only the first, smaller version while both were sent");
    let h = ChatHarness::new(Some(Arc::new(FixedRedactor::ok())));
    h.settings.lock().unwrap().ai.share = AiShare::TEXT_IMAGES.to_string();
    add_shot(&h, 10, "chrome.exe", "invoice", "amount due forty", 1);
    h.provider.push(tool_turn(&[
        ("app_timeline", period()),
        ("search_history", json!({ "query": "invoice" })),
    ]));
    let evs = h.send(None, "invoice?");
    let items = card(&evs).unwrap().items.clone().unwrap();
    assert_eq!(1, items.len());
    assert!(items[0].image.is_some());
    let lines: Vec<&str> = items[0].text.lines().map(str::trim_start).collect();
    assert_eq!(4, lines.len(), "{lines:?}");
    assert!(lines[1].starts_with("title: invoice"));
    assert!(lines[2].starts_with("text: amount due forty"));
    assert!(lines[3].starts_with("in front until "));
}

struct GrowingRedactor(AtomicI32);

impl DescribeRedactor for GrowingRedactor {
    fn redact(
        &self,
        _: &str,
        mut image: OutgoingImage,
        _: &CancelToken,
    ) -> Result<OutgoingImage, DescribeError> {
        image.width = self.0.load(Ordering::Acquire);
        image.redacted = true;
        Ok(image)
    }

    fn redacts_images(&self) -> bool {
        true
    }
}

#[test]
fn a_larger_image_than_the_card_showed_asks_again_s21_e1() {
    let _why = br_testwhy::why!("s21 E1: a card that showed a small preview also allowed the full-size screenshot after ai.fullImages was turned on");
    let red = Arc::new(GrowingRedactor(AtomicI32::new(768)));
    let h = ChatHarness::new(Some(red.clone()));
    h.settings.lock().unwrap().ai.share = AiShare::TEXT_IMAGES.to_string();
    add_shot(&h, 10, "chrome.exe", "invoice", "amount due forty", 1);
    h.provider.push(ScriptProvider::search("invoice", 1));
    h.provider.push(ScriptProvider::answer("ok", "end"));
    let evs = h.send(None, "invoice?");
    let chat = evs[0].chat_id.clone().unwrap();
    h.approve(card(&evs).unwrap().token.as_deref().unwrap(), &[]);

    let images = |h: &ChatHarness| h.provider.tool_outputs.lock().unwrap().last().unwrap().images.len();
    for (width, sent) in [(768, 1), (400, 1), (1920, 0)] {
        red.0.store(width, Ordering::Release);
        h.provider.push(ScriptProvider::search("invoice", 1));
        h.provider.push(ScriptProvider::answer("ok", "end"));
        assert!(card(&h.send(Some(&chat), "again?")).is_none(), "a search leaves the image out instead");
        assert_eq!(sent, images(&h), "width {width}");
    }
    h.provider.push(tool_turn(&[("get_images", period())]));
    assert!(card(&h.send(Some(&chat), "show me")).is_some());
}

#[test]
fn the_last_model_call_never_asks_to_share_s21_e2() {
    let _why = br_testwhy::why!("s21 E2: a search in the 5th and last model call still ran and asked for approval, but its result was never sent and the captures were saved as sources; the last call runs no tools");
    let h = ChatHarness::new(None);
    add_shot(&h, 10, "a.exe", "alpha", "alpha body", 1);
    for _ in 1..ChatService::MAX_ROUNDS {
        h.provider.push(ScriptProvider::search("", 1));
    }
    h.provider.push(ScriptProvider::search_in("alpha", "a.exe"));
    let evs = h.send(None, "alpha?");
    assert!(card(&evs).is_none(), "nothing can be sent after the last call");
    assert!(evs.iter().any(|e| e.code.as_deref() == Some("rounds")));
    assert_eq!("done", evs.last().unwrap().event_type);
    let systems: Vec<bool> = h
        .provider
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.system.contains("answer now"))
        .collect();
    assert_eq!(vec![false, false, false, false, true], systems);

    let chat = evs[0].chat_id.clone().unwrap();
    let saved = h.service.get(&chat).unwrap();
    assert!(saved.messages.last().unwrap().sources.as_ref().unwrap().is_empty());
    assert_eq!(5, h.provider.tool_outputs.lock().unwrap().len(), "every tool call has a result");

    h.provider.push(ScriptProvider::search_in("alpha", "a.exe"));
    assert!(card(&h.send(Some(&chat), "go on")).is_some());
}

#[test]
fn a_source_number_means_one_capture_in_the_whole_chat_s21_e3() {
    let _why = br_testwhy::why!("s21 E3: every search started again at S1, so two different captures were both [S1] in one answer and the sources had no number to match; numbers run through the chat and are saved with each source");
    let h = ChatHarness::new(None);
    let a = add_shot(&h, 20, "a.exe", "alpha", "alpha body", 1);
    let b = add_shot(&h, 10, "b.exe", "beta", "beta body", 2);
    let c = add_shot(&h, 5, "c.exe", "gamma", "gamma body", 3);
    let search = |q: &str, app: &str| ("search_history", json!({ "query": q, "app": app }));
    let sent = |i: usize| h.provider.tool_outputs.lock().unwrap()[i].text.clone();

    h.provider.push(tool_turn(&[search("alpha", "a.exe"), search("beta", "b.exe")]));
    h.provider.push(ScriptProvider::answer("A [S1] B [S2]", "end"));
    let evs = h.send(None, "both?");
    let chat = evs[0].chat_id.clone().unwrap();
    let c1 = card(&evs).unwrap();
    let shown: Vec<&str> = c1.items.as_ref().unwrap().iter().map(|i| &i.text[..4]).collect();
    assert_eq!(vec!["[S1]", "[S2]"], shown);
    let evs = h.approve(c1.token.as_deref().unwrap(), &[]);
    let nums = |evs: &[ChatEvent]| -> Vec<(String, Option<i32>)> {
        let e = evs.iter().find(|e| e.event_type == "sources").unwrap();
        e.sources.iter().flatten().map(|s| (s.id.clone(), s.num)).collect()
    };
    assert_eq!(vec![(a.clone(), Some(1)), (b.clone(), Some(2))], nums(&evs));
    assert!(sent(0).contains("\n[S1] ") && sent(1).contains("\n[S2] "));

    h.provider.push(tool_turn(&[search("gamma", "c.exe"), search("beta", "b.exe")]));
    h.provider.push(ScriptProvider::answer("C [S3] B [S2]", "end"));
    let evs = h.send(Some(&chat), "and gamma?");
    let evs = h.approve(card(&evs).unwrap().token.as_deref().unwrap(), &[]);
    assert_eq!(vec![(c, Some(3)), (b, Some(2))], nums(&evs));
    assert!(sent(2).contains("\n[S3] ") && sent(3).contains("\n[S2] "));

    let mut old = h.store.get_chat(&chat).unwrap().unwrap();
    for s in old.messages.iter_mut().filter_map(|m| m.sources.as_mut()).flatten() {
        s.num = None;
    }
    old.id = "old".to_string();
    h.store.save_chat(&old).unwrap();
    assert_eq!(4, h.service.get("old").unwrap().messages.len());
    h.provider.push(tool_turn(&[search("alpha", "a.exe")]));
    h.provider.push(ScriptProvider::answer("A [S21]", "end"));
    let evs = h.send(Some("old"), "alpha?");
    let evs = h.approve(card(&evs).unwrap().token.as_deref().unwrap(), &[]);
    assert_eq!(vec![(a, Some(21))], nums(&evs), "old chats reused S1 to S20");
}

fn answer_with_hook_before_the_save(
    h: &ChatHarness,
    hook: impl Fn() + Send + Sync + 'static,
) -> (ChatService, String, Vec<ChatEvent>) {
    let answered = Arc::new(AtomicI32::new(0));
    let run_now = answered.clone();
    let (settings, store) = (h.settings.clone(), h.store.clone());
    let provider: Arc<dyn ChatProvider> = h.provider.clone();
    let service = ChatService::new(ChatDeps {
        settings: Arc::new(move || {
            if run_now.compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                hook();
            }
            settings.lock().unwrap().clone()
        }),
        store: Arc::new(move || Some(store.clone())),
        embedder: h.embedder.clone(),
        thumbnailer: h._thumbs.clone(),
        api_key: Arc::new(|| None),
        http: Arc::new(ProviderHttp::with_transport(h.transport.clone(), None, None)),
        providers: Arc::new(move |_| Ok(provider.clone())),
        image_redactor: None,
        text_redactor: ChatDeps::default_text_redactor(),
        audit: ChatDeps::noop_audit(),
        bypass: Default::default(),
    });
    h.provider.push(ScriptProvider::search_in("alpha", "a.exe"));
    let mut evs = Vec::new();
    service.send(None, "alpha?", &mut |e| evs.push(e), &CancelToken::none(), None);
    let chat = evs[0].chat_id.clone().unwrap();
    let token = card(&evs).unwrap().token.clone().unwrap();

    h.provider.push(ScriptProvider::answer("alpha body", "end"));
    evs.clear();
    let on_answer = answered.clone();
    service.approve(
        &token,
        &HashSet::new(),
        &mut |e| {
            if e.event_type == "text" {
                on_answer.store(1, Ordering::Release);
            }
            evs.push(e);
        },
        &CancelToken::none(),
        None,
    );
    assert_eq!(2, answered.load(Ordering::Acquire), "the hook ran");
    (service, chat, evs)
}

#[test]
fn a_purge_while_the_answer_is_saved_leaves_no_chat_s21() {
    let _why = br_testwhy::why!("s21 E note: finish checked the quoted captures, then waited for a running purge to save the chat, so a chat quoting purged text stayed; they are checked again after the save");
    for history in [true, false] {
        let h = ChatHarness::new(None);
        h.settings.lock().unwrap().ai.chat_history = history;
        let id = add_shot(&h, 10, "a.exe", "alpha", "alpha body", 1);
        let (store, gone) = (h.store.clone(), id.clone());
        let (service, chat, evs) = answer_with_hook_before_the_save(&h, move || {
            assert_eq!(1, store.purge(&PurgeScope::for_id(&gone)).unwrap());
        });
        assert!(h.store.get(&id).unwrap().is_none());
        assert!(service.get(&chat).is_none(), "history {history}");
        assert_eq!(Some("stopped"), evs.last().unwrap().code.as_deref());
    }
}

#[test]
fn a_read_error_after_the_save_is_not_a_deleted_capture_s21_r4() {
    let _why = br_testwhy::why!("s21 review R4: the check after the save took a failed store read for a deleted capture and dropped the finished chat");
    let h = ChatHarness::new(None);
    add_shot(&h, 10, "a.exe", "alpha", "alpha body", 1);
    let store = h.store.clone();
    let (service, chat, evs) = answer_with_hook_before_the_save(&h, move || store.close());
    assert_eq!("done", evs.last().unwrap().event_type, "{:?}", evs.last());
    assert_eq!(2, service.get(&chat).unwrap().messages.len());
}

#[test]
fn an_image_masked_less_than_on_its_card_is_not_sent_s21_r1() {
    let _why = br_testwhy::why!("s21 review R1: an image approved with e-mails masked went out again with them readable after privacy.redactEmails was turned off; an approval holds only for the same redaction switches and text reader");
    let changes: [fn(&mut Settings); 2] =
        [|s| s.privacy.redact_emails = !s.privacy.redact_emails, |s| s.ocr.engine = "windows".into()];
    for change in changes {
        let h = ChatHarness::new(Some(Arc::new(FixedRedactor::ok())));
        h.settings.lock().unwrap().ai.share = AiShare::TEXT_IMAGES.to_string();
        add_shot(&h, 10, "chrome.exe", "invoice", "amount due", 1);
        h.provider.push(ScriptProvider::search("invoice", 1));
        h.provider.push(ScriptProvider::answer("ok", "end"));
        let evs = h.send(None, "invoice?");
        let chat = evs[0].chat_id.clone().unwrap();
        h.approve(card(&evs).unwrap().token.as_deref().unwrap(), &[]);
        let images = || h.provider.tool_outputs.lock().unwrap().last().unwrap().images.len();
        assert_eq!(1, images());

        change(&mut h.settings.lock().unwrap());
        h.provider.push(ScriptProvider::search("invoice", 1));
        h.provider.push(ScriptProvider::answer("ok", "end"));
        assert!(card(&h.send(Some(&chat), "again?")).is_none());
        assert_eq!(0, images(), "made with other masks than the card showed");

        h.provider.push(tool_turn(&[("get_images", period())]));
        h.provider.push(ScriptProvider::answer("ok", "end"));
        let evs = h.send(Some(&chat), "show me");
        h.approve(card(&evs).expect("get_images asks").token.as_deref().unwrap(), &[]);
        h.provider.push(ScriptProvider::search("invoice", 1));
        h.provider.push(ScriptProvider::answer("ok", "end"));
        assert!(card(&h.send(Some(&chat), "again?")).is_none());
        assert_eq!(1, images());
    }
}

#[test]
fn a_recordings_app_name_is_shown_before_it_is_sent_s21_r2() {
    let _why = br_testwhy::why!("s21 review R2: get_transcript shows a recording as 'PC sound' while a search names its app; the app name went out without being on a card");
    let new = || {
        let h = ChatHarness::new(None);
        let t = *h.now.lock().unwrap() - ChronoDuration::minutes(10);
        let id = h.store.add_audio_capture(&common::audio(t, "budget review", "secretapp.exe")).unwrap();
        h.store.set_embedding(&id, &vec_seeded(1), &vec_info()).unwrap();
        h.embedder.map.lock().unwrap().insert("budget".into(), vec_seeded(1));
        h
    };
    let search = ("search_history", json!({ "query": "budget" }));

    let h = new();
    h.provider.push(tool_turn(&[("get_transcript", period())]));
    h.provider.push(tool_turn(std::slice::from_ref(&search)));
    let evs = h.send(None, "what was said?");
    let first = card(&evs).unwrap();
    assert!(!first.items.as_ref().unwrap()[0].text.contains("secretapp"));
    let evs = h.approve(first.token.as_deref().unwrap(), &[]);
    let second = card(&evs).expect("the app name is new");
    assert!(second.items.as_ref().unwrap()[0].text.contains("app: secretapp.exe"));
    assert!(h.transport.recorded().iter().all(|r| !r.body.contains("secretapp")));

    let h = new();
    h.provider.push(tool_turn(&[("get_transcript", period()), search]));
    let evs = h.send(None, "what was said?");
    let items = card(&evs).unwrap().items.as_ref().unwrap();
    assert_eq!(1, items.len());
    assert!(items[0].text.contains("app: PC sound") && items[0].text.contains("app: secretapp.exe"));
}

#[test]
fn searches_on_one_topic_ask_once_s21_r3() {
    let _why = br_testwhy::why!("s21 review R3: with 8 results and 3 images every search in another order asked again for images only; a search leaves such images out, and only new text or captures ask");
    let cards = |share: &str, timeline_first: bool| -> usize {
        let h = ChatHarness::new(Some(Arc::new(FixedRedactor::ok())));
        {
            let mut s = h.settings.lock().unwrap();
            s.ai.share = share.to_string();
            s.ai.chat_max_hits = 8;
        }
        for i in 0..10 {
            let (app, title) = if i < 8 { ("chrome.exe", "report") } else { ("code.exe", "main.rs") };
            add_shot(&h, 40 - i * 4, app, title, &format!("part {i}"), i as i32 + 1);
        }
        let mut chat = None;
        let mut n = 0;
        for q in 0..3 {
            h.embedder.map.lock().unwrap().insert("report".into(), vec_seeded(q * 3 + 1));
            if q == 0 && timeline_first {
                h.provider.push(tool_turn(&[("app_timeline", period())]));
            }
            h.provider.push(ScriptProvider::search_in("report", "chrome.exe"));
            h.provider.push(ScriptProvider::answer("ok", "end"));
            let mut evs = h.send(chat.as_deref(), "report?");
            chat = evs[0].chat_id.clone();
            while let Some(token) = card(&evs).and_then(|c| c.token.clone()) {
                n += 1;
                evs = h.approve(&token, &[]);
            }
            assert_eq!("done", evs.last().unwrap().event_type);
        }
        n
    };
    assert_eq!(1, cards(AiShare::TEXT_IMAGES, false));
    assert_eq!(1, cards(AiShare::TEXT, false));
    assert_eq!(1, cards(AiShare::METADATA, false));
    assert_eq!(2, cards(AiShare::TEXT_IMAGES, true));
    assert_eq!(2, cards(AiShare::TEXT, true));
}

#[test]
fn bypass_of_one_chat_asks_for_presence_and_stays_with_that_chat_and_server() {
    let _why = br_testwhy::why!("D-108: Bypass Permission of a chat shares without a question only in that chat and only to the server it was turned on for; turning it on needs an identity check, the choice is kept with the chat, and Turn off and the panic key end it");
    let srv = FakeHttpServer::start();
    let srv2 = FakeHttpServer::start();
    let f = PortFixture::with_opts(PortFixtureOpts::default());
    let mut ui = PortFixture::ui();
    let cap = f.store.add_screen_capture(&screen(Utc::now() - ChronoDuration::minutes(5), "chrome.exe", "Invoice 42", false)).unwrap();
    f.store.set_embedding(&cap, &vec_seeded(42), &vec_info()).unwrap();
    f.embedder.map.lock().unwrap().insert("invoice".into(), vec_seeded(42));
    let ai = |url: String| json!({"ai": {"enabled": true, "provider": "gemini", "endpoint": url, "model": "gemini-2.5-flash", "chatHistory": true}});
    f.set_settings(ai(srv.base_url()));
    assert!(f.call(&mut ui, "ai setkey AIzaSy-chat-bypass").0);
    let call = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"search_history\",\"args\":{\"query\":\"invoice\"}}}]},\"finishReason\":\"STOP\"}]}\n\n";
    let answer = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Found it\"}]},\"finishReason\":\"STOP\"}]}\n\n";
    let send = |ui: &mut br_core::ClientSession, to: &FakeHttpServer, id: Option<&str>, shares: bool| -> Vec<String> {
        to.push_response(200, "text/event-stream", Vec::new(), call);
        if shares {
            to.push_response(200, "text/event-stream", Vec::new(), answer);
        }
        let line = format!("chat send {}", json!({"chat": id, "text": "find invoice"}));
        f.call_stream(ui, &line, &CancelToken::none()).iter().map(|(_, d, e)| d.as_ref().and_then(|v| v["type"].as_str()).map_or_else(|| format!("{e:?}"), String::from)).collect()
    };
    let asked = |t: &[String]| t.iter().any(|x| x == "approval");

    let (ok, _, err) = f.call(&mut ui, r#"chat bypass {"on":true}"#);
    assert!(!ok, "without a check: {err:?}");
    assert!(f.call(&mut ui, "confirm-presence").0);
    let (ok, data, err) = f.call(&mut ui, r#"chat bypass {"on":true}"#);
    assert!(ok, "{err:?}");
    let id = data.unwrap()["id"].as_str().unwrap().to_string();

    let types = send(&mut ui, &srv, Some(&id), true);
    assert!(!asked(&types) && types.last().is_some_and(|t| t == "done"), "{types:?}");
    let types = send(&mut ui, &srv, None, false);
    assert!(asked(&types), "another chat still asks: {types:?}");
    let (_, chat, _) = f.call(&mut ui, &format!("chat get {id}"));
    assert_eq!(json!(true), chat.as_ref().unwrap()["bypass"], "{chat:?}");
    assert!(!f.store.chat_bypass(&id).unwrap().unwrap().0.is_empty(), "kept with the chat");

    f.set_settings(ai(srv2.base_url()));
    assert!(f.call(&mut ui, "ai setkey AIzaSy-chat-bypass").0);
    let types = send(&mut ui, &srv2, Some(&id), false);
    assert!(asked(&types), "another server asks: {types:?}");
    f.set_settings(ai(srv.base_url()));
    assert!(f.call(&mut ui, "ai setkey AIzaSy-chat-bypass").0);

    assert!(f.call(&mut ui, &format!("chat bypass {}", json!({"id": id, "on": false}))).0);
    let types = send(&mut ui, &srv, Some(&id), false);
    assert!(asked(&types), "turned off: {types:?}");

    assert!(f.call(&mut ui, "confirm-presence").0);
    assert!(f.call(&mut ui, &format!("chat bypass {}", json!({"id": id, "on": true}))).0);
    let _ = f.p.handle(&mut PortFixture::ui(), "panic", &CancelToken::none());
    f.agent.unlocked.store(true, std::sync::atomic::Ordering::Release);
    let types = send(&mut ui, &srv, Some(&id), false);
    assert!(asked(&types), "the panic key ends it: {types:?}");
}

#[test]
fn old_pictures_stay_here_once_the_local_model_reads_no_images() {
    let _why = br_testwhy::why!("0.7.1 recheck x-old-chat-images: PRIVACY after \"Local model can read images\" was turned off, the next question in an older chat sent its old pictures to the local server again; sent_transcript leaves them out of the request and out of the shared level, and the kept chat stays whole");
    let captures = "Captures from the user's history (share level textImages). Cite them as [S1], [S2]:\n[S1] 2026-12-23 | screen | app: a.exe";
    let openai = json!({ "role": "user", "content": [
        { "type": "text", "text": "Images for the search results above (redacted)." },
        { "type": "image_url", "image_url": { "url": "data:image/webp;base64,AA==" } }
    ] });
    let ollama = json!({ "role": "user", "content": "Images for the search results above (redacted).", "images": ["AA=="] });
    for picture in [openai, ollama] {
        let run = |vision: bool| {
            let h = ChatHarness::new(Some(Arc::new(FixedRedactor::ok())));
            {
                let mut s = h.settings.lock().unwrap();
                s.ai.share = AiShare::TEXT_IMAGES.to_string();
                s.ai.provider = AiDefaults::LOCAL.to_string();
                s.ai.endpoint = "http://127.0.0.1:11434".to_string();
                s.ai.model = "m".to_string();
                s.ai.local_vision = vision;
            }
            h.provider.push(ScriptProvider::answer("First", "end"));
            let id = h.send(None, "one").iter().find_map(|e| e.chat_id.clone()).unwrap();
            let mut chat = h.store.get_chat(&id).unwrap().unwrap();
            let mut kept: Vec<serde_json::Value> = serde_json::from_str(&chat.transcript).unwrap();
            kept.push(json!({ "role": "tool", "content": captures }));
            kept.push(picture.clone());
            chat.transcript = serde_json::Value::Array(kept).to_string();
            h.store.save_chat(&chat).unwrap();
            h.provider.push(ScriptProvider::answer("Second", "end"));
            let evs = h.send(Some(&id), "two");
            let sent = h.provider.requests.lock().unwrap().last().unwrap().transcript.clone();
            assert!(sent.iter().any(|v| v["content"] == captures), "the text of the older question is still sent");
            let saved = h.store.get_chat(&id).unwrap().unwrap().transcript;
            assert!(saved.contains("AA=="), "the kept chat stays whole");
            let share = evs.iter().find(|e| e.event_type == "start").unwrap().share.clone();
            (sent.contains(&picture), share)
        };
        assert_eq!((false, Some(AiShare::TEXT.to_string())), run(false));
        assert_eq!((true, Some(AiShare::TEXT_IMAGES.to_string())), run(true));
    }
}
