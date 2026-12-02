// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! MCP pipe `tools`, `client` and `tool` verbs (plan 0.4.2 item 7.3): switches, period limits,
//! read tools on the store, approvals (Deny, Once, Always for a verified client), Bypass rules.

mod common;

use std::sync::atomic::Ordering;

use br_core::CommandProcessor;
use br_core::ipc::mcp_gate::McpApprovalAnswer;
use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use common::ports::PortFixture;
use common::{add_ready, audio, vec_info, vec_seeded};
use serde_json::json;

fn iso(t: chrono::DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[test]
fn tools_list_follows_switches_and_off_tools_are_refused() {
    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    let (ok, data, _) = f.call(&mut mcp, "tools");
    assert!(ok);
    let data = data.unwrap();
    let names: Vec<&str> = data["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(names.contains(&"search_history") && names.contains(&"app_timeline"));
    assert!(!names.contains(&"get_images") && !names.contains(&"save_replay"));
    assert_eq!(false, data["bypassPermissions"]);

    f.set_settings(json!({"mcp": {"tools": {"recall_status": false, "search_history": false}}}));
    let (ok, _, err) = f.call(&mut mcp, "status");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOOL_OFF, err.unwrap());
    let (ok, _, err) = f.call(&mut mcp, r#"search {"q":"x"}"#);
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOOL_OFF, err.unwrap());
    let (ok, _, err) = f.call(&mut mcp, "tool save_replay {}");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOOL_OFF, err.unwrap());
    let (ok, _, err) = f.call(&mut mcp, "tool bogus {}");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOOL_UNKNOWN, err.unwrap());

    // The UI pipe has no such verbs.
    let mut ui = PortFixture::ui();
    assert!(!f.call(&mut ui, "tools").0);
}

