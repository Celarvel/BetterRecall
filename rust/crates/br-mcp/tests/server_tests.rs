// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::cell::RefCell;
use std::io::{self, BufReader, Cursor, Read};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use br_contracts::InstallLayout;
use br_mcp::{HostOptions, McpHost, McpPipe, McpServer, PipeAnswer, StaleState, is_server_role};
use serde_json::Value;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

static MUTEX_SEQ: AtomicU64 = AtomicU64::new(1);

struct TestMutex {
    name: String,
    handle: HANDLE,
}

impl TestMutex {
    fn create() -> Self {
        let seq = MUTEX_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            r"Local\BetterRecall.Test.McpSetup.{}.{seq}",
            std::process::id()
        );
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: wide is a NUL-terminated UTF-16 mutex name alive for the duration of the call.
        let handle = unsafe { CreateMutexW(None, true, PCWSTR(wide.as_ptr())) }
            .expect("CreateMutexW failed");
        Self { name, handle }
    }

    fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for TestMutex {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: self.handle is an owned mutex handle from CreateMutexW and checked non-invalid above.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

fn parse(line: Option<String>) -> Value {
    let s = line.expect("expected response line");
    serde_json::from_str(&s).expect("valid JSON response")
}

fn make_server(
    ok: bool,
    text: &str,
    sent: Rc<RefCell<Vec<String>>>,
) -> McpServer<impl FnMut(&str) -> PipeAnswer> {
    let text = text.to_string();
    McpServer::new(move |line: &str| {
        sent.borrow_mut().push(line.to_string());
        PipeAnswer {
            ok,
            text: text.clone(),
        }
    })
}

#[test]
fn legacy_initialize_negotiates() {
    let _why = br_testwhy::why!("documented: legacy MCP initialize negotiates supported protocol versions with 2025-11-25 fallback and advertises listChanged (agents.md 3.8)");
    for (asked, got) in [
        ("2025-11-25", "2025-11-25"),
        ("2025-06-18", "2025-06-18"),
        ("2024-11-05", "2024-11-05"),
        ("2099-01-01", "2025-11-25"),
    ] {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let mut s = make_server(true, r#"{"pong":true}"#, sent);
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"{asked}","capabilities":{{}},"clientInfo":{{"name":"t","version":"1"}}}}}}"#
        );
        let r = parse(s.handle(&req));
        assert_eq!(r["result"]["protocolVersion"].as_str(), Some(got));
        assert_eq!(
            r["result"]["capabilities"]["tools"]["listChanged"].as_bool(),
            Some(true)
        );
        assert_eq!(
            r["result"]["serverInfo"]["name"].as_str(),
            Some("betterrecall")
        );
    }
}

#[test]
fn notifications_get_no_reply_and_parse_errors_do() {
    let _why = br_testwhy::why!("documented: JSON-RPC 2.0 stdio host suppresses notification replies and returns -32700, -32601, and -32600 for invalid inputs (agents.md 3.8)");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_server(true, r#"{"pong":true}"#, sent);
    assert!(
        s.handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none()
    );
    assert_eq!(
        parse(s.handle("{nope"))["error"]["code"].as_i64(),
        Some(-32700)
    );
    assert_eq!(
        parse(s.handle(r#"{"jsonrpc":"2.0","id":"a","method":"resources/list"}"#))["error"]["code"]
            .as_i64(),
        Some(-32601)
    );
    assert_eq!(
        parse(s.handle("[1,2,3]"))["error"]["code"].as_i64(),
        Some(-32600)
    );
}

#[test]
fn tools_list_is_one_line_with_the_default_tools() {
    let _why = br_testwhy::why!("documented: PRIVACY fallback (server.rs) exposes only the 9 default-on tools on one JSON line and never opt-in tools when agent tools query fails (agents.md 3.8)");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_server(true, r#"{"pong":true}"#, sent);
    let line = s
        .handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
        .expect("tools/list reply");
    assert!(!line.contains('\n'));
    let v: Value = serde_json::from_str(&line).expect("valid JSON");
    let names: Vec<&str> = v["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "search_history",
            "get_capture",
            "recall_status",
            "app_timeline",
            "list_apps",
            "get_transcript",
            "list_replays",
            "capture_neighbors",
            "wiki",
            "lock"
        ]
    );
}

#[test]
fn tools_list_follows_agent_switches_and_announces_changes() {
    let _why = br_testwhy::why!("documented: MCP server syncs agent tool switches, forwards client name and untrusted note (PRIVACY), and emits tools/list_changed on poll (agents.md 3.8)");
    let enabled = Rc::new(RefCell::new(
        r#"["search_history","save_replay"]"#.to_string(),
    ));
    let sent = Rc::new(RefCell::new(Vec::<String>::new()));
    let (en, se) = (Rc::clone(&enabled), Rc::clone(&sent));
    let mut s = McpServer::new(move |line: &str| {
        se.borrow_mut().push(line.to_string());
        if line == "tools" {
            PipeAnswer::ok(format!(
                r#"{{"enabled":{},"fullImages":false,"bypassPermissions":false}}"#,
                en.borrow()
            ))
        } else {
            PipeAnswer::ok(r#"{"id":"r1"}"#)
        }
    });
    assert!(
        s.poll().is_none(),
        "no list served yet: nothing to announce"
    );
    let _ = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"Claude Desktop","version":"1"}}}"#,
    ));
    let list = parse(s.handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#));
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names, vec!["search_history", "save_replay"]);

    let r = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"save_replay","arguments":{}}}"#,
    ));
    let call: Value = serde_json::from_str(
        sent.borrow()
            .last()
            .unwrap()
            .strip_prefix("tool ")
            .expect("tool verb"),
    )
    .unwrap();
    assert_eq!(call["name"], "save_replay");
    assert_eq!(call["client"], "Claude Desktop");
    assert_eq!(r["result"]["isError"], false);
    assert_eq!(
        r["result"]["content"][1]["text"].as_str(),
        Some(betterrecall_mcp_untrusted_note())
    );

    assert!(s.poll().is_none(), "polled too soon");
    *enabled.borrow_mut() = r#"["search_history"]"#.to_string();
    std::thread::sleep(br_mcp::server::LIST_POLL);
    let note: Value = serde_json::from_str(&s.poll().expect("list_changed")).unwrap();
    assert_eq!(note["method"], "notifications/tools/list_changed");
    std::thread::sleep(br_mcp::server::LIST_POLL);
    assert!(s.poll().is_none());
}

