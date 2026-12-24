// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Port of McpTests.cs.

use std::time::Duration;

use br_conformance::agent::{AgentHarness, McpProcessClient, TempDir, process::NamedMutex};
use br_conformance::agent_harness;
use br_contracts::mcp_tools::MCP_TOOLS;
use br_contracts::{AgentStatus, InstallLayout, PipeNames, SearchResponse};
use br_core::CommandProcessor;
use serde_json::{Value, json};

fn tool_names(tools_resp: &Value) -> Vec<String> {
    tools_resp["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|t| t["name"].as_str().expect("tool name").to_string())
        .collect()
}

fn assert_default_tools(names: &[String]) {
    let mut got: Vec<&str> = names.iter().map(String::as_str).collect();
    assert_eq!(got[..3.min(got.len())], ["search_history", "get_capture", "recall_status"], "{names:?}");
    let mut want: Vec<&str> = MCP_TOOLS.iter().filter(|d| d.default_on).map(|d| d.name).collect();
    got.sort_unstable();
    want.sort_unstable();
    assert_eq!(got, want);
}

fn first_text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().expect("content[0].text")
}

fn call_tool(mcp: &mut McpProcessClient, name: &str, args: Value) -> Value {
    mcp.request("tools/call", Some(json!({"name": name, "arguments": args})))
}

fn call_tool_and_allow(h: &AgentHarness, mcp: &mut McpProcessClient, name: &str, args: Value) -> Value {
    mcp.send_request("tools/call", Some(json!({"name": name, "arguments": args})));
    h.wait_for_read_question("ui", true);
    let early = mcp.recv_reply(Duration::from_millis(500));
    assert!(early.is_none(), "no answer before the user allows it: {early:?}");
    h.allow_waiting_reader("ui", true);
    mcp.recv_reply(Duration::from_secs(20)).expect("answer once the user allowed it")
}

#[test]
fn mcp_lists_tools_and_reports_disabled_when_mcp_is_off() {
    let _why = br_testwhy::why!("documented: MCP server lists the 9 default-on tools and reports mcp.enabled disabled error when MCP is off (agents.md 2.2, 3.8)");
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui", None);

    let mut mcp = h.start_mcp();
    let init = mcp.initialize("2025-11-25");
    let init_result = &init["result"];
    assert_eq!(init_result["protocolVersion"].as_str(), Some("2025-11-25"));
    assert_eq!(init_result["serverInfo"]["name"].as_str(), Some("betterrecall"));

    let names = tool_names(&mcp.request("tools/list", None));
    assert_default_tools(&names);

    let status = call_tool(&mut mcp, "recall_status", json!({}));
    let result = &status["result"];
    assert_eq!(result["isError"].as_bool(), Some(true));
    assert_eq!(
        first_text(result),
        "BetterRecall not running, or MCP is off (setting mcp.enabled)."
    );
}

