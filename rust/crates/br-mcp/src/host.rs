// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP pipe client (`McpPipe`) and stdio loop (`McpHost`).

use std::io::{BufRead, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{Envelope, InstallLayout};
use br_core::{CancelSource, CancelToken, PipeClient, PipeConnectResult, win32};
use serde_json::Value;

use crate::relay::message_id;
use crate::server::{McpServer, PipeAnswer, tool_changes_something};

pub const STARTED_METHOD: &str = "notifications/betterrecall/started";

#[derive(Default)]
struct Calls {
    waiting: Vec<String>,
    skip: Vec<String>,
    running: Option<(String, CancelSource)>,
    started_line: Option<String>,
}

#[derive(Default)]
pub struct CallState(Mutex<Calls>);

impl CallState {
    fn lock(&self) -> std::sync::MutexGuard<'_, Calls> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn arrived(&self, line: &str) {
        if let Some((key, _)) = message_id(line.as_bytes(), true) {
            self.lock().waiting.push(key);
        } else if let Some(key) = cancelled_key(line.as_bytes()) {
            let mut calls = self.lock();
            match &calls.running {
                Some((running, source)) if *running == key => source.cancel(),
                _ if calls.waiting.contains(&key) => calls.skip.push(key),
                _ => {}
            }
        }
    }

    fn begin(&self, line: &str) -> bool {
        let Some((key, raw_id)) = message_id(line.as_bytes(), true) else {
            return true;
        };
        let mut calls = self.lock();
        if let Some(i) = calls.waiting.iter().position(|k| *k == key) {
            calls.waiting.remove(i);
        }
        if let Some(i) = calls.skip.iter().position(|k| *k == key) {
            calls.skip.remove(i);
            return false;
        }
        calls.started_line = changing_call(line).then(|| {
            format!(r#"{{"jsonrpc":"2.0","method":"{STARTED_METHOD}","params":{{"requestId":{raw_id}}}}}"#)
        });
        calls.running = Some((key, CancelSource::new()));
        true
    }

    fn end(&self) -> bool {
        let mut calls = self.lock();
        calls.started_line = None;
        calls.running.take().is_some_and(|(_, source)| source.is_cancelled())
    }

    pub fn token(&self) -> CancelToken {
        self.lock().running.as_ref().map_or_else(CancelToken::none, |(_, source)| source.token())
    }

    fn take_started_line(&self) -> Option<String> {
        self.lock().started_line.take()
    }
}

pub fn request_key_of(line: &[u8], method: &str) -> Option<String> {
    let json = line.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(line);
    let root: Value = serde_json::from_slice(json).ok()?;
    if root.get("id").is_some() || root.get("method")?.as_str()? != method {
        return None;
    }
    match root.get("params")?.get("requestId")? {
        Value::String(s) => Some(format!("s:{s}")),
        Value::Number(n) => Some(format!("n:{n}")),
        _ => None,
    }
}

pub fn cancelled_key(line: &[u8]) -> Option<String> {
    request_key_of(line, "notifications/cancelled")
}

fn changing_call(line: &str) -> bool {
    let Ok(root) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    root["method"].as_str() == Some("tools/call")
        && root["params"]["name"].as_str().is_some_and(tool_changes_something)
}

pub trait StaleState {
    fn is_stale_now(&self) -> bool;
    fn marked_stale(&self) -> bool;
    fn relayed(&self) -> bool;
    fn calls(&self) -> Arc<CallState> {
        Arc::default()
    }
}

pub struct McpPipe {
    pipe_name: String,
    agent_exe: String,
    setup_mutex: String,
    relayed: bool,
    stale_grace: Duration,
    stale: AtomicBool,
    calls: Arc<CallState>,
    on_started: Option<fn(&str)>,
}

impl McpPipe {
    pub const NOT_TRUSTED: &'static str = "BetterRecall not trusted.";
    pub const UPDATED: &'static str = "BetterRecall was updated while this MCP session ran: restart your MCP client (or its BetterRecall server) to reconnect.";
    pub const NOT_RUNNING: &'static str =
        "BetterRecall not running, or MCP is off (setting mcp.enabled).";
    pub const BUSY: &'static str = "BetterRecall is busy with other requests. Try again in a moment.";
    pub const NO_RESPONSE: &'static str = "No response from BetterRecall.";

    pub fn new(
        pipe_name: impl Into<String>,
        agent_exe: impl Into<String>,
        setup_mutex: impl Into<String>,
        relayed: bool,
    ) -> Self {
        Self {
            pipe_name: pipe_name.into(),
            agent_exe: agent_exe.into(),
            setup_mutex: setup_mutex.into(),
            relayed,
            stale_grace: Duration::from_secs(2),
            stale: AtomicBool::new(false),
            calls: Arc::default(),
            on_started: None,
        }
    }

    pub fn with_started_note(mut self, write: fn(&str)) -> Self {
        self.on_started = Some(write);
        self
    }

    pub fn with_stale_grace(mut self, grace: Duration) -> Self {
        self.stale_grace = grace;
        self
    }

    pub fn is_stale(&self) -> bool {
        win32::mutex_exists(&self.setup_mutex)
    }

    pub fn call(&self, line: &str) -> PipeAnswer {
        // LOCK: setup mutex gate stops new pipe calls during an install or upgrade so the relay can restart cleanly.
        if self.is_stale() {
            self.stale.store(true, Ordering::Release);
            return PipeAnswer::err(Self::UPDATED);
        }

        let ct = self.calls.token();
        let (result, client) = PipeClient::connect(&self.pipe_name, &self.agent_exe, 1000, &ct);
        if result == PipeConnectResult::NotRunning {
            if self.is_stale() {
                self.stale.store(true, Ordering::Release);
                return PipeAnswer::err(Self::UPDATED);
            }
            if PipeClient::server_listening(&self.pipe_name) {
                return PipeAnswer::err(Self::BUSY);
            }
            return PipeAnswer::err(Self::NOT_RUNNING);
        }
        // PRIVACY: refuse to forward MCP requests if the agent pipe fails executable trust verification.
        let Some(mut client) = client else {
            if self.is_stale() {
                self.stale.store(true, Ordering::Release);
                return PipeAnswer::err(Self::UPDATED);
            }
            return PipeAnswer::err(Self::NOT_TRUSTED);
        };
        if result != PipeConnectResult::Ok {
            if self.is_stale() {
                self.stale.store(true, Ordering::Release);
                return PipeAnswer::err(Self::UPDATED);
            }
            return PipeAnswer::err(Self::NOT_TRUSTED);
        }

        if let Some(write) = self.on_started
            && !ct.is_cancelled()
            && let Some(note) = self.calls.take_started_line()
        {
            write(&note);
        }
        let response = client.request(line, &ct).ok().flatten();
        let Some(response) = response else {
            if ct.is_cancelled() {
                return PipeAnswer::err(Self::NO_RESPONSE);
            }
            if self.wait_for_stale() {
                self.stale.store(true, Ordering::Release);
                return PipeAnswer::err(Self::UPDATED);
            }
            return PipeAnswer::err(Self::NO_RESPONSE);
        };

        match Envelope::parse_raw(&response) {
            Ok((true, data, _)) => PipeAnswer::ok(data.unwrap_or_else(|| "null".to_string())),
            Ok((false, _, error)) => {
                PipeAnswer::err(error.unwrap_or_else(|| "Internal error.".to_string()))
            }
            Err(_) => PipeAnswer::err("Internal error."),
        }
    }

    fn wait_for_stale(&self) -> bool {
        if self.is_stale() {
            return true;
        }
        let deadline = Instant::now() + self.stale_grace;
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
            if self.is_stale() {
                return true;
            }
        }
        self.is_stale()
    }
}