fn betterrecall_mcp_untrusted_note() -> &'static str {
    br_mcp::server::UNTRUSTED_NOTE
}

#[test]
fn a_guide_page_arrives_as_plain_text_u7() {
    let _why = br_testwhy::why!("verified behavior: the wiki tool gives the Markdown once, not as JSON text plus a structured copy, and without the note about captured text (0.8.0 U7)");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_server(true, r##"{"text":"# Page\nline"}"##, Rc::clone(&sent));
    let r = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"wiki","arguments":{"page":"search"}}}"#,
    ));
    let request: Value = serde_json::from_str(sent.borrow().last().unwrap().strip_prefix("tool ").unwrap()).unwrap();
    assert_eq!(request, serde_json::json!({"name": "wiki", "args": {"page": "search"}}));
    assert_eq!(r["result"]["content"], serde_json::json!([{"type": "text", "text": "# Page\nline"}]));
    assert!(r["result"].get("structuredContent").is_none());
    assert_eq!(r["result"]["isError"].as_bool(), Some(false));
}

#[test]
fn tool_calls_map_to_pipe_verbs() {
    let _why = br_testwhy::why!("documented: MCP tool calls map to agent search/get/status verbs, strip unknown args, validate required params, and return -32602 for unknown tools (agents.md 3.8)");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_server(true, r#"{"count":0}"#, Rc::clone(&sent));

    let r = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search_history","arguments":{"q":"acme","limit":5,"evil":"x"}}}"#,
    ));
    let sent_search = sent.borrow().last().expect("search call").clone();
    let sent_json: Value =
        serde_json::from_str(sent_search.strip_prefix("search ").expect("search verb"))
            .expect("valid search json");
    assert_eq!(sent_json["q"].as_str(), Some("acme"));
    assert_eq!(sent_json["limit"].as_u64(), Some(5));
    assert!(sent_json.get("evil").is_none());
    assert!(sent_json.get("offset").is_none());
    assert!(sent_json["to"].as_str().is_some_and(|s| s.ends_with('Z')));
    assert_eq!(r["result"]["isError"].as_bool(), Some(false));
    assert_eq!(
        r["result"]["content"][0]["text"].as_str(),
        Some(r#"{"count":0}"#)
    );

    let _ = s.handle(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_capture","arguments":{"id":"s_01ABC"}}}"#,
    );
    assert_eq!(
        sent.borrow().last().map(String::as_str),
        Some("get s_01ABC")
    );

    let _ = s.handle(
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"recall_status"}}"#,
    );
    assert_eq!(sent.borrow().last().map(String::as_str), Some("status"));

    let bad = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"get_capture","arguments":{"id":"a b"}}}"#,
    ));
    assert_eq!(bad["result"]["isError"].as_bool(), Some(true));
    assert_eq!(sent.borrow().len(), 3);

    let missing_q = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"search_history","arguments":{}}}"#,
    ));
    assert_eq!(missing_q["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        missing_q["result"]["content"][0]["text"].as_str(),
        Some("Missing q.")
    );

    let unknown = parse(
        s.handle(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"purge"}}"#),
    );
    assert_eq!(unknown["error"]["code"].as_i64(), Some(-32602));
}

#[test]
fn pipe_errors_become_tool_errors() {
    let _why = br_testwhy::why!("documented: agent pipe errors such as Store is locked. must be returned as isError tool replies (agents.md 2.2, 3.8)");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_server(false, "Store is locked.", sent);
    let r = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"recall_status","arguments":{}}}"#,
    ));
    assert_eq!(r["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        r["result"]["content"][0]["text"].as_str(),
        Some("Store is locked.")
    );
}

#[test]
fn modern_requests_and_unsupported_version() {
    let _why = br_testwhy::why!("documented: modern 2026-07-28 MCP requests use _meta protocolVersion, server/discover, resultType complete, and -32022 for unsupported versions (agents.md 3.8)");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_server(true, r#"{"pong":true}"#, sent);
    let meta = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}"#;

    let d = parse(s.handle(&format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{{{meta}}}}}"#
    )));
    assert_eq!(d["result"]["resultType"].as_str(), Some("complete"));
    let supported: Vec<&str> = d["result"]["supportedVersions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(supported.contains(&"2026-07-28"));

    let call = parse(s.handle(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"recall_status",{meta}}}}}"#
    )));
    assert_eq!(call["result"]["resultType"].as_str(), Some("complete"));

    let e = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"1900-01-01"}}}"#,
    ));
    assert_eq!(e["error"]["code"].as_i64(), Some(-32022));
    assert_eq!(e["error"]["data"]["requested"].as_str(), Some("1900-01-01"));
}

#[test]
fn cjk_query_of_1024_characters_reaches_the_pipe_unescaped() {
    let _why = br_testwhy::why!("documented: MCP pipe requests use relaxed JSON encoding so 1024 CJK characters fit within the 4096-byte pipe line limit (agents.md 2.2)");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_server(true, "{}", Rc::clone(&sent));
    let q: String = std::iter::repeat_n('検', 1024).collect();
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"search_history","arguments":{{"q":"{q}"}}}}}}"#
    );
    let reply = s.handle(&req).expect("reply");
    assert!(!reply.contains("Request too long"));
    let sent_ref = sent.borrow();
    assert_eq!(sent_ref.len(), 1);
    assert!(sent_ref[0].contains(&q));
    assert!(sent_ref[0].len() < 4000);
}

