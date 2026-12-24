// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::fs;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use br_contracts::{PipeNames, Settings, full_path};
use br_core::CancelSource;
use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::{PCWSTR, PWSTR};

use br_agent::native::tick_count64;
use br_agent::worker::worker_supervisor::{SupervisorOptions, create_worker_pipe};
use br_agent::worker::{
    KillOnCloseJob, ProcessWorkerLauncher, VcRuntime, WorkerClient, WorkerError, WorkerLauncher,
    WorkerSettingsDiff, WorkerSupervisor,
};

use common::{
    FakeWorker, PidWorkerLauncher, SlowWorkerLauncher, TempDir, WrongPidLauncher, cancel_after,
    resolve_worker_exe, resp_err, resp_ok, until,
};

#[test]
fn round_trip_over_real_pipe_with_pid_check() {
    let _why = br_testwhy::why!("PRIVACY: worker named pipe BetterRecall.worker.<32hex> must verify the connecting client PID matches the spawned worker and reject mismatches (agents.md 2.3)");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from(r"Z:\no-such-dir"), || 120);
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    let v = client
        .embed_text("hello", "query", &ct.token())
        .unwrap();
    assert_eq!(vec![5.0, 0.0, 0.0, 1.0], v);
    assert_eq!("fake-model", sup.hello().unwrap().model);
    let pipe = launcher.last_pipe().unwrap();
    assert!(pipe.starts_with("BetterRecall.worker."));
    assert_eq!(32, pipe.rsplit('.').next().unwrap().len());

    let img = client
        .embed_image(&vec![0u8; 1000], "image/webp", Some(0.8), &ct.token())
        .unwrap();
    assert!(!img.dropped_nsfw);
    assert_eq!(1000.0, img.vector.unwrap()[0]);

    let nsfw = client
        .embed_image(&[0xEE, 1, 2], "image/webp", Some(0.8), &ct.token())
        .unwrap();
    assert!(nsfw.dropped_nsfw);
    assert!(nsfw.vector.is_none());

    let t = client
        .transcribe(&vec![0.0f32; 1600], "mic", "auto", &ct.token())
        .unwrap();
    assert_eq!("1600 samples", t.text);
    assert_eq!(1, launcher.starts());
    sup.dispose();

    let wrong = WrongPidLauncher::new();
    let bad_sup = WorkerSupervisor::with_options(
        wrong.clone(),
        PathBuf::from(r"Z:\no-such-dir"),
        || 120,
        SupervisorOptions {
            verify_client_pid: true,
            backoff_base_ms: 50,
            ..Default::default()
        },
    );
    let Err(err) = bad_sup.ensure(&ct.token()) else {
        panic!("wrong-PID client must be rejected");
    };
    assert_eq!("Worker pipe client is not the started process.", err.message());
    assert_eq!(1, bad_sup.failures());
    assert_eq!(vec![wrong.reported_pid], *wrong.killed.lock().unwrap());
    assert!(!bad_sup.is_running());
    bad_sup.dispose();
}

#[test]
fn a_start_thread_that_cannot_be_created_fails_the_call() {
    let _why = br_testwhy::why!("A18: when Windows could not create the worker start thread, in_flight stayed set and every later worker call waited forever; ensure() reports the failure and starts the backoff");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            backoff_base_ms: 60_000,
            start_stack_bytes_for_test: Some(1 << 60),
            ..Default::default()
        },
    );
    let ct = cancel_after(Duration::from_secs(10));
    let first = sup.ensure(&ct.token()).err().expect("no thread");
    assert_eq!("Worker start thread failed.", first.message());
    assert!(!sup.is_starting());
    assert_eq!(1, sup.failures());
    let second = sup.ensure(&ct.token()).err().expect("backoff");
    assert!(second.message().starts_with("Worker restart backoff"), "{}", second.message());
    assert_eq!(0, launcher.starts());
    sup.dispose();
}

#[test]
fn a_stopped_worker_connection_is_freed() {
    let _why = br_testwhy::why!("E4: the closed handler held its own connection, so every worker stop leaked the WorkerConnection with its pipe and event handles; the handler holds a Weak");
    let sup = WorkerSupervisor::new(FakeWorker::new(), PathBuf::from("x"), || 120);
    let ct = cancel_after(Duration::from_secs(30));
    let weak = Arc::downgrade(&sup.ensure(&ct.token()).unwrap());
    assert!(weak.upgrade().is_some());
    sup.shutdown();
    assert!(until(|| weak.strong_count() == 0, Duration::from_secs(10)));
    sup.dispose();
}

