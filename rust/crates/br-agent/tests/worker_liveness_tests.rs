// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use br_core::{CancelSource, CancelToken};

use br_agent::native::{liveness_now_ms, tick_count64};
use br_agent::scheduling::EmbeddingScheduler;
use br_agent::worker::worker_supervisor::SupervisorOptions;
use br_agent::worker::{
    CRASHED_ELSEWHERE_MESSAGE, STOPPED_MESSAGE, WorkerClient, WorkerError, WorkerSupervisor,
};

use common::{FakeWorker, cancel_after, until};

#[test]
fn unresponsive_rule() {
    let _why = br_testwhy::why!("4e4c946 / a875bbe: worker liveness recycles after 90 s without a frame while exempting hello and bench (agents.md 2.3)");
    assert!(WorkerSupervisor::is_unresponsive("embed_image", 90_000, 90_000));
    assert!(!WorkerSupervisor::is_unresponsive("embed_text", 89_000, 90_000));
    assert!(WorkerSupervisor::is_unresponsive("transcribe", 90_000, 90_000));
    assert!(!WorkerSupervisor::is_unresponsive("bench", 3_600_000, 90_000));
    assert!(!WorkerSupervisor::is_unresponsive("hello", 3_600_000, 90_000));
}

#[test]
fn hung_worker_is_recycled_with_untimed_callers() {
    let _why = br_testwhy::why!("4e4c946 / a875bbe: hung worker never restarted when callers waited without timeouts; supervisor must recycle, back off, and recover");
    let now = Arc::new(AtomicI64::new(1_000));
    let n_cb = now.clone();
    let hung = Arc::new(AtomicBool::new(true));
    let hung_cb = hung.clone();
    let launcher = FakeWorker::new();
    launcher.set_no_reply(move |req| hung_cb.load(Ordering::Acquire) && req.op == "embed_text");
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            unresponsive_after: Duration::from_millis(300),
            liveness_clock: Some(Arc::new(move || n_cb.load(Ordering::Acquire))),
            start_timer: false,
            backoff_base_ms: 500,
            ..Default::default()
        },
    );
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();

    let c2 = client.clone();
    let tok2 = ct.token();
    let job = thread::spawn(move || c2.embed_text("x", "document", &tok2));
    assert!(
        launcher.wait_seen("embed_text", Some("x"), Duration::from_secs(5)),
        "embed_text never reached worker"
    );
    now.fetch_add(100, Ordering::AcqRel);
    sup.check_now();
    assert!(sup.is_running());

    now.fetch_add(250, Ordering::AcqRel);
    sup.check_now();
    let e = job.join().unwrap().expect_err("hung request must fail");
    assert!(!matches!(e, WorkerError::Cancelled), "{}", e.message());
    assert_eq!(1, sup.recycled());
    assert_eq!(1, launcher.kills());
    assert!(!sup.is_running());
    assert_eq!(1, sup.failures());
    assert!(client.embed_text("x", "query", &ct.token()).is_err());

    hung.store(false, Ordering::Release);
    let mut v = None;
    assert!(
        until(
            || {
                if let Ok(vec) = client.embed_text("abc", "query", &ct.token()) {
                    v = Some(vec);
                    true
                } else {
                    false
                }
            },
            Duration::from_secs(5),
        ),
        "worker did not restart after backoff"
    );
    assert_eq!(3.0, v.unwrap()[0]);
    assert_eq!(2, launcher.starts());
    assert_eq!(0, sup.failures());
    sup.dispose();
}

#[test]
fn hung_worker_is_recycled_after_caller_timeouts() {
    let _why = br_testwhy::why!("4e4c946 / a875bbe: worker hung after caller timed out was never recycled; abandoned owed request must still trigger recycle");
    let now = Arc::new(AtomicI64::new(1_000));
    let n_cb = now.clone();
    let launcher = FakeWorker::new();
    launcher.set_no_reply(|req| req.op == "embed_text");
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            unresponsive_after: Duration::from_millis(300),
            liveness_clock: Some(Arc::new(move || n_cb.load(Ordering::Acquire))),
            start_timer: false,
            ..Default::default()
        },
    );
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();

    let cs = Arc::new(CancelSource::new());
    let tok = cs.token();
    let c2 = client.clone();
    let call = thread::spawn(move || c2.embed_text("x", "query", &tok));
    assert!(launcher.wait_seen("embed_text", Some("x"), Duration::from_secs(5)));
    cs.cancel();
    let _ = call.join().unwrap();

    now.fetch_add(350, Ordering::AcqRel);
    sup.check_now();
    assert!(until(
        || sup.recycled() == 1 && !sup.is_running(),
        Duration::from_secs(5)
    ));
    sup.dispose();
}

