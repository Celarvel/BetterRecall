// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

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
    let _why = br_testwhy::why!("documented: MCP tools verb reflects active mcp.tools switches and disabled tools are refused with ERR_TOOL_OFF (agents.md 2.2, 3.4)");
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
    assert!(data.get("bypassPermissions").is_none(), "an AI client does not learn what runs without asking");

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

    let mut ui = PortFixture::ui();
    assert!(!f.call(&mut ui, "tools").0);
}

#[test]
fn resume_capture_after_the_panic_key_is_an_error() {
    let _why = br_testwhy::why!("F6 0.8.0 Lite sandbox: resume_capture told the AI client that capture runs again although the pause after the panic key ends only with an unlock");
    let f = PortFixture::new();
    f.set_settings(json!({"mcp": {"tools": {"resume_capture": true}}}));
    let mut mcp = PortFixture::mcp();
    assert!(f.call(&mut mcp, "tool resume_capture {}").0);
    f.agent.panic_paused.store(true, std::sync::atomic::Ordering::Release);
    let (ok, _, err) = f.call(&mut mcp, "tool resume_capture {}");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_RESUME_LOCKED, err.unwrap());
}

#[test]
fn the_guide_is_read_while_locked_and_logged_u7() {
    let _why = br_testwhy::why!("verified behavior: the MCP tool wiki answers while the history is locked and without a question, writes one audit row a minute for all its calls, and stops with its switch (0.8.0 U7)");
    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"ipc": {"workWhileLocked": false}}));
    f.agent.unlocked.store(false, Ordering::Release);
    f.agent.status.lock().unwrap().locked = true;
    *f.agent.pipes_unlocked.lock().unwrap() = Some(false);
    let (ok, _, _) = f.call(&mut mcp, r#"tool {"name":"list_replays","args":{}}"#);
    assert!(!ok, "the history is locked");
    let (ok, data, err) = f.call(&mut mcp, r#"tool {"name":"wiki","args":{"page":"storage","section":"by-size"}}"#);
    assert!(ok, "{err:?}");
    let text = data.unwrap()["text"].as_str().unwrap().to_string();
    assert!(text.contains("`storage.maxGb`") && !text.contains("`retention.days`"), "{text}");
    let (ok, _, err) = f.call(&mut mcp, r#"tool {"name":"wiki","args":{"page":"storrage"}}"#);
    assert!(!ok && err.unwrap().contains("storage"));
    let (ok, _, err) = f.call(&mut mcp, r#"tool {"name":"wiki","args":{"page":5}}"#);
    assert!(!ok && err.unwrap() == "page must be text.");
    for _ in 0..40 {
        assert!(f.call(&mut mcp, r#"tool {"name":"wiki","args":{}}"#).0);
    }
    let rows: Vec<_> = f.store.read_audit(500).unwrap().into_iter().filter(|a| a.verb.starts_with("mcp wiki")).collect();
    assert_eq!(1, rows.len(), "U7 review 1: calls of the guide pushed real reads out of the list");
    assert!(rows[0].verb.starts_with("mcp wiki ("), "{:?}", rows[0]);

    f.set_settings(json!({"mcp": {"tools": {"wiki": false}}}));
    let (ok, _, err) = f.call(&mut mcp, r#"tool {"name":"wiki","args":{}}"#);
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOOL_OFF, err.unwrap());
}

#[test]
fn read_tools_on_the_store_with_period_limits() {
    let _why = br_testwhy::why!("documented: MCP read tools enforce valid period window bounds and return structured app_timeline/transcript results from the store (agents.md 3.4)");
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

    f.set_settings(json!({"ipc": {"workWhileLocked": false}}));
    f.agent.unlocked.store(false, Ordering::Release);
    let (ok, _, _) = f.call(&mut mcp, "tool list_replays {}");
    assert!(!ok);
    let (ok, _, _) = f.call(&mut mcp, "tool lock {}");
    assert!(ok);
}

#[test]
fn approvals_deny_once_always_and_bypass_rules() {
    let _why = br_testwhy::why!("documented: MCP authorization enforces Deny/Once/Always grants (no standing grants for unverified clients) and the bypass for AI clients covers every tool that asks except images (agents.md 3.4)");
    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"mcp": {"tools": {"save_replay": true, "pause_capture": true}}}));

    let (ok, _, err) = f.call(&mut mcp, "tool save_replay {}");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_TOOL_DENIED, err.unwrap());
    assert_eq!(1, f.agent.mcp_prompts.lock().unwrap().len());

    assert!(f.call(&mut mcp, r#"client {"name":"Claude Desktop"}"#).0);
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);
    f.call(&mut mcp, "tool save_replay {}");
    assert!(f.agent.mcp_prompts.lock().unwrap()[1].ends_with("|Claude Desktop"));

    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Always);
    let (ok, _, err) = f.call(&mut mcp, "tool save_replay {}");
    assert!(!ok, "Always is not an answer for an unverified client");
    assert_eq!(CommandProcessor::ERR_TOOL_DENIED, err.unwrap());

    *f.agent.mcp_client_key.lock().unwrap() = Some("signer:Anthropic|claude.exe".into());
    let mut mcp2 = PortFixture::mcp();
    f.agent.unlock_result.store(false, Ordering::Release);
    let (_, _, err) = f.call(&mut mcp2, "tool save_replay {}");
    assert_eq!(Some(CommandProcessor::ERR_TOOL_DENIED), err.as_deref(), "Always needs Windows Hello");
    f.agent.unlock_result.store(true, Ordering::Release);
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

    f.bypass_on(&["mcp"], 5);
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
            .any(|e| e.verb.starts_with("mcp save_replay bypass mcp")),
        "{audit:?}"
    );
}

