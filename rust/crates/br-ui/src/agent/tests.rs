// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Pipe client tests ported from `tests/BetterRecall.UI.Tests/AgentClientTests.cs`, run against a fake line server
//! (br-core `PipeServer` on a unique test pipe, like `TestPipes.cs` `FakeLineServer`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use br_contracts::{Envelope, LineProtocol};
use br_core::{CancelToken, PipeKind, PipeLineReader, PipeServer};

use super::client::{AgentClient, OneShotClient, PipeTrust, WireAgentApi};
use super::pipe::{AgentExitWatch, PipeAgent, PipeUiEvent};
use crate::mock::{AgentApi, AgentErrorKind};

type Answer = dyn Fn(&str) -> Option<String> + Send + Sync;

struct FakeLineServer {
    name: String,
    server: PipeServer,
    connections: Arc<AtomicUsize>,
    received: Arc<Mutex<Vec<String>>>,
}

impl FakeLineServer {
    fn new(answer: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        let name = format!("BetterRecall.uitest.{:x}{:x}", std::process::id(), rand_suffix());
        let answer: Arc<Answer> = Arc::new(answer);
        let connections = Arc::new(AtomicUsize::new(0));
        let received = Arc::new(Mutex::new(Vec::new()));
        let (conns, recv) = (connections.clone(), received.clone());
        let server = PipeServer::new(
            &name,
            PipeKind::Ui,
            |_| true,
            move |conn, ct| {
                conns.fetch_add(1, Ordering::SeqCst);
                let writer = conn.stream.clone();
                let mut reader = PipeLineReader::new(conn.stream, 4096);
                while let Ok(Some(line)) =
                    reader.read_line(LineProtocol::MAX_UI_REQUEST_BYTES, None, &ct)
                {
                    recv.lock().unwrap().push(line.clone());
                    match answer(&line) {
                        Some(reply) => {
                            if writer.write_line(&reply, None, &ct).is_err() {
                                return;
                            }
                        }
                        None => {
                            writer.close();
                            return;
                        }
                    }
                }
            },
            None,
        );
        server.start().expect("start fake server");
        Self { name, server, connections, received }
    }