impl StaleState for McpPipe {
    fn is_stale_now(&self) -> bool {
        self.is_stale()
    }

    fn marked_stale(&self) -> bool {
        self.stale.load(Ordering::Acquire)
    }

    fn relayed(&self) -> bool {
        self.relayed
    }

    fn calls(&self) -> Arc<CallState> {
        Arc::clone(&self.calls)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HostOptions {
    pub poll_interval: Duration,
    pub on_client_gone: Option<fn()>,
    pub client_gone_grace: Duration,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_millis(250),
            on_client_gone: None,
            client_gone_grace: Duration::from_secs(2),
        }
    }
}

pub struct McpHost;

impl McpHost {
    pub fn run<R, W, F>(
        mut input: R,
        output: &mut W,
        server: &mut McpServer<F>,
        stale: &dyn StaleState,
        opts: HostOptions,
    ) -> i32
    where
        R: BufRead + Send + 'static,
        W: Write,
        F: FnMut(&str) -> PipeAnswer,
    {
        let (tx, rx) = mpsc::channel::<String>();
        let busy = Arc::new(AtomicBool::new(false));
        let busy_in = Arc::clone(&busy);
        let calls = stale.calls();
        let calls_in = Arc::clone(&calls);
        thread::spawn(move || {
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match input.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let decoded = String::from_utf8_lossy(&buf);
                        let trimmed = decoded.trim_end_matches(['\r', '\n']).to_string();
                        calls_in.arrived(trimmed.strip_prefix('\u{FEFF}').unwrap_or(&trimmed));
                        if tx.send(trimmed).is_err() {
                            break;
                        }
                    }
                }
            }
            if let Some(gone) = opts.on_client_gone
                && busy_in.load(Ordering::Acquire)
            {
                thread::sleep(opts.client_gone_grace);
                if busy_in.load(Ordering::Acquire) {
                    gone();
                }
            }
        });

        loop {
            match rx.recv_timeout(opts.poll_interval) {
                Err(RecvTimeoutError::Timeout) => {
                    if stale.relayed() && stale.is_stale_now() {
                        return InstallLayout::MCP_RESTART_EXIT_CODE;
                    }
                    if let Ok(Some(note)) = catch_unwind(AssertUnwindSafe(|| server.poll()))
                        && (writeln!(output, "{note}").is_err() || output.flush().is_err())
                    {
                        return 0;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return 0,
                Ok(raw_line) => {
                    if raw_line.is_empty() {
                        continue;
                    }
                    let line = raw_line.strip_prefix('\u{FEFF}').unwrap_or(&raw_line);
                    if stale.relayed() && stale.is_stale_now() {
                        return InstallLayout::MCP_RESTART_EXIT_CODE;
                    }
                    if !calls.begin(line) {
                        continue;
                    }

                    // LOCK: busy flag coordinates the stdin reader thread so client EOF only exits early while a handler is stuck.
                    busy.store(true, Ordering::Release);
                    let reply = match catch_unwind(AssertUnwindSafe(|| server.handle(line))) {
                        Ok(r) => r,
                        Err(_) => {
                            eprintln!("betterrecall-mcp: internal panic");
                            Self::internal_error(line)
                        }
                    };
                    busy.store(false, Ordering::Release);
                    let cancelled = calls.end();

                    if stale.marked_stale() && stale.relayed() {
                        return InstallLayout::MCP_RESTART_EXIT_CODE;
                    }
                    if let Some(reply) = reply
                        && !cancelled
                        && (writeln!(output, "{reply}").is_err() || output.flush().is_err())
                    {
                        return 0;
                    }
                    if stale.marked_stale() || (!stale.relayed() && stale.is_stale_now()) {
                        let _ = output.flush();
                        return InstallLayout::MCP_RESTART_EXIT_CODE;
                    }
                }
            }
        }
    }

    pub fn internal_error(line: &str) -> Option<String> {
        let root: Value = serde_json::from_str(line).ok()?;
        let obj = root.as_object()?;
        let id = obj.get("id")?;
        if !matches!(id, Value::String(_) | Value::Number(_)) {
            return None;
        }
        let id_raw = serde_json::to_string(id).ok()?;
        Some(format!(
            r#"{{"jsonrpc":"2.0","id":{id_raw},"error":{{"code":-32603,"message":"Internal error"}}}}"#
        ))
    }
}
