// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The question before another program reads the history (0.8.0), on every path that returns history.

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration as Wait, Instant};

use br_contracts::mcp_tools::{MCP_TOOLS, McpApproval};
use br_core::ipc::gate_callers::OutsideCaller;
use br_core::ipc::mcp_gate::{McpApprovalAnswer, McpClientCheck, McpClientInfo};
use br_core::ipc::read_access::{ERR_BLOCKED, ERR_DENIED, ERR_PENDING};
use br_core::{CancelToken, ClientSession, CommandProcessor, PipeKind};
use common::ports::PortFixture;
use serde_json::{Value, json};

const SEARCH: &str = r#"search {"q":"x"}"#;

fn program(key: Option<&str>, process: Option<&str>) -> OutsideCaller {
    OutsideCaller {
        info: McpClientInfo {
            key: key.map(str::to_string),
            display: format!("tool ({})", key.unwrap_or("no key")),
            claim: None,
            check: McpClientCheck::Signed,
        },
        once_key: None,
        image: r"C:\other\tool.exe".to_string(),
        process: process.map(str::to_string),
        via_cli: false,
    }
}

fn fixture() -> PortFixture {
    let f = PortFixture::new();
    f.agent.approve_reads.store(false, Ordering::Release);
    f.set_settings(json!({"ipc": {"enabled": true, "allowControl": true, "allowThumbnails": true, "allowPurge": true}, "mcp": {"enabled": true}}));
    be(&f, Some("signer:Test|tool.exe"));
    f
}

fn be(f: &PortFixture, key: Option<&str>) {
    *f.agent.outside.lock().unwrap() = Some(program(key, Some("process:7:1")));
}

fn answer(f: &PortFixture, a: McpApprovalAnswer) {
    *f.agent.mcp_answer.lock().unwrap() = Some(a);
}

fn prompts(f: &PortFixture) -> usize {
    f.agent.mcp_prompts.lock().unwrap().len()
}

fn state(f: &PortFixture) -> Value {
    f.call(&mut PortFixture::ui(), "read-access").1.unwrap()
}

fn settled(f: &PortFixture, asked: usize) {
    let t = Instant::now();
    while prompts(f) < asked || !state(f)["waiting"].as_array().unwrap().is_empty() {
        assert!(t.elapsed() < Wait::from_secs(10), "no answer: {}", state(f));
        std::thread::sleep(Wait::from_millis(5));
    }
}

fn code(f: &PortFixture, line: &str) -> Option<String> {
    let (ok, data, err) = f.call(&mut PortFixture::pub_sess(), line);
    assert_eq!(ok, err.is_none());
    assert!(ok || data.is_none(), "{line}: {data:?}");
    err
}

fn ask(f: &PortFixture, a: McpApprovalAnswer) -> Option<String> {
    answer(f, a);
    let before = prompts(f);
    assert_eq!(Some(ERR_PENDING), code(f, SEARCH).as_deref());
    settled(f, before + 1);
    code(f, SEARCH)
}

fn paths() -> Vec<String> {
    [
        SEARCH,
        "latest",
        "latest 5",
        "get s_1",
        "thumb s_1",
        "subscribe captures",
        "replay list",
        "pauses 2026-01-01T00:00:00Z 2026-01-02T00:00:00Z",
        "purge app chrome.exe",
        "purge last 1h",
    ]
    .map(str::to_string)
    .to_vec()
}

#[test]
fn every_path_to_the_history_asks_other_programs() {
    let _why = br_testwhy::why!("0.8.0 D-26: any program on the public pipe, the command line or the localhost API could read the whole history without a question; every verb that returns history answers approval_pending until the user decides");
    let f = fixture();
    for (i, line) in paths().iter().enumerate() {
        be(&f, Some(&format!("signer:Test|p{i}.exe")));
        assert_eq!(Some(ERR_PENDING), code(&f, line).as_deref(), "{line}");
        settled(&f, i + 1);
        assert_eq!(Some(ERR_DENIED), code(&f, line).as_deref(), "{line}");
        assert_eq!(i + 1, prompts(&f), "{line}: one question for 10 minutes");
    }
    let asked = prompts(&f);
    be(&f, Some("signer:Test|free.exe"));
    for line in ["ping", "version", "status", "help"] {
        assert_eq!(None, code(&f, line), "{line}");
    }
    assert!(!f.call(&mut PortFixture::pub_sess(), "status").1.unwrap().to_string().contains("bypass"));
    assert_eq!(asked, prompts(&f));
}

