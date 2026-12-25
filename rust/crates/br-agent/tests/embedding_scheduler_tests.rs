// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{
    BenchResult, BinaryFrame, CaptureSettings, EmbeddingInfo, GovernanceSettings, PerfBudget,
    Settings, WorkerRequest,
};
use br_core::{CancelSource, CancelToken, StoreError};

use br_agent::host::gate_signals;
use br_agent::scheduling::{
    EmbeddingScheduler, EmbeddingStore, Governance, GovernanceInputs, UserNotificationState,
};
use br_agent::worker::worker_supervisor::SupervisorOptions;
use br_agent::worker::{WorkerClient, WorkerError, WorkerLane, WorkerSupervisor};

use common::{
    FakeStore, FakeWorker, RealStore, busy_inputs, cancel_after, default_hello, idle_inputs,
    new_audio_capture, new_screen_capture, resp_err, resp_ok, until,
};

fn gov_in(
    cpu: f64,
    gpu: Option<f64>,
    battery: bool,
    n: UserNotificationState,
    idle_ms: i64,
) -> GovernanceInputs {
    GovernanceInputs {
        cpu_percent: cpu,
        gpu_percent: gpu,
        on_battery: battery,
        notification: n,
        user_idle_ms: idle_ms,
    }
}

static MODEL_SIGNALS: Mutex<()> = Mutex::new(());

#[test]
fn defers_on_battery_fullscreen_and_load() {
    let _why = br_testwhy::why!("documented: Governance::decide defers embedding on battery, fullscreen/presentation, CPU > 70%, and GPU > 60% while honoring pauseOnBattery and pauseOnFullscreen (agents.md 3.2)");
    let g = GovernanceSettings::default();
    let c = CaptureSettings::default();
    let b = &PerfBudget::NORMAL;
    assert_eq!(
        "battery",
        Governance::decide(
            gov_in(10.0, Some(5.0), true, UserNotificationState::AcceptsNotifications, 0),
            &g,
            &c,
            b
        )
        .reason
    );
    assert!(
        !Governance::decide(
            gov_in(10.0, Some(5.0), true, UserNotificationState::AcceptsNotifications, 0),
            &g,
            &c,
            b
        )
        .run
    );
    let g_no_bat = GovernanceSettings {
        pause_on_battery: false,
        ..Default::default()
    };
    assert!(
        Governance::decide(
            gov_in(10.0, Some(5.0), true, UserNotificationState::AcceptsNotifications, 0),
            &g_no_bat,
            &c,
            b
        )
        .run
    );
    assert_eq!(
        "fullscreen",
        Governance::decide(
            gov_in(10.0, Some(5.0), false, UserNotificationState::FullscreenD3D, 0),
            &g,
            &c,
            b
        )
        .reason
    );
    assert_eq!(
        "fullscreen",
        Governance::decide(
            gov_in(10.0, Some(5.0), false, UserNotificationState::Presentation, 0),
            &g,
            &c,
            b
        )
        .reason
    );
    let c_no_fs = CaptureSettings {
        pause_on_fullscreen: false,
        ..Default::default()
    };
    assert!(
        Governance::decide(
            gov_in(10.0, Some(5.0), false, UserNotificationState::FullscreenD3D, 0),
            &g,
            &c_no_fs,
            b
        )
        .run
    );
    assert_eq!(
        "cpu",
        Governance::decide(
            gov_in(71.0, Some(5.0), false, UserNotificationState::AcceptsNotifications, 0),
            &g,
            &c,
            b
        )
        .reason
    );
    assert!(
        Governance::decide(
            gov_in(70.0, Some(5.0), false, UserNotificationState::AcceptsNotifications, 0),
            &g,
            &c,
            b
        )
        .run
    );
    assert_eq!(
        "gpu",
        Governance::decide(
            gov_in(10.0, Some(61.0), false, UserNotificationState::AcceptsNotifications, 0),
            &g,
            &c,
            b
        )
        .reason
    );
    assert!(
        Governance::decide(
            gov_in(10.0, None, false, UserNotificationState::AcceptsNotifications, 0),
            &g,
            &c,
            b
        )
        .run
    );
}

#[test]
fn drains_faster_when_user_idle() {
    let _why = br_testwhy::why!("documented: Governance::decide switches to idle-drain with larger batch size and shorter interval once user idle reaches IDLE_DRAIN_MS (agents.md 3.2)");
    let g = GovernanceSettings::default();
    let c = CaptureSettings::default();
    let b = &PerfBudget::NORMAL;
    let busy = Governance::decide(
        gov_in(10.0, Some(5.0), false, UserNotificationState::AcceptsNotifications, 1000),
        &g,
        &c,
        b,
    );
    let idle = Governance::decide(
        gov_in(10.0, Some(5.0), false, UserNotificationState::AcceptsNotifications, 120_000),
        &g,
        &c,
        b,
    );
    assert!(idle.batch_size > busy.batch_size);
    assert!(idle.next_check < busy.next_check);
    assert_eq!("idle-drain", idle.reason);
}

#[test]
fn keyframes_pause_in_fullscreen_only_when_enabled() {
    let _why = br_testwhy::why!("documented: Governance::pause_keyframes pauses only in FullscreenD3D (not Busy) and respects capture.pauseOnFullscreen (agents.md 3.2)");
    assert!(Governance::pause_keyframes(
        UserNotificationState::FullscreenD3D,
        &CaptureSettings::default()
    ));
    assert!(!Governance::pause_keyframes(
        UserNotificationState::Busy,
        &CaptureSettings::default()
    ));
    let off = CaptureSettings {
        pause_on_fullscreen: false,
        ..Default::default()
    };
    assert!(!Governance::pause_keyframes(
        UserNotificationState::FullscreenD3D,
        &off
    ));
}

#[test]
fn embeds_drops_nsfw_and_text_under_governance() {
    let _why = br_testwhy::why!("PRIVACY: EmbeddingScheduler defers under high CPU without starting the worker, then embeds allowed screen/audio captures and drops NSFW screens under governance (agents.md 3.2)");
    let _one = MODEL_SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    let store = FakeStore::new();
    let settings = Settings::default();
    store.add_fresh_screen(new_screen_capture(vec![1, 2, 3]));
    store.add_fresh_screen(new_screen_capture(vec![0xEE, 2, 3]));
    store.add_audio(new_audio_capture("hello world"));
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let load = Arc::new(Mutex::new(gov_in(
        90.0,
        Some(0.0),
        false,
        UserNotificationState::AcceptsNotifications,
        0,
    )));
    let l_cb = load.clone();
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(move || settings.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(move || *l_cb.lock().unwrap()),
        Arc::new(|| false),
        None,
    );

    sched.step(&CancelToken::none());
    assert_eq!("cpu", sched.last_decision());
    assert_eq!(0, launcher.starts());
    assert_eq!(3, sched.queued());

    load.lock().unwrap().cpu_percent = 5.0;
    sched.step(&CancelToken::none());
    let g = store.inner.lock().unwrap();
    assert_eq!(2, g.vectors.len());
    assert_eq!("nsfw", g.dropped.values().next().unwrap());
    assert_eq!(
        Some(EmbeddingInfo {
            model_id: "fake-model".to_string(),
            revision: "r1".to_string(),
            dim: 4,
            text_revision: None,
            text_only: false,
        }),
        g.space
    );
    let audio_vec = g
        .vectors
        .iter()
        .find(|(k, _)| k.starts_with('a'))
        .unwrap()
        .1;
    assert_eq!(11.0, audio_vec[0]);
    sched.stop();
    sup.dispose();
}

#[test]
fn every_finished_job_is_reported_after_the_store_knows_its_result() {
    let _why = br_testwhy::why!("B4 review G1: Recall Gate rules that use screen text wait for the image check; the scheduler tells when a job is done, after the capture was stored as visible or dropped, or those rules never run");
    let _one = MODEL_SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    let store = FakeStore::new();
    let settings = Settings::default();
    let kept = store.add_fresh_screen(new_screen_capture(vec![1, 2, 3]));
    let bad = store.add_fresh_screen(new_screen_capture(vec![0xEE, 2, 3]));
    let sup = WorkerSupervisor::new(FakeWorker::new(), PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(move || settings.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(|| gov_in(5.0, Some(0.0), false, UserNotificationState::AcceptsNotifications, 0)),
        Arc::new(|| false),
        None,
    );
    let done = Arc::new(Mutex::new(Vec::new()));
    let (d, st) = (done.clone(), store.clone());
    sched.set_on_job_done(Arc::new(move |id: &str| {
        let g = st.inner.lock().unwrap();
        d.lock().unwrap().push((id.to_string(), g.vectors.contains_key(id), g.dropped.contains_key(id)));
    }));
    sched.step(&CancelToken::none());
    let mut got = done.lock().unwrap().clone();
    got.sort();
    let mut want = vec![(kept, true, false), (bad, false, true)];
    want.sort();
    assert_eq!(got, want);
    sched.stop();
    sup.dispose();
}

#[test]
fn lite_embeds_a_screen_by_its_ocr_text_without_the_image_model() {
    let _why = br_testwhy::why!("4dbc43e: Lite edition embeds screens via OCR text without calling embed_image and settles blank screens without a vector or failure (agents.md 3.2)");
    let store = FakeStore::new();
    let mut settings = Settings::default();
    settings.inference.edition = "lite".to_string();
    let settings = br_contracts::edition::effective_settings(&settings, 26100);
    let mut with_text = new_screen_capture(vec![1, 2, 3]);
    with_text.text = Some("invoice 42".to_string());
    let with_text = store.add_screen(with_text);
    let blank = store.add_screen(new_screen_capture(vec![1, 2, 3]));
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(move || settings.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(|| gov_in(5.0, Some(0.0), false, UserNotificationState::AcceptsNotifications, 0)),
        Arc::new(|| false),
        None,
    );
    sched.step(&CancelToken::none());
    let g = store.inner.lock().unwrap();
    assert!(g.dropped.is_empty());
    assert_eq!(0, launcher.seen_count("embed_image", None));
    assert_eq!(10.0, g.vectors[&with_text][0], "text vector (the fake encodes its length)");
    assert!(!g.vectors.contains_key(&blank), "no OCR text, no vector");
    assert!(!g.failed.contains_key(&blank));
    assert_eq!(vec![blank.clone()], g.settled_no_vector);
    drop(g);
    sched.stop();
    sup.dispose();
}

#[test]
fn rejected_jobs_settle_and_missing_models_wait_with_the_image_intact() {
    let _why = br_testwhy::why!("documented: missing model pauses 600 s keeping the job queued and image payload intact, while permanent worker rejection settles the job as failed (agents.md 3.2)");
    let store = FakeStore::new();
    store.add_screen(new_screen_capture(vec![1, 2, 3]));
    let launcher = FakeWorker::new();
    let err_msg = Arc::new(Mutex::new(Some(
        "Model not installed: nsfw-filter.".to_string(),
    )));
    let sent = Arc::new(Mutex::new(None::<Vec<u8>>));
    let em = err_msg.clone();
    let s_cb = sent.clone();
    launcher.set_handler(move |req, payload| {
        if req.op != "embed_image" {
            return None;
        }
        *s_cb.lock().unwrap() = Some(payload.to_vec());
        em.lock()
            .unwrap()
            .as_ref()
            .map(|m| (resp_err(req.id, m), Vec::new()))
    });
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );

    assert_eq!(Duration::from_secs(600), sched.step(&CancelToken::none()));
    assert_eq!("model-missing", sched.last_decision());
    assert_eq!(1, sched.queued());
    assert!(store.inner.lock().unwrap().failed.is_empty());

    *err_msg.lock().unwrap() = Some("Bad image.".to_string());
    sched.step(&CancelToken::none());
    assert_eq!(Some(vec![1, 2, 3]), *sent.lock().unwrap());
    assert_eq!(
        "Bad image.",
        store.inner.lock().unwrap().failed.values().next().unwrap()
    );
    assert_eq!(0, sched.queued());
    sched.stop();
    sup.dispose();
}

#[test]
fn image_path_sends_threshold_only() {
    let _why = br_testwhy::why!("PRIVACY / X1f (98b7146): embed_image must send privacy.nsfwThreshold when nsfwFilter is enabled and omit it when disabled (agents.md 3.2)");
    for (filter, expected_nsfw) in [(true, Some(0.75)), (false, None)] {
        let store = FakeStore::new();
        let mut settings = Settings::default();
        settings.privacy.nsfw_filter = filter;
        settings.privacy.nsfw_threshold = 0.75;
        store.add_fresh_screen(new_screen_capture(vec![1, 2]));
        let launcher = FakeWorker::new();
        let seen = Arc::new(Mutex::new(None::<WorkerRequest>));
        let s_cb = seen.clone();
        launcher.set_handler(move |req, _| {
            if req.op == "embed_image" {
                *s_cb.lock().unwrap() = Some(req.clone());
            }
            None
        });
        let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
        let st_cb = store.clone();
        let sched = EmbeddingScheduler::new(
            Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
            Arc::new(move || settings.clone()),
            Arc::new(WorkerClient::new(sup.clone())),
            Arc::new(idle_inputs),
            Arc::new(|| false),
            None,
        );
        sched.step(&CancelToken::none());
        let req = seen.lock().unwrap().clone().expect("seen embed_image");
        assert_eq!(expected_nsfw, req.nsfw);
        sched.stop();
        sup.dispose();
    }
}