#[test]
fn panicking_pipe_call_is_answered_with_internal_error() {
    let _why = br_testwhy::why!("documented: panicking pipe handler returns JSON-RPC -32603 for requests and nothing for notifications without terminating the MCP host loop (agents.md 3.8)");
    struct NeverStale;
    impl StaleState for NeverStale {
        fn is_stale_now(&self) -> bool {
            false
        }
        fn marked_stale(&self) -> bool {
            false
        }
        fn relayed(&self) -> bool {
            true
        }
    }

    let mut server = McpServer::new(|_| -> PipeAnswer { panic!("simulated pipe error") });
    let input = Cursor::new(
        b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"recall_status\"}}\n"
            .to_vec(),
    );
    let mut out = Vec::new();
    let code = McpHost::run(
        BufReader::new(input),
        &mut out,
        &mut server,
        &NeverStale,
        HostOptions::default(),
    );
    assert_eq!(code, 0);
    let v: Value = serde_json::from_slice(&out).expect("valid JSON");
    assert_eq!(v["id"].as_i64(), Some(2));
    assert_eq!(v["error"]["code"].as_i64(), Some(-32603));
    assert!(
        McpHost::internal_error(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none()
    );
}

#[test]
fn a_cancelled_request_stops_and_gets_no_answer_e7() {
    let _why = br_testwhy::why!("E7: notifications/cancelled was ignored, so an approval prompt stayed open up to 60 s and Allow still ran the tool; the reader cancels the running call, skips a waiting one, and neither is answered");
    struct WaitFor(Arc<AtomicBool>);
    impl Read for WaitFor {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            while !self.0.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(2));
            }
            Ok(0)
        }
    }
    struct Fresh(Arc<br_mcp::host::CallState>);
    impl StaleState for Fresh {
        fn is_stale_now(&self) -> bool {
            false
        }
        fn marked_stale(&self) -> bool {
            false
        }
        fn relayed(&self) -> bool {
            false
        }
        fn calls(&self) -> Arc<br_mcp::host::CallState> {
            self.0.clone()
        }
    }
    let state = Fresh(Arc::default());
    let calls = state.0.clone();
    let running = Arc::new(AtomicBool::new(false));
    let mut asked = 0;
    let mut server = McpServer::new(|_| {
        asked += 1;
        running.store(true, Ordering::Release);
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while asked == 1 && !calls.token().is_cancelled() && std::time::Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        PipeAnswer::ok("{}")
    });
    let call = |id: u32| format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\"params\":{{\"name\":\"recall_status\"}}}}\n");
    let cancel = |id: u32| format!("{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{{\"requestId\":{id}}}}}\n");
    let calls_in = Cursor::new([call(1), call(2), call(3)].concat().into_bytes());
    let cancels_in = Cursor::new([cancel(2), cancel(1)].concat().into_bytes());
    let input = calls_in.chain(WaitFor(running.clone())).chain(cancels_in);
    let mut out = Vec::new();
    let started = std::time::Instant::now();
    McpHost::run(BufReader::new(input), &mut out, &mut server, &state, HostOptions::default());
    drop(server);
    assert!(started.elapsed() < Duration::from_secs(8), "the running call did not stop");
    assert_eq!(asked, 2);
    let out = String::from_utf8(out).unwrap();
    assert!(out.lines().count() == 1 && out.contains("\"id\":3"), "{out}");
}

#[test]
fn stale_server_with_setup_mutex_relayed_exits_75_without_answering() {
    let _why = br_testwhy::why!("documented: LOCK setup mutex gate (host.rs) makes relayed MCP server exit 75 with no reply so the relay restarts and resends (agents.md 2.1, 3.8)");
    let mutex = TestMutex::create();
    let pipe = McpPipe::new(
        "BRtest.unused.pipe",
        r"C:\unused\BetterRecall.Agent.exe",
        mutex.name(),
        true,
    );
    assert!(pipe.is_stale());

    let pipe_ref = &pipe;
    let mut server = McpServer::new(|line| pipe_ref.call(line));
    let input = Cursor::new(
        b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"recall_status\"}}\n"
            .to_vec(),
    );
    let mut out = Vec::new();
    let code = McpHost::run(
        BufReader::new(input),
        &mut out,
        &mut server,
        &pipe,
        HostOptions::default(),
    );
    assert_eq!(code, InstallLayout::MCP_RESTART_EXIT_CODE);
    assert!(out.is_empty());
}

#[test]
fn stale_server_not_relayed_answers_updated_and_exits_75() {
    let _why = br_testwhy::why!("documented: non-relayed MCP server seeing the setup mutex replies with McpPipe::UPDATED and exits 75 (agents.md 3.8)");
    let mutex = TestMutex::create();
    let pipe = McpPipe::new(
        "BRtest.unused.pipe",
        r"C:\unused\BetterRecall.Agent.exe",
        mutex.name(),
        false,
    );

    let pipe_ref = &pipe;
    let mut server = McpServer::new(|line| pipe_ref.call(line));
    let line = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"recall_status\"}}\n";
    let input = Cursor::new(format!("{line}{line}").into_bytes());
    let mut out = Vec::new();
    let code = McpHost::run(
        BufReader::new(input),
        &mut out,
        &mut server,
        &pipe,
        HostOptions::default(),
    );
    assert_eq!(code, InstallLayout::MCP_RESTART_EXIT_CODE);
    let text = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1);
    let v: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(v["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        v["result"]["content"][0]["text"].as_str(),
        Some(McpPipe::UPDATED)
    );
}

