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
use super::pipe::{AgentExitWatch, PipeAgent};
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
    let server = FakeLineServer::new(|line| if line == "pause" { None } else { ok("{}") });
    let c = server.client();
    assert!(c.send("status", &none()).ok);
    let r = c.send("pause", &none());
    assert_eq!(r.kind, AgentErrorKind::NotRunning);
    assert_eq!(server.received().iter().filter(|l| *l == "pause").count(), 1);
}

#[test]
fn update_status_is_read_only_and_retries_after_agent_restart_s8_13() {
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
    let r = WireAgentApi::new(&c).update_status(&none()).expect("retried");
    assert_eq!(r.current_version, "0.3.0-dev");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_slow_request_does_not_block_the_next_one_on_the_main_client() {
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
    assert!(AgentClient::is_session_bound("purge confirm abc"));
    assert!(AgentClient::is_session_bound("purge all"));
    assert!(!AgentClient::is_session_bound("bench cancel"));
    assert!(!AgentClient::is_session_bound("settings set {}"));
}

#[test]
fn one_shot_falls_back_to_the_main_connection_when_the_pipe_is_busy() {
    let server = FakeLineServer::new(|_| ok(r#"{"count":0,"truncated":false,"tookMs":1,"results":[]}"#));
    let main = Arc::new(server.client());
    let classified = Arc::new(Mutex::new(Vec::new()));
    let cl = classified.clone();
    let busy = OneShotClient::new(
        || {
            AgentClient::with_timeout(
                format!("BetterRecall.nobody.{:x}", rand_suffix()),
                PipeTrust::OwnProcess,
                100,
            )
        },
        Some(main),
    )
    .with_classified_cb(Arc::new(move |k| cl.lock().unwrap().push(k)));
    assert!(busy.send("search {}", &none()).ok);
    assert!(classified.lock().unwrap().is_empty());
    assert_eq!(busy.send("pause", &none()).kind, AgentErrorKind::NotRunning);
    assert!(!server.received().iter().any(|l| l == "pause"));
}

#[test]
fn status_reply_parses_into_the_ui_status() {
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
    let st = WireAgentApi::new(&c).status(&none()).expect("status");
    assert!(st.paused);
    assert_eq!(st.pause_reason.as_deref(), Some("keylost"));
    assert_eq!(st.queue.pending, 3);
    assert_eq!(st.store.rows, 823);
    assert_eq!(st.warnings, vec!["ocr-failing".to_string()]);
}

#[test]
fn capture_recheck_sends_the_verb_and_parses_the_reply() {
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
    assert_eq!(
        serde_json::json!({"mcp": {"tools": {"get_images": true}}}),
        crate::agent::convert::single_setting_json("mcp.tools.get_images", serde_json::json!(true))
            .unwrap()
    );
    assert_eq!(
        serde_json::json!({"ai": {"bypassPermissions": false}}),
        crate::agent::convert::single_setting_json("ai.bypassPermissions", serde_json::json!(false))
            .unwrap()
    );
    assert!(crate::agent::convert::single_setting_json("mcp..x", serde_json::json!(1)).is_none());
}

#[test]
fn every_no_unlock_method_answer_opens_the_delete_everything_fallback() {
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
fn bench_undo_refreshes_cached_settings_s17_5_04() {
    let server = FakeLineServer::new(|_| ok("{}"));
    let (tx, _rx) = async_channel::unbounded();
    let agent = PipeAgent::with_pipe(server.name.clone(), PipeTrust::OwnProcess, std::path::PathBuf::new(), tx);
    agent.bench_undo().unwrap();
    let received = server.received();
    let undo = received.iter().position(|l| l == "bench undo").expect("bench undo sent");
    assert!(received[undo + 1..].iter().any(|l| l == "settings get"), "{received:?}");
    agent.shutdown();
}