#[test]
fn concurrent_requests_match_by_id() {
    let _why = br_testwhy::why!("documented: worker binary protocol matches concurrent responses to callers by request id (agents.md 2.3)");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    let handles: Vec<_> = (1..=50)
        .map(|i| {
            let c = client.clone();
            let tok = ct.token();
            thread::spawn(move || {
                let text = "a".repeat(i);
                c.embed_text(&text, "document", &tok).unwrap()
            })
        })
        .collect();
    for (idx, h) in handles.into_iter().enumerate() {
        let res = h.join().unwrap();
        assert_eq!((idx + 1) as f32, res[0]);
    }
    sup.dispose();
}

#[test]
fn crash_fails_pending_then_restarts_after_backoff() {
    let _why = br_testwhy::why!("F1 (4e45a58): worker crash must record failure and arm backoff before waking callers, then restart and reset failure count on recovery (agents.md 2.3)");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            backoff_base_ms: 500,
            ..Default::default()
        },
    );
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    launcher.state.crash_on_next.store(true, Ordering::Release);
    let e = client
        .embed_text("x", "query", &ct.token())
        .expect_err("crash must fail the request");
    assert!(!matches!(e, WorkerError::Cancelled), "{}", e.message());
    assert_eq!(1, sup.failures());
    let e = client
        .embed_text("x", "query", &ct.token())
        .expect_err("retry inside backoff");
    assert!(e.message().contains("backoff"), "{}", e.message());
    assert_eq!(1, launcher.starts());

    let mut restarted = None;
    assert!(
        until(
            || {
                if let Ok(v) = client.embed_text("abc", "query", &ct.token()) {
                    restarted = Some(v);
                    true
                } else {
                    false
                }
            },
            Duration::from_secs(5),
        ),
        "worker did not restart after backoff"
    );
    assert_eq!(3.0, restarted.unwrap()[0]);
    assert_eq!(2, launcher.starts());
    assert_eq!(0, sup.failures());
    sup.dispose();
}

#[test]
fn worker_error_surfaces_message() {
    let _why = br_testwhy::why!("9f158b6: worker error replies retried forever instead of surfacing as WorkerError::Reply with the worker message (agents.md 5)");
    let launcher = FakeWorker::new();
    launcher.set_handler(|req, _| {
        if req.op == "bench" {
            Some((
                resp_err(req.id, "Model not installed: embeddinggemma2."),
                Vec::new(),
            ))
        } else {
            None
        }
    });
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let ct = cancel_after(Duration::from_secs(30));
    let err = WorkerClient::new(sup.clone())
        .bench(&ct.token())
        .expect_err("expected error");
    assert!(err.is_reply());
    assert_eq!("Model not installed: embeddinggemma2.", err.message());
    sup.dispose();
}

#[test]
fn caller_timeout_does_not_cancel_a_slow_worker_start() {
    let _why = br_testwhy::why!("590519d: slow 1st hello killed worker in a loop because start ran under 1st caller token; shared start must survive caller cancellations");
    let launcher = FakeWorker::new();
    launcher.set_handler(|req, _| {
        if req.op == "hello" {
            thread::sleep(Duration::from_millis(3000));
        }
        None
    });
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let client = WorkerClient::new(sup.clone());
    for _ in 0..2 {
        let cs = cancel_after(Duration::from_millis(200));
        let err = client
            .embed_text("abc", "query", &cs.token())
            .expect_err("expected cancel");
        assert!(matches!(err, WorkerError::Cancelled));
    }
    let ct = cancel_after(Duration::from_secs(30));
    let v = client.embed_text("abcd", "query", &ct.token()).unwrap();
    assert_eq!(4.0, v[0]);
    assert_eq!(1, launcher.starts());
    assert_eq!(0, launcher.kills());
    assert_eq!(0, sup.failures());
    sup.dispose();
}

#[test]
fn shutdown_does_not_kill_the_worker_started_after_it() {
    let _why = br_testwhy::why!("8b24383 / cde55d9: shutdown killed the wrong PID and overlapped old/new workers; shutdown must wait for retired PID exit and never kill its successor");
    let l = PidWorkerLauncher::new();
    let sup = WorkerSupervisor::with_options(
        l.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            verify_client_pid: false,
            ..Default::default()
        },
    );
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    client.embed_text("a", "query", &ct.token()).unwrap();
    let first = sup.pid();
    let sup_bg = sup.clone();
    let shut = thread::spawn(move || sup_bg.shutdown());
    assert!(
        until(|| !sup.is_running(), Duration::from_secs(5)),
        "shutdown did not take the first connection"
    );
    client.embed_text("b", "query", &ct.token()).unwrap();
    let second = sup.pid();
    assert!(
        !l.alive.lock().unwrap().contains_key(&first),
        "the new worker started while the old one was still running"
    );
    shut.join().unwrap();
    assert_ne!(first, second);
    assert!(!l.killed.lock().unwrap().contains(&second));
    assert!(l.alive.lock().unwrap().contains_key(&second));
    assert!(sup.is_running());
    sup.dispose();
}

