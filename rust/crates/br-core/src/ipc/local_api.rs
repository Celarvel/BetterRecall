// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Localhost API: HTTP/1.1 on 127.0.0.1 only, bearer token, Host/Origin refusal; each route is one public pipe line run by CommandProcessor.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use br_contracts::Envelope;
use br_contracts::gate_names::{GATE_RULE_NAME_ERROR, gate_rule_name_ok, gate_rule_wire};
use chrono::{DateTime, Utc};
use serde_json::Value;
use zeroize::Zeroize;

use crate::ipc::read_access;
use crate::cancel::{CancelSource, CancelToken};
use crate::ipc::command_processor::{CommandProcessor, Reply, Subscription, valid_gate_message_name};
use crate::ipc::local_api_token::LocalApiShared;
use crate::ipc::pipe_server::{ImageAllowedFn, check_peer};
use crate::ipc::process_info::ProcessInfo;
use crate::log::Log;

const MAX_HEADER: usize = 8 * 1024;
const MAX_BODY: usize = 64 * 1024;
const MAX_CONNS: usize = 16;
const MAX_STREAMS: usize = 4;
const AUTH_FAIL_LIMIT: usize = 10;
const AUTH_WINDOW: Duration = Duration::from_secs(60);
const REQUESTS_PER_MINUTE: usize = 120;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_LIMIT: Duration = Duration::from_secs(10);
const KEEPALIVE_TICKS: u32 = 15;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Line(String),
    Stream(String),
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Default)]
struct Limiter {
    fails: VecDeque<Instant>,
    requests: VecDeque<Instant>,
}

impl Limiter {
    fn prune(q: &mut VecDeque<Instant>, now: Instant) {
        while q
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= AUTH_WINDOW)
        {
            q.pop_front();
        }
    }
}

struct Ctx {
    port: u16,
    processor: Arc<CommandProcessor>,
    shared: Arc<LocalApiShared>,
    image_allowed: ImageAllowedFn,
    conns: Mutex<HashMap<u64, TcpStream>>,
    streams: AtomicUsize,
    limiter: Mutex<Limiter>,
    ct: CancelToken,
}

impl Ctx {
    fn locked_out(&self) -> bool {
        let mut l = self.limiter.lock().unwrap_or_else(|e| e.into_inner());
        Limiter::prune(&mut l.fails, Instant::now());
        l.fails.len() >= AUTH_FAIL_LIMIT
    }

    fn note_fail(&self) {
        let mut l = self.limiter.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        Limiter::prune(&mut l.fails, now);
        l.fails.push_back(now);
    if l.fails.len() == AUTH_FAIL_LIMIT {
        Log::warn("local api: too many bad token attempts, refusing bad tokens for a minute");
    }
    }

    fn over_rate(&self) -> bool {
        let mut l = self.limiter.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        Limiter::prune(&mut l.requests, now);
        if l.requests.len() >= REQUESTS_PER_MINUTE {
            return true;
        }
        l.requests.push_back(now);
        false
    }
}

pub struct LocalApiServer {
    port: u16,
    configured: i32,
    cts: CancelSource,
    ctx: Arc<Ctx>,
    accept: Mutex<Option<JoinHandle<()>>>,
}

