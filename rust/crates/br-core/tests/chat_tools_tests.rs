// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.2 item 7: chat local tools (app_timeline, get_transcript, get_images) by share level, and
//! Bypass Permissions skipping the approval card for text only.

mod common;

use std::sync::{Arc, Mutex};

use br_contracts::{AiDefaults, AiShare, Settings};
use br_core::{CancelToken, ChatDeps, ChatService, PassThroughRedactor, ProviderHttp};
use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};

use common::a3::{FakeEmbedder, FakeThumbs, MockTransport};
use common::{TempStore, audio, vec_info, vec_seeded};

fn call_sse(name: &str, args: &str) -> String {
    format!(
        "data: {{\"candidates\":[{{\"content\":{{\"parts\":[{{\"functionCall\":{{\"name\":\"{name}\",\"args\":{args}}}}}]}},\"finishReason\":\"STOP\"}}],\"usageMetadata\":{{\"promptTokenCount\":10,\"candidatesTokenCount\":5}}}}\n\n"
    )
}

fn answer_sse(text: &str) -> String {
    format!(
        "data: {{\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"{text}\"}}]}},\"finishReason\":\"STOP\"}}],\"usageMetadata\":{{\"promptTokenCount\":20,\"candidatesTokenCount\":10}}}}\n\n"
    )
}

fn bypass_for(features: &[&str]) -> Arc<br_core::bypass::Bypass> {
    let f = common::ports::PortFixture::new();
    f.bypass_on(features, 5);
    f.settings.bypass().clone()
}

type Audit = Arc<Mutex<Vec<String>>>;

fn service(
    store: Arc<br_core::EncryptedStore>,
    share: &str,
    bypass: bool,
    responses: Vec<String>,
) -> (ChatService, Audit) {
    service_ed(store, share, bypass, responses, "full")
}

fn service_ed(
    store: Arc<br_core::EncryptedStore>,
    share: &str,
    bypass: bool,
    responses: Vec<String>,
    edition: &str,
) -> (ChatService, Audit) {
    let responses = Arc::new(Mutex::new(responses));
    let transport = Arc::new(MockTransport::new(move |_, _, _| {
        let body = responses.lock().unwrap().remove(0);
        Ok(MockTransport::ok_text(body, vec![]))
    }));
    let http = Arc::new(ProviderHttp::with_transport(
        transport,
        None,
        Some(Arc::new(|_, _| true)),
    ));
    let mut s = Settings::default();
    s.ai.enabled = true;
    s.ai.provider = AiDefaults::GEMINI.to_string();
    s.ai.share = share.to_string();
    s.inference.edition = edition.to_string();
    let audit: Audit = Arc::new(Mutex::new(Vec::new()));
    let a = audit.clone();
    let svc = ChatService::new(ChatDeps {
        settings: Arc::new(move || s.clone()),
        store: Arc::new(move || Some(store.clone())),
        embedder: Arc::new(FakeEmbedder::new()),
        thumbnailer: Arc::new(FakeThumbs::new()),
        api_key: Arc::new(|| Some("fake-key".to_string())),
        http,
        providers: ChatDeps::default_providers(),
        image_redactor: Some(Arc::new(PassThroughRedactor)),
        text_redactor: ChatDeps::default_text_redactor(),
        audit: Arc::new(move |verb: &str, n: i32, _: &str| {
            a.lock().unwrap().push(format!("{verb} {n}"))
        }),
        bypass: if bypass { bypass_for(&["ai"]) } else { Default::default() },
    });
    (svc, audit)
}