#[test]
fn lite_screen_checked_by_filter_before_text_embed() {
    let _why = br_testwhy::why!("PRIVACY / X1f (98b7146): Lite screens must run nsfw_check before embed_text and drop explicit captures without embedding their OCR text (agents.md 3.2)");
    let _one = MODEL_SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    let store = FakeStore::new();
    let mut settings = Settings::default();
    settings.inference.edition = "lite".to_string();
    let settings = br_contracts::edition::effective_settings(&settings, 26100);
    let mut bad = new_screen_capture(vec![0xEE, 2, 3]);
    bad.text = Some("invoice 42".to_string());
    let bad = store.add_fresh_screen(bad);
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(move || settings.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(|| gov_in(5.0, Some(0.0), false, UserNotificationState::AcceptsNotifications, 0)),
        Arc::new(|| false),
        None,
    );
    sched.step(&CancelToken::none());
    let g = store.inner.lock().unwrap();
    assert_eq!(Some("nsfw"), g.dropped.get(&bad).map(String::as_str));
    assert_eq!(1, g.dropped.len());
    assert!(!g.vectors.contains_key(&bad));
    assert_eq!(1, launcher.seen_count("nsfw_check", None));
    assert_eq!(0, launcher.seen_count("embed_text", None));
    drop(g);
    sched.stop();
    sup.dispose();
}

#[test]
fn lite_check_model_missing_keeps_job() {
    let _why = br_testwhy::why!("PRIVACY / X1f (98b7146): when nsfw_check reports model missing in Lite, scheduler must fail closed, wait 600 s, and never embed unchecked screen text (agents.md 3.2)");
    let store = FakeStore::new();
    let mut settings = Settings::default();
    settings.inference.edition = "lite".to_string();
    let settings = br_contracts::edition::effective_settings(&settings, 26100);
    let mut cap = new_screen_capture(vec![1, 2, 3]);
    cap.text = Some("invoice 42".to_string());
    let cap = store.add_fresh_screen(cap);
    let launcher = FakeWorker::new();
    launcher.set_handler(|req, _| {
        if req.op == "nsfw_check" {
            return Some((resp_err(req.id, "Model not installed."), Vec::new()));
        }
        None
    });
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(move || settings.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(|| gov_in(5.0, Some(0.0), false, UserNotificationState::AcceptsNotifications, 0)),
        Arc::new(|| false),
        None,
    );
    let wait = sched.step(&CancelToken::none());
    assert_eq!(Duration::from_secs(600), wait);
    assert_eq!("model-missing", sched.last_decision());
    let g = store.inner.lock().unwrap();
    assert!(g.dropped.is_empty());
    assert!(g.failed.is_empty());
    assert!(!g.vectors.contains_key(&cap));
    assert!(g.screens.contains_key(&cap), "fail closed: capture stays pending");
    assert_eq!(0, launcher.seen_count("embed_text", None));
    drop(g);
    sched.stop();
    sup.dispose();
}

#[test]
fn embedding_space_is_ensured_on_a_new_store_after_purge_all() {
    let _why = br_testwhy::why!("77a1eb7: after purge_all opens a new store, EmbeddingScheduler must re-apply ensure_embedding_space on the replacement store instead of assuming prior state (agents.md 5)");
    let first = FakeStore::new();
    let current = Arc::new(Mutex::new(Some(first.clone() as Arc<dyn EmbeddingStore>)));
    let c_cb = current.clone();
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let sched = EmbeddingScheduler::new(
        Arc::new(move || c_cb.lock().unwrap().clone()),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );
    first.add_screen(new_screen_capture(vec![1, 2, 3]));
    sched.step(&CancelToken::none());
    let expected = Some(EmbeddingInfo {
        model_id: "fake-model".to_string(),
        revision: "r1".to_string(),
        dim: 4,
        text_revision: None,
        text_only: false,
    });
    assert_eq!(expected, first.inner.lock().unwrap().space);

    let second = FakeStore::new();
    *current.lock().unwrap() = Some(second.clone() as Arc<dyn EmbeddingStore>);
    second.add_screen(new_screen_capture(vec![1, 2, 3]));
    sched.step(&CancelToken::none());
    assert_eq!(expected, second.inner.lock().unwrap().space);
    assert_eq!(1, second.inner.lock().unwrap().vectors.len());
    sched.stop();
    sup.dispose();
}

#[test]
fn hello_before_the_store_opens_is_applied_once_it_opens() {
    let _why = br_testwhy::why!("77a1eb7: a worker hello received before the store opens must still ensure the embedding space once the store becomes available (agents.md 5)");
    let current = Arc::new(Mutex::new(None::<Arc<dyn EmbeddingStore>>));
    let store = FakeStore::new();
    let c_cb = current.clone();
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let sched = EmbeddingScheduler::new(
        Arc::new(move || c_cb.lock().unwrap().clone()),
        Arc::new(Settings::default),
        client.clone(),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );
    client
        .embed_text("prewarm", "query", &CancelToken::none())
        .unwrap();
    *current.lock().unwrap() = Some(store.clone() as Arc<dyn EmbeddingStore>);
    sched.step(&CancelToken::none());
    assert_eq!(
        Some(EmbeddingInfo {
            model_id: "fake-model".to_string(),
            revision: "r1".to_string(),
            dim: 4,
            text_revision: None,
            text_only: false,
        }),
        store.inner.lock().unwrap().space
    );
    sched.stop();
    sup.dispose();
}

#[test]
fn hello_from_1_1_manifest_keeps_same_space() {
    let _why = br_testwhy::why!("X1b/X2 (8b84d4f): Embedding 1.1 head manifest update must keep the exact same EmbeddingInfo space as 1.0 so upgrading does not force a full re-embed");
    let store = FakeStore::new();
    let info_10 = EmbeddingInfo {
        model_id: br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0.to_string(),
        revision: "1b1bd175ea6bde4a4140be6404cb4b4af9122aa3".to_string(),
        dim: 768,
        text_revision: Some("f9972ac22e696a105c482202646979e33e4b5a1e".to_string()),
        text_only: false,
    };
    store.ensure_embedding_space(&info_10).unwrap();

    let hello = br_contracts::WorkerHello {
        protocol: 1,
        device: "NPU".to_string(),
        ep: "OpenVINO".to_string(),
        model: info_10.model_id.clone(),
        revision: info_10.revision.clone(),
        dim: 768,
        asr: false,
        vad: true,
        missing: Vec::new(),
        nsfw_device: None,
        ocr_device: None,
        image_embedding: None,
        ocr_model: None,
        text_revision: info_10.text_revision.clone(),
        nsfw_level: None,
        nsfw_precision: None,
        embedding_model: None,
        nsfw_head: None,
        lanes: None,
    };
    let info_11 = EmbeddingInfo {
        model_id: hello.model,
        revision: hello.revision,
        dim: hello.dim,
        text_revision: hello.text_revision,
        text_only: hello.image_embedding == Some(false),
    };
    assert_eq!(info_10, info_11);
}

#[test]
fn device_failures_are_retried_and_settled_only_after_the_attempt_limit() {
    let _why = br_testwhy::why!("documented: transient Device failed errors retry until success or MAX_TRANSIENT_ATTEMPTS before settling the job as failed (agents.md 3.2)");
    let store = FakeStore::new();
    store.add_screen(new_screen_capture(vec![1, 2, 3]));
    let launcher = FakeWorker::new();
    let failures_left = Arc::new(AtomicI32::new(2));
    let fl = failures_left.clone();
    launcher.set_handler(move |req, _| {
        if req.op == "embed_image" && fl.fetch_sub(1, Ordering::AcqRel) > 0 {
            Some((
                resp_err(req.id, "Device failed: nsfw gate failed on every device"),
                Vec::new(),
            ))
        } else {
            None
        }
    });
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );

    assert!(sched.step(&CancelToken::none()) > Duration::ZERO);
    assert_eq!("worker-error", sched.last_decision());
    assert!(store.inner.lock().unwrap().failed.is_empty());
    assert_eq!(1, sched.queued());
    sched.step(&CancelToken::none());
    assert!(store.inner.lock().unwrap().failed.is_empty());
    sched.step(&CancelToken::none());
    assert_eq!(1, store.inner.lock().unwrap().vectors.len());
    assert!(store.inner.lock().unwrap().failed.is_empty());

    store.add_screen(new_screen_capture(vec![1, 2, 3]));
    failures_left.store(i32::MAX / 2, Ordering::Release);
    for _ in 0..EmbeddingScheduler::MAX_TRANSIENT_ATTEMPTS {
        sched.step(&CancelToken::none());
    }
    assert_eq!(
        "Device failed: nsfw gate failed on every device",
        store.inner.lock().unwrap().failed.values().next().unwrap()
    );
    assert_eq!(0, sched.queued());
    sched.stop();
    sup.dispose();
}

#[test]
fn a_job_that_keeps_crashing_the_worker_is_set_aside() {
    let _why = br_testwhy::why!("documented: a poison job that crashes the worker MAX_CRASH_ATTEMPTS times must be settled as failed so later jobs still embed (agents.md 3.2)");
    let store = FakeStore::new();
    store.add_screen(new_screen_capture(vec![1, 2, 3]));
    store.add_audio(new_audio_capture("hello"));
    let launcher = FakeWorker::new();
    launcher.set_crash_when(|req| req.op == "embed_image");
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            backoff_base_ms: 50,
            ..Default::default()
        },
    );
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while store.inner.lock().unwrap().failed.is_empty() && Instant::now() < deadline {
        sched.step(&CancelToken::none());
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        "worker crashed",
        store.inner.lock().unwrap().failed.values().next().unwrap()
    );
    assert_eq!(
        EmbeddingScheduler::MAX_CRASH_ATTEMPTS as usize,
        launcher.starts()
    );
    while store.inner.lock().unwrap().vectors.is_empty() && Instant::now() < deadline {
        sched.step(&CancelToken::none());
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(1, store.inner.lock().unwrap().vectors.len());
    sched.stop();
    sup.dispose();
}

#[test]
fn transient_worker_errors() {
    let _why = br_testwhy::why!("documented: is_transient classifies Device failed and Internal error as retryable while Bad request and Model not installed are non-transient (agents.md 3.2)");
    assert!(EmbeddingScheduler::is_transient(&WorkerError::Reply(
        "Device failed: npu lost".to_string()
    )));
    assert!(EmbeddingScheduler::is_transient(&WorkerError::Reply(
        "Internal error.".to_string()
    )));
    assert!(!EmbeddingScheduler::is_transient(&WorkerError::Reply(
        "Bad request.".to_string()
    )));
    assert!(!EmbeddingScheduler::is_transient(&WorkerError::Reply(
        "Model not installed: ocr.".to_string()
    )));
}