#[test]
fn stale_server_relayed_exits_75_while_idle() {
    let _why = br_testwhy::why!("documented: relayed MCP server polls the setup mutex while idle and exits 75 so Setup finds the install folder free (agents.md 3.8)");
    struct BlockingReader {
        rx: mpsc::Receiver<Vec<u8>>,
        entered: Arc<AtomicBool>,
    }
    impl Read for BlockingReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.entered.store(true, Ordering::Release);
            match self.rx.recv() {
                Ok(data) => {
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    Ok(n)
                }
                Err(_) => Ok(0),
            }
        }
    }

    let stale_flag = Arc::new(AtomicBool::new(false));
    let reader_entered = Arc::new(AtomicBool::new(false));
    struct ToggleStale(Arc<AtomicBool>);
    impl StaleState for ToggleStale {
        fn is_stale_now(&self) -> bool {
            self.0.load(Ordering::Acquire)
        }
        fn marked_stale(&self) -> bool {
            false
        }
        fn relayed(&self) -> bool {
            true
        }
    }

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let flag_bg = Arc::clone(&stale_flag);
    let entered_bg = Arc::clone(&reader_entered);
    let bg = thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !entered_bg.load(Ordering::Acquire) {
            if std::time::Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        flag_bg.store(true, Ordering::Release);
        let _ = done_rx.recv_timeout(Duration::from_secs(10));
        drop(tx);
    });

    let mut server = McpServer::new(|_| PipeAnswer::ok("{}"));
    let mut out = Vec::new();
    let code = McpHost::run(
        BufReader::new(BlockingReader {
            rx,
            entered: reader_entered,
        }),
        &mut out,
        &mut server,
        &ToggleStale(stale_flag),
        HostOptions {
            poll_interval: Duration::from_millis(25),
            ..HostOptions::default()
        },
    );
    let _ = done_tx.send(());
    let _ = bg.join();
    assert_eq!(code, InstallLayout::MCP_RESTART_EXIT_CODE);
    assert!(out.is_empty());
}