#[test]
fn late_replies_keep_a_slow_worker_alive() {
    let _why = br_testwhy::why!("4e4c946 / a875bbe: old 3-timeout rule killed slow but replying workers; late replies must keep worker alive without recycling");
    let launcher = FakeWorker::new();
    launcher.set_handler(|req, _| {
        if req.op == "embed_text" {
            thread::sleep(Duration::from_millis(150));
        }
        None
    });
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            unresponsive_after: Duration::from_millis(100),
            ..Default::default()
        },
    );
    let client = WorkerClient::new(sup.clone());
    client.prewarm(&CancelToken::none()).unwrap();
    for _ in 0..3 {
        let cs = cancel_after(Duration::from_millis(30));
        let _ = client.embed_text("x", "query", &cs.token());
        thread::sleep(Duration::from_millis(300));
        sup.check_now();
        assert!(sup.is_running());
    }
    assert_eq!(0, sup.recycled());
    assert_eq!(1, launcher.starts());
    sup.dispose();
}

#[test]
fn keepalives_prevent_recycling_slow_transcribe_and_embed() {
    let _why = br_testwhy::why!("a875bbe: long transcribe and embed ops tripped the 90 s liveness cutoff; id-0 keepalives must reset liveness timer (agents.md 2.3)");
    let now = Arc::new(AtomicI64::new(1_000));
    let n_cb = now.clone();
    let gate = Arc::new((Mutex::new(0usize), Condvar::new()));
    let g_cb = gate.clone();
    let launcher = FakeWorker::new();
    launcher.set_handler(move |req, _| {
        if req.op == "transcribe" || req.op == "embed_image" {
            let (l, cv) = &*g_cb;
            let mut g = l.lock().unwrap();
            while *g == 0 {
                let (g2, _) = cv.wait_timeout(g, Duration::from_secs(5)).unwrap();
                g = g2;
            }
            *g -= 1;
        }
        None
    });
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            unresponsive_after: Duration::from_millis(300),
            liveness_clock: Some(Arc::new(move || n_cb.load(Ordering::Acquire))),
            start_timer: false,
            ..Default::default()
        },
    );
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    let conn = sup.ensure(&ct.token()).unwrap();

    let c1 = client.clone();
    let tok1 = ct.token();
    let t = thread::spawn(move || c1.transcribe(&vec![0.0; 1600], "mic", "auto", &tok1));
    assert!(launcher.wait_seen("transcribe", None, Duration::from_secs(5)));
    let c2 = client.clone();
    let tok2 = ct.token();
    let e = thread::spawn(move || c2.embed_text("abc", "document", &tok2));
    assert!(until(|| conn.pending() == 2, Duration::from_secs(5)));

    for _ in 0..4 {
        now.fetch_add(200, Ordering::AcqRel);
        sup.check_now();
        assert!(sup.is_running());
        assert!(launcher.send_keepalive());
        assert!(
            until(
                || conn.oldest().is_some_and(|(_, ms)| ms == 0),
                Duration::from_secs(5)
            ),
            "keepalive did not reset liveness timer"
        );
    }
    {
        *gate.0.lock().unwrap() += 1;
        gate.1.notify_all();
    }
    assert_eq!("1600 samples", t.join().unwrap().unwrap().text);
    assert_eq!(3.0, e.join().unwrap().unwrap()[0]);
    assert_eq!(0, sup.recycled());

    let c3 = client.clone();
    let tok3 = ct.token();
    let img = thread::spawn(move || c3.embed_image(&[1, 2, 3], "image/webp", None, &tok3));
    assert!(launcher.wait_seen("embed_image", None, Duration::from_secs(5)));
    for _ in 0..4 {
        now.fetch_add(200, Ordering::AcqRel);
        sup.check_now();
        assert!(sup.is_running());
        assert!(launcher.send_keepalive());
        assert!(until(
            || conn.oldest().is_some_and(|(_, ms)| ms == 0),
            Duration::from_secs(5)
        ));
    }
    {
        *gate.0.lock().unwrap() += 1;
        gate.1.notify_all();
    }
    assert!(img.join().unwrap().is_ok());
    assert_eq!(0, sup.recycled());
    assert_eq!(1, launcher.starts());
    sup.dispose();
}

