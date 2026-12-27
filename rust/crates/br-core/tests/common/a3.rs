// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

#![allow(clippy::type_complexity)]

#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{Cursor, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use br_contracts::{
    AgentStatus, AudioState, BenchDevice, BenchReport, BenchResult, CaptureBench, CaptureMeta,
    CaptureRecheck, EncoderBench, Envelope, GpuInfo, HardwareInfo, ModelsList, ModelsProgress,
    MonitorInfo, NpuInfo, OcrRetry, QueueState, ReplayClip, StoreStats, ThumbData, UpdateProgress,
    UpdateStatus,
};
use br_core::{
    AgentControl, AgentError, BlobCipher, CancelToken, ClientSession, CommandDeps,
    CommandProcessor, EmbedError, EncryptedStore, HelloVerifyResult, HttpRequest, HttpResponse,
    HttpTransport, KeyVault, ListenerGuard, PipeKind, QueryEmbedder, SettingsStore, Thumbnailer,
    TransportError,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};

use super::{TempHome, TempStore, screen, vec_info, vec_seeded};

pub fn test_pipe_name(tag: &str) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("BRtest.{}.{}.{tag}", std::process::id(), n)
}

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

impl RecordedRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

struct FakeServerState {
    status: u16,
    content_type: String,
    response_body: String,
    extra_headers: Vec<(String, String)>,
    requests: Vec<RecordedRequest>,
    scripted: Vec<(u16, String, Vec<(String, String)>, String)>,
}

pub struct FakeHttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<FakeServerState>>,
    handle: Option<JoinHandle<()>>,
}

impl FakeHttpServer {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
        listener
            .set_nonblocking(true)
            .expect("set_nonblocking on listener");
        let addr = listener.local_addr().expect("local_addr");
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(FakeServerState {
            status: 200,
            content_type: "application/json".to_string(),
            response_body: "{}".to_string(),
            extra_headers: Vec::new(),
            requests: Vec::new(),
            scripted: Vec::new(),
        }));

        let stop_bg = stop.clone();
        let state_bg = state.clone();
        let handle = thread::Builder::new()
            .name("FakeHttpServer".to_string())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let st = state_bg.clone();
                            let _ = thread::spawn(move || serve_http(stream, st));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
            .expect("spawn FakeHttpServer");

        Self {
            addr,
            stop,
            state,
            handle: Some(handle),
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    pub fn set_status(&self, status: u16) {
        self.state.lock().unwrap().status = status;
    }

    pub fn set_response_body(&self, body: impl Into<String>) {
        self.state.lock().unwrap().response_body = body.into();
    }

    pub fn set_content_type(&self, ct: impl Into<String>) {
        self.state.lock().unwrap().content_type = ct.into();
    }

    pub fn push_response(
        &self,
        status: u16,
        content_type: impl Into<String>,
        headers: Vec<(String, String)>,
        body: impl Into<String>,
    ) {
        self.state
            .lock()
            .unwrap()
            .scripted
            .push((status, content_type.into(), headers, body.into()));
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().unwrap().requests.clone()
    }
}

impl Drop for FakeHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn serve_http(mut stream: TcpStream, state: Arc<Mutex<FakeServerState>>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let header_end = loop {
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
            }
        }
    };
    let head_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head_str.split("\r\n");
    let first_line = lines.next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let mut headers = HashMap::new();
    for h in lines {
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let content_len: usize = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_len {
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => body.extend_from_slice(&tmp[..n]),
        }
    }
    body.truncate(content_len);

    let (status, content_type, extra_headers, resp_body) = {
        let mut st = state.lock().unwrap();
        st.requests.push(RecordedRequest {
            method,
            path,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        });
        if !st.scripted.is_empty() {
            st.scripted.remove(0)
        } else {
            (
                st.status,
                st.content_type.clone(),
                st.extra_headers.clone(),
                st.response_body.clone(),
            )
        }
    };

    let payload = resp_body.as_bytes();
    let mut resp = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        payload.len()
    );
    for (k, v) in extra_headers {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str("\r\n");
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.write_all(payload);
    let _ = stream.flush();
}

pub struct MockTransport {
    handler: Mutex<Box<dyn FnMut(HttpRequest, Duration, &CancelToken) -> Result<HttpResponse, TransportError> + Send>>,
}

impl MockTransport {
    pub fn new<F>(f: F) -> Self
    where
        F: FnMut(HttpRequest, Duration, &CancelToken) -> Result<HttpResponse, TransportError>
            + Send
            + 'static,
    {
        Self {
            handler: Mutex::new(Box::new(f)),
        }
    }

    pub fn ok_text(body: impl Into<String>, headers: Vec<(String, String)>) -> HttpResponse {
        HttpResponse {
            status: 200,
            headers,
            body: Box::new(Cursor::new(body.into().into_bytes())),
        }
    }

    pub fn status_text(
        status: u16,
        body: impl Into<String>,
        headers: Vec<(String, String)>,
    ) -> HttpResponse {
        HttpResponse {
            status,
            headers,
            body: Box::new(Cursor::new(body.into().into_bytes())),
        }
    }
}