impl LocalApiServer {
    pub fn start(
        port: u16,
        processor: Arc<CommandProcessor>,
        image_allowed: ImageAllowedFn,
    ) -> std::io::Result<Self> {
        // PRIVACY: bound to 127.0.0.1 only; never to all interfaces.
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))?;
        let actual = listener.local_addr()?.port();
        let shared = processor.local_api().clone();
        let cts = CancelSource::new();
        let ctx = Arc::new(Ctx {
            port: actual,
            processor,
            shared: shared.clone(),
            image_allowed,
            conns: Mutex::new(HashMap::new()),
            streams: AtomicUsize::new(0),
            limiter: Mutex::new(Limiter::default()),
            ct: cts.token(),
        });
        let ctx_accept = ctx.clone();
        let handle = thread::Builder::new()
            .name("BetterRecall.LocalApi".to_string())
            .spawn(move || accept_loop(listener, ctx_accept))?;
        shared.set_listening(actual);
        Log::info(&format!("local api listening on 127.0.0.1:{actual}"));
        Ok(Self {
            port: actual,
            configured: i32::from(port),
            cts,
            ctx,
            accept: Mutex::new(Some(handle)),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn configured_port(&self) -> i32 {
        self.configured
    }

    pub fn stop(&self) {
        self.cts.cancel();
        // PRIVACY: turning the switch or Recall Gate off closes every open connection, streams included.
        let conns: Vec<TcpStream> = self
            .ctx
            .conns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(_, s)| s)
            .collect();
        for c in conns {
            let _ = c.shutdown(Shutdown::Both);
        }
        let handle = self.accept.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
            let woken = (0..3).any(|_| {
                h.is_finished() || TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_ok()
            });
            if woken {
                let _ = h.join();
            } else {
                Log::warn("local api: the listener did not wake, it ends with the next connection");
            }
            self.ctx.shared.set_listening(0);
            Log::info("local api stopped");
        }
    }
}

impl Drop for LocalApiServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(listener: TcpListener, ctx: Arc<Ctx>) {
    let mut next_id = 0u64;
    while !ctx.ct.is_cancelled() {
        match listener.accept() {
            Ok((stream, peer)) => {
                if ctx.ct.is_cancelled() {
                    break;
                }
                if !peer.ip().is_loopback() {
                    continue;
                }
                let accepted = Utc::now();
                let full = ctx.conns.lock().unwrap_or_else(|e| e.into_inner()).len() >= MAX_CONNS;
                if full {
                    let mut s = stream;
                    let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
                    respond(&mut s, 503, &Envelope::error("Too many connections."), "");
                    continue;
                }
                next_id += 1;
                let id = next_id;
                if let Ok(clone) = stream.try_clone() {
                    ctx.conns
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id, clone);
                } else {
                    continue;
                }
                let ctx_conn = ctx.clone();
                let spawned = thread::Builder::new()
                    .name("BetterRecall.LocalApiConn".to_string())
                    .spawn(move || {
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            serve_conn(&ctx_conn, stream, peer, accepted);
                        }));
                        if res.is_err() {
                            Log::error("local api request failed (panic)");
                        }
                        if let Some(s) = ctx_conn
                            .conns
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&id)
                        {
                            let _ = s.shutdown(Shutdown::Both);
                        }
                    });
                if spawned.is_err() {
                    ctx.conns.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                }
            }
            Err(_) => {
                ctx.ct.wait_timeout(Duration::from_millis(250));
            }
        }
    }
}

