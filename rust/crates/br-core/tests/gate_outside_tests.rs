// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate for other programs over a real public pipe: rule names, long lines, subscriptions.

mod common;

use std::time::Duration;

use br_contracts::{Envelope, LineProtocol, PurgeNotice};
use br_core::ipc::local_api::{LocalApiServer, Route, route};
use br_core::{CancelToken, GateCall, PipeClient, PipeConnectResult, PipeKind, PipeServer, ProcessInfo};
use common::a3::test_pipe_name;
use common::ports::PortFixture;
use serde_json::json;

struct Outside {
    f: PortFixture,
    name: String,
    server: PipeServer,
}

impl Outside {
    fn new() -> Self {
        let f = PortFixture::new();
        *f.agent.gate_caller_key.lock().unwrap() = Some("signer:Test".to_string());
        f.set_settings(json!({
            "ipc": { "enabled": true },
            "gate": { "enabled": true, "allowOutsideTrigger": true, "outsideClients": ["signer:Test"] },
        }));
        let name = test_pipe_name("gate-out");
        let p = f.p.clone();
        let server = PipeServer::new(&name, PipeKind::Public, |_| true, move |conn, ct| p.serve(conn, &ct), None);
        server.start().unwrap();
        Self { f, name, server }
    }

    fn connect(&self) -> PipeClient {
        let me = ProcessInfo::current_image().unwrap();
        let (r, c) = PipeClient::connect(&self.name, &me, 2000, &CancelToken::none());
        assert_eq!(PipeConnectResult::Ok, r);
        c.unwrap()
    }

    fn ask(&self, line: &str) -> String {
        self.connect()
            .request_timeout(line, Duration::from_secs(5), &CancelToken::none())
            .unwrap()
            .expect("a reply")
    }

    fn calls(&self) -> Vec<GateCall> {
        std::mem::take(&mut *self.f.agent.gate_calls.lock().unwrap())
    }
}

impl Drop for Outside {
    fn drop(&mut self) {
        self.server.stop();
    }
}

