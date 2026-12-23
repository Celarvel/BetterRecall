// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use br_contracts::InstallLayout;
use br_integrity::INTEGRITY_EXIT_CODE;
use br_mcp::relay::{reinit_request, restart_needs_list_changed};
use br_mcp::{
    ChildHandles, ChildWaiter, McpServer, PipeAnswer, RelayConfig, RelayDeps, StartError,
    message_id, resolve_install_dir, run_relay,
};
use serde_json::Value;

struct PipeBuf {
    data: VecDeque<u8>,
    closed: bool,
}

struct PipeWriter {
    inner: Arc<(Mutex<PipeBuf>, Condvar)>,
}

struct PipeReader {
    inner: Arc<(Mutex<PipeBuf>, Condvar)>,
}

fn mem_pipe() -> (PipeWriter, PipeReader) {
    let inner = Arc::new((
        Mutex::new(PipeBuf {
            data: VecDeque::new(),
            closed: false,
        }),
        Condvar::new(),
    ));
    (
        PipeWriter {
            inner: Arc::clone(&inner),
        },
        PipeReader { inner },
    )
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock().unwrap();
        if st.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
        }
        st.data.extend(buf);
        cv.notify_all();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for PipeWriter {
    fn drop(&mut self) {
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock().unwrap();
        st.closed = true;
        cv.notify_all();
    }
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock().unwrap();
        while st.data.is_empty() && !st.closed {
            st = cv.wait(st).unwrap();
        }
        if st.data.is_empty() {
            return Ok(0);
        }
        let n = buf.len().min(st.data.len());
        for slot in buf.iter_mut().take(n) {
            *slot = st.data.pop_front().unwrap();
        }
        Ok(n)
    }
}

struct ChannelWaiter {
    rx: mpsc::Receiver<i32>,
    exited: Option<i32>,
}

impl ChildWaiter for ChannelWaiter {
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        if let Some(code) = self.exited {
            return Ok(Some(code));
        }
        match self.rx.try_recv() {
            Ok(code) => {
                self.exited = Some(code);
                Ok(Some(code))
            }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.exited = Some(0);
                Ok(Some(0))
            }
        }
    }
}

fn script_child<F>(mut handler: F) -> ChildHandles
where
    F: FnMut(&str) -> (Option<String>, Option<i32>) + Send + 'static,
{
    let (stdin_w, stdin_r) = mem_pipe();
    let (mut stdout_w, stdout_r) = mem_pipe();
    let (exit_tx, exit_rx) = mpsc::channel();

    thread::spawn(move || {
        use std::io::BufRead;
        let mut reader = io::BufReader::new(stdin_r);
        let mut line = String::new();
        let code = loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break 0,
                Ok(_) => {
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    let (reply, exit) = handler(trimmed);
                    if let Some(r) = reply {
                        let _ = writeln!(stdout_w, "{r}");
                        let _ = stdout_w.flush();
                    }
                    if let Some(c) = exit {
                        break c;
                    }
                }
            }
        };
        drop(stdout_w);
        let _ = exit_tx.send(code);
    });

    ChildHandles {
        stdin: Box::new(stdin_w),
        stdout: Box::new(stdout_r),
        waiter: Box::new(ChannelWaiter {
            rx: exit_rx,
            exited: None,
        }),
    }
}

fn fast_config() -> RelayConfig {
    RelayConfig {
        mutex_poll: Duration::from_millis(20),
        mutex_max_wait: Duration::from_secs(5),
        mutex_grace: Duration::from_millis(500),
        child_poll: Duration::from_millis(10),
        restart_window: Duration::from_secs(60),
        max_restarts: 5,
    }
}

fn read_json_line(reader: &mut io::BufReader<PipeReader>) -> Value {
    use std::io::BufRead;
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("read reply");
    assert!(n > 0, "unexpected EOF from relay");
    serde_json::from_str(&line).expect("valid JSON line")
}