#[test]
fn read_tools_on_the_store_with_period_limits() {
    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    let base = Utc::now() - ChronoDuration::hours(2);
    let t = |s: i64| base + ChronoDuration::seconds(s);
    let add = |s: i64, app: &str, title: &str| {
        add_ready(&f.store, t(s), title, &vec_seeded(s as i32), app, false)
    };
    let a = add(0, "code.exe", "main.rs");
    add(2, "code.exe", "main.rs");
    let mid = add(4, "chrome.exe", "Docs");
    add(64, "code.exe", "lib.rs");
    let aid = f
        .store
        .add_audio_capture(&audio(t(10), "standup at ten", "teams.exe"))
        .unwrap();
    f.store
        .set_embedding(&aid, &vec_seeded(99), &vec_info())
        .unwrap();

    // Period rules: from required, at most 24 h, from before to.
    let from = iso(base - ChronoDuration::minutes(1));
    let to = iso(base + ChronoDuration::minutes(5));
    for bad in [
        "tool app_timeline {}".to_string(),
        format!(r#"tool app_timeline {{"from":"{to}","to":"{from}"}}"#),
        format!(
            r#"tool list_apps {{"from":"{}","to":"{to}"}}"#,
            iso(base - ChronoDuration::hours(25))
        ),
    ] {
        let (ok, _, err) = f.call(&mut mcp, &bad);
        assert!(!ok, "{bad}");
        assert_eq!(CommandProcessor::ERR_PERIOD, err.unwrap(), "{bad}");
    }

    let (ok, data, err) = f.call(
        &mut mcp,
        &format!(r#"tool app_timeline {{"from":"{from}","to":"{to}"}}"#),
    );
    assert!(ok, "{err:?}");
    let items = data.unwrap()["items"].as_array().unwrap().clone();
    let apps: Vec<(&str, &str)> = items
        .iter()
        .map(|i| (i["app"].as_str().unwrap(), i["title"].as_str().unwrap()))
        .collect();
    assert_eq!(
        vec![
            ("code.exe", "main.rs"),
            ("chrome.exe", "Docs"),
            ("code.exe", "lib.rs")
        ],
        apps
    );
    assert_eq!(2, items[0]["captures"]);
    assert_eq!(a, items[0]["firstId"]);

    let (ok, data, _) = f.call(
        &mut mcp,
        &format!(r#"tool app_timeline {{"from":"{from}","to":"{to}","app":"CHROME"}}"#),
    );
    assert!(ok);
    assert_eq!(1, data.unwrap()["items"].as_array().unwrap().len());

    let (ok, data, _) = f.call(
        &mut mcp,
        &format!(r#"tool list_apps {{"from":"{from}","to":"{to}"}}"#),
    );
    assert!(ok);
    let uses = data.unwrap()["items"].as_array().unwrap().clone();
    assert_eq!(
        "chrome.exe", uses[0]["app"],
        "chrome was in front for 60 s: {uses:?}"
    );
    assert_eq!(60, uses[0]["seconds"]);

    let (ok, data, _) = f.call(
        &mut mcp,
        &format!(r#"tool get_transcript {{"from":"{from}","to":"{to}"}}"#),
    );
    assert!(ok);
    let lines = data.unwrap()["items"].as_array().unwrap().clone();
    assert_eq!(1, lines.len());
    assert_eq!("standup at ten", lines[0]["text"]);
    let (ok, _, _) = f.call(
        &mut mcp,
        &format!(r#"tool get_transcript {{"from":"{from}","source":"radio"}}"#),
    );
    assert!(!ok);

    let (ok, data, _) = f.call(
        &mut mcp,
        &format!(r#"tool capture_neighbors {{"id":"{mid}","count":1}}"#),
    );
    assert!(ok);
    let data = data.unwrap();
    assert_eq!(1, data["before"].as_array().unwrap().len());
    assert_eq!("main.rs", data["before"][0]["title"]);
    assert_eq!(aid, data["after"][0]["id"], "audio counts as a neighbour");
    let (ok, _, err) = f.call(&mut mcp, r#"tool capture_neighbors {"id":"s_nope"}"#);
    assert!(!ok);
    assert_eq!("Not found.", err.unwrap());

    // Locked: data tools answer nothing; lock itself still works.
    f.agent.unlocked.store(false, Ordering::Release);
    let (ok, _, _) = f.call(&mut mcp, "tool list_replays {}");
    assert!(!ok);
    let (ok, _, _) = f.call(&mut mcp, "tool lock {}");
    assert!(ok);
}

#[test]
fn approvals_deny_once_always_and_bypass_rules() {
    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"mcp": {"tools": {"save_replay": true, "pause_capture": true}}}));

    // No answer from the user: denied, nothing saved.
    let (ok, _, err) = f.call(&mut mcp, "tool save_replay {}");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOOL_DENIED, err.unwrap());
    assert_eq!(1, f.agent.mcp_prompts.lock().unwrap().len());

    // The handshake name is shown only as a claim.
    assert!(f.call(&mut mcp, r#"client {"name":"Claude Desktop"}"#).0);
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);
    f.call(&mut mcp, "tool save_replay {}");
    assert!(f.agent.mcp_prompts.lock().unwrap()[1].ends_with("|Claude Desktop"));

    // "Always" from an unknown program is not offered, so it does not stick.
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Always);
    let (ok, _, err) = f.call(&mut mcp, "tool save_replay {}");
    assert!(!ok, "Always is not an answer for an unverified client");
    assert_eq!(CommandProcessor::ERR_TOOL_DENIED, err.unwrap());

    // A verified client: Always sticks for this client, across connections.
    *f.agent.mcp_client_key.lock().unwrap() = Some("signer:Anthropic|claude.exe".into());
    let mut mcp2 = PortFixture::mcp();
    f.call(&mut mcp2, "tool save_replay {}");
    *f.agent.mcp_answer.lock().unwrap() = None;
    let prompts = f.agent.mcp_prompts.lock().unwrap().len();
    let mut mcp3 = PortFixture::mcp();
    f.call(&mut mcp3, "tool save_replay {}");
    assert_eq!(
        prompts,
        f.agent.mcp_prompts.lock().unwrap().len(),
        "Always skipped the prompt"
    );

    // pause_capture: always asks, limits checked first, even with Bypass on.
    f.set_settings(json!({"mcp": {"bypassPermissions": true}}));
    let (ok, _, _) = f.call(&mut mcp3, r#"tool pause_capture {"minutes":61}"#);
    assert!(!ok);
    assert_eq!(
        prompts,
        f.agent.mcp_prompts.lock().unwrap().len(),
        "bad minutes: no prompt"
    );
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Always);
    let (ok, _, _) = f.call(&mut mcp3, r#"tool pause_capture {"minutes":30}"#);
    assert!(!ok, "Always is not an answer for pause_capture");
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);
    let (ok, data, _) = f.call(&mut mcp3, r#"tool pause_capture {"minutes":30}"#);
    assert!(ok);
    assert_eq!("Claude", data.unwrap()["by"]);
    assert!(
        f.agent
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "pause 1800 mcp:Claude")
    );

    // Bypass skips plain approval (with an audit line) for a client without a standing approval.
    *f.agent.mcp_client_key.lock().unwrap() = None;
    *f.agent.mcp_answer.lock().unwrap() = None;
    let before = f.agent.mcp_prompts.lock().unwrap().len();
    let mut mcp4 = PortFixture::mcp();
    f.call(&mut mcp4, "tool save_replay {}");
    assert_eq!(before, f.agent.mcp_prompts.lock().unwrap().len());
    let audit = f.store.read_audit(50).unwrap();
    assert!(
        audit
            .iter()
            .any(|e| e.verb.starts_with("mcp save_replay bypass")),
        "{audit:?}"
    );
}

#[test]
fn envelope_form_carries_the_claimed_client_name() {
    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"mcp": {"tools": {"save_replay": true}}}));
    let (ok, _, err) = f.call(
        &mut mcp,
        r#"tool {"name":"save_replay","args":{},"client":"Cursor"}"#,
    );
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOOL_DENIED, err.unwrap());
    assert!(f.agent.mcp_prompts.lock().unwrap()[0].ends_with("|Cursor"));
    for bad in [
        r#"tool {"args":{}}"#,
        r#"tool {"name":"lock","args":[]}"#,
        "tool {nope",
    ] {
        let (ok, _, err) = f.call(&mut mcp, bad);
        assert!(!ok, "{bad}");
        assert_eq!(CommandProcessor::USAGE_TOOL, err.unwrap(), "{bad}");
    }
}

