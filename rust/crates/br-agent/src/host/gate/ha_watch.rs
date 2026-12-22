// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Home Assistant trigger link: WebSocket client (auth, `state_changed` subscription) on its own thread, reconnect with backoff, fallback alert after repeated connect failures.

use std::collections::HashSet;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use br_core::integration_secrets::IntegrationSecrets;
use serde_json::{Value, json};
use zeroize::Zeroize;

use super::actions::check_https_rule;
use super::integrations::FAILURES_BEFORE_ALERT;
use super::model::extract_http_host;
use crate::util::AgentLog;

pub const HA_LINK_FALLBACK_ID: &str = "integration-home-assistant-link";
pub const BACKOFF_MS: [u64; 6] = [1_000, 2_000, 5_000, 15_000, 30_000, 60_000];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TICK: Duration = Duration::from_millis(500);
const PING_AFTER: Duration = Duration::from_secs(30);
const DEAD_AFTER: Duration = Duration::from_secs(75);
const MAX_HEADER: usize = 16 * 1024;
const MAX_MESSAGE: usize = 4 * 1024 * 1024;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HaState {
    pub ts: i64,
    pub entity: String,
    pub from: Option<String>,
    pub to: Option<String>,
}

pub(crate) type StateFn = Arc<dyn Fn(HaState) + Send + Sync>;
pub(crate) type AuditFn = Arc<dyn Fn(&str, bool) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WsTarget {
    pub tls: bool,
    pub host: String,
    pub host_header: String,
    pub port: u16,
    pub path: String,
    pub policy_host: String,
}

pub(crate) fn ws_target(base: &str) -> Result<WsTarget, String> {
    let base = base.trim().trim_end_matches('/');
    let policy_host = extract_http_host(base).ok_or_else(|| "Home Assistant URL is not set (Settings > Integrations)".to_string())?;
    check_https_rule(base, &policy_host)?;
    let uri: ureq::http::Uri = base.parse().map_err(|_| "invalid Home Assistant URL".to_string())?;
    if uri.query().is_some() || uri.authority().is_some_and(|a| a.as_str().contains('@')) {
        return Err("invalid Home Assistant URL".to_string());
    }
    let tls = uri.scheme_str().is_some_and(|s| s.eq_ignore_ascii_case("https"));
    let raw_host = uri.host().ok_or_else(|| "invalid Home Assistant URL".to_string())?;
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let host = raw_host.trim_start_matches('[').trim_end_matches(']').to_string();
    let host_header = match uri.port_u16() {
        Some(p) => format!("{raw_host}:{p}"),
        None => raw_host.to_string(),
    };
    let prefix = uri.path().trim_end_matches('/');
    Ok(WsTarget {
        tls,
        host,
        host_header,
        port,
        path: format!("{prefix}/api/websocket"),
        policy_host,
    })
}

pub(crate) struct HaWatch {
    key: String,
    stop: Arc<AtomicBool>,
    sock: Arc<Mutex<Option<TcpStream>>>,
}

impl HaWatch {
    pub fn start(key: String, url: &str, entities: Vec<String>, home: PathBuf, on_state: StateFn, on_audit: AuditFn) -> Option<HaWatch> {
        let stop = Arc::new(AtomicBool::new(false));
        let sock: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(None));
        let link = Link {
            url: url.to_string(),
            entities: entities.into_iter().collect(),
            home,
            stop: stop.clone(),
            sock: sock.clone(),
            on_state,
            on_audit,
        };
        match thread::Builder::new()
            .name("BetterRecall.HomeAssistantLink".to_string())
            .spawn(move || link.run())
        {
            Ok(_) => Some(HaWatch { key, stop, sock }),
            Err(_) => {
                AgentLog::warn("home assistant link: thread start failed");
                None
            }
        }
    }

    pub fn key_for(url: &str, entities: &[String], token_at: Option<SystemTime>) -> String {
        format!("{}\n{}\n{token_at:?}", url.trim(), entities.join(","))
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn stop(self) {
        self.stop.store(true, Ordering::Release);
        crate::host::fallbacks::clear(HA_LINK_FALLBACK_ID);
        if let Some(s) = self.sock.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

struct Link {
    url: String,
    entities: HashSet<String>,
    home: PathBuf,
    stop: Arc<AtomicBool>,
    sock: Arc<Mutex<Option<TcpStream>>>,
    on_state: StateFn,
    on_audit: AuditFn,
}

enum Conn {
    Plain(TcpStream),
    Tls(Box<native_tls::TlsStream<TcpStream>>),
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(buf),
            Conn::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(buf),
            Conn::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            Conn::Tls(s) => s.flush(),
        }
    }
}

impl Conn {
    fn tcp(&self) -> &TcpStream {
        match self {
            Conn::Plain(s) => s,
            Conn::Tls(s) => s.get_ref(),
        }
    }
}

