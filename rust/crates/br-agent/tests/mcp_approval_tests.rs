// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! MCP client identity walk on real processes, and the approval prompt text.

use br_agent::host::mcp_approval::{
    McpIdentity, PROMPT_FOOTER, answer_label, prompt_content, prompt_text,
};
use br_contracts::mcp_tools::{McpApproval, mcp_tool};
use br_core::ipc::mcp_gate::{
    McpApprovalAnswer, McpApprovalRequest, McpClientCheck, McpClientInfo,
};

// Sweep 12 V27: the agent's TaskDialog uses the in-app dialogs' words ("Allow ...", "Don't ...")
// and leads with the request line in plain content (no blue main instruction).
#[test]
fn prompt_buttons_and_content_match_the_in_app_dialogs() {
    assert_eq!("Allow once", answer_label(McpApprovalAnswer::Once));
    assert_eq!("Always allow this program", answer_label(McpApprovalAnswer::Always));
    assert_eq!("Allow for 15 minutes", answer_label(McpApprovalAnswer::For15Minutes));
    assert_eq!("Don't allow", answer_label(McpApprovalAnswer::Deny));
    assert!(PROMPT_FOOTER.contains("Don't allow"));
    assert_eq!(
        "A wants to b.\n\nProgram: c",
        prompt_content("A wants to b", "Program: c")
    );
}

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
            check: McpClientCheck::Signed,
        },
        detail: None,
    };
    let (main, body) = prompt_text(&req);
    assert_eq!("Claude wants to get screenshots from your history", main);
    assert!(body.starts_with(r"Program: Claude (C:\Apps\Claude.exe, signed by Anthropic, PBC)"));
    assert!(body.contains("It calls itself \"Claude Desktop\"."));
    assert!(body.contains("checked the program's signature, not the name"));
    assert!(!body.contains("verified"));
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
    assert!(body.contains("could not check this program"));
    assert!(body.contains("even with Bypass Permissions on"));
}

fn body_for(client: McpClientInfo) -> String {
    let def = mcp_tool("search_history").unwrap();
    prompt_text(&McpApprovalRequest {
        tool: def.name,
        action: def.action,
        approval: McpApproval::Ask,
        client,
        detail: None,
    })
    .1
}

// Sweep 12 V3: the text follows the real check; nothing unsigned or copied is called verified.
#[test]
fn prompt_text_follows_the_check_result() {
    let unsigned = body_for(McpClientInfo {
        key: Some("sha256:00".into()),
        display: r"tool (C:\t\tool.exe, not signed)".into(),
        claim: Some("Tool".into()),
        check: McpClientCheck::Unsigned,
    });
    assert!(unsigned.contains("It calls itself \"Tool\"."));
    assert!(unsigned.contains("not signed, so BetterRecall cannot tell who made it"));

    let big = body_for(McpClientInfo {
        key: None,
        display: r"big (C:\t\big.exe, not signed)".into(),
        claim: None,
        check: McpClientCheck::Unsigned,
    });
    assert!(big.contains("asks every time"));

    let relay = body_for(McpClientInfo {
        key: None,
        display: r"A copy of the BetterRecall MCP relay (C:\x\betterrecall-mcp.exe)".into(),
        claim: Some("Claude Desktop".into()),
        check: McpClientCheck::RelayCopy,
    });
    assert!(relay.contains("outside the BetterRecall folder"));
    assert!(!relay.contains("could not check"));

    let host = body_for(McpClientInfo {
        key: None,
        display: r"node (C:\n\node.exe, signed by X) (a script host)".into(),
        claim: None,
        check: McpClientCheck::ScriptHost,
    });
    assert!(host.contains("runs scripts for other programs"));

    let signed_no_claim = body_for(McpClientInfo {
        key: Some("signer:X|a.exe".into()),
        display: r"a (C:\a.exe, signed by X)".into(),
        claim: None,
        check: McpClientCheck::Signed,
    });
    assert_eq!(r"Program: a (C:\a.exe, signed by X)", signed_no_claim);

    for body in [unsigned, big, relay, host, signed_no_claim] {
        assert!(!body.contains("verif"), "{body}");
    }
}