#[test]
fn is_server_role_detects_agent_exe() {
    let _why = br_testwhy::why!("documented: betterrecall-mcp.exe selects server role iff BetterRecall.Agent.exe sits beside it, else relay role (agents.md 3.8)");
    let base = std::env::var("BR_TEST_TMP")
        .ok()
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var("CARGO_TARGET_DIR")
                .ok()
                .filter(|v| !v.is_empty())
                .map(|d| std::path::PathBuf::from(d).join("test-tmp"))
        })
        .unwrap_or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| {
                    p.parent()
                        .and_then(|d| d.parent())
                        .map(|d| d.join("test-tmp"))
                })
                .expect("unable to determine cargo target dir for test temp folder")
        });
    let dir = base.join(format!(
        "mcp-role-{}-{}",
        std::process::id(),
        MUTEX_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(!is_server_role(&dir));
    std::fs::write(dir.join(InstallLayout::AGENT_EXE), b"").unwrap();
    assert!(is_server_role(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_utf8_line_does_not_end_mcp_session_f3() {
    let _why = br_testwhy::why!("175c6aa: invalid UTF-8 bytes on MCP stdin terminated the session; McpHost must read lossy UTF-8, return parse error, and keep serving");
    struct NeverStale;
    impl StaleState for NeverStale {
        fn is_stale_now(&self) -> bool {
            false
        }
        fn marked_stale(&self) -> bool {
            false
        }
        fn relayed(&self) -> bool {
            true
        }
    }

    let mut server = McpServer::new(|_| PipeAnswer::ok(r#"{"items":[]}"#));
    let mut raw_input = Vec::new();
    raw_input.extend_from_slice(
        br#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search_history","arguments":{"q":"caf"#,
    );
    raw_input.push(0xE9);
    raw_input.extend_from_slice(b"\"}}}\n");
    raw_input.extend_from_slice(b"{not-json-");
    raw_input.push(0xE9);
    raw_input.extend_from_slice(b"\n");
    raw_input.extend_from_slice(br#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#);
    raw_input.push(b'\n');

    let mut out = Vec::new();
    let code = McpHost::run(
        BufReader::new(Cursor::new(raw_input)),
        &mut out,
        &mut server,
        &NeverStale,
        HostOptions::default(),
    );
    assert_eq!(code, 0);
    let text = String::from_utf8(out).expect("UTF-8 output");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "expected 3 replies, got: {lines:?}");

    let r0: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(r0["id"].as_i64(), Some(2));

    let r1: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(r1["error"]["code"].as_i64(), Some(-32700));

    let r2: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(r2["id"].as_i64(), Some(3));
    assert_eq!(r2["result"], serde_json::json!({}));
}

fn make_search_pipe_server(
    total: usize,
    sent: Rc<RefCell<Vec<String>>>,
) -> McpServer<impl FnMut(&str) -> PipeAnswer> {
    McpServer::new(move |line: &str| {
        sent.borrow_mut().push(line.to_string());
        let json_part = line.strip_prefix("search ").expect("search verb");
        let req: Value = serde_json::from_str(json_part).expect("valid search json");
        let limit = req.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
        let offset = req.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let start = offset.min(total);
        let end = offset.saturating_add(limit).min(total);
        let results: Vec<Value> = (start..end)
            .map(|i| {
                serde_json::json!({
                    "id": format!("s_{i:03}"),
                    "ts": "2026-11-21T09:30:00Z",
                    "kind": "screen",
                    "app": "chrome.exe",
                    "title": format!("Hit {i}"),
                    "score": 0.9,
                    "snippet": format!("snippet {i}"),
                    "hasThumb": true,
                    "site": ""
                })
            })
            .collect();
        let has_more = end < total;
        let mut body = serde_json::json!({
            "count": results.len(),
            "truncated": false,
            "tookMs": 7,
            "results": results
        });
        if has_more {
            body.as_object_mut()
                .unwrap()
                .insert("hasMore".to_string(), Value::Bool(true));
        }
        PipeAnswer::ok(serde_json::to_string(&body).unwrap())
    })
}

#[test]
fn tools_list_output_schema_depends_on_protocol_version() {
    let _why = br_testwhy::why!("documented: tools/list includes outputSchema from MCP 2025-06-18 onward and strips it for 2024-11-05 and 2025-03-26 (agents.md 2.1, 3.8)");
    for ver in ["2025-06-18", "2025-11-25"] {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let mut s = make_server(true, "{}", sent);
        let _ = parse(s.handle(&format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"{ver}","capabilities":{{}},"clientInfo":{{"name":"t","version":"1"}}}}}}"#
        )));
        let list = parse(s.handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#));
        let tools = list["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 10);
        assert!(tools.iter().any(|t| t["name"] == "wiki" && t.get("outputSchema").is_none()), "the guide is plain text");
        for t in tools.iter().filter(|t| t["name"] != "wiki") {
            assert_eq!(
                t["outputSchema"]["type"].as_str(),
                Some("object"),
                "missing outputSchema for {} under {ver}",
                t["name"]
            );
        }
    }

    {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let mut s = make_server(true, "{}", sent);
        let list = parse(s.handle(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
        ));
        let tools = list["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 10);
        assert!(tools.iter().any(|t| t["name"] == "wiki" && t.get("outputSchema").is_none()), "the guide is plain text");
        for t in tools.iter().filter(|t| t["name"] != "wiki") {
            assert_eq!(t["outputSchema"]["type"].as_str(), Some("object"));
        }
    }

    for ver in ["2024-11-05", "2025-03-26"] {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let mut s = make_server(true, "{}", sent);
        let _ = parse(s.handle(&format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"{ver}","capabilities":{{}},"clientInfo":{{"name":"t","version":"1"}}}}}}"#
        )));
        let list = parse(s.handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#));
        let tools = list["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 10);
        for t in tools {
            assert!(
                t.get("outputSchema").is_none(),
                "unexpected outputSchema for {} under {ver}",
                t["name"]
            );
        }
    }
}

#[test]
fn search_history_paging_and_structured_content() {
    let _why = br_testwhy::why!("3228960: search_history must forward offset and client limit, anchor to on page 1, and emit structuredContent and nextCursor while hasMore");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_search_pipe_server(5, Rc::clone(&sent));

    let p1 = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_history","arguments":{"q":"invoice","limit":2}}}"#,
    ));
    assert_eq!(p1["result"]["isError"].as_bool(), Some(false));
    let p1_text: Value =
        serde_json::from_str(p1["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(p1["result"]["structuredContent"], p1_text);
    let ids1: Vec<&str> = p1_text["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids1, vec!["s_000", "s_001"]);
    assert_eq!(p1_text["count"].as_u64(), Some(2));
    assert_eq!(p1_text["hasMore"].as_bool(), Some(true));
    let c1 = p1_text["nextCursor"]
        .as_str()
        .expect("nextCursor on page 1")
        .to_string();

    let req1_json: Value =
        serde_json::from_str(sent.borrow()[0].strip_prefix("search ").unwrap()).unwrap();
    assert!(req1_json.get("cursor").is_none());
    assert!(req1_json.get("offset").is_none());
    assert_eq!(req1_json["limit"].as_u64(), Some(2));
    let anchor_to = req1_json["to"]
        .as_str()
        .expect("anchor to on page 1")
        .to_string();
    assert!(anchor_to.ends_with('Z'));

    let p2 = parse(s.handle(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"search_history","arguments":{{"q":"invoice","limit":2,"cursor":"{c1}"}}}}}}"#
    )));
    assert_eq!(p2["result"]["isError"].as_bool(), Some(false));
    let p2_text: Value =
        serde_json::from_str(p2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(p2["result"]["structuredContent"], p2_text);
    let ids2: Vec<&str> = p2_text["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids2, vec!["s_002", "s_003"]);
    assert_eq!(p2_text["count"].as_u64(), Some(2));
    let c2 = p2_text["nextCursor"]
        .as_str()
        .expect("nextCursor on page 2")
        .to_string();

    let req2_json: Value =
        serde_json::from_str(sent.borrow()[1].strip_prefix("search ").unwrap()).unwrap();
    assert!(req2_json.get("cursor").is_none());
    assert_eq!(req2_json["offset"].as_u64(), Some(2));
    assert_eq!(req2_json["limit"].as_u64(), Some(2));
    assert_eq!(req2_json["to"].as_str(), Some(anchor_to.as_str()));

    let p3 = parse(s.handle(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"search_history","arguments":{{"q":"invoice","limit":2,"cursor":"{c2}"}}}}}}"#
    )));
    assert_eq!(p3["result"]["isError"].as_bool(), Some(false));
    let p3_text: Value =
        serde_json::from_str(p3["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(p3["result"]["structuredContent"], p3_text);
    let ids3: Vec<&str> = p3_text["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids3, vec!["s_004"]);
    assert_eq!(p3_text["count"].as_u64(), Some(1));
    assert!(p3_text.get("nextCursor").is_none());

    let req3_json: Value =
        serde_json::from_str(sent.borrow()[2].strip_prefix("search ").unwrap()).unwrap();
    assert!(req3_json.get("cursor").is_none());
    assert_eq!(req3_json["offset"].as_u64(), Some(4));
    assert_eq!(req3_json["limit"].as_u64(), Some(2));
    assert_eq!(req3_json["to"].as_str(), Some(anchor_to.as_str()));
}

#[test]
fn search_history_omits_limit_by_default_and_reuses_anchor_to() {
    let _why = br_testwhy::why!("3228960: search_history must omit limit when unset so the agent uses ipc.defaultResults, and reuse page 1 anchor to across cursor pages");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_search_pipe_server(25, Rc::clone(&sent));

    let p1 = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_history","arguments":{"q":"invoice"}}}"#,
    ));
    assert_eq!(p1["result"]["isError"].as_bool(), Some(false));
    let req1: Value =
        serde_json::from_str(sent.borrow()[0].strip_prefix("search ").unwrap()).unwrap();
    assert!(
        req1.get("limit").is_none(),
        "limit must not be defaulted: {req1}"
    );
    let anchor = req1["to"].as_str().expect("anchor to").to_string();

    let c1 = p1["result"]["structuredContent"]["nextCursor"]
        .as_str()
        .expect("nextCursor when hasMore is true")
        .to_string();

    let p2 = parse(s.handle(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"search_history","arguments":{{"q":"invoice","cursor":"{c1}"}}}}}}"#
    )));
    assert_eq!(p2["result"]["isError"].as_bool(), Some(false));
    let req2: Value =
        serde_json::from_str(sent.borrow()[1].strip_prefix("search ").unwrap()).unwrap();
    assert!(req2.get("limit").is_none());
    assert_eq!(req2["offset"].as_u64(), Some(20));
    assert_eq!(req2["to"].as_str(), Some(anchor.as_str()));
    assert!(
        p2["result"]["structuredContent"]
            .get("nextCursor")
            .is_none(),
        "no nextCursor when hasMore is false"
    );
}