fn serve_conn(ctx: &Ctx, mut stream: TcpStream, peer: SocketAddr, accepted: DateTime<Utc>) {
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let req = match read_request(&mut stream, REQUEST_LIMIT) {
        Ok(r) => {
            let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
            r
        }
        Err((code, msg)) => {
            respond(&mut stream, code, &Envelope::error(msg), "");
            return;
        }
    };
    let pid = tcp_owner_pid(peer.port(), ctx.port);
    let peer_info = pid.map(|p| ProcessInfo::read(p, ProcessInfo::session_of(p)));
    let image = peer_info
        .as_ref()
        .and_then(|p| p.image.clone())
        .unwrap_or_default();
    let refuse = |stream: &mut TcpStream, code: u16, why: &str, msg: &str, extra: &str, count_fail: bool, throttle: bool| {
        if count_fail {
            ctx.note_fail();
        }
        Log::info(&format!("local api refused: {why}"));
        let session = ctx.processor.http_session(pid.unwrap_or(-1), &image);
        let verb = format!("http refused {why}");
        if throttle {
            ctx.processor.audit_http_throttled(&session, &verb);
        } else {
            ctx.processor.audit_http(&session, &verb);
        }
        respond(stream, code, &Envelope::error(msg), extra);
    };

    // PRIVACY: any Origin header means a browser page; refuse so web pages cannot reach the API (no CORS).
    if req.header("origin").is_some() {
        refuse(&mut stream, 403, "origin", "Requests from web pages are refused.", "", false, true);
        return;
    }
    // PRIVACY: Host must name this PC's loopback, which stops DNS-rebinding pages.
    if !host_ok(req.header("host"), ctx.port) {
        refuse(&mut stream, 403, "host", "The Host header must be 127.0.0.1 or localhost.", "", false, true);
        return;
    }
    let token = req
        .header("authorization")
        .and_then(|v| {
            let (scheme, tok) = v.trim().split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then(|| tok.trim())
        })
        .unwrap_or("");
    // PRIVACY: bearer token on every call; only its SHA-256 is stored and compared.
    // PRIVACY: check the token before lockout so bad-token attempts never lock out a valid token.
    if !ctx.shared.verify(token) {
        if ctx.locked_out() {
            respond(
                &mut stream,
                429,
                &Envelope::error("Too many failed token attempts. Try again in a minute."),
                "",
            );
            return;
        }
        refuse(
            &mut stream,
            401,
            "token",
            "A valid API token is required.",
            "WWW-Authenticate: Bearer\r\n",
            true,
            false,
        );
        return;
    }
    if ctx.over_rate() {
        let session = ctx.processor.http_session(pid.unwrap_or(-1), &image);
        ctx.processor.audit_http_throttled(&session, "http refused rate");
        respond(&mut stream, 429, &Envelope::error(CommandProcessor::ERR_RATE), "");
        return;
    }
    let (Some(pid), Some(info)) = (pid, peer_info.as_ref()) else {
        refuse(&mut stream, 403, "unidentified", "BetterRecall could not identify this program.", "", false, false);
        return;
    };
    // PRIVACY: same peer checks as the public pipe: this user and session, medium integrity, no AppContainer, ipc.allowClients.
    if let Some(why) = check_peer(&ctx.image_allowed, info, Some(accepted)) {
        refuse(
            &mut stream,
            403,
            why,
            "This program is not allowed to use the localhost API.",
            "",
            false,
            false,
        );
        return;
    }
    let mut session = ctx.processor.http_session(pid, &image);
    let route = match route(&req.method, &req.path, &req.query, &req.body) {
        Ok(r) => r,
        Err((code, msg)) => {
            ctx.processor.audit_http(&session, &format!("http {code}"));
            respond(&mut stream, code, &Envelope::error(msg), "");
            return;
        }
    };

    ctx.processor.audit_http_connect(&session);
    let req_cts = Arc::new(CancelSource::linked(&ctx.ct));
    match route {
        Route::Line(line) => {
            let reply = ctx.processor.handle(&mut session, &line, &req_cts.token());
            write_reply(&mut stream, reply, &req_cts);
        }
        Route::Stream(line) => {
            if ctx.streams.fetch_add(1, Ordering::AcqRel) >= MAX_STREAMS {
                ctx.streams.fetch_sub(1, Ordering::AcqRel);
                ctx.processor.audit_http(&session, "gate subscribe refused limit");
                respond(&mut stream, 429, &Envelope::error("Too many open event streams."), "");
            } else {
                let reply = ctx.processor.handle(&mut session, &line, &req_cts.token());
                serve_stream(ctx, &mut stream, reply, &req_cts);
                ctx.streams.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
    req_cts.cancel();
}

fn write_reply(stream: &mut TcpStream, mut reply: Reply, cts: &CancelSource) {
    if let Some(producer) = reply.stream.take() {
        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson; charset=utf-8\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n";
        if stream.write_all(head.as_bytes()).is_err() {
            cts.cancel();
            return;
        }
        let rx = spawn_producer(producer);
        for mut line in rx {
            let ok = stream.write_all(line.as_bytes()).is_ok() && stream.write_all(b"\n").is_ok();
            line.zeroize();
            if !ok || cts.is_cancelled() {
                cts.cancel();
                break;
            }
        }
        return;
    }
    if reply.subscribe != Subscription::None {
        respond(stream, 501, &Envelope::error("Not available over HTTP."), "");
        return;
    }
    let code = status_for_line(&reply.line);
    respond(stream, code, &reply.line, "");
    reply.line.zeroize();
}

fn serve_stream(ctx: &Ctx, stream: &mut TcpStream, mut reply: Reply, cts: &Arc<CancelSource>) {
    let Some(producer) = reply.stream.take() else {
        write_reply(stream, reply, cts);
        return;
    };
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n";
    let generation = ctx.shared.generation();
    let rx = spawn_producer(producer);
    let drain_handle = stream.try_clone().ok().and_then(|mut reader| {
        let _ = reader.set_read_timeout(Some(Duration::from_secs(1)));
        let drain_cts = Arc::clone(cts);
        thread::Builder::new()
            .name("BetterRecall.LocalApiSubDrain".to_string())
            .spawn(move || {
                let mut buf = [0u8; 64];
                while !drain_cts.is_cancelled() {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(_) => continue,
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }
                drain_cts.cancel();
            })
            .ok()
    });
    let mut ok = stream.write_all(head.as_bytes()).is_ok();
    let mut idle = 0u32;
    while ok && !cts.is_cancelled() && ctx.shared.generation() == generation {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(mut line) => {
                if cts.is_cancelled() || ctx.shared.generation() != generation {
                    line.zeroize();
                    break;
                }
                idle = 0;
                let one_line = line.replace(['\r', '\n'], " ");
                line.zeroize();
                let mut event = format!("data: {one_line}\n\n");
                ok = stream.write_all(event.as_bytes()).is_ok();
                event.zeroize();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                idle += 1;
                if idle >= KEEPALIVE_TICKS {
                    idle = 0;
                    ok = stream.write_all(b": keepalive\n\n").is_ok();
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    cts.cancel();
    let _ = stream.shutdown(Shutdown::Both);
    if let Some(h) = drain_handle {
        let _ = h.join();
    }
}

fn spawn_producer(producer: crate::ipc::command_processor::StreamProducer) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::sync_channel::<String>(64);
    let _ = thread::Builder::new()
        .name("BetterRecall.LocalApiStream".to_string())
        .spawn(move || {
            let tx_err = tx.clone();
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let mut emit = |l: String| {
                    let _ = tx.send(l);
                };
                producer(&mut emit);
            }));
            if res.is_err() {
                Log::error("local api stream failed");
                let _ = tx_err.send(Envelope::error(CommandProcessor::ERR_INTERNAL));
            }
        });
    rx
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        423 => "Locked",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn respond(stream: &mut TcpStream, code: u16, body: &str, extra: &str) {
    let mut out = format!(
        "HTTP/1.1 {code} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n{extra}\r\n{body}",
        reason(code),
        body.len()
    );
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.flush();
    out.zeroize();
}

pub fn status_for_line(line: &str) -> u16 {
    if line.starts_with("{\"ok\":true") {
        return 200;
    }
    let msg = serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    let lower = msg.to_ascii_lowercase();
    if [read_access::ERR_PENDING, read_access::ERR_DENIED, read_access::ERR_BLOCKED].contains(&msg.as_str()) {
        403
    } else if msg == CommandProcessor::ERR_RATE {
        429
    } else if msg == CommandProcessor::ERR_INTERNAL {
        500
    } else if msg == CommandProcessor::ERR_NOT_FOUND {
        404
    } else if lower.contains("locked") {
        423
    } else if lower.contains("not allowed")
        || lower.contains(" is off")
        || lower.contains(" are off")
        || lower.contains("could not identify")
        || lower.contains("allow-list")
    {
        403
    } else {
        400
    }
}

pub fn host_ok(host: Option<&str>, port: u16) -> bool {
    let Some(h) = host else {
        return false;
    };
    let h = h.trim().to_ascii_lowercase();
    let (name, p) = match h.rsplit_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (h.as_str(), None),
    };
    (name == "127.0.0.1" || name == "localhost") && p.is_none_or(|p| p == port.to_string())
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

// LOCK: the whole request has one time limit, so a client that sends a byte now and then cannot hold a connection.
fn read_part(stream: &mut TcpStream, buf: &mut [u8], end: Instant) -> Result<usize, (u16, &'static str)> {
    let late = (408, "The request timed out.");
    let left = end.saturating_duration_since(Instant::now()).min(READ_TIMEOUT);
    if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
        return Err(late);
    }
    stream.read(buf).map_err(|_| late)
}

fn read_request(stream: &mut TcpStream, limit: Duration) -> Result<Request, (u16, &'static str)> {
    let end = Instant::now() + limit;
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > MAX_HEADER {
            return Err((431, "Request headers are too large."));
        }
        let n = read_part(stream, &mut tmp, end)?;
        if n == 0 {
            return Err((400, "Incomplete request."));
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let mut raw_headers = [httparse::EMPTY_HEADER; 32];
    let mut parsed = httparse::Request::new(&mut raw_headers);
    match parsed.parse(&buf[..header_end]) {
        Ok(httparse::Status::Complete(_)) => {}
        _ => return Err((400, "Bad request.")),
    }
    let method = parsed.method.unwrap_or("").to_string();
    let target = parsed.path.unwrap_or("");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    let mut headers = Vec::new();
    for h in parsed.headers.iter() {
        let name = h.name.to_ascii_lowercase();
        let value = String::from_utf8_lossy(h.value).into_owned();
        if matches!(name.as_str(), "host" | "content-length" | "authorization" | "origin")
            && headers.iter().any(|(n, _): &(String, String)| *n == name)
        {
            return Err((400, "Duplicate header."));
        }
        headers.push((name, value));
    }
    if headers.iter().any(|(n, _)| n == "transfer-encoding") {
        return Err((501, "Chunked bodies are not supported. Send Content-Length."));
    }
    let len = match headers.iter().find(|(n, _)| n == "content-length") {
        Some((_, v)) => v.trim().parse::<usize>().map_err(|_| (400, "Bad Content-Length."))?,
        None => 0,
    };
    if len > MAX_BODY {
        return Err((413, "The body is larger than 64 KB."));
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < len {
        let n = read_part(stream, &mut tmp, end)?;
        if n == 0 {
            return Err((400, "Incomplete body."));
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(len);
    Ok(Request {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn pct_decode(s: &str, plus_space: bool) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = s.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' if plus_space => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (pct_decode(k, true)? == key).then(|| pct_decode(v, true)).flatten()
    })
}

fn compact_payload(body: &[u8], lenient: bool) -> Result<String, (u16, &'static str)> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(String::new());
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(v) => Ok(v.to_string()),
        Err(_) if lenient => {
            let text = std::str::from_utf8(body).map_err(|_| (400, "The body is not UTF-8 text."))?;
            Ok(Value::String(text.to_string()).to_string())
        }
        Err(_) => Err((400, "The body is not valid JSON.")),
    }
}

pub fn route(method: &str, path: &str, query: &str, body: &[u8]) -> Result<Route, (u16, &'static str)> {
    let segs: Vec<String> = path
        .trim_start_matches('/')
        .trim_end_matches('/')
        .split('/')
        .map(|s| pct_decode(s, false))
        .collect::<Option<Vec<_>>>()
        .ok_or((400, "Bad path."))?;
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    let bad_name = (400, "Names use letters, digits, _ . : and - (up to 64).");
    let bad_rule = (400, GATE_RULE_NAME_ERROR);
    let line = match (method, segs.as_slice()) {
        ("GET", ["status"]) => "status".to_string(),
        ("GET", ["search"]) => {
            let q = query_param(query, "q").filter(|q| !q.trim().is_empty()).ok_or((400, "Add ?q=<text>."))?;
            let mut obj = serde_json::Map::new();
            obj.insert("q".to_string(), Value::String(q));
            if let Some(limit) = query_param(query, "limit") {
                let n: i64 = limit.parse().map_err(|_| (400, "limit must be a number."))?;
                obj.insert("limit".to_string(), Value::from(n));
            }
            format!("search {}", Value::Object(obj))
        }
        ("POST", ["search"]) => {
            let v: Value = serde_json::from_slice(body).map_err(|_| (400, "The body is not valid JSON."))?;
            if !v.is_object() {
                return Err((400, "The body must be a JSON object."));
            }
            format!("search {v}")
        }
        ("GET", ["gate", "status"]) => "gate status".to_string(),
        ("GET", ["gate", "list"]) => "gate list".to_string(),
        ("GET", ["gate", "history", rule]) if gate_rule_name_ok(rule) => {
            format!("gate history {}", gate_rule_wire(rule))
        }
        ("POST", ["gate", "run", rule]) if gate_rule_name_ok(rule) => {
            format!("gate run {} {}", gate_rule_wire(rule), compact_payload(body, false)?)
                .trim_end()
                .to_string()
        }
        ("POST", ["gate", "emit", name]) if valid_gate_message_name(name) => {
            format!("gate emit {name} {}", compact_payload(body, false)?).trim_end().to_string()
        }
        ("POST", ["hook", name]) if valid_gate_message_name(name) => {
            format!("gate emit {name} {}", compact_payload(body, true)?).trim_end().to_string()
        }
        ("GET", ["gate", "subscribe"]) => return Ok(Route::Stream("gate subscribe".to_string())),
        (_, ["gate", "history" | "run", _]) => return Err(bad_rule),
        (_, ["gate", "emit", _]) | (_, ["hook", _]) => return Err(bad_name),
        (_, ["status" | "search"])
        | (_, ["gate", "status" | "list" | "subscribe"]) => {
            return Err((405, "Method not allowed."));
        }
        _ => return Err((404, "Unknown endpoint.")),
    };
    Ok(Route::Line(line))
}

fn port_of(v: u32) -> u16 {
    u16::from_be((v & 0xFFFF) as u16)
}

fn tcp_owner_pid(client_port: u16, server_port: u16) -> Option<i32> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
    };
    const AF_INET: u32 = 2;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    let loopback = u32::from_ne_bytes([127, 0, 0, 1]);
    let mut size = 0u32;
    // SAFETY: a null table pointer asks only for the needed size in `size`.
    unsafe { GetExtendedTcpTable(None, &mut size, false, AF_INET, TCP_TABLE_OWNER_PID_ALL, 0) };
    for _ in 0..4 {
        let mut buf = vec![0u32; (size as usize).div_ceil(4) + 64];
        let mut bytes = (buf.len() * 4) as u32;
        // SAFETY: buf is a writable, u32-aligned buffer of `bytes` bytes for MIB_TCPTABLE_OWNER_PID.
        let rc = unsafe {
            GetExtendedTcpTable(
                Some(buf.as_mut_ptr().cast()),
                &mut bytes,
                false,
                AF_INET,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if rc == ERROR_INSUFFICIENT_BUFFER {
            size = bytes;
            continue;
        }
        if rc != 0 {
            return None;
        }
        let row_words = std::mem::size_of::<MIB_TCPROW_OWNER_PID>() / 4;
        let n = (buf[0] as usize).min((buf.len() - 1) / row_words);
        // SAFETY: the table holds dwNumEntries rows right after the count; n is capped to the buffer.
        let rows = unsafe {
            std::slice::from_raw_parts(buf.as_ptr().add(1).cast::<MIB_TCPROW_OWNER_PID>(), n)
        };
        return rows
            .iter()
            .find(|r| {
                r.dwLocalAddr == loopback
                    && r.dwRemoteAddr == loopback
                    && port_of(r.dwLocalPort) == client_port
                    && port_of(r.dwRemotePort) == server_port
            })
            .and_then(|r| (r.dwOwningPid != 0).then_some(r.dwOwningPid as i32));
    }
    None
}

pub fn pick_port() -> u16 {
    for _ in 0..20 {
        let mut b = [0u8; 2];
        crate::win32::fill_random(&mut b);
        let port = 20000 + (u16::from_le_bytes(b) % 20000);
        if TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)).is_ok() {
            return port;
        }
    }
    TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dripping_client_is_cut_off() {
        let _why = br_testwhy::why!("s21 D15: the 5 s limit counted per read, so a program without a token that sent one byte every few seconds held a connection for hours and 16 of them blocked the API; the whole request has one limit");
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let drip = thread::spawn(move || {
            for b in b"GET /status HTTP/1.1\r\nHost: x\r\n".iter().cycle().take(40) {
                if client.write_all(&[*b]).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            let _ = client.write_all(b"\r\n\r\n");
        });
        let started = Instant::now();
        let res = read_request(&mut server, Duration::from_secs(1));
        let took = started.elapsed();
        drop(server);
        drip.join().unwrap();
        assert_eq!(res.err().map(|e| e.0), Some(408));
        assert!(took < Duration::from_secs(3), "{took:?}");
    }
}