#[test]
fn a_worker_that_closed_its_pipe_itself_is_waited_for_before_the_next_start() {
    let _why = br_testwhy::why!("S17-2-04 (bcd1132): idle exit or crash skipped retire wait so two workers overlapped; on_closed must retire the old PID before next start");
    let l = PidWorkerLauncher::new();
    let sup = WorkerSupervisor::with_options(
        l.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            verify_client_pid: false,
            ..Default::default()
        },
    );
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    client.embed_text("exit-idle", "query", &ct.token()).unwrap();
    let first = sup.pid();
    assert!(
        until(|| !sup.is_running(), Duration::from_secs(5)),
        "the closed pipe was not noticed"
    );
    client.embed_text("b", "query", &ct.token()).unwrap();
    assert_ne!(first, sup.pid());
    assert!(
        !l.alive.lock().unwrap().contains_key(&first),
        "the new worker started while the old one was still running"
    );
    assert_eq!(0, sup.failures());
    sup.dispose();
}

#[test]
fn vc_runtime_cache_is_stale_before_the_first_check() {
    let _why = br_testwhy::why!("1c14d5e: now - i64::MIN overflowed in VcRuntime cache so initial probe appeared fresh and hid vc-runtime-missing");
    let now = tick_count64();
    assert!(!VcRuntime::fresh(i64::MIN, now));
    assert!(VcRuntime::fresh(now - 1_000, now));
    assert!(!VcRuntime::fresh(now - 61_000, now));
}

#[test]
fn vc_runtime_probe_reports_missing_dlls() {
    let _why = br_testwhy::why!("4e4c946 / ef4d7bf: missing VC++ runtime caused silent worker restart loop; probe must check worker dir and System32 only and report missing DLLs");
    let dir = TempDir::new("vc");
    let worker = dir.path().join("worker");
    let on_path = dir.path().join("tools");
    fs::create_dir_all(&worker).unwrap();
    fs::create_dir_all(&on_path).unwrap();
    fs::write(worker.join("br-app-local-140.dll"), [0]).unwrap();
    fs::write(on_path.join("br-on-path-140.dll"), [0]).unwrap();
    let sys = PathBuf::from(r"C:\Windows\System32");
    assert!(VcRuntime::probe(Some(&worker), &sys, Some(&["kernel32.dll"])));
    assert!(VcRuntime::probe(
        Some(&worker),
        &sys,
        Some(&["br-app-local-140.dll"])
    ));
    assert!(!VcRuntime::probe(
        Some(&worker),
        &sys,
        Some(&["br-on-path-140.dll"])
    ));
    assert!(!VcRuntime::probe(
        Some(&worker),
        &sys,
        Some(&["kernel32.dll", "br-no-such-runtime-140.dll"])
    ));
    assert!(!VcRuntime::probe(
        None,
        &sys,
        Some(&["br-app-local-140.dll"])
    ));
}