#[test]
fn only_the_window_and_own_rules_pass_without_a_question() {
    let _why = br_testwhy::why!("0.8.0 D-26: rules run in the agent's own process and must not ask, but a program whose path only says Recall Gate is no rule");
    let f = fixture();
    assert!(f.call(&mut PortFixture::ui(), SEARCH).0);
    let mut own = ClientSession::new(PipeKind::Public, 1, "Recall Gate: my rule");
    own.set_internal();
    assert!(f.call(&mut own, SEARCH).0);
    assert_eq!(0, prompts(&f));
    let mut fake = ClientSession::new(PipeKind::Public, 1, "Recall Gate: my rule");
    assert_eq!(Some(ERR_PENDING), f.call(&mut fake, SEARCH).2.as_deref());
    settled(&f, 1);
}

#[test]
fn fifteen_minutes_end_early() {
    let _why = br_testwhy::why!("0.8.0 M10: a temporary approval must be listed and end by hand, by the panic key, by a lock and when its way in is turned off");
    let f = fixture();
    let ui = &mut PortFixture::ui();
    type End = fn(&PortFixture);
    let ends: [(&str, End); 4] = [
        ("by hand", |f| {
            let id = state(f)["temporary"][0]["id"].as_str().unwrap().to_string();
            assert!(f.call(&mut PortFixture::ui(), &format!("read-access end {id}")).0);
        }),
        ("panic", |f| {
            let _ = f.p.handle(&mut PortFixture::ui(), "panic", &CancelToken::none());
        }),
        ("lock", |f| assert!(f.call(&mut PortFixture::ui(), "lock").0)),
        ("off", |f| {
            f.set_settings(json!({"ipc": {"enabled": false}}));
            f.set_settings(json!({"ipc": {"enabled": true}}));
        }),
    ];
    for (why, end) in ends {
        assert_eq!(None, ask(&f, McpApprovalAnswer::For15Minutes), "{why}");
        let row = &state(&f)["temporary"][0];
        assert_eq!(15, row["minutesLeft"], "{why}");
        assert_eq!("tool (signer:Test|tool.exe)", row["name"]);
        assert!(f.current_settings().ipc.read_clients.is_empty());
        end(&f);
        f.agent.unlocked.store(true, Ordering::Release);
        assert!(state(&f)["temporary"].as_array().unwrap().is_empty(), "{why}");
        assert_eq!(Some(ERR_PENDING), code(&f, SEARCH).as_deref(), "{why}");
        let t = Instant::now();
        while !state(&f)["waiting"].as_array().unwrap().is_empty() && t.elapsed() < Wait::from_secs(10) {
            std::thread::sleep(Wait::from_millis(5));
        }
        for d in state(&f)["temporary"].as_array().unwrap().iter().chain(state(&f)["denied"].as_array().unwrap()) {
            assert!(f.call(ui, &format!("read-access end {}", d["id"].as_str().unwrap())).0);
        }
    }
}

#[test]
fn always_and_block_are_lasting_and_checked() {
    let _why = br_testwhy::why!("0.8.0 L8: Always allow was saved without Windows Hello or the password; a lasting approval needs one of them, can be removed, and a block wins over everything");
    let f = fixture();
    f.agent.unlock_result.store(false, Ordering::Release);
    answer(&f, McpApprovalAnswer::Always);
    assert_eq!(Some(ERR_PENDING), code(&f, SEARCH).as_deref());
    settled(&f, 1);
    assert!(f.current_settings().ipc.read_clients.is_empty(), "Windows Hello said no");

    f.agent.unlock_result.store(true, Ordering::Release);
    assert_eq!(None, ask(&f, McpApprovalAnswer::Always));
    assert_eq!("signer:Test|tool.exe", f.current_settings().ipc.read_clients[0].key);
    let _ = f.p.handle(&mut PortFixture::ui(), "panic", &CancelToken::none());
    f.agent.unlocked.store(true, Ordering::Release);
    assert_eq!(None, code(&f, SEARCH), "stays after the panic key");

    let ui = &mut PortFixture::ui();
    let asked = prompts(&f);
    assert!(f.call(ui, "read-access block signer:Test|tool.exe").0);
    assert!(f.current_settings().ipc.read_clients.is_empty());
    assert_eq!(Some(ERR_BLOCKED), code(&f, SEARCH).as_deref());
    f.bypass_on(&["programs"], 5);
    assert_eq!(Some(ERR_BLOCKED), code(&f, SEARCH).as_deref(), "also with a bypass");
    assert!(f.call(ui, "bypass off").0);
    assert_eq!(asked, prompts(&f));

    *f.now.lock().unwrap() += chrono::Duration::seconds(61);
    let (ok, _, err) = f.call(ui, "read-access unblock signer:Test|tool.exe");
    assert!(!ok && err.unwrap().starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED));
    let add = json!({"ipc": {"readClients": [{"key": "signer:Test|x.exe", "name": "x"}]}});
    let list = json!({"ipc": {"allowClients": [r"C:\tools\client.exe", r"C:\other\tool.exe"]}});
    for patch in [&add, &list] {
        let (ok, _, err) = f.call(ui, &format!("settings set {patch}"));
        assert!(!ok && err.unwrap().starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED), "{patch}");
    }
    f.confirm_identity();
    assert!(f.call(ui, "read-access unblock signer:Test|tool.exe").0);
    assert_eq!(None, ask(&f, McpApprovalAnswer::Always));
    assert!(f.call(ui, "read-access remove signer:Test|tool.exe").0);
    assert_eq!(None, ask(&f, McpApprovalAnswer::For15Minutes), "asks again after Remove");
    assert!(!f.call(&mut PortFixture::pub_sess(), "read-access").0);
}