#[test]
fn extra_tools_follow_the_share_level() {
    let _why = br_testwhy::why!("documented: chat period tools expose app_timeline at all tiers and get_transcript only at text/textImages share tiers (agents.md 3.4)");
    let mut t = TempStore::new();
    let store = Arc::new(t.store.take().unwrap());
    let names = |share: &str| {
        let (svc, _) = service(store.clone(), share, false, vec![]);
        let mut s = Settings::default();
        s.ai.share = share.to_string();
        svc.extra_tool_specs(&s.ai)
            .into_iter()
            .map(|t| t.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(vec!["app_timeline"], names(AiShare::METADATA));
    assert_eq!(vec!["app_timeline", "get_transcript"], names(AiShare::TEXT));
    assert_eq!(
        vec!["app_timeline", "get_transcript"],
        names(AiShare::TEXT_IMAGES)
    );
}

fn transcript_store() -> (TempStore, Arc<br_core::EncryptedStore>, String) {
    let mut t = TempStore::new();
    let store = Arc::new(t.store.take().unwrap());
    let ts = Utc::now() - ChronoDuration::minutes(30);
    let id = store
        .add_audio_capture(&audio(ts, "budget review at noon", "teams.exe"))
        .unwrap();
    store
        .set_embedding(&id, &vec_seeded(1), &vec_info())
        .unwrap();
    let from = (Utc::now() - ChronoDuration::hours(1)).to_rfc3339_opts(SecondsFormat::Secs, true);
    (t, store, from)
}

#[test]
fn transcript_tool_goes_through_the_approval_card() {
    let _why = br_testwhy::why!("documented: chat get_transcript results require user approval card before sending unless the bypass for AI Ask: text is on (agents.md 3.4)");
    let (_t, store, from) = transcript_store();
    let (svc, audit) = service(
        store,
        AiShare::TEXT,
        false,
        vec![
            call_sse("get_transcript", &format!("{{\"from\":\"{from}\"}}")),
            answer_sse("Noon [S1]."),
        ],
    );
    let mut evs = Vec::new();
    svc.send(
        None,
        "what did they say?",
        &mut |e| evs.push(e),
        &CancelToken::none(),
        None,
    );
    let card = evs
        .iter()
        .find(|e| e.event_type == "approval")
        .expect("approval card");
    assert_eq!(1, card.items.as_ref().unwrap().len());
    assert!(
        audit
            .lock()
            .unwrap()
            .iter()
            .all(|a| !a.starts_with("chat bypass"))
    );
}

#[test]
fn bypass_skips_the_card_for_text_and_audits_it() {
    let _why = br_testwhy::why!("documented: the bypass for AI Ask: text skips the approval card for text-only period tools and writes a chat bypass audit entry (agents.md 3.4)");
    let (_t, store, from) = transcript_store();
    let (svc, audit) = service(
        store,
        AiShare::TEXT,
        true,
        vec![
            call_sse("get_transcript", &format!("{{\"from\":\"{from}\"}}")),
            answer_sse("Noon [S1]."),
        ],
    );
    let mut evs = Vec::new();
    svc.send(
        None,
        "what did they say?",
        &mut |e| evs.push(e),
        &CancelToken::none(),
        None,
    );
    assert!(!evs.iter().any(|e| e.event_type == "approval"), "{evs:?}");
    assert!(evs.iter().any(|e| e.event_type == "done"));
    assert!(
        audit.lock().unwrap().iter().any(|a| a == "chat bypass ai 1"),
        "{audit:?}"
    );
}

#[test]
fn bypass_audit_goes_to_the_turn_audit() {
    let _why = br_testwhy::why!("C-4 (c4e84bf): chat bypass audit went to a no-op callback instead of turn.audit; bypass entries must record on the active turn audit (agents.md 5)");
    let (_t, store, from) = transcript_store();
    let (svc, deps_audit) = service(
        store,
        AiShare::TEXT,
        true,
        vec![
            call_sse("get_transcript", &format!("{{\"from\":\"{from}\"}}")),
            answer_sse("Noon [S1]."),
        ],
    );
    let turn_audit: Audit = Arc::new(Mutex::new(Vec::new()));
    let ta = turn_audit.clone();
    let mut evs = Vec::new();
    svc.send(
        None,
        "what did they say?",
        &mut |e| evs.push(e),
        &CancelToken::none(),
        Some(Arc::new(move |verb: &str, n: i32, _: &str| {
            ta.lock().unwrap().push(format!("{verb} {n}"))
        })),
    );
    assert!(
        turn_audit.lock().unwrap().iter().any(|a| a == "chat bypass ai 1"),
        "{turn_audit:?}"
    );
    assert!(deps_audit.lock().unwrap().is_empty(), "{deps_audit:?}");
}

#[test]
fn period_over_24_hours_is_refused_to_the_model() {
    let _why = br_testwhy::why!("documented: chat period tools enforce the 24-hour maximum window limit on from/to queries (agents.md 3.4)");
    let (_t, store, _) = transcript_store();
    let from = (Utc::now() - ChronoDuration::hours(30)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let (svc, _) = service(
        store,
        AiShare::TEXT,
        false,
        vec![
            call_sse("get_transcript", &format!("{{\"from\":\"{from}\"}}")),
            answer_sse("Sorry."),
        ],
    );
    let mut evs = Vec::new();
    svc.send(
        None,
        "yesterday?",
        &mut |e| evs.push(e),
        &CancelToken::none(),
        None,
    );
    assert!(evs.iter().any(|e| e.event_type == "done"), "{evs:?}");
}

#[test]
fn lite_chat_has_no_transcript_tool() {
    let _why = br_testwhy::why!("L5 (3c7ee44, 283a808): Lite edition chat still offered get_transcript; Lite must hide and refuse the transcript tool (agents.md 3.4, 5)");
    let (_t, store, from) = transcript_store();
    let (svc, _) = service_ed(store.clone(), AiShare::TEXT, true, vec![], "lite");
    let mut s = Settings::default();
    s.ai.share = AiShare::TEXT.to_string();
    let names: Vec<String> = svc.extra_tool_specs(&s.ai).into_iter().map(|t| t.name).collect();
    assert_eq!(vec!["app_timeline".to_string()], names);

    let (svc, audit) = service_ed(
        store,
        AiShare::TEXT,
        true,
        vec![
            call_sse("get_transcript", &format!("{{\"from\":\"{from}\"}}")),
            answer_sse("Nothing."),
        ],
        "lite",
    );
    let mut evs = Vec::new();
    svc.send(None, "what did they say?", &mut |e| evs.push(e), &CancelToken::none(), None);
    assert!(evs.iter().any(|e| e.event_type == "done"), "{evs:?}");
    assert!(
        !audit.lock().unwrap().iter().any(|a| a == "chat bypass ai 1"),
        "{audit:?}"
    );
    assert!(!format!("{evs:?}").contains("budget review"));
}

#[test]
fn search_dates_without_an_offset_limit_the_search_b5() {
    let _why = br_testwhy::why!("0.7.1 B5: from and to without a UTC offset were dropped, so the AI searched all time; they are local time now, and a date that cannot be read is answered with an error instead of a search");
    let asks_to_share = |from: &str, to: &str| {
        let (_t, store, _) = transcript_store();
        let (svc, _) = service(
            store,
            AiShare::TEXT,
            false,
            vec![
                call_sse("search_history", &format!("{{\"query\":\"budget review\",\"from\":\"{from}\",\"to\":\"{to}\"}}")),
                answer_sse("Ok."),
            ],
        );
        let mut evs = Vec::new();
        svc.send(None, "budget?", &mut |e| evs.push(e), &CancelToken::none(), None);
        let asks = evs.iter().any(|e| e.event_type == "approval");
        assert!(asks || evs.iter().any(|e| e.event_type == "done"), "{evs:?}");
        asks
    };
    let at = |minutes: i64, f: &str| (chrono::Local::now() - ChronoDuration::minutes(minutes)).format(f).to_string();
    for f in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"] {
        assert!(asks_to_share(&at(60, f), &at(5, f)), "{f} around the capture");
        assert!(!asks_to_share(&at(20, f), &at(5, f)), "{f} after the capture");
    }
    assert!(asks_to_share("", ""));
    assert!(!asks_to_share("last week", ""));
    assert!(!asks_to_share("", "tomorrow"));
}