#[test]
fn purged_ids_leave_the_embedding_queue_with_their_images_zeroed() {
    let _why = br_testwhy::why!("PRIVACY / 77a1eb7: purging capture IDs must evict matching jobs from the embedding scheduler queue and zero/clear their in-RAM image bytes (agents.md 3.2)");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let sched = EmbeddingScheduler::new(
        Arc::new(|| Some(FakeStore::new() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(|| {
            gov_in(
                1.0,
                Some(0.0),
                false,
                UserNotificationState::AcceptsNotifications,
                0,
            )
        }),
        Arc::new(|| false),
        None,
    );
    let gone = br_contracts::PendingJob {
        id: "s_gone".to_string(),
        kind: br_contracts::CaptureKind::Screen,
        image: Some(vec![7, 7, 7]),
        image_mime: Some("image/webp".to_string()),
        text: None,
        fresh: false,
        near_dup: false,
    };
    let kept = br_contracts::PendingJob {
        id: "s_kept".to_string(),
        kind: br_contracts::CaptureKind::Screen,
        image: Some(vec![5, 5]),
        image_mime: Some("image/webp".to_string()),
        text: None,
        fresh: false,
        near_dup: false,
    };
    sched.enqueue_for_test([gone, kept]);
    let mut ids = HashSet::new();
    ids.insert("s_gone".to_string());
    let (removed_count, removed) = sched.remove_for_test(&ids);
    assert_eq!(1, removed_count);
    assert_eq!(1, sched.queued());
    assert_eq!(1, removed.len());
    assert_eq!(Some(Vec::<u8>::new()), removed[0].image);
    let remaining = sched.queued_jobs_for_test();
    assert_eq!(1, remaining.len());
    assert_eq!(Some(vec![5, 5]), remaining[0].image);
    sched.stop();
    sup.dispose();
}

#[test]
fn hello_without_an_embedder_does_not_requeue_the_history() {
    let _why = br_testwhy::why!("77a1eb7: a worker starting without an embedder (empty revision) must not reset the store embedding space or requeue already-indexed history (agents.md 5)");
    let rs = RealStore::new("s4w-noemb");
    for i in 0..3 {
        rs.add(i);
    }
    let launcher = FakeWorker::new();
    let rev = Arc::new(Mutex::new("r1".to_string()));
    let rev_cb = rev.clone();
    launcher.set_handler(move |req, _| {
        let r = rev_cb.lock().unwrap().clone();
        if req.op == "hello" {
            let mut resp = resp_ok(req.id);
            resp.hello = Some(default_hello(&r, 4, "CPU"));
            return Some((resp, Vec::new()));
        }
        if r.is_empty() && req.op.starts_with("embed") {
            return Some((
                resp_err(req.id, "Model not installed: embeddinggemma-2."),
                Vec::new(),
            ));
        }
        None
    });
    let sup = WorkerSupervisor::new(launcher, rs.dir.path().to_path_buf(), || 120);
    let store_ref = rs.store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(store_ref.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Some(Arc::new(|| 4)),
    );

    sched.step(&CancelToken::none());
    assert_eq!(0, rs.pending());

    sup.shutdown();
    *rev.lock().unwrap() = String::new();
    rs.add(3);
    sched.step(&CancelToken::none());
    assert_eq!("model-missing", sched.last_decision());
    assert_eq!(1, rs.pending());

    sup.shutdown();
    *rev.lock().unwrap() = "r1".to_string();
    sched.step(&CancelToken::none());
    assert_eq!(0, rs.pending());
    assert_eq!(4, rs.store.stats().unwrap().vectors);
    sched.stop();
    sup.dispose();
}

#[test]
fn hello_with_another_dim_is_refused() {
    let _why = br_testwhy::why!("77a1eb7: a worker hello advertising a mismatched vector dimension must be refused (space-refused, 60 s backoff, restart pending) so wrong-dim vectors cannot corrupt the store");
    let store = FakeStore::new();
    store.add_audio(new_audio_capture("hello world"));
    store.add_screen(new_screen_capture(vec![1, 2, 3]));
    let embed_calls = Arc::new(AtomicUsize::new(0));
    let ec = embed_calls.clone();
    let launcher = FakeWorker::new();
    launcher.set_handler(move |req, _| {
        if req.op == "hello" {
            let mut r = resp_ok(req.id);
            r.hello = Some(default_hello("r1", 4, "CPU"));
            return Some((r, Vec::new()));
        }
        if req.op.starts_with("embed") {
            ec.fetch_add(1, Ordering::AcqRel);
        }
        None
    });
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Some(Arc::new(|| 768)),
    );

    let wait = sched.step(&CancelToken::none());
    assert_eq!(Duration::from_secs(60), wait);
    let g = store.inner.lock().unwrap();
    assert!(g.space.is_none());
    assert!(g.vectors.is_empty());
    assert!(g.failed.is_empty());
    assert_eq!(2, sched.queued());
    assert_eq!(0, embed_calls.load(Ordering::Acquire));
    assert_eq!("space-refused", sched.last_decision());
    assert!(sup.restart_pending());
    sched.stop();
    sup.dispose();
}

#[test]
fn embed_reply_naming_a_new_model_moves_the_space_and_the_device() {
    let _why = br_testwhy::why!("77a1eb7: when bench or embed replies move to a new model revision and device, supervisor hello updates and older vectors become stale for re-embedding");
    let rs = RealStore::new("s4w-move");
    rs.add(0);
    rs.add(1);
    let launcher = FakeWorker::new();
    let model = Arc::new(Mutex::new(None::<String>));
    let m_cb = model.clone();
    launcher.set_handler(move |req, payload| match req.op.as_str() {
        "embed_image" => {
            let m = m_cb.lock().unwrap().clone()?;
            let mut r = resp_ok(req.id);
            r.dim = Some(4);
            r.ms = Some(1.0);
            r.model = Some(m);
            r.revision = Some("r2".to_string());
            r.device = Some("GPU".to_string());
            Some((
                r,
                BinaryFrame::floats_to_bytes(&[payload.len() as f32, 1.0, 0.0, 0.0]),
            ))
        }
        "bench" => {
            let mut r = resp_ok(req.id);
            r.bench = Some(BenchResult {
                chosen: "GPU".to_string(),
                devices: Vec::new(),
                tokens: None,
                chosen_adapter: None,
                nsfw: None,
                ocr: None,
                whisper: None,
                ner: None,
            });
            r.model = Some("fake-model".to_string());
            r.revision = Some("r2".to_string());
            r.device = Some("GPU".to_string());
            Some((r, Vec::new()))
        }
        _ => None,
    });
    let sup = WorkerSupervisor::new(launcher, rs.dir.path().to_path_buf(), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let st_cb = rs.store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        client.clone(),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        Some(Arc::new(|| 4)),
    );

    sched.step(&CancelToken::none());
    assert_eq!(0, rs.pending());
    assert_eq!("CPU", sup.hello().unwrap().device);

    client.bench(&CancelToken::none()).unwrap();
    assert_eq!("GPU", sup.hello().unwrap().device);
    assert_eq!("r2", sup.hello().unwrap().revision);
    assert_eq!(0, rs.pending());

    *model.lock().unwrap() = Some("fake-model".to_string());
    rs.add(2);
    let before = sched.processed();
    sched.step(&CancelToken::none());
    assert_eq!(1, sched.processed() - before);
    assert_eq!(0, rs.pending());
    assert_eq!(2, rs.store.count_stale_vectors().unwrap());
    assert_eq!(2, rs.store.queue_stale_vectors().unwrap());
    sched.step(&CancelToken::none());
    assert_eq!(3, sched.processed() - before);
    assert_eq!(0, rs.store.count_stale_vectors().unwrap());
    assert_eq!(3, rs.store.stats().unwrap().vectors);
    sched.stop();
    sup.dispose();
}

#[test]
fn vector_from_another_embedder_is_not_filed_under_the_accepted_space() {
    let _why = br_testwhy::why!("77a1eb7: an embed reply naming a different model or empty revision than the accepted space must be refused (space-refused) and never stored under the wrong space");
    let store = FakeStore::new();
    store.add_audio(new_audio_capture("hello world"));
    let launcher = FakeWorker::new();
    launcher.set_handler(|req, _| {
        if req.op == "embed_text" {
            let mut r = resp_ok(req.id);
            r.dim = Some(4);
            r.ms = Some(1.0);
            r.model = Some("other-model".to_string());
            r.revision = Some(String::new());
            r.device = Some("CPU".to_string());
            Some((r, BinaryFrame::floats_to_bytes(&[1.0, 0.0, 0.0, 0.0])))
        } else {
            None
        }
    });
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );
    assert_eq!(Duration::from_secs(60), sched.step(&CancelToken::none()));
    assert_eq!("space-refused", sched.last_decision());
    assert!(store.inner.lock().unwrap().vectors.is_empty());
    assert_eq!(1, sched.queued());
    assert_eq!("fake-model", sup.hello().unwrap().model);
    sched.stop();
    sup.dispose();
}

#[test]
fn jobs_cleared_by_panic_are_handed_out_again_after_the_lease() {
    let _why = br_testwhy::why!("77a1eb7: jobs cleared from scheduler RAM on Panic must become claimable again once the 120 s embedding lease timeout expires (agents.md 3.2)");
    let rs = RealStore::new("s4w-lease");
    assert_eq!(Duration::from_secs(120), rs.store.embedding_lease_timeout());
    rs.store
        .set_embedding_lease_timeout(Duration::from_millis(400));
    for i in 0..3 {
        rs.add(i);
    }
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher, rs.dir.path().to_path_buf(), || 120);
    let load = Arc::new(Mutex::new(busy_inputs()));
    let l_cb = load.clone();
    let st_cb = rs.store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(move || *l_cb.lock().unwrap()),
        Arc::new(|| false),
        None,
    );

    sched.step(&CancelToken::none());
    assert_eq!("cpu", sched.last_decision());
    assert_eq!(3, sched.queued());
    sched.clear();
    *load.lock().unwrap() = idle_inputs();
    sched.step(&CancelToken::none());
    assert_eq!("empty", sched.last_decision());
    assert_eq!(3, rs.pending());

    thread::sleep(Duration::from_millis(600));
    sched.step(&CancelToken::none());
    assert_eq!(0, rs.pending());
    assert_eq!(3, rs.store.stats().unwrap().vectors);
    sched.stop();
    sup.dispose();
}

#[test]
fn jobs_held_by_the_scheduler_are_already_in_the_store_count() {
    let _why = br_testwhy::why!("77a1eb7: leased jobs buffered in the scheduler still count in store.pending() so pending counts are never double-counted or dropped");
    let rs = RealStore::new("s4w-count");
    for i in 0..3 {
        rs.add(i);
    }
    let sup = WorkerSupervisor::new(FakeWorker::new(), rs.dir.path().to_path_buf(), || 120);
    let st_cb = rs.store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(busy_inputs),
        Arc::new(|| false),
        None,
    );
    sched.step(&CancelToken::none());
    assert_eq!(3, sched.queued());
    assert_eq!(3, rs.pending());
    sched.stop();
    sup.dispose();
}

#[test]
fn purge_of_the_job_in_flight_does_not_requeue_it() {
    let _why = br_testwhy::why!("PRIVACY / 77a1eb7: a job purged or cleared while in flight on a transient worker error must not be re-enqueued into the scheduler (agents.md 5)");
    let store = FakeStore::new();
    let id = store.add_screen(new_screen_capture(vec![1, 2, 3]));
    let launcher = FakeWorker::new();
    let entered = Arc::new((Mutex::new(0usize), Condvar::new()));
    let gate = Arc::new((Mutex::new(0usize), Condvar::new()));
    let sends = Arc::new(AtomicUsize::new(0));
    let e_cb = entered.clone();
    let g_cb = gate.clone();
    let s_cb = sends.clone();
    launcher.set_handler(move |req, _| {
        if req.op != "embed_image" {
            return None;
        }
        s_cb.fetch_add(1, Ordering::AcqRel);
        {
            let (l, cv) = &*e_cb;
            *l.lock().unwrap() += 1;
            cv.notify_all();
        }
        {
            let (l, cv) = &*g_cb;
            let mut g = l.lock().unwrap();
            while *g == 0 {
                let (g2, _) = cv.wait_timeout(g, Duration::from_secs(10)).unwrap();
                g = g2;
            }
            *g -= 1;
        }
        Some((resp_err(req.id, "Internal error."), Vec::new()))
    });
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );

    let sc1 = sched.clone();
    let t = thread::spawn(move || sc1.step(&CancelToken::none()));
    assert!(until(
        || *entered.0.lock().unwrap() >= 1,
        Duration::from_secs(10)
    ));
    let mut set = HashSet::new();
    set.insert(id);
    sched.remove(&set);
    {
        *gate.0.lock().unwrap() += 1;
        gate.1.notify_all();
    }
    t.join().unwrap();
    assert_eq!(0, sched.queued());
    sched.step(&CancelToken::none());
    assert_eq!(1, sends.load(Ordering::Acquire));
    assert!(store.inner.lock().unwrap().failed.is_empty());

    store.add_screen(new_screen_capture(vec![4, 5, 6]));
    let sc2 = sched.clone();
    let t2 = thread::spawn(move || sc2.step(&CancelToken::none()));
    assert!(until(
        || *entered.0.lock().unwrap() >= 2,
        Duration::from_secs(10)
    ));
    sched.clear();
    {
        *gate.0.lock().unwrap() += 1;
        gate.1.notify_all();
    }
    t2.join().unwrap();
    assert_eq!(0, sched.queued());
    assert_eq!(2, sends.load(Ordering::Acquire));
    sched.stop();
    sup.dispose();
}