#[test]
fn envelope_form_carries_the_claimed_client_name() {
    let _why = br_testwhy::why!("documented: MCP tool envelope JSON passes claimed client name to prompt and rejects malformed tool invocations with USAGE_TOOL (agents.md 2.2)");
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
    let _why = br_testwhy::why!("L4 (3c7ee44): mcp-approvals was readable while locked; verb is UI-only, refused while locked, and lists/revokes standing client grants (agents.md 2.2, 5)");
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
    let _why = br_testwhy::why!("documented: MCP image tools ask even with the bypass for the other AI tools, cap 20 images/call and 60 images/min/client, spread evenly, and redact images (agents.md 3.4)");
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
    f.set_settings(json!({"mcp": {"tools": {"get_images": true}}}));
    f.bypass_on(&["mcp"], 5);
    let from = iso(base - ChronoDuration::minutes(1));
    let call = format!(r#"tool get_images {{"from":"{from}"}}"#);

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

    assert!(f.call(&mut mcp, &call).0);
    assert!(f.call(&mut mcp, &call).0);
    let (ok, _, err) = f.call(&mut mcp, &call);
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_IMAGE_RATE, err.unwrap());
}

#[test]
fn unchecked_images_never_leave() {
    let _why = br_testwhy::why!("documented: MCP image tools fail closed when image redactor cannot verify an image, skipping unchecked screenshots (agents.md 3.4)");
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
    let _why = br_testwhy::why!("M8 (099a624): MCP change_settings allowed dangerous keys and skipped diff; allowlist rejects non-safe keys pre-prompt and asks (agents.md 3.4, 5)");
    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"mcp": {"tools": {"change_settings": true}}}));
    for bad in [
        r#"{"settings":{"security":{"requireUnlock":false}}}"#,
        r#"{"settings":{"security":{"bypass":{"mcp":{"from":"2026-01-01T00:00:00Z","until":"forever"}}}}}"#,
        r#"{"settings":{"ai":{"provider":"x"}}}"#,
        r#"{"settings":{"privacy":{"redactCards":false}}}"#,
        r#"{"settings":{"privacy":{"denyProcesses":[]}}}"#,
        r#"{"settings":{"capture":{"enabled":false}}}"#,
        r#"{"settings":{"retention":{"days":1}}}"#,
        r#"{"settings":{"replay":{"exportDir":"C:\x"}}}"#,
        r#"{"settings":{"capture":{"bogus":1}}}"#,
        r#"{"settings":{}}"#,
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
        "no answer, no change"
    );
    assert_eq!(2000, f.current_settings().capture.interval_ms);
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);
    let (ok, _, err) = f.call(&mut mcp, good);
    assert!(ok, "{err:?}");
    let s = f.current_settings();
    assert_eq!(3000, s.capture.interval_ms);
    assert!(s.privacy.redact_emails);
    assert_eq!(60, s.retention.days);
    let (ok, _, _) = f.call(
        &mut mcp,
        r#"tool change_settings {"settings":{"capture":{"intervalMs":5}}}"#,
    );
    assert!(!ok);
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
    let _why = br_testwhy::why!("documented: MCP pause spans end on resume, purge with their capture window, and are not exposed on the MCP pipe (agents.md 2.2, 3.4)");
    let f = PortFixture::new();
    let now = Utc::now();
    f.store
        .add_pause_span(
            now - ChronoDuration::minutes(30),
            now + ChronoDuration::minutes(30),
            "Claude Desktop",
        )
        .unwrap();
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

