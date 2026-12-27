// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Five approvals in a minute for one program (0.8.0 D-33): what counts, what Allow covers, how it ends, and Block.

mod common;

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use br_contracts::bypass::ProgramAsk;
use br_core::bypass::Bypass;
use br_core::ipc::mcp_gate::McpApprovalAnswer;
use br_core::program_bypass::{AskKind, ProgramId};
use br_core::{CancelToken, CommandProcessor};
use chrono::{Duration, Utc};
use common::ports::PortFixture;
use serde_json::{Value, json};

const REPLAY: &str = "tool save_replay {}";
const PAUSE: &str = r#"tool pause_capture {"minutes":5}"#;
const CLAUDE: &str = "signer:X|claude.exe";
const OTHER: &str = "signer:Y|other.exe";

struct Fx {
    f: PortFixture,
    wall: Arc<Mutex<chrono::DateTime<Utc>>>,
    ticks: Arc<AtomicI64>,
}

impl Fx {
    fn new() -> Self {
        let f = PortFixture::new();
        f.set_settings(json!({"mcp": {"enabled": true, "tools": {"save_replay": true, "pause_capture": true}}}));
        let (wall, ticks) = (Arc::new(Mutex::new(Utc::now())), Arc::new(AtomicI64::new(5_000_000)));
        let (w, t) = (wall.clone(), ticks.clone());
        f.settings.bypass().set_clocks_for_test(move || *w.lock().unwrap(), move || t.load(Ordering::SeqCst));
        Self { f, wall, ticks }
    }

    fn pass(&self, seconds: i64) {
        *self.wall.lock().unwrap() += Duration::seconds(seconds);
        self.ticks.fetch_add(seconds * 1000, Ordering::SeqCst);
    }

    fn prompts(&self) -> usize {
        self.f.agent.mcp_prompts.lock().unwrap().len()
    }

    fn ask(&self, key: Option<&str>, line: &str, a: McpApprovalAnswer) -> bool {
        *self.f.agent.mcp_client_key.lock().unwrap() = key.map(str::to_string);
        *self.f.agent.mcp_answer.lock().unwrap() = Some(a);
        let before = self.prompts();
        let _ = self.f.call(&mut PortFixture::mcp(), line);
        self.prompts() > before
    }

    fn approve(&self, key: &str, times: usize) {
        (0..times).for_each(|_| assert!(self.ask(Some(key), REPLAY, McpApprovalAnswer::Once)));
    }

    fn suggested(&self) -> Vec<ProgramAsk> {
        Bypass::tick(&self.f.settings, Some(&self.f.store)).asks
    }

    fn ui(&self, line: &str) -> (bool, Option<Value>, Option<String>) {
        self.f.call(&mut PortFixture::ui(), line)
    }

    fn allowed(&self) -> Self {
        let fx = Self::new();
        fx.approve(CLAUDE, 5);
        let id = fx.suggested().remove(0).id;
        fx.f.confirm_identity();
        let (ok, _, err) = fx.ui(&format!("program-ask {id} allow"));
        assert!(ok, "{err:?}");
        assert!(!fx.ask(Some(CLAUDE), REPLAY, McpApprovalAnswer::Deny), "runs without asking");
        fx
    }
}

#[test]
fn only_five_approvals_of_one_program_in_a_minute_count() {
    let _why = br_testwhy::why!("0.8.0 D-33: a program could force the suggestion with spam that the user denied, or with the approvals of another program; only five approvals of the same program within 60 seconds count, denials in between neither count nor reset");
    let fx = Fx::new();
    for _ in 0..30 {
        assert!(fx.ask(Some(CLAUDE), REPLAY, McpApprovalAnswer::Deny));
    }
    assert!(fx.suggested().is_empty(), "spam");

    fx.pass(61);
    for i in 0..5 {
        assert!(fx.suggested().is_empty(), "{i} approvals");
        fx.approve(CLAUDE, 1);
        fx.ask(Some(CLAUDE), REPLAY, McpApprovalAnswer::Deny);
    }
    let got = fx.suggested();
    assert_eq!(1, got.len(), "denials in between do not reset");
    assert_eq!((5, 5), (got[0].count, got[0].minutes));
    assert_eq!(vec!["mcpTool:save_replay"], got[0].kinds);
    fx.approve(CLAUDE, 5);
    assert!(fx.suggested().is_empty(), "at most every 30 minutes");
    fx.approve(OTHER, 5);
    assert_eq!(1, fx.suggested().len(), "each program has its own 30 minutes");
    fx.pass(30 * 60 + 1);
    fx.approve(CLAUDE, 5);
    assert_eq!(1, fx.suggested().len());

    let two = Fx::new();
    two.approve(CLAUDE, 3);
    two.approve(OTHER, 2);
    assert!(two.suggested().is_empty(), "three and two are not five");

    let slow = Fx::new();
    for _ in 0..12 {
        slow.approve(CLAUDE, 1);
        slow.pass(15);
        assert!(slow.suggested().is_empty(), "four in any 60 seconds");
    }

    let on = Fx::new();
    on.f.bypass_on(&["mcp"], 5);
    for _ in 0..9 {
        assert!(!on.ask(Some(CLAUDE), REPLAY, McpApprovalAnswer::Once));
    }
    assert!(on.suggested().is_empty(), "skipped requests do not count");
}