#[test]
fn message_id_tells_requests_from_responses() {
    let _why = br_testwhy::why!("documented: relay tracks pending calls by kind-prefixed JSON-RPC id (n:/s:), ignoring notifications and BOM/malformed lines (agents.md 3.8)");
    assert_eq!(
        message_id(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n", true),
        Some(("n:7".to_string(), "7".to_string()))
    );
    assert_eq!(
        message_id(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n", false),
        None
    );
    assert_eq!(
        message_id(b"{\"jsonrpc\":\"2.0\",\"id\":\"7\",\"result\":{}}\n", false),
        Some(("s:7".to_string(), "\"7\"".to_string()))
    );
    assert_eq!(
        message_id(
            b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            true
        ),
        None
    );
    assert_eq!(message_id(b"{nope\n", true), None);
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(b"{\"id\":1,\"method\":\"x\"}\n");
    assert_eq!(
        message_id(&bom, true),
        Some(("n:1".to_string(), "1".to_string()))
    );
    assert_eq!(
        message_id(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":5}\n", true),
        None
    );
    assert_eq!(
        message_id(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":5}\n", false),
        None
    );
}

#[test]
fn resolve_install_dir_order() {
    let _why = br_testwhy::why!("documented: relay resolves install dir in order --install, install.path/registry, then default, rejecting bare --install (agents.md 2.1, 3.8)");
    let args = vec![
        "--install".to_string(),
        r"C:\custom\br".to_string(),
        "--extra".to_string(),
    ];
    let (dir, rest) = resolve_install_dir(
        &args,
        || Some(PathBuf::from(r"C:\reg\br")),
        || PathBuf::from(r"C:\default\br"),
    )
    .unwrap();
    assert_eq!(dir, PathBuf::from(r"C:\custom\br"));
    assert_eq!(rest, vec!["--extra".to_string()]);

    let (dir, rest) = resolve_install_dir(
        &["--foo".to_string()],
        || Some(PathBuf::from(r"C:\reg\br")),
        || PathBuf::from(r"C:\default\br"),
    )
    .unwrap();
    assert_eq!(dir, PathBuf::from(r"C:\reg\br"));
    assert_eq!(rest, vec!["--foo".to_string()]);

    let (dir, _) = resolve_install_dir(&[], || None, || PathBuf::from(r"C:\default\br")).unwrap();
    assert_eq!(dir, PathBuf::from(r"C:\default\br"));

    assert!(
        resolve_install_dir(
            &["--install".to_string()],
            || None,
            || PathBuf::from(r"C:\default\br")
        )
        .is_err()
    );
}

#[test]
fn unanswered_requests_are_resent_after_exit_75_and_notifications_are_not() {
    let _why = br_testwhy::why!("documented: relay restarts server on exit 75 and resends only unanswered requests, never notifications (agents.md 2.1, 3.8)");
    let (mut client_w, relay_in) = mem_pipe();
    let (relay_out, client_r) = mem_pipe();
    let mut client_reader = io::BufReader::new(client_r);

    let second_saw = Arc::new(Mutex::new(Vec::<String>::new()));
    let second_saw_clone = Arc::clone(&second_saw);
    let generation = Arc::new(Mutex::new(0usize));

    let relay_thread = thread::spawn(move || {
        let mut stderr = Vec::new();
        run_relay(RelayDeps {
            client_in: relay_in,
            client_out: relay_out,
            stderr: &mut stderr,
            install_dir: PathBuf::from(r"C:\fake\install"),
            mutex_exists: || false,
            start_child: move |_: &Path| {
                let mut g = generation.lock().unwrap();
                *g += 1;
                if *g == 1 {
                    Ok(script_child(|line| {
                        let v: Value = serde_json::from_str(line).unwrap();
                        if v.get("id").is_none() {
                            return (None, None);
                        }
                        let id = v["id"].as_i64().unwrap();
                        if id == 1 {
                            (Some(r#"{"jsonrpc":"2.0","id":1,"result":{"ok":1}}"#.to_string()), None)
                        } else {
                            (None, Some(InstallLayout::MCP_RESTART_EXIT_CODE))
                        }
                    }))
                } else {
                    let seen = Arc::clone(&second_saw_clone);
                    Ok(script_child(move |line| {
                        seen.lock().unwrap().push(line.to_string());
                        let v: Value = serde_json::from_str(line).unwrap();
                        let id = v["id"].as_i64().unwrap();
                        (
                            Some(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"ok":2}}}}"#)),
                            None,
                        )
                    }))
                }
            },
            config: fast_config(),
        })
    });

    writeln!(client_w, r#"{{"jsonrpc":"2.0","id":1,"method":"ping"}}"#).unwrap();
    let r1 = read_json_line(&mut client_reader);
    assert_eq!(r1["id"].as_i64(), Some(1));

    writeln!(
        client_w,
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .unwrap();
    writeln!(client_w, r#"{{"jsonrpc":"2.0","id":2,"method":"ping"}}"#).unwrap();
    let r2 = read_json_line(&mut client_reader);
    assert_eq!(r2["id"].as_i64(), Some(2));
    assert_eq!(r2["result"]["ok"].as_i64(), Some(2));

    drop(client_w);
    let outcome = relay_thread.join().unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.restarts, 1);

    let saw = second_saw.lock().unwrap();
    assert_eq!(saw.len(), 1);
    assert!(saw[0].contains(r#""id":2"#));
}

#[test]
fn a_changing_request_that_ran_is_not_resent_and_a_cancelled_one_is_forgotten_e7_e14() {
    let _why = br_testwhy::why!("E14: after an update the relay sent every unanswered request again, so gate_run or save_replay ran twice; the server says when a changing tool starts and the relay answers it with result unknown. E7: a request the client cancelled stayed pending and was sent again");
    let (mut client_w, relay_in) = mem_pipe();
    let (relay_out, client_r) = mem_pipe();
    let mut client_reader = io::BufReader::new(client_r);
    let second_saw = Arc::new(Mutex::new(Vec::<String>::new()));
    let saw = Arc::clone(&second_saw);
    let generation = Arc::new(Mutex::new(0usize));

    let relay_thread = thread::spawn(move || {
        let mut stderr = Vec::new();
        run_relay(RelayDeps {
            client_in: relay_in,
            client_out: relay_out,
            stderr: &mut stderr,
            install_dir: PathBuf::from(r"C:\fake\install"),
            mutex_exists: || false,
            start_child: move |_: &Path| {
                let mut g = generation.lock().unwrap();
                *g += 1;
                let (first, saw) = (*g == 1, Arc::clone(&saw));
                Ok(script_child(move |line| {
                    let v: Value = serde_json::from_str(line).unwrap();
                    let Some(id) = v["id"].as_i64() else {
                        return (None, None);
                    };
                    if !first {
                        saw.lock().unwrap().push(line.to_string());
                        return (Some(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{}}}}"#)), None);
                    }
                    match id {
                        1 => (Some(format!(r#"{{"jsonrpc":"2.0","method":"{}","params":{{"requestId":1}}}}"#, br_mcp::host::STARTED_METHOD)), None),
                        3 => (None, Some(InstallLayout::MCP_RESTART_EXIT_CODE)),
                        _ => (None, None),
                    }
                }))
            },
            config: fast_config(),
        })
    });

    for line in [
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"gate_run"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"recall_status"}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#,
    ] {
        writeln!(client_w, "{line}").unwrap();
    }
    let unknown = read_json_line(&mut client_reader);
    assert_eq!(unknown["id"].as_i64(), Some(1), "{unknown}");
    assert!(unknown["error"]["message"].as_str().unwrap().contains("result is unknown"));
    assert_eq!(read_json_line(&mut client_reader)["id"].as_i64(), Some(3));
    drop(client_w);
    assert_eq!(relay_thread.join().unwrap().exit_code, 0);
    let saw = second_saw.lock().unwrap();
    assert!(saw.len() == 1 && saw[0].contains(r#""id":3"#), "{saw:?}");
}

#[test]
fn restart_waits_while_setup_mutex_exists() {
    let _why = br_testwhy::why!("documented: relay waits for the scoped setup mutex to clear before spawning the replacement MCP server after exit 75 (agents.md 2.1, 3.8)");
    let (mut client_w, relay_in) = mem_pipe();
    let (relay_out, client_r) = mem_pipe();
    let mut client_reader = io::BufReader::new(client_r);

    let mutex_held = Arc::new(AtomicBool::new(false));
    let mutex_check = Arc::clone(&mutex_held);
    let child1_exited = Arc::new(AtomicBool::new(false));
    let child1_exited_check = Arc::clone(&child1_exited);
    let child1_exited_child = Arc::clone(&child1_exited);
    let wait_polls = Arc::new(AtomicUsize::new(0));
    let wait_polls_bg = Arc::clone(&wait_polls);
    let started_count = Arc::new(Mutex::new(0usize));
    let started_ref = Arc::clone(&started_count);

    let relay_thread = thread::spawn(move || {
        let mut stderr = Vec::new();
        run_relay(RelayDeps {
            client_in: relay_in,
            client_out: relay_out,
            stderr: &mut stderr,
            install_dir: PathBuf::from(r"C:\fake\install"),
            mutex_exists: move || {
                let held = mutex_check.load(Ordering::Acquire);
                if held && child1_exited_check.load(Ordering::Acquire) {
                    wait_polls_bg.fetch_add(1, Ordering::AcqRel);
                }
                held
            },
            start_child: move |_: &Path| {
                let mut c = started_ref.lock().unwrap();
                *c += 1;
                if *c == 1 {
                    let exited = Arc::clone(&child1_exited_child);
                    Ok(script_child(move |_| {
                        exited.store(true, Ordering::Release);
                        (None, Some(InstallLayout::MCP_RESTART_EXIT_CODE))
                    }))
                } else {
                    Ok(script_child(|line| {
                        let v: Value = serde_json::from_str(line).unwrap();
                        let id = v["id"].as_i64().unwrap();
                        (
                            Some(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{}}}}"#)),
                            None,
                        )
                    }))
                }
            },
            config: fast_config(),
        })
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while *started_count.lock().unwrap() == 0 {
        assert!(std::time::Instant::now() < deadline, "first server never started");
        thread::sleep(Duration::from_millis(10));
    }
    mutex_held.store(true, Ordering::Release);
    writeln!(client_w, r#"{{"jsonrpc":"2.0","id":10,"method":"ping"}}"#).unwrap();

    let poll_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while wait_polls.load(Ordering::Acquire) < 2 {
        assert!(
            std::time::Instant::now() < poll_deadline,
            "relay never entered mutex wait loop"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(*started_count.lock().unwrap(), 1);

    mutex_held.store(false, Ordering::Release);
    let r = read_json_line(&mut client_reader);
    assert_eq!(r["id"].as_i64(), Some(10));

    drop(client_w);
    let outcome = relay_thread.join().unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.restarts, 1);
}

#[test]
fn non_75_exit_without_mutex_ends_relay_and_fails_pending() {
    let _why = br_testwhy::why!("documented: unexpected non-75 server exit without setup mutex fails pending calls with JSON-RPC -32603 and returns the server exit code (agents.md 3.8)");
    let (mut client_w, relay_in) = mem_pipe();
    let (relay_out, client_r) = mem_pipe();
    let mut client_reader = io::BufReader::new(client_r);

    let relay_thread = thread::spawn(move || {
        let mut stderr = Vec::new();
        run_relay(RelayDeps {
            client_in: relay_in,
            client_out: relay_out,
            stderr: &mut stderr,
            install_dir: PathBuf::from(r"C:\fake\install"),
            mutex_exists: || false,
            start_child: |_: &Path| Ok(script_child(|_| (None, Some(3)))),
            config: fast_config(),
        })
    });

    writeln!(client_w, r#"{{"jsonrpc":"2.0","id":9,"method":"ping"}}"#).unwrap();
    let r = read_json_line(&mut client_reader);
    assert_eq!(r["id"].as_i64(), Some(9));
    assert_eq!(r["error"]["code"].as_i64(), Some(-32603));
    assert!(
        r["error"]["message"]
            .as_str()
            .unwrap()
            .contains("stopped")
    );

    let outcome = relay_thread.join().unwrap();
    assert_eq!(outcome.exit_code, 3);
    assert_eq!(outcome.restarts, 0);
}

#[test]
fn non_75_exit_restarts_when_mutex_appeared_recently() {
    let _why = br_testwhy::why!("documented: non-75 server exit within grace after setup mutex appeared triggers relay restart and replays pending calls (agents.md 3.8)");
    let (mut client_w, relay_in) = mem_pipe();
    let (relay_out, client_r) = mem_pipe();
    let mut client_reader = io::BufReader::new(client_r);

    let mutex_held = Arc::new(AtomicBool::new(false));
    let mutex_check = Arc::clone(&mutex_held);
    let mutex_in_child = Arc::clone(&mutex_held);
    let mutex_observed = Arc::new(AtomicBool::new(false));
    let mutex_observed_bg = Arc::clone(&mutex_observed);
    let mutex_observed_child = Arc::clone(&mutex_observed);
    let generation = Arc::new(Mutex::new(0usize));

    let relay_thread = thread::spawn(move || {
        let mut stderr = Vec::new();
        run_relay(RelayDeps {
            client_in: relay_in,
            client_out: relay_out,
            stderr: &mut stderr,
            install_dir: PathBuf::from(r"C:\fake\install"),
            mutex_exists: move || {
                let held = mutex_check.load(Ordering::Acquire);
                if held {
                    mutex_observed_bg.store(true, Ordering::Release);
                }
                held
            },
            start_child: move |_: &Path| {
                let mut g = generation.lock().unwrap();
                *g += 1;
                if *g == 1 {
                    let mf = Arc::clone(&mutex_in_child);
                    let obs = Arc::clone(&mutex_observed_child);
                    Ok(script_child(move |_| {
                        mf.store(true, Ordering::Release);
                        let deadline = std::time::Instant::now() + Duration::from_secs(5);
                        while !obs.load(Ordering::Acquire) {
                            assert!(
                                std::time::Instant::now() < deadline,
                                "relay never observed setup mutex"
                            );
                            thread::sleep(Duration::from_millis(10));
                        }
                        mf.store(false, Ordering::Release);
                        (None, Some(1))
                    }))
                } else {
                    Ok(script_child(|line| {
                        let v: Value = serde_json::from_str(line).unwrap();
                        let id = v["id"].as_i64().unwrap();
                        (
                            Some(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"recovered":true}}}}"#)),
                            None,
                        )
                    }))
                }
            },
            config: fast_config(),
        })
    });

    writeln!(client_w, r#"{{"jsonrpc":"2.0","id":42,"method":"ping"}}"#).unwrap();
    let r = read_json_line(&mut client_reader);
    assert_eq!(r["id"].as_i64(), Some(42));
    assert_eq!(r["result"]["recovered"].as_bool(), Some(true));

    drop(client_w);
    let outcome = relay_thread.join().unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.restarts, 1);
}

#[test]
fn integrity_failure_exits_86_with_stderr_line() {
    let _why = br_testwhy::why!("documented: relay exits with code 86 and prints a stderr diagnostic when install integrity verification fails (agents.md 3.8)");
    let (_client_w, relay_in) = mem_pipe();
    let (relay_out, _client_r) = mem_pipe();
    let mut stderr = Vec::new();

    let outcome = run_relay(RelayDeps {
        client_in: relay_in,
        client_out: relay_out,
        stderr: &mut stderr,
        install_dir: PathBuf::from(r"C:\fake\install"),
        mutex_exists: || false,
        start_child: |_: &Path| Err(StartError::Integrity("tampered file".to_string())),
        config: fast_config(),
    });
    assert_eq!(outcome.exit_code, INTEGRITY_EXIT_CODE);
    let err = String::from_utf8(stderr).unwrap();
    assert!(err.starts_with("betterrecall-mcp: "));
    assert!(err.contains("tampered file"));
}

#[test]
fn piped_requests_before_eof_are_answered_even_if_child_starts_slowly_s6_2() {
    let _why = br_testwhy::why!("S6-2 (2086149): relay exited on client EOF and dropped piped requests; pending calls must flush and receive answers before shutdown");
    let (mut client_w, relay_in) = mem_pipe();
    let (relay_out, client_r) = mem_pipe();
    let mut client_reader = io::BufReader::new(client_r);

    writeln!(client_w, r#"{{"jsonrpc":"2.0","id":1,"method":"ping"}}"#).unwrap();
    writeln!(client_w, r#"{{"jsonrpc":"2.0","id":2,"method":"ping"}}"#).unwrap();
    drop(client_w);

    let generation = Arc::new(Mutex::new(0usize));
    let relay_thread = thread::spawn(move || {
        let mut stderr = Vec::new();
        run_relay(RelayDeps {
            client_in: relay_in,
            client_out: relay_out,
            stderr: &mut stderr,
            install_dir: PathBuf::from(r"C:\fake\install"),
            mutex_exists: || false,
            start_child: move |_: &Path| {
                thread::sleep(Duration::from_millis(80));
                let mut g = generation.lock().unwrap();
                *g += 1;
                if *g == 1 {
                    Ok(script_child(|line| {
                        let v: Value = serde_json::from_str(line).unwrap();
                        let id = v["id"].as_i64().unwrap();
                        if id == 1 {
                            (
                                Some(r#"{"jsonrpc":"2.0","id":1,"result":{"gen":1}}"#.to_string()),
                                None,
                            )
                        } else {
                            (None, Some(InstallLayout::MCP_RESTART_EXIT_CODE))
                        }
                    }))
                } else {
                    Ok(script_child(|line| {
                        let v: Value = serde_json::from_str(line).unwrap();
                        let id = v["id"].as_i64().unwrap();
                        (
                            Some(format!(
                                r#"{{"jsonrpc":"2.0","id":{id},"result":{{"gen":2}}}}"#
                            )),
                            None,
                        )
                    }))
                }
            },
            config: fast_config(),
        })
    });

    let r1 = read_json_line(&mut client_reader);
    assert_eq!(r1["id"].as_i64(), Some(1));
    assert_eq!(r1["result"]["gen"].as_i64(), Some(1));

    let r2 = read_json_line(&mut client_reader);
    assert_eq!(r2["id"].as_i64(), Some(2));
    assert_eq!(r2["result"]["gen"].as_i64(), Some(2));

    let outcome = relay_thread.join().unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.restarts, 1);
}

#[test]
fn legacy_protocol_version_preserved_across_relay_restart_s6_3() {
    let _why = br_testwhy::why!("S6-3 (2086149): relay restart lost legacy protocol version and emitted outputSchema; relay must replay initialize with negotiated version and clientInfo");
    let (mut client_w, relay_in) = mem_pipe();
    let (relay_out, client_r) = mem_pipe();
    let mut client_reader = io::BufReader::new(client_r);

    let generation = Arc::new(Mutex::new(0usize));
    let reinit_seen = Arc::new(Mutex::new(None::<Value>));
    let reinit_record = Arc::clone(&reinit_seen);
    let relay_thread = thread::spawn(move || {
        let mut stderr = Vec::new();
        run_relay(RelayDeps {
            client_in: relay_in,
            client_out: relay_out,
            stderr: &mut stderr,
            install_dir: PathBuf::from(r"C:\fake\install"),
            mutex_exists: || false,
            start_child: move |_: &Path| {
                let mut g = generation.lock().unwrap();
                *g += 1;
                let cur = *g;
                let mut srv = McpServer::new(|_cmd| {
                    PipeAnswer::ok(r#"{"count":0,"truncated":false,"tookMs":1,"results":[]}"#)
                });
                let record = Arc::clone(&reinit_record);
                Ok(script_child(move |line| {
                    let v: Value = serde_json::from_str(line).unwrap();
                    if cur == 2 && v["method"] == "initialize" {
                        *record.lock().unwrap() = Some(v["params"].clone());
                    }
                    if cur == 1 && v.get("id").and_then(Value::as_i64) == Some(2) {
                        return (None, Some(InstallLayout::MCP_RESTART_EXIT_CODE));
                    }
                    (srv.handle(line), None)
                }))
            },
            config: fast_config(),
        })
    });

    writeln!(
        client_w,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05","capabilities":{{}},"clientInfo":{{"name":"t","version":"1"}}}}}}"#
    )
    .unwrap();
    let init = read_json_line(&mut client_reader);
    assert_eq!(init["id"].as_i64(), Some(1));
    assert_eq!(init["result"]["protocolVersion"].as_str(), Some("2024-11-05"));

    writeln!(
        client_w,
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list"}}"#
    )
    .unwrap();
    let changed = read_json_line(&mut client_reader);
    assert_eq!(changed["method"], "notifications/tools/list_changed");
    let list = read_json_line(&mut client_reader);
    assert_eq!(list["id"].as_i64(), Some(2));
    let params = reinit_seen
        .lock()
        .unwrap()
        .clone()
        .expect("reinit initialize");
    assert_eq!(params["clientInfo"]["name"], "t");
    assert_eq!(params["protocolVersion"], "2024-11-05");
    for tool in list["result"]["tools"].as_array().unwrap() {
        assert!(
            tool.get("outputSchema").is_none(),
            "2024-11-05 must not emit outputSchema after restart"
        );
    }

    writeln!(
        client_w,
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"search_history","arguments":{{"q":"hello"}}}}}}"#
    )
    .unwrap();
    let call = read_json_line(&mut client_reader);
    assert_eq!(call["id"].as_i64(), Some(3));
    assert!(call["result"].get("structuredContent").is_none());

    drop(client_w);
    let outcome = relay_thread.join().unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.restarts, 1);
}

#[test]
fn install_record_next_to_relay_wins_over_registry() {
    let _why = br_testwhy::why!("D3 (8d46ade): relay only checked HKCU InstallPath and launched the wrong install for dev/moved homes; install.path beside relay must win over registry");
    assert_eq!(
        br_mcp::RELAY_INSTALL_FILE,
        br_mcp_clients::RELAY_INSTALL_FILE,
        "installer, CLI check and relay must agree on the record name"
    );
    let base = std::env::var("BR_TEST_TMP")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("CARGO_TARGET_DIR")
                .ok()
                .filter(|v| !v.is_empty())
                .map(|d| PathBuf::from(d).join("test-tmp"))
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
    let bin = base.join(format!("mcp-record-{}", std::process::id()));
    std::fs::create_dir_all(&bin).unwrap();

    assert_eq!(br_mcp::read_install_record(&bin), None);
    std::fs::write(bin.join(br_mcp::RELAY_INSTALL_FILE), "  \r\n").unwrap();
    assert_eq!(
        br_mcp::read_install_record(&bin),
        None,
        "empty record is ignored"
    );

    let dev_install = r"C:\Users\José\Desktop\Tést root\install";
    std::fs::write(
        bin.join(br_mcp::RELAY_INSTALL_FILE),
        format!("\u{feff}{dev_install}\r\n"),
    )
    .unwrap();
    let record = br_mcp::read_install_record(&bin);
    assert_eq!(record.as_deref(), Some(Path::new(dev_install)));

    let (dir, rest) = resolve_install_dir(
        &["--x".to_string()],
        || record.clone().or_else(|| Some(PathBuf::from(r"C:\reg\br"))),
        || PathBuf::from(r"C:\default\br"),
    )
    .unwrap();
    assert_eq!(dir, PathBuf::from(dev_install));
    assert_eq!(rest, vec!["--x".to_string()]);
    let _ = std::fs::remove_dir_all(&bin);
}

#[test]
fn reinit_request_replays_the_client_params() {
    let _why = br_testwhy::why!("Fc4 (3ebd3f2): after relay restart approval prompts named client betterrecall-relay; reinit_request must replay client initialize params");
    let client = serde_json::json!({
        "protocolVersion": "2025-06-18",
        "capabilities": {"roots": {}},
        "clientInfo": {"name": "Claude Desktop", "version": "1.2"}
    });
    let line = reinit_request("2024-11-05", Some(&client));
    assert_eq!(Some(&b'\n'), line.last());
    let v: Value = serde_json::from_slice(&line).unwrap();
    assert_eq!("initialize", v["method"]);
    assert_eq!("Claude Desktop", v["params"]["clientInfo"]["name"]);
    assert_eq!("2024-11-05", v["params"]["protocolVersion"]);
    assert!(v["params"]["capabilities"]["roots"].is_object());

    let fallback: Value = serde_json::from_slice(&reinit_request("2025-06-18", None)).unwrap();
    assert_eq!(
        "betterrecall-relay",
        fallback["params"]["clientInfo"]["name"]
    );
    assert_eq!("2025-06-18", fallback["params"]["protocolVersion"]);
}

#[test]
fn modern_client_without_initialize_is_told_to_list_again_after_restart() {
    let _why = br_testwhy::why!("N24 (8fea699): modern MCP clients that skip initialize never got notifications/tools/list_changed after relay restart");
    let (mut client_w, relay_in) = mem_pipe();
    let (relay_out, client_r) = mem_pipe();
    let mut client_reader = io::BufReader::new(client_r);

    let generation = Arc::new(Mutex::new(0usize));
    let relay_thread = thread::spawn(move || {
        let mut stderr = Vec::new();
        run_relay(RelayDeps {
            client_in: relay_in,
            client_out: relay_out,
            stderr: &mut stderr,
            install_dir: PathBuf::from(r"C:\fake\install"),
            mutex_exists: || false,
            start_child: move |_: &Path| {
                let mut g = generation.lock().unwrap();
                *g += 1;
                let cur = *g;
                let mut srv = McpServer::new(|_cmd| {
                    PipeAnswer::ok(r#"{"count":0,"truncated":false,"tookMs":1,"results":[]}"#)
                });
                Ok(script_child(move |line| {
                    let v: Value = serde_json::from_str(line).unwrap();
                    assert_ne!(v["method"], "initialize", "no re-initialize for a modern client");
                    if cur == 1 && v.get("id").and_then(Value::as_i64) == Some(2) {
                        return (None, Some(InstallLayout::MCP_RESTART_EXIT_CODE));
                    }
                    (srv.handle(line), None)
                }))
            },
            config: fast_config(),
        })
    });

    let meta = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}"#;
    writeln!(client_w, r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{{meta}}}}}"#).unwrap();
    let first = read_json_line(&mut client_reader);
    assert_eq!(first["id"].as_i64(), Some(1));

    writeln!(client_w, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{{meta}}}}}"#).unwrap();
    let changed = read_json_line(&mut client_reader);
    assert_eq!(changed["method"], "notifications/tools/list_changed");
    let again = read_json_line(&mut client_reader);
    assert_eq!(again["id"].as_i64(), Some(2));

    drop(client_w);
    let outcome = relay_thread.join().unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.restarts, 1);
}

#[test]
fn list_changed_without_reinit_only_after_a_listed_restart_n24() {
    let _why = br_testwhy::why!("N24 (8fea699): restart_needs_list_changed must emit list_changed only on non-initial restarts without reinit after the client listed tools");
    assert!(restart_needs_list_changed(false, false, true));
    assert!(!restart_needs_list_changed(true, false, true), "first start");
    assert!(!restart_needs_list_changed(false, true, true), "re-initialize answer sends it");
    assert!(!restart_needs_list_changed(false, false, false), "client never listed");
}