#[test]
fn lock_voids_open_prompt_and_ends_grants() {
    let _why = br_testwhy::why!("M5/M9/L2 (099a624): MCP calls waiting on prompts ran after lock and 15-min grants survived lock; lock voids prompts, ends grants, and unverified clients get no 15-min option");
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
    assert_eq!(CommandProcessor::ERR_TOOL_LOCKED, err.unwrap());
    assert!(f.agent.abandoned_seen.load(Ordering::Acquire));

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
        via_cli: false,
        keep: br_core::ipc::mcp_gate::KeepCheck::No,
        pass_wait: None,
    };
    assert!(!req(None).answers().contains(&McpApprovalAnswer::For15Minutes));
    assert!(req(Some("k")).answers().contains(&McpApprovalAnswer::For15Minutes));
}

#[test]
fn image_reply_stays_under_the_budget() {
    let _why = br_testwhy::why!("L20 (658e9f7, 283a808): full-size MCP image replies exceeded the 16 MiB pipe cap; reply must stay under the 12 MiB image budget and mark remainder skipped (agents.md 5)");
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
    f.set_settings(json!({"ipc": {"workWhileLocked": false}, "mcp": {"tools": {"get_images": true}}}));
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

#[test]
fn ui_relock_leaves_the_mcp_window_open_and_presence_is_ui_only() {
    let _why = br_testwhy::why!("documented: two-sided ReadGate keeps MCP pipe window open when only UI relocks, and presence verb is UI-only (agents.md 2.2, 3.2)");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"ipc": {"workWhileLocked": false}, "mcp": {"tools": {"recall_status": true}}}));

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

    *f.agent.pipes_unlocked.lock().unwrap() = Some(false);
    let (ok, data, _) = f.call(&mut mcp, "status");
    assert!(ok);
    assert_eq!(Some(true), data.unwrap()["locked"].as_bool());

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

#[test]
fn lock_after_the_approval_stops_the_images() {
    let _why = br_testwhy::why!("N2 (cd1efcd): MCP images still left after Lock/Panic occurred post-approval; lock state must be rechecked per image and before reply (agents.md 5)");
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
    f.set_settings(json!({"ipc": {"workWhileLocked": false}, "mcp": {"tools": {"get_images": true}}}));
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

#[test]
fn the_gate_prompt_shows_the_data_that_goes_along_s21_e13() {
    let _why = br_testwhy::why!("s21 E13: the prompts of gate_run and gate_emit named the rule or message but not that the AI passes data to it; the start of that data is shown");
    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"gate": {"enabled": true}, "mcp": {"tools": {"gate_emit": true}}}));
    let detail = |payload: serde_json::Value| {
        let mut mcp = PortFixture::mcp();
        f.call(&mut mcp, &format!("tool gate_emit {}", json!({ "message": "hello", "payload": payload })));
        f.agent.mcp_details.lock().unwrap().last().cloned().unwrap()
    };
    f.call(&mut mcp, r#"tool gate_emit {"message":"hello"}"#);
    let plain = f.agent.mcp_details.lock().unwrap().last().cloned().unwrap();
    assert_eq!(1, plain.lines().count());
    assert_eq!(format!("{plain}\n{{\"to\":\"a?b\"}}"), detail(json!({ "to": "a\u{202E}b" })));
    let long = detail(json!({ "to": "x".repeat(5000) }));
    assert_eq!(2, long.lines().count());
    assert!(long.ends_with("xxx...") && long.len() < plain.len() + 320);
}

#[test]
fn a_lock_during_a_read_tool_holds_its_result_back_s21_e11() {
    let _why = br_testwhy::why!("s21 E11: list_replays, app_timeline, list_apps, get_transcript and capture_neighbors still returned their result when BetterRecall was locked while they read; the lock is checked again before the reply");
    let f = PortFixture::new();
    let mut mcp = PortFixture::mcp();
    f.set_settings(json!({"ipc": {"workWhileLocked": false}, "mcp": {"tools": {"list_replays": true}}}));
    assert!(f.call(&mut mcp, "tool list_replays {}").0);
    f.agent.lock_during_replay_list.store(true, Ordering::Release);
    let (ok, data, err) = f.call(&mut mcp, "tool list_replays {}");
    assert!(!ok, "{data:?}");
    assert_eq!(f.p.lock_error(br_core::PipeKind::Mcp), err.as_deref());
}