#[test]
fn ui_lists_and_removes_stored_approvals() {
    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    let mut ui = PortFixture::ui();
    f.set_settings(json!({"mcp": {"tools": {"save_replay": true}}}));
    *f.agent.mcp_client_key.lock().unwrap() = Some("signer:Anthropic, PBC|claude.exe".into());
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Always);
    f.call(&mut mcp, "tool save_replay {}");

    let (ok, data, _) = f.call(&mut ui, "mcp-approvals");
    assert!(ok);
    let data = data.unwrap();
    assert_eq!(
        "signer:Anthropic, PBC|claude.exe",
        data["items"][0]["client"]
    );
    assert_eq!("save_replay", data["items"][0]["tools"][0]);
    assert!(!f.call(&mut mcp, "mcp-approvals").0, "not on the MCP pipe");

    f.agent.unlocked.store(false, Ordering::Release);
    let (ok, _, err) = f.call(
        &mut ui,
        "mcp-approvals remove signer:Anthropic, PBC|claude.exe",
    );
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_LOCKED, err.unwrap());
    f.agent.unlocked.store(true, Ordering::Release);
    let (ok, data, _) = f.call(
        &mut ui,
        "mcp-approvals remove signer:Anthropic, PBC|claude.exe",
    );
    assert!(ok);
    assert!(data.unwrap()["items"].as_array().unwrap().is_empty());

    // Removed: the next call asks again.
    *f.agent.mcp_answer.lock().unwrap() = None;
    let before = f.agent.mcp_prompts.lock().unwrap().len();
    let mut mcp2 = PortFixture::mcp();
    f.call(&mut mcp2, "tool save_replay {}");
    assert_eq!(before + 1, f.agent.mcp_prompts.lock().unwrap().len());
}

