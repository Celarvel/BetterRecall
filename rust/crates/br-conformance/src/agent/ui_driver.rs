// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Drives the headless UI driver (`br_ui_driver`, staged as `ui\BetterRecall.UI.exe`) over JSON
//! lines on its stdin and stdout (`UiDriverClient.cs`).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use br_contracts::Envelope;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct UiReply {
    pub ok: bool,
    pub data: Value,
    pub error: Option<String>,
}

impl UiReply {
    pub fn parse(line: &str) -> Self {
        let (ok, data, error) =
            Envelope::parse(line).unwrap_or_else(|e| panic!("bad envelope '{line}': {e}"));
        Self {
            ok,
            data: data.unwrap_or(Value::Null),
            error,
        }
    }

    pub fn data_as<T: DeserializeOwned>(&self) -> T {
        serde_json::from_value(self.data.clone()).unwrap_or_else(|e| {
            panic!(
                "reply data does not deserialize as {}: {e}\n{}",
                std::any::type_name::<T>(),
                self.data
            )
        })
    }

    pub fn expect_ok<T: DeserializeOwned>(&self, what: &str) -> T {
        assert!(self.ok, "{what}: {:?}", self.error);
        self.data_as()
    }
}

struct Io {
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: i64,
}

pub struct UiDriverClient {
    exe: PathBuf,
    child: Mutex<Child>,
    io: Mutex<Io>,
    stderr: Arc<Mutex<String>>,
}

impl UiDriverClient {
    pub fn start(ui_exe: &Path) -> Self {
        let stderr = Arc::new(Mutex::new(String::new()));
        let (child, io) = Self::spawn(ui_exe, &stderr);
        Self {
            exe: ui_exe.to_path_buf(),
            child: Mutex::new(child),
            io: Mutex::new(io),
            stderr,
        }
    }