#[test]
fn mcp_answers_status_and_search_and_respects_locked_gate() {
    let _why = br_testwhy::why!("documented: MCP server answers recall_status and search_history while unlocked and returns Store is locked. after lock (agents.md 2.2, 3.8)");
    let Some(h) = agent_harness!(|s| s.mcp.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    h.wait_for_worker_warm("ui", Duration::from_secs(15));

    let mut mcp = h.start_mcp();
    mcp.initialize("2025-11-25");

    let status = call_tool(&mut mcp, "recall_status", json!({}));
    let result = &status["result"];
    assert_eq!(result["isError"].as_bool(), Some(false), "{status}");
    let st: AgentStatus = serde_json::from_str(first_text(result)).expect("status JSON");
    assert!(!st.locked);
    assert_eq!(st.store.rows, 0);

    h.set_unlock_password("ui", None);
    let search = call_tool_and_allow(&h, &mut mcp, "search_history", json!({"q": "quarterly", "limit": 5}));
    let result = &search["result"];
    assert_eq!(result["isError"].as_bool(), Some(false), "{search}");
    let resp: SearchResponse = serde_json::from_str(first_text(result)).expect("search JSON");
    assert_eq!(resp.count, 0);
    assert!(!resp.truncated);
    assert!(resp.results.is_empty());

    assert!(h.ui().request("ui", "lock").ok);

    let locked = call_tool(&mut mcp, "search_history", json!({"q": "quarterly"}));
    let result = &locked["result"];
    assert_eq!(result["isError"].as_bool(), Some(true), "{locked}");
    assert_eq!(first_text(result), "Store is locked.");
}

#[test]
fn mcp_relay_restarts_server_after_setup_mutex_and_answers_pending_request() {
    let _why = br_testwhy::why!("documented: MCP relay waits while the scoped setup mutex is held, restarts the server on exit 75, and answers pending calls (agents.md 2.1, 3.8)");
    let Some(h) = agent_harness!(|s| s.mcp.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);

    let relay_dir = TempDir::new("mcp-relay");
    let relay_exe = relay_dir.0.join(InstallLayout::MCP_EXE);
    std::fs::copy(h.install().mcp_exe(), &relay_exe).expect("copy relay exe");
    let install_dir = h.install().install_dir.to_string_lossy().into_owned();
    {
        let mut mcp = McpProcessClient::start(&relay_exe, &h.home, &["--install", &install_dir]);
        let init = mcp.initialize("2025-11-25");
        assert_eq!(init["result"]["serverInfo"]["name"].as_str(), Some("betterrecall"));

        let names = tool_names(&mcp.request("tools/list", None));
        assert_default_tools(&names);

        let before = call_tool(&mut mcp, "recall_status", json!({}));
        assert_eq!(before["result"]["isError"].as_bool(), Some(false), "{before}");

        let setup_mutex_name = PipeNames::scoped(PipeNames::SETUP_MUTEX, &h.home);
        {
            let setup_mutex = NamedMutex::create(&setup_mutex_name);
            assert!(setup_mutex.created_new);
            mcp.send_request("tools/call", Some(json!({"name": "recall_status", "arguments": {}})));
            let early = mcp.recv_reply(Duration::from_millis(800));
            assert!(
                early.is_none(),
                "Relay must wait while the scoped setup mutex is held: {early:?}"
            );
        }

        let after = mcp
            .recv_reply(Duration::from_secs(20))
            .expect("relay answers the pending request after the setup mutex closes");
        let result = &after["result"];
        assert_eq!(result["isError"].as_bool(), Some(false), "{after}");
        let st: AgentStatus = serde_json::from_str(first_text(result)).expect("status JSON");
        assert!(!st.locked);
        assert_eq!(st.store.rows, 0);
    }
}

#[test]
fn mcp_sends_list_changed_when_a_tool_is_switched_off() {
    let _why = br_testwhy::why!("F-9 (3cce723): disabling a tool in mcp.tools must emit notifications/tools/list_changed, omit it from tools/list, and refuse calls");
    let Some(h) = agent_harness!(|s| s.mcp.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);

    let mut mcp = h.start_mcp();
    let init = mcp.initialize("2025-11-25");
    assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"].as_bool(), Some(true), "{init}");
    let before = tool_names(&mcp.request("tools/list", None));
    assert_default_tools(&before);
    assert!(before.iter().any(|n| n == "get_capture"), "{before:?}");

    assert!(
        mcp.wait_notification("notifications/tools/list_changed", Duration::from_secs(6))
            .is_none(),
        "list_changed sent while no tool changed"
    );

    let r = h.ui().request("ui", r#"settings set {"mcp":{"tools":{"get_capture":false}}}"#);
    assert!(r.ok, "{:?}", r.error);

    let note = mcp
        .wait_notification("notifications/tools/list_changed", Duration::from_secs(20))
        .expect("list_changed after mcp.tools changed");
    assert_eq!(note["jsonrpc"].as_str(), Some("2.0"));
    assert!(note.get("id").is_none(), "{note}");

    let after = tool_names(&mcp.request("tools/list", None));
    assert!(!after.iter().any(|n| n == "get_capture"), "{after:?}");
    assert!(after.iter().any(|n| n == "search_history"), "{after:?}");
    let off = call_tool(&mut mcp, "get_capture", json!({"id": "1"}));
    assert_eq!(off["result"]["isError"].as_bool(), Some(true), "{off}");
    assert_eq!(first_text(&off["result"]), "This tool is turned off in BetterRecall.");
}

fn cursor(offset: u32, to: &str, degraded: Option<&str>, q: &str) -> String {
    let hash = CommandProcessor::sha256_hex(&format!("{{\"q\":{},\"to\":{}}}", json!(q), json!(to)));
    let mut data = json!({"o": offset, "t": to, "h": &hash[..32]});
    if let Some(d) = degraded {
        data["d"] = json!(d);
    }
    data.to_string().bytes().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn mcp_search_cursor_is_checked_against_the_query_and_anchor() {
    let _why = br_testwhy::why!("F-9 (3cce723): MCP search_history cursor must reject mismatched query, anchor to, malformed values, or changed degraded state");
    let Some(h) = agent_harness!(|s| s.mcp.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    h.wait_for_worker_warm("ui", Duration::from_secs(15));

    let mut mcp = h.start_mcp();
    mcp.initialize("2025-11-25");
    let to = "2026-12-01T00:00:00Z";

    h.set_unlock_password("ui", None);
    let args = json!({"q": "quarterly", "limit": 2, "to": to});
    let first = call_tool_and_allow(&h, &mut mcp, "search_history", args);
    let result = &first["result"];
    assert_eq!(result["isError"].as_bool(), Some(false), "{first}");
    let page: Value = serde_json::from_str(first_text(result)).expect("search JSON");
    assert_eq!(page["count"].as_i64(), Some(0), "{page}");
    assert!(page.get("nextCursor").is_none(), "{page}");
    let degraded = page["degraded"].as_str().map(str::to_string);

    let good = cursor(2, to, degraded.as_deref(), "quarterly");
    let next = call_tool(&mut mcp, "search_history", json!({"q": "quarterly", "limit": 2, "cursor": good}));
    let result = &next["result"];
    assert_eq!(result["isError"].as_bool(), Some(false), "{next}");
    let page2: Value = serde_json::from_str(first_text(result)).expect("page 2 JSON");
    assert_eq!(page2["count"].as_i64(), Some(0), "{page2}");
    assert!(page2.get("nextCursor").is_none(), "{page2}");

    let same_to = call_tool(&mut mcp, "search_history", json!({"q": "quarterly", "to": to, "cursor": good}));
    assert_eq!(same_to["result"]["isError"].as_bool(), Some(false), "{same_to}");

    let invalid = |v: &Value| {
        let result = &v["result"];
        assert_eq!(result["isError"].as_bool(), Some(true), "{v}");
        assert_eq!(first_text(result), "Invalid cursor.");
    };
    invalid(&call_tool(&mut mcp, "search_history", json!({"q": "budget", "cursor": good})));
    invalid(&call_tool(
        &mut mcp,
        "search_history",
        json!({"q": "quarterly", "to": "2026-11-30T00:00:00Z", "cursor": good}),
    ));
    invalid(&call_tool(&mut mcp, "search_history", json!({"q": "quarterly", "cursor": "zz"})));
    invalid(&call_tool(&mut mcp, "search_history", json!({"q": "quarterly", "cursor": 5})));
    let other_hash = cursor(2, to, degraded.as_deref(), "budget");
    invalid(&call_tool(&mut mcp, "search_history", json!({"q": "quarterly", "cursor": other_hash})));

    let wrong_degraded = if degraded.is_some() { None } else { Some("text-only") };
    let changed = call_tool(
        &mut mcp,
        "search_history",
        json!({"q": "quarterly", "cursor": cursor(2, to, wrong_degraded, "quarterly")}),
    );
    let result = &changed["result"];
    assert_eq!(result["isError"].as_bool(), Some(true), "{changed}");
    assert_eq!(first_text(result), "Search results changed; search again without cursor.");
}