impl HttpTransport for MockTransport {
    fn send(
        &self,
        req: HttpRequest,
        header_timeout: Duration,
        ct: &CancelToken,
    ) -> Result<HttpResponse, TransportError> {
        let mut h = self.handler.lock().unwrap();
        h(req, header_timeout, ct)
    }
}

pub struct FakeAgent {
    pub unlocked: AtomicBool,
    pub audio_models: AtomicBool,
    pub user_locked: AtomicBool,
    pub panic_paused: AtomicBool,
    pub pipes_unlocked: Mutex<Option<bool>>,
    pub presence: Mutex<Vec<String>>,
    pub unlock_result: AtomicBool,
    pub unlock_detailed_result: Mutex<Option<HelloVerifyResult>>,
    pub gate_locks: std::sync::atomic::AtomicU64,
    pub lock_while_store_opens: AtomicBool,
    pub key_recovered_calls: AtomicI32,
    pub warnings_changed_calls: AtomicI32,
    pub calls: Mutex<Vec<String>>,
    pub status: Mutex<AgentStatus>,
    pub replays: Mutex<Vec<ReplayClip>>,
    pub full_report: Mutex<Option<BenchReport>>,
    pub block_full_bench: AtomicBool,
    pub full_bench_started: Arc<(Mutex<bool>, Condvar)>,
    pub full_bench_cancelled: Arc<(Mutex<bool>, Condvar)>,
    pub on_save_replay: Mutex<Option<Box<dyn Fn(&CancelToken) -> Result<ReplayClip, AgentError> + Send + Sync>>>,
    pub on_export_replay: Mutex<Option<Box<dyn Fn(&str, &Path, &CancelToken) -> Result<(), AgentError> + Send + Sync>>>,
    pub models_list_reply: Mutex<Option<ModelsList>>,
    pub ocr_retry_reply: Mutex<Option<OcrRetry>>,
    pub capture_recheck_reply: Mutex<Option<CaptureRecheck>>,
    pub on_models_download: Mutex<Option<Arc<dyn Fn(&str, &mut dyn FnMut(ModelsProgress), &CancelToken) -> Result<(), AgentError> + Send + Sync>>>,
    pub update_status_reply: Mutex<Option<UpdateStatus>>,
    pub on_update_check: Mutex<Option<Arc<dyn Fn(&CancelToken) -> Result<UpdateStatus, AgentError> + Send + Sync>>>,
    pub on_update_download: Mutex<Option<Arc<dyn Fn(&mut dyn FnMut(UpdateProgress), &CancelToken) -> Result<(), AgentError> + Send + Sync>>>,
    pub on_update_apply: Mutex<Option<Arc<dyn Fn() -> Result<UpdateStatus, AgentError> + Send + Sync>>>,
    pub mcp_answer: Mutex<Option<br_core::ipc::mcp_gate::McpApprovalAnswer>>,
    pub mcp_prompts: Mutex<Vec<String>>,
    pub mcp_client_key: Mutex<Option<String>>,
    pub gate_caller_key: Mutex<Option<String>>,
    pub outside: Mutex<Option<br_core::ipc::gate_callers::OutsideCaller>>,
    pub approve_reads: AtomicBool,
    pub process_created: std::sync::atomic::AtomicU64,
    pub hold_prompt: AtomicBool,
    pub prompt_password: Mutex<Option<String>>,
    pub offered: Mutex<Vec<Vec<br_core::ipc::mcp_gate::McpApprovalAnswer>>>,
    pub gate_calls: Mutex<Vec<br_core::GateCall>>,
    pub gate_asks: Mutex<Option<String>>,
    pub mcp_details: Mutex<Vec<String>>,
    pub pass_waits: Mutex<Vec<i32>>,
    pub prompt_retry: Mutex<Option<String>>,
    pub gate_rule: Mutex<Option<String>>,
    pub lock_during_prompt: AtomicBool,
    pub lock_during_replay_list: AtomicBool,
    pub abandoned_seen: AtomicBool,
    next_id: AtomicU64,
    status_listeners: Arc<Mutex<Vec<(u64, Arc<dyn Fn(&AgentStatus) + Send + Sync>)>>>,
    capture_listeners: Arc<Mutex<Vec<(u64, Arc<dyn Fn(&CaptureMeta) + Send + Sync>)>>>,
    panic_listeners: Arc<Mutex<Vec<(u64, Arc<dyn Fn() + Send + Sync>)>>>,
}

