// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Port of McpTests.cs.

use std::time::Duration;

use br_conformance::agent::{McpProcessClient, TempDir, process::NamedMutex};
use br_conformance::agent_harness;
use br_contracts::mcp_tools::MCP_TOOLS;
use br_contracts::{AgentStatus, InstallLayout, PipeNames, SearchResponse};
use serde_json::{Value, json};

fn tool_names(tools_resp: &Value) -> Vec<String> {
    tools_resp["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|t| t["name"].as_str().expect("tool name").to_string())
        .collect()
}

/// 0.4.2 grew the MCP catalog (`br_contracts::mcp_tools::MCP_TOOLS`): `tools/list` names every
/// tool that is on, by default the `default_on` ones; the C# suite's three tools still lead the list.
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

#[test]
fn mcp_lists_tools_and_reports_disabled_when_mcp_is_off() {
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
    let Some(h) = agent_harness!(|s| s.mcp.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    h.wait_for_worker_warm("ui", Duration::from_secs(15));

    let mut mcp = h.start_mcp();
    mcp.initialize("2025-11-25");

    // was: Mcp_answers_recall_status_and_search_on_empty_store
    let status = call_tool(&mut mcp, "recall_status", json!({}));
    let result = &status["result"];
    assert_eq!(result["isError"].as_bool(), Some(false), "{status}");
    let st: AgentStatus = serde_json::from_str(first_text(result)).expect("status JSON");
    assert!(!st.locked);
    assert_eq!(st.store.rows, 0);

    let search = call_tool(&mut mcp, "search_history", json!({"q": "quarterly", "limit": 5}));
    let result = &search["result"];
    assert_eq!(result["isError"].as_bool(), Some(false), "{search}");
    let resp: SearchResponse = serde_json::from_str(first_text(result)).expect("search JSON");
    assert_eq!(resp.count, 0);
    assert!(!resp.truncated);
    assert!(resp.results.is_empty());

    // was: Mcp_search_respects_locked_gate
    h.set_unlock_password("ui", None);
    assert!(h.ui().request("ui", "lock").ok);

    let locked = call_tool(&mut mcp, "search_history", json!({"q": "quarterly"}));
    let result = &locked["result"];
    assert_eq!(result["isError"].as_bool(), Some(true), "{locked}");
    assert_eq!(first_text(result), "Store is locked.");
}

#[test]
fn mcp_relay_restarts_server_after_setup_mutex_and_answers_pending_request() {
    let Some(h) = agent_harness!(|s| s.mcp.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);

    let relay_dir = TempDir::new("mcp-relay");
    let relay_exe = relay_dir.0.join(InstallLayout::MCP_EXE);
    std::fs::copy(h.install().mcp_exe(), &relay_exe).expect("copy relay exe");
    let install_dir = h.install().install_dir.to_string_lossy().into_owned();
    // The relay client drops (and exits) before its folder.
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
            // Existence is the signal (an install runs).
            let setup_mutex = NamedMutex::create(&setup_mutex_name);
            assert!(setup_mutex.created_new);
            mcp.send_request("tools/call", Some(json!({"name": "recall_status", "arguments": {}})));
            // Server exits with 75 when it observes the setup mutex; relay holds the request until the mutex closes.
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
