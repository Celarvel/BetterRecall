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
