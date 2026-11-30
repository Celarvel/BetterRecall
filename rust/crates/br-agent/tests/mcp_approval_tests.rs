// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! MCP client identity walk on real processes, and the approval prompt text.

use br_agent::host::mcp_approval::{McpIdentity, prompt_text};
use br_contracts::mcp_tools::{McpApproval, mcp_tool};
use br_core::ipc::mcp_gate::{McpApprovalRequest, McpClientInfo};

#[test]
fn walk_reaches_this_process_parent_and_rejects_dead_pids() {
    let id = McpIdentity::new(std::path::PathBuf::from(r"C:\nowhere\betterrecall-mcp.exe"));
    // As "server" use this test process: its parent (cargo or the shell) is the "client".
    let me = std::process::id() as i32;
    let info = id.resolve(me);
    assert!(!info.display.is_empty());
    assert!(info.display.contains('('), "{info:?}");
    // Cached: the same answer again.
    assert_eq!(info, id.resolve(me));

    assert_eq!(McpClientInfo::unknown(), id.resolve(-5));
    assert_eq!(McpClientInfo::unknown(), id.resolve(0x7fff_fff0));
}

#[test]
fn prompt_names_the_verified_program_first_and_the_claim_second() {
    let def = mcp_tool("get_images").unwrap();
    let req = McpApprovalRequest {
        tool: def.name,
        action: def.action,
        approval: def.approval,
        client: McpClientInfo {
            key: Some("signer:Anthropic, PBC|claude.exe".into()),
            display: r"Claude (C:\Apps\Claude.exe, signed by Anthropic, PBC)".into(),
            claim: Some("Claude Desktop".into()),
        },
        detail: None,
    };
    let (main, body) = prompt_text(&req);
    assert_eq!("Claude wants to get screenshots from your history", main);
    assert!(body.starts_with(r"Program: Claude (C:\Apps\Claude.exe, signed by Anthropic, PBC)"));
    assert!(body.contains("It says it is \"Claude Desktop\""));
    assert!(body.contains("Screenshots can show anything"));

    let pause = mcp_tool("pause_capture").unwrap();
    let req = McpApprovalRequest {
        tool: pause.name,
        action: pause.action,
        approval: McpApproval::AskEveryCall,
        client: McpClientInfo::unknown(),
        detail: None,
    };
    let (main, body) = prompt_text(&req);
    assert_eq!("An unknown program wants to pause capture", main);
    assert!(body.contains("could not verify"));
    assert!(body.contains("even with Bypass Permissions on"));
}
