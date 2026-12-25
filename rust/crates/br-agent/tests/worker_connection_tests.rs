// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use br_contracts::{BinaryFrame, WorkerRequest};

use br_agent::worker::{CRASHED_ELSEWHERE_MESSAGE, WorkerClient, WorkerConnection, WorkerSupervisor};

use common::{FakeWorker, GatedDuplexStream, cancel_after, resp_ok, until};

#[test]
fn a_question_whether_the_model_is_loaded_is_no_activity() {
    let _why = br_testwhy::why!("U8 review 8: the settings search asks with an empty text whether the search model is loaded, and each question restarted the idle time of the worker");
    let sup = WorkerSupervisor::new(FakeWorker::new(), PathBuf::from("x"), || 120);
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    let conn = sup.ensure(&ct.token()).unwrap();
    thread::sleep(Duration::from_millis(400));
    client.embed_words_if_loaded("", &ct.token());
    let idle = conn.idle_ms();
    assert!(idle >= 300, "the question counts as activity: idle {idle} ms");
    client.embed_words_if_loaded("dark mode", &ct.token());
    assert!(conn.idle_ms() < idle, "a real search is activity");
}

#[test]
fn query_embed_is_written_before_waiting_background_requests() {
    let _why = br_testwhy::why!("62f7d8f: interactive search waited behind queued background embeds; priority write gate must send query embeds before waiting background requests");
    let launcher = FakeWorker::new();
    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let running = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let o_cb = order.clone();
    let r_cb = running.clone();
    let g_cb = gate.clone();
    launcher.set_handler(move |req, payload| {
        if req.op == "hello" {
            return None;
        }
        let label = if req.op == "embed_image" {
            format!("image{}", payload[0])
        } else {
            format!("{}:{}", req.op, req.kind.as_deref().unwrap_or(""))
        };
        o_cb.lock().unwrap().push(label);
        if req.op == "transcribe" {
            r_cb.fetch_add(1, Ordering::AcqRel);
            let (l, cv) = &*g_cb;
            let mut g = l.lock().unwrap();
            while !*g {
                let (g2, _) = cv.wait_timeout(g, Duration::from_secs(10)).unwrap();
                g = g2;
            }
        }
        None
    });
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    let conn = sup.ensure(&ct.token()).unwrap();

    let c0 = client.clone();
    let tok0 = ct.token();
    let t = thread::spawn(move || c0.transcribe(&vec![0.0; 1600], "mic", "auto", &tok0));
    assert!(until(
        || running.load(Ordering::Acquire) >= 1,
        Duration::from_secs(10)
    ));

    let big = |mark: u8| {
        let mut b = vec![0u8; 2 << 20];
        b[0] = mark;
        b
    };
    let c1 = client.clone();
    let tok1 = ct.token();
    let i1 = thread::spawn(move || c1.embed_image(&big(1), "image/webp", None, &tok1));
    assert!(until(
        || {
            let st = conn.write_gate_state();
            st.held && st.normal == 0 && st.urgent == 0
        },
        Duration::from_secs(20)
    ));
    let c2 = client.clone();
    let tok2 = ct.token();
    let i2 = thread::spawn(move || c2.embed_image(&big(2), "image/webp", None, &tok2));
    assert!(until(
        || conn.write_gate_state().normal == 1,
        Duration::from_secs(20)
    ));
    let c3 = client.clone();
    let tok3 = ct.token();
    let q = thread::spawn(move || c3.embed_text("where is the invoice", "query", &tok3));
    assert!(until(
        || conn.write_gate_state().urgent == 1,
        Duration::from_secs(20)
    ));
    {
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }
    t.join().unwrap().unwrap();
    i1.join().unwrap().unwrap();
    i2.join().unwrap().unwrap();
    q.join().unwrap().unwrap();
    assert_eq!(
        vec!["transcribe:", "image1", "embed_text:query", "image2"],
        *order.lock().unwrap()
    );
    sup.dispose();
}