#[test]
fn allow_covers_one_program_and_what_it_asked_for() {
    let _why = br_testwhy::why!("0.8.0 D-33: Allow for 5 minutes must need a real check, cover only this program and the kinds of requests it asked for, and turn no switch of a feature on");
    let fx = Fx::new();
    fx.approve(CLAUDE, 5);
    let id = fx.suggested().remove(0).id;
    let allow = format!("program-ask {id} allow");
    let (ok, data, _) = fx.ui(&format!("program-ask {id}"));
    let ask = data.unwrap();
    assert!(ok && ask["canAllow"] == true && ask["rule"] == false, "{ask}");
    assert!(fx.ui(&allow).2.unwrap().starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED));
    fx.f.confirm_identity();
    for mut s in [PortFixture::pub_sess(), PortFixture::mcp()] {
        assert!(fx.f.call(&mut s, &allow).2.unwrap().contains("Unknown command"));
    }
    assert!(fx.ui(&allow).0);
    assert!(!fx.ui(&allow).0, "answered once");

    assert!(!fx.ask(Some(CLAUDE), REPLAY, McpApprovalAnswer::Deny));
    assert!(fx.ask(Some(CLAUDE), PAUSE, McpApprovalAnswer::Deny), "another kind of request asks");
    assert!(fx.ask(Some(OTHER), REPLAY, McpApprovalAnswer::Deny), "another program asks");
    assert!(fx.f.settings.bypass().active().is_empty() && fx.f.current_settings().security.bypass.is_empty());
    let state = fx.ui("bypass").1.unwrap();
    assert_eq!("Claude", state["programs"][0]["name"]);
    assert_eq!("save the instant replay", state["programs"][0]["what"][0]);
    let audit = fx.f.store.read_audit(50).unwrap();
    assert!(audit.iter().any(|a| a.verb.starts_with("mcp save_replay bypass program")), "{audit:?}");
}

#[test]
fn every_way_it_ends() {
    let _why = br_testwhy::why!("0.8.0 D-33: the bypass of one program ends after 5 minutes by either clock, by Remove, Ask again, the panic key, a restart, MCP off and a block; a lock does not end it");
    type End = fn(&Fx);
    let ends: [(&str, End); 8] = [
        ("time", |x| x.pass(300)),
        ("uptime", |x| {
            x.ticks.fetch_add(300_000, Ordering::SeqCst);
        }),
        ("clock back", |x| *x.wall.lock().unwrap() -= Duration::seconds(300)),
        ("remove", |x| {
            let id = x.ui("bypass").1.unwrap()["programs"][0]["id"].as_str().unwrap().to_string();
            assert!(x.ui(&format!("bypass end {id}")).0);
        }),
        ("off", |x| assert!(x.ui("bypass off").0)),
        ("panic", |x| {
            let _ = x.f.p.handle(&mut PortFixture::ui(), "panic", &CancelToken::none());
            x.f.agent.unlocked.store(true, Ordering::Release);
        }),
        ("mcp off", |x| {
            x.f.set_settings(json!({"mcp": {"enabled": false}}));
            x.f.set_settings(json!({"mcp": {"enabled": true}}));
        }),
        ("restart", |x| {
            let next = br_core::SettingsStore::load(x.f.home.path());
            assert!(next.bypass().programs().is_empty());
            x.f.settings.bypass().end_all();
        }),
    ];
    let base = Fx::new();
    for (why, end) in ends {
        let fx = base.allowed();
        fx.pass(290);
        assert!(!fx.ask(Some(CLAUDE), REPLAY, McpApprovalAnswer::Deny), "{why}: before");
        end(&fx);
        assert!(fx.f.settings.bypass().programs().is_empty(), "{why}");
        assert!(fx.ask(Some(CLAUDE), REPLAY, McpApprovalAnswer::Deny), "{why}: asks again");
    }
    let fx = base.allowed();
    assert!(fx.ui("lock").0);
    fx.f.agent.unlocked.store(true, Ordering::Release);
    assert!(!fx.ask(Some(CLAUDE), REPLAY, McpApprovalAnswer::Deny), "a lock does not end it");
}