impl Default for FakeAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeAgent {
    pub fn new() -> Self {
        Self {
            unlocked: AtomicBool::new(true),
            audio_models: AtomicBool::new(true),
            user_locked: AtomicBool::new(false),
            panic_paused: AtomicBool::new(false),
            pipes_unlocked: Mutex::new(None),
            presence: Mutex::new(Vec::new()),
            unlock_result: AtomicBool::new(true),
            unlock_detailed_result: Mutex::new(None),
            gate_locks: Default::default(),
            lock_while_store_opens: AtomicBool::new(false),
            key_recovered_calls: AtomicI32::new(0),
            warnings_changed_calls: AtomicI32::new(0),
            calls: Mutex::new(Vec::new()),
            status: Mutex::new(AgentStatus {
                capturing: true,
                paused: false,
                paused_until: None,
                pause_reason: None,
                locked: false,
                unlocked_until: None,
                audio: AudioState {
                    system: false,
                    mic: false,
                    ..Default::default()
                },
                queue: QueueState { pending: 0 },
                device: "CPU".to_string(),
                store: StoreStats::default(),
                retention_days: 30,
                hotkeys_failed: None,
                warnings: None,
                user_paused: false,
                unlock_needs: None,
                pause_detail: None,
                wrong_account: false,
                developer_mode_used: false,
                reindex: None,
                gpu_yield: None,
                ocr_not_installed: false,
                capture_drops: None,
                replay_text: None,
                wgc_border: None,
                index_queue: None,
                nsfw_engine: None,
                amd_ep: None,
                fallbacks: None,
                excluded_visible: false,
                bypass: None, bypass_programs: None, update_offer: None,
                gate_programs: false,
                gate_program_ran: false,
                network_folder: None,
            }),
            replays: Mutex::new(Vec::new()),
            full_report: Mutex::new(None),
            block_full_bench: AtomicBool::new(false),
            full_bench_started: Arc::new((Mutex::new(false), Condvar::new())),
            full_bench_cancelled: Arc::new((Mutex::new(false), Condvar::new())),
            mcp_answer: Mutex::new(None),
            mcp_prompts: Mutex::new(Vec::new()),
            mcp_client_key: Mutex::new(None),
            gate_caller_key: Mutex::new(None),
            outside: Mutex::new(None),
            approve_reads: AtomicBool::new(true),
            process_created: Default::default(),
            hold_prompt: AtomicBool::new(false),
            prompt_password: Mutex::new(None),
            offered: Mutex::new(Vec::new()),
            gate_calls: Mutex::new(Vec::new()),
            gate_asks: Mutex::new(None),
            mcp_details: Mutex::new(Vec::new()),
            pass_waits: Mutex::new(Vec::new()),
            prompt_retry: Mutex::new(None),
            gate_rule: Mutex::new(None),
            lock_during_prompt: AtomicBool::new(false),
            lock_during_replay_list: AtomicBool::new(false),
            abandoned_seen: AtomicBool::new(false),
            on_save_replay: Mutex::new(None),
            on_export_replay: Mutex::new(None),
            models_list_reply: Mutex::new(None),
            ocr_retry_reply: Mutex::new(None),
            capture_recheck_reply: Mutex::new(None),
            on_models_download: Mutex::new(None),
            update_status_reply: Mutex::new(None),
            on_update_check: Mutex::new(None),
            on_update_download: Mutex::new(None),
            on_update_apply: Mutex::new(None),
            next_id: AtomicU64::new(1),
            status_listeners: Arc::new(Mutex::new(Vec::new())),
            capture_listeners: Arc::new(Mutex::new(Vec::new())),
            panic_listeners: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn raise_status(&self) {
        let st = self.status.lock().unwrap().clone();
        let list = self.status_listeners.lock().unwrap().clone();
        for (_, cb) in list {
            cb(&st);
        }
    }

    pub fn raise_capture(&self, m: &CaptureMeta) {
        let list = self.capture_listeners.lock().unwrap().clone();
        for (_, cb) in list {
            cb(m);
        }
    }

    pub fn raise_panic(&self) {
        let list = self.panic_listeners.lock().unwrap().clone();
        for (_, cb) in list {
            cb();
        }
    }

    pub fn wait_flag(flag: &(Mutex<bool>, Condvar), timeout: Duration) -> bool {
        let (lock, cv) = flag;
        let guard = lock.lock().unwrap();
        let (g, _) = cv
            .wait_timeout_while(guard, timeout, |v| !*v)
            .unwrap();
        *g
    }

    fn set_flag(flag: &(Mutex<bool>, Condvar)) {
        let (lock, cv) = flag;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
}

impl AgentControl for FakeAgent {
    fn gate(&self, call: br_core::GateCall) -> Result<String, AgentError> {
        self.gate_calls.lock().unwrap().push(call.clone());
        if let Some(asks) = self.gate_asks.lock().unwrap().as_ref()
            && let br_core::GateCall::Set { presence_ok, .. } | br_core::GateCall::Enable { presence_ok, .. } = &call
        {
            return if *presence_ok { Ok("{}".into()) } else { Err(AgentError::InvalidOperation(format!("{}\n{asks}", br_core::ERR_GATE_PRESENCE))) };
        }
        let mut saved = self.gate_rule.lock().unwrap();
        let Some(old) = saved.clone() else {
            return Err(AgentError::NotSupported);
        };
        match call {
            br_core::GateCall::McpChange { toml, .. } => {
                Ok(serde_json::json!({ "needsPresence": toml.is_some_and(|t| t.contains("powershell")) }).to_string())
            }
            br_core::GateCall::List => Ok(serde_json::json!({ "rules": [{
                "name": "Door",
                "trigger": r"file C:\Users\Ann\in pattern=*.key",
                "lastResult": "error: ipc: Unknown command 'hush'.",
            }], "powerful": [] }).to_string()),
            br_core::GateCall::GetRule { rule } if old.contains(&format!("name = \"{rule}\"")) => {
                Ok(serde_json::json!({ "rule": rule, "toml": old }).to_string())
            }
            br_core::GateCall::GetRule { .. } => Err(AgentError::InvalidOperation("No such rule.".into())),
            br_core::GateCall::SetRule { toml, dry, .. } => {
                if let Some(bad) = toml.lines().find(|l| l.contains("wrong")) {
                    return Err(AgentError::InvalidOperation(format!("Unknown key.\nBad line: {bad}")));
                }
                let name = toml.split("name = \"").nth(1).and_then(|t| t.split('"').next()).unwrap_or("").to_string();
                if !dry {
                    *saved = Some(toml.clone());
                    return Ok(serde_json::json!({ "rule": name, "added": false }).to_string());
                }
                Ok(serde_json::json!({ "rule": name, "old": old, "new": toml, "needsPresence": false, "added": false }).to_string())
            }
            _ => Err(AgentError::NotSupported),
        }
    }

    fn get_status(&self) -> AgentStatus {
        self.status.lock().unwrap().clone()
    }

    fn pause(&self, duration: Option<Duration>, reason: &str) {
        let d = duration.map(|d| d.as_secs().to_string()).unwrap_or_default();
        self.calls.lock().unwrap().push(format!("pause {d} {reason}"));
    }

    fn resume(&self, reason: &str) {
        self.calls.lock().unwrap().push(format!("resume {reason}"));
    }

    fn gpu_request(&self, seconds: Option<u64>, by: &str) {
        let s = seconds.map(|s| s.to_string()).unwrap_or_else(|| "release".to_string());
        self.calls.lock().unwrap().push(format!("gpu {s} {by}"));
    }

    fn is_unlocked(&self) -> bool {
        self.unlocked.load(Ordering::Acquire)
    }

    fn audio_models_ready(&self) -> bool {
        self.audio_models.load(Ordering::Acquire)
    }

    fn is_panic_paused(&self) -> bool {
        self.panic_paused.load(Ordering::Acquire)
    }

    fn is_user_locked(&self) -> bool {
        self.user_locked.load(Ordering::Acquire)
    }

    fn is_unlocked_for_pipes(&self) -> bool {
        self.pipes_unlocked
            .lock()
            .unwrap()
            .unwrap_or_else(|| self.unlocked.load(Ordering::Acquire))
    }

    fn ui_presence(&self, presence: &str) {
        self.presence.lock().unwrap().push(presence.to_string());
    }

    fn set_hello_owner(&self, hwnd: isize, client_pid: i32) {
        self.presence
            .lock()
            .unwrap()
            .push(format!("hello-owner {hwnd} {client_pid}"));
    }

    fn unlock(&self, _ct: &CancelToken) -> bool {
        self.calls.lock().unwrap().push("unlock".to_string());
        let ok = self.unlock_result.load(Ordering::Acquire);
        if ok {
            self.unlocked.store(true, Ordering::Release);
        }
        ok
    }

    fn unlock_detailed(&self, ct: &CancelToken) -> HelloVerifyResult {
        if let Some(res) = *self.unlock_detailed_result.lock().unwrap() {
            self.calls.lock().unwrap().push("unlock".to_string());
            if res.is_verified() {
                self.unlocked.store(true, Ordering::Release);
            }
            return res;
        }
        if self.unlock(ct) {
            HelloVerifyResult::Verified
        } else {
            HelloVerifyResult::Canceled
        }
    }

    fn verify_user(&self, _ct: &CancelToken) -> HelloVerifyResult {
        self.calls.lock().unwrap().push("verify_user".to_string());
        if let Some(res) = *self.unlock_detailed_result.lock().unwrap() {
            return res;
        }
        if self.unlock_result.load(Ordering::Acquire) {
            HelloVerifyResult::Verified
        } else {
            HelloVerifyResult::Canceled
        }
    }

    fn notify_privacy(&self, title: &str, body: &str) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("notify_privacy {title}: {body}"));
    }

    fn on_key_recovered(&self) {
        self.key_recovered_calls.fetch_add(1, Ordering::AcqRel);
        self.calls.lock().unwrap().push("key_recovered".to_string());
    }

    fn on_warnings_changed(&self) {
        self.warnings_changed_calls.fetch_add(1, Ordering::AcqRel);
        self.calls
            .lock()
            .unwrap()
            .push("warnings_changed".to_string());
    }

    fn ocr_retry(&self) -> Result<OcrRetry, AgentError> {
        self.calls.lock().unwrap().push("ocr_retry".to_string());
        self.ocr_retry_reply
            .lock()
            .unwrap()
            .clone()
            .ok_or(AgentError::NotSupported)
    }

    fn capture_recheck(&self) -> Result<CaptureRecheck, AgentError> {
        self.calls
            .lock()
            .unwrap()
            .push("capture_recheck".to_string());
        self.capture_recheck_reply
            .lock()
            .unwrap()
            .clone()
            .ok_or(AgentError::NotSupported)
    }

    fn process_created(&self, _pid: i32) -> Option<u64> {
        Some(self.process_created.load(Ordering::Acquire)).filter(|c| *c != 0)
    }

    fn mcp_client(&self, _server_pid: i32) -> br_core::ipc::mcp_gate::McpClientInfo {
        let key = self.mcp_client_key.lock().unwrap().clone();
        br_core::ipc::mcp_gate::McpClientInfo {
            display: if key.is_some() { "Claude (Claude.exe, signed by Anthropic, PBC)".to_string() } else { "An unknown program".to_string() },
            key,
            claim: None,
            ..Default::default()
        }
    }

    fn gate_caller(
        &self,
        _client_pid: i32,
        _created: Option<u64>,
        image: &str,
    ) -> br_core::ipc::gate_callers::OutsideCaller {
        if let Some(caller) = self.outside.lock().unwrap().clone() {
            return caller;
        }
        let known = is_test_program(image).then(|| TEST_READER_KEY.to_string());
        let Some(key) = self.gate_caller_key.lock().unwrap().clone().or(known) else {
            return br_core::ipc::gate_callers::OutsideCaller {
                image: image.to_string(),
                ..br_core::ipc::gate_callers::OutsideCaller::unknown()
            };
        };
        br_core::ipc::gate_callers::OutsideCaller {
            info: br_core::ipc::mcp_gate::McpClientInfo {
                display: key.clone(),
                key: Some(key.clone()),
                claim: None,
                check: br_core::ipc::mcp_gate::McpClientCheck::Signed,
            },
            once_key: Some(key),
            image: image.to_string(),
            process: None,
            via_cli: false,
        }
    }

    fn mcp_approve(
        &self,
        req: &br_core::ipc::mcp_gate::McpApprovalRequest,
        abandoned: &dyn Fn() -> bool,
    ) -> br_core::ipc::mcp_gate::McpApprovalReply {
        use br_core::ipc::mcp_gate::{McpApprovalAnswer, McpApprovalReply};
        if req.approval == br_contracts::mcp_tools::McpApproval::AskRead
            && self.approve_reads.load(Ordering::Acquire)
        {
            return McpApprovalAnswer::For15Minutes.into();
        }
        if let Some(wait) = req.pass_wait {
            self.pass_waits.lock().unwrap().push(wait);
            let retry = self.prompt_retry.lock().unwrap().take();
            let answer = if retry.is_some() { McpApprovalAnswer::Always } else { McpApprovalAnswer::Deny };
            return McpApprovalReply { answer, password: retry.map(zeroize::Zeroizing::new) };
        }
        self.offered.lock().unwrap().push(req.answers());
        let shown = std::time::Instant::now();
        self.mcp_details.lock().unwrap().push(req.detail.clone().unwrap_or_default());
        self.mcp_prompts.lock().unwrap().push(format!(
            "{}|{}|{}",
            req.tool,
            req.client.display,
            req.client.claim.clone().unwrap_or_default()
        ));
        while self.hold_prompt.load(Ordering::Acquire) && !abandoned() && shown.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if self.lock_during_prompt.load(Ordering::Acquire) {
            let pipes = self.pipes_unlocked.lock().unwrap().replace(false);
            self.status.lock().unwrap().locked = true;
            self.raise_status();
            self.status.lock().unwrap().locked = false;
            *self.pipes_unlocked.lock().unwrap() = pipes;
        }
        self.abandoned_seen
            .store(abandoned(), Ordering::Release);
        McpApprovalReply {
            answer: self.mcp_answer.lock().unwrap().unwrap_or(McpApprovalAnswer::Deny),
            password: self.prompt_password.lock().unwrap().clone().map(zeroize::Zeroizing::new),
        }
    }

    fn lock(&self) {
        self.calls.lock().unwrap().push("lock".to_string());
        self.unlocked.store(false, Ordering::Release);
        self.gate_locks.fetch_add(1, Ordering::AcqRel);
    }

    fn read_gate_locks(&self) -> u64 {
        self.gate_locks.load(Ordering::Acquire)
    }

    fn open_read_gate_since(&self, locks: u64) -> bool {
        let same = locks == self.read_gate_locks();
        if same {
            self.open_read_gate();
        }
        same
    }

    fn open_store_now(&self) {
        if self.lock_while_store_opens.load(Ordering::Acquire) {
            self.lock();
        }
    }

    fn open_read_gate(&self) {
        self.calls.lock().unwrap().push("opengate".to_string());
        self.unlocked.store(true, Ordering::Release);
    }

    fn consent(&self) {
        self.calls.lock().unwrap().push("consent".to_string());
    }

    fn save_replay(&self, ct: &CancelToken) -> Result<ReplayClip, AgentError> {
        if let Some(ref f) = *self.on_save_replay.lock().unwrap() {
            return f(ct);
        }
        let c = ReplayClip {
            id: "r1".to_string(),
            ts: Utc::now(),
            duration_ms: 120_000,
            bytes: 1000,
            encrypted: true,
            path: r"C:\x.mp4.enc".to_string(),
        };
        self.replays.lock().unwrap().push(c.clone());
        Ok(c)
    }

    fn list_replays(&self) -> Vec<ReplayClip> {
        if self.lock_during_replay_list.load(Ordering::Acquire) {
            *self.pipes_unlocked.lock().unwrap() = Some(false);
            self.status.lock().unwrap().locked = true;
        }
        self.replays.lock().unwrap().clone()
    }

    fn read_replay(&self, id: &str, offset: u64) -> Result<br_contracts::ReplayPart, AgentError> {
        self.calls.lock().unwrap().push(format!("read {id} {offset}"));
        Ok(br_contracts::ReplayPart { total: 3, bytes: vec![1, 2, 3] })
    }

    fn export_replay(&self, id: &str, path: &Path, ct: &CancelToken) -> Result<(), AgentError> {
        if let Some(ref f) = *self.on_export_replay.lock().unwrap() {
            return f(id, path, ct);
        }
        self.calls
            .lock()
            .unwrap()
            .push(format!("export {id} {}", path.display()));
        if self.replays.lock().unwrap().iter().any(|r| r.id == id) {
            Ok(())
        } else {
            Err(AgentError::NotFound)
        }
    }

    fn delete_replay(&self, id: &str) -> Result<(), AgentError> {
        let mut list = self.replays.lock().unwrap();
        let before = list.len();
        list.retain(|r| r.id != id);
        if list.len() == before {
            Err(AgentError::NotFound)
        } else {
            Ok(())
        }
    }

    fn panic(&self) {
        self.calls.lock().unwrap().push("panic".to_string());
    }

    fn bench(&self, _ct: &CancelToken) -> Result<BenchResult, AgentError> {
        Ok(BenchResult {
            chosen: "CPU".to_string(),
            devices: vec![BenchDevice {
                device: "CPU".to_string(),
                ep: "fake".to_string(),
                ok: true,
                image_ms: 1.0,
                text_ms: 1.0,
                cosine: 1.0,
                error: None,
                model: None,
                text_device: None,
                compile_ms: None,
                adapter: None,
                adapter_auto: false,
                mem_mb: None,
            }],
            tokens: None,
            chosen_adapter: None,
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        })
    }

    fn bench_full(&self, ct: &CancelToken) -> Result<BenchReport, AgentError> {
        Self::set_flag(&self.full_bench_started);
        if self.block_full_bench.load(Ordering::Acquire) {
            while !ct.is_cancelled() {
                ct.wait_timeout(Duration::from_millis(50));
            }
            Self::set_flag(&self.full_bench_cancelled);
            return Err(AgentError::Cancelled);
        }
        self.full_report
            .lock()
            .unwrap()
            .clone()
            .ok_or(AgentError::NotSupported)
    }

    fn models_list(&self) -> Result<ModelsList, AgentError> {
        self.models_list_reply
            .lock()
            .unwrap()
            .clone()
            .ok_or(AgentError::NotSupported)
    }

    fn models_download(
        &self,
        target: &str,
        emit: &mut dyn FnMut(ModelsProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        let hook = self.on_models_download.lock().unwrap().clone();
        if let Some(f) = hook {
            return f(target, emit, ct);
        }
        Err(AgentError::NotSupported)
    }

    fn update_status(&self) -> Result<UpdateStatus, AgentError> {
        self.update_status_reply
            .lock()
            .unwrap()
            .clone()
            .ok_or(AgentError::NotSupported)
    }

    fn update_check(&self, ct: &CancelToken) -> Result<UpdateStatus, AgentError> {
        let hook = self.on_update_check.lock().unwrap().clone();
        if let Some(f) = hook {
            return f(ct);
        }
        Err(AgentError::NotSupported)
    }

    fn update_download(
        &self,
        emit: &mut dyn FnMut(UpdateProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        let hook = self.on_update_download.lock().unwrap().clone();
        if let Some(f) = hook {
            return f(emit, ct);
        }
        Err(AgentError::NotSupported)
    }

    fn update_apply(&self) -> Result<UpdateStatus, AgentError> {
        let hook = self.on_update_apply.lock().unwrap().clone();
        if let Some(f) = hook {
            return f();
        }
        Err(AgentError::NotSupported)
    }

    fn on_panicked(&self, cb: Arc<dyn Fn() + Send + Sync>) -> ListenerGuard {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.panic_listeners.lock().unwrap().push((id, cb));
        let list = self.panic_listeners.clone();
        ListenerGuard::new(move || list.lock().unwrap().retain(|(lid, _)| *lid != id))
    }

    fn on_status_changed(&self, cb: Arc<dyn Fn(&AgentStatus) + Send + Sync>) -> ListenerGuard {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.status_listeners.lock().unwrap().push((id, cb));
        let list = self.status_listeners.clone();
        ListenerGuard::new(move || list.lock().unwrap().retain(|(lid, _)| *lid != id))
    }

    fn on_capture_stored(&self, cb: Arc<dyn Fn(&CaptureMeta) + Send + Sync>) -> ListenerGuard {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.capture_listeners.lock().unwrap().push((id, cb));
        let list = self.capture_listeners.clone();
        ListenerGuard::new(move || list.lock().unwrap().retain(|(lid, _)| *lid != id))
    }
}

pub struct FakeEmbedder {
    pub map: Mutex<HashMap<String, Vec<f32>>>,
    pub fail: AtomicBool,
    pub warm: AtomicBool,
    pub calls: AtomicI32,
    pub delay_ms: AtomicU64,
    pub on_embed: Mutex<Option<Box<dyn Fn(&str, &CancelToken) -> Result<Vec<f32>, EmbedError> + Send + Sync>>>,
}

impl Default for FakeEmbedder {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeEmbedder {
    pub fn new() -> Self {
        Self {
            map: Mutex::new(HashMap::new()),
            fail: AtomicBool::new(false),
            warm: AtomicBool::new(true),
            calls: AtomicI32::new(0),
            delay_ms: AtomicU64::new(0),
            on_embed: Mutex::new(None),
        }
    }
}

impl QueryEmbedder for FakeEmbedder {
    fn embed_query(&self, text: &str, ct: &CancelToken) -> Result<Vec<f32>, EmbedError> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        if let Some(ref f) = *self.on_embed.lock().unwrap() {
            return f(text, ct);
        }
        let d = self.delay_ms.load(Ordering::Acquire);
        if d > 0 && ct.wait_timeout(Duration::from_millis(d)) {
            return Err(EmbedError::Cancelled);
        }
        if self.fail.load(Ordering::Acquire) {
            return Err(EmbedError::Failed("worker down".to_string()));
        }
        if let Some(v) = self.map.lock().unwrap().get(text).cloned() {
            return Ok(v);
        }
        let mut h = 2166136261u32;
        for b in text.as_bytes() {
            h ^= *b as u32;
            h = h.wrapping_mul(16777619);
        }
        Ok(vec_seeded(h as i32))
    }

    fn warm(&self) -> bool {
        self.warm.load(Ordering::Acquire)
    }
}

pub struct FakeThumbs {
    pub cleared: AtomicI32,
    pub transcodes: Mutex<Vec<String>>,
}

impl Default for FakeThumbs {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeThumbs {
    pub fn new() -> Self {
        Self {
            cleared: AtomicI32::new(0),
            transcodes: Mutex::new(Vec::new()),
        }
    }
}

impl Thumbnailer for FakeThumbs {
    fn get_thumb(&self, id: &str, width: i32, _ct: &CancelToken) -> Option<ThumbData> {
        if id == "missing" {
            None
        } else {
            Some(ThumbData {
                id: id.to_string(),
                mime: "image/webp".to_string(),
                width,
                height: width * 9 / 16,
                bytes: vec![1, 2, 3],
            })
        }
    }

    fn clear_cache(&self) {
        self.cleared.fetch_add(1, Ordering::AcqRel);
    }

    fn transcode(&self, mut keyframe: ThumbData, target: &str) -> ThumbData {
        self.transcodes
            .lock()
            .unwrap()
            .push(format!("{}>{target}", keyframe.mime));
        if target == "ui" && keyframe.mime == "image/avif" {
            keyframe.mime = "image/webp".to_string();
            keyframe.bytes = vec![9, 9];
            keyframe
        } else if target == "jpeg" {
            keyframe.mime = "image/jpeg".to_string();
            keyframe.bytes = vec![0xFF, 0xD8];
            keyframe
        } else {
            keyframe
        }
    }
}

pub fn profile_this_pc() -> BenchReport {
    BenchReport {
        ts: DateTime::parse_from_rfc3339("2026-11-10T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc),
        took_ms: 1000,
        hardware: HardwareInfo {
            cpu: "Intel(R) Core(TM) Ultra 7 265K".to_string(),
            cores: 20,
            threads: 20,
            ram_mb: 32_768,
            has_battery: false,
            gpus: vec![GpuInfo {
                name: "Intel(R) Graphics".to_string(),
                vendor: "Intel".to_string(),
                integrated: true,
                vram_mb: 0,
                luid: "0x1".to_string(),
                driver: "32.0.101.6".to_string(),
                codecs: vec!["av1".into(), "hevc".into(), "h264".into()],
            }],
            npu: Some(NpuInfo {
                name: "Intel(R) AI Boost".to_string(),
                driver: "32.0.100.4".to_string(),
            }),
            monitors: vec![MonitorInfo {
                index: 0,
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                adapter: "Intel(R) Graphics".to_string(),
            }],
            os: "Windows 11 29704".to_string(),
        },
        inference: Some(BenchResult {
            chosen: "NPU".to_string(),
            devices: vec![BenchDevice {
                device: "NPU".to_string(),
                ep: "OpenVINO".to_string(),
                ok: true,
                image_ms: 90.0,
                text_ms: 12.0,
                cosine: 0.9995,
                error: None,
                model: None,
                text_device: None,
                compile_ms: None,
                adapter: None,
                adapter_auto: false,
                mem_mb: None,
            }],
            tokens: None,
            chosen_adapter: None,
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        }),
        encoders: vec![EncoderBench {
            adapter: "Intel(R) Graphics".to_string(),
            codec: "av1".to_string(),
            api: "vpl".to_string(),
            layout: "composited".to_string(),
            width: 1920,
            height: 1080,
            fps: 30,
            ok: true,
            encode_ms_p95: 8.5,
            cpu_percent: 1.5,
            working_set_mb: 90,
            error: None,
            resolution: None,
        }],
        capture: Some(CaptureBench {
            tick_ms: 1.2,
            keyframe_encode_ms: 6.5,
            cross_adapter_ms: 2.1,
            keyframe_encoder: None,
        }),
        search: None,
        recommendations: Vec::new(),
        cpu_threads: None,
        replay_skipped: false,
        undo: None,
    }
}

pub struct VerbFixture {
    _t: TempStore,
    pub store: Arc<EncryptedStore>,
    pub home: TempHome,
    pub settings: Arc<SettingsStore>,
    pub vault: Arc<KeyVault>,
    pub agent: Arc<FakeAgent>,
    pub store_open: Arc<AtomicBool>,
    pub p: Arc<CommandProcessor>,
}

impl VerbFixture {
    pub fn new() -> Self {
        let mut t = TempStore::new();
        let store = Arc::new(t.store.take().unwrap());
        let id = store
            .add_screen_capture(&screen(
                Utc::now() - ChronoDuration::minutes(5),
                "chrome.exe",
                "Acme invoice",
                true,
            ))
            .unwrap();
        store.set_embedding(&id, &vec_seeded(1), &vec_info()).unwrap();

        let home = TempHome::new(Some("dpapi"));
        let settings = Arc::new(SettingsStore::load(home.path()));
        let s_for_vault = settings.clone();
        let vault = Arc::new(KeyVault::new(
            home.path(),
            move || s_for_vault.current(),
            None,
            false,
        ));
        assert!(vault.try_load_silent().unwrap());

        let agent = Arc::new(FakeAgent::new());
        *agent.full_report.lock().unwrap() = Some(profile_this_pc());

        let store_open = Arc::new(AtomicBool::new(true));
        let st_clone = store.clone();
        let open_clone = store_open.clone();
        let_test_programs_read(&settings);
        let p = Arc::new(CommandProcessor::new(CommandDeps {
            settings: settings.clone(),
            store: Arc::new(move || {
                if open_clone.load(Ordering::Acquire) {
                    Some(st_clone.clone())
                } else {
                    None
                }
            }),
            keys: vault.clone(),
            agent: agent.clone(),
            embedder: Arc::new(FakeEmbedder::new()),
            thumbnailer: Arc::new(FakeThumbs::new()),
            purge_all: Arc::new(|_| 0),
            purge_all_undeleted: None,
            blobs: Some(Arc::new(BlobCipher::from_vault(vault.clone()))),
            home: Some(home.path().to_path_buf()),
            password: None,
            ai_key: None,
            describer: None,
            redactor: None,
            chat_http: None,
            chat_providers: None,
        }));
        p.attach();

        Self {
            _t: t,
            store,
            home,
            settings,
            vault,
            agent,
            store_open,
            p,
        }
    }

    pub fn ui() -> ClientSession {
        ClientSession::new(PipeKind::Ui, 101, r"C:\app\ui\BetterRecall.UI.exe")
    }

    pub fn pub_sess() -> ClientSession {
        ClientSession::new(PipeKind::Public, 100, r"C:\tools\client.exe")
    }

    pub fn mcp() -> ClientSession {
        let mut s = ClientSession::new(PipeKind::Mcp, 102, r"C:\app\betterrecall-mcp.exe");
        s.set_created_for_test(1);
        s
    }

    pub fn call(
        &self,
        s: &mut ClientSession,
        line: &str,
    ) -> (bool, Option<serde_json::Value>, Option<String>) {
        let r = self.p.handle(s, line, &CancelToken::none());
        assert!(!r.line.contains('\n'));
        Envelope::parse(&r.line).unwrap()
    }
}

pub fn let_test_programs_read(settings: &SettingsStore) {
    if settings.load_error().is_some() {
        return;
    }
    let list = serde_json::json!([{ "key": TEST_READER_KEY, "name": "test program" }]);
    assert_eq!(None, settings.try_update(&serde_json::json!({ "ipc": { "readClients": list } })));
}

pub const TEST_READER_KEY: &str = "signer:Test|reader.exe";

fn is_test_program(image: &str) -> bool {
    let me = std::env::current_exe().unwrap();
    image.eq_ignore_ascii_case(r"C:\tools\client.exe") || image.eq_ignore_ascii_case(&me.to_string_lossy())
}