#[test]
fn abandoned_request_is_recycled_once_keepalives_stop() {
    let _why = br_testwhy::why!("a875bbe: keepalives protect an abandoned request while worker progresses, then recycle triggers once keepalives stop (agents.md 2.3)");
    let now = Arc::new(AtomicI64::new(1_000));
    let n_cb = now.clone();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let g_cb = gate.clone();
    let launcher = FakeWorker::new();
    launcher.set_handler(move |req, _| {
        if req.op == "embed_text" {
            let (l, cv) = &*g_cb;
            let mut g = l.lock().unwrap();
            while !*g {
                let (g2, _) = cv.wait_timeout(g, Duration::from_secs(5)).unwrap();
                g = g2;
            }
        }
        None
    });
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            unresponsive_after: Duration::from_millis(300),
            liveness_clock: Some(Arc::new(move || n_cb.load(Ordering::Acquire))),
            start_timer: false,
            ..Default::default()
        },
    );
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    let conn = sup.ensure(&ct.token()).unwrap();

    let cs = Arc::new(CancelSource::new());
    let tok = cs.token();
    let c2 = client.clone();
    let call = thread::spawn(move || c2.embed_text("x", "query", &tok));
    assert!(launcher.wait_seen("embed_text", Some("x"), Duration::from_secs(5)));
    cs.cancel();
    let _ = call.join().unwrap();

    now.fetch_add(200, Ordering::AcqRel);
    sup.check_now();
    assert!(sup.is_running());
    assert!(launcher.send_keepalive());
    assert!(until(
        || conn.oldest().is_some_and(|(_, ms)| ms == 0),
        Duration::from_secs(5)
    ));
    now.fetch_add(200, Ordering::AcqRel);
    sup.check_now();
    assert!(sup.is_running());

    now.fetch_add(350, Ordering::AcqRel);
    sup.check_now();
    assert!(until(|| sup.recycled() == 1, Duration::from_secs(5)));

    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    sup.dispose();
}

#[test]
fn request_cancelled_mid_write_stays_owed() {
    let _why = br_testwhy::why!("8b24383: started writes are never cancelled mid-frame; cancelled request stays owed so a stuck worker is still recycled");
    let launcher = FakeWorker::new();
    launcher.set_handler(|req, _| {
        if req.op == "embed_text" && req.text.as_deref() == Some("busy") {
            thread::sleep(Duration::from_millis(400));
        }
        None
    });
    launcher.set_no_reply(|req| req.op == "transcribe");
    let sup = WorkerSupervisor::with_options(
        launcher,
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            unresponsive_after: Duration::from_millis(700),
            ..Default::default()
        },
    );
    let client = Arc::new(WorkerClient::new(sup.clone()));
    client.prewarm(&CancelToken::none()).unwrap();

    let c1 = client.clone();
    let busy = thread::spawn(move || c1.embed_text("busy", "document", &CancelToken::none()));
    thread::sleep(Duration::from_millis(50));
    let cs = cancel_after(Duration::from_millis(100));
    let _ = client.transcribe(&[0.0; 16], "mic", "auto", &cs.token());
    assert_eq!(4.0, busy.join().unwrap().unwrap()[0]);
    thread::sleep(Duration::from_millis(300));
    sup.check_now();
    assert!(sup.is_running());
    thread::sleep(Duration::from_millis(700));
    sup.check_now();
    assert!(until(|| sup.recycled() == 1, Duration::from_secs(5)));
    sup.dispose();
}

#[test]
fn liveness_runs_on_the_injected_clock_and_blames_only_the_served_request() {
    let _why = br_testwhy::why!("62f7d8f: sleep time falsely triggered liveness kills and blamed queued jobs; liveness uses LivenessClock and blames only the served op");
    let now = Arc::new(AtomicI64::new(1_000));
    let n_cb = now.clone();
    let launcher = FakeWorker::new();
    launcher.set_no_reply(|r| r.op == "embed_text");
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            unresponsive_after: Duration::from_millis(300),
            liveness_clock: Some(Arc::new(move || n_cb.load(Ordering::Acquire))),
            start_timer: false,
            ..Default::default()
        },
    );
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();

    let c1 = client.clone();
    let tok1 = ct.token();
    let served = thread::spawn(move || c1.embed_text("served", "document", &tok1));
    assert!(
        launcher.wait_seen("embed_text", Some("served"), Duration::from_secs(5)),
        "served request never reached worker"
    );
    let c2 = client.clone();
    let tok2 = ct.token();
    let behind = thread::spawn(move || c2.embed_text("behind", "document", &tok2));
    assert!(
        launcher.wait_seen("embed_text", Some("behind"), Duration::from_secs(5)),
        "behind request never reached worker"
    );
    thread::sleep(Duration::from_millis(350));
    sup.check_now();
    assert_eq!(0, sup.recycled());

    now.fetch_add(1_000, Ordering::AcqRel);
    sup.check_now();
    let e1 = served.join().unwrap().expect_err("served fails");
    let e2 = behind.join().unwrap().expect_err("behind fails");
    assert_eq!(1, sup.recycled());
    assert!(EmbeddingScheduler::is_crash(&e1));
    assert!(!EmbeddingScheduler::is_crash(&e2));
    assert_eq!(STOPPED_MESSAGE, e2.message());
    sup.dispose();
}