#[test]
fn same_tick_urgent_preemption_blames_first_on_wire_in_worker_connection() {
    let _why = br_testwhy::why!("e4aac63: urgent query preempting a normal job in the same tick blamed the normal job on crash; monotonic write sequence must blame first op on wire");
    let stream = GatedDuplexStream::new();
    let conn = WorkerConnection::new(stream.clone(), Some(Arc::new(|| 1000)));
    let ct = cancel_after(Duration::from_secs(30));

    let c1 = conn.clone();
    let tok1 = ct.token();
    let r1 = thread::spawn(move || {
        c1.send(
            WorkerRequest {
                id: 0,
                op: "embed_text".to_string(),
                text: Some("one".to_string()),
                kind: Some("document".to_string()),
                ..Default::default()
            },
            &[],
            &tok1,
            false,
        )
    });
    assert!(stream.wait_first_write_entered(Duration::from_secs(10)));

    let c2 = conn.clone();
    let tok2 = ct.token();
    let r2 = thread::spawn(move || {
        c2.send(
            WorkerRequest {
                id: 0,
                op: "embed_text".to_string(),
                text: Some("two".to_string()),
                kind: Some("document".to_string()),
                ..Default::default()
            },
            &[],
            &tok2,
            false,
        )
    });
    assert!(until(
        || conn.write_gate_state().normal == 1,
        Duration::from_secs(10)
    ));

    let c3 = conn.clone();
    let tok3 = ct.token();
    let r3 = thread::spawn(move || {
        c3.send(
            WorkerRequest {
                id: 0,
                op: "embed_text".to_string(),
                text: Some("three".to_string()),
                kind: Some("query".to_string()),
                ..Default::default()
            },
            &[],
            &tok3,
            true,
        )
    });
    assert!(until(
        || conn.write_gate_state().urgent == 1,
        Duration::from_secs(10)
    ));

    stream.release_first_write();
    assert!(until(
        || stream.writes() == 3 && !conn.write_gate_state().held,
        Duration::from_secs(10)
    ));
    assert_eq!(vec![1, 3, 2], stream.written_ids());

    let mut reply1 = resp_ok(1);
    reply1.dim = Some(4);
    reply1.ms = Some(1.0);
    stream.push_reply(&reply1, &BinaryFrame::floats_to_bytes(&[1.0, 0.0, 0.0, 0.0]));
    r1.join().unwrap().unwrap();

    stream.close_inbound();
    let e3 = r3.join().unwrap().expect_err("r3 fails");
    let e2 = r2.join().unwrap().expect_err("r2 fails");
    assert_eq!("Worker pipe closed.", e3.message());
    assert_eq!(CRASHED_ELSEWHERE_MESSAGE, e2.message());
    conn.dispose();
}

#[test]
fn a3_dispose_completes_queued_write_job_with_error() {
    let _why = br_testwhy::why!("A3 (6b6a810): transcribe request queued at worker connection close hung forever; dispose must drain writer queue and fail queued jobs");
    let stream = GatedDuplexStream::new();
    let conn = WorkerConnection::new_without_writer_for_test(stream, Some(Arc::new(|| 1000)));

    let c1 = conn.clone();
    let handle = thread::spawn(move || {
        c1.send(
            WorkerRequest {
                id: 0,
                op: "transcribe".to_string(),
                ..Default::default()
            },
            &[1, 2, 3, 4],
            &br_core::CancelToken::none(),
            false,
        )
    });

    assert!(
        until(|| conn.queued_writes_for_test() == 1, Duration::from_secs(5)),
        "expected WriteJob to be queued"
    );

    conn.dispose();

    let err = handle
        .join()
        .expect("sender thread panicked")
        .expect_err("queued job must fail on dispose");
    assert!(
        matches!(err, br_agent::worker::WorkerError::Transport(_)),
        "expected Transport error, got {err:?}"
    );
}

fn send_op(
    conn: &Arc<WorkerConnection>,
    ct: &Arc<br_core::CancelSource>,
    op: &str,
) -> thread::JoinHandle<Result<br_agent::worker::WorkerReply, br_agent::worker::WorkerError>> {
    let c = conn.clone();
    let tok = ct.token();
    let op = op.to_string();
    thread::spawn(move || {
        c.send(
            WorkerRequest {
                id: 0,
                op,
                text: Some("t".to_string()),
                kind: Some("document".to_string()),
                ..Default::default()
            },
            &[],
            &tok,
            false,
        )
    })
}

