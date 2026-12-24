// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The question before another program reads the history (0.8.0), on every path that returns history.

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration as Wait, Instant};

use br_contracts::mcp_tools::{MCP_TOOLS, McpApproval};
use br_core::ipc::gate_callers::OutsideCaller;
use br_core::ipc::mcp_gate::{McpApprovalAnswer, McpClientCheck, McpClientInfo};
use br_core::ipc::read_access::{ERR_BLOCKED, ERR_DENIED, ERR_PENDING, ReadAccess, ReadSubject};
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
    f.set_settings(json!({"ipc": {"enabled": true, "allowControl": true, "allowThumbnails": true, "allowPurge": true, "readClients": []}, "mcp": {"enabled": true}}));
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

fn no_pause(f: &PortFixture) {
    if let Some(row) = state(f)["denied"].as_array().unwrap().first() {
        let end = format!("read-access end {}", row["id"].as_str().unwrap());
        assert!(f.call(&mut PortFixture::ui(), &end).0);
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
        no_pause(&f);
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
    let (ok, _, err) = f.call(ui, &format!("settings set {add}"));
    assert!(!ok && err.unwrap().starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED));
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
    let with_password = || {
        let f = fixture();
        f.password.set(PortFixture::PASSWORD).unwrap();
        f.set_settings(json!({"security": {"unlockMethod": "password"}}));
        f
    };
    for typed in [None, Some("wrong")] {
        let f = with_password();
        *f.agent.prompt_password.lock().unwrap() = typed.map(str::to_string);
        answer(&f, McpApprovalAnswer::Always);
        let before = prompts(&f);
        assert_eq!(Some(ERR_PENDING), code(&f, SEARCH).as_deref());
        settled(&f, before + 1);
        assert!(f.current_settings().ipc.read_clients.is_empty(), "{typed:?}");
    }
    let f = with_password();
    *f.agent.prompt_password.lock().unwrap() = Some(PortFixture::PASSWORD.to_string());
    assert_eq!(None, ask(&f, McpApprovalAnswer::Always));
}