#[test]
fn pipe_security_denies_network_and_is_protected() {
    let _why = br_testwhy::why!("PRIVACY: worker named pipe DACL must be protected (D:P), deny NETWORK (NU), and grant access only to the current user SID (agents.md 2.3); SDDL prints well-known accounts as aliases (built-in Administrator = LA, as on GitHub runners), so the user is matched in SDDL form");
    let sid = PipeNames::user_sid().unwrap();
    let sddl = WorkerSupervisor::pipe_sddl(&sid);
    assert!(sddl.contains("D:P"));
    assert!(sddl.contains("(D;"));
    assert!(sddl.contains(";NU)"));

    let pipe = create_worker_pipe(&PipeNames::new_worker()).expect("create_worker_pipe");
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `pipe.raw_handle()` is an open kernel handle and `sd` is a valid stack out-pointer.
    let err = unsafe {
        GetSecurityInfo(
            pipe.raw_handle(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            Some(&mut sd),
        )
    };
    assert!(err.is_ok(), "GetSecurityInfo failed: {err:?}");
    let mut sddl_ptr = PWSTR::null();
    // SAFETY: `sd` was populated by GetSecurityInfo and `sddl_ptr` is a valid stack out-pointer.
    let conv = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut sddl_ptr,
            None,
        )
    };
    let actual_dacl = if conv.is_ok() {
        // SAFETY: `ConvertSecurityDescriptorToStringSecurityDescriptorW` succeeded and set `sddl_ptr` to a NUL-terminated UTF-16 string.
        unsafe { sddl_ptr.to_string().unwrap_or_default() }
    } else {
        String::new()
    };
    // SAFETY: both `sddl_ptr` and `sd` were allocated by Win32 security APIs using LocalAlloc and are freed once here.
    unsafe {
        if !sddl_ptr.is_null() {
            let _ = LocalFree(Some(HLOCAL(sddl_ptr.0.cast())));
        }
        if !sd.0.is_null() {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
    }
    pipe.close();
    assert!(conv.is_ok(), "ConvertSecurityDescriptorToStringSecurityDescriptorW failed");
    assert!(actual_dacl.contains("D:P"), "actual DACL not protected: {actual_dacl}");
    assert!(actual_dacl.contains("(D;") && actual_dacl.contains(";NU)"), "actual DACL does not deny NETWORK: {actual_dacl}");
    let user = sddl_trustee(&sid);
    assert!(actual_dacl.contains(&format!(";{user})")), "actual DACL does not allow current user {sid} ({user}): {actual_dacl}");
}

fn sddl_trustee(sid: &str) -> String {
    let wide: Vec<u16> = format!("O:{sid}").encode_utf16().chain(Some(0)).collect();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string and `sd` is a valid stack out-pointer.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(wide.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .expect("parse owner SDDL");
    let mut out = PWSTR::null();
    // SAFETY: `sd` was allocated by the call above and `out` is a valid stack out-pointer.
    let conv = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            OWNER_SECURITY_INFORMATION,
            &mut out,
            None,
        )
    };
    let text = if conv.is_ok() {
        // SAFETY: the conversion succeeded and set `out` to a NUL-terminated UTF-16 string.
        unsafe { out.to_string().unwrap_or_default() }
    } else {
        String::new()
    };
    // SAFETY: `out` and `sd` were allocated by the Win32 calls above with LocalAlloc and are freed once here.
    unsafe {
        if !out.is_null() {
            let _ = LocalFree(Some(HLOCAL(out.0.cast())));
        }
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    conv.expect("print owner SDDL");
    text.strip_prefix("O:").expect("owner SDDL").to_string()
}

#[test]
fn restart_request_shuts_the_idle_worker_down_and_the_next_request_starts_a_new_one() {
    let _why = br_testwhy::why!("a6a1160: worker settings changes applied late; request_restart must shut down an idle worker cleanly without counting a failure");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    client.embed_text("a", "query", &ct.token()).unwrap();
    assert_eq!(1, launcher.starts());
    sup.request_restart("ocr.languages");
    assert!(until(|| !sup.is_running(), Duration::from_secs(10)));
    assert!(!sup.restart_pending());
    client.embed_text("b", "query", &ct.token()).unwrap();
    assert_eq!(2, launcher.starts());
    assert_eq!(0, sup.failures());
    sup.dispose();
}

#[test]
fn drain_restart_finishes_the_request_in_flight_and_holds_new_ones_for_the_new_worker() {
    let _why = br_testwhy::why!("336eac0: drain restart must let in-flight requests finish while holding new requests until the restarted worker comes up (System Capabilities.md)");
    let launcher = FakeWorker::new();
    launcher.set_handler(|req, _| {
        if req.text.as_deref() == Some("slow") {
            thread::sleep(Duration::from_millis(800));
        }
        None
    });
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.embed_text("a", "query", &ct.token()).unwrap();
    let conn = sup.ensure(&ct.token()).unwrap();

    let c2 = client.clone();
    let tok = ct.token();
    let slow = thread::spawn(move || c2.embed_text("slow", "query", &tok));
    assert!(
        until(|| conn.pending() == 1, Duration::from_secs(5)),
        "slow request never became pending"
    );
    sup.request_restart_drain("inference.device");
    sup.request_restart_drain("ocr.device");
    let next = client.embed_text("b", "query", &ct.token());
    assert!(slow.join().unwrap().is_ok(), "the request in flight finished on the old worker");
    assert!(next.is_ok(), "the new request ran on the new worker");
    assert_eq!(2, launcher.starts());
    assert!(!sup.restart_pending());
    sup.dispose();
}