#[test]
fn image_approvals_are_listed_and_can_be_ended() {
    let _why = br_testwhy::why!("0.8.0 M10: Allow for 15 minutes for screenshots was shown nowhere and could not be taken back; it is listed with the minutes left, ends by hand and when the tool is turned off");
    let f = image_fixture(true);
    let at = Utc::now() - ChronoDuration::minutes(5);
    add_ready(&f.store, at, "inbox", &vec_seeded(3), "chrome.exe", true);
    *f.agent.mcp_client_key.lock().unwrap() = Some("signer:AI|ai.exe".into());
    let on = json!({"mcp": {"enabled": true, "tools": {"get_images": true}}});
    f.set_settings(on.clone());
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::For15Minutes);
    let call = || {
        let line = format!(r#"tool get_images {{"from":"{}"}}"#, iso(at - ChronoDuration::minutes(1)));
        let _ = f.call(&mut PortFixture::mcp(), &line);
        f.agent.mcp_prompts.lock().unwrap().len()
    };
    let listed = || f.call(&mut PortFixture::ui(), "mcp-approvals").1.unwrap()["temporary"].clone();
    assert_eq!((1, 1), (call(), call()), "asked once");
    let row = listed()[0].clone();
    assert_eq!((json!("get_images"), json!(15)), (row["tool"].clone(), row["minutesLeft"].clone()));
    let end = format!("mcp-approvals end {}", row["id"].as_str().unwrap());
    assert!(f.call(&mut PortFixture::ui(), &end).0);
    assert!(!f.call(&mut PortFixture::ui(), &end).0);
    assert_eq!(2, call());
    f.set_settings(json!({"mcp": {"tools": {"get_images": false}}}));
    assert!(listed().as_array().unwrap().is_empty());
    f.set_settings(on);
    assert_eq!(3, call());
    f.bypass_on(&["mcpImages"], 5);
    f.set_settings(json!({"mcp": {"enabled": false}}));
    f.set_settings(json!({"mcp": {"enabled": true}}));
    assert_eq!(3, call(), "the bypass for screenshots skips it");
}