#[test]
fn three_cancelled_benches_do_not_set_the_queued_job_aside() {
    let _why = br_testwhy::why!("77a1eb7: cancelling a concurrent bench kills the worker pipe; the scheduler must treat that as worker-unavailable rather than charging crash strikes to the queued job");
    let store = FakeStore::new();
    store.add_screen(new_screen_capture(vec![0u8; 64 * 1024]));
    let launcher = FakeWorker::new();
    let bench_in = Arc::new(AtomicUsize::new(0));
    let bench_gate = Arc::new((Mutex::new(0usize), Condvar::new()));
    let bi = bench_in.clone();
    let bg = bench_gate.clone();
    launcher.set_handler(move |req, _| {
        if req.op != "bench" {
            return None;
        }
        bi.fetch_add(1, Ordering::AcqRel);
        let (l, cv) = &*bg;
        let mut g = l.lock().unwrap();
        while *g == 0 {
            let (g2, _) = cv.wait_timeout(g, Duration::from_secs(10)).unwrap();
            g = g2;
        }
        *g -= 1;
        let mut r = resp_ok(req.id);
        r.bench = Some(BenchResult {
            chosen: "CPU".to_string(),
            devices: Vec::new(),
            tokens: None,
            chosen_adapter: None,
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        });
        Some((r, Vec::new()))
    });
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        client.clone(),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );
    let ct = cancel_after(Duration::from_secs(30));

    for round in 0..EmbeddingScheduler::MAX_CRASH_ATTEMPTS as usize {
        let cs = Arc::new(CancelSource::new());
        let tok = cs.token();
        let c2 = client.clone();
        let bench = thread::spawn(move || c2.bench(&tok));
        assert!(until(
            || bench_in.load(Ordering::Acquire) > round,
            Duration::from_secs(10)
        ));
        let conn = sup.ensure(&ct.token()).unwrap();
        let sc2 = sched.clone();
        let tok_step = ct.token();
        let step = thread::spawn(move || sc2.step(&tok_step));
        assert!(
            until(
                || conn.write_gate_state().held || conn.pending() >= 2,
                Duration::from_secs(10)
            ),
            "scheduler step never entered worker connection"
        );
        cs.cancel();
        assert!(bench.join().unwrap().is_err());
        step.join().unwrap();
        {
            *bench_gate.0.lock().unwrap() += 1;
            bench_gate.1.notify_all();
        }
        assert_eq!("worker-unavailable", sched.last_decision());
    }
    assert!(store.inner.lock().unwrap().failed.is_empty());
    assert_eq!(1, sched.queued());
    sched.step(&ct.token());
    assert_eq!(1, store.inner.lock().unwrap().vectors.len());
    sched.stop();
    sup.dispose();
}

#[test]
fn signal_burst_does_not_bypass_model_missing_or_governance_defer() {
    let _why = br_testwhy::why!("77a1eb7: bursts of signal() calls must not bypass model-missing or governance CPU backoff timers in the scheduler loop");
    for (model_missing, expected_decision) in [(true, "model-missing"), (false, "cpu")] {
        let store = FakeStore::new();
        store.add_screen(new_screen_capture(vec![1, 2, 3]));
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_cb = calls.clone();
        let launcher = FakeWorker::new();
        if model_missing {
            let ec = calls_cb.clone();
            launcher.set_handler(move |req, _| {
                if req.op != "embed_image" {
                    return None;
                }
                ec.fetch_add(1, Ordering::AcqRel);
                Some((
                    resp_err(req.id, "Model not installed: embeddinggemma-2."),
                    Vec::new(),
                ))
            });
        }
        let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
        let st_cb = store.clone();
        let probe_calls = calls.clone();
        let sched = EmbeddingScheduler::new(
            Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
            Arc::new(Settings::default),
            Arc::new(WorkerClient::new(sup.clone())),
            Arc::new(move || {
                if model_missing {
                    idle_inputs()
                } else {
                    probe_calls.fetch_add(1, Ordering::AcqRel);
                    busy_inputs()
                }
            }),
            Arc::new(|| false),
            None,
        );
        for _ in 0..20 {
            sched.signal();
        }
        sched.start();
        assert!(until(
            || calls.load(Ordering::Acquire) >= 1 && sched.last_decision() == expected_decision,
            Duration::from_secs(10)
        ));
        for _ in 0..20 {
            sched.signal();
        }
        thread::sleep(Duration::from_millis(300));
        assert_eq!(
            1,
            calls.load(Ordering::Acquire),
            "case={expected_decision}"
        );
        assert_eq!(expected_decision, sched.last_decision());
        sched.stop();
        sup.dispose();
    }
}

#[test]
fn signal_burst_does_not_bypass_space_refused_and_accepted_hello_wakes_it() {
    let _why = br_testwhy::why!("77a1eb7: signal() bursts must stay in space-refused backoff until a valid worker hello with matching dimensions wakes the scheduler");
    let store = FakeStore::new();
    store.add_screen(new_screen_capture(vec![1, 2, 3]));
    let embed_calls = Arc::new(AtomicUsize::new(0));
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let hello_dim = Arc::new(AtomicI32::new(8));
    let ec = embed_calls.clone();
    let hd = hello_dim.clone();
    let launcher = FakeWorker::new();
    launcher.set_handler(move |req, _| {
        if req.op == "hello" {
            let mut r = resp_ok(req.id);
            r.hello = Some(default_hello("r1", hd.load(Ordering::Acquire), "CPU"));
            return Some((r, Vec::new()));
        }
        if req.op.starts_with("embed") {
            ec.fetch_add(1, Ordering::AcqRel);
        }
        None
    });
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let st_cb = store.clone();
    let pc = probe_calls.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        client.clone(),
        Arc::new(move || {
            pc.fetch_add(1, Ordering::AcqRel);
            idle_inputs()
        }),
        Arc::new(|| false),
        Some(Arc::new(|| 4)),
    );
    for _ in 0..20 {
        sched.signal();
    }
    sched.start();
    assert!(until(
        || probe_calls.load(Ordering::Acquire) >= 1 && sched.last_decision() == "space-refused",
        Duration::from_secs(10)
    ));
    for _ in 0..20 {
        sched.signal();
    }
    thread::sleep(Duration::from_millis(300));
    assert_eq!(1, probe_calls.load(Ordering::Acquire));
    assert_eq!(0, embed_calls.load(Ordering::Acquire));
    assert_eq!("space-refused", sched.last_decision());

    hello_dim.store(4, Ordering::Release);
    sup.shutdown();
    client.prewarm(&CancelToken::none()).unwrap();
    assert!(until(
        || store.inner.lock().unwrap().vectors.len() == 1,
        Duration::from_secs(10)
    ));
    assert_eq!(1, embed_calls.load(Ordering::Acquire));
    sched.stop();
    sup.dispose();
}

#[test]
fn signal_still_wakes_empty_scheduler_once() {
    let _why = br_testwhy::why!("77a1eb7: signal() must still wake an idle empty scheduler immediately when a new capture is added to the store");
    let store = FakeStore::new();
    let sup = WorkerSupervisor::new(FakeWorker::new(), PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );
    sched.start();
    assert!(until(
        || sched.last_decision() == "empty",
        Duration::from_secs(10)
    ));
    store.add_screen(new_screen_capture(vec![1, 2, 3]));
    for _ in 0..20 {
        sched.signal();
    }
    assert!(until(
        || store.inner.lock().unwrap().vectors.len() == 1,
        Duration::from_secs(10)
    ));
    sched.stop();
    sup.dispose();
}

#[test]
fn embedding_scheduler_behind_urgent_query_does_not_take_crash_strike() {
    let _why = br_testwhy::why!("77a1eb7: a worker pipe crash triggered by an urgent query ahead of the scheduler must not charge a crash strike to the queued embedding job (agents.md 5)");
    let store = FakeStore::new();
    let capture_id = store.add_fresh_screen(new_screen_capture(vec![1, 2, 3]));
    let running = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let r_cb = running.clone();
    let g_cb = gate.clone();
    let launcher = FakeWorker::new();
    launcher.set_handler(move |req, _| {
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
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            liveness_clock: Some(Arc::new(|| 1000)),
            ..Default::default()
        },
    );
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    let conn = sup.ensure(&ct.token()).unwrap();
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        client.clone(),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );

    let c0 = client.clone();
    let tok0 = ct.token();
    let t = thread::spawn(move || c0.transcribe(&vec![0.0; 1600], "mic", "auto", &tok0));
    assert!(until(
        || running.load(Ordering::Acquire) >= 1,
        Duration::from_secs(10)
    ));

    let mut big = vec![0u8; 2 << 20];
    big[0] = 1;
    let c1 = client.clone();
    let tok1 = ct.token();
    let i1 = thread::spawn(move || c1.embed_image(&big, "image/webp", None, &tok1));
    assert!(until(
        || {
            let st = conn.write_gate_state();
            st.held && st.normal == 0 && st.urgent == 0
        },
        Duration::from_secs(20)
    ));

    let sc = sched.clone();
    let tok_s = ct.token();
    let step = thread::spawn(move || sc.step(&tok_s));
    assert!(until(
        || conn.write_gate_state().normal == 1,
        Duration::from_secs(20)
    ));

    let c2 = client.clone();
    let tok2 = ct.token();
    let q = thread::spawn(move || c2.embed_text("where is invoice", "query", &tok2));
    assert!(until(
        || conn.write_gate_state().urgent == 1,
        Duration::from_secs(20)
    ));

    launcher.set_no_reply(|r| r.op == "embed_text");
    launcher.set_crash_when(|r| r.op == "embed_image" && r.nsfw.is_some());
    {
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }

    t.join().unwrap().unwrap();
    i1.join().unwrap().unwrap();
    let eq = q.join().unwrap().expect_err("query fails");
    step.join().unwrap();

    assert_eq!("Worker pipe closed.", eq.message());
    assert!(EmbeddingScheduler::is_crash(&eq));
    assert_eq!("worker-unavailable", sched.last_decision());
    assert_eq!(1, sched.queued());
    assert!(store.inner.lock().unwrap().failed.is_empty());
    assert_eq!(0, sched.attempts(&capture_id));
    sched.stop();
    sup.dispose();
}

#[test]
fn an_embedder_still_loading_after_hello_is_waited_for_without_counting_attempts() {
    let _why = br_testwhy::why!("f3d6acb: Model loading: embedder. replies burned transient failure attempts and failed jobs; scheduler must wait MODEL_LOADING_RETRY without counting attempts (agents.md 5)");
    let store = FakeStore::new();
    store.add_screen(new_screen_capture(vec![1, 2, 3]));
    let launcher = FakeWorker::new();
    let loading_left = Arc::new(AtomicI32::new(EmbeddingScheduler::MAX_TRANSIENT_ATTEMPTS + 3));
    let ll = loading_left.clone();
    launcher.set_handler(move |req, _| {
        if req.op == "embed_image" && ll.fetch_sub(1, Ordering::AcqRel) > 0 {
            Some((resp_err(req.id, "Model loading: embedder."), Vec::new()))
        } else {
            None
        }
    });
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );

    for _ in 0..(EmbeddingScheduler::MAX_TRANSIENT_ATTEMPTS + 3) {
        assert_eq!(
            EmbeddingScheduler::MODEL_LOADING_RETRY,
            sched.step(&CancelToken::none())
        );
        assert_eq!("model-loading", sched.last_decision());
        assert!(store.inner.lock().unwrap().failed.is_empty());
        assert_eq!(1, sched.queued());
    }
    sched.step(&CancelToken::none());
    assert_eq!(1, store.inner.lock().unwrap().vectors.len());
    assert!(store.inner.lock().unwrap().failed.is_empty());
    sched.stop();
    sup.dispose();
}

#[test]
fn model_loading_is_its_own_kind_of_worker_error() {
    let _why = br_testwhy::why!("f3d6acb: WorkerError::model_loading() must be classified separately from model_missing() and is_transient() so loading models wait cleanly");
    let loading = WorkerError::Reply("Model loading: embedder.".to_string());
    assert!(loading.model_loading());
    assert!(!loading.model_missing());
    assert!(!EmbeddingScheduler::is_transient(&loading));
    assert!(!WorkerError::Reply("Model not installed: ocr.".to_string()).model_loading());
    assert!(!WorkerError::Transport("Model loading".to_string()).model_loading());
}

#[test]
fn image_embedding_waits_on_battery_until_the_user_is_idle() {
    let _why = br_testwhy::why!("e402bbb: laptop battery mode defers heavy image embedding until IDLE_DRAIN_MS while allowing audio/text embedding to continue (agents.md 3.2)");
    assert!(Governance::defer_image_embedding(true, 0));
    assert!(Governance::defer_image_embedding(true, Governance::IDLE_DRAIN_MS - 1));
    assert!(!Governance::defer_image_embedding(true, Governance::IDLE_DRAIN_MS));
    assert!(!Governance::defer_image_embedding(false, 0));

    let store = FakeStore::new();
    let mut s = Settings::default();
    s.governance.pause_on_battery = false;
    let screen = store.add_screen(new_screen_capture(vec![1, 2, 3]));
    let audio = store.add_audio(new_audio_capture("hello world"));
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let idle = Arc::new(Mutex::new(0i64));
    let idle_cb = idle.clone();
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(move || s.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(move || {
            let idle_ms = *idle_cb.lock().unwrap();
            gov_in(5.0, Some(0.0), true, UserNotificationState::AcceptsNotifications, idle_ms)
        }),
        Arc::new(|| false),
        None,
    );
    sched.set_defer_images(true);
    sched.step(&CancelToken::none());
    {
        let g = store.inner.lock().unwrap();
        assert!(g.vectors.contains_key(&audio), "text jobs still run");
        assert!(!g.vectors.contains_key(&screen), "the screen waits");
    }
    sched.step(&CancelToken::none());
    assert_eq!("battery-image", sched.last_decision());
    assert_eq!(1, sched.queued());

    *idle.lock().unwrap() = Governance::IDLE_DRAIN_MS;
    sched.step(&CancelToken::none());
    assert!(store.inner.lock().unwrap().vectors.contains_key(&screen));
    sched.stop();
    sup.dispose();
}