#[test]
fn restart_reasons_are_kept_together() {
    let _why = br_testwhy::why!("336eac0: concurrent worker restart requests must merge and deduplicate their reason keys instead of overwriting earlier reasons (System Capabilities.md)");
    use br_agent::worker::worker_supervisor::merge_reasons;
    assert_eq!("inference.device", merge_reasons(None, "inference.device"));
    assert_eq!(
        "inference.device, inference.idleExitS",
        merge_reasons(Some("inference.device".to_string()), "inference.idleExitS")
    );
    assert_eq!(
        "inference.device, inference.idleExitS",
        merge_reasons(Some("inference.device, inference.idleExitS".to_string()), "inference.device")
    );
}

#[test]
fn a_new_worker_starts_with_no_restart_pending() {
    let _why = br_testwhy::why!("336eac0: a freshly started worker already has the latest settings, so restart_pending must clear on start to prevent an immediate double restart");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    client.embed_text("a", "query", &ct.token()).unwrap();
    sup.shutdown();
    sup.request_restart("inference.idleExitS");
    client.embed_text("b", "query", &ct.token()).unwrap();
    assert!(!sup.restart_pending(), "the fresh worker already has the new settings");
    sup.check_now();
    thread::sleep(Duration::from_millis(300));
    assert!(sup.is_running());
    assert_eq!(2, launcher.starts());
    sup.dispose();
}

#[test]
fn restart_waits_for_the_request_in_flight() {
    let _why = br_testwhy::why!("a6a1160: graceful settings restart must wait for in-flight requests to finish before stopping the worker");
    let launcher = FakeWorker::new();
    launcher.set_no_reply(|req| req.op == "embed_text" && req.text.as_deref() == Some("slow"));
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.embed_text("a", "query", &ct.token()).unwrap();
    let conn = sup.ensure(&ct.token()).unwrap();

    let cs = Arc::new(CancelSource::new());
    let tok = cs.token();
    let c2 = client.clone();
    let slow = thread::spawn(move || c2.embed_text("slow", "query", &tok));
    assert!(
        until(|| conn.pending() == 1, Duration::from_secs(5)),
        "slow request never became pending"
    );
    sup.request_restart("inference.device");
    assert!(sup.restart_pending());
    assert!(sup.is_running());
    cs.cancel();
    assert!(slow.join().unwrap().is_err());
    sup.check_now();
    assert!(until(
        || !sup.is_running() && !sup.restart_pending(),
        Duration::from_secs(10)
    ));
    sup.dispose();
}

#[test]
fn cancelled_bench_stops_the_worker_without_a_backoff() {
    let _why = br_testwhy::why!("62f7d8f: cancelled bench triggered crash backoff and stalled subsequent requests; cancelled bench must kill worker with zero failures");
    let launcher = FakeWorker::new();
    launcher.set_no_reply(|req| req.op == "bench");
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from(r"Z:\no-such-dir"), || 120);
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    assert_eq!(
        4,
        client
            .embed_text("warm", "query", &ct.token())
            .unwrap()
            .len()
    );
    let cs = cancel_after(Duration::from_millis(300));
    let err = client.bench(&cs.token()).expect_err("expected cancel");
    assert!(matches!(err, WorkerError::Cancelled));
    assert_eq!(1, launcher.kills());
    assert_eq!(0, sup.failures());

    let v = client.embed_text("after", "query", &ct.token()).unwrap();
    assert_eq!(5.0, v[0]);
    assert_eq!(2, launcher.starts());
    sup.dispose();
}

#[test]
fn ocr_timeout_while_its_write_waits_keeps_the_worker_and_the_transcribe() {
    let _why = br_testwhy::why!("8b24383: OCR timeout during long transcribe cancelled the write, killed the worker, and dropped speech; timeout before write must preserve both");
    let l = SlowWorkerLauncher::new(1200, false);
    let sup = WorkerSupervisor::with_options(
        l.clone(),
        PathBuf::from("x"),
        || 600,
        SupervisorOptions {
            verify_client_pid: false,
            ..Default::default()
        },
    );
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    let pid = sup.pid();

    let c1 = client.clone();
    let tok1 = ct.token();
    let tr = thread::spawn(move || c1.transcribe(&vec![0.0; 16000], "mic", "auto", &tok1));
    assert!(
        until(
            || l.transcribe_seen.load(Ordering::Acquire) >= 1,
            Duration::from_secs(5)
        ),
        "transcribe never reached worker"
    );
    let cs = cancel_after(Duration::from_millis(300));
    let err = client
        .ocr(&vec![0u8; 64 * 64 * 4], 64, 64, 256, false, &cs.token())
        .expect_err("expected cancel");
    assert!(matches!(err, WorkerError::Cancelled));

    let t = tr.join().unwrap().unwrap();
    assert_eq!("hi", t.text);
    assert_eq!(0, sup.failures());
    assert!(sup.is_running());
    assert_eq!(pid, sup.pid());
    assert!(l.killed.lock().unwrap().is_empty());

    let ocr = client
        .ocr(&vec![0u8; 64 * 64 * 4], 64, 64, 256, false, &ct.token())
        .unwrap();
    assert_eq!("fake", ocr.engine);
    assert_eq!(1, l.started.lock().unwrap().len());
    sup.dispose();
}