#[test]
fn search_history_degraded_change_between_pages_returns_error() {
    let _why = br_testwhy::why!("3228960: search_history must reject a cursor if the agent's degraded state changed between pages so mixed-ranking results are not paged");
    let call_num = Rc::new(RefCell::new(0usize));
    let call_num_c = Rc::clone(&call_num);
    let mut s = McpServer::new(move |_line: &str| {
        let mut n = call_num_c.borrow_mut();
        *n += 1;
        let body = if *n == 1 {
            serde_json::json!({
                "count": 2,
                "truncated": false,
                "tookMs": 5,
                "results": [{"id": "s_1"}, {"id": "s_2"}],
                "degraded": "vector",
                "hasMore": true
            })
        } else {
            serde_json::json!({
                "count": 2,
                "truncated": false,
                "tookMs": 5,
                "results": [{"id": "s_3"}, {"id": "s_4"}],
                "hasMore": false
            })
        };
        PipeAnswer::ok(serde_json::to_string(&body).unwrap())
    });

    let p1 = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_history","arguments":{"q":"invoice","limit":2}}}"#,
    ));
    assert_eq!(p1["result"]["isError"].as_bool(), Some(false));
    let cursor = p1["result"]["structuredContent"]["nextCursor"]
        .as_str()
        .expect("nextCursor")
        .to_string();

    let p2 = parse(s.handle(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"search_history","arguments":{{"q":"invoice","limit":2,"cursor":"{cursor}"}}}}}}"#
    )));
    assert_eq!(p2["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        p2["result"]["content"][0]["text"].as_str(),
        Some("Search results changed; search again without cursor.")
    );
    assert!(p2["result"].get("structuredContent").is_none());
}

#[test]
fn invalid_and_mismatched_cursors_return_tool_error() {
    let _why = br_testwhy::why!("documented: malformed search_history cursors or cursors paired with a different query return Invalid cursor. without querying the agent (agents.md 3.8, 6)");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_search_pipe_server(5, Rc::clone(&sent));

    let p1 = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_history","arguments":{"q":"invoice","limit":2}}}"#,
    ));
    let cursor = p1["result"]["structuredContent"]["nextCursor"]
        .as_str()
        .expect("nextCursor")
        .to_string();

    let changed_q = parse(s.handle(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"search_history","arguments":{{"q":"other","limit":2,"cursor":"{cursor}"}}}}}}"#
    )));
    assert_eq!(changed_q["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        changed_q["result"]["content"][0]["text"].as_str(),
        Some("Invalid cursor.")
    );
    assert!(changed_q["result"].get("structuredContent").is_none());

    let garbage = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search_history","arguments":{"q":"invoice","cursor":"not-a-valid-cursor!"}}}"#,
    ));
    assert_eq!(garbage["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        garbage["result"]["content"][0]["text"].as_str(),
        Some("Invalid cursor.")
    );
    assert!(garbage["result"].get("structuredContent").is_none());

    assert_eq!(sent.borrow().len(), 1);
}

#[test]
fn agent_error_has_no_structured_content() {
    let _why = br_testwhy::why!("documented: MCP tool error responses must omit structuredContent (agents.md 3.8)");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_server(false, "Store is locked.", sent);
    let r = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"recall_status","arguments":{}}}"#,
    ));
    assert_eq!(r["result"]["isError"].as_bool(), Some(true));
    assert!(r["result"].get("structuredContent").is_none());
}

#[test]
fn legacy_2024_11_05_call_omits_structured_content() {
    let _why = br_testwhy::why!("documented: legacy 2024-11-05 MCP tool responses return text content only and omit structuredContent (agents.md 3.8)");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_search_pipe_server(3, sent);
    let _ = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
    ));
    let r = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search_history","arguments":{"q":"invoice","limit":2}}}"#,
    ));
    assert_eq!(r["result"]["isError"].as_bool(), Some(false));
    assert!(r["result"].get("structuredContent").is_none());
    let text_json: Value =
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text_json["count"].as_u64(), Some(2));
}

#[test]
fn search_history_input_schema_includes_replay_kind_s6_10() {
    let _why = br_testwhy::why!("S6-10 (2086149): replay was missing from search_history inputSchema kind enum; schema must expose screen, audio, and replay");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_server(true, r#"{"pong":true}"#, sent);
    let r = parse(s.handle(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#));
    let tools = r["result"]["tools"].as_array().unwrap();
    let search = tools
        .iter()
        .find(|t| t["name"].as_str() == Some("search_history"))
        .expect("search_history tool");
    let kinds: Vec<&str> = search["inputSchema"]["properties"]["kind"]["items"]["enum"]
        .as_array()
        .expect("kind enum")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(kinds, vec!["screen", "audio", "replay"]);
}

#[test]
fn image_tools_return_image_content_without_bytes_in_the_text() {
    let _why = br_testwhy::why!("documented: PRIVACY image tool replies (server.rs) strip base64 bytes from text JSON, add image block with dims, text note, and untrusted note (agents.md 3.8)");
    let mut s = McpServer::new(|line: &str| {
        if line == "tools" {
            return PipeAnswer::ok(
                r#"{"enabled":["get_images"],"fullImages":false,"bypassPermissions":false}"#,
            );
        }
        PipeAnswer::ok(
            r#"{"items":[{"id":"s1","ts":"2026-11-30T10:00:00Z","app":"chrome.exe","title":"Docs","image":{"id":"s1","mime":"image/jpeg","width":768,"height":432,"base64":"QUJD"}}],"skipped":0}"#,
        )
    });
    let r = parse(s.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_images","arguments":{"from":"2026-11-30T09:00:00Z"}}}"#,
    ));
    let content = r["result"]["content"].as_array().unwrap();
    let text = content[0]["text"].as_str().unwrap();
    assert!(!text.contains("QUJD"), "bytes stay out of the text: {text}");
    let list: Value = serde_json::from_str(text).unwrap();
    assert_eq!(768, list["items"][0]["width"]);
    assert_eq!("image", content[1]["type"]);
    assert_eq!("QUJD", content[1]["data"]);
    assert_eq!("image/jpeg", content[1]["mimeType"]);
    assert_eq!(
        Some(br_mcp::server::IMAGE_TEXT_NOTE),
        content[2]["text"].as_str()
    );
    assert_eq!(
        Some(br_mcp::server::UNTRUSTED_NOTE),
        content[3]["text"].as_str()
    );
}

#[test]
fn long_gate_calls_reach_the_pipe_and_refusals_name_the_limit() {
    let _why = br_testwhy::why!("s20 C12: gate_run promises a 60 KB payload but every request over 4000 bytes was answered with 'Request too long.' and no limit; tool calls use the shared 128 KB limit and the message names both sizes");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut s = make_server(true, "{}", Rc::clone(&sent));
    let mut call = |tool: &str, args: Value| {
        let req = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}});
        s.handle(&req.to_string()).expect("reply")
    };
    let reply = call("gate_run", serde_json::json!({"rule": "x", "payload": {"text": "y".repeat(59_000)}}));
    assert!(!reply.contains("too long"), "{reply}");
    assert_eq!(1, sent.borrow().len());
    let reply = call("search_history", serde_json::json!({"q": "y".repeat(5_000)}));
    assert!(reply.contains("limit 4096."), "{reply}");
    let reply = call("gate_set", serde_json::json!({"toml": "y".repeat(140_000)}));
    assert!(reply.contains("limit 131072."), "{reply}");
    assert_eq!(1, sent.borrow().len());
}

