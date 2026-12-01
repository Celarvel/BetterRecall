// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Headless UI-pipe driver staged as `<install>\ui\BetterRecall.UI.exe` by the agent conformance
//! harness (port of tests/BetterRecall.Agent.Conformance/UiDriver). The agent accepts UI pipe
//! clients by image path, so the tests' UI traffic goes through this exe. It reads one JSON command
//! per stdin line and answers one JSON line on stdout:
//!
//! - `connect {conn, home, timeoutMs}`: trusted line connection (`br_core::PipeClient`, the shipped
//!   connect and server trust check) to the UI pipe of `home`; `{ok, serverPid}` or `{ok:false, errorKind}`.
//! - `request {conn, line, timeoutMs}`: one line out, one line back; `{ok, line}` or `{ok, eof:true}`.
//! - `parallelRequest {conns, line, timeoutMs}`: the same line on several connections at once; `{ok, lines}`.
//! - `rawOpen {conn, home, timeoutMs}`, `rawWrite {conn, base64}`, `rawReadLine {conn, maxBytes, timeoutMs}`:
//!   a trusted connection that writes raw bytes (unterminated or oversized frames).
//! - `close {conn}`, `quit`.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use br_contracts::{InstallLayout, LineError, PipeNames, dotnet_base64};
use br_core::{CancelToken, PipeClient, PipeConnectResult, PipeLineReader, PipeStream, ProcessInfo};
use chrono::Utc;
use serde_json::{Value, json};
use windows::Win32::System::Pipes::{GetNamedPipeServerProcessId, GetNamedPipeServerSessionId};

struct RawConn {
    stream: PipeStream,
    reader: PipeLineReader,
}

struct Driver {
    expected_agent: PathBuf,
    sid: String,
    conns: HashMap<String, PipeClient>,
    raw: HashMap<String, RawConn>,
}

type OpResult = Result<Value, String>;

fn main() {
    let exe = std::env::current_exe().expect("own exe path");
    let ui_dir = exe.parent().expect("exe has a folder");
    let install = ui_dir.parent().unwrap_or(ui_dir);
    let mut d = Driver {
        expected_agent: InstallLayout::full(install, InstallLayout::AGENT_EXE),
        sid: PipeNames::user_sid().expect("user SID"),
        conns: HashMap::new(),
        raw: HashMap::new(),
    };

    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let (reply, quit) = match serde_json::from_str::<Value>(&line) {
            Ok(cmd) => {
                let op = cmd["op"].as_str().unwrap_or_default().to_string();
                let res = match op.as_str() {
                    "connect" => d.connect(&cmd),
                    "request" => d.request(&cmd),
                    "parallelRequest" => d.parallel_request(&cmd),
                    "rawOpen" => d.raw_open(&cmd),
                    "rawWrite" => d.raw_write(&cmd),
                    "rawReadLine" => d.raw_read_line(&cmd),
                    "close" => {
                        d.close(&cmd);
                        Ok(json!({"ok": true}))
                    }
                    "quit" => Ok(json!({"ok": true, "bye": true})),
                    other => Err(format!("Unknown op: {other}")),
                };
                let mut reply = res.unwrap_or_else(|e| json!({"ok": false, "error": e}));
                if let Some(id) = cmd.get("id").filter(|v| v.is_number()) {
                    reply["id"] = id.clone();
                }
                (reply, op == "quit")
            }
            Err(e) => (json!({"ok": false, "error": format!("JsonException: {e}")}), false),
        };
        if writeln!(out, "{reply}").and_then(|()| out.flush()).is_err() || quit {
            break;
        }
    }
    for c in d.conns.values() {
        c.close();
    }
    for r in d.raw.values() {
        r.stream.close();
    }
}

fn str_arg<'a>(cmd: &'a Value, key: &str) -> Result<&'a str, String> {
    cmd[key].as_str().ok_or_else(|| format!("Missing '{key}'."))
}

fn timeout_arg(cmd: &Value, default_ms: u64) -> Duration {
    Duration::from_millis(cmd["timeoutMs"].as_u64().unwrap_or(default_ms))
}

fn line_result(r: Result<Option<String>, LineError>) -> OpResult {
    match r {
        Ok(Some(line)) => Ok(json!({"ok": true, "line": line})),
        Ok(None) => Ok(json!({"ok": true, "eof": true})),
        Err(e) => Err(format!("IOException: {e}")),
    }
}

impl Driver {
    fn ui_pipe(&self, cmd: &Value) -> Result<String, String> {
        Ok(PipeNames::ui(&self.sid, Path::new(str_arg(cmd, "home")?)))
    }

    fn connect(&mut self, cmd: &Value) -> OpResult {
        let name = str_arg(cmd, "conn")?.to_string();
        let timeout = timeout_arg(cmd, 1000);
        if let Some(old) = self.conns.remove(&name) {
            old.close();
        }
        let pipe = self.ui_pipe(cmd)?;
        let (res, client) = PipeClient::connect(
            &pipe,
            &self.expected_agent.to_string_lossy(),
            timeout.as_millis() as u32,
            &CancelToken::none(),
        );
        match (res, client) {
            (PipeConnectResult::Ok, Some(c)) => {
                let pid = c.server_pid();
                self.conns.insert(name, c);
                Ok(json!({"ok": true, "serverPid": pid}))
            }
            (res, _) => {
                let kind = if res == PipeConnectResult::NotTrusted { "NotTrusted" } else { "NotRunning" };
                Ok(json!({"ok": false, "errorKind": kind, "error": kind}))
            }
        }
    }