#[test]
fn broken_frame_kills_that_worker_process() {
    let _why = br_testwhy::why!("8b24383: protocol framing error left an orphaned worker running; broken frame must kill that worker PID and record one failure");
    let l = SlowWorkerLauncher::new(10, true);
    let sup = WorkerSupervisor::with_options(
        l.clone(),
        PathBuf::from("x"),
        || 600,
        SupervisorOptions {
            verify_client_pid: false,
            ..Default::default()
        },
    );
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    let pid = sup.pid();
    assert!(
        client
            .ocr(&[0u8; 16], 2, 2, 8, false, &ct.token())
            .is_err()
    );
    assert!(until(
        || !l.killed.lock().unwrap().is_empty(),
        Duration::from_secs(5)
    ));
    assert_eq!(vec![pid], *l.killed.lock().unwrap());
    assert!(!sup.is_running());
    assert_eq!(1, sup.failures());
    sup.dispose();
}

#[test]
fn job_limit_struct_has_the_native_size() {
    let _why = br_testwhy::why!("documented: KillOnCloseJob FFI struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION must match the native Win32 ABI size (144 B on x64, agents.md 2.3)");
    let expected = if cfg!(target_pointer_width = "64") {
        144
    } else {
        112
    };
    assert_eq!(expected, KillOnCloseJob::extended_limit_info_size());
}

#[test]
fn closing_the_job_kills_its_processes() {
    let _why = br_testwhy::why!("8b24383: worker processes survived agent crash as orphans; KillOnCloseJob must terminate assigned child processes when its handle closes");
    let job = KillOnCloseJob::try_create().expect("CreateJobObjectW");
    let mut child = Command::new(r"C:\Windows\System32\cmd.exe")
        .args(["/c", "ping", "-n", "30", "127.0.0.1", ">nul"])
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn cmd.exe");

    // SAFETY: `child` is a live spawned process whose raw handle stays open for the duration of `job.assign`.
    let assigned = unsafe { job.assign(HANDLE(child.as_raw_handle())) };
    assert!(assigned);
    assert!(child.try_wait().unwrap().is_none());
    job.close();
    assert!(until(
        || matches!(child.try_wait(), Ok(Some(_))),
        Duration::from_secs(10)
    ));
    if child.try_wait().unwrap().is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[test]
fn clean_close_disposes_the_connection() {
    let _why = br_testwhy::why!("446d05c / 62f7d8f: clean worker exit armed crash backoff and leaked connection handles; clean close must dispose connection with zero failures");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let ct = cancel_after(Duration::from_secs(30));
    let conn = sup.ensure(&ct.token()).unwrap();
    launcher.kill(0);
    assert!(until(|| conn.is_disposed(), Duration::from_secs(10)));
    assert!(conn.is_closed());
    assert!(conn.is_disposed());
    assert_eq!(0, sup.failures());
    let v = WorkerClient::new(sup.clone())
        .embed_text("again", "query", &ct.token())
        .unwrap();
    assert_eq!(vec![5.0, 0.0, 0.0, 1.0], v);
    assert_eq!(2, launcher.starts());
    sup.dispose();
}

#[test]
fn agent_launcher_hands_its_settings_to_the_real_worker() {
    let _why = br_testwhy::why!("62f7d8f / 4393c8c: worker read settings.json directly instead of agent settings; launcher must pass --settings-stdin without putting paths on argv");
    let Some(worker_exe) = resolve_worker_exe() else {
        eprintln!("SKIPPED agent_launcher_hands_its_settings_to_the_real_worker: br-worker.exe not built");
        return;
    };
    let dir = TempDir::new("s4w-real");
    let mut s = Settings::default();
    s.inference.fake = true;
    s.index.dim = 256;
    let model_dir = dir
        .path()
        .join("Models dir")
        .join("with \"quote\" \u{00e9}t\u{00e9}");
    s.inference.model_dir = format!("{}\\", model_dir.display());
    let home = dir.path().join("home dir");
    let s_clone = s.clone();
    let launcher = ProcessWorkerLauncher::new(
        worker_exe,
        || false,
        Some(Arc::new(move || WorkerSettingsDiff::json(&s_clone))),
    );
    let pid = launcher.start(&PipeNames::new_worker(), &home).unwrap();
    let mut log = String::new();
    let logs_dir = home.join("logs");
    let ok = until(
        || {
            if let Ok(entries) = fs::read_dir(&logs_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with("worker-")
                        && name.ends_with(".log")
                        && let Ok(txt) = fs::read_to_string(entry.path())
                        && txt.contains("start settings=")
                    {
                        log = txt;
                        return true;
                    }
                }
            }
            false
        },
        Duration::from_secs(30),
    );
    launcher.kill(pid);
    assert!(ok, "worker log never contained start settings=");
    assert!(log.contains("start settings=agent "), "log={log}");
    let expected_model = full_path(std::path::Path::new(&s.inference.model_dir))
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        log.contains(&format!("modelDir={expected_model} ")),
        "log={log}"
    );
    assert!(log.contains(" dim=256 "), "log={log}");
    assert!(log.contains(" fake=True "), "log={log}");
    let info = launcher.last_start_info().unwrap();
    assert!(info.args.contains(&"--settings-stdin".to_string()));
    assert!(
        !info
            .args
            .iter()
            .any(|a| a.contains("Models dir") || a.contains('{'))
    );
}