    fn restart(&self) {
        self.server.drop_where(|_| true);
        std::thread::sleep(Duration::from_millis(50));
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn received(&self) -> Vec<String> {
        self.received.lock().unwrap().clone()
    }

    fn client(&self) -> AgentClient {
        AgentClient::new(self.name.clone(), PipeTrust::OwnProcess)
    }
}

impl Drop for FakeLineServer {
    fn drop(&mut self) {
        self.server.stop();
    }
}

fn rand_suffix() -> u128 {
    static N: AtomicUsize = AtomicUsize::new(0);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    t ^ ((N.fetch_add(1, Ordering::SeqCst) as u128) << 64)
}

fn ok(data: &str) -> Option<String> {
    Some(Envelope::ok_raw(data))
}

fn none() -> CancelToken {
    CancelToken::none()
}

#[test]
fn read_only_lines_match_winui() {
    let _why = br_testwhy::why!("documented: AgentClient retries lost replies only for read-only verbs and never resends mutating verbs (agents.md 2.2, 3.6)");
    for (line, ro) in [
        ("status", true),
        ("search {}", true),
        ("timeline a b", true),
        ("chat get 12", true),
        ("settings get", true),
        ("update status", true),
        ("history", true),
        ("history clear", false),
        ("settings set {}", false),
        ("pause", false),
        ("purge confirm abc", false),
        ("update check", false),
    ] {
        assert_eq!(AgentClient::is_read_only(line), ro, "{line}");
    }
}

#[test]
fn no_server_is_not_running() {
    let _why = br_testwhy::why!("documented: AgentClient maps an unreachable UI pipe to AgentErrorKind::NotRunning (agents.md 3.6)");
    let c = AgentClient::with_timeout(
        format!("BetterRecall.nobody.{:x}", rand_suffix()),
        PipeTrust::OwnProcess,
        100,
    );
    let r = c.send("status", &none());
    assert!(!r.ok);
    assert_eq!(r.kind, AgentErrorKind::NotRunning);
}

#[test]
fn error_envelopes_map_to_winui_kinds() {
    let _why = br_testwhy::why!("documented: UI client maps Store is locked. to Locked, other server errors to Server, and non-JSON replies to Protocol (agents.md 3.6)");
    let server = FakeLineServer::new(|line| match line {
        "a" => Some(Envelope::error("Store is locked.")),
        "b" => Some(Envelope::error("boom")),
        _ => Some("not json".to_string()),
    });
    let c = server.client();
    assert_eq!(c.send("a", &none()).kind, AgentErrorKind::Locked);
    let b = c.send("b", &none());
    assert_eq!(b.kind, AgentErrorKind::Server);
    assert_eq!(b.error.as_deref(), Some("boom"));
    assert_eq!(c.send("c", &none()).kind, AgentErrorKind::Protocol);
}

#[test]
fn first_request_after_an_agent_restart_is_sent_again_on_a_fresh_connection() {
    let _why = br_testwhy::why!("documented: AgentClient resends a read-only request once on a fresh pipe connection after the cached connection dies (agents.md 2.2, 3.6)");
    let server = FakeLineServer::new(|line| ok(&format!("\"{}\"", line.split(' ').next().unwrap())));
    let c = server.client();
    assert!(c.send("status", &none()).ok);
    server.restart();
    let r = c.send("timeline 2026-11-15T00:00:00Z 2026-11-16T00:00:00Z", &none());
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(server.connections(), 2);
}

#[test]
fn a_change_the_agent_read_is_not_resent() {
    let _why = br_testwhy::why!("documented: AgentClient never resends mutating commands like pause after a lost reply so changes are not applied twice (agents.md 2.2, 3.6)");
    let server = FakeLineServer::new(|line| if line == "pause" { None } else { ok("{}") });
    let c = server.client();
    assert!(c.send("status", &none()).ok);
    let r = c.send("pause", &none());
    assert_eq!(r.kind, AgentErrorKind::NotRunning);
    assert_eq!(server.received().iter().filter(|l| *l == "pause").count(), 1);
}

#[test]
fn update_status_is_read_only_and_retries_after_agent_restart_s8_13() {
    let _why = br_testwhy::why!("S8-13 (b720fbc): update status must be classified read-only so it retries once on a fresh pipe after an agent restart");
    let calls = Arc::new(AtomicUsize::new(0));
    let c2 = calls.clone();
    let server = FakeLineServer::new(move |line| match line {
        "status" => ok("{}"),
        "update status" => {
            if c2.fetch_add(1, Ordering::SeqCst) == 0 {
                None
            } else {
                ok(r#"{"currentVersion":"0.3.0-dev","available":false,"canInstall":true,"state":"idle","auto":false}"#)
            }
        }
        _ => Some(Envelope::error("unexpected")),
    });
    let c = server.client();
    assert!(c.send("status", &none()).ok);
    let r = c
        .send("update status", &none())
        .into_typed(|d| serde_json::from_value::<br_contracts::UpdateStatus>(d.clone()).map_err(|_| ()))
        .expect("retried");
    assert_eq!(r.current_version, "0.3.0-dev");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_slow_request_does_not_block_the_next_one_on_the_main_client() {
    let _why = br_testwhy::why!("394bb2d: a slow agent call froze Save, Cancel, and Export; non-purge requests waiting >2 s for main pipe must use a fresh spare connection");
    let server = FakeLineServer::new(|line| {
        if line == "slow" {
            std::thread::sleep(Duration::from_secs(6));
        }
        ok("{}")
    });
    let main = Arc::new(server.client());
    assert!(main.send("hello", &none()).ok);
    let slow = main.clone();
    let t = std::thread::spawn(move || slow.send("slow", &none()).ok);
    std::thread::sleep(Duration::from_millis(200));
    let started = std::time::Instant::now();
    assert!(main.send("bench cancel", &none()).ok);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(server.received().iter().any(|l| l == "bench cancel"));
    assert!(t.join().unwrap());
    assert!(server.connections() >= 2);
}

#[test]
fn purge_lines_stay_on_the_main_connection() {
    let _why = br_testwhy::why!("394bb2d: purge commands must stay session-bound on the main pipe connection so per-connection confirmation tokens remain valid");
    assert!(AgentClient::is_session_bound("purge confirm abc"));
    assert!(AgentClient::is_session_bound("purge all"));
    assert!(!AgentClient::is_session_bound("bench cancel"));
    assert!(!AgentClient::is_session_bound("settings set {}"));
}

#[test]
fn one_shot_falls_back_to_the_main_connection_when_the_pipe_is_busy() {
    let _why = br_testwhy::why!("documented: OneShotClient falls back to the main pipe only for read-only verbs when a fresh pipe fails, never mutating verbs (agents.md 3.6)");
    let server = FakeLineServer::new(|_| ok(r#"{"count":0,"truncated":false,"tookMs":1,"results":[]}"#));
    let main = Arc::new(server.client());
    let busy = OneShotClient::new(
        || {
            AgentClient::with_timeout(
                format!("BetterRecall.nobody.{:x}", rand_suffix()),
                PipeTrust::OwnProcess,
                100,
            )
        },
        Some(main),
    );
    assert!(busy.send("search {}", &none()).ok);
    assert_eq!(busy.send("pause", &none()).kind, AgentErrorKind::NotRunning);
    assert!(!server.received().iter().any(|l| l == "pause"));
}

#[test]
fn status_reply_parses_into_the_ui_status() {
    let _why = br_testwhy::why!("documented: the app parses the agent's JSON AgentStatus envelope including pauseReason, queue, store, and warnings (agents.md 2.2)");
    let status: br_contracts::AgentStatus = serde_json::from_value(serde_json::json!({
        "capturing": false,
        "paused": true,
        "pauseReason": "keylost",
        "locked": false,
        "audio": {"system": false, "mic": false},
        "queue": {"pending": 3},
        "device": "NPU",
        "store": {"rows": 823, "bytes": 1, "thumbBytes": 0, "pendingEmbeddings": 0, "vectors": 0},
        "retentionDays": 30,
        "warnings": ["ocr-failing"],
        "userPaused": false
    }))
    .expect("contract status");
    let line = Envelope::ok(&status).unwrap();
    let server = FakeLineServer::new(move |_| Some(line.clone()));
    let c = server.client();
    let st = c
        .send("status", &none())
        .into_typed(|d| serde_json::from_value(d.clone()).map(crate::agent::convert::to_ui_status).map_err(|_| ()))
        .expect("status");
    assert!(st.paused);
    assert_eq!(st.pause_reason.as_deref(), Some("keylost"));
    assert_eq!(st.queue.pending, 3);
    assert_eq!(st.store.rows, 823);
    assert_eq!(st.warnings, vec!["ocr-failing".to_string()]);
}

#[test]
fn capture_recheck_sends_the_verb_and_parses_the_reply() {
    let _why = br_testwhy::why!("documented: capture recheck sends exact wire verb and parses borderless consent reply (agents.md 2.2)");
    let server = FakeLineServer::new(|line| {
        (line == "capture recheck").then(|| Envelope::ok_raw(r#"{"borderless":"off-desktop"}"#))
    });
    let c = server.client();
    let r = WireAgentApi::new(&c).capture_recheck(&none()).expect("capture recheck");
    assert_eq!("off-desktop", r.borderless);
    assert_eq!(server.received(), vec!["capture recheck".to_string()]);
}

#[test]
fn ocr_retry_sends_the_verb_and_parses_the_reply() {
    let _why = br_testwhy::why!("documented: ocr retry sends exact wire verb and parses retried and modelsMissing fields (agents.md 2.2)");
    let server = FakeLineServer::new(|line| {
        (line == "ocr retry").then(|| Envelope::ok_raw(r#"{"retried":false,"modelsMissing":["ocr"]}"#))
    });
    let c = server.client();
    let r = WireAgentApi::new(&c).ocr_retry(&none()).expect("ocr retry");
    assert!(!r.retried);
    assert_eq!(r.models_missing, vec!["ocr".to_string()]);
    assert_eq!(server.received(), vec!["ocr retry".to_string()]);
}

#[test]
fn removed_match_covers_ids_and_the_purged_window() {
    let _why = br_testwhy::why!("documented: removed subscription events must match both explicit capture IDs and timestamps inside the purged [from, to] window (agents.md 2.2, 3.6)");
    use chrono::TimeZone;
    let t = |h| chrono::Utc.with_ymd_and_hms(2026, 11, 28, h, 0, 0).unwrap();
    let e: br_contracts::RemovedEvent = serde_json::from_value(serde_json::json!({
        "event": "removed",
        "reason": "range",
        "ids": ["a"],
        "from": "2026-11-28T08:00:00Z",
        "to": "2026-11-28T10:00:00Z"
    }))
    .expect("removed event");
    let m = super::removed_match(&e);
    assert!(m("a", t(20)));
    assert!(m("b", t(9)));
    assert!(m("b", t(10)));
    assert!(!m("b", t(11)));
}

#[test]
fn single_setting_json_nests_tool_switches() {
    let _why = br_testwhy::why!("documented: settings set wire JSON must nest dotted keys like mcp.tools.<name> and reject empty segments (agents.md 2.2, 3.10)");
    assert_eq!(
        serde_json::json!({"mcp": {"tools": {"get_images": true}}}),
        crate::agent::convert::single_setting_json("mcp.tools.get_images", serde_json::json!(true))
            .unwrap()
    );
    assert_eq!(
        serde_json::json!({"ai": {"askEnabled": false}}),
        crate::agent::convert::single_setting_json("ai.askEnabled", serde_json::json!(false))
            .unwrap()
    );
    assert!(crate::agent::convert::single_setting_json("mcp..x", serde_json::json!(1)).is_none());
}

#[test]
fn every_no_unlock_method_answer_opens_the_delete_everything_fallback() {
    let _why = br_testwhy::why!("Dc3 (86e9aac): Danger zone Delete everything rejected 2 of 4 no-Hello unlock errors; all 4 no-unlock-method strings must open the fallback");
    use crate::mock::AgentErrors;
    for e in [
        "No unlock password is set.",
        "Windows Hello is not set up.",
        "Windows Hello is disabled by policy.",
        AgentErrors::HELLO_MISSING,
    ] {
        assert!(AgentErrors::is_no_unlock_method(Some(e)), "{e}");
    }
    for e in [AgentErrors::WRONG_PASSWORD, AgentErrors::UNLOCK_CANCELLED] {
        assert!(!AgentErrors::is_no_unlock_method(Some(e)), "{e}");
    }
    assert!(!AgentErrors::is_no_unlock_method(None));
}

#[test]
fn missing_bench_report_is_none_from_the_wire_error_not_the_shown_text() {
    let _why = br_testwhy::why!("E-7 (df0a35a): translated UI error text broke bench_last; missing report detection must match raw wire Not found.");
    let server = FakeLineServer::new(|_| Some(Envelope::error("Not found.")));
    let c = server.client();
    assert!(WireAgentApi::new(&c).bench_last(&none()).unwrap().is_none());
    assert_eq!(server.received(), ["bench last"]);
    let other = FakeLineServer::new(|_| Some(Envelope::error("Internal error.")));
    let c = other.client();
    let e = WireAgentApi::new(&c).bench_last(&none()).unwrap_err();
    assert_eq!(e.kind, AgentErrorKind::Server);
}

#[test]
fn one_shot_fallback_reports_the_pid_of_the_connection_that_answered_s17_5_02() {
    let _why = br_testwhy::why!("S17-5-02 (bcd1132): UI quit after agent restart because search watched max pid; OneShotClient must report the answering connection's pid");
    let server = FakeLineServer::new(|_| ok(r#"{"count":0,"truncated":false,"tookMs":1,"results":[]}"#));
    let main = Arc::new(server.client());
    let busy = OneShotClient::new(
        || {
            AgentClient::with_timeout(
                format!("BetterRecall.nobody.{:x}", rand_suffix()),
                PipeTrust::OwnProcess,
                100,
            )
        },
        Some(main.clone()),
    );
    assert!(busy.send("search {}", &none()).ok);
    assert_eq!(busy.server_pid(), std::process::id() as i32);
    assert_eq!(busy.server_pid(), main.server_pid());
}

#[test]
fn exit_watch_stays_alive_while_switching_to_a_live_pid_s17_5_03() {
    let _why = br_testwhy::why!("S17-5-03 (bcd1132): exit watch handle race reported live agent dead while switching PIDs; watch must hold lock across 0 ms wait");
    let mut child = std::process::Command::new("cmd")
        .args(["/c", "ping", "-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("spawn child");
    let pids = [std::process::id() as i32, child.id() as i32];
    let watch = AgentExitWatch::new(None);
    watch.watch(pids[0]);
    assert!(watch.is_alive());
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let switcher = {
        let (watch, done) = (watch.clone(), done.clone());
        std::thread::spawn(move || {
            for i in 0..200 {
                watch.watch(pids[(i + 1) % 2]);
            }
            done.store(true, Ordering::SeqCst);
        })
    };
    let mut checks = 0usize;
    while !done.load(Ordering::SeqCst) {
        assert!(watch.is_alive(), "live agent reported dead after {checks} checks");
        checks += 1;
    }
    switcher.join().unwrap();
    assert!(watch.is_alive());
    assert!(!watch.has_exited());
    watch.dispose();
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn pages_load_again_when_the_store_opens_later() {
    let _why = br_testwhy::why!("Optiplex A: a page that loaded while the store was still opening stayed empty for good; the next status after 'Store is not open.' asks for one new load, but not while the store cannot be opened");
    let pause = Arc::new(Mutex::new(Some("storeerror")));
    let shown = pause.clone();
    let server = FakeLineServer::new(move |line| {
        Some(if line == "status" {
            let mut status = serde_json::json!({
                "capturing": true, "paused": false, "locked": false, "device": "", "retentionDays": 30,
                "audio": { "system": false, "mic": false }, "queue": { "pending": 0 },
                "store": { "rows": 0, "bytes": 0, "thumbBytes": 0, "pendingEmbeddings": 0, "vectors": 0 },
            });
            status["pauseReason"] = (*shown.lock().unwrap()).into();
            Envelope::ok(&status).unwrap()
        } else {
            Envelope::error("Store is not open.")
        })
    });
    let (tx, rx) = async_channel::unbounded();
    let agent = PipeAgent::with_pipe(server.name.clone(), PipeTrust::OwnProcess, std::path::PathBuf::new(), tx);
    let retries = || std::iter::from_fn(|| rx.try_recv().ok()).filter(|e| matches!(e, super::pipe::PipeUiEvent::StoreRetry)).count();
    agent.refresh_status();
    assert_eq!(0, retries());
    assert_eq!(AgentErrorKind::NotOpen, agent.chats().unwrap_err().kind);
    agent.refresh_status();
    assert_eq!(0, retries(), "the store cannot be opened");
    *pause.lock().unwrap() = None;
    agent.refresh_status();
    assert_eq!(1, retries());
    agent.refresh_status();
    assert_eq!(0, retries(), "once per failed load");
    agent.shutdown();
}

#[test]
fn bench_undo_refreshes_cached_settings_s17_5_04() {
    let _why = br_testwhy::why!("S17-5-04 (bcd1132): Bench Undo left UI cached settings stale; bench_undo must follow with settings get");
    let server = FakeLineServer::new(|_| ok("{}"));
    let (tx, _rx) = async_channel::unbounded();
    let agent = PipeAgent::with_pipe(server.name.clone(), PipeTrust::OwnProcess, std::path::PathBuf::new(), tx);
    agent.bench_undo().unwrap();
    let received = server.received();
    let undo = received.iter().position(|l| l == "bench undo").expect("bench undo sent");
    assert!(received[undo + 1..].iter().any(|l| l == "settings get"), "{received:?}");
    agent.shutdown();
}

#[test]
fn the_first_lock_state_after_a_start_is_not_a_new_lock_n71() {
    let _why = br_testwhy::why!("0.7.1 hand check: the first press of the search shortcut opened a window that closed at once; it opens before the first answer of the agent, starts as unlocked, and took 'locked' for a new lock. The first answer is marked, later locks are not");
    let run = |states: &'static [bool]| {
        let at = AtomicUsize::new(0);
        let server = FakeLineServer::new(move |l| {
            if l != "status" {
                return ok("null");
            }
            let mut s: serde_json::Value = serde_json::from_str(
                r#"{"capturing":false,"paused":false,"locked":false,"audio":{"system":false,"mic":false},"queue":{"pending":0},"device":"NPU","store":{"rows":0,"bytes":0,"thumbBytes":0,"pendingEmbeddings":0,"vectors":0},"retentionDays":30,"warnings":[],"userPaused":false}"#,
            )
            .unwrap();
            s["locked"] = states[at.fetch_add(1, Ordering::SeqCst).min(states.len() - 1)].into();
            ok(&s.to_string())
        });
        let (tx, rx) = async_channel::unbounded();
        let agent = PipeAgent::with_pipe(server.name.clone(), PipeTrust::OwnProcess, std::path::PathBuf::new(), tx);
        for _ in states {
            agent.refresh_status();
        }
        agent.shutdown();
        let mut seen = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let PipeUiEvent::LockedChanged { locked, first } = ev {
                seen.push((locked, first));
            }
        }
        seen
    };
    assert_eq!(vec![(true, true), (false, false), (true, false)], run(&[true, false, true]));
    assert_eq!(vec![(true, false)], run(&[false, true]));
}

#[test]
fn rule_names_go_to_the_agent_as_json_strings() {
    let _why = br_testwhy::why!("s20 E14: the page sent rule names as plain words, so names with quotes, brackets or other letters were refused and the switch jumped back; names travel as JSON strings");
    let server = FakeLineServer::new(|_| ok("null"));
    let (tx, _rx) = async_channel::unbounded();
    let agent = PipeAgent::with_pipe(server.name.clone(), PipeTrust::OwnProcess, std::path::PathBuf::new(), tx);
    agent.gate_enable("Đóng \"cửa\"", false).unwrap();
    agent.gate_while_locked("Lamp 1", false).unwrap();
    let _ = agent.gate_run("Lamp 1", true);
    let _ = agent.gate_history("Lamp 1");
    assert_eq!(
        vec![
            r#"gate disable "Đóng \"cửa\"""#,
            r#"gate hold-locked "Lamp 1""#,
            r#"gate dry-run "Lamp 1""#,
            r#"gate history "Lamp 1""#,
        ],
        server.received().iter().filter(|l| l.starts_with("gate")).collect::<Vec<_>>()
    );
    agent.shutdown();
}

#[test]
fn a_cancelled_model_download_asks_the_agent_if_it_still_runs_h20() {
    let _why = br_testwhy::why!("H20 review: after Cancel the page was free while the agent still wound down, so the next download failed as already running; the models list is read again also when the stream ends early");
    let list = r#"{"modelsDir":"","repo":"","revision":"","components":[],"fullBytes":0,"minimalBytes":0,"freeBytes":0,"downloading":true}"#;
    let progress = serde_json::to_string(&br_contracts::ModelsProgress {
        phase: "downloading".to_string(),
        done_bytes: 1,
        total_bytes: 10,
        file: None,
        error: None,
    })
    .unwrap();
    let server = FakeLineServer::new(move |l| ok(if l == "models list" { list } else { &progress }));
    let (tx, _rx) = async_channel::unbounded();
    let agent = PipeAgent::with_pipe(server.name.clone(), PipeTrust::OwnProcess, std::path::PathBuf::new(), tx);
    let source = br_core::CancelSource::new();
    let ct = source.token();
    assert!(agent.models_download_stream("full", &|_| source.cancel(), &ct).is_err());
    assert!(agent.models_list().downloading, "{:?}", server.received());
    agent.shutdown();
}

#[test]
fn a_download_the_agent_started_has_progress_and_cancel_h22() {
    let _why = br_testwhy::why!("H22: a model download the agent started showed no progress and could not be stopped; the window reads agentDownload.progress from the models list and sends 'models cancel'");
    let list = |more: &str| format!(r#"{{"modelsDir":"","repo":"","revision":"","components":[],"fullBytes":0,"minimalBytes":0,"freeBytes":0,"downloading":true{more}}}"#);
    let running = list(r#","agentDownload":{"target":"lite","progress":{"phase":"downloading","doneBytes":3,"totalBytes":10}}"#);
    let ended = list("");
    let server = FakeLineServer::new(move |l| ok(if l == "models cancel" { &ended } else { &running }));
    let (tx, _rx) = async_channel::unbounded();
    let agent = PipeAgent::with_pipe(server.name.clone(), PipeTrust::OwnProcess, std::path::PathBuf::new(), tx);
    let d = agent.try_refresh_models_list().unwrap().agent_download.expect("progress");
    assert_eq!("lite", d.target);
    let p = d.progress;
    assert_eq!((3, 10), (p.done_bytes, p.total_bytes));
    assert!(agent.models_cancel().unwrap().agent_download.is_none());
    assert!(server.received().iter().any(|l| l == "models cancel"));
    agent.shutdown();
}

#[test]
fn a_closed_dialog_ends_the_connection_of_its_presence_check_ui_5() {
    let _why = br_testwhy::why!("UI-5: a cancelled change left the Windows prompt open, and confirming it counted as a fresh presence check; the check has its own connection, which ends when the dialog is closed");
    let (asked_tx, asked) = std::sync::mpsc::channel();
    let server = FakeLineServer::new(move |l| {
        if l == "confirm-presence secret" {
            asked_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_secs(5));
        }
        ok("null")
    });
    let (tx, _rx) = async_channel::unbounded();
    let agent = PipeAgent::with_pipe(server.name.clone(), PipeTrust::OwnProcess, std::path::PathBuf::new(), tx);
    let source = br_core::CancelSource::new();
    let ct = source.token();
    std::thread::scope(|s| {
        let check = s.spawn(|| agent.confirm_presence_until(Some("secret"), &ct));
        asked.recv_timeout(Duration::from_secs(5)).unwrap();
        let start = std::time::Instant::now();
        source.cancel();
        assert!(check.join().unwrap().is_err());
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    });
    assert_eq!(AgentErrorKind::None, agent.connection_state(), "a cancelled check is no lost agent");
    agent.shutdown();
}

#[test]
fn an_export_to_a_full_drive_says_so() {
    let _why = br_testwhy::why!("r-s21c-071 N5: an export that did not fit on the drive only said that it failed, so the user could not know what to do; the text names the full drive");
    let shown = |code: i32| {
        let e = std::io::Error::from_raw_os_error(code);
        crate::mock::friendly_server_error(Some(br_core::ipc::CommandProcessor::export_io_error(&e)))
    };
    for code in [112, 39] {
        assert_eq!("The drive you are exporting to is full, so nothing was exported.", shown(code), "{code}");
    }
    assert!(!shown(5).contains("full"), "access denied is another cause");
}

#[test]
fn a_settings_save_on_a_full_drive_says_so() {
    let _why = br_testwhy::why!("0.8.0 round 5: a setting that could not be saved showed 'settings.json could not be written' in English and did not name the full drive; both causes have their own translated text");
    let shown = |code: i32| {
        let e = std::io::Error::from_raw_os_error(code);
        crate::mock::friendly_server_error(Some(br_core::SettingsStore::write_error(&e)))
    };
    for code in [112, 39] {
        assert!(shown(code).contains("the drive is full"), "{code}: {}", shown(code));
    }
    assert!(!shown(5).contains("full") && !shown(5).contains("settings.json"), "{}", shown(5));
}

#[test]
fn an_agent_out_of_reach_does_not_say_there_is_no_recovery_code_n2() {
    let _why = br_testwhy::why!("N2: with the agent out of reach the locked page read the code status as none and kept it, so the way in with a recovery code stayed away; no answer is unknown, only the agent says there is no code");
    let (tx, _rx) = async_channel::unbounded();
    let missing = format!("br-ui-test-none-{}", std::process::id());
    let agent = PipeAgent::with_pipe(missing, PipeTrust::OwnProcess, std::path::PathBuf::new(), tx.clone());
    assert_eq!(None, agent.recovery_status_checked().map(|r| r.set));
    agent.shutdown();
    for (reply, set) in [(r#"{"set":true,"retryAfterS":0}"#, true), (r#"{"set":false,"retryAfterS":0}"#, false)] {
        let server = FakeLineServer::new(move |_| ok(reply));
        let agent = PipeAgent::with_pipe(server.name.clone(), PipeTrust::OwnProcess, std::path::PathBuf::new(), tx.clone());
        assert_eq!(Some(set), agent.recovery_status_checked().map(|r| r.set));
        agent.shutdown();
    }
}

#[test]
fn a_new_passphrase_is_asked_twice_also_after_hello_was_missing_p3() {
    let _why = br_testwhy::why!("0.7.0 review P3: without a key, an empty try to unlock on a PC without Windows Hello but with an unlock password turned the page into one password box, and the text typed there became the new passphrase");
    let server = FakeLineServer::new(|l| match l {
        "status" => ok(r#"{"capturing":false,"paused":false,"locked":true,"audio":{"system":false,"mic":false},"queue":{"pending":0},"device":"NPU","store":{"rows":0,"bytes":0,"thumbBytes":0,"pendingEmbeddings":0,"vectors":0},"retentionDays":30,"warnings":[],"userPaused":false,"unlockNeeds":"newpassphrase"}"#),
        "unlock" => Some(serde_json::json!({ "ok": false, "error": crate::mock::AgentErrors::HELLO_MISSING }).to_string()),
        _ => ok("null"),
    });
    let (tx, _rx) = async_channel::unbounded();
    let agent = PipeAgent::with_pipe(server.name.clone(), PipeTrust::OwnProcess, std::path::PathBuf::new(), tx);
    agent.refresh_status();
    assert!(agent.unlock(None).is_err());
    assert!(agent.password_fallback());
    assert_eq!(crate::mock::EffectiveUnlockMode::NewPassphrase, crate::mock::effective_unlock_mode(agent.as_ref()));
    agent.shutdown();
}

#[test]
fn the_bypass_line_is_what_the_agent_reads() {
    let _why = br_testwhy::why!("0.8.0 D-27 verified 2026-12-24: the window sends features, minutes and longConfirmed; BypassRequest refuses unknown fields, so a renamed one would turn nothing on");
    let line = super::pipe::bypass_on_line(&br_contracts::bypass::BypassFeature::ALL, 0, true);
    let request: br_contracts::bypass::BypassRequest = serde_json::from_str(line.strip_prefix("bypass ").unwrap()).unwrap();
    assert_eq!(Some(br_contracts::bypass::BypassFeature::ALL.to_vec()), br_contracts::bypass::parse_bypass_features(&request.features));
    assert_eq!((0, true), (request.minutes, request.long_confirmed));
}

#[test]
fn saving_a_replay_does_not_hold_up_other_requests_r5_8() {
    let _why = br_testwhy::why!("r5 8 (0.8.0): saving a replay used the window's shared connection, so every other request waited up to 2 s for it; it has a connection of its own");
    let server = FakeLineServer::new(|line| {
        if line == "replay save" {
            std::thread::sleep(Duration::from_millis(1500));
            return Some(Envelope::error("Replay is not running."));
        }
        ok(r#"{"items":[]}"#)
    });
    let (tx, _rx) = async_channel::unbounded();
    let agent = PipeAgent::with_pipe(server.name.clone(), PipeTrust::OwnProcess, std::path::PathBuf::new(), tx);
    agent.replays().unwrap();
    let saving = agent.clone();
    let save = std::thread::spawn(move || saving.save_replay().is_err());
    while !server.received().iter().any(|l| l == "replay save") {
        std::thread::sleep(Duration::from_millis(5));
    }
    let started = std::time::Instant::now();
    agent.replays().unwrap();
    let waited = started.elapsed();
    assert!(save.join().unwrap());
    agent.shutdown();
    println!("waited {} ms", waited.as_millis());
    assert!(waited < Duration::from_millis(1000), "waited {waited:?}");
}