impl Link {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn run(self) {
        let mut failures: u32 = 0;
        let mut was_up = false;
        while !self.stopped() {
            let mut up = false;
            let res = self.session(&mut up);
            if up {
                was_up = true;
                failures = 0;
            }
            if self.stopped() {
                break;
            }
            let reason = match res {
                Ok(()) => break,
                Err(e) => e,
            };
            let host = self.host_for_log();
            if up {
                AgentLog::warn(&format!("home assistant link lost: {host}: {reason}"));
                (self.on_audit)(&format!("integration home_assistant link lost -> {host}: {reason}"), false);
            }
            failures = failures.saturating_add(1);
            if (!up && failures == 1) || failures == FAILURES_BEFORE_ALERT {
                AgentLog::warn(&format!("home assistant link connect failed: {host}: {reason} ({failures} in a row)"));
                (self.on_audit)(&format!("integration home_assistant connect failed -> {host}: {reason}"), false);
            }
            if failures >= FAILURES_BEFORE_ALERT {
                crate::host::fallbacks::set(HA_LINK_FALLBACK_ID, "Home Assistant connection fails", None, failures);
            }
            let wait = BACKOFF_MS[(failures as usize).saturating_sub(1).min(BACKOFF_MS.len() - 1)];
            let until = Instant::now() + Duration::from_millis(wait);
            while Instant::now() < until && !self.stopped() {
                thread::sleep(Duration::from_millis(100));
            }
        }
        crate::host::fallbacks::clear(HA_LINK_FALLBACK_ID);
        if was_up || failures > 0 {
            let host = self.host_for_log();
            AgentLog::info(&format!("home assistant link closed: {host}"));
            (self.on_audit)(&format!("integration home_assistant link closed -> {host}"), true);
        }
    }

    fn host_for_log(&self) -> String {
        extract_http_host(&self.url).unwrap_or_else(|| "-".to_string())
    }

