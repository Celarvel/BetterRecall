// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.2 item 7: MCP/AI settings keys, the per-tool switches, and the fresh-unlock rule for turning
//! Bypass Permissions on.

mod common;

use std::sync::atomic::Ordering;

use br_contracts::bypass::BypassFeature;
use br_contracts::McpSettings;
use br_contracts::mcp_tools::{MCP_TOOLS, McpApproval, mcp_tool};
use common::ports::PortFixture;

#[test]
fn tool_switches_default_from_the_catalog() {
    let _why = br_testwhy::why!("documented: mcp.tools defaults follow the 26-tool catalog (9 default-on; v061 added 5 and v070 added 4 default-off gate_* tools) and every tool that asks belongs to the bypass for AI clients, image tools to their own (agents.md 3.4, 3.10)");
    let mut m = McpSettings::default();
    assert!(m.tool_on("search_history") && m.tool_on("lock"));
    assert!(!m.tool_on("get_images") && !m.tool_on("change_settings"));
    assert!(!m.tool_on("bogus"));
    m.tools.insert("get_images".into(), true);
    m.tools.insert("lock".into(), false);
    assert!(m.tool_on("get_images") && !m.tool_on("lock"));

    for d in MCP_TOOLS {
        let always_asks =
            d.group == "images"
                || matches!(
                    d.name,
                    "pause_capture" | "change_settings" | "gate_set" | "gate_delete" | "gate_run" | "gate_emit"
                );
        assert_eq!(
            always_asks,
            matches!(
                d.approval,
                McpApproval::AskImages | McpApproval::AskEveryCall
            ),
            "{}",
            d.name
        );
        let expected = match d.approval {
            McpApproval::None => None,
            McpApproval::AskImages => Some(BypassFeature::McpImages),
            _ => Some(BypassFeature::Mcp),
        };
        assert_eq!(expected, d.approval.bypass_feature(), "{}", d.name);
        assert_eq!(d.group == "read" && !matches!(d.name, "recall_status" | "wiki"), d.approval == McpApproval::AskRead, "{}", d.name);
    }
    assert_eq!(McpApproval::Ask, mcp_tool("save_replay").unwrap().approval);
}

#[test]
fn unknown_tool_names_are_refused() {
    let _why = br_testwhy::why!("documented: settings validation rejects unknown tool names in mcp.tools while allowing known catalog tool names (agents.md 3.10)");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    f.agent.unlocked.store(true, Ordering::Release);
    let (ok, _, err) = f.call(&mut ui, r#"settings set {"mcp":{"tools":{"bogus":true}}}"#);
    assert!(!ok);
    assert!(err.unwrap().contains("mcp.tools"));
    assert!(f.call(&mut ui, "confirm-presence").0);
    let (ok, _, _) = f.call(
        &mut ui,
        r#"settings set {"mcp":{"tools":{"get_images":true}}}"#,
    );
    assert!(ok);
    assert!(f.current_settings().mcp.tool_on("get_images"));
}