#[test]
fn rules_with_spaces_and_other_letters_can_be_run_from_outside() {
    let _why = br_testwhy::why!("s20 E14/B14: 'gate run Notify me' was read as rule 'Notify' with the payload 'me', and the localhost API and the UI verbs refused names with spaces, brackets or non-ASCII letters; names may be JSON strings and any printable text passes");
    let o = Outside::new();
    for (line, name, has_payload) in [
        ("gate run Notify me", "Notify me", false),
        (r#"gate run "Notify me 2" {"a":1}"#, "Notify me 2", true),
        (r#"gate run Đóng cửa (tối) {"a":1}"#, "Đóng cửa (tối)", true),
        ("gate run Notify 1", "Notify", true),
    ] {
        let _ = o.ask(line);
        match o.calls().as_slice() {
            [GateCall::Run { rule, payload, .. }] => assert_eq!((name, has_payload), (rule.as_str(), payload.is_some()), "{line}"),
            other => panic!("{line}: {} calls", other.len()),
        }
    }
    let mut ui = PortFixture::ui();
    let _ = o.f.call(&mut ui, r#"gate disable "Lock (night)""#);
    assert!(matches!(o.calls().as_slice(), [GateCall::Enable { rule, on: false, .. }] if rule == "Lock (night)"));
    for (method, path, body, want) in [
        ("POST", "/gate/run/Lamp%201", &b"{\"on\": true}"[..], r#"gate run "Lamp 1" {"on":true}"#),
        ("GET", "/gate/history/%C4%90%C3%A8n", &b""[..], r#"gate history "Đèn""#),
    ] {
        match route(method, path, "", body) {
            Ok(Route::Line(line)) => assert_eq!(want, line),
            _ => panic!("{path} was refused"),
        }
    }
    assert!(route("GET", "/gate/history/a%0Ab", "", b"").is_err());
}

#[test]
fn long_gate_payloads_pass_and_other_lines_stay_short() {
    let _why = br_testwhy::why!("s20 C12: a gate payload over 4 KB closed the public pipe with 'Line exceeds 4096 bytes.' although 60 KB is documented; gate lines may be long, all others keep the short limit");
    let o = Outside::new();
    let payload = json!({ "text": "x".repeat(59_000) }).to_string();
    let _ = o.ask(&format!("gate emit big {payload}"));
    assert!(matches!(o.calls().as_slice(), [GateCall::Emit { message, payload: Some(_), .. }] if message == "big"));
    let too_long = |line: String| Envelope::parse(&o.ask(&line)).unwrap().2.unwrap();
    assert_eq!("Line exceeds 4096 bytes.", too_long(format!("search {}", "x".repeat(5000))));
    let over = "x".repeat(LineProtocol::MAX_GATE_REQUEST_BYTES);
    assert_eq!("Line exceeds 131072 bytes.", too_long(format!("gate emit big {over}")));
    assert!(o.calls().is_empty());
}

#[test]
fn deleted_rows_do_not_close_a_gate_subscription() {
    let _why = br_testwhy::why!("s20 B1: every removed row (retention, storage limit, dropped image, deleted replay) closed all 'gate subscribe' streams; only a purge by the user closes them");
    let o = Outside::new();
    let mut c = o.connect();
    let ack = c.request_timeout("gate subscribe", Duration::from_secs(5), &CancelToken::none()).unwrap().unwrap();
    assert!(ack.contains("subscribed"), "{ack}");
    let notice = |reason: &str| PurgeNotice {
        reason: reason.to_string(),
        ids: vec!["s_1".to_string()],
        from: None,
        to: None,
        newest: None,
        scope: None,
    };
    for reason in ["drop", "retention", "space", "replay"] {
        o.f.p.on_store_purged(&notice(reason));
    }
    let open = c.read_line_timeout(Duration::from_millis(600), &CancelToken::none());
    assert!(open.is_err(), "the stream must still be open: {open:?}");
    o.f.p.on_store_purged(&notice("purge"));
    let mut c2 = o.connect();
    let ack = c2.request_timeout("gate subscribe", Duration::from_secs(5), &CancelToken::none()).unwrap().unwrap();
    assert!(ack.contains("subscribed"), "{ack}");
    o.f.p.on_store_purged(&notice("purge"));
    let closed = c2.read_line_timeout(Duration::from_secs(5), &CancelToken::none());
    assert!(matches!(closed, Ok(None)), "a purge closes the stream: {closed:?}");
}

#[test]
fn localhost_api_and_pipe_accept_the_same_message_names_r10() {
    let _why = br_testwhy::why!("0.7.1 R10: gate emit on the pipe and gate_emit in MCP accept ':' in message names, the localhost API refused it; all three use one check");
    let o = Outside::new();
    let _ = o.ask("gate emit door:open");
    assert!(matches!(o.calls().as_slice(), [GateCall::Emit { message, .. }] if message == "door:open"));
    for path in ["/gate/emit/door:open", "/gate/emit/door%3Aopen", "/hook/door:open"] {
        match route("POST", path, "", b"") {
            Ok(Route::Line(line)) => assert_eq!("gate emit door:open", line),
            _ => panic!("{path} was refused"),
        }
    }
    for path in ["/gate/emit/a%20b", "/hook/a%0Ab", "/gate/emit/%C4%91"] {
        assert!(route("POST", path, "", b"").is_err(), "{path}");
    }
}

#[test]
fn localhost_api_answers_without_a_polling_delay_and_stops_at_once_b19() {
    let _why = br_testwhy::why!("0.8.0 B19: the accept loop looked for a new connection every 100 ms, so each request waited up to 100 ms; accept blocks now and stop() wakes it with one connection");
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpStream};
    use std::time::Instant;
    let f = PortFixture::new();
    let server = LocalApiServer::start(0, f.p.clone(), std::sync::Arc::new(|_: Option<&str>| true)).unwrap();
    let mut took: Vec<Duration> = (0..15)
        .map(|_| {
            let t = Instant::now();
            let mut c = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port())).unwrap();
            c.write_all(b"GET /v1/status HTTP/1.1\r\nHost: evil.example\r\n\r\n").unwrap();
            let mut reply = String::new();
            let _ = c.read_to_string(&mut reply);
            assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
            t.elapsed()
        })
        .collect();
    took.sort();
    assert!(took[0] < Duration::from_millis(50), "{took:?}");
    let port = server.port();
    let t = Instant::now();
    server.stop();
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err(), "the port is closed");
}

#[test]
fn web_pages_cannot_lock_the_local_api_and_its_calls_are_audited() {
    let _why = br_testwhy::why!("sweep 20 B3, B5 (ac4e868c): refused requests of a web page counted as failed tokens, so a page could lock out the user's own program for a minute; and /status and a locked /search over HTTP left no line in the audit");
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpStream};
    let f = PortFixture::new();
    let token = f.p.local_api().regenerate().unwrap();
    let server = LocalApiServer::start(0, f.p.clone(), std::sync::Arc::new(|_: Option<&str>| true)).unwrap();
    let ask = |path: &str, headers: &str| {
        let mut c = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port())).unwrap();
        c.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{headers}\r\n", server.port()).as_bytes()).unwrap();
        let mut reply = String::new();
        let _ = c.read_to_string(&mut reply);
        reply
    };
    for _ in 0..12 {
        let reply = ask("/status", "Origin: https://evil.example\r\n");
        assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
    }
    let mine = format!("Authorization: Bearer {token}\r\n");
    let reply = ask("/status", &mine);
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    f.set_settings(json!({ "ipc": { "workWhileLocked": false } }));
    f.agent.unlocked.store(false, std::sync::atomic::Ordering::SeqCst);
    *f.agent.pipes_unlocked.lock().unwrap() = Some(false);
    let _ = ask("/search?q=test", &mine);
    let verbs: Vec<String> = f.store.read_audit(50).unwrap().into_iter().map(|a| a.verb).collect();
    assert!(verbs.iter().any(|v| v == "status"), "{verbs:?}");
    assert!(verbs.iter().any(|v| v.starts_with("search refused")), "{verbs:?}");
    server.stop();
}