#[test]
fn back_on_ac_the_held_screens_are_embedded() {
    let _why = br_testwhy::why!("e402bbb: returning to AC power clears defer_images so screens held during battery mode are embedded immediately (agents.md 3.2)");
    let store = FakeStore::new();
    let mut s = Settings::default();
    s.governance.pause_on_battery = false;
    let screen = store.add_screen(new_screen_capture(vec![1, 2, 3]));
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(move || s.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(|| gov_in(5.0, Some(0.0), false, UserNotificationState::AcceptsNotifications, 0)),
        Arc::new(|| false),
        None,
    );
    sched.set_defer_images(true);
    sched.step(&CancelToken::none());
    assert!(!store.inner.lock().unwrap().vectors.contains_key(&screen));
    sched.set_defer_images(false);
    sched.step(&CancelToken::none());
    assert!(store.inner.lock().unwrap().vectors.contains_key(&screen));
    sched.stop();
    sup.dispose();
}

#[test]
fn nsfw_drop_logs_scores_without_content() {
    let _why = br_testwhy::why!("PRIVACY / P5 (ac2aadc): nsfw_drop_line logs level, precision, threshold, and head/filter scores without leaking capture IDs, app names, or window titles (agents.md 3.2)");
    use br_agent::scheduling::embedding_scheduler::nsfw_drop_line;
    use br_contracts::NsfwScores;

    let mut s = Settings::default();
    s.privacy.nsfw_threshold = 0.8;

    let by_head = nsfw_drop_line(
        Some(&NsfwScores {
            head_yes: Some(0.91234),
            head_border: Some(0.15),
            filter_nsfw: None,
            filter_border: None,
        }),
        None,
        &s,
    );
    assert_eq!(
        "nsfw drop (level strongest, precision auto, threshold 0.80): head yes 0.912, head border 0.150, filter nsfw not run, filter border not run",
        by_head
    );

    let by_filter = nsfw_drop_line(
        Some(&NsfwScores {
            head_yes: Some(0.1),
            head_border: Some(0.45),
            filter_nsfw: Some(0.88),
            filter_border: Some(0.22),
        }),
        None,
        &s,
    );
    assert!(by_filter.contains("head yes 0.100"), "{by_filter}");
    assert!(by_filter.contains("filter nsfw 0.880"), "{by_filter}");

    let old_worker = nsfw_drop_line(None, None, &s);
    assert!(old_worker.contains("head yes not run"), "{old_worker}");
    assert!(old_worker.contains("filter nsfw not run"), "{old_worker}");
    for line in [&by_head, &by_filter, &old_worker] {
        assert!(!line.contains("s1") && !line.contains("app") && !line.contains("title"));
    }
}

#[test]
fn nsfw_drop_line_names_the_level_that_applied() {
    let _why = br_testwhy::why!("Optiplex 2026-12-24, 0.8.0 Lite: the log said level strongest while the filter ran as balanced (no image model); the line takes the level the worker reports");
    use br_agent::scheduling::embedding_scheduler::nsfw_drop_line;
    let mut s = Settings::default();
    s.privacy.nsfw_level = "strongest".to_string();
    assert!(nsfw_drop_line(None, Some("balanced"), &s).contains("(level balanced,"));
    assert!(nsfw_drop_line(None, None, &s).contains("(level strongest,"));
}

#[test]
fn fresh_takes_refresh_the_behind_flag_while_the_queue_never_empties() {
    let _why = br_testwhy::why!("b260773: is_behind stayed stale while the scheduler queue never emptied; fresh takes must update is_behind and backlog take counters");
    let store = FakeStore::new();
    for i in 0..EmbeddingScheduler::TAKE_BATCH {
        store.add_screen(new_screen_capture(vec![1, 2, i as u8]));
    }
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(busy_inputs),
        Arc::new(|| false),
        None,
    );

    sched.step(&CancelToken::none());
    assert!(sched.is_behind(), "a full batch from the store means behind");

    store.add_fresh_screen(new_screen_capture(vec![7, 7, 7]));
    sched.signal_fresh();
    sched.step(&CancelToken::none());
    assert!(!sched.is_behind(), "one new capture clears the flag although the queue still holds work");

    sched.clear();
    store.add_screen(new_screen_capture(vec![5, 5, 5]));
    sched.step(&CancelToken::none());
    assert!(!sched.is_behind());
    for i in 0..EmbeddingScheduler::TAKE_BATCH {
        store.add_fresh_screen(new_screen_capture(vec![8, 8, i as u8]));
    }
    sched.signal_fresh();
    sched.step(&CancelToken::none());
    assert!(sched.is_behind(), "a full batch of new captures sets the flag without the queue emptying");
    let c = sched.backlog_counts();
    assert!(c.takes >= 3, "every take is counted for the backlog log line: {c:?}");
    assert!(c.takes_behind >= 2 && c.takes_behind < c.takes, "{c:?}");
    sched.stop();
    sup.dispose();
}

#[test]
fn fresh_signal_pulls_new_capture_ahead_of_queued_backlog() {
    let _why = br_testwhy::why!("P0 (eb85be0): signal_fresh() pulls newly captured screens to the front of the queue ahead of older backlog without duplicating queued IDs (agents.md 3.2)");
    let store = FakeStore::new();
    let settings = Settings::default();
    for i in 0..(EmbeddingScheduler::TAKE_BATCH + 4) {
        store.add_screen(new_screen_capture(vec![1, 2, i as u8]));
    }
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let load = Arc::new(Mutex::new(busy_inputs()));
    let l_cb = load.clone();
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(move || settings.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(move || *l_cb.lock().unwrap()),
        Arc::new(|| false),
        None,
    );

    sched.step(&CancelToken::none());
    assert_eq!(EmbeddingScheduler::TAKE_BATCH, sched.queued());
    assert!(sched.queued_jobs_for_test().iter().all(|j| !j.fresh));

    sched.signal();
    sched.step(&CancelToken::none());
    assert_eq!(EmbeddingScheduler::TAKE_BATCH, sched.queued());

    let fresh = store.add_fresh_screen(new_screen_capture(vec![9, 9, 9]));
    sched.signal_fresh();
    sched.step(&CancelToken::none());
    let queued = sched.queued_jobs_for_test();
    assert_eq!(fresh, queued[0].id, "the new capture is next");
    assert!(queued[0].fresh);
    assert_eq!(EmbeddingScheduler::TAKE_BATCH + 5, queued.len());
    assert_eq!(
        queued.len(),
        queued.iter().map(|j| j.id.as_str()).collect::<HashSet<_>>().len(),
        "no job queued twice"
    );

    *load.lock().unwrap() = idle_inputs();
    sched.step(&CancelToken::none());
    assert!(store.inner.lock().unwrap().vectors.contains_key(&fresh));
    sched.stop();
    sup.dispose();
}

#[test]
fn screens_are_embedded_by_their_text_when_the_worker_has_no_image_models() {
    let _why = br_testwhy::why!("PRIVACY / e402bbb: when worker hello sets image_embedding = Some(false), screens still run nsfw_check and embed via OCR text without calling embed_image (agents.md 3.2)");
    let store = FakeStore::new();
    let settings = Settings::default();
    let mut with_text = new_screen_capture(vec![1, 2, 3]);
    with_text.text = Some("invoice 42".to_string());
    let with_text = store.add_fresh_screen(with_text);
    let launcher = FakeWorker::new();
    launcher.set_handler(|req, _| {
        if req.op != "hello" {
            return None;
        }
        let mut r = resp_ok(req.id);
        let mut h = default_hello("r1", 4, "CPU");
        h.image_embedding = Some(false);
        r.hello = Some(h);
        Some((r, Vec::new()))
    });
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(move || settings.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(|| gov_in(5.0, Some(0.0), false, UserNotificationState::AcceptsNotifications, 0)),
        Arc::new(|| false),
        None,
    );
    sched.step(&CancelToken::none());
    let g = store.inner.lock().unwrap();
    assert!(g.dropped.is_empty());
    assert_eq!(10.0, g.vectors[&with_text][0], "text vector (the fake encodes its length)");
    assert_eq!(1, launcher.seen_count("nsfw_check", None));
    assert_eq!(0, launcher.seen_count("embed_image", None));
    drop(g);
    sched.stop();
    sup.dispose();
}

#[test]
fn fresh_job_uses_keyframe_lane_and_stale_uses_backlog() {
    let _why = br_testwhy::why!("P2 (0470c06): EmbeddingScheduler::lane_for routes fresh captures to WorkerLane::Keyframe and older backlog jobs to WorkerLane::Backlog (agents.md 3.2)");
    let mut job = br_contracts::PendingJob {
        id: "s1".to_string(),
        kind: br_contracts::CaptureKind::Screen,
        image: Some(vec![1, 2, 3]),
        image_mime: Some("image/webp".to_string()),
        text: None,
        fresh: true,
        near_dup: false,
    };
    assert_eq!(WorkerLane::Keyframe, EmbeddingScheduler::lane_for(&job));
    job.fresh = false;
    assert_eq!(WorkerLane::Backlog, EmbeddingScheduler::lane_for(&job));
}

#[test]
fn scheduler_holds_stale_jobs_while_keyframe_waits() {
    let _why = br_testwhy::why!("P2 (0470c06): on a single-lane worker, scheduler yields (keyframe-first) for stale jobs while a live keyframe OCR is in flight (agents.md 3.2)");
    let store = FakeStore::new();
    let stale = store.add_screen(new_screen_capture(vec![1, 2, 3]));
    let running = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let r_cb = running.clone();
    let g_cb = gate.clone();
    let launcher = FakeWorker::new();
    launcher.set_handler(move |req, _| {
        if req.op == "ocr" {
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
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        client.clone(),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );

    let c0 = client.clone();
    let tok0 = ct.token();
    let ocr = thread::spawn(move || {
        let px = vec![0u8; 4 * 4 * 4];
        c0.ocr_in(&px, 4, 4, 16, false, WorkerLane::Keyframe, &tok0)
    });
    assert!(until(
        || running.load(Ordering::Acquire) >= 1,
        Duration::from_secs(10)
    ));
    assert!(client.keyframe_waiting());

    let wait = sched.step(&ct.token());
    assert_eq!(EmbeddingScheduler::KEYFRAME_FIRST_RETRY, wait);
    assert_eq!("keyframe-first", sched.last_decision());
    assert_eq!(1, sched.queued());
    assert!(!store.inner.lock().unwrap().vectors.contains_key(&stale));

    {
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }
    let _ = ocr.join().unwrap();
    assert!(!client.keyframe_waiting());

    sched.step(&ct.token());
    assert!(store.inner.lock().unwrap().vectors.contains_key(&stale));
    sched.stop();
    sup.dispose();
}

#[test]
fn queue_never_exceeds_max_queued() {
    let _why = br_testwhy::why!("N5 (9026e82): EmbeddingScheduler in-RAM queue must stay bounded by MAX_QUEUED under repeated signal_fresh() calls and transient failures (agents.md 3.2)");
    let store = FakeStore::new();
    for i in 0..500 {
        let mut cap = new_screen_capture(vec![1, 2, (i & 0xFF) as u8]);
        cap.text = Some(format!("capture {i}"));
        store.add_screen(cap);
    }
    let calls = AtomicUsize::new(0);
    let launcher = FakeWorker::new();
    launcher.set_handler(move |req, _| {
        if req.op == "embed_image" {
            let n = calls.fetch_add(1, Ordering::AcqRel);
            if n.is_multiple_of(2) {
                return Some((resp_err(req.id, "Device failed: transient"), Vec::new()));
            }
        }
        None
    });
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );
    for _ in 0..20 {
        sched.signal_fresh();
        sched.step(&CancelToken::none());
        assert!(
            sched.queued() <= EmbeddingScheduler::MAX_QUEUED + 1,
            "queued {} exceeded cap",
            sched.queued()
        );
    }
    sched.stop();
    sup.dispose();
}

#[test]
fn queued_bytes_counts_images_and_text() {
    let _why = br_testwhy::why!("N5 (9026e82): queued_bytes() sums pending image and text byte sizes for per-part memory breakdown logging and returns 0 after clear() (agents.md 3.2)");
    let store = FakeStore::new();
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher, PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );
    assert_eq!(0, sched.queued_bytes());
    sched.enqueue_for_test([br_contracts::PendingJob {
        id: "j1".to_string(),
        kind: br_contracts::CaptureKind::Screen,
        text: Some("hello".to_string()),
        image: Some(vec![0u8; 100]),
        image_mime: Some("image/webp".to_string()),
        fresh: true,
        near_dup: false,
    }]);
    assert_eq!(105, sched.queued_bytes());
    sched.clear();
    assert_eq!(0, sched.queued_bytes());
    sched.stop();
    sup.dispose();
}