#[test]
fn mcp_text_answers_hide_private_values_and_other_pipes_do_not() {
    let _why = br_testwhy::why!("M3 (0.8.0): MCP answers held e-mails, phone numbers and tokens as stored while AI Ask masks them; every MCP answer with history text goes through BasicTextRedactor");
    let f = PortFixture::new();
    f.set_settings(json!({"mcp": {"tools": {"get_images": true}}}));
    let mut mcp = PortFixture::mcp();
    let base = Utc::now() - ChronoDuration::hours(1);
    let title = "Mail to anna@example.com";
    let mut cap = common::screen(base, "outlook.exe", title, true);
    let filler = "ordinary words here ".repeat(30);
    cap.text = Some(format!("{filler}\npassword:\nhunter2\nzebra call +1 555 010 4477 now\n{filler}"));
    let id = f.store.add_screen_capture(&cap).unwrap();
    f.store.take_pending_embeddings(10).unwrap();
    f.store.set_embedding(&id, &vec_seeded(1), &vec_info()).unwrap();
    let aid = f.store.add_audio_capture(&audio(base + ChronoDuration::seconds(5), "write to bob@example.com", "teams.exe")).unwrap();
    f.store.set_embedding(&aid, &vec_seeded(2), &vec_info()).unwrap();

    let from = iso(base - ChronoDuration::minutes(1));
    let to = iso(base + ChronoDuration::minutes(5));
    let lines = [
        r#"search {"q":"hunter2","mode":"text"}"#.to_string(),
        r#"search {"q":"zebra","mode":"text"}"#.to_string(),
        "latest 5".to_string(),
        format!("get {id}"),
        format!(r#"tool app_timeline {{"from":"{from}","to":"{to}"}}"#),
        format!(r#"tool get_transcript {{"from":"{from}","to":"{to}"}}"#),
        format!(r#"tool capture_neighbors {{"id":"{aid}"}}"#),
    ];
    for line in &lines {
        let (ok, data, err) = f.call(&mut mcp, line);
        assert!(ok, "{line}: {err:?}");
        let text = data.unwrap().to_string();
        assert!(text.contains("[redacted]"), "{line}: {text}");
        for secret in ["anna@", "bob@", "hunter2", "010 4477"] {
            assert!(!text.contains(secret), "{line} shows {secret}: {text}");
        }
    }
    let (_, data, _) = f.call(&mut mcp, &lines[1]);
    let hit = data.unwrap()["results"][0].clone();
    assert_eq!((id.as_str(), "outlook.exe"), (hit["id"].as_str().unwrap(), hit["app"].as_str().unwrap()));
    assert!(hit["ts"].as_str().unwrap().starts_with(&iso(base)[..19]), "{hit}");
    assert!(hit["snippet"].as_str().unwrap().contains("zebra"), "{hit}");

    let mut public = PortFixture::pub_sess();
    let (ok, data, err) = f.call(&mut public, &format!("get {id}"));
    assert!(ok, "{err:?}");
    let text = data.unwrap().to_string();
    assert!(text.contains("anna@example.com") && text.contains("010 4477"), "{text}");
}

#[test]
fn gate_rules_reach_mcp_without_their_secrets_and_keep_them() {
    let _why = br_testwhy::why!("H4 (0.8.0): gate_get sent header tokens and match patterns to the AI client, without an audit row; placeholders go out, and gate_set puts the real values back or refuses");
    let f = PortFixture::new();
    f.set_settings(json!({"gate": {"enabled": true}, "mcp": {"tools": {"gate_get": true, "gate_set": true}}}));
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);
    let rule = "[[rule]]\nname = \"Door\"\n[rule.trigger.capture]\ntext_contains = \"secret plan\"\n[[rule.step]]\nnotify = \"hi\"\n[[rule.step]]\n[rule.step.http]\nurl = \"http://127.0.0.1/a?key=k9\"\nport = 12345678901\n[rule.step.http.headers]\nX-Auth = 'pw\"1'\n";
    *f.agent.gate_rule.lock().unwrap() = Some(rule.to_string());
    let secrets = ["secret plan", "k9", "pw\"1", "pw\\\"1", "12345678901"];
    let mut mcp = PortFixture::mcp();
    let mut call = |tool: &str, args: serde_json::Value| {
        let r = f.call(&mut mcp, &format!("tool {tool} {args}"));
        let text = format!("{:?}{:?}", r.1, r.2);
        for s in secrets {
            assert!(!text.contains(s), "{tool} shows {s}: {text}");
        }
        r
    };
    let set = |toml: &str| json!({ "toml": toml });

    let made_up = rule.replace("secret plan", "<secret-1>");
    assert_eq!(Some(CommandProcessor::ERR_GATE_SECRET_STALE.to_string()), call("gate_set", set(&made_up)).2);

    let (ok, data, err) = call("gate_get", json!({ "rule": "Door" }));
    assert!(ok, "{err:?}");
    let shown = data.unwrap()["toml"].as_str().unwrap().to_string();
    assert!(shown.contains("name = \"Door\"") && shown.contains("notify = \"hi\""), "{shown}");
    assert!(f.store.read_audit(20).unwrap().iter().any(|a| a.verb.starts_with("mcp gate_get")));

    let placeholder = &shown[shown.find("<secret-").unwrap()..][..10];
    let refused = [
        (shown.replace(placeholder, "<secret-99>"), CommandProcessor::ERR_GATE_SECRET_UNKNOWN),
        (shown.replace(placeholder, "<secret-x>"), CommandProcessor::ERR_GATE_SECRET_UNKNOWN),
        (shown.replace("Door", "Copy"), CommandProcessor::ERR_GATE_SECRET_UNKNOWN),
        (shown.replace("\"hi\"", &format!("\"{placeholder}\"")), CommandProcessor::ERR_GATE_SECRET_MOVED),
        (shown.replace("X-Auth", "X-wrong"), "Unknown key."),
    ];
    for (toml, want) in refused {
        let err = call("gate_set", set(&toml)).2;
        assert_eq!(Some(want.to_string()), err, "{toml}");
        assert_eq!(rule, f.agent.gate_rule.lock().unwrap().as_deref().unwrap());
    }

    let (ok, _, err) = call("gate_set", set(&shown.replace("\"hi\"", "\"hello\"")));
    assert!(ok, "{err:?}");
    assert_eq!(rule.replace("\"hi\"", "\"hello\""), f.agent.gate_rule.lock().unwrap().as_deref().unwrap());
    assert!(f.agent.mcp_details.lock().unwrap().last().unwrap().contains("secret plan"));
    assert_eq!(Some(CommandProcessor::ERR_GATE_SECRET_STALE.to_string()), call("gate_set", set(&shown)).2);
}

#[test]
fn the_image_prompt_says_when_redaction_is_off() {
    let _why = br_testwhy::why!("M1 (0.8.0): the MCP image prompt said that private details are blurred with every redaction switch off; it names the state of the switches");
    let f = image_fixture(true);
    f.set_settings(json!({"mcp": {"tools": {"get_images": true}}}));
    let mut mcp = PortFixture::mcp();
    let from = iso(Utc::now() - ChronoDuration::hours(1));
    let mut asked = || {
        f.call(&mut mcp, &format!(r#"tool get_images {{"from":"{from}"}}"#));
        f.agent.mcp_details.lock().unwrap().last().cloned().unwrap()
    };
    assert_eq!(br_contracts::mcp_prompt::NOTE_REDACTION_PART, asked());
    f.set_settings(json!({"privacy": {
        "redactPasswords": false, "redactCards": false, "redactIds": false, "redactBirthDates": false,
        "redactEmails": false, "redactPhones": false, "redactNames": false, "redactAddresses": false
    }}));
    assert_eq!(br_contracts::mcp_prompt::NOTE_REDACTION_OFF, asked());
}

#[test]
fn gate_list_gives_mcp_only_the_kind_of_trigger_and_result() {
    let _why = br_testwhy::why!("H4-1, H4-2 (0.8.0): gate_list sent the error text of the last run, which can quote a hidden value, and the trigger with the folder and pattern of a rule; only their kind goes out");
    let f = PortFixture::new();
    f.set_settings(json!({"gate": {"enabled": true}, "mcp": {"tools": {"gate_list": true}}}));
    *f.agent.gate_rule.lock().unwrap() = Some(String::new());
    let (ok, data, err) = f.call(&mut PortFixture::mcp(), "tool gate_list {}");
    assert!(ok, "{err:?}");
    let rule = data.unwrap()["rules"][0].clone();
    assert_eq!(("file", "error"), (rule["trigger"].as_str().unwrap(), rule["lastResult"].as_str().unwrap()));
}

#[test]
fn a_rule_with_only_the_user_folder_hidden_keeps_it() {
    let _why = br_testwhy::why!("H4-3 (0.8.0): gate_get shows the user folder as %USERPROFILE%, but gate_set put it back only when the rule also had a <secret-n>, so the saved path changed");
    let f = PortFixture::new();
    f.set_settings(json!({"gate": {"enabled": true}, "mcp": {"tools": {"gate_get": true, "gate_set": true}}}));
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::Once);
    let home = std::env::var("USERPROFILE").unwrap();
    let rule = format!("[[rule]]\nname = \"Door\"\n[[rule.step]]\nnotify = 'see {home}\\notes'\n");
    *f.agent.gate_rule.lock().unwrap() = Some(rule.clone());
    let mut mcp = PortFixture::mcp();
    let shown = f.call(&mut mcp, r#"tool gate_get {"rule":"Door"}"#).1.unwrap()["toml"].as_str().unwrap().to_string();
    assert!(shown.contains("%USERPROFILE%") && !shown.contains(&home) && !shown.contains("<secret-"), "{shown}");
    let (ok, _, err) = f.call(&mut mcp, &format!("tool gate_set {}", json!({ "toml": shown.replace("see", "open") })));
    assert!(ok, "{err:?}");
    assert_eq!(rule.replace("see", "open"), f.agent.gate_rule.lock().unwrap().clone().unwrap());
}

#[test]
fn changed_redaction_ends_the_15_minute_image_permission() {
    let _why = br_testwhy::why!("M1 (0.8.0): after 'Allow for 15 minutes' the user could switch redaction off and the AI client got unredacted pictures without a new question");
    let f = image_fixture(true);
    f.set_settings(json!({"mcp": {"enabled": true, "tools": {"get_images": true}}}));
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::For15Minutes);
    *f.agent.mcp_client_key.lock().unwrap() = Some("exe:claude".to_string());
    let mut mcp = PortFixture::mcp();
    let from = iso(Utc::now() - ChronoDuration::hours(1));
    let mut asked = || {
        f.call(&mut mcp, &format!(r#"tool get_images {{"from":"{from}"}}"#));
        f.agent.mcp_prompts.lock().unwrap().len()
    };
    assert_eq!((1, 1), (asked(), asked()));
    f.set_settings(json!({"privacy": {"redactPasswords": false}}));
    assert_eq!((2, 2), (asked(), asked()));
}

#[test]
fn the_list_drops_a_picture_approval_after_a_redaction_change() {
    let _why = br_testwhy::why!("M10 + M1 (0.8.0 merge): the list of approvals still showed 'Allow for 15 minutes' for screenshots after the redaction switches changed, until the client asked again; the list ends it too");
    let f = image_fixture(true);
    f.set_settings(json!({"mcp": {"enabled": true, "tools": {"get_images": true}}}));
    *f.agent.mcp_answer.lock().unwrap() = Some(McpApprovalAnswer::For15Minutes);
    *f.agent.mcp_client_key.lock().unwrap() = Some("exe:claude".to_string());
    let from = iso(Utc::now() - ChronoDuration::hours(1));
    f.call(&mut PortFixture::mcp(), &format!(r#"tool get_images {{"from":"{from}"}}"#));
    let listed = || f.call(&mut PortFixture::ui(), "mcp-approvals").1.unwrap()["temporary"].as_array().unwrap().len();
    assert_eq!(1, listed());
    f.set_settings(json!({"privacy": {"redactPasswords": false}}));
    assert_eq!(0, listed());
}

#[test]
fn a_bypass_does_not_open_rule_changes_that_need_the_user() {
    let _why = br_testwhy::why!("0.8.0 packages A + D verified 2026-12-25: with Bypass permissions on for AI assistants and Recall Gate, a rule with a powerful step from an AI client is still refused; a plain one is saved without a question");
    let f = PortFixture::new();
    f.set_settings(json!({"gate": {"enabled": true}, "mcp": {"tools": {"gate_set": true}}}));
    *f.agent.gate_rule.lock().unwrap() = Some("[[rule]]\nname = \"Door\"\n[[rule.step]]\nnotify = \"hi\"\n".to_string());
    f.bypass_on(&["mcp", "gate"], 5);
    let set = |step: &str| {
        let toml = format!("[[rule]]\nname = \"Door\"\n[[rule.step]]\n{step}\n");
        f.call(&mut PortFixture::mcp(), &format!("tool gate_set {}", json!({ "toml": toml })))
    };
    let (ok, _, err) = set("powershell = \"calc\"");
    assert!(!ok && err.as_deref() == Some(CommandProcessor::ERR_GATE_PRESENCE), "{err:?}");
    let (ok, _, err) = set("notify = \"hello\"");
    assert!(ok, "{err:?}");
    assert!(f.agent.mcp_prompts.lock().unwrap().is_empty());
}

#[test]
fn a_date_with_a_time_is_not_masked() {
    let _why = br_testwhy::why!("M3 (0.8.0): the digits of a date and the hour after it counted as one long number, so '2026-12-24 10:11:12' became '[redacted]:11:12'");
    use br_core::BasicTextRedactor as R;
    for text in ["2026-12-24 10:11:12", "at 24.12.2026 9:05, ok"] {
        assert_eq!(text, R::mask(text));
    }
    for text in ["2026-12-24 1011", "555 010 4477 10:11", "2026-12-24 10 555:1"] {
        assert!(R::mask(text).contains("[redacted]"), "{text}");
    }
}

#[test]
fn resume_capture_says_when_another_pause_stays() {
    let _why = br_testwhy::why!("r5 6 (0.8.0): resume_capture answered paused: false although the user's own pause stays on; the answer comes from the real state");
    let f = PortFixture::new();
    f.set_settings(json!({"mcp": {"tools": {"resume_capture": true}}}));
    let mut mcp = PortFixture::mcp();
    let mut resume = || f.call(&mut mcp, "tool resume_capture {}").1.unwrap();
    assert_eq!(json!({ "paused": false }), resume());
    {
        let mut st = f.agent.status.lock().unwrap();
        (st.paused, st.user_paused) = (true, true);
    }
    assert_eq!(json!({ "paused": true, "note": CommandProcessor::NOTE_PAUSE_STAYS }), resume());
}