#[test]
fn the_password_answer_is_checked() {
    let _why = br_testwhy::why!("0.8.0 L8: on a PC that unlocks with the password, Always allow must be refused without the right one");
    let f = fixture();
    f.password.set(PortFixture::PASSWORD).unwrap();
    f.set_settings(json!({"security": {"unlockMethod": "password"}}));
    for typed in [None, Some("wrong")] {
        *f.agent.prompt_password.lock().unwrap() = typed.map(str::to_string);
        answer(&f, McpApprovalAnswer::Always);
        let before = prompts(&f);
        assert_eq!(Some(ERR_PENDING), code(&f, SEARCH).as_deref());
        settled(&f, before + 1);
        assert!(f.current_settings().ipc.read_clients.is_empty(), "{typed:?}");
    }
    *f.agent.prompt_password.lock().unwrap() = Some(PortFixture::PASSWORD.to_string());
    assert_eq!(None, ask(&f, McpApprovalAnswer::Always));
}

#[test]
fn programs_without_an_identity() {
    let _why = br_testwhy::why!("0.8.0 D-26: a program that cannot be identified gets at most 15 minutes for that running process, never a lasting approval; without even a process it gets nothing");
    let f = fixture();
    be(&f, None);
    assert_eq!(None, ask(&f, McpApprovalAnswer::For15Minutes));
    assert_eq!(vec![McpApprovalAnswer::For15Minutes, McpApprovalAnswer::Deny], f.agent.offered.lock().unwrap()[0]);
    *f.agent.outside.lock().unwrap() = Some(program(None, Some("process:7:2")));
    assert_eq!(Some(ERR_PENDING), code(&f, SEARCH).as_deref(), "the next process asks again");
    settled(&f, 2);
    *f.agent.outside.lock().unwrap() = Some(program(None, None));
    assert_eq!(Some(ERR_DENIED), code(&f, SEARCH).as_deref());
    assert_eq!(2, prompts(&f));
}

#[test]
fn a_bypass_skips_only_its_own_questions() {
    let _why = br_testwhy::why!("0.8.0 bypass section 1: each switch covers its own feature; the one for other programs must not open the history to AI clients or the other way round, and each skip is written to the audit log");
    let f = fixture();
    f.agent.mcp_client_key.lock().unwrap().replace("signer:AI|ai.exe".into());
    let mcp_search = || f.call(&mut PortFixture::mcp(), SEARCH).0;
    f.bypass_on(&["programs"], 5);
    assert_eq!(None, code(&f, SEARCH));
    assert_eq!(0, prompts(&f));
    assert!(!mcp_search());
    assert_eq!(1, prompts(&f), "the AI client was asked for");
    assert!(f.store.read_audit(20).unwrap().iter().any(|a| a.verb.starts_with("search bypass programs (tool")));

    let g = fixture();
    g.bypass_on(&["mcp"], 5);
    assert!(g.call(&mut PortFixture::mcp(), SEARCH).0);
    assert_eq!(0, prompts(&g));
    assert_eq!(Some(ERR_PENDING), code(&g, SEARCH).as_deref());
    settled(&g, 1);
    assert_eq!(Some(ERR_DENIED), code(&g, SEARCH).as_deref());
    g.bypass_on(&["programs"], 5);
    assert_eq!(None, code(&g, SEARCH), "a later bypass replaces the earlier no");
    assert!(g.call(&mut PortFixture::ui(), "bypass off").0);
    assert_eq!(Some(ERR_DENIED), code(&g, SEARCH).as_deref(), "nothing stays allowed");
}