    fn spawn(ui_exe: &Path, stderr: &Arc<Mutex<String>>) -> (Child, Io) {
        use std::os::windows::process::CommandExt;
        let mut child = Command::new(ui_exe)
            .current_dir(ui_exe.parent().expect("ui exe has a folder"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap_or_else(|e| panic!("start UI driver '{}': {e}", ui_exe.display()));
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("driver stdout piped");
        let mut stderr_pipe = child.stderr.take().expect("driver stderr piped");
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let sink = stderr.clone();
        std::thread::spawn(move || {
            let mut buf = String::new();
            let _ = stderr_pipe.read_to_string(&mut buf);
            sink.lock().unwrap_or_else(|e| e.into_inner()).push_str(&buf);
        });
        (
            child,
            Io {
                stdin,
                lines: rx,
                next_id: 0,
            },
        )
    }

    fn call(&self, mut cmd: Value, timeout_ms: u64) -> Value {
        let mut io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        let mut retried = false;
        loop {
            {
                let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(child.try_wait(), Ok(Some(_))) {
                    let (c, fresh) = Self::spawn(&self.exe, &self.stderr);
                    *child = c;
                    *io = fresh;
                }
            }
            io.next_id += 1;
            let id = io.next_id;
            cmd["id"] = json!(id);
            let line = cmd.to_string();
            let stdin = io.stdin.as_mut().expect("driver stdin open");
            let written = stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.write_all(b"\n"))
                .and_then(|()| stdin.flush());
            let failure = match written {
                Err(e) => format!("UI driver stdin write failed: {e}"),
                Ok(()) => match io.lines.recv_timeout(Duration::from_millis(timeout_ms)) {
                    Ok(reply) => {
                        return serde_json::from_str(&reply)
                            .unwrap_or_else(|e| panic!("UI driver sent bad JSON '{reply}': {e}"));
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        panic!("UI driver did not answer {line} within {timeout_ms} ms")
                    }
                    Err(RecvTimeoutError::Disconnected) => "UI driver exited unexpectedly".to_string(),
                },
            };
            let code = self
                .child
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .wait()
                .ok()
                .and_then(|s| s.code());
            if !retried && code == Some(0) {
                retried = true;
                continue;
            }
            std::thread::sleep(Duration::from_millis(100));
            panic!("{failure} (exit={code:?}): {}", self.stderr_text())
        }
    }

    fn stderr_text(&self) -> String {
        self.stderr.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn checked(reply: Value, op: &str) -> Value {
        if reply["ok"].as_bool() != Some(true) {
            panic!("UiDriver {op} failed: {}", reply["error"]);
        }
        reply
    }

    pub fn connect(&self, conn: &str, home: &Path, timeout_ms: u32) -> (bool, i32, Option<String>) {
        let r = self.call(
            json!({"op": "connect", "conn": conn, "home": home.to_string_lossy(), "timeoutMs": timeout_ms}),
            u64::from(timeout_ms) + 5000,
        );
        let ok = r["ok"].as_bool() == Some(true);
        let pid = if ok { r["serverPid"].as_i64().unwrap_or(0) as i32 } else { 0 };
        let kind = if ok { None } else { r["errorKind"].as_str().map(String::from) };
        (ok, pid, kind)
    }

    pub fn wait_for_connect(&self, conn: &str, home: &Path, timeout: Duration) -> i32 {
        let start = Instant::now();
        loop {
            let (ok, pid, kind) = self.connect(conn, home, 1000);
            if ok {
                return pid;
            }
            if kind.as_deref() == Some("NotTrusted") {
                panic!("UI pipe trust check failed against agent exe.");
            }
            if start.elapsed() >= timeout {
                panic!(
                    "UI pipe did not accept a connection within {:.1} s (last errorKind={kind:?}).",
                    timeout.as_secs_f64()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn request_raw_line(&self, conn: &str, line: &str, timeout_ms: u32) -> (bool, Option<String>) {
        let r = Self::checked(
            self.call(
                json!({"op": "request", "conn": conn, "line": line, "timeoutMs": timeout_ms}),
                u64::from(timeout_ms) + 5000,
            ),
            "request",
        );
        if r["eof"].as_bool() == Some(true) {
            return (true, None);
        }
        (false, r["line"].as_str().map(String::from))
    }

    pub fn request(&self, conn: &str, line: &str) -> UiReply {
        let (eof, resp) = self.request_raw_line(conn, line, 15_000);
        assert!(!eof, "Unexpected EOF on UI pipe for command: {line}");
        UiReply::parse(&resp.expect("response line"))
    }

    pub fn parallel_request(&self, conns: &[&str], line: &str) -> Vec<Option<String>> {
        let r = Self::checked(
            self.call(
                json!({"op": "parallelRequest", "conns": conns, "line": line, "timeoutMs": 15_000}),
                20_000,
            ),
            "parallelRequest",
        );
        r["lines"]
            .as_array()
            .expect("lines array")
            .iter()
            .map(|v| v.as_str().map(String::from))
            .collect()
    }

    pub fn raw_open(&self, conn: &str, home: &Path) -> (bool, i32) {
        let r = self.call(
            json!({"op": "rawOpen", "conn": conn, "home": home.to_string_lossy(), "timeoutMs": 1000}),
            6000,
        );
        let ok = r["ok"].as_bool() == Some(true);
        (ok, if ok { r["serverPid"].as_i64().unwrap_or(0) as i32 } else { 0 })
    }

    pub fn raw_write(&self, conn: &str, bytes: &[u8]) {
        Self::checked(
            self.call(
                json!({"op": "rawWrite", "conn": conn, "base64": br_contracts::dotnet_base64::encode(bytes)}),
                10_000,
            ),
            "rawWrite",
        );
    }

    pub fn raw_read_line(&self, conn: &str) -> (bool, Option<String>) {
        let r = Self::checked(
            self.call(
                json!({"op": "rawReadLine", "conn": conn, "maxBytes": 1_048_576, "timeoutMs": 5000}),
                10_000,
            ),
            "rawReadLine",
        );
        if r["eof"].as_bool() == Some(true) {
            return (true, None);
        }
        (false, r["line"].as_str().map(String::from))
    }

    pub fn close(&self, conn: &str) {
        self.call(json!({"op": "close", "conn": conn}), 5000);
    }
}

impl Drop for UiDriverClient {
    fn drop(&mut self) {
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(child.try_wait(), Ok(None)) {
            let mut io = self.io.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut stdin) = io.stdin.take() {
                let _ = stdin.write_all(b"{\"op\":\"quit\"}\n");
                let _ = stdin.flush();
                let _ = io.lines.recv_timeout(Duration::from_secs(2));
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}