fn image_fixture(redacts: bool) -> PortFixture {
    use common::ports::{FixedRedactor, PortFixtureOpts};
    let red = if redacts {
        FixedRedactor::ok()
    } else {
        FixedRedactor::unchecked()
    };
    PortFixture::with_opts(PortFixtureOpts {
        redactor: Some(std::sync::Arc::new(red)),
        ..Default::default()
    })
}

#[test]
fn image_tools_cap_spread_redact_rate_limit_and_always_ask() {
    let f = image_fixture(true);
    let mut mcp = PortFixture::mcp();
    let base = Utc::now() - ChronoDuration::hours(1);
    for i in 0..30 {
        add_ready(
            &f.store,
            base + ChronoDuration::seconds(i * 10),
            &format!("page {i}"),
            &vec_seeded(i as i32 + 1),
            "chrome.exe",
            true,
        );
    }
    f.set_settings(json!({"mcp": {"tools": {"get_images": true}, "bypassPermissions": true}}));
    let from = iso(base - ChronoDuration::minutes(1));
    let call = format!(r#"tool get_images {{"from":"{from}"}}"#);

    // Bypass is on, but image tools still ask; no answer means no images.
    let (ok, _, err) = f.call(&mut mcp, &call);
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOOL_DENIED, err.unwrap());

    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);
    let (ok, data, err) = f.call(&mut mcp, &call);
    assert!(ok, "{err:?}");
    let data = data.unwrap();
    let items = data["items"].as_array().unwrap().clone();
    assert_eq!(20, items.len(), "at most 20 per call: {data}");
    assert_eq!("page 0", items[0]["title"]);
    assert_eq!("page 29", items[19]["title"], "spread keeps the last one");
    assert_eq!(768, items[0]["image"]["width"]);
    let expected = serde_json::to_value(br_contracts::ThumbData {
        id: String::new(),
        mime: String::new(),
        width: 0,
        height: 0,
        bytes: common::ports::FixedRedactor::REDACTED_BYTES.to_vec(),
    })
    .unwrap();
    assert_eq!(
        expected["base64"], items[0]["image"]["base64"],
        "only redacted bytes leave"
    );

    // 60 images per minute per client: two more calls fill it, the next is refused.
    assert!(f.call(&mut mcp, &call).0);
    assert!(f.call(&mut mcp, &call).0);
    let (ok, _, err) = f.call(&mut mcp, &call);
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_IMAGE_RATE, err.unwrap());
}

#[test]
fn unchecked_images_never_leave() {
    let f = image_fixture(false);
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"mcp": {"tools": {"get_app_screenshot": true}}}));
    let at = Utc::now() - ChronoDuration::minutes(5);
    add_ready(&f.store, at, "inbox", &vec_seeded(3), "chrome.exe", true);
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);
    let (ok, data, err) = f.call(&mut mcp, r#"tool get_app_screenshot {"app":"chrome"}"#);
    assert!(ok, "{err:?}");
    let data = data.unwrap();
    assert!(data["items"].as_array().unwrap().is_empty(), "{data}");
    assert_eq!(1, data["skipped"]);
}