#[test]
fn a_crash_with_both_lanes_busy_blames_the_first_op_of_each_lane() {
    let _why = br_testwhy::why!("documented: with parallel worker lanes, a crash blames the first running op in each lane and not ops queued behind them (c1ddc43, agents.md 3.3)");
    let stream = GatedDuplexStream::new();
    let conn = WorkerConnection::new(stream.clone(), Some(Arc::new(|| 1000)));
    let ct = cancel_after(Duration::from_secs(30));
    let r1 = send_op(&conn, &ct, "ocr");
    assert!(stream.wait_first_write_entered(Duration::from_secs(10)));
    let r2 = send_op(&conn, &ct, "embed_text");
    assert!(until(|| conn.write_gate_state().normal == 1, Duration::from_secs(10)));
    stream.release_first_write();
    assert!(until(|| stream.writes() == 2, Duration::from_secs(10)));
    let r3 = send_op(&conn, &ct, "embed_text");
    assert!(until(
        || stream.writes() == 3 && !conn.write_gate_state().held,
        Duration::from_secs(10)
    ));
    stream.close_inbound();
    assert_eq!("Worker pipe closed.", r1.join().unwrap().expect_err("ocr").message());
    assert_eq!("Worker pipe closed.", r2.join().unwrap().expect_err("embed").message());
    assert_eq!(CRASHED_ELSEWHERE_MESSAGE, r3.join().unwrap().expect_err("queued").message());
    conn.dispose();
}

#[test]
fn a_crash_does_not_blame_ops_queued_behind_an_exclusive_op() {
    let _why = br_testwhy::why!("S17-2-01 (bcd1132): worker crash blamed ops queued behind bench/benchThreads and poisoned embed counts; serving_ids must stop at first Exclusive op");
    let stream = GatedDuplexStream::new();
    let conn = WorkerConnection::new(stream.clone(), Some(Arc::new(|| 1000)));
    let ct = cancel_after(Duration::from_secs(30));
    let r1 = send_op(&conn, &ct, "ocr");
    assert!(stream.wait_first_write_entered(Duration::from_secs(10)));
    stream.release_first_write();
    assert!(until(|| stream.writes() == 1, Duration::from_secs(10)));
    let r2 = send_op(&conn, &ct, "bench");
    assert!(until(|| stream.writes() == 2, Duration::from_secs(10)));
    let r3 = send_op(&conn, &ct, "embed_text");
    let r4 = send_op(&conn, &ct, "transcribe");
    assert!(until(
        || stream.writes() == 4 && !conn.write_gate_state().held,
        Duration::from_secs(10)
    ));
    stream.close_inbound();
    assert_eq!("Worker pipe closed.", r1.join().unwrap().expect_err("ocr").message());
    assert_eq!(CRASHED_ELSEWHERE_MESSAGE, r2.join().unwrap().expect_err("bench").message());
    assert_eq!(CRASHED_ELSEWHERE_MESSAGE, r3.join().unwrap().expect_err("embed").message());
    assert_eq!(CRASHED_ELSEWHERE_MESSAGE, r4.join().unwrap().expect_err("audio").message());
    conn.dispose();
}

#[test]
fn a_reply_in_one_lane_does_not_hide_a_stuck_op_in_the_other() {
    let _why = br_testwhy::why!("documented: lane reply refreshes liveness for its own lane only, while id-0 keepalive refreshes all lanes (c1ddc43, agents.md 3.3)");
    let now = Arc::new(std::sync::atomic::AtomicI64::new(1000));
    let n = now.clone();
    let stream = GatedDuplexStream::new();
    let conn = WorkerConnection::new(stream.clone(), Some(Arc::new(move || n.load(Ordering::Acquire))));
    let ct = cancel_after(Duration::from_secs(30));
    let embed = send_op(&conn, &ct, "embed_text");
    assert!(stream.wait_first_write_entered(Duration::from_secs(10)));
    stream.release_first_write();
    let ocr = send_op(&conn, &ct, "ocr");
    assert!(until(|| stream.writes() == 2, Duration::from_secs(10)));
    let ids = stream.written_ids();
    now.store(5000, Ordering::Release);
    stream.push_reply(&resp_ok(ids[1]), &[]);
    ocr.join().unwrap().unwrap();
    assert_eq!(Some(("embed_text".to_string(), 4000)), conn.oldest());
    stream.push_reply(&resp_ok(0), &[]);
    assert!(until(
        || conn.oldest() == Some(("embed_text".to_string(), 0)),
        Duration::from_secs(10)
    ));
    stream.close_inbound();
    let _ = embed.join().unwrap();
    conn.dispose();
}
