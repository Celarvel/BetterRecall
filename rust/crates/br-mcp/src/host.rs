// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP pipe client (`McpPipe`) and stdio loop (`McpHost`).

use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{Envelope, InstallLayout};
use br_core::{CancelSource, CancelToken, PipeClient, PipeConnectResult, win32};
use serde_json::Value;

use crate::relay::message_id;
use crate::server::{McpServer, PipeAnswer, Step, ToolCall, tool_changes_something};

pub const STARTED_METHOD: &str = "notifications/betterrecall/started";
pub const READS_AT_ONCE: usize = 3;
const BUSY_TRIES: usize = 15;

struct Running {
    key: String,
    source: CancelSource,
    started_line: Option<String>,
}

#[derive(Default)]
struct Calls {
    waiting: Vec<String>,
    skip: Vec<String>,
    running: Vec<Running>,
    inline: Option<String>,
}

impl Calls {
    fn find(&mut self, key: Option<&str>) -> Option<&mut Running> {
        let key = key.or(self.inline.as_deref())?;
        self.running.iter_mut().find(|r| r.key == key)
    }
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
            if let Some(r) = calls.find(Some(&key)) {
                r.source.cancel();
            } else if calls.waiting.contains(&key) {
                calls.skip.push(key);
            }
        }
    }

    fn begin(&self, line: &str, inline: bool) -> bool {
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
        let started_line = changing_call(line).then(|| {
            format!(r#"{{"jsonrpc":"2.0","method":"{STARTED_METHOD}","params":{{"requestId":{raw_id}}}}}"#)
        });
        if inline {
            calls.inline = Some(key.clone());
        }
        calls.running.push(Running { key, source: CancelSource::new(), started_line });
        true
    }

    fn end(&self, key: Option<&str>) -> bool {
        let mut calls = self.lock();
        let Some(key) = key.map(str::to_string).or_else(|| calls.inline.take()) else {
            return false;
        };
        let Some(i) = calls.running.iter().position(|r| r.key == key) else {
            return false;
        };
        calls.running.remove(i).source.is_cancelled()
    }

    pub fn token(&self) -> CancelToken {
        self.token_of(None)
    }

    pub fn token_of(&self, key: Option<&str>) -> CancelToken {
        self.lock().find(key).map_or_else(CancelToken::none, |r| r.source.token())
    }

    fn take_started_line(&self, key: Option<&str>) -> Option<String> {
        self.lock().find(key)?.started_line.take()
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

fn is_tool_call(line: &str) -> bool {
    serde_json::from_str::<Value>(line).is_ok_and(|root| root["method"].as_str() == Some("tools/call"))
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
        self.call_for(None, line)
    }

    // LOCK: the calls of one client can fill the pipe together, so a call beside others waits for a free connection instead of failing. Nothing was sent yet, so trying again repeats nothing.
    pub fn call_beside(&self, key: &str, line: &str) -> PipeAnswer {
        let ct = self.calls.token_of(Some(key));
        let mut tries = 1;
        loop {
            let answer = self.call_for(Some(key), line);
            if answer.ok || answer.text != Self::BUSY || tries == BUSY_TRIES || ct.wait_timeout(Duration::from_millis(100)) {
                return answer;
            }
            tries += 1;
        }
    }

    fn call_for(&self, key: Option<&str>, line: &str) -> PipeAnswer {
        // LOCK: setup mutex gate stops new pipe calls during an install or upgrade so the relay can restart cleanly.
        if self.is_stale() {
            self.stale.store(true, Ordering::Release);
            return PipeAnswer::err(Self::UPDATED);
        }

        let ct = self.calls.token_of(key);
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
            && let Some(note) = self.calls.take_started_line(key)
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

pub type CallBeside = Arc<dyn Fn(&str, &str) -> PipeAnswer + Send + Sync>;

enum Msg {
    Line(String),
    Eof,
    Done { key: String, reply: Option<String>, updated: bool, beside: bool },
}

struct Waiting {
    key: String,
    line: String,
    call: ToolCall,
    number: u64,
}

// PRIVACY: reads run beside each other, up to READS_AT_ONCE; every other call has one lane and keeps the order in which it came. A read never overtakes a change sent before it that decides what may be read, like lock, a pause, a setting or a rule that deletes.
struct Lanes {
    run: CallBeside,
    tx: Sender<Msg>,
    reads: VecDeque<Waiting>,
    ordered: VecDeque<Waiting>,
    reads_running: usize,
    ordered_running: Option<Order>,
    arrived: u64,
}

struct Order {
    number: u64,
    holds_reads: bool,
}

impl Lanes {
    fn add(&mut self, key: String, line: String, call: ToolCall) {
        self.arrived += 1;
        let w = Waiting { key, line, call, number: self.arrived };
        if w.call.runs_beside_others() { self.reads.push_back(w) } else { self.ordered.push_back(w) }
    }

    fn running(&self) -> bool {
        self.reads_running > 0 || self.ordered_running.is_some()
    }

    fn idle(&self) -> bool {
        !self.running() && self.reads.is_empty() && self.ordered.is_empty()
    }

    fn next(&mut self) -> Option<Waiting> {
        if self.ordered_running.is_none() && let Some(w) = self.ordered.pop_front() {
            return Some(w);
        }
        let read = self.reads.front()?.number;
        let held = self.ordered_running.as_ref().is_some_and(|o| o.holds_reads && o.number < read)
            || self.ordered.iter().any(|w| w.call.holds_reads() && w.number < read);
        if self.reads_running < READS_AT_ONCE && !held { self.reads.pop_front() } else { None }
    }

    fn start(&mut self, calls: &CallState, busy: &AtomicUsize) {
        while let Some(w) = self.next() {
            if !calls.begin(&w.line, false) {
                continue;
            }
            let beside = w.call.runs_beside_others();
            if beside {
                self.reads_running += 1;
            } else {
                self.ordered_running = Some(Order { number: w.number, holds_reads: w.call.holds_reads() });
            }
            busy.fetch_add(1, Ordering::AcqRel);
            let (run, tx) = (Arc::clone(&self.run), self.tx.clone());
            let Waiting { key, line, call, .. } = w;
            thread::spawn(move || {
                let done = catch_unwind(AssertUnwindSafe(|| {
                    let answer = run(&key, call.request());
                    let updated = !answer.ok && answer.text == McpPipe::UPDATED;
                    (Some(call.reply(&answer)), updated)
                }));
                let (reply, updated) = done.unwrap_or_else(|_| {
                    eprintln!("betterrecall-mcp: internal panic");
                    (McpHost::internal_error(&line), false)
                });
                let _ = tx.send(Msg::Done { key, reply, updated, beside });
            });
        }
    }

    fn done(&mut self, beside: bool) {
        if beside { self.reads_running -= 1 } else { self.ordered_running = None }
    }
}

pub struct McpHost;

impl McpHost {
    pub fn run<R, W, F>(
        input: R,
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
        Self::run_with(input, output, server, stale, opts, None)
    }

    pub fn run_with<R, W, F>(
        mut input: R,
        output: &mut W,
        server: &mut McpServer<F>,
        stale: &dyn StaleState,
        opts: HostOptions,
        beside: Option<CallBeside>,
    ) -> i32
    where
        R: BufRead + Send + 'static,
        W: Write,
        F: FnMut(&str) -> PipeAnswer,
    {
        let (tx, rx) = mpsc::channel::<Msg>();
        let mut lanes = beside.map(|run| Lanes {
            run,
            tx: tx.clone(),
            reads: VecDeque::new(),
            ordered: VecDeque::new(),
            reads_running: 0,
            ordered_running: None,
            arrived: 0,
        });
        let busy = Arc::new(AtomicUsize::new(0));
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
                        if tx.send(Msg::Line(trimmed)).is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = tx.send(Msg::Eof);
            if let Some(gone) = opts.on_client_gone
                && busy_in.load(Ordering::Acquire) > 0
            {
                thread::sleep(opts.client_gone_grace);
                if busy_in.load(Ordering::Acquire) > 0 {
                    gone();
                }
            }
        });

        let mut eof = false;
        loop {
            if let Some(l) = &mut lanes {
                // LOCK: calls that run get their answer before the restart; what waits is sent again by the relay.
                if stale.marked_stale() || (stale.relayed() && stale.is_stale_now()) {
                    if !l.running() {
                        let _ = output.flush();
                        return InstallLayout::MCP_RESTART_EXIT_CODE;
                    }
                } else {
                    l.start(&calls, &busy);
                }
            }
            if eof && lanes.as_ref().is_none_or(Lanes::idle) {
                return 0;
            }
            match rx.recv_timeout(opts.poll_interval) {
                Err(RecvTimeoutError::Timeout) => {
                    if lanes.as_ref().is_some_and(Lanes::running) && (stale.marked_stale() || stale.is_stale_now()) {
                        continue;
                    }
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
                Ok(Msg::Eof) => eof = true,
                Ok(Msg::Done { key, reply, updated, beside }) => {
                    busy.fetch_sub(1, Ordering::AcqRel);
                    if let Some(l) = &mut lanes {
                        l.done(beside);
                    }
                    let cancelled = calls.end(Some(&key));
                    if let Some(reply) = reply
                        && !cancelled
                        && !(updated && stale.relayed())
                        && (writeln!(output, "{reply}").is_err() || output.flush().is_err())
                    {
                        return 0;
                    }
                }
                Ok(Msg::Line(raw_line)) => {
                    if raw_line.is_empty() {
                        continue;
                    }
                    let line = raw_line.strip_prefix('\u{FEFF}').unwrap_or(&raw_line);
                    if stale.relayed() && stale.is_stale_now() {
                        if lanes.as_ref().is_some_and(Lanes::running) {
                            continue;
                        }
                        return InstallLayout::MCP_RESTART_EXIT_CODE;
                    }
                    if let Some(l) = &mut lanes
                        && is_tool_call(line)
                        && let Some((key, _)) = message_id(line.as_bytes(), true)
                        && let Ok(Step::Call(call)) = catch_unwind(AssertUnwindSafe(|| server.step(line)))
                    {
                        l.add(key, line.to_string(), call);
                        continue;
                    }
                    if !calls.begin(line, true) {
                        continue;
                    }

                    // LOCK: busy count coordinates the stdin reader thread so client EOF only exits early while a handler is stuck.
                    busy.fetch_add(1, Ordering::AcqRel);
                    let reply = match catch_unwind(AssertUnwindSafe(|| server.handle(line))) {
                        Ok(r) => r,
                        Err(_) => {
                            eprintln!("betterrecall-mcp: internal panic");
                            Self::internal_error(line)
                        }
                    };
                    busy.fetch_sub(1, Ordering::AcqRel);
                    let cancelled = calls.end(None);

                    if stale.marked_stale() && stale.relayed() {
                        if lanes.as_ref().is_some_and(Lanes::running) {
                            continue;
                        }
                        return InstallLayout::MCP_RESTART_EXIT_CODE;
                    }
                    if let Some(reply) = reply
                        && !cancelled
                        && (writeln!(output, "{reply}").is_err() || output.flush().is_err())
                    {
                        return 0;
                    }
                    if stale.marked_stale() || (!stale.relayed() && stale.is_stale_now()) {
                        if lanes.as_ref().is_some_and(Lanes::running) {
                            continue;
                        }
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