    fn request(&mut self, cmd: &Value) -> OpResult {
        let name = str_arg(cmd, "conn")?;
        let line = str_arg(cmd, "line")?;
        let timeout = timeout_arg(cmd, 15_000);
        let conn = self
            .conns
            .get_mut(name)
            .ok_or_else(|| format!("No connection '{name}'."))?;
        line_result(conn.request_timeout(line, timeout, &CancelToken::none()))
    }

    fn parallel_request(&mut self, cmd: &Value) -> OpResult {
        let names: Vec<String> = cmd["conns"]
            .as_array()
            .ok_or("Missing 'conns'.")?
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        let line = str_arg(cmd, "line")?;
        let timeout = timeout_arg(cmd, 15_000);
        if let Some(missing) = names.iter().find(|n| !self.conns.contains_key(*n)) {
            return Err(format!("No connection '{missing}'."));
        }
        let mut taken: Vec<(String, PipeClient)> = names
            .iter()
            .map(|n| (n.clone(), self.conns.remove(n).expect("checked above")))
            .collect();
        let results: Vec<Result<Option<String>, String>> = std::thread::scope(|s| {
            let handles: Vec<_> = taken
                .iter_mut()
                .map(|(_, c)| {
                    s.spawn(move || {
                        c.request_timeout(line, timeout, &CancelToken::none())
                            .map_err(|e| e.to_string())
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err("thread panicked".to_string())))
                .collect()
        });
        for (n, c) in taken {
            self.conns.insert(n, c);
        }
        let mut lines = Vec::with_capacity(results.len());
        for r in results {
            lines.push(match r.map_err(|e| format!("IOException: {e}"))? {
                Some(l) => Value::String(l),
                None => Value::Null,
            });
        }
        Ok(json!({"ok": true, "lines": lines}))
    }

    fn raw_open(&mut self, cmd: &Value) -> OpResult {
        let name = str_arg(cmd, "conn")?.to_string();
        let timeout = timeout_arg(cmd, 1000);
        if let Some(old) = self.raw.remove(&name) {
            old.stream.close();
        }
        let pipe = self.ui_pipe(cmd)?;
        let stream = PipeClient::connect_raw(&pipe, timeout.as_millis() as u32)
            .map_err(|e| format!("TimeoutException: {e}"))?;
        match self.verify(&stream) {
            Some(pid) => {
                let reader = PipeLineReader::new(stream.clone(), 65_536);
                self.raw.insert(name, RawConn { stream, reader });
                Ok(json!({"ok": true, "serverPid": pid}))
            }
            None => {
                stream.close();
                Ok(json!({"ok": false, "errorKind": "NotTrusted", "error": "NotTrusted"}))
            }
        }
    }

    /// The server trust check of `br_core::PipeClient::connect` on a raw stream: server image is the
    /// installed agent, in this session, and started before the connect (pid reuse).
    fn verify(&self, stream: &PipeStream) -> Option<i32> {
        let connected = ProcessInfo::start_bound(Utc::now());
        let mut pid = 0u32;
        let mut session = 0u32;
        let ok = unsafe {
            GetNamedPipeServerProcessId(stream.raw_handle(), &mut pid).is_ok()
                && GetNamedPipeServerSessionId(stream.raw_handle(), &mut session).is_ok()
        };
        let own = ProcessInfo::current_session();
        let trusted = ok
            && pid > 0
            && session == own
            && ProcessInfo::session_of(pid as i32) == own
            && ProcessInfo::same_path(
                ProcessInfo::image_path_if_started_before(pid as i32, connected).as_deref(),
                Some(&self.expected_agent.to_string_lossy()),
            );
        trusted.then_some(pid as i32)
    }

    fn raw_write(&mut self, cmd: &Value) -> OpResult {
        let name = str_arg(cmd, "conn")?;
        let bytes = dotnet_base64::decode(str_arg(cmd, "base64")?).map_err(String::from)?;
        let conn = self
            .raw
            .get(name)
            .ok_or_else(|| format!("No raw connection '{name}'."))?;
        conn.stream
            .write_all(&bytes, Some(Duration::from_secs(10)), &CancelToken::none())
            .map_err(|e| format!("IOException: {e}"))?;
        Ok(json!({"ok": true}))
    }

    fn raw_read_line(&mut self, cmd: &Value) -> OpResult {
        let name = str_arg(cmd, "conn")?;
        let max = cmd["maxBytes"].as_u64().unwrap_or(1024 * 1024) as usize;
        let timeout = timeout_arg(cmd, 5000);
        let conn = self
            .raw
            .get_mut(name)
            .ok_or_else(|| format!("No raw connection '{name}'."))?;
        line_result(conn.reader.read_line(max, Some(timeout), &CancelToken::none()))
    }

    fn close(&mut self, cmd: &Value) {
        let Ok(name) = str_arg(cmd, "conn") else { return };
        if let Some(c) = self.conns.remove(name) {
            c.close();
        }
        if let Some(r) = self.raw.remove(name) {
            r.stream.close();
        }
    }
}