#[test]
fn change_settings_allows_only_safe_keys_and_always_asks() {
    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"mcp": {"tools": {"change_settings": true}, "bypassPermissions": true}}));
    for bad in [
        r#"{"settings":{"security":{"requireUnlock":false}}}"#,
        r#"{"settings":{"mcp":{"bypassPermissions":true}}}"#,
        r#"{"settings":{"ai":{"provider":"x"}}}"#,
        r#"{"settings":{"privacy":{"redactCards":false}}}"#,
        r#"{"settings":{"privacy":{"denyProcesses":[]}}}"#,
        r#"{"settings":{"capture":{"enabled":false}}}"#,
        r#"{"settings":{"retention":{"days":1}}}"#,
        r#"{"settings":{"replay":{"exportDir":"C:\x"}}}"#,
        r#"{"settings":{"capture":{"bogus":1}}}"#,
        r#"{"settings":{}}"#,
        // Sweep 10 M8: no blinding capture, no microphone, no deletion.
        r#"{"settings":{"capture":{"monitors":[63]}}}"#,
        r#"{"settings":{"capture":{"intervalMs":600000}}}"#,
        r#"{"settings":{"audio":{"mic":true}}}"#,
        r#"{"settings":{"replay":{"audio":true}}}"#,
    ] {
        let (ok, _, err) = f.call(&mut mcp, &format!("tool change_settings {bad}"));
        assert!(!ok, "{bad}");
        assert!(!err.unwrap().is_empty(), "{bad}");
    }
    assert!(
        f.agent.mcp_prompts.lock().unwrap().is_empty(),
        "refused before asking"
    );

    let good = r#"tool change_settings {"settings":{"capture":{"intervalMs":3000},"privacy":{"redactEmails":true},"retention":{"days":60}}}"#;
    let (ok, _, _) = f.call(&mut mcp, good);
    assert!(
        !ok,
        "Bypass does not cover change_settings: no answer, no change"
    );
    assert_eq!(2000, f.current_settings().capture.interval_ms);
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);
    let (ok, _, err) = f.call(&mut mcp, good);
    assert!(ok, "{err:?}");
    let s = f.current_settings();
    assert_eq!(3000, s.capture.interval_ms);
    assert!(s.privacy.redact_emails);
    assert_eq!(60, s.retention.days);
    // Validation still applies.
    let (ok, _, _) = f.call(
        &mut mcp,
        r#"tool change_settings {"settings":{"capture":{"intervalMs":5}}}"#,
    );
    assert!(!ok);
    // Thinning off (0) may not be switched on.
    f.set_settings(json!({"retention": {"progressiveAfterDays": 0}}));
    let (ok, _, _) = f.call(
        &mut mcp,
        r#"tool change_settings {"settings":{"retention":{"progressiveAfterDays":1}}}"#,
    );
    assert!(!ok);
    assert_eq!(0, f.current_settings().retention.progressive_after_days);
}

#[test]
fn pause_spans_end_early_purge_with_their_window_and_show_on_the_ui_pipe_only() {
    let f = PortFixture::new();
    let now = Utc::now();
    f.store
        .add_pause_span(
            now - ChronoDuration::minutes(30),
            now + ChronoDuration::minutes(30),
            "Claude Desktop",
        )
        .unwrap();
    // Capture resumed now: the span ends here, not at its planned end.
    assert_eq!(1, f.store.end_pause_spans(now).unwrap());
    let spans = f
        .store
        .pause_spans(
            now - ChronoDuration::hours(1),
            now + ChronoDuration::hours(1),
        )
        .unwrap();
    assert_eq!(1, spans.len());
    assert_eq!(now.timestamp_millis(), spans[0].to.timestamp_millis());
    assert_eq!("Claude Desktop", spans[0].by);

    let mut ui = PortFixture::ui();
    let line = format!(
        "pauses {} {}",
        iso(now - ChronoDuration::hours(1)),
        iso(now + ChronoDuration::hours(1))
    );
    let (ok, data, _) = f.call(&mut ui, &line);
    assert!(ok);
    assert_eq!("Claude Desktop", data.unwrap()[0]["by"]);
    let mut mcp = PortFixture::mcp();
    assert!(!f.call(&mut mcp, &line).0, "not on the MCP pipe");
    assert!(!f.call(&mut ui, "pauses").0);

    f.store
        .purge(&br_contracts::PurgeScope {
            kind: "range".into(),
            from: Some(now - ChronoDuration::hours(1)),
            to: Some(now + ChronoDuration::minutes(1)),
            app: None,
            site: None,
            id: None,
        })
        .unwrap();
    assert!(
        f.store
            .pause_spans(
                now - ChronoDuration::hours(1),
                now + ChronoDuration::hours(1)
            )
            .unwrap()
            .is_empty()
    );
}

