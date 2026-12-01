// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! JSON-RPC over stdio to `betterrecall-mcp.exe` (`McpProcessClient.cs`).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use br_contracts::DataPaths;
use serde_json::{Value, json};

use super::ui_driver::CREATE_NO_WINDOW;

pub struct McpProcessClient {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Arc<Mutex<String>>,
    next_id: i64,
}

impl McpProcessClient {
    pub fn start(mcp_exe: &Path, home: &Path, extra_args: &[&str]) -> Self {
        use std::os::windows::process::CommandExt;
        let mut child = Command::new(mcp_exe)
            .args(extra_args)
            .current_dir(mcp_exe.parent().expect("mcp exe has a folder"))
            .env(DataPaths::HOME_ENV, home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap_or_else(|e| panic!("start '{}': {e}", mcp_exe.display()));
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("mcp stdout piped");
        let mut stderr_pipe = child.stderr.take().expect("mcp stderr piped");
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let sink = stderr.clone();
        std::thread::spawn(move || {
            let mut buf = String::new();
            let _ = stderr_pipe.read_to_string(&mut buf);
            sink.lock().unwrap_or_else(|e| e.into_inner()).push_str(&buf);
        });
        Self {
            child,
            stdin,
            lines: rx,
            stderr,
            next_id: 0,
        }
    }

    pub fn initialize(&mut self, protocol_version: &str) -> Value {
        let init = self.request(
            "initialize",
            Some(json!({
                "protocolVersion": protocol_version,
                "capabilities": {},
                "clientInfo": {"name": "conformance", "version": "1.0"},
            })),
        );
        self.notify("notifications/initialized", None);
        init
    }

    fn write(&mut self, msg: &Value) {
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        stdin
            .write_all(format!("{msg}\n").as_bytes())
            .and_then(|()| stdin.flush())
            .expect("write to betterrecall-mcp stdin");
    }

    pub fn notify(&mut self, method: &str, params: Option<Value>) {
        let mut msg = json!({"jsonrpc": "2.0", "method": method});
        if let Some(p) = params {
            msg["params"] = p;
        }
        self.write(&msg);
    }

    /// Sends a request without waiting for its reply (see [`Self::recv_reply`]).
    pub fn send_request(&mut self, method: &str, params: Option<Value>) -> i64 {
        self.next_id += 1;
        let id = self.next_id;
        let mut msg = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if let Some(p) = params {
            msg["params"] = p;
        }
        self.write(&msg);
        id
    }

    /// Next reply line, or `None` when none came within `timeout`. Panics when the server exited.
    /// Next reply (a message with an `id`); notifications such as `tools/list_changed`, which the
    /// relay sends after a server restart (sweep 12 Fc4), are skipped.
    pub fn recv_reply(&mut self, timeout: Duration) -> Option<Value> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    let v: Value = serde_json::from_str(&line)
                        .unwrap_or_else(|e| panic!("bad JSON from betterrecall-mcp '{line}': {e}"));
                    if v.get("id").is_some() {
                        return Some(v);
                    }
                }
                Err(e) => return self.recv_failed(e),
            }
        }
    }

    fn recv_failed(&mut self, e: RecvTimeoutError) -> Option<Value> {
        match e {
            RecvTimeoutError::Timeout => None,
            RecvTimeoutError::Disconnected => {
                let _ = self.child.wait();
                std::thread::sleep(Duration::from_millis(100));
                panic!(
                    "betterrecall-mcp exited unexpectedly: {}",
                    self.stderr.lock().unwrap_or_else(|e| e.into_inner())
                )
            }
        }
    }

    pub fn request_timeout(&mut self, method: &str, params: Option<Value>, timeout: Duration) -> Value {
        self.send_request(method, params);
        self.recv_reply(timeout)
            .unwrap_or_else(|| panic!("betterrecall-mcp did not answer {method} within {timeout:?}"))
    }

    pub fn request(&mut self, method: &str, params: Option<Value>) -> Value {
        self.request_timeout(method, params, Duration::from_secs(15))
    }
}

impl Drop for McpProcessClient {
    fn drop(&mut self) {
        // A relay runs the server as its child: make sure neither outlives the test.
        let children = super::process::descendant_pids(self.child.id());
        if matches!(self.child.try_wait(), Ok(None)) {
            drop(self.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(5);
            while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if matches!(self.child.try_wait(), Ok(None)) {
                let _ = self.child.kill();
            }
        }
        let _ = self.child.wait();
        for pid in children {
            if !super::process::wait_for_exit_by_pid(pid, 3000) {
                super::process::kill_pid(pid);
            }
        }
    }
}