#[test]
fn ai_clients_are_asked_before_every_text_tool() {
    let _why = br_testwhy::why!("0.8.0 D-26: any program can start betterrecall-mcp.exe, so its text tools and verbs opened the history without a question");
    let mut lines: Vec<String> = [SEARCH, "latest", "get s_1"].map(str::to_string).to_vec();
    let day = r#"{"from":"2026-01-01T00:00:00Z","to":"2026-01-01T01:00:00Z"}"#;
    for tool in MCP_TOOLS.iter().filter(|t| t.approval == McpApproval::AskRead) {
        match tool.name {
            "search_history" | "get_capture" => {}
            "capture_neighbors" => lines.push(r#"tool capture_neighbors {"id":"s_1"}"#.into()),
            "list_replays" => lines.push(format!("tool {} {{}}", tool.name)),
            name => lines.push(format!("tool {name} {day}")),
        }
    }
    assert_eq!(8, lines.len());
    let f = fixture();
    let on: serde_json::Map<String, Value> =
        MCP_TOOLS.iter().filter(|t| t.approval == McpApproval::AskRead).map(|t| (t.name.to_string(), json!(true))).collect();
    f.set_settings(json!({"mcp": {"tools": on}}));
    for (i, line) in lines.iter().enumerate() {
        *f.agent.mcp_client_key.lock().unwrap() = Some(format!("signer:AI|{i}.exe"));
        let (ok, data, _) = f.call(&mut PortFixture::mcp(), line);
        assert!(!ok && data.is_none(), "{line}");
        assert_eq!(i + 1, prompts(&f), "{line}");
        assert!(f.agent.mcp_prompts.lock().unwrap()[i].starts_with("read_history|"));
    }
    answer(&f, McpApprovalAnswer::For15Minutes);
    *f.agent.mcp_client_key.lock().unwrap() = Some("signer:AI|new.exe".into());
    let before = prompts(&f);
    for line in &lines {
        let (_, _, err) = f.call(&mut PortFixture::mcp(), line);
        assert!(!err.unwrap_or_default().contains("did not allow"), "{line}");
    }
    assert_eq!(before + 1, prompts(&f), "once for all of them");
    f.set_settings(json!({"mcp": {"enabled": false}}));
    assert!(state(&f)["temporary"].as_array().unwrap().is_empty(), "ends with MCP");
}

#[test]
fn an_open_question_holds_up_nobody_and_a_lock_decides_nothing() {
    let _why = br_testwhy::why!("0.8.0 D-26: a question on the pipe's own thread would stop every other program until the user answers; and an answer that comes with a lock must neither allow nor deny");
    let f = fixture();
    f.agent.hold_prompt.store(true, Ordering::Release);
    answer(&f, McpApprovalAnswer::For15Minutes);
    let t = Instant::now();
    assert_eq!(Some(ERR_PENDING), code(&f, SEARCH).as_deref());
    be(&f, Some("signer:Test|second.exe"));
    assert_eq!(Some(ERR_PENDING), code(&f, SEARCH).as_deref());
    assert_eq!(Some(ERR_PENDING), code(&f, "latest").as_deref());
    let mut listed = ClientSession::new(PipeKind::Public, 100, r"C:\tools\client.exe");
    *f.agent.outside.lock().unwrap() = None;
    assert!(f.call(&mut listed, SEARCH).0, "an approved program reads meanwhile");
    assert_eq!(None, code(&f, "ping"));
    assert!(t.elapsed() < Wait::from_secs(5), "{:?}", t.elapsed());
    let wait = Instant::now();
    while prompts(&f) == 0 && wait.elapsed() < Wait::from_secs(10) {
        std::thread::sleep(Wait::from_millis(5));
    }
    assert_eq!(1, prompts(&f), "one window at a time");
    assert_eq!(2, state(&f)["waiting"].as_array().unwrap().len());

    assert!(f.call(&mut PortFixture::ui(), "lock").0);
    f.agent.unlocked.store(true, Ordering::Release);
    settled(&f, 1);
    let s = state(&f);
    assert!(s["temporary"].as_array().unwrap().is_empty() && s["denied"].as_array().unwrap().is_empty(), "{s}");
}