/// Sweep 10 M5/M9: a lock while the prompt is open voids the answer; any lock ends 15-minute
/// image grants; a client with no identity is never offered a 15-minute grant.
#[test]
fn lock_voids_open_prompt_and_ends_grants() {
    use br_core::ipc::mcp_gate::{McpApprovalRequest, McpClientInfo};
    use br_contracts::mcp_tools::McpApproval;

    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"mcp": {"tools": {"save_replay": true}}}));
    *f.agent.mcp_client_key.lock().unwrap() = Some("signer:Anthropic|claude.exe".into());
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Always);
    f.agent.lock_during_prompt.store(true, Ordering::Release);
    let (ok, _, err) = f.call(&mut mcp, "tool save_replay {}");
    assert!(!ok, "an answer given across a lock must not count");
    // Sweep 11: the reply says why (the user clicked Allow), and the prompt saw it was abandoned.
    assert_eq!(CommandProcessor::ERR_TOOL_LOCKED, err.unwrap());
    assert!(f.agent.abandoned_seen.load(Ordering::Acquire));

    // Nothing was stored: the next call prompts again.
    f.agent.lock_during_prompt.store(false, Ordering::Release);
    let before = f.agent.mcp_prompts.lock().unwrap().len();
    let (ok, _, _) = f.call(&mut mcp, "tool save_replay {}");
    assert!(ok);
    assert_eq!(before + 1, f.agent.mcp_prompts.lock().unwrap().len());

    let req = |key: Option<&str>| McpApprovalRequest {
        tool: "get_images",
        action: "x",
        approval: McpApproval::AskImages,
        client: McpClientInfo {
            key: key.map(str::to_string),
            display: String::new(),
            claim: None,
            ..Default::default()
        },
        detail: None,
    };
    assert!(!req(None).answers().contains(&McpApprovalAnswer::For15Minutes));
    assert!(req(Some("k")).answers().contains(&McpApprovalAnswer::For15Minutes));
}

/// Sweep 10 L20: image replies stop well under the MCP server's 16 MiB read limit; the rest are
/// counted as skipped.
#[test]
fn image_reply_stays_under_the_budget() {
    use common::ports::{FixedRedactor, PortFixtureOpts};
    let f = PortFixture::with_opts(PortFixtureOpts {
        redactor: Some(std::sync::Arc::new(FixedRedactor {
            redacted: true,
            bytes: vec![7u8; 1_000_000],
        })),
        ..Default::default()
    });
    let mut mcp = PortFixture::mcp();
    let base = Utc::now() - ChronoDuration::hours(1);
    for i in 0..20 {
        add_ready(
            &f.store,
            base + ChronoDuration::seconds(i * 10),
            &format!("page {i}"),
            &vec_seeded(i as i32 + 1),
            "chrome.exe",
            true,
        );
    }
    f.set_settings(json!({"mcp": {"tools": {"get_images": true}}}));
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);
    let from = iso(base - ChronoDuration::minutes(1));
    let (ok, data, err) = f.call(&mut mcp, &format!(r#"tool get_images {{"from":"{from}"}}"#));
    assert!(ok, "{err:?}");
    let data = data.unwrap();
    let n = data["items"].as_array().unwrap().len();
    let skipped = data["skipped"].as_u64().unwrap() as usize;
    assert!((1..20).contains(&n), "some images, not all 20: {n}");
    assert_eq!(20, n + skipped);
    assert!(data.to_string().len() < 13 * 1024 * 1024, "reply under the budget");
}

// 0.4.3 relock trade-off: the UI relocks on its own timers; MCP keeps its unlock window.
#[test]
fn ui_relock_leaves_the_mcp_window_open_and_presence_is_ui_only() {
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"mcp": {"tools": {"recall_status": true}}}));

    // UI relocked in the background, pipes still inside unlockTimeoutMin.
    f.agent.unlocked.store(false, Ordering::Release);
    f.agent.status.lock().unwrap().locked = true;
    *f.agent.pipes_unlocked.lock().unwrap() = Some(true);
    let (ok, data, _) = f.call(&mut mcp, "status");
    assert!(ok);
    assert_eq!(Some(false), data.unwrap()["locked"].as_bool(), "MCP sees its own window");
    let (ok, data, _) = f.call(&mut ui, "status");
    assert!(ok);
    assert_eq!(Some(true), data.unwrap()["locked"].as_bool(), "the UI shows its relock");
    assert!(f.p.is_locked(br_core::PipeKind::Ui));
    assert!(!f.p.is_locked(br_core::PipeKind::Mcp));

    // Pipe window over too: MCP is locked.
    *f.agent.pipes_unlocked.lock().unwrap() = Some(false);
    let (ok, data, _) = f.call(&mut mcp, "status");
    assert!(ok);
    assert_eq!(Some(true), data.unwrap()["locked"].as_bool());

    // `presence` reaches the agent from the UI pipe only, and checks its argument.
    for p in ["foreground", "Background", "activity"] {
        let (ok, _, _) = f.call(&mut ui, &format!("presence {p}"));
        assert!(ok, "{p}");
    }
    assert_eq!(
        vec!["foreground", "background", "activity"],
        *f.agent.presence.lock().unwrap()
    );
    let (ok, _, err) = f.call(&mut ui, "presence away");
    assert!(!ok);
    assert_eq!(CommandProcessor::USAGE_PRESENCE, err.unwrap());
    let (ok, _, _) = f.call(&mut mcp, "presence foreground");
    assert!(!ok);
    assert_eq!(3, f.agent.presence.lock().unwrap().len());

    // 0.4.4: `hello-owner` passes the UI's window and the UI client's process to the agent; the
    // MCP pipe cannot set it, and a bad handle is refused.
    let (ok, _, _) = f.call(&mut ui, "hello-owner 65810");
    assert!(ok);
    let last = f.agent.presence.lock().unwrap().last().cloned().unwrap();
    assert_eq!(format!("hello-owner 65810 {}", ui.pid), last);
    for bad in ["hello-owner", "hello-owner 0", "hello-owner x", "hello-owner 1 2"] {
        let (ok, _, err) = f.call(&mut ui, bad);
        assert!(!ok, "{bad}");
        assert_eq!(CommandProcessor::USAGE_HELLO_OWNER, err.unwrap());
    }
    let (ok, _, _) = f.call(&mut mcp, "hello-owner 65810");
    assert!(!ok);
    assert_eq!(4, f.agent.presence.lock().unwrap().len());
}