    fn connect(&self, t: &WsTarget) -> Result<Conn, String> {
        let addrs = (t.host.as_str(), t.port).to_socket_addrs().map_err(|_| "host not found".to_string())?;
        let mut last = "host not found".to_string();
        let mut tcp = None;
        for a in addrs {
            if self.stopped() {
                return Err("stopped".to_string());
            }
            match TcpStream::connect_timeout(&a, CONNECT_TIMEOUT) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) if e.kind() == ErrorKind::TimedOut => last = "timed out".to_string(),
                Err(_) => last = "connection refused".to_string(),
            }
        }
        let tcp = tcp.ok_or(last)?;
        let _ = tcp.set_nodelay(true);
        tcp.set_read_timeout(Some(CONNECT_TIMEOUT)).map_err(|_| "socket error".to_string())?;
        tcp.set_write_timeout(Some(CONNECT_TIMEOUT)).map_err(|_| "socket error".to_string())?;
        if let Ok(c) = tcp.try_clone() {
            *self.sock.lock().unwrap_or_else(|e| e.into_inner()) = Some(c);
        }
        if self.stopped() {
            return Err("stopped".to_string());
        }
        if !t.tls {
            return Ok(Conn::Plain(tcp));
        }
        let connector = native_tls::TlsConnector::new().map_err(|_| "tls error".to_string())?;
        match connector.connect(&t.host, tcp) {
            Ok(s) => Ok(Conn::Tls(Box::new(s))),
            Err(native_tls::HandshakeError::Failure(_)) => Err("tls certificate or handshake failed".to_string()),
            Err(native_tls::HandshakeError::WouldBlock(_)) => Err("timed out".to_string()),
        }
    }

    fn session(&self, up: &mut bool) -> Result<(), String> {
        let t = ws_target(&self.url)?;
        let Some(token) = IntegrationSecrets::new(&self.home).read(IntegrationSecrets::HOME_ASSISTANT) else {
            return Err("token not set".to_string());
        };
        let mut token = Some(token);
        let res = self.pump(&t, &mut token, up);
        if let Some(mut tk) = token.take() {
            tk.zeroize();
        }
        *self.sock.lock().unwrap_or_else(|e| e.into_inner()) = None;
        res
    }

    fn pump(&self, t: &WsTarget, token: &mut Option<String>, up: &mut bool) -> Result<(), String> {
        let mut conn = self.connect(t)?;
        let mut buf: Vec<u8> = Vec::new();
        handshake(&mut conn, t, &mut buf)?;
        conn.tcp().set_read_timeout(Some(READ_TICK)).map_err(|_| "socket error".to_string())?;
        let mut auth_sent = false;
        let mut next_id: u64 = 1;
        let mut last_rx = Instant::now();
        let mut ping_sent = false;
        let mut msg: Vec<u8> = Vec::new();
        let mut tmp = [0u8; 8192];
        loop {
            if self.stopped() {
                let _ = write_frame(&mut conn, 0x8, &[]);
                return Ok(());
            }
            loop {
                let frame = match parse_frame(&buf) {
                    Ok(Some(f)) => f,
                    Ok(None) => break,
                    Err(e) => return Err(e),
                };
                let payload: Vec<u8> = unmask(&buf[frame.start..frame.start + frame.len], frame.mask);
                buf.drain(..frame.start + frame.len);
                match frame.opcode {
                    0x9 => write_frame(&mut conn, 0xA, &payload)?,
                    0xA => {}
                    0x8 => return Err("closed by Home Assistant".to_string()),
                    0x0..=0x2 => {
                        if msg.len() + payload.len() > MAX_MESSAGE {
                            return Err("message too large".to_string());
                        }
                        msg.extend_from_slice(&payload);
                        if !frame.fin {
                            continue;
                        }
                        let text = std::mem::take(&mut msg);
                        let Ok(v) = serde_json::from_slice::<Value>(&text) else { continue };
                        let items = match v {
                            Value::Array(a) => a,
                            other => vec![other],
                        };
                        for item in items {
                            match item.get("type").and_then(Value::as_str).unwrap_or("") {
                                "auth_required" if !auth_sent => {
                                    let Some(mut tk) = token.take() else {
                                        return Err("token not set".to_string());
                                    };
                                    let mut line = json!({ "type": "auth", "access_token": tk }).to_string();
                                    // PRIVACY: the token lives only in this frame; wipe both copies right after the write.
                                    tk.zeroize();
                                    let w = write_frame(&mut conn, 0x1, line.as_bytes());
                                    line.zeroize();
                                    w?;
                                    auth_sent = true;
                                }
                                "auth_ok" => {
                                    *up = true;
                                    let sub = json!({ "id": next_id, "type": "subscribe_events", "event_type": "state_changed" });
                                    next_id += 1;
                                    write_frame(&mut conn, 0x1, sub.to_string().as_bytes())?;
                                    crate::host::fallbacks::clear(HA_LINK_FALLBACK_ID);
                                    let host = self.host_for_log();
                                    AgentLog::info(&format!("home assistant link connected: {host}"));
                                    (self.on_audit)(&format!("integration home_assistant link connected -> {host}"), true);
                                }
                                "auth_invalid" => return Err("token refused".to_string()),
                                "result" if item.get("success").and_then(Value::as_bool) == Some(false) => {
                                    return Err("subscription refused".to_string());
                                }
                                "event" => {
                                    if let Some(st) = state_change(&item, &self.entities) {
                                        (self.on_state)(st);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => return Err("bad frame".to_string()),
                }
            }
            match conn.read(&mut tmp) {
                Ok(0) => return Err("connection closed".to_string()),
                Ok(n) => {
                    if buf.len() + n > MAX_MESSAGE + MAX_HEADER {
                        return Err("message too large".to_string());
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    last_rx = Instant::now();
                    ping_sent = false;
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    let idle = last_rx.elapsed();
                    if idle >= DEAD_AFTER {
                        return Err("timed out".to_string());
                    }
                    if idle >= PING_AFTER && !ping_sent && *up {
                        let ping = json!({ "id": next_id, "type": "ping" });
                        next_id += 1;
                        write_frame(&mut conn, 0x1, ping.to_string().as_bytes())?;
                        ping_sent = true;
                    }
                }
                Err(_) => return Err("connection lost".to_string()),
            }
        }
    }
}

pub(crate) fn state_change(item: &Value, entities: &HashSet<String>) -> Option<HaState> {
    let ev = item.get("event")?;
    if ev.get("event_type").and_then(Value::as_str) != Some("state_changed") {
        return None;
    }
    let data = ev.get("data")?;
    let entity = data.get("entity_id")?.as_str()?.to_ascii_lowercase();
    if !entities.contains(&entity) {
        return None;
    }
    let state_of = |k: &str| {
        data.get(k)
            .and_then(|s| s.get("state"))
            .and_then(Value::as_str)
            .map(|s| s.chars().take(255).collect::<String>())
    };
    let from = state_of("old_state");
    let to = state_of("new_state");
    if from == to {
        return None;
    }
    Some(HaState { ts: chrono::Utc::now().timestamp_millis(), entity, from, to })
}

fn handshake(conn: &mut Conn, t: &WsTarget, buf: &mut Vec<u8>) -> Result<(), String> {
    let mut raw = [0u8; 16];
    br_core::win32::fill_random(&mut raw);
    let key = base64(&raw);
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nUser-Agent: BetterRecall\r\n\r\n",
        t.path, t.host_header
    );
    conn.write_all(req.as_bytes()).map_err(|_| "connection lost".to_string())?;
    let mut tmp = [0u8; 2048];
    let end = loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
        if buf.len() > MAX_HEADER {
            return Err("not a Home Assistant server".to_string());
        }
        match conn.read(&mut tmp) {
            Ok(0) => return Err("connection closed".to_string()),
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err("timed out".to_string()),
            Err(_) => return Err("connection lost".to_string()),
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).to_string();
    buf.drain(..end + 4);
    check_upgrade(&head, &key)
}

pub(crate) fn check_upgrade(head: &str, key: &str) -> Result<(), String> {
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or("");
    let code = status.split_whitespace().nth(1).unwrap_or("");
    if code != "101" {
        return Err(match code {
            "401" | "403" => "refused by Home Assistant".to_string(),
            "404" => "WebSocket API not found".to_string(),
            "" => "not a Home Assistant server".to_string(),
            _ => format!("status {}", code.chars().filter(char::is_ascii_digit).take(3).collect::<String>()),
        });
    }
    let want = accept_key(key);
    let ok = lines.any(|l| {
        l.split_once(':')
            .is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case("sec-websocket-accept") && v.trim() == want)
    });
    if ok { Ok(()) } else { Err("not a Home Assistant server".to_string()) }
}

pub(crate) fn accept_key(key: &str) -> String {
    base64(&br_core::win32::sha1(format!("{key}{WS_GUID}").as_bytes()))
}

pub(crate) fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub mask: Option<[u8; 4]>,
    pub start: usize,
    pub len: usize,
}

pub(crate) fn parse_frame(buf: &[u8]) -> Result<Option<Frame>, String> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let fin = buf[0] & 0x80 != 0;
    let opcode = buf[0] & 0x0f;
    let masked = buf[1] & 0x80 != 0;
    let mut pos = 2usize;
    let len = match buf[1] & 0x7f {
        126 => {
            if buf.len() < 4 {
                return Ok(None);
            }
            pos = 4;
            usize::from(u16::from_be_bytes([buf[2], buf[3]]))
        }
        127 => {
            if buf.len() < 10 {
                return Ok(None);
            }
            pos = 10;
            let mut b = [0u8; 8];
            b.copy_from_slice(&buf[2..10]);
            let n = u64::from_be_bytes(b);
            if n > MAX_MESSAGE as u64 {
                return Err("message too large".to_string());
            }
            n as usize
        }
        n => usize::from(n),
    };
    if len > MAX_MESSAGE {
        return Err("message too large".to_string());
    }
    let mask = if masked {
        if buf.len() < pos + 4 {
            return Ok(None);
        }
        let m = [buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]];
        pos += 4;
        Some(m)
    } else {
        None
    };
    if buf.len() < pos + len {
        return Ok(None);
    }
    Ok(Some(Frame { fin, opcode, mask, start: pos, len }))
}

