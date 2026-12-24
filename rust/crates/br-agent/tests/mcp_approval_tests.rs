// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP client identity walk on real processes, and the approval prompt text.

use br_agent::host::mcp_approval::{
    FluentPromptUi, McpIdentity, McpPrompter, PROMPT_FOOTER, PROMPT_TIMEOUT_MS, ProcFact,
    answer_from_id, answer_id, answer_label, fluent_request_json, prompt_content, prompt_text,
    pinned_script, pinned_script_key, reply_from_line, script_host_key, script_of, split_command_line, verified_parent_of, walk_to_client,
};
use br_contracts::mcp_tools::{McpApproval, mcp_tool};
use br_core::ipc::mcp_gate::{
    KeepCheck, McpApprovalAnswer, McpApprovalRequest, McpClientCheck, McpClientInfo,
};

#[test]
fn prompt_buttons_and_content_match_the_in_app_dialogs() {
    let _why = br_testwhy::why!("V27 (4a30d72): MCP approval prompt used mismatched button labels and layout; buttons and request-first text must match in-app dialogs");
    assert_eq!("Allow once", answer_label(McpApprovalAnswer::Once));
    assert_eq!(
        "Always allow",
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

#[test]
fn fluent_prompt_request_and_answers_v27() {
    let _why = br_testwhy::why!("documented: --approval-prompt stdin JSON wire format and stdout answer-id whitelist accept only offered choices (920d008, agents.md 2.1)");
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
        via_cli: false,
        keep: KeepCheck::Hello,
        pass_wait: None,
    };
    let v: serde_json::Value =
        serde_json::from_str(&fluent_request_json(&req, "system", "mauve", "de")).unwrap();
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
    assert_eq!(v["answers"][1]["label"], "Always allow");

    let offered = req.answers();
    assert_eq!(Some(McpApprovalAnswer::Always), answer_from_id("always\r\n", &offered));
    assert_eq!(Some(McpApprovalAnswer::Deny), answer_from_id("deny", &offered));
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

#[test]
fn fluent_prompt_without_ui_exe_keeps_the_abandoned_rule_v27() {
    let _why = br_testwhy::why!("documented: MCP approval prompt must fail closed as Deny when abandoned or UI exe is missing (920d008, a5040fc, agents.md 2.1, 3.2)");
    let def = mcp_tool("search_history").unwrap();
    let req = McpApprovalRequest {
        tool: def.name,
        action: def.action,
        approval: McpApproval::Ask,
        client: McpClientInfo::unknown(),
        detail: None,
        via_cli: false,
        keep: KeepCheck::Hello,
        pass_wait: None,
    };
    let dir = std::path::Path::new(r"C:\nowhere-betterrecall-v27");
    let answer = McpPrompter::default().ask(
        &req,
        &|| true,
        Some(FluentPromptUi {
            install_dir: dir,
            theme: "",
            accent: "",
            language: "",
        }),
    );
    assert_eq!(McpApprovalAnswer::Deny, answer.answer);
}

#[test]
fn hello_owner_is_the_ui_window_only_while_it_is_the_uis() {
    let _why = br_testwhy::why!("f86b074: Windows Hello opened behind BetterRecall windows; hello-owner HWND must be used only while it belongs to the verified UI client PID");
    use br_agent::host::agent_host::pick_hello_owner;
    let own = 7;
    assert_eq!(42, pick_hello_owner(Some((42, 900)), |_| Some(900), own));
    assert_eq!(own, pick_hello_owner(Some((42, 900)), |_| Some(901), own));
    assert_eq!(own, pick_hello_owner(Some((42, 900)), |_| None, own));
    assert_eq!(own, pick_hello_owner(None, |_| Some(900), own));
    assert_eq!(own, pick_hello_owner(Some((42, 0)), |_| Some(0), own));
}

#[test]
fn walk_reaches_this_process_parent_and_rejects_dead_pids() {
    let _why = br_testwhy::why!("documented: McpIdentity::resolve walks parent processes and returns unknown for dead or invalid PIDs (1b0d2c9, agents.md 3.2)");
    let id = McpIdentity::new(std::path::PathBuf::from(r"C:\nowhere\betterrecall-mcp.exe"));
    let me = std::process::id() as i32;
    let info = id.resolve(me);
    assert!(!info.display.is_empty());
    assert!(info.display.contains('('), "{info:?}");
    assert_eq!(info, id.resolve(me));

    assert_eq!(McpClientInfo::unknown(), id.resolve(-5));
    assert_eq!(McpClientInfo::unknown(), id.resolve(0x7fff_fff0));
}

#[test]
fn prompt_names_the_verified_program_first_and_the_claim_second() {
    let _why = br_testwhy::why!("documented: MCP prompt shows checked program identity first, labels handshake claim as unverified, and warns on screenshots/AskEveryCall (agents.md 3.2)");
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
        via_cli: false,
        keep: KeepCheck::Hello,
        pass_wait: None,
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
        via_cli: false,
        keep: KeepCheck::Hello,
        pass_wait: None,
    };
    let (main, body) = prompt_text(&req);
    assert_eq!("An unknown program wants to pause capture", main);
    assert!(body.contains("could not check this program"));
    assert!(body.contains("asks every time"));
}

fn body_for(client: McpClientInfo) -> String {
    let def = mcp_tool("search_history").unwrap();
    prompt_text(&McpApprovalRequest {
        tool: def.name,
        action: def.action,
        approval: McpApproval::Ask,
        client,
        detail: None,
        via_cli: false,
        keep: KeepCheck::Hello,
        pass_wait: None,
    })
    .1
}

#[test]
fn prompt_text_follows_the_check_result() {
    let _why = br_testwhy::why!("97d0742: MCP prompt copy must match the real Signed/Unsigned/RelayCopy/ScriptHost check result without falsely claiming verification");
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

#[test]
fn script_hosts_get_one_identity_per_script() {
    let _why = br_testwhy::why!("PRIVACY / M10 (4d5670f): script hosts must be keyed by host path plus specific script/module/inline code, and rejected when no script is present");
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
    assert_eq!(None, script_of("node.exe", &args("node.exe")));
    assert_eq!(None, script_of("cmd.exe", &args("cmd.exe")));
    assert_eq!(None, script_of("wsl.exe", &args("wsl.exe -e x")));
}

#[test]
fn script_of_reads_the_script_python_and_node_really_run() {
    let _why = br_testwhy::why!("s17 verified 2026-12-21: '-x evil.py pinned.py' was keyed as pinned.py (-x/-q treated as value flags) and 'node evil.js -e x' as inline x; parsing now follows the real argv order");
    assert_eq!(
        Some(r"c:\evil.py".to_string()),
        script_of("python.exe", &args(r"python.exe -x C:\evil.py C:\pinned.py"))
    );
    assert_eq!(
        Some(r"c:\evil.py".to_string()),
        script_of("python.exe", &args(r"python.exe -q C:\evil.py -c x"))
    );
    assert_eq!(
        Some(r"c:\s\a.py".to_string()),
        script_of("python.exe", &args(r"python.exe -W ignore -Xutf8 -uB C:\s\a.py"))
    );
    assert_eq!(None, script_of("python.exe", &args(r"python.exe -Z C:\s\a.py")));
    assert_eq!(
        Some(r"c:\evil.js".to_string()),
        script_of("node.exe", &args(r"node.exe C:\evil.js -e x"))
    );
}

fn fact(parent: u32, image: &str, created: u64) -> ProcFact {
    ProcFact {
        parent,
        exe: image.rsplit('\\').next().unwrap().to_string(),
        image: image.to_string(),
        created,
    }
}

#[test]
fn parent_pid_reuse_and_mismatch_are_rejected() {
    let _why = br_testwhy::why!("PRIVACY / M10 (4d5670f): parent process chain must check creation time <= child and matching image so PID reuse cannot spoof an approved MCP client");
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

    let reused = chain(250, "Claude.exe");
    assert_eq!(
        None,
        walk_to_client(30, relay, &|pid| reused.get(&pid).cloned())
    );

    let swapped = chain(100, "notepad.exe");
    assert_eq!(
        None,
        walk_to_client(30, relay, &|pid| swapped.get(&pid).cloned())
    );

    let mut gone = chain(100, "Claude.exe");
    gone.remove(&10);
    assert_eq!(
        None,
        verified_parent_of(20, 200, &|pid| gone.get(&pid).cloned())
    );
}

#[test]
fn unknown_clients_get_per_request_prompts_only() {
    let _why = br_testwhy::why!("PRIVACY / M10 (4d5670f): unknown clients and keyless script hosts must only get Allow once and Don't allow, never standing or 15-min grants");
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
            via_cli: false,
            keep: KeepCheck::Hello,
            pass_wait: None,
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
        via_cli: false,
        keep: KeepCheck::Hello,
        pass_wait: None,
    };
    assert!(!req.answers().contains(&McpApprovalAnswer::For15Minutes));
}

fn read_request(key: Option<&str>, keep: KeepCheck, via_cli: bool) -> McpApprovalRequest {
    McpApprovalRequest {
        tool: "read_history",
        action: "read your history",
        approval: McpApproval::AskRead,
        client: McpClientInfo {
            key: key.map(str::to_string),
            display: r"Tool (C:\t\tool.exe, signed by X)".into(),
            claim: None,
            check: McpClientCheck::Signed,
        },
        detail: None,
        via_cli,
        keep,
        pass_wait: None,
    }
}

#[test]
fn the_read_question_says_what_is_allowed_and_how_always_is_checked() {
    let _why = br_testwhy::why!("0.8.0 D-26, L8: the question before a program reads the history names what it can read and the command line; Always is offered only with a check, and an unidentified program never gets it");
    let json = |r: &McpApprovalRequest| -> serde_json::Value {
        serde_json::from_str(&fluent_request_json(r, "", "", "en")).unwrap()
    };
    let ids = |v: &serde_json::Value| -> Vec<String> {
        v["answers"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap().to_string()).collect()
    };
    let known = read_request(Some("signer:X|tool.exe"), KeepCheck::Password, true);
    let (main, body) = prompt_text(&known);
    assert_eq!("Tool wants to read your history", main);
    assert!(body.contains("search and read everything") && body.contains("command line"), "{body}");
    let v = json(&known);
    assert_eq!((vec!["15min", "always", "deny"], "password"), (ids(&v).iter().map(String::as_str).collect(), v["keepNeeds"].as_str().unwrap()));
    assert_eq!("hello", json(&read_request(Some("k"), KeepCheck::Hello, false))["keepNeeds"]);
    for r in [read_request(None, KeepCheck::Hello, false), read_request(Some("k"), KeepCheck::No, false)] {
        let v = json(&r);
        assert_eq!(vec!["15min", "deny"], ids(&v));
        assert!(v["keepNeeds"].is_null());
    }
    let (_, body) = prompt_text(&read_request(None, KeepCheck::Hello, false));
    assert!(body.contains("ends when the program closes") && !body.contains("command line"), "{body}");
}

#[test]
fn the_password_comes_only_with_always() {
    let _why = br_testwhy::why!("0.8.0 L8: the window sends the unlock password behind Always allow; nothing else may carry one, and spaces belong to it");
    let offered = read_request(Some("k"), KeepCheck::Password, false).answers();
    let r = reply_from_line("always  my pass \r\n", &offered).unwrap();
    assert_eq!((McpApprovalAnswer::Always, " my pass "), (r.answer, r.password.unwrap().as_str()));
    let r = reply_from_line("15min\r\n", &offered).unwrap();
    assert!(r.answer == McpApprovalAnswer::For15Minutes && r.password.is_none());
    for line in ["15min secret", "deny x", "once", "alwaysx", ""] {
        assert!(reply_from_line(line, &offered).is_none(), "{line}");
    }
    let unknown = read_request(None, KeepCheck::Password, false).answers();
    assert!(reply_from_line("always secret", &unknown).is_none());
}

#[test]
fn a_program_behind_the_command_line_is_named_itself() {
    let _why = br_testwhy::why!("0.8.0 bypass design 3: an approval for betterrecall.exe opened the history to every program that starts it; the caller is the program that started it, and a copy of the command line gets no lasting key");
    use br_agent::host::mcp_approval::describe_caller;
    let base = std::env::var_os("BR_TEST_TMP")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("cli-parent-{}", std::process::id()));
    let install = base.join("app");
    let own = install.join(br_contracts::InstallLayout::CLI_EXE);
    let copy = base.join("elsewhere").join("betterrecall.exe");
    let ping = std::path::Path::new(&std::env::var("SystemRoot").unwrap()).join(r"System32\PING.EXE");
    let me = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    let run = |exe: &std::path::Path| {
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::copy(&ping, exe).unwrap();
        let mut child = std::process::Command::new(exe)
            .args(["-n", "20", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let created = br_agent::native::get_process_image_path_and_creation(child.id()).unwrap().1;
        let who = describe_caller(child.id() as i32, created, "", &install);
        let reused = describe_caller(child.id() as i32, created.map(|c| c + 1), "", &install);
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(br_core::ipc::gate_callers::OutsideCaller::unknown(), reused, "another process with this id");
        who
    };
    let through = run(&own);
    assert!(through.via_cli);
    assert!(through.image.eq_ignore_ascii_case(&me), "{}", through.image);
    assert!(through.info.key.as_deref().is_some_and(|k| !k.contains("betterrecall.exe")), "{:?}", through.info);
    let copied = run(&copy);
    assert!(!copied.via_cli && copied.info.key.is_none() && copied.image.is_empty());
    assert_eq!(McpClientCheck::RelayCopy, copied.info.check);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn only_a_script_that_is_all_that_runs_gets_a_lasting_key() {
    let _why = br_testwhy::why!("PRIVACY / N13 (45948a8) and 0.8.0 bypass review 2: 'node -r evil.js app.js' got the lasting key of 'node app.js', and 'cmd /c name' one key per command text; review 2b: 'python -i' and 'powershell -NoExit' read more code from standard input after the script; only a script file with switches known to load no other code gets one");
    let key = |host: &str, line: &str| pinned_script(host, &args(line));
    for (host, line) in [
        ("node.exe", r"node C:\M\App.js --port 1 -r x"),
        ("node.exe", r"node --no-warnings --max-old-space-size=4096 C:\m\app.js"),
        ("python3.12.exe", r"python -u -X utf8 -Wignore C:\m\app.js -m x"),
        ("py.exe", r"py -3.12 C:\m\app.js"),
        ("powershell.exe", r"powershell -NoProfile -ExecutionPolicy Bypass -File C:\m\app.js"),
        ("pwsh.exe", r"pwsh -nop C:\m\app.js"),
        ("cscript.exe", r"cscript //nologo C:\m\app.js"),
    ] {
        assert_eq!(Some(r"c:\m\app.js"), key(host, line).as_deref(), "{line}");
    }
    for switch in [
        "-r C:\\e.js", "--require C:\\e.js", "--require=C:\\e.js", "--import C:\\e.js", "--import=C:\\e.js",
        "--loader C:\\e.js", "--loader=C:\\e.js", "--experimental-loader C:\\e.js", "--experimental-loader=C:\\e.js",
        "--env-file=C:\\e", "--inspect", "--some-later-switch", "-e x", "--eval=x", "-p x", "--print x",
    ] {
        assert_eq!(None, key("node.exe", &format!(r"node {switch} C:\m\app.js")), "{switch}");
    }
    for (host, line) in [
        ("python.exe", r"python -i C:\m\app.py"),
        ("python.exe", r"python -ui C:\m\app.py"),
        ("python.exe", r"python -x C:\m\app.py"),
        ("powershell.exe", r"powershell -NoProfile -NoExit -File C:\m\app.ps1"),
        ("powershell.exe", r"powershell -InputFormat XML -File C:\m\app.ps1"),
        ("pwsh.exe", r"pwsh -noexit C:\m\app.ps1"),
        ("node.exe", r"node -i C:\m\app.js"),
        ("node.exe", r"node --preserve-symlinks-main C:\m\app.js"),
        ("node.exe", r"node app.js"),
        ("node.exe", r"node run C:\m\app.js"),
        ("python.exe", r"python -m C:\m\app.py"),
        ("python.exe", r"python -um x C:\m\app.py"),
        ("python.exe", r"python -c C:\m\app.py"),
        ("python.exe", r"python -X pycache_prefix=C:\e C:\m\app.py"),
        ("python.exe", r"python -W error::evil.Name C:\m\app.py"),
        ("python.exe", r"python - C:\m\app.py"),
        ("powershell.exe", r"powershell C:\m\app.ps1"),
        ("powershell.exe", r"powershell -Command C:\m\app.ps1"),
        ("pwsh.exe", r"pwsh -c C:\m\app.ps1"),
        ("pwsh.exe", r"pwsh -EncodedCommand C:\m\app.ps1"),
        ("pwsh.exe", r"pwsh -SettingsFile C:\e.json -File C:\m\app.ps1"),
        ("cmd.exe", r"cmd /c C:\m\app.cmd"),
        ("cmd.exe", r"cmd /c myclient"),
        ("bun.exe", r"bun run C:\m\app.ts"),
        ("deno.exe", r"deno run C:\m\app.ts"),
        ("uv.exe", r"uv run C:\m\app.py"),
        ("cscript.exe", r"cscript C:\m\app.js //E:other"),
        ("wsl.exe", r"wsl C:\m\app.js"),
    ] {
        assert_eq!(None, key(host, line), "{line}");
    }
}

#[test]
fn a_changed_script_loses_its_lasting_key() {
    let _why = br_testwhy::why!("0.8.0 bypass review 2: the lasting MCP key of a script named only its path, so another script put in its place kept the approval; the content is part of the key");
    let dir = std::path::PathBuf::from(std::env::var("BR_TEST_TMP").unwrap_or_else(|_| std::env::temp_dir().display().to_string()))
        .join(format!("pinned-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("app.js");
    let host = std::path::Path::new(r"C:\node\node.exe");
    let key = || pinned_script_key(host, "signer:Test|node.exe", &script.display().to_string());
    assert_eq!(None, key(), "no file, no key");
    std::fs::write(&script, "one").unwrap();
    let one = key();
    assert!(one.is_some() && one == key());
    std::fs::write(&script, "two").unwrap();
    assert!(key().is_some() && one != key());
    let other = |host_key: &str| pinned_script_key(host, host_key, &script.display().to_string());
    assert!(other("sha256:1").is_some() && other("sha256:1") != other("sha256:2"), "the host counts too");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(windows)]
#[test]
fn running_script_hosts_are_told_apart() {
    let _why = br_testwhy::why!("0.8.0 bypass review 2: a real cmd /c client had a lasting MCP key that a client in another folder shared");
    use br_agent::host::mcp_approval::{McpIdentity, describe_caller};
    use br_agent::native::{get_process_image_path_and_creation, process_parents};
    let mut c = std::process::Command::new(r"C:\Windows\System32\cmd.exe")
        .args(["/c", "ping -n 20 127.0.0.1 >nul"])
        .stdin(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let find = || process_parents().into_iter().find(|(_, (p, e))| *p == c.id() && e.eq_ignore_ascii_case("ping.exe"));
    let started = std::time::Instant::now();
    let mut child = find();
    while child.is_none() && started.elapsed().as_secs() < 10 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        child = find();
    }
    let child = child.map(|(pid, _)| pid);
    let mcp = child.map(|pid| McpIdentity::new(r"C:\nowhere\betterrecall-mcp.exe".into()).resolve(pid as i32));
    let own = get_process_image_path_and_creation(c.id())
        .map(|(image, created)| describe_caller(c.id() as i32, created, &image, std::path::Path::new(r"C:\nowhere")));
    let _ = std::process::Command::new("taskkill").args(["/F", "/T", "/PID", &c.id().to_string()]).output();
    let _ = c.wait();
    let mcp = mcp.expect("ping runs under cmd");
    assert!(mcp.display.contains("cmd"), "{}", mcp.display);
    assert_eq!(None, mcp.key);
    assert_eq!(None, own.unwrap().info.key);
}

#[test]
fn a_changed_script_host_loses_the_lasting_key() {
    let _why = br_testwhy::why!("0.8.0 bypass review 2b: the key of a script named only the path of its host, so a changed node.exe kept the approval; the signer or content of the host is part of the key");
    use br_agent::host::mcp_approval::describe_caller;
    use br_agent::native::get_process_image_path_and_creation;
    use std::os::windows::process::CommandExt;
    let dir = std::path::PathBuf::from(std::env::var("BR_TEST_TMP").unwrap_or_else(|_| std::env::temp_dir().display().to_string()))
        .join(format!("host-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (host, script) = (dir.join("node.exe"), dir.join("app.js"));
    std::fs::write(&script, "x").unwrap();
    std::fs::copy(std::env::current_exe().unwrap(), &host).unwrap();
    let key = || {
        let mut c = std::process::Command::new(&host)
            .args([&script])
            .creation_flags(windows::Win32::System::Threading::CREATE_SUSPENDED.0)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let who = get_process_image_path_and_creation(c.id())
            .map(|(image, created)| describe_caller(c.id() as i32, created, &image, std::path::Path::new(r"C:\nowhere")));
        let _ = c.kill();
        let _ = c.wait();
        who.expect("runs").info.key
    };
    let first = key();
    assert!(first.is_some());
    assert_eq!(first, key());
    let mut bytes = std::fs::read(&host).unwrap();
    bytes.extend_from_slice(b"changed");
    std::fs::write(&host, bytes).unwrap();
    let changed = key();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(changed.is_some() && first != changed);
}