#[test]
fn a_failed_poll_keeps_the_last_tool_list_e12() {
    let _why = br_testwhy::why!("0.7.1 E12: one failed 5 s poll swapped the tool list for the default one and back; the last list from the agent stays, the default list is only for a first answer without the agent");
    let up = Rc::new(RefCell::new(false));
    let u = up.clone();
    let mut s = McpServer::new(move |_: &str| {
        if *u.borrow() {
            PipeAnswer::ok(r#"{"enabled":["search_history","gate_run"],"fullImages":false,"bypassPermissions":false}"#)
        } else {
            PipeAnswer::err(McpPipe::BUSY)
        }
    });
    let mut names = || {
        let list = parse(s.handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#));
        list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    let first = names();
    assert!(first.len() > 2 && !first.contains(&"gate_run".to_string()), "{first:?}");
    *up.borrow_mut() = true;
    assert_eq!(vec!["search_history", "gate_run"], names());
    *up.borrow_mut() = false;
    assert_eq!(vec!["search_history", "gate_run"], names());
    thread::sleep(br_mcp::server::LIST_POLL);
    assert_eq!(None, s.poll());
}

#[test]
fn a_full_mcp_pipe_is_reported_as_busy_e12() {
    let _why = br_testwhy::why!("0.7.1 E12: with all MCP pipe connections in use a tool call said BetterRecall is not running or MCP is off; it says busy now, and the MCP pipe takes 8 connections like the UI pipe");
    use br_core::ipc::pipe_server::{PipeKind, PipeServer};
    use br_core::{CancelToken, PipeClient, PipeConnectResult};
    let name = format!("BRtest.mcp.busy.{}", std::process::id());
    let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    let pipe = McpPipe::new(name.as_str(), exe.as_str(), "BRtest.no.such.mutex", false);
    assert_eq!(McpPipe::NOT_RUNNING, pipe.call("status").text);
    let server = PipeServer::new(
        &name,
        PipeKind::Mcp,
        |_| true,
        |_conn, ct| while !ct.wait_timeout(Duration::from_millis(20)) {},
        None,
    );
    server.start().unwrap();
    assert_eq!(8, server.max_instances());
    let mut held = Vec::new();
    for i in 0..8 {
        let (r, c) = PipeClient::connect(&name, &exe, 2000, &CancelToken::none());
        assert_eq!(PipeConnectResult::Ok, r, "client {i}");
        held.push(c);
    }
    assert_eq!(McpPipe::BUSY, pipe.call("status").text);
    drop(held);
    server.stop();
}

#[test]
fn null_arguments_count_as_not_given_s21_e12() {
    let _why = br_testwhy::why!("s21 E12: models that fill unused arguments with null got 'Invalid limit.' and similar errors; null is the same as leaving the argument out");
    let sent = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = sent.clone();
    let mut server = McpServer::new(move |line: &str| {
        log.lock().unwrap().push(line.to_string());
        PipeAnswer::ok(r#"{"results":[],"count":0,"hasMore":false}"#)
    });
    for (name, args) in [
        ("search_history", r#"{"q":"acme","limit":null,"from":null,"to":null,"app":null,"kind":null,"mode":null,"cursor":null}"#),
        ("get_transcript", r#"{"from":"2026-01-01T00:00:00Z","to":null,"source":null}"#),
    ] {
        let reply = server
            .handle(&format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#
            ))
            .unwrap();
        assert!(!reply.contains("Invalid"), "{reply}");
        let line = sent.lock().unwrap().last().cloned().expect("sent to the agent");
        assert!(!line.contains("null"), "{line}");
    }
}

#[test]
fn every_time_argument_says_what_a_time_without_an_offset_means() {
    let _why = br_testwhy::why!("sweep21 C12, r-s21c-071 N2: a time without an offset is read as UTC, but the from and to of get_images and the at of get_app_screenshot did not say so, so a client sent local time and got the wrong images");
    let names: Vec<&str> = br_contracts::mcp_tools::MCP_TOOLS.iter().map(|t| t.name).collect();
    let enabled = serde_json::to_string(&names).unwrap();
    let mut s = McpServer::new(move |_: &str| {
        PipeAnswer::ok(format!(r#"{{"enabled":{enabled},"fullImages":false,"bypassPermissions":false}}"#))
    });
    let list = parse(s.handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#));
    let mut seen = 0;
    for t in list["result"]["tools"].as_array().unwrap() {
        for (arg, p) in t["inputSchema"]["properties"].as_object().into_iter().flatten() {
            if p["format"] == "date-time" {
                seen += 1;
                let text = p["description"].as_str().unwrap_or_default();
                assert!(text.contains("UTC without an offset"), "{} {arg}: {text}", t["name"]);
            }
        }
    }
    assert!(seen >= 11, "{seen}");
}

struct Beside {
    calls: Arc<br_mcp::host::CallState>,
}

impl StaleState for Beside {
    fn is_stale_now(&self) -> bool {
        false
    }
    fn marked_stale(&self) -> bool {
        false
    }
    fn relayed(&self) -> bool {
        false
    }
    fn calls(&self) -> Arc<br_mcp::host::CallState> {
        self.calls.clone()
    }
}

fn tool_line(id: i64, name: &str) -> String {
    let args = if name == "search_history" { r#"{"q":"x"}"# } else { "{}" };
    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\"params\":{{\"name\":\"{name}\",\"arguments\":{args}}}}}\n")
}

fn run_beside(
    lines: Vec<(Duration, String)>,
    work: impl Fn(&str, &str, &br_core::CancelToken) + Send + Sync + 'static,
) -> Vec<i64> {
    use std::io::Write as _;
    let (reader, mut writer) = std::io::pipe().unwrap();
    let feed = thread::spawn(move || {
        for (wait, line) in lines {
            thread::sleep(wait);
            writer.write_all(line.as_bytes()).unwrap();
        }
    });
    let state = Beside { calls: Arc::default() };
    let calls = state.calls.clone();
    let mut server = McpServer::new(|_: &str| PipeAnswer::ok("{}"));
    let mut out = Vec::new();
    let code = McpHost::run_with(
        BufReader::new(reader),
        &mut out,
        &mut server,
        &state,
        HostOptions::default(),
        Some(Arc::new(move |key: &str, line: &str| {
            work(key, line, &calls.token_of(Some(key)));
            PipeAnswer::ok("{}")
        })),
    );
    feed.join().unwrap();
    assert_eq!(0, code);
    String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["id"].as_i64().unwrap()).collect()
}

#[test]
fn reads_run_beside_a_call_that_waits_and_changes_keep_their_order_e7() {
    let _why = br_testwhy::why!("E7: the MCP server ran one request at a time, so a call that waits for the user's answer held back every search; reads run side by side, at most READS_AT_ONCE, and calls that change or ask run one after the other in the order they came");
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let order = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let (now_in, most_in, order_in) = (now.clone(), most.clone(), order.clone());
    let mut lines = vec![(Duration::ZERO, tool_line(1, "get_images")), (Duration::ZERO, tool_line(2, "capture_app_now")), (Duration::ZERO, tool_line(3, "get_images"))];
    lines.extend((10..18).map(|id| (Duration::ZERO, tool_line(id, "search_history"))));
    lines.push((Duration::ZERO, "{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\"}\n".to_string()));
    let ids = run_beside(lines, move |key, _, _| {
        if key.len() == "n:1".len() {
            order_in.lock().unwrap().push(format!("+{key}"));
            thread::sleep(Duration::from_millis(400));
            order_in.lock().unwrap().push(format!("-{key}"));
        } else {
            most_in.fetch_max(now_in.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(30));
            now_in.fetch_sub(1, Ordering::SeqCst);
        }
    });
    assert_eq!(vec!["+n:1", "-n:1", "+n:2", "-n:2", "+n:3", "-n:3"], *order.lock().unwrap());
    assert_eq!(12, ids.len(), "all are answered before the end: {ids:?}");
    let at = |id: i64| ids.iter().position(|i| *i == id).unwrap();
    assert!((10..18).all(|id| at(id) < at(2)) && at(99) < at(1), "{ids:?}");
    assert!((2..=br_mcp::host::READS_AT_ONCE).contains(&most.load(Ordering::SeqCst)));
}

#[test]
fn a_read_does_not_overtake_a_change_sent_before_it() {
    let _why = br_testwhy::why!("review of ebe3d856: a search sent after lock or pause_capture could run before it and still read the history; a read waits for every change sent before it that decides what may be read, reads sent earlier go on");
    let ran = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let ran_in = ran.clone();
    let lines = [(1, "search_history"), (2, "get_images"), (3, "lock"), (4, "search_history"), (5, "recall_status")];
    let ids = run_beside(lines.map(|(id, name)| (Duration::ZERO, tool_line(id, name))).to_vec(), move |key, _, _| {
        ran_in.lock().unwrap().push(format!("+{key}"));
        thread::sleep(Duration::from_millis(if key == "n:1" { 500 } else { 150 }));
        ran_in.lock().unwrap().push(format!("-{key}"));
    });
    assert_eq!(5, ids.len());
    let ran = ran.lock().unwrap();
    let at = |what: &str| ran.iter().position(|r| r == what).unwrap();
    assert!(at("+n:4") > at("-n:3") && at("+n:5") > at("-n:3"), "{ran:?}");
    assert!(at("+n:3") > at("-n:2") && at("+n:3") < at("-n:1"), "{ran:?}");
}

#[test]
fn a_cancel_stops_only_the_named_call_e7() {
    let _why = br_testwhy::why!("E7: with calls side by side a cancel must reach the call it names, running or waiting, and no other");
    let ran = Arc::new(std::sync::Mutex::new(Vec::<(String, bool)>::new()));
    let ran_in = ran.clone();
    let cancel = |id: i64| format!("{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{{\"requestId\":{id}}}}}\n");
    let lines = vec![
        (Duration::ZERO, tool_line(1, "get_images")),
        (Duration::ZERO, tool_line(2, "get_images")),
        (Duration::ZERO, tool_line(3, "search_history")),
        (Duration::from_millis(200), cancel(2)),
        (Duration::ZERO, cancel(3)),
    ];
    let ids = run_beside(lines, move |key, _, ct| {
        let cancelled = ct.wait_timeout(Duration::from_millis(800));
        ran_in.lock().unwrap().push((key.to_string(), cancelled));
    });
    assert_eq!(vec![1], ids);
    assert_eq!(vec![("n:3".to_string(), true), ("n:1".to_string(), false)], *ran.lock().unwrap());
}