fn unmask(data: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    match mask {
        Some(m) => data.iter().enumerate().map(|(i, b)| b ^ m[i % 4]).collect(),
        None => data.to_vec(),
    }
}

pub(crate) fn encode_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0f));
    let n = payload.len();
    if n < 126 {
        out.push(0x80 | n as u8);
    } else if n <= u16::MAX as usize {
        out.push(0x80 | 126);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(n as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

fn write_frame(conn: &mut Conn, opcode: u8, payload: &[u8]) -> Result<(), String> {
    let mut mask = [0u8; 4];
    br_core::win32::fill_random(&mut mask);
    let mut frame = encode_frame(opcode, payload, mask);
    let res = conn.write_all(&frame).and_then(|_| conn.flush());
    // PRIVACY: the auth frame carries the token (masked, still recoverable); wipe the buffer.
    frame.zeroize();
    res.map_err(|_| "connection lost".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_or_cleared_token_restarts_the_link() {
        let _why = br_testwhy::why!("s20 E10: the link key held only URL and entities, so a cleared Home Assistant token kept delivering events on the old connection; the key now holds the time the stored token changed");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("ha-token-{}", std::process::id()));
        let store = IntegrationSecrets::new(&home);
        let key = || HaWatch::key_for("http://ha.local", &["light.desk".to_string()], store.changed_at(IntegrationSecrets::HOME_ASSISTANT));
        let none = key();
        store.set(IntegrationSecrets::HOME_ASSISTANT, "first").unwrap();
        let first = key();
        thread::sleep(Duration::from_millis(30));
        store.set("other", "x").unwrap();
        assert_eq!(first, key(), "another secret does not restart the link");
        store.set(IntegrationSecrets::HOME_ASSISTANT, "second").unwrap();
        let second = key();
        store.clear(IntegrationSecrets::HOME_ASSISTANT).unwrap();
        let cleared = key();
        let _ = std::fs::remove_dir_all(&home);
        assert!(none != first && first != second);
        assert_eq!(none, cleared);
    }
}