#[test]
fn default_liveness_clock_follows_the_tick_count_while_awake() {
    let _why = br_testwhy::why!("62f7d8f: liveness_now_ms (QueryUnbiasedInterruptTime) must track awake elapsed time consistently with tick_count64 (agents.md 2.3)");
    let t0 = liveness_now_ms();
    let k0 = tick_count64();
    thread::sleep(Duration::from_millis(300));
    let t1 = liveness_now_ms();
    let k1 = tick_count64();
    let dt = t1 - t0;
    let dk = k1 - k0;
    assert!((250..=5_000).contains(&dt), "dt={dt}");
    assert!((-250..=250).contains(&(dt - dk)), "dt-dk={}", dt - dk);
}

#[test]
fn liveness_gives_a_grace_after_the_agent_itself_was_frozen() {
    let _why = br_testwhy::why!("62f7d8f: Modern Standby or > 30 s agent freeze falsely recycled healthy workers; liveness must grant 45 s grace after a freeze (agents.md 2.3)");
    let live = Arc::new(AtomicI64::new(1_000));
    let check = Arc::new(AtomicI64::new(1_000));
    let jump = |ms: i64| {
        live.fetch_add(ms, Ordering::AcqRel);
        check.fetch_add(ms, Ordering::AcqRel);
    };
    let launcher = FakeWorker::new();
    launcher.set_no_reply(|r| r.op == "embed_text");
    let l_cb = live.clone();
    let c_cb = check.clone();
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 3600,
        SupervisorOptions {
            unresponsive_after: Duration::from_secs(90),
            liveness_clock: Some(Arc::new(move || l_cb.load(Ordering::Acquire))),
            check_clock: Some(Arc::new(move || c_cb.load(Ordering::Acquire))),
            start_timer: false,
            ..Default::default()
        },
    );
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    let conn = sup.ensure(&ct.token()).unwrap();
    let c1 = client.clone();
    let tok1 = ct.token();
    let owed = thread::spawn(move || c1.embed_text("frozen", "document", &tok1));
    assert!(
        until(|| conn.pending() == 1, Duration::from_secs(5)),
        "frozen request never became pending"
    );
    assert!(launcher.wait_seen("embed_text", Some("frozen"), Duration::from_secs(5)));
    sup.check_now();
    jump(120_000);
    sup.check_now();
    assert_eq!(0, sup.recycled());
    jump(20_000);
    sup.check_now();
    jump(20_000);
    sup.check_now();
    assert_eq!(0, sup.recycled());
    jump(10_000);
    sup.check_now();
    let e = owed.join().unwrap().expect_err("hung request must fail");
    assert!(!matches!(e, WorkerError::Cancelled), "{}", e.message());
    assert_eq!(1, sup.recycled());
    sup.dispose();
}

#[test]
fn self_crash_blames_only_the_served_request() {
    let _why = br_testwhy::why!("62f7d8f: worker crash poisoned innocent queued jobs; crash must blame only the served request and return CRASHED_ELSEWHERE_MESSAGE to others");
    let launcher = FakeWorker::new();
    launcher.set_no_reply(|r| r.text.as_deref() == Some("served"));
    launcher.set_crash_when(|r| r.text.as_deref() == Some("behind"));
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();

    let c1 = client.clone();
    let tok1 = ct.token();
    let served = thread::spawn(move || c1.embed_text("served", "document", &tok1));
    assert!(
        launcher.wait_seen("embed_text", Some("served"), Duration::from_secs(5)),
        "served request never reached worker"
    );
    let c2 = client.clone();
    let tok2 = ct.token();
    let behind = thread::spawn(move || c2.embed_text("behind", "document", &tok2));
    let e1 = served.join().unwrap().expect_err("served fails");
    let e2 = behind.join().unwrap().expect_err("behind fails");
    assert!(EmbeddingScheduler::is_crash(&e1));
    assert!(!EmbeddingScheduler::is_crash(&e2));
    assert_eq!(CRASHED_ELSEWHERE_MESSAGE, e2.message());
    sup.dispose();
}