/// Sweep 13 N2 (E1): a Lock after the approval stops an image call; no image leaves.
#[test]
fn lock_after_the_approval_stops_the_images() {
    use br_core::{CancelToken, DescribeError, DescribeRedactor, OutgoingImage};
    use common::ports::{FixedRedactor, PortFixtureOpts};
    use std::sync::{Arc, OnceLock};

    type Hook = Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>;
    struct LockAfterFirst {
        inner: FixedRedactor,
        hook: Hook,
    }
    impl DescribeRedactor for LockAfterFirst {
        fn redact(
            &self,
            id: &str,
            image: OutgoingImage,
            ct: &CancelToken,
        ) -> Result<OutgoingImage, DescribeError> {
            let out = self.inner.redact(id, image, ct);
            if let Some(lock) = self.hook.get() {
                lock();
            }
            out
        }

        fn redacts_images(&self) -> bool {
            true
        }
    }

    let hook: Hook = Arc::new(OnceLock::new());
    let f = PortFixture::with_opts(PortFixtureOpts {
        redactor: Some(Arc::new(LockAfterFirst {
            inner: FixedRedactor::ok(),
            hook: hook.clone(),
        })),
        ..Default::default()
    });
    let mut mcp = PortFixture::mcp();
    let base = Utc::now() - ChronoDuration::hours(1);
    for i in 0..5 {
        add_ready(
            &f.store,
            base + ChronoDuration::seconds(i * 10),
            &format!("page {i}"),
            &vec_seeded(i as i32 + 1),
            "chrome.exe",
            true,
        );
    }
    f.set_settings(json!({"mcp": {"tools": {"get_images": true}}}));
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);
    let agent = f.agent.clone();
    let _ = hook.set(Box::new(move || {
        *agent.pipes_unlocked.lock().unwrap() = Some(false);
    }));
    let from = iso(base - ChronoDuration::minutes(1));
    let (ok, data, err) = f.call(&mut mcp, &format!(r#"tool get_images {{"from":"{from}"}}"#));
    assert!(!ok, "no images after the lock: {data:?}");
    assert_eq!(Some(CommandProcessor::ERR_TOOL_LOCKED.to_string()), err);
}
