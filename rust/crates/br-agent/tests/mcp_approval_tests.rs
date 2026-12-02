// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! MCP client identity walk on real processes, and the approval prompt text.

use br_agent::host::mcp_approval::{
    FluentPromptUi, McpIdentity, McpPrompter, PROMPT_FOOTER, PROMPT_TIMEOUT_MS, ProcFact,
    answer_from_id, answer_id, answer_label, fluent_request_json, prompt_content, prompt_text,
    script_host_key, script_of, split_command_line, verified_parent_of, walk_to_client,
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
    assert_eq!(
        "Always allow this program",
        answer_label(McpApprovalAnswer::Always)
    );
    assert_eq!(
        "Allow for 15 minutes",
        answer_label(McpApprovalAnswer::For15Minutes)
    );
    assert_eq!("Don't allow", answer_label(McpApprovalAnswer::Deny));
    assert!(PROMPT_FOOTER.contains("Don't allow"));
    assert_eq!(
        "A wants to b.\n\nProgram: c",
        prompt_content("A wants to b", "Program: c")
    );
}

// Sweep 12 V27: the Fluent prompt gets the same text and only the answers the request offers;
// it answers with one of their ids, and anything else is not an answer.
#[test]
fn fluent_prompt_request_and_answers_v27() {
    let def = mcp_tool("search_history").unwrap();
    let req = McpApprovalRequest {
        tool: def.name,
        action: def.action,
        approval: McpApproval::Ask,
        client: McpClientInfo {
            key: Some("signer:Anthropic, PBC|claude.exe".into()),
            display: r"Claude (C:\Apps\Claude.exe, signed by Anthropic, PBC)".into(),
            claim: None,
            check: McpClientCheck::Signed,
        },
        detail: None,
    };
    let v: serde_json::Value =
        serde_json::from_str(&fluent_request_json(&req, "system", "mauve")).unwrap();
    let (main, body) = prompt_text(&req);
    assert_eq!(v["main"], main.as_str());
    assert_eq!(v["body"], body.as_str());
    assert_eq!(v["footer"], PROMPT_FOOTER);
    assert_eq!(v["timeoutMs"], PROMPT_TIMEOUT_MS as u64);
    assert_eq!(v["theme"], "system");
    assert_eq!(v["accent"], "mauve");
    let ids: Vec<&str> = v["answers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["once", "always", "deny"]);
    assert_eq!(v["answers"][1]["label"], "Always allow this program");

    let offered = req.answers();
    assert_eq!(Some(McpApprovalAnswer::Always), answer_from_id("always\r\n", &offered));
    assert_eq!(Some(McpApprovalAnswer::Deny), answer_from_id("deny", &offered));
    // Not offered for this request, or not an answer at all.
    assert_eq!(None, answer_from_id("15min", &offered));
    assert_eq!(None, answer_from_id("yes", &offered));
    assert_eq!(None, answer_from_id("", &offered));
    for a in [
        McpApprovalAnswer::Once,
        McpApprovalAnswer::Always,
        McpApprovalAnswer::For15Minutes,
        McpApprovalAnswer::Deny,
    ] {
        assert_eq!(Some(a), answer_from_id(answer_id(a), &[a]));
    }
}

// V27: with no UI exe in the install folder, a call that is already void is denied without
// starting anything or showing the task dialog.
#[test]
fn fluent_prompt_without_ui_exe_keeps_the_abandoned_rule_v27() {
    let def = mcp_tool("search_history").unwrap();
    let req = McpApprovalRequest {
        tool: def.name,
        action: def.action,
        approval: McpApproval::Ask,
        client: McpClientInfo::unknown(),
        detail: None,
    };
    let dir = std::path::Path::new(r"C:\nowhere-betterrecall-v27");
    let answer = McpPrompter::default().ask(
        &req,
        &|| true,
        Some(FluentPromptUi {
            install_dir: dir,
            theme: "",
            accent: "",
        }),
    );
    assert_eq!(McpApprovalAnswer::Deny, answer);
}

// 0.4.4: Windows Hello opens above the UI window that reported itself, only while that window
// still belongs to the UI's process; otherwise the agent's own window owns it.
#[test]
fn hello_owner_is_the_ui_window_only_while_it_is_the_uis() {
    use br_agent::host::agent_host::pick_hello_owner;
    let own = 7;
    assert_eq!(42, pick_hello_owner(Some((42, 900)), |_| Some(900), own));
    // The handle now belongs to another process (closed and reused), or is gone or hidden.
    assert_eq!(own, pick_hello_owner(Some((42, 900)), |_| Some(901), own));
    assert_eq!(own, pick_hello_owner(Some((42, 900)), |_| None, own));
    // Nothing reported, or no client process.
    assert_eq!(own, pick_hello_owner(None, |_| Some(900), own));
    assert_eq!(own, pick_hello_owner(Some((42, 0)), |_| Some(0), own));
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

fn args(line: &str) -> Vec<String> {
    split_command_line(line)
}

// Sweep 10 M10: one identity per script under a shared interpreter.
#[test]
fn script_hosts_get_one_identity_per_script() {
    let node = r"C:\Program Files\nodejs\node.exe";
    let a = script_of(
        "node.exe",
        &args(r#""C:\Program Files\nodejs\node.exe" C:\mcp\a.js --port 1"#),
    );
    let b = script_of("node.exe", &args(r#"node.exe --require x C:\mcp\b.js"#));
    assert_eq!(Some(r"c:\mcp\a.js".to_string()), a);
    assert_eq!(Some(r"c:\mcp\b.js".to_string()), b);
    let host = std::path::Path::new(node);
    assert_ne!(
        script_host_key(host, a.as_deref().unwrap()),
        script_host_key(host, b.as_deref().unwrap())
    );
    // The same script under another interpreter copy is another identity too.
    assert_ne!(
        script_host_key(host, "c:\\mcp\\a.js"),
        script_host_key(std::path::Path::new(r"D:\node\node.exe"), "c:\\mcp\\a.js")
    );
    assert_eq!(
        script_host_key(host, "c:\\mcp\\a.js"),
        script_host_key(std::path::Path::new(&node.to_uppercase()), "c:\\mcp\\a.js")
    );

    assert_eq!(
        Some("module:mcp_server".to_string()),
        script_of("python.exe", &args("python.exe -u -m mcp_server --stdio"))
    );
    assert_eq!(
        Some(r"c:\s\server.py".to_string()),
        script_of(
            "python3.12.exe",
            &args(r"python3.12.exe -X utf8 C:\s\server.py")
        )
    );
    assert_eq!(
        Some("cmd:npx -y @scope/server".to_string()),
        script_of("cmd.exe", &args("cmd.exe /c npx -y @scope/server"))
    );
    assert_eq!(
        Some(r"c:\t\a.ps1".to_string()),
        script_of("pwsh.exe", &args(r"pwsh.exe -NoProfile -File C:\t\a.ps1"))
    );
    assert_eq!(
        Some("server.ts".to_string()),
        script_of("bun.exe", &args("bun.exe run server.ts"))
    );
    let inline_a = script_of("node.exe", &args(r#"node.exe -e "run(1)""#)).unwrap();
    let inline_b = script_of("node.exe", &args(r#"node.exe -e "run(2)""#)).unwrap();
    assert!(inline_a.starts_with("inline:"));
    assert_ne!(inline_a, inline_b);
    // Nothing to tell scripts apart: no identity, so no standing grants.
    assert_eq!(None, script_of("node.exe", &args("node.exe")));
    assert_eq!(None, script_of("cmd.exe", &args("cmd.exe")));
    assert_eq!(None, script_of("wsl.exe", &args("wsl.exe -e x")));
}

fn fact(parent: u32, image: &str, created: u64) -> ProcFact {
    ProcFact {
        parent,
        exe: image.rsplit('\\').next().unwrap().to_string(),
        image: image.to_string(),
        created,
    }
}

// Sweep 10 M10: a parent PID counts only when the parent started before the child and its handle
// shows the program the snapshot named.
#[test]
fn parent_pid_reuse_and_mismatch_are_rejected() {
    use std::collections::HashMap;
    let relay = std::path::Path::new(r"C:\br\app\bin\betterrecall-mcp.exe");
    let chain = |client_created: u64, client_exe: &str| {
        let mut m = HashMap::new();
        m.insert(30, fact(20, r"C:\br\app\bin\BetterRecall.Mcp.exe", 300));
        m.insert(20, fact(10, r"C:\br\app\bin\betterrecall-mcp.exe", 200));
        let mut client = fact(1, r"C:\Apps\Claude.exe", client_created);
        client.exe = client_exe.to_string();
        m.insert(10, client);
        m
    };

    let ok = chain(100, "Claude.exe");
    let found = walk_to_client(30, relay, &|pid| ok.get(&pid).cloned());
    assert_eq!(Some(10), found.as_ref().map(|f| f.0));
    assert_eq!(r"C:\Apps\Claude.exe", found.unwrap().1.image);

    // PID 10 now belongs to a process started after the relay: the old client is gone.
    let reused = chain(250, "Claude.exe");
    assert_eq!(
        None,
        walk_to_client(30, relay, &|pid| reused.get(&pid).cloned())
    );

    // The handle shows another program than the snapshot entry.
    let swapped = chain(100, "notepad.exe");
    assert_eq!(
        None,
        walk_to_client(30, relay, &|pid| swapped.get(&pid).cloned())
    );

    // A parent that cannot be opened is not trusted.
    let mut gone = chain(100, "Claude.exe");
    gone.remove(&10);
    assert_eq!(
        None,
        verified_parent_of(20, 200, &|pid| gone.get(&pid).cloned())
    );
}

// Sweep 10 M10: an unknown or unverified client is asked every time; "Always" and 15 minutes
// are offered only with an identity.
#[test]
fn unknown_clients_get_per_request_prompts_only() {
    for name in ["save_replay", "get_images", "pause_capture"] {
        let def = mcp_tool(name).unwrap();
        let req = McpApprovalRequest {
            tool: def.name,
            action: def.action,
            approval: if def.approval == McpApproval::None {
                McpApproval::Ask
            } else {
                def.approval
            },
            client: McpClientInfo::unknown(),
            detail: None,
        };
        assert_eq!(
            vec![McpApprovalAnswer::Once, McpApprovalAnswer::Deny],
            req.answers(),
            "{name}"
        );
    }
    let host_without_script = McpClientInfo {
        key: None,
        display: "node (C:\\n\\node.exe, signed by X) (a script host)".into(),
        claim: None,
        check: McpClientCheck::ScriptHost,
    };
    let def = mcp_tool("get_images").unwrap();
    let req = McpApprovalRequest {
        tool: def.name,
        action: def.action,
        approval: McpApproval::AskImages,
        client: host_without_script,
        detail: None,
    };
    assert!(!req.answers().contains(&McpApprovalAnswer::For15Minutes));
}