#[test]
fn hello_failure_accumulates_backoff_and_crash_counts_once_s2_12() {
    let _why = br_testwhy::why!("S2-12 (13f64ff): hello failure lacked backoff and mid-hello crash double-counted failures; hello failures must accumulate backoff and count once");
    let launcher = FakeWorker::new();
    launcher.set_handler(|req, _| {
        if req.op == "hello" {
            Some((resp_err(req.id, "hello rejected"), Vec::new()))
        } else {
            None
        }
    });
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            backoff_base_ms: 40,
            ..Default::default()
        },
    );
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));

    let err1 = client.prewarm(&ct.token()).expect_err("first hello fails");
    assert!(err1.message().contains("hello rejected"), "{}", err1.message());
    assert_eq!(1, sup.failures());

    thread::sleep(Duration::from_millis(80));
    let err2 = client.prewarm(&ct.token()).expect_err("second hello fails");
    assert!(err2.message().contains("hello rejected"), "{}", err2.message());
    assert_eq!(2, sup.failures());
    sup.dispose();

    let crash_launcher = FakeWorker::new();
    crash_launcher
        .state
        .crash_on_next
        .store(true, Ordering::Release);
    let sup2 = WorkerSupervisor::with_options(
        crash_launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            backoff_base_ms: 500,
            ..Default::default()
        },
    );
    let client2 = WorkerClient::new(sup2.clone());
    let _ = client2
        .prewarm(&ct.token())
        .expect_err("crash during hello must fail");
    assert_eq!(
        1,
        sup2.failures(),
        "mid-hello crash must increment failure count exactly once"
    );
    sup2.dispose();
}

#[test]
fn hold_stopped_keeps_the_worker_down_until_released() {
    let _why = br_testwhy::why!("L10 (283a808, a24aa86): model prune raced worker restart; hold_stopped must stop the worker and refuse starts until the hold is released");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from(r"Z:\no-such-dir"), || 120);
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    client.embed_text("a", "query", &ct.token()).unwrap();
    assert!(sup.is_running());
    {
        let _hold = sup.hold_stopped();
        assert!(!sup.is_running());
        sup.request_restart("models");
        assert!(sup.ensure(&ct.token()).is_err(), "no start while held");
        assert!(!sup.is_running());
        assert_eq!(1, launcher.starts());
    }
    client.embed_text("b", "query", &ct.token()).unwrap();
    assert_eq!(2, launcher.starts());
    sup.dispose();
}

#[test]
fn a_hold_waits_for_a_worker_that_was_stopped_before() {
    let _why = br_testwhy::why!("W4: after a recycle or a closed pipe the old worker was still running when hold_stopped returned, so its open model files made removing models fail; the hold waits for retired workers too");
    let l = PidWorkerLauncher::new();
    let sup = WorkerSupervisor::with_options(
        l.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            verify_client_pid: false,
            ..Default::default()
        },
    );
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    client.embed_text("exit-idle", "query", &ct.token()).unwrap();
    let first = sup.pid();
    assert!(until(|| !sup.is_running(), Duration::from_secs(5)));
    let started = std::time::Instant::now();
    let hold = sup.hold_stopped();
    assert!(
        !l.alive.lock().unwrap().contains_key(&first),
        "the hold began while the old worker was still running"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(hold);
    sup.dispose();
}