#[test]
fn index_queue_rule_table_through_agent_status() {
    let _why = br_testwhy::why!("3c26c37: index_queue_status computes long-queue flag, waiting_new, and backlog from the documented count and rate thresholds (agents.md 3.2)");
    use br_agent::scheduling::index_queue_status as q;
    let rows: [(i64, Option<f64>, bool, bool); 10] = [
        (10, Some(0.5), false, true),
        (10, Some(1.0), false, false),
        (10, Some(1.5), true, true),
        (10, Some(2.01), true, false),
        (10, None, true, false),
        (10, None, false, false),
        (501, None, false, true),
        (500, None, false, false),
        (300, Some(1_800.0), true, true),
        (249, Some(1_800.0), true, false),
    ];
    for (waiting_new, rate, was, want) in rows {
        let (st, long) = q(waiting_new + 3, waiting_new, rate, was);
        let st = st.expect("status while captures wait");
        assert_eq!(want, long, "{waiting_new} {rate:?} {was}");
        assert_eq!(want, st.long);
        assert_eq!(waiting_new, st.waiting_new);
        assert_eq!(3, st.backlog);
    }
    assert_eq!((None, false), q(40, 0, Some(10.0), true));
}

#[test]
fn long_index_queue_banner_turns_on_and_off_with_hysteresis() {
    let _why = br_testwhy::why!("3c26c37: long-index-queue banner uses hysteresis thresholds so it turns on above 500 or 10 min wait and clears below 250 and 5 min without flickering (agents.md 3.2)");
    use br_agent::scheduling::index_queue_status as q;
    let mut long = false;
    let mut step = |pending: i64, waiting_new: i64, rate: Option<f64>| {
        let (st, l) = q(pending, waiting_new, rate, long);
        long = l;
        st.map(|s| (s.long, s.wait_secs))
    };
    assert_eq!(Some((false, Some(240))), step(200, 200, Some(50.0)));
    assert_eq!(Some((true, Some(720))), step(600, 600, Some(50.0)));
    assert_eq!(Some((true, Some(480))), step(400, 400, Some(50.0)));
    assert_eq!(Some((true, Some(312))), step(260, 260, Some(50.0)));
    assert_eq!(Some((false, Some(288))), step(240, 240, Some(50.0)));
    assert_eq!(Some((false, Some(480))), step(400, 400, Some(50.0)));
    assert_eq!(None, step(50, 0, Some(50.0)));
    assert_eq!(Some((true, None)), step(800, 800, None));
    assert_eq!(None, step(0, 0, None));
    assert_eq!(Some((false, Some(1))), step(1, 1, Some(60.0)));
}

#[test]
fn scheduler_rate_counts_finished_jobs_and_pauses_while_deferred() {
    let _why = br_testwhy::why!("3c26c37: jobs_per_min() tracks throughput of finished jobs and pauses its clock while deferred so idle periods do not dilute the rate (agents.md 3.2)");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let sched = EmbeddingScheduler::new(
        Arc::new(|| None),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );
    assert_eq!(None, sched.jobs_per_min());
    sched.record_jobs_done_at(0, 1);
    sched.record_jobs_done_at(10_000, 5);
    sched.record_jobs_done_at(30_000, 6);
    let first = sched.jobs_per_min().expect("rate after one window");
    assert!((first - 24.0).abs() < 1e-9, "{first}");
    sched.record_jobs_done_at(40_000, 3);
    sched.step(&CancelToken::none());
    assert_eq!("no-store", sched.last_decision());
    sched.record_jobs_done_at(100_000, 1);
    sched.record_jobs_done_at(130_000, 12);
    let second = sched.jobs_per_min().unwrap();
    assert!(second > first, "idle time diluted the rate: {second}");
    sup.dispose();
}

#[test]
fn near_duplicates_skip_the_image_model_while_the_queue_is_behind() {
    let _why = br_testwhy::why!("PRIVACY / de2aed1: while indexing is behind, near-duplicate screens skip embed_image while still running nsfw_check and text embedding (agents.md 3.2)");
    let store = FakeStore::new();
    let settings = Settings::default();
    let mut ids = Vec::new();
    for i in 0..EmbeddingScheduler::TAKE_BATCH {
        let mut c = new_screen_capture(vec![1, 2, 3]);
        c.change = Some(3.0);
        c.text = Some(format!("same page {i}"));
        ids.push(store.add_fresh_screen(c));
    }
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let st_cb = store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(move || settings.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(|| gov_in(5.0, Some(0.0), false, UserNotificationState::AcceptsNotifications, 0)),
        Arc::new(|| false),
        None,
    );
    sched.step(&CancelToken::none());
    let g = store.inner.lock().unwrap();
    assert!(g.dropped.is_empty());
    assert!(ids.iter().any(|id| g.vectors.contains_key(id)), "text vectors keep them searchable");
    assert_eq!(0, launcher.seen_count("embed_image", None), "no image embedding for near-duplicates");
    assert!(launcher.seen_count("nsfw_check", None) > 0, "the NSFW check still runs");
    drop(g);
    sched.stop();
    sup.dispose();
}