#[test]
fn a_wrong_password_is_asked_again_and_keeps_the_waiting_time() {
    let _why = br_testwhy::why!("0.8.0 sandbox low A: a wrong password for Always allow brought back the first question without a word; the window is told and opens in the password step, and the waiting time after wrong tries holds there too");
    let f = fixture();
    f.password.set(PortFixture::PASSWORD).unwrap();
    f.set_settings(json!({"security": {"unlockMethod": "password"}}));
    *f.agent.prompt_password.lock().unwrap() = Some("wrong".to_string());
    *f.agent.prompt_retry.lock().unwrap() = Some(PortFixture::PASSWORD.to_string());
    assert_eq!(None, ask(&f, McpApprovalAnswer::Always));
    assert_eq!(vec![0], *f.agent.pass_waits.lock().unwrap());
    assert_eq!(1, f.current_settings().ipc.read_clients.len());

    let f = fixture();
    f.password.set(PortFixture::PASSWORD).unwrap();
    f.set_settings(json!({"security": {"unlockMethod": "password"}}));
    while f.password.verify(Some("wrong")) == br_core::PasswordCheck::Wrong {}
    *f.agent.prompt_password.lock().unwrap() = Some(PortFixture::PASSWORD.to_string());
    answer(&f, McpApprovalAnswer::Always);
    let _ = code(&f, SEARCH);
    settled(&f, 1);
    assert!(f.agent.pass_waits.lock().unwrap()[0] > 0, "the right password does not end the waiting time");
    assert!(f.current_settings().ipc.read_clients.is_empty());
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
        no_pause(&f);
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
    common::a3::let_test_programs_read(&f.settings);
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

fn process_of(image: &str, key: Option<&str>, n: usize) -> OutsideCaller {
    let mut who = program(key, Some(&format!("process:{n}:1")));
    who.image = image.to_string();
    who
}

fn notices(f: &PortFixture) -> usize {
    let calls = f.agent.calls.lock().unwrap();
    calls.iter().filter(|c| c.contains(CommandProcessor::PAUSED_TITLE)).count()
}

fn rows(f: &PortFixture, list: &str) -> Vec<Value> {
    state(f)[list].as_array().unwrap().clone()
}

#[test]
fn a_denied_program_file_does_not_ask_again_from_a_new_process() {
    let _why = br_testwhy::why!("0.8.0 bypass review 3: a program without a lasting key was denied for one process only, so 20 processes of it opened 20 windows; the denial counts for the program file for 10 minutes");
    let f = fixture();
    answer(&f, McpApprovalAnswer::Deny);
    for n in 0..20 {
        *f.agent.outside.lock().unwrap() = Some(process_of(r"C:\py\python.exe", None, n));
        let expected = if n == 0 { ERR_PENDING } else { ERR_DENIED };
        assert_eq!(Some(expected), code(&f, SEARCH).as_deref());
        settled(&f, 1);
    }
    assert_eq!(1, prompts(&f));
    assert_eq!(1, rows(&f, "denied").len());
    let id = rows(&f, "denied")[0]["id"].as_str().unwrap().to_string();
    assert!(f.call(&mut PortFixture::ui(), &format!("read-access block {id}")).0);
    assert_eq!(Some(ERR_DENIED), code(&f, SEARCH).as_deref(), "a block of one process keeps the denial of the others");

    *f.agent.outside.lock().unwrap() = Some(process_of(r"C:\py\python.exe", Some("script:1"), 30));
    assert_eq!(None, ask(&f, McpApprovalAnswer::For15Minutes), "a program that can be told apart is asked for itself");
}

#[test]
fn three_refusals_in_a_row_pause_the_questions() {
    let _why = br_testwhy::why!("0.8.0 bypass review 3: programs under changing names could open one window after another; after 3 refusals in a row no new window opens for 10 minutes, approved programs go on, and the user can allow from the page");
    let f = fixture();
    let ui = &mut PortFixture::ui();
    let turn = |n: usize, a: McpApprovalAnswer| {
        *f.agent.outside.lock().unwrap() = Some(process_of(&format!(r"C:\x\{n}.exe"), Some(&format!("sha256:{n}")), n));
        ask(&f, a)
    };
    for n in [1, 2] {
        assert_eq!(Some(ERR_DENIED), turn(n, McpApprovalAnswer::Deny).as_deref());
    }
    assert_eq!(None, turn(3, McpApprovalAnswer::For15Minutes), "an approval starts the count again");
    for n in [4, 5, 6] {
        assert_eq!(0, notices(&f));
        assert_eq!(Some(ERR_DENIED), turn(n, McpApprovalAnswer::Deny).as_deref());
    }
    assert_eq!(1, notices(&f));
    assert_eq!(Some(10), state(&f)["pausedMinutes"].as_i64());

    for n in 7..60 {
        *f.agent.outside.lock().unwrap() = Some(process_of(r"C:\x\new.exe", Some(&format!("sha256:{n}")), n));
        assert_eq!(Some(ERR_DENIED), code(&f, SEARCH).as_deref());
    }
    *f.agent.mcp_client_key.lock().unwrap() = Some("signer:Test|ai.exe".into());
    let mut ai = PortFixture::mcp();
    assert!(!f.call(&mut ai, SEARCH).0);
    assert_eq!((6, 1), (prompts(&f), notices(&f)), "no window and no second message");
    let held: Vec<Value> = rows(&f, "denied").into_iter().filter(|r| r["held"] == json!(true)).collect();
    assert_eq!(32, held.len(), "a flood does not fill the page");
    assert_eq!(json!(22), state(&f)["heldMore"], "21 programs and the AI client are counted");
    *f.agent.outside.lock().unwrap() = Some(process_of(r"C:\x\3.exe", Some("sha256:3"), 3));
    assert_eq!(None, code(&f, SEARCH), "an approved program goes on");

    assert_eq!(json!(true), held[0]["canAllow"]);
    f.confirm_identity();
    assert!(f.call(ui, &format!("read-access allow {}", held[0]["id"].as_str().unwrap())).0);
    *f.agent.outside.lock().unwrap() = Some(process_of(r"C:\x\new.exe", Some("sha256:7"), 7));
    assert_eq!(None, code(&f, SEARCH), "allowed from the page");
    assert_eq!(Some(0), state(&f)["pausedMinutes"].as_i64(), "and the pause is over");
    assert_eq!(None, turn(70, McpApprovalAnswer::For15Minutes));
}

#[test]
fn a_question_in_the_queue_does_not_open_after_the_pause_began() {
    let _why = br_testwhy::why!("0.8.0 bypass review 3: up to 16 questions wait in the queue, and each still opened its window after the refusals before it");
    let f = fixture();
    f.agent.hold_prompt.store(true, Ordering::Release);
    answer(&f, McpApprovalAnswer::Deny);
    for n in 0..8 {
        *f.agent.outside.lock().unwrap() = Some(process_of(&format!(r"C:\x\{n}.exe"), Some(&format!("sha256:{n}")), n));
        assert_eq!(Some(ERR_PENDING), code(&f, SEARCH).as_deref());
    }
    f.agent.hold_prompt.store(false, Ordering::Release);
    settled(&f, 3);
    assert_eq!((3, 1), (prompts(&f), notices(&f)));
    assert_eq!(8, rows(&f, "denied").len(), "all can be allowed on the page");
}

#[test]
fn the_list_of_programs_that_may_connect_does_not_let_them_read() {
    let _why = br_testwhy::why!("0.8.0 bypass review 4: an entry in ipc.allowClients names a path, and any file put there could read without a question; the list only lets a program connect");
    let f = fixture();
    f.set_settings(json!({"ipc": {"allowClients": [r"C:\other\tool.exe"]}}));
    assert_eq!(None, ask(&f, McpApprovalAnswer::For15Minutes), "asked once like any other");
    assert_eq!(1, prompts(&f));
    be(&f, Some("signer:Test|other.exe"));
    assert_eq!(Some(ERR_DENIED), ask(&f, McpApprovalAnswer::Deny).as_deref(), "another file at the same path");
}

#[test]
fn always_is_not_offered_for_a_program_without_a_lasting_key() {
    let _why = br_testwhy::why!("0.8.0 bypass review 5: 'read-access allow' on a listed program without a lasting key said that it is not in the list any more; the row says canAllow and the answer says why");
    let f = fixture();
    let ui = &mut PortFixture::ui();
    be(&f, None);
    assert_eq!(Some(ERR_DENIED), ask(&f, McpApprovalAnswer::Deny).as_deref());
    let row = rows(&f, "denied").remove(0);
    assert_eq!((json!(false), json!(true)), (row["canAllow"].clone(), row["canBlock"].clone()));
    f.confirm_identity();
    let id = row["id"].as_str().unwrap();
    let (ok, _, err) = f.call(ui, &format!("read-access allow {id}"));
    assert_eq!((false, Some(CommandProcessor::ERR_NOT_LASTING)), (ok, err.as_deref()));
    assert_eq!(Some("That program is not in the list any more."), f.call(ui, "read-access allow r999").2.as_deref());
    assert!(f.call(ui, &format!("read-access end {id}")).0);
    assert_eq!(None, ask(&f, McpApprovalAnswer::For15Minutes), "asks again once the row is removed");
}

#[test]
fn a_waiting_program_can_be_settled_on_the_page() {
    let _why = br_testwhy::why!("0.8.0 bypass review 3: waiting programs were only names, so the page could not allow or block one while its window was open or did not open; they are rows, and settling one closes its window");
    let f = fixture();
    let ui = &mut PortFixture::ui();
    let wait_for = |n: usize| {
        let t = Instant::now();
        while prompts(&f) < n && t.elapsed() < Wait::from_secs(10) {
            std::thread::sleep(Wait::from_millis(5));
        }
        assert_eq!(n, prompts(&f));
    };
    f.confirm_identity();
    f.agent.hold_prompt.store(true, Ordering::Release);
    answer(&f, McpApprovalAnswer::Deny);
    assert_eq!(Some(ERR_PENDING), code(&f, SEARCH).as_deref());
    wait_for(1);
    be(&f, Some("signer:Test|second.exe"));
    assert_eq!(Some(ERR_PENDING), code(&f, SEARCH).as_deref());
    let waiting = rows(&f, "waiting");
    assert_eq!(2, waiting.len());
    for (row, key) in waiting.iter().zip(["tool.exe", "second.exe"]) {
        assert!(row["name"].as_str().unwrap().contains(key), "{row}");
        assert_eq!((json!(false), json!(true), json!(true)), (row["mcp"].clone(), row["canBlock"].clone(), row["canAllow"].clone()));
    }
    let id = |n: usize| waiting[n]["id"].as_str().unwrap().to_string();
    assert!(f.call(ui, &format!("read-access block {}", id(1))).0);
    assert_eq!(Some(ERR_BLOCKED), code(&f, SEARCH).as_deref());
    assert!(f.call(ui, &format!("read-access allow {}", id(0))).0);
    be(&f, Some("signer:Test|tool.exe"));
    assert_eq!(None, code(&f, SEARCH));
    settled(&f, 1);
    assert_eq!(None, code(&f, SEARCH), "the answer of the closed window counts for nothing");
    assert!(rows(&f, "denied").is_empty());
    assert_eq!(1, prompts(&f), "the blocked one is not asked about");

    be(&f, None);
    assert_eq!(Some(ERR_PENDING), code(&f, SEARCH).as_deref());
    wait_for(2);
    let row = rows(&f, "waiting").remove(0);
    assert_eq!(json!(false), row["canAllow"]);
    let id = row["id"].as_str().unwrap();
    assert_eq!(Some(CommandProcessor::ERR_NOT_LASTING), f.call(ui, &format!("read-access allow {id}")).2.as_deref());
    assert!(f.call(ui, &format!("read-access block {id}")).0);
    settled(&f, 2);
    assert_eq!(Some(ERR_BLOCKED), code(&f, SEARCH).as_deref());
}

#[test]
fn the_pause_can_be_ended_from_the_page() {
    let _why = br_testwhy::why!("0.8.0 bypass review 4b: 40 made-up programs filled the list of held ones and hid the real one, with no way to ask again; the rest is counted and the page can end the pause at any time");
    let f = fixture();
    let as_program = |n: usize| {
        *f.agent.outside.lock().unwrap() = Some(process_of(&format!(r"C:\x\{n}.exe"), Some(&format!("sha256:{n}")), n));
    };
    for n in 0..3 {
        as_program(n);
        assert_eq!(Some(ERR_DENIED), ask(&f, McpApprovalAnswer::Deny).as_deref());
    }
    for n in 3..43 {
        as_program(n);
        assert_eq!(Some(ERR_DENIED), code(&f, SEARCH).as_deref());
        assert_eq!(Some(ERR_DENIED), code(&f, SEARCH).as_deref());
    }
    assert_eq!(json!(8), state(&f)["heldMore"], "each once");
    assert!(!f.call(&mut PortFixture::pub_sess(), "read-access resume").0);
    let (ok, after, _) = f.call(&mut PortFixture::ui(), "read-access resume");
    let after = after.unwrap();
    assert!(ok);
    assert_eq!((json!(0), json!(0)), (after["pausedMinutes"].clone(), after["heldMore"].clone()));
    assert_eq!(3, after["denied"].as_array().unwrap().len(), "what the user denied stays denied");
    assert_eq!(None, ask(&f, McpApprovalAnswer::For15Minutes), "the hidden one asks again");
}

#[test]
fn refusals_far_apart_do_not_pause_the_questions() {
    let _why = br_testwhy::why!("0.8.0 bypass review 5b: three refusals on three different days counted as three in a row and stopped the questions; 10 minutes without a refusal start the count again");
    let access = ReadAccess::default();
    let who = |n: usize| {
        let c = process_of(&format!(r"C:\x\{n}.exe"), Some(&format!("sha256:{n}")), n);
        ReadSubject::new(c.info, c.process, &c.image, false, false)
    };
    let min = 60_000;
    assert!(!access.deny(&who(1), false) && !access.deny(&who(2), false));
    access.skip_time_for_test(10 * min);
    assert!(!access.deny(&who(3), false) && !access.paused());
    access.skip_time_for_test(9 * min);
    assert!(!access.deny(&who(4), false));
    access.skip_time_for_test(9 * min);
    assert!(access.deny(&who(5), false), "three with less than 10 minutes between them");
    access.skip_time_for_test(9 * min);
    assert!(access.paused());
    access.skip_time_for_test(min);
    assert!(!access.paused());
}