#[test]
fn block_refuses_everything_from_then_on() {
    let _why = br_testwhy::why!("0.8.0 D-33: Block must refuse the program on every way in without a question, end its approvals and win over a bypass; it needs no check, unblocking does; there was no block for AI clients");
    let fx = Fx::new();
    fx.ask(Some(CLAUDE), REPLAY, McpApprovalAnswer::Always);
    assert!(!fx.ask(Some(CLAUDE), REPLAY, McpApprovalAnswer::Deny), "Always");
    for _ in 0..5 {
        assert!(fx.ask(Some(CLAUDE), PAUSE, McpApprovalAnswer::Once));
    }
    let id = fx.suggested().remove(0).id;
    assert!(fx.ui(&format!("program-ask {id} block")).0, "no check needed");
    let asked = fx.prompts();
    fx.f.bypass_on(&["mcp", "programs", "mcpImages"], 5);
    let mut mcp = PortFixture::mcp();
    for line in [REPLAY, PAUSE, "tool list_replays {}", r#"search {"q":"x"}"#] {
        let (ok, _, err) = fx.f.call(&mut mcp, line);
        assert!(!ok && err.unwrap().contains("not allowed"), "{line}");
    }
    *fx.f.agent.gate_caller_key.lock().unwrap() = Some(CLAUDE.into());
    assert_eq!(Some("approval_blocked"), fx.f.call(&mut PortFixture::pub_sess(), r#"search {"q":"x"}"#).2.as_deref());
    assert_eq!(asked, fx.prompts());
    assert!(fx.ui("mcp-approvals").1.unwrap()["items"].as_array().unwrap().is_empty());
    let state = fx.ui("read-access").1.unwrap();
    assert_eq!((json!(CLAUDE), json!([])), (state["blocked"][0]["key"].clone(), state["blockedNow"].clone()));
    assert!(fx.ui("bypass off").0);
    *fx.f.now.lock().unwrap() += Duration::seconds(61);
    let unblock = format!("read-access unblock {CLAUDE}");
    assert!(fx.ui(&unblock).2.unwrap().starts_with(CommandProcessor::ERR_PRESENCE_REQUIRED));
    fx.f.confirm_identity();
    assert!(fx.ui(&unblock).0);
    assert!(fx.ask(Some(CLAUDE), REPLAY, McpApprovalAnswer::Deny), "asks again, nothing came back");
}

#[test]
fn a_program_without_identity_is_bound_to_its_process() {
    let _why = br_testwhy::why!("0.8.0 D-33: a program that cannot be identified is counted, allowed and blocked as the running process, so nothing passes on to the next one");
    let fx = Fx::new();
    (0..5).for_each(|_| assert!(fx.ask(None, REPLAY, McpApprovalAnswer::Once)));
    let id = fx.suggested().remove(0).id;
    assert!(fx.ui(&format!("program-ask {id} block")).0);
    assert!(!fx.ask(None, REPLAY, McpApprovalAnswer::Once), "blocked");
    assert!(fx.f.current_settings().ipc.read_blocked.is_empty(), "not lasting");
    let row = fx.ui("read-access").1.unwrap()["blockedNow"][0]["id"].as_str().unwrap().to_string();
    let next = &mut PortFixture::mcp();
    next.set_created_for_test(2);
    let before = fx.prompts();
    let _ = fx.f.call(next, REPLAY);
    assert_eq!(before + 1, fx.prompts(), "the next process asks");
    fx.f.confirm_identity();
    assert!(fx.ui(&format!("read-access unblock {row}")).0);
    assert!(fx.ask(None, REPLAY, McpApprovalAnswer::Deny));
}

#[test]
fn a_rule_is_a_program_and_block_turns_it_off() {
    let _why = br_testwhy::why!("0.8.0 D-33: a Recall Gate rule that sends screenshots is counted like a program; its bypass covers only the places it asked to send to, and Block turns the rule off");
    let fx = Fx::new();
    let b = fx.f.settings.bypass().clone();
    let (rule, to) = (ProgramId::rule("My rule"), |t: &str| AskKind::SendScreenshots(t.to_string()));
    (0..5).for_each(|_| b.note_approved(Some(&rule), "My rule", to("a.example")));
    let ask = fx.suggested().remove(0);
    assert!(ask.rule);
    fx.f.confirm_identity();
    assert!(fx.ui(&format!("program-ask {} allow", ask.id)).0);
    assert_eq!(Some("program"), b.covers(Some(&rule), &to("a.example")));
    assert_eq!(None, b.covers(Some(&rule), &to("b.example")));
    assert_eq!(None, b.covers(Some(&ProgramId::rule("Other rule")), &to("a.example")));

    let other = ProgramId::rule("Other rule");
    (0..5).for_each(|_| b.note_approved(Some(&other), "Other rule", to("a.example")));
    let ask = fx.suggested().remove(0);
    let _ = fx.ui(&format!("program-ask {} block", ask.id));
    let calls = fx.f.agent.gate_calls.lock().unwrap();
    assert!(
        matches!(calls.last(), Some(br_core::GateCall::Enable { rule, on: false, .. }) if rule == "Other rule"),
        "the rule is turned off"
    );
}

#[test]
fn the_suggestion_names_every_kind_and_shows_the_whole_program() {
    let _why = br_testwhy::why!("bd6882b5 review 1 + 5: kinds read, mcpText and mcpImages lost one text to a dedup, so the window said only 'read your history' while Allow also opened screenshots; and the program was shown by its short name only, with characters that turn the line left in");
    let f = PortFixture::new();
    let b = f.settings.bypass();
    let id = ProgramId::rule("x");
    for kind in [AskKind::ReadHistory, AskKind::McpText, AskKind::McpImages, AskKind::ReadHistory, AskKind::McpText] {
        b.note_approved(Some(&id), "tool", kind);
    }
    let ask = Bypass::tick(&f.settings, Some(&f.store)).asks.remove(0);
    let pairs: Vec<_> = ask.kinds.iter().map(String::as_str).zip(ask.what.iter().map(String::as_str)).collect();
    assert_eq!(3, ask.kinds.len());
    assert_eq!(
        vec![("read", "read your history"), ("mcpText", "read your history"), ("mcpImages", "get screenshots from your history")],
        pairs
    );
    let shown = "to\u{202E}ol (C:\\t\nool.exe, not signed)";
    let info = br_core::ipc::mcp_gate::McpClientInfo { key: Some("sha256:1".into()), display: shown.into(), claim: None, check: br_core::ipc::mcp_gate::McpClientCheck::Unsigned };
    let who = ProgramId::of(&info, None).unwrap();
    (0..5).for_each(|_| b.note_approved(Some(&who), shown, AskKind::ReadHistory));
    let ask = Bypass::tick(&f.settings, Some(&f.store)).asks.remove(0);
    assert_eq!(("to?ol", "to?ol (C:\\t?ool.exe, not signed)"), (ask.name.as_str(), ask.display.as_str()));
}

#[test]
fn a_program_blocked_in_the_question_is_listed_with_its_path_and_script() {
    let _why = br_testwhy::why!("0.8.0 r5 2: a program blocked in the 'asked 5 times' window was listed by its short name, so two scripts of one host looked the same; the list shows path and script as for the other blocks");
    let fx = Fx::new();
    let shown = |n: usize| format!(r"node (C:\n\node.exe, signed by Test) running c:\app\{n}.js");
    for n in [1, 2] {
        let key = format!("script:{n}");
        let who = ProgramId { id: key, lasting: true, rule: false };
        for _ in 0..5 {
            fx.f.settings.bypass().note_approved(Some(&who), &shown(n), AskKind::McpText);
        }
        let ask = fx.suggested().remove(0);
        assert_eq!("node", ask.name, "the question itself stays short");
        assert!(fx.ui(&format!("program-ask {} block", ask.id)).0);
    }
    let list = fx.ui("read-access").1.unwrap()["blocked"].clone();
    let names: Vec<&str> = list.as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert_eq!(vec![shown(1), shown(2)], names);
}

#[test]
fn the_question_about_a_program_is_refused_while_locked_s24_f1() {
    let _why = br_testwhy::why!("sweep 24 F1: the question about a program that asks very often showed its details and took a block while BetterRecall was locked");
    let fx = Fx::new();
    fx.approve(CLAUDE, 5);
    let id = fx.suggested().remove(0).id;
    assert!(fx.ui("lock").0);
    for line in [format!("program-ask {id}"), format!("program-ask {id} block"), format!("program-ask {id} allow")] {
        assert!(!fx.ui(&line).0, "{line}");
    }
    fx.f.agent.unlocked.store(true, Ordering::Release);
    assert!(fx.ui(&format!("program-ask {id}")).0);
}