struct ExitingLauncher {
    code: i32,
    starts: std::sync::atomic::AtomicUsize,
}

impl br_agent::worker::worker_supervisor::WorkerLauncher for ExitingLauncher {
    fn start(&self, _pipe_name: &str, _home: &std::path::Path) -> Result<u32, WorkerError> {
        self.starts.fetch_add(1, Ordering::AcqRel);
        Ok(4242)
    }
    fn kill(&self, _pid: u32) {}
    fn has_exited(&self, _pid: u32) -> bool {
        true
    }
    fn exit_code(&self, _pid: u32) -> Option<i32> {
        Some(self.code)
    }
}

#[test]
fn worker_exit_86_stops_retries() {
    let _why = br_testwhy::why!("F2 (8d46ade): worker failing integrity (exit 86) restarted every 30 s forever; must fail fast, latch integrity_failed, and stop retries");
    let launcher = Arc::new(ExitingLauncher {
        code: 86,
        starts: std::sync::atomic::AtomicUsize::new(0),
    });
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            start_timer: false,
            backoff_base_ms: 1,
            integrity_dialog: false,
            ..Default::default()
        },
    );
    let started = std::time::Instant::now();
    let err = sup.ensure(&CancelToken::none()).err().expect("start must fail");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "must not wait the 30 s connect timeout: {:?}",
        started.elapsed()
    );
    assert!(err.message().contains("changed or are damaged"), "{}", err.message());
    assert!(sup.integrity_failed());
    thread::sleep(Duration::from_millis(20));
    assert!(sup.ensure(&CancelToken::none()).is_err());
    assert_eq!(launcher.starts.load(Ordering::Acquire), 1, "no retry after exit 86");
}

#[test]
fn worker_early_exit_other_code_retries() {
    let _why = br_testwhy::why!("F2 (8d46ade): non-86 worker early exit must report exit code without latching files-damaged and retry after backoff");
    let launcher = Arc::new(ExitingLauncher {
        code: 1,
        starts: std::sync::atomic::AtomicUsize::new(0),
    });
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            start_timer: false,
            backoff_base_ms: 1,
            integrity_dialog: false,
            ..Default::default()
        },
    );
    let err = sup.ensure(&CancelToken::none()).err().expect("start must fail");
    assert!(err.message().contains("exit code 1"), "{}", err.message());
    assert!(!sup.integrity_failed());
    thread::sleep(Duration::from_millis(50));
    let _ = sup.ensure(&CancelToken::none());
    assert_eq!(launcher.starts.load(Ordering::Acquire), 2);
}

#[test]
fn worker_exit_87_io_error_retries_without_latch() {
    let _why = br_testwhy::why!("F2 (8d46ade): worker integrity I/O error (exit 87) must retry after backoff without latching files-damaged (agents.md 2.3)");
    let launcher = Arc::new(ExitingLauncher {
        code: br_core::install_integrity::INTEGRITY_IO_EXIT_CODE,
        starts: std::sync::atomic::AtomicUsize::new(0),
    });
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            start_timer: false,
            backoff_base_ms: 1,
            integrity_dialog: false,
            ..Default::default()
        },
    );
    let err = sup.ensure(&CancelToken::none()).err().expect("start must fail");
    assert!(err.message().contains("exit code 87"), "{}", err.message());
    assert!(!err.message().contains("damaged"), "{}", err.message());
    assert!(!sup.integrity_failed());
    thread::sleep(Duration::from_millis(50));
    let _ = sup.ensure(&CancelToken::none());
    assert_eq!(launcher.starts.load(Ordering::Acquire), 2, "exit 87 must be retried");
    assert!(!sup.integrity_failed());
}

#[test]
fn keepalives_of_a_worker_loading_after_hello_hold_off_the_idle_stop() {
    let _why = br_testwhy::why!("f3d6acb: worker preloading models after hello was killed by idle stop; keepalives during background preload must hold off idle shutdown");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || -14,
        SupervisorOptions {
            start_timer: false,
            ..Default::default()
        },
    );
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();

    for _ in 0..8 {
        assert!(launcher.send_keepalive());
        thread::sleep(Duration::from_millis(300));
        sup.check_now();
        assert!(sup.is_running(), "idle stop while the worker was loading");
    }
    thread::sleep(Duration::from_millis(1_300));
    sup.check_now();
    assert!(until(|| !sup.is_running(), Duration::from_secs(5)), "loaded idle worker kept");
    sup.dispose();
}