#[test]
fn hold_during_a_slow_start_stops_that_worker() {
    let _why = br_testwhy::why!("LOCK / N15 (2b1b1d6): hold_stopped during a slow worker start let the worker finish starting; hold must stop the in-flight start without deadlocking");
    for (hello_ms, hold_wait) in [(600u64, Duration::from_secs(30)), (5_000, Duration::from_millis(300))] {
        let launcher = FakeWorker::new();
        launcher.set_handler(move |req, _| {
            if req.op == "hello" {
                thread::sleep(Duration::from_millis(hello_ms));
            }
            None
        });
        let sup = WorkerSupervisor::with_options(
            launcher.clone(),
            PathBuf::from(r"Z:\no-such-dir"),
            || 120,
            SupervisorOptions {
                hold_wait,
                ..Default::default()
            },
        );
        let bg = {
            let client = WorkerClient::new(sup.clone());
            thread::spawn(move || {
                let ct = cancel_after(Duration::from_secs(30));
                let _ = client.prewarm(&ct.token());
            })
        };
        assert!(launcher.wait_seen("hello", None, Duration::from_secs(10)));
        let started = std::time::Instant::now();
        {
            let _hold = sup.hold_stopped();
            assert!(launcher.kills() >= 1, "hello {hello_ms} ms: the starting worker is stopped");
            assert!(!sup.is_running());
        }
        assert!(started.elapsed() < Duration::from_secs(8), "hello {hello_ms} ms");
        bg.join().unwrap();
        sup.dispose();
    }
}

#[test]
fn bench_threads_returns_the_worker_result() {
    let _why = br_testwhy::why!("documented: worker benchThreads protocol returns CpuThreadsBench, None, or WorkerError::Reply (14e8115, agents.md 2.3)");
    let launcher = FakeWorker::new();
    launcher.set_handler(|req, _| {
        if req.op == "benchThreads" {
            let mut r = resp_ok(req.id);
            r.cpu_threads = Some(br_contracts::CpuThreadsBench {
                logical: 16,
                runs: vec![br_contracts::CpuThreadsRun { threads: 8, ms: 57.0 }],
                recommended: 8,
            });
            Some((r, Vec::new()))
        } else {
            None
        }
    });
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from(r"Z:
o-such-dir"), || 120);
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    let b = client.bench_threads(&ct.token()).unwrap().expect("result");
    assert_eq!((16, 8), (b.logical, b.recommended));

    launcher.set_handler(|req, _| {
        (req.op == "benchThreads").then(|| (resp_ok(req.id), Vec::new()))
    });
    assert_eq!(None, client.bench_threads(&ct.token()).unwrap());

    launcher.set_handler(|req, _| {
        (req.op == "benchThreads").then(|| (resp_err(req.id, "Device failed."), Vec::new()))
    });
    let err = client.bench_threads(&ct.token()).expect_err("expected error");
    assert!(err.is_reply());
    sup.dispose();
}

#[test]
fn restart_now_stops_busy_worker_before_returning() {
    let _why = br_testwhy::why!("37076dd: GPU yield replied before stopping the GPU worker; restart_now must stop a busy worker before returning");
    let launcher = FakeWorker::new();
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let release_c = Arc::clone(&release);
    launcher.set_handler(move |req, _| {
        if req.op == "embed_text" {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !release_c.load(std::sync::atomic::Ordering::Acquire)
                && std::time::Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(10));
            }
        }
        None
    });
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 600,
        SupervisorOptions {
            start_timer: false,
            ..Default::default()
        },
    );
    let client = WorkerClient::new(sup.clone());
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    assert!(sup.is_running());

    let bg_client = WorkerClient::new(sup.clone());
    let bg = thread::spawn(move || {
        let ct = cancel_after(Duration::from_secs(10));
        let _ = bg_client.embed_text("busy", "query", &ct.token());
    });
    assert!(launcher.wait_seen("embed_text", None, Duration::from_secs(5)));

    sup.restart_now("gpu-yield");
    assert!(!sup.is_running(), "worker must be stopped before restart_now returns");
    assert!(!sup.restart_pending());

    release.store(true, std::sync::atomic::Ordering::Release);
    let _ = bg.join();

    let v = client.embed_text("fresh", "query", &ct.token()).unwrap();
    assert_eq!(vec![5.0, 0.0, 0.0, 1.0], v);
    assert_eq!(2, launcher.starts());
    sup.dispose();
}