#[test]
fn scheduler_embeds_stale_jobs_beside_a_screen_read_when_the_worker_has_lanes() {
    let _why = br_testwhy::why!("c1ddc43: when the worker advertises parallel lanes (lanes >= 2), scheduler dispatches stale embedding jobs alongside an active screen OCR read (agents.md 3.2)");
    let store = FakeStore::new();
    let stale = store.add_screen(new_screen_capture(vec![1, 2, 3]));
    let running = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let r_cb = running.clone();
    let g_cb = gate.clone();
    let launcher = FakeWorker::new();
    launcher.set_handler(move |req, _| {
        if req.op == "hello" {
            let mut r = resp_ok(req.id);
            let mut h = default_hello("r1", 4, "CPU");
            h.lanes = Some(3);
            r.hello = Some(h);
            return Some((r, Vec::new()));
        }
        if req.op == "ocr" {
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
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    assert!(client.parallel_lanes());
    let st_cb = store.clone();
    let sched = Arc::new(EmbeddingScheduler::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        client.clone(),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    ));

    let c0 = client.clone();
    let tok0 = ct.token();
    let ocr = thread::spawn(move || {
        let px = vec![0u8; 4 * 4 * 4];
        c0.ocr_in(&px, 4, 4, 16, false, WorkerLane::Keyframe, &tok0)
    });
    assert!(until(
        || running.load(Ordering::Acquire) >= 1,
        Duration::from_secs(10)
    ));
    assert!(client.keyframe_waiting());

    let s1 = sched.clone();
    let tok1 = ct.token();
    let step = thread::spawn(move || s1.step(&tok1));
    let conn = sup.connection().expect("worker connection");
    assert!(until(|| conn.pending() == 2, Duration::from_secs(10)), "no embed sent beside the screen read");
    {
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }
    let _ = ocr.join().unwrap();
    let _ = step.join().unwrap();
    assert_ne!("keyframe-first", sched.last_decision());
    assert!(store.inner.lock().unwrap().vectors.contains_key(&stale));
    sched.stop();
    sup.dispose();
}

#[test]
fn transcription_does_not_wait_for_screen_reads_when_the_worker_has_an_audio_lane() {
    let _why = br_testwhy::why!("f5cd197: when the worker advertises 3 lanes including an audio lane, Whisper transcription dispatches concurrently alongside an active screen OCR read (agents.md 3.2)");
    let running = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let r_cb = running.clone();
    let g_cb = gate.clone();
    let launcher = FakeWorker::new();
    launcher.set_handler(move |req, _| {
        if req.op == "hello" {
            let mut r = resp_ok(req.id);
            let mut h = default_hello("r1", 4, "CPU");
            h.lanes = Some(3);
            r.hello = Some(h);
            return Some((r, Vec::new()));
        }
        if req.op == "ocr" {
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
    let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let ct = cancel_after(Duration::from_secs(30));
    client.prewarm(&ct.token()).unwrap();
    assert_eq!(3, client.worker_lanes());

    let c0 = client.clone();
    let tok0 = ct.token();
    let ocr = thread::spawn(move || {
        let px = vec![0u8; 4 * 4 * 4];
        c0.ocr_in(&px, 4, 4, 16, false, WorkerLane::Keyframe, &tok0)
    });
    assert!(until(
        || running.load(Ordering::Acquire) >= 1,
        Duration::from_secs(10)
    ));
    let c1 = client.clone();
    let tok1 = ct.token();
    let audio = thread::spawn(move || c1.transcribe(&vec![0.0; 1600], "mic", "auto", &tok1));
    let conn = sup.connection().expect("worker connection");
    assert!(
        until(|| conn.pending() == 2, Duration::from_secs(5)),
        "transcribe was held behind the screen read"
    );
    {
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }
    let _ = ocr.join().unwrap();
    let _ = audio.join().unwrap();
    sup.dispose();
}

struct FlakyStore {
    real: Arc<br_core::EncryptedStore>,
    code: i32,
    left: AtomicI32,
}

impl FlakyStore {
    fn new(real: &Arc<br_core::EncryptedStore>, code: i32, times: i32) -> Arc<Self> {
        Arc::new(Self {
            real: real.clone(),
            code,
            left: AtomicI32::new(times),
        })
    }

    fn fault(&self) -> Result<(), StoreError> {
        if self.left.fetch_sub(1, Ordering::AcqRel) > 0 {
            return Err(StoreError::Sqlite(br_core::SqliteError::Sqlite {
                code: self.code,
                extended_code: self.code,
                message: "injected".to_string(),
            }));
        }
        Ok(())
    }
}

impl EmbeddingStore for FlakyStore {
    fn store_identity(&self) -> usize {
        self.real.store_identity()
    }

    fn ensure_embedding_space(&self, info: &EmbeddingInfo) -> Result<(), String> {
        EmbeddingStore::ensure_embedding_space(&*self.real, info)
    }

    fn take_pending_embeddings(&self, max: usize) -> Result<Vec<br_contracts::PendingJob>, String> {
        EmbeddingStore::take_pending_embeddings(&*self.real, max)
    }

    fn set_embedding(
        &self,
        id: &str,
        vector: &[f32],
        space: &EmbeddingInfo,
    ) -> Result<(), StoreError> {
        self.fault()?;
        self.real.set_embedding(id, vector, space)
    }

    fn fail_embedding(&self, id: &str, reason: &str) -> Result<(), String> {
        EmbeddingStore::fail_embedding(&*self.real, id, reason)
    }

    fn settle_without_vector(&self, id: &str) -> Result<(), StoreError> {
        self.fault()?;
        self.real.settle_without_vector(id)
    }

    fn drop_capture(&self, id: &str, reason: &str) -> Result<(), StoreError> {
        self.fault()?;
        self.real.drop_capture(id, reason)
    }

    fn settle_given_up(&self, id: &str) -> Result<(), StoreError> {
        self.fault()?;
        self.real.settle_given_up(id)
    }

    fn set_aside_unchecked(&self, id: &str, reason: &str) -> Result<(), StoreError> {
        self.fault()?;
        self.real.set_aside_unchecked(id, reason)
    }

    fn requeue_set_aside(
        &self,
        before: Option<(i64, i64)>,
        max: usize,
    ) -> Result<Vec<br_core::store::encrypted_store::SetAsideRow>, StoreError> {
        self.real.requeue_set_aside(before, max)
    }
}

const BUSY: i32 = 5;
const FULL: i32 = 13;
const CONSTRAINT: i32 = 19;

fn flaky_sched(
    store: Arc<dyn EmbeddingStore>,
    settings: Settings,
) -> (Arc<EmbeddingScheduler>, Arc<WorkerSupervisor>) {
    let sup = WorkerSupervisor::new(FakeWorker::new(), PathBuf::from("x"), || 120);
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(store.clone())),
        Arc::new(move || settings.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );
    (sched, sup)
}

fn unkept(rs: &RealStore, first: u8, title: &str, secs_ago: i64) -> String {
    let mut c = new_screen_capture(vec![first, 2, 3]);
    c.ts = chrono::Utc::now() - chrono::Duration::seconds(secs_ago);
    c.title = title.to_string();
    c.keep_keyframe = false;
    rs.store.add_screen_capture(&c).expect("add")
}

fn found(rs: &RealStore, q: &str) -> usize {
    let r = rs
        .store
        .search(
            &br_contracts::SearchRequest {
                q: q.to_string(),
                limit: Some(10),
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: None,
                mode: br_contracts::SearchMode::Text,
                site: None,
            },
            &[],
            50,
            1 << 20,
        )
        .expect("search");
    r.results.len()
}

#[test]
fn a_locked_store_keeps_the_capture_and_its_image_until_the_vector_is_saved() {
    let _why = br_testwhy::why!("fix070-embed: one 'database is locked' while saving a vector marked the capture failed and deleted its image; a temporary store error keeps the job, lease and image and tries again");
    let rs = RealStore::new("flaky-lock");
    unkept(&rs, 1, "lockedcase", 60);
    let (sched, sup) = flaky_sched(rs.store.clone(), Settings::default());
    let other = rs.raw_store_db();
    rs.store
        .ensure_embedding_space(&EmbeddingInfo {
            model_id: "fake-model".to_string(),
            revision: "r1".to_string(),
            dim: 4,
            text_revision: None,
            text_only: false,
        })
        .expect("space");
    other.exec_batch("BEGIN IMMEDIATE").expect("lock");
    let unlock = thread::spawn(move || {
        thread::sleep(Duration::from_secs(9));
        other.exec_batch("ROLLBACK").expect("unlock");
    });
    let wait = sched.step(&CancelToken::none());
    unlock.join().unwrap();
    assert_eq!(
        (1, 1),
        (rs.pending(), rs.store.keyframe_count_for_test().unwrap()),
        "waiting captures, images"
    );
    assert_eq!("store-error", sched.last_decision());
    assert_eq!(EmbeddingScheduler::STORE_RETRY, wait);

    rs.store.set_embedding_lease_timeout(Duration::ZERO);
    sched.step(&CancelToken::none());
    assert_eq!(0, rs.pending());
    assert_eq!(1, sched.processed());
    assert_eq!(1, found(&rs, "lockedcase"));
    assert_eq!(0, rs.store.keyframe_count_for_test().unwrap());
    sched.stop();
    sup.dispose();
}

#[test]
fn a_store_that_fails_for_a_while_loses_nothing_and_backs_off() {
    let _why = br_testwhy::why!("fix070-embed: a full disk during embedding failed every capture it met and deleted the images; the waits grow to a limit and every capture is saved once the store works again");
    let rs = RealStore::new("flaky-long");
    for i in 0..3 {
        unkept(&rs, 1, &format!("longcase{i}"), 60 + i);
    }
    rs.store.set_embedding_lease_timeout(Duration::ZERO);
    let store = FlakyStore::new(&rs.store, FULL, 9);
    let (sched, sup) = flaky_sched(store.clone(), Settings::default());
    let waits: Vec<u64> = (0..9)
        .map(|_| {
            let w = sched.step(&CancelToken::none()).as_secs();
            assert_eq!("store-error", sched.last_decision());
            w
        })
        .collect();
    assert_eq!(vec![5, 10, 20, 40, 60, 60, 60, 60, 60], waits);
    assert_eq!(3, rs.pending());
    assert_eq!(3, rs.store.keyframe_count_for_test().unwrap());
    for _ in 0..3 {
        sched.step(&CancelToken::none());
    }
    assert_eq!(0, rs.pending());
    for i in 0..3 {
        assert_eq!(1, found(&rs, &format!("longcase{i}")));
    }
    assert_eq!(0, rs.store.keyframe_count_for_test().unwrap());
    sched.stop();
    sup.dispose();
}

#[test]
fn captures_behind_a_failed_save_are_embedded_first() {
    let _why = br_testwhy::why!("fix070-embed: a capture the store refused for the moment must not hold up the ones behind it; it waits out its lease in the store while the rest goes on");
    let rs = RealStore::new("flaky-behind");
    unkept(&rs, 1, "refusedcase", 10);
    unkept(&rs, 1, "behindcase", 60);
    let store = FlakyStore::new(&rs.store, BUSY, 1);
    let (sched, sup) = flaky_sched(store, Settings::default());
    sched.step(&CancelToken::none());
    assert_eq!("store-error", sched.last_decision());
    sched.step(&CancelToken::none());
    assert_eq!(1, found(&rs, "behindcase"));
    assert_eq!(0, found(&rs, "refusedcase"));
    assert_eq!(1, rs.pending());
    rs.store.set_embedding_lease_timeout(Duration::ZERO);
    sched.step(&CancelToken::none());
    assert_eq!(1, found(&rs, "refusedcase"));
    sched.stop();
    sup.dispose();
}

#[test]
fn a_store_error_about_the_capture_itself_still_settles_it() {
    let _why = br_testwhy::why!("fix070-embed: only temporary store errors are tried again; a row the store refuses for its data is settled as failed and its unkept image goes");
    let rs = RealStore::new("flaky-bad");
    unkept(&rs, 1, "badcase", 60);
    let store = FlakyStore::new(&rs.store, CONSTRAINT, 1);
    let (sched, sup) = flaky_sched(store, Settings::default());
    sched.step(&CancelToken::none());
    assert_eq!(0, rs.pending());
    assert_eq!(0, sched.processed());
    assert_eq!(0, rs.store.keyframe_count_for_test().unwrap());
    sched.stop();
    sup.dispose();
}

#[test]
fn a_filtered_capture_is_dropped_once_the_store_accepts_it() {
    let _why = br_testwhy::why!("PRIVACY: fix070-embed: a store error while dropping a filtered capture was ignored and counted as dropped; the job stays, the filter sees it again and it goes");
    let _one = MODEL_SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    let rs = RealStore::new("flaky-nsfw");
    unkept(&rs, 0xEE, "filteredcase", 60);
    rs.store.set_embedding_lease_timeout(Duration::ZERO);
    let store = FlakyStore::new(&rs.store, CONSTRAINT, 1);
    let (sched, sup) = flaky_sched(store, Settings::default());
    gate_signals::set_wanted(gate_signals::WANT_MODEL);
    let flagged = || {
        gate_signals::drain()
            .iter()
            .filter(|s| matches!(s, gate_signals::Signal::ModelFlagged { .. }))
            .count()
    };
    sched.step(&CancelToken::none());
    assert_eq!("store-error", sched.last_decision());
    assert_eq!(0, flagged(), "rules hear of it once, after the drop");
    assert_eq!(0, sched.dropped());
    assert_eq!(1, rs.pending());
    sched.step(&CancelToken::none());
    assert_eq!(1, flagged());
    gate_signals::set_wanted(0);
    assert_eq!(1, sched.dropped());
    assert_eq!(0, rs.pending());
    assert_eq!(0, rs.store.keyframe_count_for_test().unwrap());
    sched.stop();
    sup.dispose();
}

#[test]
fn lite_keeps_captures_through_a_locked_store() {
    let _why = br_testwhy::why!("fix070-embed: Lite saves OCR text vectors and settles blank screens through the same store writes; both must survive a temporary store error");
    let mut settings = Settings::default();
    settings.inference.edition = "lite".to_string();
    let settings = br_contracts::edition::effective_settings(&settings, 26100);
    let rs = RealStore::new("flaky-lite");
    let mut c = new_screen_capture(vec![1, 2, 3]);
    c.title = "litecase".to_string();
    c.text = Some("invoice 42".to_string());
    rs.store.add_screen_capture(&c).unwrap();
    let mut blank = new_screen_capture(vec![1, 2, 3]);
    blank.title = "liteblank".to_string();
    rs.store.add_screen_capture(&blank).unwrap();
    rs.store.set_embedding_lease_timeout(Duration::ZERO);
    let store = FlakyStore::new(&rs.store, BUSY, 2);
    let (sched, sup) = flaky_sched(store, settings);
    for _ in 0..2 {
        sched.step(&CancelToken::none());
        assert_eq!("store-error", sched.last_decision());
        assert_eq!(2, rs.pending());
    }
    sched.step(&CancelToken::none());
    sched.step(&CancelToken::none());
    assert_eq!(0, rs.pending());
    assert_eq!(1, found(&rs, "invoice"));
    assert_eq!(1, found(&rs, "liteblank"));
    sched.stop();
    sup.dispose();
}

#[test]
fn replay_frames_are_stored_after_a_short_lock() {
    let _why = br_testwhy::why!("fix070-embed: a locked store dropped the search frames of a saved replay; a temporary error is tried again a few times per replay");
    let rs = RealStore::new("flaky-replay");
    let other = rs.raw_store_db();
    other.exec_batch("BEGIN IMMEDIATE").expect("lock");
    let unlock = thread::spawn(move || {
        thread::sleep(Duration::from_secs(9));
        other.exec_batch("ROLLBACK").expect("unlock");
    });
    let f = br_contracts::NewReplayFrame {
        replay_id: "r1".to_string(),
        offset_ms: 0,
        ts: chrono::Utc::now(),
        app: "app".to_string(),
        title: "t".to_string(),
        site: String::new(),
        monitor: 0,
        width: 10,
        height: 10,
        image: vec![1, 2, 3],
        image_mime: "image/webp".to_string(),
        captured_at: None,
    };
    let mut retries = 3;
    let res = br_agent::host::AgentHost::add_replay_frame_retrying(&rs.store, &f, &mut retries);
    unlock.join().unwrap();
    assert!(res.is_ok(), "{res:?}");
    assert!(retries < 3);
    assert_eq!(1, rs.pending());
}

fn crashing_sched(
    rs: &RealStore,
    settings: Settings,
    crash: impl Fn(&WorkerRequest) -> bool + Send + Sync + 'static,
) -> (Arc<EmbeddingScheduler>, Arc<WorkerSupervisor>, Arc<FakeWorker>) {
    let launcher = FakeWorker::new();
    launcher.set_crash_when(crash);
    let sup = WorkerSupervisor::with_options(
        launcher.clone(),
        PathBuf::from("x"),
        || 120,
        SupervisorOptions {
            backoff_base_ms: 5,
            ..Default::default()
        },
    );
    let store = rs.store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(store.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(move || settings.clone()),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );
    (sched, sup, launcher)
}

fn step_until(sched: &EmbeddingScheduler, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() && Instant::now() < deadline {
        sched.step(&CancelToken::none());
        thread::sleep(Duration::from_millis(20));
    }
    assert!(done(), "last decision {}", sched.last_decision());
}

#[test]
fn a_capture_that_crashes_the_image_model_stays_searchable_by_its_text() {
    let _why = br_testwhy::why!("sweep21 F1: a capture given up after crashes or errors vanished from timeline and search for good; once the sensitive-image check alone passes it, it is settled without a vector");
    let _one = MODEL_SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    let rs = RealStore::new("giveup-visible");
    let mut c = new_screen_capture(vec![1, 2, 3]);
    c.title = "crashcase".to_string();
    c.keep_keyframe = true;
    rs.store.add_screen_capture(&c).expect("add");
    unkept(&rs, 0xEE, "filteredcase", 60);
    let (sched, sup, launcher) =
        crashing_sched(&rs, Settings::default(), |r| r.op == "embed_image");
    step_until(&sched, || rs.pending() == 0);
    assert_eq!(1, found(&rs, "crashcase"));
    assert_eq!(0, found(&rs, "filteredcase"), "the check still drops a filtered image");
    assert_eq!(1, rs.store.stats().unwrap().rows, "rows");
    assert_eq!(1, sched.dropped());
    let starts = launcher.starts();
    assert_eq!(0, rs.store.queue_vectorless_screens().unwrap(), "no new crash round at the next start");
    for _ in 0..5 {
        sched.step(&CancelToken::none());
    }
    assert_eq!(starts, launcher.starts());
    sched.stop();
    sup.dispose();
}

#[test]
fn with_the_filter_off_a_given_up_capture_is_settled_without_a_check() {
    let _why = br_testwhy::why!("sweep21 F1: with the sensitive-image filter off a given-up capture needs no check to stay visible");
    let rs = RealStore::new("giveup-nofilter");
    unkept(&rs, 1, "nofiltercase", 60);
    let mut s = Settings::default();
    s.privacy.nsfw_filter = false;
    let (sched, sup, launcher) =
        crashing_sched(&rs, s, |r| r.op == "embed_image" || r.op == "nsfw_check");
    step_until(&sched, || rs.pending() == 0);
    assert_eq!(1, found(&rs, "nofiltercase"));
    assert_eq!(0, rs.store.keyframe_count_for_test().unwrap(), "unkept image");
    assert_eq!(EmbeddingScheduler::MAX_CRASH_ATTEMPTS as usize, launcher.starts());
    sched.stop();
    sup.dispose();
}

#[test]
fn an_unchecked_capture_stays_hidden_and_comes_back_once_the_worker_works() {
    let _why = br_testwhy::why!("PRIVACY: sweep21 F1: a capture whose sensitive-image check never finished must stay hidden, keep its image, cost no endless crashes, and come back after the worker works again");
    let _one = MODEL_SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    let rs = RealStore::new("giveup-hidden");
    unkept(&rs, 1, "hiddencase", 60);
    unkept(&rs, 0xEE, "filteredcase", 90);
    unkept(&rs, 1, "secondcase", 120);
    let broken = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let b = broken.clone();
    let (sched, sup, launcher) = crashing_sched(&rs, Settings::default(), move |r| {
        b.load(Ordering::Acquire) && (r.op == "embed_image" || r.op == "nsfw_check")
    });
    let quiet = |sched: &EmbeddingScheduler| {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut n = 0;
        while n < 4 && Instant::now() < deadline {
            sched.step(&CancelToken::none());
            n = if sched.last_decision() == "empty" { n + 1 } else { 0 };
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(4, n, "last decision {}", sched.last_decision());
    };
    quiet(&sched);
    assert_eq!(0, rs.pending());
    for q in ["hiddencase", "filteredcase", "secondcase"] {
        assert_eq!(0, found(&rs, q), "{q} was not checked");
    }
    assert_eq!(3, rs.store.keyframe_count_for_test().unwrap());
    let starts = launcher.starts();
    assert!(starts <= 3 * 4 + 2, "{starts} worker starts");
    for _ in 0..10 {
        sched.step(&CancelToken::none());
    }
    assert_eq!(starts, launcher.starts(), "no retry before its time");
    sched.aside_due_now();
    quiet(&sched);
    assert!(launcher.starts() - starts <= 2, "one capture is tried, not all");

    broken.store(false, Ordering::Release);
    sched.aside_due_now();
    quiet(&sched);
    assert_eq!(0, found(&rs, "filteredcase"));
    let back = found(&rs, "hiddencase") + found(&rs, "secondcase");
    assert!(back >= 1, "{back}");
    sched.aside_due_now();
    quiet(&sched);
    assert_eq!((1, 1), (found(&rs, "hiddencase"), found(&rs, "secondcase")));
    assert_eq!(2, rs.store.stats().unwrap().rows, "the filtered one is gone");
    assert_eq!(0, rs.store.keyframe_count_for_test().unwrap());
    sched.stop();
    sup.dispose();
}

#[test]
fn captures_given_up_by_an_older_version_come_back_through_the_filter() {
    let _why = br_testwhy::why!("PRIVACY: sweep21 F1: captures an older version gave up (state 2) come back after the update, each through the sensitive-image check, and without new-capture signals");
    let _one = MODEL_SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    let rs = RealStore::new("giveup-old");
    for i in 0..9u8 {
        let mut c = new_screen_capture(vec![if i == 4 { 0xEE } else { 1 }, 2, i]);
        c.title = format!("oldcase{i}");
        c.keep_keyframe = true;
        let id = rs.store.add_screen_capture(&c).expect("add");
        rs.store.fail_embedding(&id, "worker crashed").expect("fail");
    }
    assert_eq!(0, rs.pending());
    let (sched, sup) = flaky_sched(rs.store.clone(), Settings::default());
    step_until(&sched, || rs.store.stats().unwrap().rows == 8);
    unkept(&rs, 1, "newcase", 60);
    step_until(&sched, || rs.store.stats().unwrap().rows == 9);
    for i in 0..9 {
        assert_eq!(usize::from(i != 4), found(&rs, &format!("oldcase{i}")), "{i}");
    }
    assert_eq!(9, sched.processed());
    sched.stop();
    sup.dispose();
}

#[test]
fn a_model_switch_during_a_worker_run_leaves_old_text_vectors_stale() {
    let _why = br_testwhy::why!("sweep21 F2: after a switch from BetterRecall Embedding to SigLIP inside one worker run the old textRevision stayed, so old transcript vectors were relabelled as SigLIP and never embedded again");
    let rs = RealStore::new("s21f2-switch");
    let old = EmbeddingInfo {
        model_id: "gemma".to_string(),
        revision: "g1".to_string(),
        dim: 4,
        text_revision: Some("gtext".to_string()),
        text_only: false,
    };
    rs.store.ensure_embedding_space(&old).expect("space");
    for _ in 0..3 {
        let id = rs.store.add_audio_capture(&new_audio_capture("hello")).expect("add");
        rs.store.set_embedding(&id, &[1.0, 0.0, 0.0, 0.0], &old).expect("embed");
    }
    let launcher = FakeWorker::new();
    launcher.set_handler(move |req, _| {
        let mut r = resp_ok(req.id);
        match req.op.as_str() {
            "hello" => {
                let mut h = default_hello("gemma", 4, "CPU");
                h.model = "gemma".to_string();
                h.revision = "g1".to_string();
                h.text_revision = Some("gtext".to_string());
                r.hello = Some(h);
                Some((r, Vec::new()))
            }
            "embed_image" => {
                r.dim = Some(4);
                r.model = Some("siglip2".to_string());
                r.revision = Some("s1".to_string());
                r.device = Some("CPU".to_string());
                Some((r, BinaryFrame::floats_to_bytes(&[0.0, 1.0, 0.0, 0.0])))
            }
            _ => None,
        }
    });
    let sup = WorkerSupervisor::new(launcher, rs.dir.path().to_path_buf(), || 120);
    let store = rs.store.clone();
    let sched = EmbeddingScheduler::new(
        Arc::new(move || Some(store.clone() as Arc<dyn EmbeddingStore>)),
        Arc::new(Settings::default),
        Arc::new(WorkerClient::new(sup.clone())),
        Arc::new(idle_inputs),
        Arc::new(|| false),
        None,
    );
    rs.add(1);
    for _ in 0..3 {
        sched.step(&CancelToken::none());
    }
    assert_eq!("siglip2", sup.hello().unwrap().model);
    assert_eq!(0, rs.pending());
    assert_eq!(3, rs.store.count_stale_vectors().unwrap());
    sched.stop();
    sup.dispose();
}

#[test]
fn one_crash_on_an_old_capture_sends_the_other_old_ones_to_the_check() {
    let _why = br_testwhy::why!("r-embed2 S1: with a driver that crashes on every image each old capture cost a worker crash (31 captures: 34 starts); after the first crash the others only take the sensitive-image check until a vector is saved");
    let rs = RealStore::new("aside-storm");
    for i in 0..31u8 {
        let mut c = new_screen_capture(vec![1, 2, i]);
        c.title = format!("stormcase{i}");
        c.keep_keyframe = true;
        let id = rs.store.add_screen_capture(&c).expect("add");
        rs.store.fail_embedding(&id, "worker crashed").expect("fail");
    }
    let (sched, sup, launcher) = crashing_sched(&rs, Settings::default(), |r| r.op == "embed_image");
    step_until(&sched, || rs.store.stats().unwrap().rows == 31);
    assert!(launcher.starts() <= 3, "{} worker starts", launcher.starts());
    assert_eq!(1, found(&rs, "stormcase30"));
    sched.stop();
    sup.dispose();
}

#[test]
fn a_visible_screen_is_never_deleted_by_the_filter_d48() {
    let _why = br_testwhy::why!("PRIVACY: D-48: a visible screen that needed a vector again (Lite to Full, another model, none at start) went through the filter and was deleted without a word; it is embedded without it now, and a waiting screen is still checked");
    let _one = MODEL_SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    for case in ["lite to full", "other model", "no vector at start", "text only"] {
        let mut settings = Settings::default();
        settings.inference.edition = if case == "text only" { "lite" } else { "full" }.to_string();
        let rs = RealStore::new(&format!("d48-{}", case.replace(' ', "-")));
        let add = |title: &str| {
            let mut c = new_screen_capture(vec![0xEE, 2, 3]);
            c.title = title.to_string();
            c.text = Some(format!("{title} text"));
            rs.store.add_screen_capture(&c).unwrap()
        };
        let space = |model: &str, text_only: bool| EmbeddingInfo {
            model_id: model.to_string(),
            revision: "old".to_string(),
            dim: 4,
            text_revision: text_only.then(|| "old".to_string()),
            text_only,
        };
        let old = add("visiblecase");
        match case {
            "lite to full" => rs.store.set_embedding(&old, &[1.0, 0.0, 0.0, 0.0], &space("lite-model", true)).unwrap(),
            "other model" => rs.store.set_embedding(&old, &[1.0, 0.0, 0.0, 0.0], &space("old-model", false)).unwrap(),
            _ => rs.store.settle_without_vector(&old).unwrap(),
        }
        add("waitingcase");
        rs.store.set_embedding_lease_timeout(Duration::ZERO);
        if case == "lite to full" || case == "other model" {
            rs.store
                .ensure_embedding_space(&EmbeddingInfo {
                    model_id: "fake-model".to_string(),
                    revision: "r1".to_string(),
                    dim: 4,
                    text_revision: None,
                    text_only: false,
                })
                .unwrap();
            rs.store.queue_stale_vectors().unwrap();
        } else {
            rs.store.queue_vectorless_screens().unwrap();
        }
        assert_eq!(2, rs.pending(), "{case}: both have work");
        let (sched, sup) = flaky_sched(rs.store.clone(), settings);
        for _ in 0..4 {
            sched.step(&CancelToken::none());
            assert_eq!(1, found(&rs, "visiblecase"), "{case}: visible all the time");
            assert_eq!(0, found(&rs, "waitingcase"), "{case}: hidden all the time");
        }
        assert_eq!((1, 0), (sched.dropped(), rs.pending()), "{case}: only the waiting one is dropped");
        sched.stop();
        sup.dispose();
    }
}

#[test]
fn a_filter_turned_on_while_the_worker_has_a_screen_counts_for_it_d48() {
    let _why = br_testwhy::why!("PRIVACY: V1, review of 6f8a963b: one step kept the filter setting for all its screens, and visible screens are never checked again (D-48); the setting is read for each screen and again before it gets visible");
    let _one = MODEL_SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    for (edition, op) in [("full", "embed_image"), ("lite", "embed_text")] {
        let rs = RealStore::new(&format!("d48-late-{edition}"));
        for title in ["firstcase", "secondcase"] {
            let mut c = new_screen_capture(vec![0xEE, 2, 3]);
            c.title = title.to_string();
            c.text = Some(format!("{title} text"));
            rs.store.add_screen_capture(&c).unwrap();
        }
        let on = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (turn, read) = (on.clone(), on.clone());
        let launcher = FakeWorker::new();
        launcher.set_crash_when(move |r| {
            if r.op == op {
                turn.store(true, Ordering::Release);
            }
            false
        });
        let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
        let store = rs.store.clone();
        let sched = EmbeddingScheduler::new(
            Arc::new(move || Some(store.clone() as Arc<dyn EmbeddingStore>)),
            Arc::new(move || {
                let mut s = Settings::default();
                s.inference.edition = edition.to_string();
                s.privacy.nsfw_filter = read.load(Ordering::Acquire);
                s
            }),
            Arc::new(WorkerClient::new(sup.clone())),
            Arc::new(idle_inputs),
            Arc::new(|| false),
            None,
        );
        for _ in 0..4 {
            sched.step(&CancelToken::none());
        }
        assert!(on.load(Ordering::Acquire), "{edition}: turned on during the first screen");
        assert_eq!((0, 0), (found(&rs, "firstcase"), found(&rs, "secondcase")), "{edition}");
        assert_eq!((2, 0), (sched.dropped(), rs.pending()), "{edition}");
        sched.stop();
        sup.dispose();
    }
}

#[test]
fn a_stricter_threshold_or_strength_at_the_reply_checks_the_screen_again_d48() {
    let _why = br_testwhy::why!("PRIVACY: V1 and W1, reviews of 6f8a963b and 873e1430: a screen that passed the old threshold or strength would stay for good (D-48), so a stricter setting at the reply checks it once more");
    let _one = MODEL_SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    for (what, sent) in [("threshold", vec![0.8, 0.3]), ("strength", vec![0.8, 0.8])] {
        let rs = RealStore::new(&format!("d48-strict-{what}"));
        let mut c = new_screen_capture(vec![0xEE, 2, 3]);
        c.title = "latecase".to_string();
        rs.store.add_screen_capture(&c).unwrap();
        let strict = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (turn, log, read) = (strict.clone(), asked.clone(), strict.clone());
        let launcher = FakeWorker::new();
        launcher.set_handler(move |r, _| {
            if r.op != "embed_image" {
                return None;
            }
            log.lock().unwrap().push(r.nsfw.unwrap());
            (!turn.swap(true, Ordering::AcqRel)).then(|| common::default_worker_reply(r, &[1, 2, 3]))
        });
        let sup = WorkerSupervisor::new(launcher.clone(), PathBuf::from("x"), || 120);
        let store = rs.store.clone();
        let sched = EmbeddingScheduler::new(
            Arc::new(move || Some(store.clone() as Arc<dyn EmbeddingStore>)),
            Arc::new(move || {
                let on = read.load(Ordering::Acquire);
                let mut s = Settings::default();
                s.inference.edition = "full".to_string();
                s.privacy.nsfw_threshold = if on && what == "threshold" { 0.3 } else { 0.8 };
                s.privacy.nsfw_level = if on || what == "threshold" { "strongest" } else { "balanced" }.to_string();
                s
            }),
            Arc::new(WorkerClient::new(sup.clone())),
            Arc::new(idle_inputs),
            Arc::new(|| false),
            None,
        );
        for _ in 0..2 {
            sched.step(&CancelToken::none());
        }
        assert_eq!(sent, *asked.lock().unwrap(), "{what}: checked twice, the second time as set now");
        assert_eq!((0, 1, 0), (found(&rs, "latecase"), sched.dropped(), rs.pending()), "{what}");
        sched.stop();
        sup.dispose();
    }
}
