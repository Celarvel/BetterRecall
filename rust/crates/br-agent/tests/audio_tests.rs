// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Ported audio tests: AudioTimelineTests and audio/transcript/loopback/WASAPI cases from
//! Sweep3J, Sweep4P, Sweep4R, Sweep5P, and ReliabilitySweep2.

mod common;

use std::fs;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use br_agent::audio::{
    AudioGuardTimeline, AudioLossWindow, AudioReplayEncoder, AudioStore, AudioStoreError, AudioTimeline, CaptureStream, LoopbackHub,
    Pcm, PcmHandler, SpeechSegment, SpeechSegmenter, TimelineStep, TranscribeBackend, Transcriber,
    TranscriptSource, WasapiCapture, wave_format_pcm16,
};
use br_agent::capture::{CaptureService, OutputCapture};
use br_agent::guardrails::{
    AudioGate, AudioVerdict, BadgeResult, GuardDecision, GuardReason, GuardSnapshot,
    GuardrailService, WindowInfo,
};
use br_agent::host::{AgentHost, AgentOptions};
use br_agent::native::{WTS_SESSION_LOCK, qpc, tick_count64};
use br_agent::privacy::RedactionOptions;
use br_agent::worker::WorkerError;
use br_contracts::{
    CoreHostOptions, DataPaths, PrivacySettings, Settings, TranscribeResult,
};
use br_core::{AgentControl, CancelSource, CancelToken, CoreHost};
use chrono::{Duration as ChronoDuration, Utc};

use common::{FakeStore, TempDir, until};

const RATE: i32 = 48_000;
const PACKET: i32 = 480;
const PACKET_TIME: i64 = 100_000;

fn run_step(tl: &mut AudioTimeline, qpc: i64, silent: bool, frames: i32) -> TimelineStep {
    let s = tl.plan(qpc, frames, silent);
    tl.commit(s, qpc);
    s
}

#[test]
fn quiet_packets_inside_run_keep_the_clock() {
    let _why = br_testwhy::why!("documented: AudioTimeline keeps its sample clock continuous across brief quiet packets inside an active replay audio run (agents.md 3.2)");
    let mut tl = AudioTimeline::new(RATE);
    let t = 1_000_000_000i64;
    for i in 0..300i64 {
        run_step(&mut tl, t + i * PACKET_TIME, i % 3 == 1, PACKET);
    }
    assert_eq!(t + 300 * PACKET_TIME, tl.expected());
    assert_eq!(1, tl.runs());
}

#[test]
fn missing_packets_are_filled_not_collapsed() {
    let _why = br_testwhy::why!("documented: AudioTimeline fills dropped WASAPI packet gaps with silence frames so replay audio stays aligned with video timestamps (agents.md 3.2)");
    let mut tl = AudioTimeline::new(RATE);
    let t = 5_000_000i64;
    run_step(&mut tl, t, false, PACKET);
    let s = run_step(&mut tl, t + 5 * PACKET_TIME, false, PACKET);
    assert_eq!(4 * PACKET as i64, s.fill_frames);
    assert_eq!(t + 6 * PACKET_TIME, tl.expected());
}

#[test]
fn jitter_under_two_milliseconds_is_continuous() {
    let _why = br_testwhy::why!("documented: AudioTimeline absorbs WASAPI timestamp jitter under 2 ms without inserting silence or skipping samples (agents.md 3.2)");
    let mut tl = AudioTimeline::new(RATE);
    run_step(&mut tl, 0, false, PACKET);
    let s = run_step(&mut tl, PACKET_TIME + 15_000, false, PACKET);
    assert_eq!(0, s.fill_frames);
    assert_eq!(0, s.skip_frames);
    assert_eq!(2 * PACKET_TIME, tl.expected());
}

#[test]
fn overlap_from_drift_is_trimmed() {
    let _why = br_testwhy::why!("documented: AudioTimeline trims overlapping frames caused by WASAPI clock drift instead of duplicating audio samples (agents.md 3.2)");
    let mut tl = AudioTimeline::new(RATE);
    run_step(&mut tl, 0, false, PACKET);
    let s = run_step(&mut tl, PACKET_TIME - 50_000, false, PACKET);
    assert_eq!(240, s.skip_frames);
    assert_eq!(240, s.feed_frames);
    assert_eq!(PACKET_TIME + 50_000, tl.expected());
}

#[test]
fn long_silence_ends_run_and_sound_starts_a_new_one_at_its_own_time() {
    let _why = br_testwhy::why!("documented: AudioTimeline ends an audio run after ~2 s of silence and starts the next run at the resuming sound's timestamp (agents.md 3.2)");
    let mut tl = AudioTimeline::new(RATE);
    let t = 0i64;
    run_step(&mut tl, t, false, PACKET);
    let mut i = 1i64;
    while i <= 250 {
        let s = run_step(&mut tl, t + i * PACKET_TIME, true, PACKET);
        if s.end_run {
            break;
        }
        i += 1;
    }
    assert!(!tl.in_run());
    assert!((200..=202).contains(&i));
    assert_eq!(0, tl.plan(t + 300 * PACKET_TIME, PACKET, true).feed_frames);
    let resume = t + 900 * PACKET_TIME;
    let start = run_step(&mut tl, resume, false, PACKET);
    assert!(start.start_run);
    assert_eq!(resume, tl.run_start());
    assert_eq!(2, tl.runs());
}

#[test]
fn clock_jump_starts_new_run() {
    let _why = br_testwhy::why!("documented: AudioTimeline splits into a new run on large QPC clock jumps instead of filling unbounded silence frames (agents.md 3.2)");
    let mut tl = AudioTimeline::new(RATE);
    run_step(&mut tl, 0, false, PACKET);
    let s = run_step(&mut tl, 50_000_000, false, PACKET);
    assert!(s.end_run);
    assert!(s.start_run);
    assert_eq!(50_000_000, tl.run_start());
}

#[test]
fn leading_silence_is_not_encoded() {
    let _why = br_testwhy::why!("documented: AudioTimeline ignores leading silence before any sound arrives so silent packets are not encoded into replay (agents.md 3.2)");
    let mut tl = AudioTimeline::new(RATE);
    let s = run_step(&mut tl, 0, true, PACKET);
    assert!(!tl.in_run());
    assert_eq!(0, s.feed_frames);
}

struct FakeStream {
    ended: AtomicBool,
    disposed: AtomicBool,
    handler: Mutex<Option<PcmHandler>>,
}

impl FakeStream {
    fn new(h: Option<PcmHandler>) -> Arc<Self> {
        Arc::new(Self {
            ended: AtomicBool::new(false),
            disposed: AtomicBool::new(false),
            handler: Mutex::new(h),
        })
    }
    fn push(&self) {
        if let Some(h) = self.handler.lock().unwrap().clone() {
            h(&[0, 0, 0, 0], 1, 0, false);
        }
    }
}

impl CaptureStream for FakeStream {
    fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }
    fn stop(&self) {
        self.disposed.store(true, Ordering::Release);
    }
}

struct Speaker {
    feed: Arc<Mutex<Option<PcmHandler>>>,
    qpc_pos: i64,
    hub: Arc<LoopbackHub>,
}

impl Speaker {
    fn new() -> Self {
        let feed: Arc<Mutex<Option<PcmHandler>>> = Arc::new(Mutex::new(None));
        let f_cb = feed.clone();
        let hub = Arc::new(LoopbackHub::with_opener(Arc::new(move |h| {
            *f_cb.lock().unwrap() = Some(h);
            Ok(FakeStream::new(None))
        })));
        Self {
            feed,
            qpc_pos: OutputCapture::qpc_100ns(qpc()) - 600_000_000,
            hub,
        }
    }

    fn play(&mut self, tone: bool, ms: i32) {
        let mut buf = vec![0u8; 480 * 4];
        for p in 0..(ms / 10) {
            if tone {
                for f in 0..480 {
                    let angle =
                        ((p * 480 + f) as f64) * 2.0 * std::f64::consts::PI * 440.0 / 48_000.0;
                    let v = (16000.0 * angle.sin()) as i16;
                    let b = v.to_le_bytes();
                    buf[f as usize * 4] = b[0];
                    buf[f as usize * 4 + 1] = b[1];
                    buf[f as usize * 4 + 2] = b[0];
                    buf[f as usize * 4 + 3] = b[1];
                }
            } else {
                buf.fill(0);
            }
            if let Some(h) = self.feed.lock().unwrap().clone() {
                h(&buf, 480, self.qpc_pos, false);
            }
            self.qpc_pos += 100_000;
        }
    }
}

type TranscribeFn =
    Arc<dyn Fn(&[f32], &str, &str, &CancelToken) -> Result<TranscribeResult, WorkerError> + Send + Sync>;

struct FakeBackend {
    handler: Mutex<TranscribeFn>,
}

impl FakeBackend {
    fn new(
        f: impl Fn(&[f32], &str, &str, &CancelToken) -> Result<TranscribeResult, WorkerError>
            + Send
            + Sync
            + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            handler: Mutex::new(Arc::new(f)),
        })
    }

    fn set(
        &self,
        f: impl Fn(&[f32], &str, &str, &CancelToken) -> Result<TranscribeResult, WorkerError>
            + Send
            + Sync
            + 'static,
    ) {
        *self.handler.lock().unwrap() = Arc::new(f);
    }
}

impl TranscribeBackend for FakeBackend {
    fn transcribe(
        &self,
        pcm: &[f32],
        source: &str,
        lang: &str,
        ct: &CancelToken,
    ) -> Result<TranscribeResult, WorkerError> {
        let f = self.handler.lock().unwrap().clone();
        f(pcm, source, lang, ct)
    }
}

fn sine(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| 0.5 * ((i as f32) * 0.2).sin() + 0.01)
        .collect()
}

#[test]
fn a16_segments_evicted_by_drop_oldest_are_zeroed() {
    let _why = br_testwhy::why!("PRIVACY / A16 (396f017): speech segments evicted by drop-oldest queue overflow must have their PCM backing memory zeroed before release (agents.md 3.2)");
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    let mut evicted = None;
    for i in 0..9i64 {
        let ev = src.enqueue_segment_for_test(SpeechSegment {
            samples: vec![0.25f32; 240_000],
            start_qpc_100ns: i,
            duration_ms: 15_000,
            app: String::new(),
        });
        if i < 8 {
            assert!(ev.is_none());
        } else {
            evicted = ev;
        }
    }
    assert_eq!(1, src.evicted());
    let (old, orig_len) = evicted.expect("9th enqueue must evict oldest segment");
    assert_eq!(0, old.start_qpc_100ns);
    assert_eq!(240_000, orig_len);
    assert!(old.samples.is_empty());
    assert!(old.samples.capacity() >= orig_len);
    // SAFETY: `old.samples` has capacity >= `orig_len` and `zeroize_samples()` initialized all `orig_len` `f32` slots to `0.0` before clearing.
    unsafe {
        let raw = std::slice::from_raw_parts(old.samples.as_ptr(), orig_len);
        assert!(raw.iter().all(|&x| x == 0.0), "evicted PCM was not zeroed");
    }
    let first_remaining = src.try_recv().unwrap();
    assert_eq!(1, first_remaining.start_qpc_100ns);
    assert!(first_remaining.samples.iter().any(|&x| x != 0.0));
}

#[test]
fn ca_s2_pcm_list_helpers_zero_the_backing_array() {
    let _why = br_testwhy::why!("PRIVACY / CA-S2 (396f017): Pcm::remove_head and Pcm::wipe must zero vacated and freed f32 backing slots so spoken PCM never lingers in RAM");
    let mut l = Vec::with_capacity(8);
    l.extend_from_slice(&[1.0f32, 2.0, 3.0, 4.0]);
    Pcm::remove_head(&mut l, 2);
    assert_eq!(vec![3.0f32, 4.0], l);
    // SAFETY: `l` has capacity >= 4 and `Pcm::remove_head` zeroed slots 2..4 while keeping slots 0..2 valid `f32` values.
    unsafe {
        let tail = std::slice::from_raw_parts(l.as_ptr(), 4);
        assert_eq!(&[3.0f32, 4.0, 0.0, 0.0], tail);
    }
    Pcm::append(&mut l, &[9.0f32; 20]);
    assert_eq!(22, l.len());
    Pcm::wipe(&mut l);
    assert!(l.is_empty());
    // SAFETY: `Pcm::wipe` zero-filled all `cap` `f32` elements of `l`'s live allocation before `clear()`.
    unsafe {
        let cap = l.capacity();
        let raw = std::slice::from_raw_parts(l.as_ptr(), cap);
        assert!(raw.iter().all(|&x| x == 0.0));
    }
}

#[test]
fn ca_s2_emitted_and_cleared_segments_leave_no_pcm() {
    let _why = br_testwhy::why!("PRIVACY / CA-S2 (396f017): SpeechSegmenter must wipe its internal PCM buffer on segment emission and on clear() so audio never stays in RAM");
    let mut seg = SpeechSegmenter::new(Arc::new(|| 30));
    let mut out = Vec::new();
    seg.push(&sine(16000), 0, &mut out);
    assert!(seg.active());
    seg.push(&vec![0.0f32; 40000], 10_000_000, &mut out);
    assert_eq!(1, out.len());
    assert!(!seg.active());

    seg.push(&sine(16000), 35_000_000, &mut out);
    assert!(seg.active());
    seg.clear();
    assert!(!seg.active());
    assert!(seg.buffered_pcm_zeroed_for_test());
}

#[test]
fn a_h1_transcript_in_flight_during_purge_all_is_not_stored_in_the_new_store() {
    let _why = br_testwhy::why!("PRIVACY / A-H1 (396f017): a transcript in flight when purge_all replaces the store must be discarded instead of written into the new store (agents.md 5)");
    let dir = TempDir::new("ah1audio");
    fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"}}"#,
    )
    .unwrap();
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    host.open_store(&CancelToken::none()).unwrap();

    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let e_cb = entered.clone();
    let r_cb = release.clone();
    let backend = FakeBackend::new(move |pcm, _, _, _| {
        let pre = pcm.len() == 32000;
        if pre {
            *e_cb.0.lock().unwrap() = true;
            e_cb.1.notify_all();
            let mut g = r_cb.0.lock().unwrap();
            while !*g {
                g = r_cb.1.wait(g).unwrap();
            }
        }
        Ok(TranscribeResult {
            speech: true,
            text: if pre {
                "pre purge marker alpha".to_string()
            } else {
                "after the purge".to_string()
            },
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 0,
        })
    });

    let stored = Arc::new(AtomicI32::new(0));
    let stored_cb = stored.clone();
    let host_st = host.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || host_st.store().map(|s| s as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(move || {
                stored_cb.fetch_add(1, Ordering::AcqRel);
            }),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(50)),
            Duration::from_millis(300),
            100,
        )
        .with_batch_idle(0),
    );
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    src.note_guard(
        0,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "teams".to_string(),
            epoch: 0,
            hwnd: 0,
        },
    );
    let now_qpc = || OutputCapture::qpc_100ns(qpc());
    src.enqueue_segment(SpeechSegment {
        samples: vec![0.2f32; 32000],
        start_qpc_100ns: now_qpc() - 20_000_000,
        duration_ms: 2000,
        app: String::new(),
    });

    let cts = CancelSource::new();
    let tr_bg = tr.clone();
    let src_bg = src.clone();
    let tok = cts.token();
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));

    {
        let (lock, cv) = &*entered;
        let mut g = lock.lock().unwrap();
        while !*g {
            let (next, res) = cv.wait_timeout(g, Duration::from_secs(10)).unwrap();
            g = next;
            assert!(!res.timed_out(), "transcribe never reached worker");
        }
    }

    host.purge_all(&CancelToken::none());
    {
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
    }
    thread::sleep(Duration::from_millis(200));

    src.enqueue_segment(SpeechSegment {
        samples: vec![0.2f32; 48000],
        start_qpc_100ns: now_qpc(),
        duration_ms: 3000,
        app: String::new(),
    });
    assert!(until(
        || stored.load(Ordering::Acquire) == 1,
        Duration::from_secs(10)
    ));

    let store = host.store().unwrap();
    assert_eq!(1, store.stats().unwrap().rows);
    let rows = store
        .timeline(
            Utc::now() - ChronoDuration::hours(1),
            Utc::now() + ChronoDuration::minutes(1),
            10,
        )
        .unwrap();
    assert_eq!(1, rows.len());
    assert_eq!("after the purge", store.get(&rows[0].id).unwrap().unwrap().text);

    cts.cancel();
    handle.join().unwrap();
    host.shutdown();
}

#[test]
fn ah2_timeline_judges_a_segment_by_when_it_was_spoken() {
    let _why = br_testwhy::why!("PRIVACY / AH2 (396f017): AudioGuardTimeline must judge speech by when it was spoken, failing closed on blocked or unrecorded time rather than at emit time (agents.md 3.2)");
    let mut t = AudioGuardTimeline::new();
    let ps = AudioVerdict {
        gate: AudioGate::Allowed,
        app: "powershell".to_string(),
        epoch: 0,
        hwnd: 0,
    };
    t.note(1_000, ps.clone());
    t.note(
        5_000,
        AudioVerdict {
            gate: AudioGate::Unknown,
            app: "powershell".to_string(),
            epoch: 1,
            hwnd: 0,
        },
    );
    t.note(
        5_500,
        AudioVerdict {
            gate: AudioGate::Blocked,
            app: "mstsc".to_string(),
            epoch: 1,
            hwnd: 0,
        },
    );
    t.note(
        9_000,
        AudioVerdict {
            gate: AudioGate::Unknown,
            app: "mstsc".to_string(),
            epoch: 2,
            hwnd: 0,
        },
    );
    t.note(
        9_200,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "notepad".to_string(),
            epoch: 2,
            hwnd: 0,
        },
    );

    assert_eq!(ps, t.check(1_000, 4_900));
    assert_eq!(AudioGate::Blocked, t.check(4_000, 6_000).gate);
    assert_eq!(AudioGate::Blocked, t.check(5_100, 5_400).gate);
    let r = t.check(9_100, 12_000);
    assert_eq!((AudioGate::Allowed, "notepad"), (r.gate, r.app.as_str()));
    assert_eq!(AudioGate::Blocked, t.check(-10_000_000, 2_000).gate);

    let mut open = AudioGuardTimeline::new();
    open.note(0, ps);
    open.note(
        100,
        AudioVerdict {
            gate: AudioGate::Unknown,
            app: "powershell".to_string(),
            epoch: 1,
            hwnd: 0,
        },
    );
    assert_eq!(AudioGate::Unknown, open.check(50, 200).gate);
}

#[test]
fn ah2_m1_an_unscanned_window_is_not_vouched_for_by_the_next_window() {
    let _why = br_testwhy::why!("PRIVACY / AH2-M1 (396f017): an Unknown epoch never scanned before focus moved to an allowed window must fail closed as Blocked rather than inherit allowed");
    let mut t = AudioGuardTimeline::new();
    t.note(
        0,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "a".to_string(),
            epoch: 1,
            hwnd: 0,
        },
    );
    t.note(
        1_000,
        AudioVerdict {
            gate: AudioGate::Unknown,
            app: "a".to_string(),
            epoch: 2,
            hwnd: 0,
        },
    );
    t.note(
        2_000,
        AudioVerdict {
            gate: AudioGate::Unknown,
            app: "a".to_string(),
            epoch: 3,
            hwnd: 0,
        },
    );
    t.note(
        3_000,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "b".to_string(),
            epoch: 3,
            hwnd: 0,
        },
    );
    assert_eq!(AudioGate::Blocked, t.check(1_100, 1_900).gate);
    assert_eq!(AudioGate::Allowed, t.check(2_100, 5_000).gate);
}

#[test]
fn ah2_s6_segment_span_is_padded_against_the_segmenter_clock() {
    let _why = br_testwhy::why!("PRIVACY / AH2-S6 (396f017): guard_for pads segment bounds against segmenter clock skew so speech bordering a blocked window is denied");
    let spk = Speaker::new();
    let src = TranscriptSource::new(
        "system",
        Some(spk.hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    src.note_guard(
        0,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "a".to_string(),
            epoch: 0,
            hwnd: 0,
        },
    );
    src.note_guard(
        10_000_000,
        AudioVerdict {
            gate: AudioGate::Blocked,
            app: "d".to_string(),
            epoch: 0,
            hwnd: 0,
        },
    );
    src.note_guard(
        12_000_000,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "a".to_string(),
            epoch: 0,
            hwnd: 0,
        },
    );
    assert_eq!(
        AudioGate::Blocked,
        src.guard_for(&SpeechSegment {
            samples: Vec::new(),
            start_qpc_100ns: 5_000_000,
            duration_ms: 490,
            app: String::new(),
        })
        .gate
    );
    assert_eq!(
        AudioGate::Allowed,
        src.guard_for(&SpeechSegment {
            samples: Vec::new(),
            start_qpc_100ns: 1_000_000,
            duration_ms: 400,
            app: String::new(),
        })
        .gate
    );
}

#[test]
fn ah2_s8_replay_audio_packets_are_quiet_while_muted() {
    let _why = br_testwhy::why!("PRIVACY / AH2-S8 (396f017): AudioReplayEncoder::quiet must treat loud PCM as silent while muted so guarded audio never enters the replay ring");
    let mut bytes = Vec::with_capacity(960 * 2);
    for i in 0..960 {
        let v: i16 = if i % 2 == 0 { 12000 } else { -12000 };
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    assert!(AudioReplayEncoder::quiet(false, true, &bytes));
    assert!(!AudioReplayEncoder::quiet(false, false, &bytes));
    assert!(AudioReplayEncoder::quiet(true, false, &bytes));
}

#[test]
fn ah2_s8_replay_audio_mute_follows_the_guard() {
    let _why = br_testwhy::why!("PRIVACY / AH2-S8 (396f017): CaptureService::replay_audio_muted must mute replay audio on closed/denied guard snapshots and pending Chromium badge checks (agents.md 3.2)");
    let guard = GuardrailService::new(
        Settings::default,
        || false,
        Vec::new,
        std::path::Path::new(r"C:\nowhere\"),
    );
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard.clone(),
        None,
        None,
        false,
    );
    let fg = WindowInfo {
        hwnd: 42,
        pid: 1,
        exe_path: r"C:\Windows\System32\mstsc.exe".to_string(),
        title: "Remote Desktop".to_string(),
        class_name: "Cls".to_string(),
    };
    let set_snap = |d: GuardDecision| {
        guard.set_snapshot_for_test(GuardSnapshot {
            taken_at_ms: tick_count64(),
            foreground: Some(fg.clone()),
            decision: d,
            badge: BadgeResult::NotBrowser,
            any_affinity: false,
            mask_rects: Vec::new(),
            per_monitor: Default::default(),
            site: String::new(),
            secrets: None,
            fg_epoch: 0,
            is_closed_sentinel: false,
            probes_off: false,
        });
    };

    assert!(cs.replay_audio_muted());
    set_snap(GuardDecision::deny(GuardReason::DenyProcess));
    assert!(cs.replay_audio_muted());
    set_snap(GuardDecision::ALLOWED);
    assert!(!cs.replay_audio_muted());
    let keepass = WindowInfo {
        hwnd: 43,
        exe_path: r"C:\Apps\KeePass.exe".to_string(),
        title: "Database".to_string(),
        ..fg.clone()
    };
    guard.on_foreground_event_with(Some(keepass));
    assert!(cs.replay_audio_muted());
    let notepad = WindowInfo {
        hwnd: 44,
        exe_path: r"C:\Windows\notepad.exe".to_string(),
        title: "notes.txt".to_string(),
        ..fg.clone()
    };
    guard.on_foreground_event_with(Some(notepad));
    assert!(!cs.replay_audio_muted());
    let chrome = WindowInfo {
        hwnd: 45,
        exe_path: r"C:\Apps\chrome.exe".to_string(),
        title: "News".to_string(),
        ..fg.clone()
    };
    guard.on_foreground_event_with(Some(chrome));
    assert_eq!(
        Settings::default().privacy.browser_badge_detection,
        cs.replay_audio_muted()
    );
}

#[test]
fn replay_audio_mutes_while_a_denied_app_plays_behind_an_allowed_window() {
    let _why = br_testwhy::why!("PRIVACY / bcd1132: replay audio stayed unmuted when a denied app played behind an allowed window; replay_mute_now must mute while SessionMeter reports a denied session");
    let guard = GuardrailService::new(
        Settings::default,
        || false,
        Vec::new,
        std::path::Path::new(r"C:\nowhere\"),
    );
    guard.set_snapshot_for_test(GuardSnapshot {
        taken_at_ms: tick_count64(),
        foreground: Some(WindowInfo {
            hwnd: 44,
            pid: 1,
            exe_path: r"C:\Windows\notepad.exe".to_string(),
            title: "notes.txt".to_string(),
            class_name: "Cls".to_string(),
        }),
        decision: GuardDecision::ALLOWED,
        badge: BadgeResult::NotBrowser,
        any_affinity: false,
        mask_rects: Vec::new(),
        per_monitor: Default::default(),
        site: String::new(),
        secrets: None,
        fg_epoch: 0,
        is_closed_sentinel: false,
        probes_off: false,
    });
    let meter = br_agent::audio::SessionMeter::for_test();
    assert!(!CaptureService::replay_mute_now(&guard, None));
    assert!(!CaptureService::replay_mute_now(&guard, Some(&meter)));
    meter.note_denied(OutputCapture::qpc_100ns(qpc()), Some("vault"));
    assert!(CaptureService::replay_mute_now(&guard, Some(&meter)));
    meter.note_denied(OutputCapture::qpc_100ns(qpc()), None);
    assert!(!CaptureService::replay_mute_now(&guard, Some(&meter)));
}

#[test]
fn ah2_speech_while_a_denied_window_is_in_front_never_reaches_the_worker_or_the_store() {
    let _why = br_testwhy::why!("PRIVACY / AH2 (396f017): speech spoken while a denied window is foreground must be blocked before calling Whisper or storing a transcript (agents.md 3.2)");
    let store = FakeStore::new();
    let transcribes = Arc::new(AtomicI32::new(0));
    let tr_c = transcribes.clone();
    let backend = FakeBackend::new(move |_, _, _, _| {
        tr_c.fetch_add(1, Ordering::AcqRel);
        Ok(TranscribeResult {
            speech: true,
            text: "hello".to_string(),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 0,
        })
    });
    let mut spk = Speaker::new();
    let verdict = Arc::new(Mutex::new(AudioVerdict {
        gate: AudioGate::Blocked,
        app: "powershell".to_string(),
        epoch: 0,
        hwnd: 0,
    }));
    let v_cb = verdict.clone();
    let src = TranscriptSource::new(
        "system",
        Some(spk.hub.clone()),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(move || v_cb.lock().unwrap().clone()),
    )
    .unwrap();
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(400)),
            Duration::from_millis(300),
            300,
        )
        .with_batch_idle(0),
    );
    let cts = CancelSource::new();
    let tr_bg = tr.clone();
    let src_bg = src.clone();
    let tok = cts.token();
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));

    spk.play(true, 1500);
    *verdict.lock().unwrap() = AudioVerdict {
        gate: AudioGate::Allowed,
        app: "notepad".to_string(),
        epoch: 0,
        hwnd: 0,
    };
    spk.play(false, 2200);
    assert!(until(|| tr.blocked() == 1, Duration::from_secs(5)));
    assert_eq!(1, tr.blocked());

    *verdict.lock().unwrap() = AudioVerdict {
        gate: AudioGate::Allowed,
        app: "powershell".to_string(),
        epoch: 0,
        hwnd: 0,
    };
    spk.play(true, 1500);
    *verdict.lock().unwrap() = AudioVerdict {
        gate: AudioGate::Allowed,
        app: "notepad".to_string(),
        epoch: 0,
        hwnd: 0,
    };
    spk.play(false, 2200);
    assert!(until(
        || !store.inner.lock().unwrap().audio.is_empty(),
        Duration::from_secs(5)
    ));
    cts.cancel();
    handle.join().unwrap();

    let audio = &store.inner.lock().unwrap().audio;
    assert_eq!(1, audio.len());
    assert_eq!("powershell", audio.values().next().unwrap().app);
    assert_eq!(1, transcribes.load(Ordering::Acquire));
}

#[test]
fn am5_segment_survives_a_worker_crash_and_the_restart_backoff() {
    let _why = br_testwhy::why!("AM5 (396f017): transient worker crash transport errors must retry the speech segment across restart backoff instead of dropping transcripts");
    let store = FakeStore::new();
    let calls = Arc::new(AtomicI32::new(0));
    let c_cb = calls.clone();
    let backend = FakeBackend::new(move |_, _, _, _| {
        if c_cb.fetch_add(1, Ordering::AcqRel) == 0 {
            return Err(WorkerError::Transport("worker crashed".to_string()));
        }
        Ok(TranscribeResult {
            speech: true,
            text: "survived".to_string(),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 0,
        })
    });
    let mut spk = Speaker::new();
    let src = TranscriptSource::new(
        "system",
        Some(spk.hub.clone()),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(100)),
            Duration::from_millis(300),
            150,
        )
        .with_batch_idle(0),
    );
    let cts = CancelSource::new();
    let tr_bg = tr.clone();
    let src_bg = src.clone();
    let tok = cts.token();
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));

    spk.play(true, 1500);
    spk.play(false, 2200);
    assert!(until(
        || !store.inner.lock().unwrap().audio.is_empty(),
        Duration::from_secs(10)
    ));
    cts.cancel();
    handle.join().unwrap();

    assert_eq!(1, store.inner.lock().unwrap().audio.len());
    assert!(tr.retried() >= 1);
    assert_eq!(0, tr.gave_up());
    assert!(calls.load(Ordering::Acquire) >= 2);
}

#[test]
fn am5_retries_end_on_panic_and_error_replies_are_not_retried() {
    let _why = br_testwhy::why!("PRIVACY / AM5 (396f017): Panic (src.clear) must abort retrying a queued segment and non-transport worker error replies must not be retried");
    let store = FakeStore::new();
    let reply_calls = Arc::new(AtomicI32::new(0));
    let backend = FakeBackend::new(|_, _, _, _| {
        Err(WorkerError::Transport("worker crashed".to_string()))
    });
    let mut spk = Speaker::new();
    let src = TranscriptSource::new(
        "system",
        Some(spk.hub.clone()),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend.clone(),
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(200)),
            Duration::from_millis(300),
            200,
        )
        .with_batch_idle(0),
    );
    let cts = CancelSource::new();
    let tr_bg = tr.clone();
    let src_bg = src.clone();
    let tok = cts.token();
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));

    spk.play(true, 1500);
    spk.play(false, 2200);
    assert!(until(|| tr.retried() >= 1, Duration::from_secs(5)));
    src.clear();
    let rc = reply_calls.clone();
    backend.set(move |_, _, _, _| {
        rc.fetch_add(1, Ordering::AcqRel);
        Err(WorkerError::Reply("Model not installed: whisper.".to_string()))
    });
    thread::sleep(Duration::from_millis(250));
    assert!(store.inner.lock().unwrap().audio.is_empty());
    assert_eq!(0, tr.gave_up());
    assert_eq!(0, reply_calls.load(Ordering::Acquire));

    let retried = tr.retried();
    spk.play(true, 1500);
    spk.play(false, 2200);
    assert!(
        until(|| reply_calls.load(Ordering::Acquire) >= 1, Duration::from_secs(5)),
        "transcriber never called backend for second segment"
    );
    thread::sleep(Duration::from_millis(250));
    cts.cancel();
    handle.join().unwrap();
    assert_eq!(1, reply_calls.load(Ordering::Acquire));
    assert_eq!(retried, tr.retried());
    assert!(store.inner.lock().unwrap().audio.is_empty());
}

#[test]
fn am7_transcript_text_is_redacted() {
    let _why = br_testwhy::why!("PRIVACY / AM7 (396f017): Transcriber::redact must strip card numbers, IBANs, passwords, and SSNs from transcript text before storing (agents.md 3.2)");
    let opts = RedactionOptions::from_privacy(&PrivacySettings::default());
    let cases = [
        ("my card number is 4111 1111 1111 1111 thanks", "my card number is thanks"),
        ("card 4111-1111-1111-1111.", "card ."),
        ("the IBAN is DE89 3704 0044 0532 0130 00 ok", "the IBAN is ok"),
        ("my password is hunter2. Then we left", "my password Then we left"),
        ("social security 123-45-6789", "social security"),
        ("nothing to hide here", "nothing to hide here"),
    ];
    for (raw, kept) in cases {
        assert_eq!(kept, Transcriber::redact(raw, opts, None), "raw: {raw}");
    }
}

#[test]
fn am7_card_split_across_two_segments_is_redacted_in_both() {
    let _why = br_testwhy::why!("PRIVACY / AM7 (396f017): a card number split across two adjacent speech segments must be detected by boundary_spans and redacted from both halves (agents.md 3.2)");
    let o = RedactionOptions::from_privacy(&PrivacySettings::default());
    let a = "my card is 4111 1111";
    let b = "1111 1111 and that's it";
    assert_eq!(a, Transcriber::redact(a, o, None));
    let (sa, sb) = Transcriber::boundary_spans(a, b, o);
    assert_eq!("my card is", Transcriber::redact(a, o, Some(&sa)));
    assert_eq!("and that's it", Transcriber::redact(b, o, Some(&sb)));
}

#[test]
fn am7_split_card_number_is_stored_redacted() {
    let _why = br_testwhy::why!("PRIVACY / AM7 (396f017): Transcriber holds one segment to run boundary redaction so a card number spoken across two segments is stored redacted in both rows");
    let store = FakeStore::new();
    let n = Arc::new(AtomicI32::new(0));
    let n_cb = n.clone();
    let backend = FakeBackend::new(move |_, _, _, _| {
        let text = if n_cb.fetch_add(1, Ordering::AcqRel) == 0 {
            "my card is 4111 1111"
        } else {
            "1111 1111 and that's it"
        };
        Ok(TranscribeResult {
            speech: true,
            text: text.to_string(),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 0,
        })
    });
    let mut spk = Speaker::new();
    let src = TranscriptSource::new(
        "system",
        Some(spk.hub.clone()),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(200)),
            Duration::from_millis(300),
            300,
        )
        .with_batch_idle(0),
    );
    let cts = CancelSource::new();
    let tr_bg = tr.clone();
    let src_bg = src.clone();
    let tok = cts.token();
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));

    spk.play(true, 1500);
    spk.play(false, 2200);
    assert!(until(|| n.load(Ordering::Acquire) >= 1, Duration::from_secs(5)));
    spk.play(true, 1500);
    spk.play(false, 2200);
    assert!(until(
        || store.inner.lock().unwrap().audio.len() == 2,
        Duration::from_secs(5)
    ));
    cts.cancel();
    handle.join().unwrap();

    let texts: Vec<String> = store
        .inner
        .lock()
        .unwrap()
        .audio
        .values()
        .map(|a| a.text.clone())
        .collect();
    assert_eq!(2, texts.len());
    assert!(texts.iter().all(|t| !t.contains("1111")));
    assert!(texts.iter().any(|t| t == "my card is"));
    assert!(texts.iter().any(|t| t == "and that's it"));
}

#[test]
fn m3_held_transcript_is_stored_on_cancel_and_on_flush() {
    let _why = br_testwhy::why!("M3 (396f017): the boundary-held transcript must still be redacted and flushed to the store on flush_held() and on worker cancellation instead of lost");
    let store = FakeStore::new();
    let done = Arc::new(AtomicI32::new(0));
    let d_cb = done.clone();
    let backend = FakeBackend::new(move |_, _, _, _| {
        let i = d_cb.fetch_add(1, Ordering::AcqRel) + 1;
        Ok(TranscribeResult {
            speech: true,
            text: format!("card 4111 1111 1111 1111 number {i}"),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 0,
        })
    });
    let mut spk = Speaker::new();
    let src = TranscriptSource::new(
        "system",
        Some(spk.hub.clone()),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(200)),
            Duration::from_millis(300),
            60_000,
        )
        .with_batch_idle(0),
    );
    let cts = CancelSource::new();
    let tr_bg = tr.clone();
    let src_bg = src.clone();
    let tok = cts.token();
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));

    spk.play(true, 1500);
    spk.play(false, 2200);
    assert!(until(|| done.load(Ordering::Acquire) == 1, Duration::from_secs(5)));
    thread::sleep(Duration::from_millis(200));
    assert!(store.inner.lock().unwrap().audio.is_empty());
    tr.flush_held();
    {
        let g = store.inner.lock().unwrap();
        assert_eq!(1, g.audio.len());
        let first = g.audio.values().next().unwrap();
        assert!(!first.text.contains("4111"));
        assert!(first.text.contains("number 1"));
    }

    spk.play(true, 1500);
    spk.play(false, 2200);
    assert!(until(|| done.load(Ordering::Acquire) == 2, Duration::from_secs(5)));
    thread::sleep(Duration::from_millis(200));
    cts.cancel();
    handle.join().unwrap();
    {
        let g = store.inner.lock().unwrap();
        assert_eq!(2, g.audio.len());
        assert!(g
            .audio
            .values()
            .any(|a| a.text.contains("number 2") && !a.text.contains("4111")));
    }
    tr.flush_held();
    assert_eq!(2, store.inner.lock().unwrap().audio.len());
}

#[test]
fn s4_panic_ends_a_retry_wait_at_once() {
    let _why = br_testwhy::why!("PRIVACY / S4 (396f017): Panic must interrupt a long Transcriber retry backoff wait immediately instead of holding spoken PCM for 60 s");
    let store = FakeStore::new();
    let backend = FakeBackend::new(|_, _, _, _| {
        Err(WorkerError::Transport("worker crashed".to_string()))
    });
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    src.note_guard(
        0,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "a".to_string(),
            epoch: 0,
            hwnd: 0,
        },
    );
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_secs(60)),
            Duration::from_millis(300),
            200,
        )
        .with_batch_idle(0),
    );
    src.enqueue_segment(SpeechSegment {
        samples: vec![0.25f32; 32000],
        start_qpc_100ns: OutputCapture::qpc_100ns(qpc()),
        duration_ms: 2000,
        app: String::new(),
    });
    let cts = CancelSource::new();
    let tr_bg = tr.clone();
    let src_bg = src.clone();
    let tok = cts.token();
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));

    assert!(until(|| tr.retried() >= 1, Duration::from_secs(5)));
    let start = std::time::Instant::now();
    src.clear();
    cts.cancel();
    handle.join().unwrap();
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(store.inner.lock().unwrap().audio.is_empty());
}

#[test]
fn a4_pause_flushes_buffered_speech_through_guard_and_wipes_pcm_before_long_resume() {
    let _why = br_testwhy::why!("PRIVACY / A4 (396f017): pausing must flush buffered speech through the guard and wipe PCM so speech does not sit in RAM or outlive the guard timeline");
    let store = FakeStore::new();
    let n = Arc::new(AtomicI32::new(0));
    let n_cb = n.clone();
    let backend = FakeBackend::new(move |_, _, _, _| {
        let i = n_cb.fetch_add(1, Ordering::AcqRel) + 1;
        Ok(TranscribeResult {
            speech: true,
            text: format!("utterance {i}"),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 0,
        })
    });
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(200)),
            Duration::from_millis(300),
            150,
        )
        .with_batch_idle(0),
    );
    let paused = Arc::new(AtomicBool::new(false));
    let verdict = Arc::new(Mutex::new(AudioVerdict {
        gate: AudioGate::Allowed,
        app: "notepad".to_string(),
        epoch: 1,
        hwnd: 0,
    }));
    let mut spk = Speaker::new();
    let p_cb = paused.clone();
    let v_cb = verdict.clone();
    let src = TranscriptSource::new(
        "system",
        Some(spk.hub.clone()),
        Arc::new(Settings::default),
        Arc::new(move || p_cb.load(Ordering::Acquire)),
        Arc::new(move || v_cb.lock().unwrap().clone()),
    )
    .unwrap();

    let cts = CancelSource::new();
    let tr_bg = tr.clone();
    let src_bg = src.clone();
    let tok = cts.token();
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));

    spk.play(true, 800);
    *verdict.lock().unwrap() = AudioVerdict {
        gate: AudioGate::Allowed,
        app: "notepad".to_string(),
        epoch: 2,
        hwnd: 0,
    };
    spk.play(true, 800);
    assert!(src.segmenter_active());

    paused.store(true, Ordering::Release);
    src.flush();
    assert!(!src.has_buffered_pcm());

    assert!(until(
        || store.inner.lock().unwrap().audio.len() == 1,
        Duration::from_secs(5)
    ));
    assert_eq!(0, tr.blocked());

    spk.qpc_pos += AudioGuardTimeline::KEEP_FOR_100NS + 600_000_000;
    paused.store(false, Ordering::Release);
    *verdict.lock().unwrap() = AudioVerdict {
        gate: AudioGate::Allowed,
        app: "powershell".to_string(),
        epoch: 3,
        hwnd: 0,
    };
    spk.play(true, 1500);
    spk.play(false, 2200);

    assert!(until(
        || store.inner.lock().unwrap().audio.len() == 2,
        Duration::from_secs(5)
    ));
    cts.cancel();
    handle.join().unwrap();
    assert_eq!(2, store.inner.lock().unwrap().audio.len());
    assert_eq!(0, tr.blocked());
}

#[test]
fn a4_on_pcm_while_paused_flushes_active_speech_and_wipes_pcm() {
    let _why = br_testwhy::why!("PRIVACY / A4 (396f017): a WASAPI packet arriving right after pause flips must flush active pre-pause speech under its original verdict and wipe PCM");
    let store = FakeStore::new();
    let backend = FakeBackend::new(|_, _, _, _| {
        Ok(TranscribeResult {
            speech: true,
            text: "pre pause speech".to_string(),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 0,
        })
    });
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(200)),
            Duration::from_millis(300),
            100,
        )
        .with_batch_idle(0),
    );
    let paused = Arc::new(AtomicBool::new(false));
    let verdict = Arc::new(Mutex::new(AudioVerdict {
        gate: AudioGate::Allowed,
        app: "notepad".to_string(),
        epoch: 1,
        hwnd: 0,
    }));
    let mut spk = Speaker::new();
    let p_cb = paused.clone();
    let v_cb = verdict.clone();
    let src = TranscriptSource::new(
        "system",
        Some(spk.hub.clone()),
        Arc::new(Settings::default),
        Arc::new(move || p_cb.load(Ordering::Acquire)),
        Arc::new(move || v_cb.lock().unwrap().clone()),
    )
    .unwrap();
    let cts = CancelSource::new();
    let tr_bg = tr.clone();
    let src_bg = src.clone();
    let tok = cts.token();
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));

    spk.play(true, 1500);
    assert!(src.segmenter_active());

    paused.store(true, Ordering::Release);
    *verdict.lock().unwrap() = AudioVerdict {
        gate: AudioGate::Blocked,
        app: "lockapp".to_string(),
        epoch: 2,
        hwnd: 0,
    };
    spk.play(false, 20);
    assert!(!src.has_buffered_pcm());

    assert!(until(
        || store.inner.lock().unwrap().audio.len() == 1,
        Duration::from_secs(5)
    ));
    cts.cancel();
    handle.join().unwrap();
    let row = store.inner.lock().unwrap().audio.values().next().unwrap().clone();
    assert_eq!("pre pause speech", row.text);
    assert_eq!("notepad", row.app);
    assert_eq!(0, tr.blocked());
}

#[test]
fn a4_agent_host_pause_and_session_lock_flush_transcript_sources() {
    let _why = br_testwhy::why!("PRIVACY / A4 (396f017): AgentHost::pause and WTS_SESSION_LOCK must flush active TranscriptSource speech and wipe buffered PCM immediately");
    let dir = TempDir::new("a4host");
    fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"},"privacy":{"pauseOnLock":true}}"#,
    )
    .unwrap();
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    let pause = agent.pause_controller().clone();
    let mut spk = Speaker::new();
    let core_s = core.clone();
    let src = TranscriptSource::new(
        "system",
        Some(spk.hub.clone()),
        Arc::new(move || core_s.settings().current()),
        Arc::new(move || pause.continuous_paused(true)),
        Arc::new(|| AudioVerdict {
            gate: AudioGate::Allowed,
            app: "notepad".to_string(),
            epoch: 1,
            hwnd: 0,
        }),
    )
    .unwrap();
    agent.set_system_audio_for_test(Some(src.clone()));

    spk.play(true, 1500);
    assert!(src.segmenter_active());

    agent.pause(None, "user");
    assert!(!src.has_buffered_pcm());
    assert_eq!(1, src.segments());
    let seg1 = src.try_recv().unwrap();
    assert_eq!(AudioGate::Allowed, src.guard_for(&seg1).gate);

    agent.resume("user");
    spk.qpc_pos += 10_000_000;
    spk.play(true, 1500);
    assert!(src.segmenter_active());

    agent.on_session_changed(WTS_SESSION_LOCK);
    assert!(!src.has_buffered_pcm());
    assert_eq!(2, src.segments());
    let seg2 = src.try_recv().unwrap();
    assert_eq!(AudioGate::Allowed, src.guard_for(&seg2).gate);
    agent.shutdown();
    core.shutdown();
}

#[test]
fn c7_wasapi_start_timeout_and_late_ready_do_not_throw_object_disposed_exception() {
    let _why = br_testwhy::why!("C7 (396f017): a WASAPI capture start timeout followed by a late ready or error signal must not panic or touch disposed synchronization state");
    for fail_late in [false, true] {
        let unblock = Arc::new((Mutex::new(false), Condvar::new()));
        let finished = Arc::new(AtomicBool::new(false));
        let u_cb = unblock.clone();
        let f_cb = finished.clone();
        let err = WasapiCapture::start_for_test(
            "loopback",
            Arc::new(|_, _, _, _| {}),
            Arc::new(move || {
                let (lock, cv) = &*u_cb;
                let mut g = lock.lock().unwrap();
                while !*g {
                    g = cv.wait(g).unwrap();
                }
                f_cb.store(true, Ordering::Release);
                if fail_late {
                    Err("late failure".to_string())
                } else {
                    Ok(())
                }
            }),
            Duration::from_millis(60),
        )
        .expect_err("expected timeout");
        assert!(err.contains("timed out"), "got {err}");

        {
            *unblock.0.lock().unwrap() = true;
            unblock.1.notify_all();
        }
        assert!(until(
            || finished.load(Ordering::Acquire),
            Duration::from_secs(5)
        ));
    }
}

#[test]
fn c7_wasapi_start_error_and_normal_dispose_clean_up() {
    let _why = br_testwhy::why!("C7 (396f017): WASAPI start failures must return the error cleanly and repeated stop() calls on an active capture must be idempotent");
    let err = WasapiCapture::start_for_test(
        "mic",
        Arc::new(|_, _, _, _| {}),
        Arc::new(|| Err("no mic".to_string())),
        Duration::from_secs(2),
    )
    .expect_err("expected error");
    assert_eq!("no mic", err);

    let c = WasapiCapture::start_for_test(
        "loopback",
        Arc::new(|_, _, _, _| {}),
        Arc::new(|| Ok(())),
        Duration::from_secs(2),
    )
    .unwrap();
    c.stop();
    c.stop();
    assert!(c.ended());
}

#[test]
fn loopback_restarts_after_its_thread_ends_and_keeps_subscribers() {
    let _why = br_testwhy::why!("documented: LoopbackHub restarts WASAPI loopback with backoff after the capture thread exits and preserves existing subscribers (agents.md 3.2)");
    let streams: Arc<Mutex<Vec<Arc<FakeStream>>>> = Arc::new(Mutex::new(Vec::new()));
    let fail = Arc::new(AtomicBool::new(false));
    let s_cb = streams.clone();
    let f_cb = fail.clone();
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(move |h| {
        if f_cb.load(Ordering::Acquire) {
            return Err("audio service down".to_string());
        }
        let s = FakeStream::new(Some(h));
        s_cb.lock().unwrap().push(s.clone());
        Ok(s)
    })));

    let got = Arc::new(AtomicI32::new(0));
    let g_cb = got.clone();
    hub.subscribe(Arc::new(move |_, _, _, _| {
        g_cb.fetch_add(1, Ordering::AcqRel);
    }))
    .unwrap();
    assert!(hub.running());
    streams.lock().unwrap()[0].push();
    assert_eq!(1, got.load(Ordering::Acquire));

    streams.lock().unwrap()[0].ended.store(true, Ordering::Release);
    fail.store(true, Ordering::Release);
    assert!(!hub.running());
    assert!(!hub.check_health(0));
    assert!(streams.lock().unwrap()[0].disposed.load(Ordering::Acquire));
    assert!(!hub.check_health(1000));
    fail.store(false, Ordering::Release);
    assert!(!hub.check_health(2000));
    assert!(hub.check_health(3000));
    assert!(hub.running());
    assert_eq!(1, hub.restarts());
    streams.lock().unwrap()[1].push();
    assert_eq!(2, got.load(Ordering::Acquire));
}

#[test]
fn a_suspended_loopback_hub_holds_no_stream_and_reopens_for_its_subscribers() {
    let _why = br_testwhy::why!("PRIVACY / K4: the loopback stream stayed open while BetterRecall was paused or locked; a suspended hub closes it, keeps its subscribers, does not restart it, and reopens (with retries) on resume");
    let streams: Arc<Mutex<Vec<Arc<FakeStream>>>> = Arc::new(Mutex::new(Vec::new()));
    let fail = Arc::new(AtomicBool::new(false));
    let (s_cb, f_cb) = (streams.clone(), fail.clone());
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(move |h| {
        if f_cb.load(Ordering::Acquire) {
            return Err("audio service down".to_string());
        }
        let s = FakeStream::new(Some(h));
        s_cb.lock().unwrap().push(s.clone());
        Ok(s)
    })));
    let got = Arc::new(AtomicI32::new(0));
    let count = |got: &Arc<AtomicI32>| -> PcmHandler {
        let g = got.clone();
        Arc::new(move |_, _, _, _| {
            g.fetch_add(1, Ordering::AcqRel);
        })
    };
    hub.subscribe(count(&got)).unwrap();
    hub.set_suspended(true, 0);
    assert!(hub.suspended() && !hub.running());
    assert!(streams.lock().unwrap()[0].disposed.load(Ordering::Acquire));
    assert!(!hub.check_health(100_000));
    hub.subscribe(count(&got)).unwrap();
    assert_eq!(1, streams.lock().unwrap().len(), "nothing opens while suspended");

    fail.store(true, Ordering::Release);
    hub.set_suspended(false, 100_000);
    assert!(!hub.running());
    fail.store(false, Ordering::Release);
    assert!(hub.check_health(102_000), "a failed reopen is retried");
    assert!(hub.running());
    streams.lock().unwrap()[1].push();
    assert_eq!(2, got.load(Ordering::Acquire), "both subscribers hear the new stream");

    hub.set_suspended(true, 110_000);
    hub.set_suspended(false, 120_000);
    assert!(hub.running(), "a working device reopens at once");
}

#[test]
fn a_finished_source_closes_its_stream_and_keeps_queued_speech() {
    let _why = br_testwhy::why!("K4: closing the audio streams on a long pause must not lose speech recorded before it; finish() closes the stream and the queue, queued segments are still handed out, then the transcribe thread ends");
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub.clone()),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    src.enqueue_segment_for_test(SpeechSegment {
        samples: vec![0.25f32; 16_000],
        start_qpc_100ns: 7,
        duration_ms: 1000,
        app: String::new(),
    });
    assert!(hub.running());
    src.finish();
    assert!(!hub.running());
    let seg = src.recv_timeout(Duration::from_millis(1)).unwrap().expect("queued speech");
    assert_eq!((7, 16_000), (seg.start_qpc_100ns, seg.samples.len()));
    assert!(src.recv_timeout(Duration::from_millis(1)).is_err(), "closed when empty");
    src.stop();
}

#[test]
fn audio_streams_close_only_after_a_lasting_pause() {
    let _why = br_testwhy::why!("K4: the microphone stayed open for the whole pause or lock; streams close after AUDIO_PAUSE_CLOSE_MS and a short pause does not close and reopen them");
    use br_agent::host::AgentHost;
    let at = std::sync::atomic::AtomicI64::new(0);
    let state = |paused, now| AgentHost::audio_pause_state(&at, paused, now);
    let limit = AgentHost::AUDIO_PAUSE_CLOSE_MS;
    assert_eq!((false, false), state(false, 1_000));
    assert_eq!((true, false), state(true, 1_000));
    assert_eq!((true, false), state(true, 1_000 + limit - 1));
    assert_eq!((false, false), state(false, 1_000 + limit));
    assert_eq!((true, false), state(true, 2_000 + limit), "a new pause starts a new wait");
    assert_eq!((true, true), state(true, 2_000 + 2 * limit));
    assert_eq!((false, false), state(false, 2_000 + 2 * limit));
}

#[test]
fn a_resting_session_meter_keeps_replay_sound_muted() {
    let _why = br_testwhy::why!("PRIVACY / K4: the session meter rests while the audio streams are closed; until it has looked again after a resume a denied app may be playing, so denied_now stays set");
    let meter = br_agent::audio::SessionMeter::for_test();
    assert!(!meter.denied_now());
    meter.set_idle(false);
    assert!(!meter.denied_now());
    meter.set_idle(true);
    assert!(meter.denied_now());
    meter.set_idle(false);
    assert!(meter.denied_now(), "until the first look");
    meter.note_denied(1, None);
    assert!(!meter.denied_now());
}

#[test]
fn loopback_without_subscribers_is_not_restarted() {
    let _why = br_testwhy::why!("documented: LoopbackHub::check_health must not open a WASAPI loopback stream when no subscribers are registered (agents.md 3.2)");
    let opens = Arc::new(AtomicI32::new(0));
    let o_cb = opens.clone();
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(move |h| {
        o_cb.fetch_add(1, Ordering::AcqRel);
        let s = FakeStream::new(Some(h));
        s.ended.store(true, Ordering::Release);
        Ok(s)
    })));
    assert!(!hub.check_health(10_000));
    assert_eq!(0, opens.load(Ordering::Acquire));
}

fn tone_16k(samples: usize, amp: f32) -> Vec<f32> {
    (0..samples)
        .map(|i| amp * (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 16_000.0).sin())
        .collect()
}

#[test]
fn segmenter_emits_speech_and_ignores_silence() {
    let _why = br_testwhy::why!("documented: SpeechSegmenter ignores pure silence and emits speech segments with accurate start_qpc_100ns and duration after trailing silence (agents.md 3.2)");
    let mut seg = SpeechSegmenter::new(Arc::new(|| 30));
    let mut outp: Vec<SpeechSegment> = Vec::new();
    let mut t = 0i64;
    let feed = |seg: &mut SpeechSegmenter, t: &mut i64, outp: &mut Vec<SpeechSegment>, s: &[f32]| {
        seg.push(s, *t, outp);
        *t += (s.len() as i64) * 10_000_000 / 16_000;
    };
    feed(&mut seg, &mut t, &mut outp, &vec![0.0f32; 16_000 * 2]);
    feed(&mut seg, &mut t, &mut outp, &tone_16k(16_000 * 2, 0.3));
    feed(&mut seg, &mut t, &mut outp, &vec![0.0f32; 16_000]);
    assert_eq!(0, outp.len());
    feed(&mut seg, &mut t, &mut outp, &vec![0.0f32; 16_000 * 3 / 2]);
    assert_eq!(1, outp.len());
    let s0 = &outp[0];
    assert!(
        (2000..=2700).contains(&s0.duration_ms),
        "duration_ms={}",
        s0.duration_ms
    );
    assert!(
        (18_000_000..=20_000_000).contains(&s0.start_qpc_100ns),
        "start_qpc_100ns={}",
        s0.start_qpc_100ns
    );
    feed(&mut seg, &mut t, &mut outp, &vec![0.0f32; 16_000 * 5]);
    assert_eq!(1, outp.len());
}

#[test]
fn segmenter_cuts_at_max_length() {
    let _why = br_testwhy::why!("documented: SpeechSegmenter splits continuous speech at audio.maxSegmentSeconds and flushes remaining audio on flush() (agents.md 3.2)");
    let mut seg = SpeechSegmenter::new(Arc::new(|| 5));
    let mut outp: Vec<SpeechSegment> = Vec::new();
    let tone = tone_16k(16_000 * 12, 0.3);
    seg.push(&tone, 0, &mut outp);
    assert_eq!(2, outp.len());
    assert!(outp.iter().all(|s| s.duration_ms <= 5000));
    seg.flush(&mut outp);
    assert_eq!(3, outp.len());
}

#[test]
fn resampler_48k_stereo_int16_to_16k_mono() {
    let _why = br_testwhy::why!("documented: Resampler converts WASAPI 48 kHz stereo int16 PCM to 16 kHz mono f32 for Whisper and zeroes silent-flagged buffers (agents.md 3.2)");
    let mut r = br_agent::audio::Resampler::new(br_agent::audio::PcmFormat {
        sample_rate: 48_000,
        channels: 2,
        is_float: false,
        bits_per_sample: 16,
    });
    let mut pcm = vec![0u8; 4800 * 4];
    for i in 0..4800usize {
        let v = (10_000.0 * (i as f64 * 2.0 * std::f64::consts::PI * 440.0 / 48_000.0).sin())
            as i16;
        let bytes = v.to_le_bytes();
        pcm[i * 4..i * 4 + 2].copy_from_slice(&bytes);
        pcm[i * 4 + 2..i * 4 + 4].copy_from_slice(&bytes);
    }
    let mut output: Vec<f32> = Vec::new();
    r.process(&pcm[..2401 * 4], 2401, false, &mut output);
    r.process(&pcm[2401 * 4..], 4800 - 2401, false, &mut output);
    assert_eq!(1600, output.len());
    let max = output.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    assert!((0.25..=0.32).contains(&max), "max={max}");
    let mut silent: Vec<f32> = Vec::new();
    r.process(&pcm, 4800, true, &mut silent);
    assert!(silent.iter().all(|&v| v == 0.0));
}

#[test]
fn replay_audio_gate_skips_only_near_silence() {
    let _why = br_testwhy::why!("documented: AudioReplayEncoder::is_near_silent_16 treats only |sample| <= 64 as near-silent so quiet speech is still encoded into replay (agents.md 3.2)");
    let quiet: [i16; 6] = [0, 12, -40, 64, -64, 3];
    let loud: [i16; 5] = [0, 12, -40, 65, 3];
    let quiet_bytes: Vec<u8> = quiet.iter().flat_map(|s| s.to_le_bytes()).collect();
    let loud_bytes: Vec<u8> = loud.iter().flat_map(|s| s.to_le_bytes()).collect();
    assert!(AudioReplayEncoder::is_near_silent_16(&quiet_bytes));
    assert!(!AudioReplayEncoder::is_near_silent_16(&loud_bytes));
    assert!(AudioReplayEncoder::is_near_silent_16(&[]));
}

#[test]
fn not_found_maps_to_no_audio_device() {
    let _why = br_testwhy::why!("A5 (7ee9cb9): ERROR_NOT_FOUND (0x80070490) from GetDefaultAudioEndpoint must map to NO_AUDIO_DEVICE for clean UI status instead of raw HRESULT errors");
    use br_agent::audio::{NO_AUDIO_DEVICE, map_endpoint_error};
    use windows::core::HRESULT;
    assert_eq!(NO_AUDIO_DEVICE, map_endpoint_error(HRESULT(0x8007_0490_u32 as i32)));
    let other = map_endpoint_error(HRESULT(0x8000_4005_u32 as i32));
    assert_ne!(NO_AUDIO_DEVICE, other);
    assert!(other.starts_with("GetDefaultAudioEndpoint: "), "{other}");
}

#[test]
fn mic_no_device_error_is_logged_once() {
    let _why = br_testwhy::why!("A5 (7ee9cb9): missing mic or render device must log once on disconnect and once on recovery instead of flooding the log every retry");
    use br_agent::audio::audio_devices::{DeviceSource, device_log_due};
    let mut flag = false;
    let mut lines = Vec::new();
    for now in [true, true, true, false, false, true] {
        if let Some(l) = device_log_due(DeviceSource::Mic, flag, now) {
            lines.push(l);
        }
        flag = now;
    }
    assert_eq!(
        vec![
            "microphone: no recording device; transcription waits for one",
            "microphone: recording device back",
            "microphone: no recording device; transcription waits for one",
        ],
        lines
    );
    assert_eq!(
        Some("system audio: no active output device, nothing to record"),
        device_log_due(DeviceSource::System, false, true)
    );
    assert_eq!(None, device_log_due(DeviceSource::System, true, true));
}

#[test]
fn render_device_count_decoding() {
    let _why = br_testwhy::why!("A5 (7ee9cb9): RenderDevices::from_raw must decode NOT_POLLED, UNAVAILABLE, and active render device counts for Audio status reporting");
    use br_agent::audio::audio_devices::{NOT_POLLED, RenderDevices, UNAVAILABLE};
    assert_eq!(RenderDevices::Unknown, RenderDevices::from_raw(NOT_POLLED));
    assert_eq!(RenderDevices::Unavailable, RenderDevices::from_raw(UNAVAILABLE));
    assert_eq!(RenderDevices::Count(0), RenderDevices::from_raw(0));
    assert_eq!(Some(2), RenderDevices::from_raw(2).count());
    assert_eq!(None, RenderDevices::from_raw(UNAVAILABLE).count());
    assert_eq!(None, RenderDevices::from_raw(NOT_POLLED).count());
}

#[test]
fn is_filler_normalises_punctuation_and_case() {
    let _why = br_testwhy::why!("A2 (484ce15): Whisper hallucinated filler phrases on short clips; is_filler must normalize punctuation/case and drop known fillers and Amara credits (agents.md 3.2)");
    assert_eq!("thank you", Transcriber::normalize_transcript("  Thank   you. "));
    assert_eq!("", Transcriber::normalize_transcript("\u{266A} ... \u{266A}"));
    for t in ["You", "Thank you.", "What?", "(Music)", "[Music]", "OK!", "\u{266A}\u{266A}", "..."] {
        assert!(Transcriber::is_filler(t, 1_800, 1_800), "{t:?} should be filler");
    }
    assert!(Transcriber::is_filler(
        "Subtitles by the Amara.org community",
        3_000,
        i64::MAX
    ));
    assert!(!Transcriber::is_filler("Thank you, see you tomorrow.", 1_800, 1_800));
    assert!(!Transcriber::is_filler("hello", 1_800, 1_800));
}

#[test]
fn filler_words_inside_long_speech_are_kept() {
    let _why = br_testwhy::why!("A2 (484ce15): filler filter must keep short phrases inside long VAD-confirmed speech while still dropping them when clip or VAD speech is short (agents.md 3.2)");
    assert!(!Transcriber::is_filler("Thank you.", 12_000, 9_000));
    assert!(Transcriber::is_filler("Thank you.", 12_000, 1_500));
    assert!(Transcriber::is_filler("Thank you.", 4_000, 9_000));
}

#[test]
fn segment_under_1_5_s_is_too_short_to_send() {
    let _why = br_testwhy::why!("A2 (484ce15): segments shorter than 1.5 s (1500 ms) are dropped before calling Whisper to avoid short-clip hallucinations (agents.md 3.2)");
    assert!(Transcriber::too_short_to_send(0));
    assert!(Transcriber::too_short_to_send(1_499));
    assert!(!Transcriber::too_short_to_send(1_500));
    assert!(!Transcriber::too_short_to_send(30_000));
}

#[test]
fn filler_on_short_clip_is_dropped() {
    let _why = br_testwhy::why!("A2 (484ce15): Transcriber must drop short-clip Whisper filler outputs and increment tr.filler() without storing them while keeping real transcripts");
    let store = FakeStore::new();
    let transcribes = Arc::new(AtomicI32::new(0));
    let tr_c = transcribes.clone();
    let backend = FakeBackend::new(move |_, _, _, _| {
        let n = tr_c.fetch_add(1, Ordering::AcqRel);
        Ok(TranscribeResult {
            speech: true,
            text: (if n == 0 { "Thank you." } else { "hello there" }).to_string(),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 0,
        })
    });
    let mut spk = Speaker::new();
    let src = TranscriptSource::new(
        "system",
        Some(spk.hub.clone()),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| AudioVerdict {
            gate: AudioGate::Allowed,
            app: "notepad".to_string(),
            epoch: 0,
            hwnd: 0,
        }),
    )
    .unwrap();
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(400)),
            Duration::from_millis(300),
            300,
        )
        .with_batch_idle(0),
    );
    let cts = CancelSource::new();
    let tr_bg = tr.clone();
    let src_bg = src.clone();
    let tok = cts.token();
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));

    spk.play(true, 1500);
    spk.play(false, 2200);
    assert!(until(|| tr.filler() == 1, Duration::from_secs(5)));
    spk.play(true, 1500);
    spk.play(false, 2200);
    assert!(until(
        || !store.inner.lock().unwrap().audio.is_empty(),
        Duration::from_secs(5)
    ));
    cts.cancel();
    handle.join().unwrap();

    let audio = &store.inner.lock().unwrap().audio;
    assert_eq!(1, audio.len());
    assert_eq!("hello there", audio.values().next().unwrap().text);
    assert_eq!(1, tr.filler());
    assert_eq!(2, transcribes.load(Ordering::Acquire));
}

fn feed_16k(seg: &mut SpeechSegmenter, t: &mut i64, outp: &mut Vec<SpeechSegment>, s: &[f32]) {
    seg.push(s, *t, outp);
    *t += (s.len() as i64) * 10_000_000 / 16_000;
}

#[test]
fn segmenter_keeps_speech_across_a_1_5_s_pause() {
    let _why = br_testwhy::why!("A1 (e2aefb5): SpeechSegmenter must keep continuous speech in one segment across pauses up to 1.5 s (agents.md 3.2)");
    let mut seg = SpeechSegmenter::new(Arc::new(|| 30));
    let mut outp: Vec<SpeechSegment> = Vec::new();
    let mut t = 0i64;
    feed_16k(&mut seg, &mut t, &mut outp, &vec![0.0f32; 16_000]);
    feed_16k(&mut seg, &mut t, &mut outp, &tone_16k(16_000 * 2, 0.3));
    feed_16k(&mut seg, &mut t, &mut outp, &vec![0.0f32; 16_000 * 3 / 2]);
    feed_16k(&mut seg, &mut t, &mut outp, &tone_16k(16_000 * 2, 0.3));
    feed_16k(&mut seg, &mut t, &mut outp, &vec![0.0f32; 16_000 * 5 / 2]);
    assert_eq!(1, outp.len());
    assert!(
        (5_500..=6_200).contains(&outp[0].duration_ms),
        "duration_ms={}",
        outp[0].duration_ms
    );
}

#[test]
fn segmenter_ends_after_2_s_of_silence() {
    let _why = br_testwhy::why!("A1 (e2aefb5): SpeechSegmenter must end a speech segment at 2.0 s of trailing silence and not cut early at 1.9 s (agents.md 3.2)");
    let mut seg = SpeechSegmenter::new(Arc::new(|| 30));
    let mut outp: Vec<SpeechSegment> = Vec::new();
    let mut t = 0i64;
    feed_16k(&mut seg, &mut t, &mut outp, &vec![0.0f32; 16_000]);
    feed_16k(&mut seg, &mut t, &mut outp, &tone_16k(16_000 * 2, 0.3));
    feed_16k(&mut seg, &mut t, &mut outp, &vec![0.0f32; 16_000 * 19 / 10]);
    assert_eq!(0, outp.len(), "1.9 s of silence must not end the segment");
    feed_16k(&mut seg, &mut t, &mut outp, &vec![0.0f32; 16_000 / 5]);
    assert_eq!(1, outp.len());
    let tail = outp[0].duration_ms - 2_200;
    assert!((0..=220).contains(&tail), "duration_ms={}", outp[0].duration_ms);
}

#[test]
fn queue_is_bounded_by_120_s_of_audio() {
    let _why = br_testwhy::why!("A1 (e2aefb5): TranscriptSource queue is bounded to 120 s of audio and evicts + zeroes the oldest segment once exceeded (agents.md 3.2)");
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    let seg = |i: i64, ms: i32| SpeechSegment {
        samples: vec![0.1f32; 160],
        start_qpc_100ns: i,
        duration_ms: ms,
        app: String::new(),
    };
    for i in 0..4 {
        assert!(src.enqueue_segment_for_test(seg(i, 30_000)).is_none());
    }
    let (old, len) = src
        .enqueue_segment_for_test(seg(4, 10_000))
        .expect("over 120 s must evict the oldest");
    assert_eq!(0, old.start_qpc_100ns);
    assert_eq!(160, len);
    assert!(old.samples.is_empty());
    assert_eq!(1, src.evicted());
    assert!(src.enqueue_segment_for_test(seg(5, 30_000)).is_some());
    assert_eq!(2, src.evicted());
    assert_eq!(Some((2, 30_000)), src.peek_front_meta());
}

#[test]
fn join_pieces_has_exact_capacity_and_300_ms_gaps() {
    let _why = br_testwhy::why!("PRIVACY / A1 (e2aefb5): join_pieces must allocate exact capacity with 300 ms silence gaps so Pcm::wipe zeroes the entire backing allocation");
    let a = SpeechSegment {
        samples: vec![0.5f32; 1_000],
        start_qpc_100ns: 0,
        duration_ms: 62,
        app: String::new(),
    };
    let b = SpeechSegment {
        samples: vec![0.25f32; 500],
        start_qpc_100ns: 1_000_000,
        duration_ms: 31,
        app: String::new(),
    };
    let mut joined = Transcriber::join_pieces(&[&a, &b]);
    let n = 1_000 + Transcriber::COALESCE_SILENCE_SAMPLES + 500;
    assert_eq!(n, joined.len());
    assert_eq!(n, joined.capacity());
    assert!(joined[..1_000].iter().all(|&x| x == 0.5));
    assert!(joined[1_000..1_000 + 4_800].iter().all(|&x| x == 0.0));
    assert!(joined[1_000 + 4_800..].iter().all(|&x| x == 0.25));
    let cap = joined.capacity();
    Pcm::wipe(&mut joined);
    assert!(joined.is_empty());
    // SAFETY: `Pcm::wipe` wrote zero bytes across all `cap` `f32` elements of `joined`'s live allocation before `clear()`.
    unsafe {
        let raw = std::slice::from_raw_parts(joined.as_ptr(), cap);
        assert!(raw.iter().all(|&x| x == 0.0), "joined PCM was not zeroed");
    }
}

fn run_join_case(segs: Vec<SpeechSegment>, rows: usize) -> (Vec<usize>, Vec<br_contracts::NewAudioCapture>) {
    let store = FakeStore::new();
    let lens = Arc::new(Mutex::new(Vec::<usize>::new()));
    let release = Arc::new(AtomicBool::new(false));
    let (lens_cb, rel_cb) = (lens.clone(), release.clone());
    let backend = FakeBackend::new(move |pcm, _, _, _| {
        let n = {
            let mut g = lens_cb.lock().unwrap();
            g.push(pcm.len());
            g.len()
        };
        if n == 1 {
            while !rel_cb.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(TranscribeResult {
            speech: true,
            text: format!("words number {n}"),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 0,
        })
    });
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    src.note_guard(
        0,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "teams".to_string(),
            epoch: 0,
            hwnd: 0,
        },
    );
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(200)),
            Duration::from_millis(300),
            300,
        )
        .with_batch_idle(0),
    );
    let mut it = segs.into_iter();
    src.enqueue_segment(it.next().unwrap());
    let cts = CancelSource::new();
    let (tr_bg, src_bg, tok) = (tr.clone(), src.clone(), cts.token());
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));
    assert!(until(|| lens.lock().unwrap().len() == 1, Duration::from_secs(5)));
    for s in it {
        src.enqueue_segment(s);
    }
    release.store(true, Ordering::Release);
    assert!(until(
        || store.inner.lock().unwrap().audio.len() == rows,
        Duration::from_secs(10)
    ));
    cts.cancel();
    handle.join().unwrap();
    let got = lens.lock().unwrap().clone();
    let stored = store.inner.lock().unwrap().audio.values().cloned().collect();
    (got, stored)
}

fn five_s_segment(start: i64) -> SpeechSegment {
    SpeechSegment {
        samples: vec![0.2f32; 80_000],
        start_qpc_100ns: start,
        duration_ms: 5_000,
        app: String::new(),
    }
}

#[test]
fn transcriber_joins_queued_segments_up_to_max_segment() {
    let _why = br_testwhy::why!("A1 (e2aefb5): when transcription falls behind, Transcriber coalesces queued segments up to maxSegmentSeconds with the first piece's timestamp (agents.md 3.2)");
    let base = OutputCapture::qpc_100ns(qpc()) - 900_000_000;
    let step = 75_000_000;
    let segs: Vec<SpeechSegment> = (0..8).map(|i| five_s_segment(base + i * step)).collect();
    let (lens, rows) = run_join_case(segs, 3);
    let joined = 5 * 80_000 + 4 * Transcriber::COALESCE_SILENCE_SAMPLES;
    let rest = 2 * 80_000 + Transcriber::COALESCE_SILENCE_SAMPLES;
    assert_eq!(vec![80_000, joined, rest], lens);
    let row = rows
        .iter()
        .find(|r| r.duration_ms == 4 * 7_500 + 5_000)
        .expect("joined row spans the pieces");
    let off = (row.ts - Transcriber::qpc_to_wall(base + step)).num_milliseconds();
    assert!(off.abs() < 1_000, "row ts off by {off} ms");
}

#[test]
fn transcriber_waits_to_fill_a_window_and_skips_silence() {
    let _why = br_testwhy::why!("2026-12-19 wrong-language transcript: Whisper guessed the language from a 2 s clip; Transcriber now waits up to the idle gap for more speech so one window carries enough audio, and a window with no sound is never sent");
    let lens = Arc::new(Mutex::new(Vec::<usize>::new()));
    let lens_cb = lens.clone();
    let backend = FakeBackend::new(move |pcm, _, _, _| {
        lens_cb.lock().unwrap().push(pcm.len());
        Ok(TranscribeResult {
            speech: true,
            text: "words".to_string(),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 0,
        })
    });
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    src.note_guard(
        0,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "teams".to_string(),
            epoch: 0,
            hwnd: 0,
        },
    );
    let store = FakeStore::new();
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(200)),
            Duration::from_millis(300),
            100,
        )
        .with_batch_idle(600),
    );
    let base = OutputCapture::qpc_100ns(qpc()) - 900_000_000;
    let cts = CancelSource::new();
    let (tr_bg, src_bg, tok) = (tr.clone(), src.clone(), cts.token());
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));
    src.enqueue_segment(five_s_segment(base));
    thread::sleep(Duration::from_millis(250));
    assert!(lens.lock().unwrap().is_empty(), "sent before the idle gap ended");
    src.enqueue_segment(five_s_segment(base + 70_000_000));
    assert!(until(|| lens.lock().unwrap().len() == 1, Duration::from_secs(5)));
    assert_eq!(
        vec![2 * 80_000 + Transcriber::COALESCE_SILENCE_SAMPLES],
        *lens.lock().unwrap()
    );
    let mut quiet = five_s_segment(base + 300_000_000);
    quiet.samples.fill(0.0);
    src.enqueue_segment(quiet);
    thread::sleep(Duration::from_millis(1_200));
    assert_eq!(1, lens.lock().unwrap().len(), "silent window reached the worker");
    cts.cancel();
    handle.join().unwrap();
}

#[test]
fn transcriber_does_not_join_across_a_10_s_gap() {
    let _why = br_testwhy::why!("A1 (e2aefb5): Transcriber must not coalesce queued segments separated by more than a 10 s silence gap (agents.md 3.2)");
    let base = OutputCapture::qpc_100ns(qpc()) - 900_000_000;
    let step = 50_000_000 + 110_000_000;
    let segs: Vec<SpeechSegment> = (0..3).map(|i| five_s_segment(base + i * step)).collect();
    let (lens, rows) = run_join_case(segs, 3);
    assert_eq!(vec![80_000, 80_000, 80_000], lens);
    assert!(rows.iter().all(|r| r.duration_ms == 5_000));
}

#[test]
fn joined_window_never_exceeds_30_s_of_samples() {
    let _why = br_testwhy::why!("S19 Optiplex ce0d0ea: worker transcribe input reached 2,405,120 B (37.6 s) because take_batch counted speech duration_ms but not the 300 ms gaps join_pieces adds; a window is now capped at 480,000 samples and the rest waits for the next window");
    let base = OutputCapture::qpc_100ns(qpc()) - 900_000_000;
    let step = 40_000_000;
    let segs: Vec<SpeechSegment> = (0..9)
        .map(|i| SpeechSegment {
            samples: vec![0.2f32; 57_600],
            start_qpc_100ns: base + i * step,
            duration_ms: 3_600,
            app: String::new(),
        })
        .collect();
    let (lens, _) = run_join_case(segs, 3);
    let full = 7 * 57_600 + 6 * Transcriber::COALESCE_SILENCE_SAMPLES;
    assert_eq!(vec![57_600, full, 57_600], lens);
    assert!(lens.iter().all(|&n| n <= Transcriber::WHISPER_WINDOW_SAMPLES));
}

fn queue_test_source() -> Arc<TranscriptSource> {
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap()
}

fn queued_30_s(i: i64) -> SpeechSegment {
    SpeechSegment {
        samples: vec![0.1f32; 16],
        start_qpc_100ns: i,
        duration_ms: 30_000,
        app: String::new(),
    }
}

#[test]
fn audio_waits_while_whisper_loads_and_catches_up_after() {
    let _why = br_testwhy::why!("S19 Optiplex ce0d0ea: after each worker restart Whisper took about 80 s to load and the 120 s queue cap dropped audio and raised the audio-dropping banner; while Whisper loads the queue holds up to 300 s, drops then do not count as loss, and the 120 s cap returns once the backlog is caught up");
    let src = queue_test_source();
    let now = 1_000_000i64;
    src.note_model_loading(true);
    for i in 0..10 {
        assert!(
            src.enqueue_segment_at(queued_30_s(i), now).is_none(),
            "segment {i} dropped while Whisper loads"
        );
    }
    assert!(src.enqueue_segment_at(queued_30_s(10), now).is_some(), "300 s bound");
    assert_eq!(1, src.evicted());
    assert_eq!(30_000, src.dropped_ms());
    assert_eq!(Some(0.0), src.loss_share_at(now), "a drop during the load must not raise the banner");
    src.note_model_loading(false);
    assert!(src.backlog_held(), "catch-up keeps the raised cap");
    for _ in 0..5 {
        assert!(src.try_recv().is_some());
    }
    assert!(src.enqueue_segment_at(queued_30_s(11), now).is_none(), "catch-up dropped audio");
    for _ in 0..4 {
        assert!(src.try_recv().is_some());
    }
    assert!(src.enqueue_segment_at(queued_30_s(12), now).is_none());
    assert!(!src.backlog_held(), "under 120 s the backlog is caught up");
    assert!(src.enqueue_segment_at(queued_30_s(13), now).is_none());
    assert!(src.enqueue_segment_at(queued_30_s(14), now).is_some(), "120 s cap is back");
    assert!(src.loss_share_at(now).unwrap() > 0.0);

    let starting = queue_test_source();
    starting.set_worker_warming(Arc::new(|| true));
    for i in 0..10 {
        assert!(
            starting.enqueue_segment_at(queued_30_s(i), now).is_none(),
            "segment {i} dropped while the worker starts"
        );
    }
}

#[test]
fn transcriber_marks_the_source_while_whisper_loads() {
    let _why = br_testwhy::why!("S19 Optiplex ce0d0ea: the 'Model loading' reply must switch the source to the raised load cap so audio waits instead of being dropped at 120 s");
    let calls = Arc::new(AtomicI32::new(0));
    let calls_cb = calls.clone();
    let backend = FakeBackend::new(move |_, _, _, _| {
        calls_cb.fetch_add(1, Ordering::AcqRel);
        Err(WorkerError::Reply("Model loading: whisper-base.".to_string()))
    });
    let src = queue_test_source();
    src.note_guard(
        0,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "teams".to_string(),
            epoch: 0,
            hwnd: 0,
        },
    );
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(|| None),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(200)),
            Duration::from_millis(300),
            100,
        )
        .with_batch_idle(0),
    );
    let base = OutputCapture::qpc_100ns(qpc()) - 900_000_000;
    src.enqueue_segment(five_s_segment(base));
    let cts = CancelSource::new();
    let (tr_bg, src_bg, tok) = (tr.clone(), src.clone(), cts.token());
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));
    assert!(until(|| calls.load(Ordering::Acquire) >= 1, Duration::from_secs(5)));
    assert!(until(|| src.backlog_held(), Duration::from_secs(2)));
    for i in 0..8 {
        assert!(src.enqueue_segment_for_test(queued_30_s(i)).is_none(), "segment {i} dropped");
    }
    cts.cancel();
    handle.join().unwrap();
}

#[test]
fn joined_buffer_is_exact_size_and_wiped() {
    let _why = br_testwhy::why!("PRIVACY / A1 (953f47b): joined PCM buffer must not over-allocate throwaway spare capacity and must be fully zeroed by Pcm::wipe");
    let a = SpeechSegment {
        samples: vec![0.5f32; 1000],
        start_qpc_100ns: 0,
        duration_ms: 62,
        app: String::new(),
    };
    let b = SpeechSegment {
        samples: vec![-0.5f32; 700],
        start_qpc_100ns: 1_000_000,
        duration_ms: 43,
        app: String::new(),
    };
    let mut joined = Transcriber::join_pieces(&[&a, &b]);
    let n = 1000 + Transcriber::COALESCE_SILENCE_SAMPLES + 700;
    assert_eq!(n, joined.len());
    assert_eq!(n, joined.capacity(), "joined buffer must not over-allocate");
    assert!(joined[1000..1000 + Transcriber::COALESCE_SILENCE_SAMPLES]
        .iter()
        .all(|&x| x == 0.0));
    Pcm::wipe(&mut joined);
    assert!(joined.is_empty());
    // SAFETY: `Pcm::wipe` zeroed all `n` `f32` elements of `joined`'s live allocation (capacity == `n`) before `clear()`.
    let raw = unsafe { std::slice::from_raw_parts(joined.as_ptr(), n) };
    assert!(raw.iter().all(|&x| x == 0.0), "joined PCM was not wiped");
}

#[test]
fn loss_window_needs_a_minute_of_speech() {
    let _why = br_testwhy::why!("A3 (80bcca5): AudioLossWindow::share must return None until at least 60 s of speech is produced so brief spikes do not trigger false warnings (agents.md 3.2)");
    let mut w = AudioLossWindow::new();
    w.note_produced(0, 59_000);
    w.note_dropped(0, 59_000);
    assert_eq!(None, w.share(1_000));
    w.note_produced(2_000, 1_000);
    let p = w.share(2_000).expect("a minute of speech is enough to judge");
    assert!((p - 59.0 / 60.0).abs() < 1e-9);
}

#[test]
fn loss_window_forgets_after_10_minutes() {
    let _why = br_testwhy::why!("A3 (80bcca5): AudioLossWindow must expire entries older than 10 minutes so the audio-dropping warning clears after recovery (agents.md 3.2)");
    let mut w = AudioLossWindow::new();
    w.note_produced(0, 120_000);
    w.note_dropped(0, 60_000);
    w.note_produced(5 * 60_000, 120_000);
    let p = w.share(5 * 60_000).unwrap();
    assert!((p - 0.25).abs() < 1e-9);
    let p = w.share(10 * 60_000).unwrap();
    assert_eq!(0.0, p);
    assert_eq!(None, w.share(30 * 60_000));
}

#[test]
fn loss_share_counts_queue_drops_not_guard_blocks() {
    let _why = br_testwhy::why!("A3 (80bcca5): TranscriptSource loss share must track queue-eviction drops rather than guardrail privacy blocks (agents.md 3.2)");
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    let now = 1_000_000i64;
    for i in 0..4i64 {
        let _ = src.enqueue_segment_at(
            SpeechSegment {
                samples: vec![0.1f32; 16],
                start_qpc_100ns: i,
                duration_ms: 15_000,
                app: String::new(),
            },
            now,
        );
    }
    assert_eq!(0, src.dropped_ms());
    assert_eq!(Some(0.0), src.loss_share_at(now));
    for i in 4..9i64 {
        let _ = src.enqueue_segment_at(
            SpeechSegment {
                samples: vec![0.1f32; 16],
                start_qpc_100ns: i,
                duration_ms: 15_000,
                app: String::new(),
            },
            now,
        );
    }
    assert_eq!(1, src.evicted());
    assert_eq!(15_000, src.dropped_ms());
    let p = src.loss_share_at(now).unwrap();
    assert!((p - 15.0 / 135.0).abs() < 1e-9, "share {p}");
}

#[test]
fn dropping_flag_has_hysteresis() {
    let _why = br_testwhy::why!("A3 (80bcca5): audio-dropping warning turns on at >= 20% loss and clears only below 10% to prevent banner flicker (agents.md 3.2)");
    assert!(!AudioLossWindow::dropping_next(false, Some(0.15)));
    assert!(AudioLossWindow::dropping_next(false, Some(0.20)));
    assert!(AudioLossWindow::dropping_next(true, Some(0.15)));
    assert!(AudioLossWindow::dropping_next(true, Some(0.10)));
    assert!(!AudioLossWindow::dropping_next(true, Some(0.09)));
    assert!(!AudioLossWindow::dropping_next(true, None));
    assert!(!AudioLossWindow::dropping_next(false, None));
}

#[test]
fn model_missing_is_logged_once_per_source() {
    let _why = br_testwhy::why!("A4 (7fb6df6): missing speech model spammed a log line on every audio segment; note_model_missing must return true only once per source");
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    assert!(src.note_model_missing());
    assert!(!src.note_model_missing());
}

fn verdict(gate: AudioGate, app: &str, epoch: i64, hwnd: isize) -> AudioVerdict {
    AudioVerdict {
        gate,
        app: app.to_string(),
        epoch,
        hwnd,
    }
}

const SEC: i64 = 10_000_000;

#[test]
fn unknown_is_resolved_by_a_later_scan_of_the_same_window() {
    let _why = br_testwhy::why!("PRIVACY / A6 (d014279): an Unknown span resolves to Allowed only if a later scan of the same HWND allows it; focus switch to another window fails closed as Blocked");
    let mut t = AudioGuardTimeline::new();
    t.note(0, verdict(AudioGate::Allowed, "notepad", 1, 10));
    t.note(SEC, verdict(AudioGate::Unknown, "chrome", 2, 20));
    t.note(2 * SEC, verdict(AudioGate::Allowed, "chrome", 3, 20));
    let spans = t.spans(SEC, 2 * SEC);
    assert_eq!(1, spans.len());
    assert_eq!(AudioGate::Allowed, spans[0].gate);
    assert_eq!("chrome", spans[0].app);

    let mut t = AudioGuardTimeline::new();
    t.note(0, verdict(AudioGate::Allowed, "notepad", 1, 10));
    t.note(SEC, verdict(AudioGate::Unknown, "chrome", 2, 20));
    t.note(2 * SEC, verdict(AudioGate::Allowed, "notepad", 3, 10));
    assert_eq!(AudioGate::Blocked, t.spans(SEC, 2 * SEC)[0].gate);
}

#[test]
fn spans_split_a_segment_at_verdict_changes() {
    let _why = br_testwhy::why!("PRIVACY / A6 (d014279): AudioGuardTimeline::spans must split a speech segment at every allowed/blocked verdict change so only denied parts are cut (agents.md 3.2)");
    let mut t = AudioGuardTimeline::new();
    t.note(0, verdict(AudioGate::Allowed, "notepad", 1, 10));
    t.note(2 * SEC, verdict(AudioGate::Blocked, "KeePass", 2, 30));
    t.note(4 * SEC, verdict(AudioGate::Allowed, "notepad", 3, 10));
    let spans = t.spans(SEC, 6 * SEC);
    let gates: Vec<(AudioGate, i64, i64)> =
        spans.iter().map(|s| (s.gate, s.from, s.to)).collect();
    assert_eq!(
        vec![
            (AudioGate::Allowed, SEC, 2 * SEC),
            (AudioGate::Blocked, 2 * SEC, 4 * SEC),
            (AudioGate::Allowed, 4 * SEC, 6 * SEC),
        ],
        gates
    );
}

fn tone_segment(start: i64, secs: usize) -> SpeechSegment {
    SpeechSegment {
        samples: (0..secs * 16_000)
            .map(|i| 0.1 + (i % 100) as f32 * 0.001)
            .collect(),
        start_qpc_100ns: start,
        duration_ms: (secs * 1000) as i32,
        app: String::new(),
    }
}

#[test]
fn blocked_part_is_zeroed_and_only_allowed_parts_reach_the_worker() {
    let _why = br_testwhy::why!("PRIVACY / A6 (d014279): split_by_guard must zero blocked spans with 250 ms margin in the source PCM and emit only allowed pieces for transcription");
    let mut t = AudioGuardTimeline::new();
    t.note(0, verdict(AudioGate::Allowed, "notepad", 1, 10));
    t.note(4 * SEC, verdict(AudioGate::Blocked, "KeePass", 2, 30));
    t.note(6 * SEC, verdict(AudioGate::Allowed, "notepad", 3, 10));
    let mut seg = tone_segment(SEC, 9);
    let spans = t.spans(SEC, 10 * SEC);
    let split = Transcriber::split_by_guard(&mut seg, &spans);
    assert!(split.whole.is_none());
    assert_eq!(1, split.blocked_spans);
    assert_eq!(2_500, split.blocked_ms);
    let lens: Vec<usize> = split.pieces.iter().map(|p| p.samples.len()).collect();
    assert_eq!(vec![44_000, 60_000], lens);
    assert!(split.pieces.iter().all(|p| p.app == "notepad"));
    assert_eq!(SEC + (6 * SEC + SEC / 4 - SEC), split.pieces[1].start_qpc_100ns);
    let cut = &seg.samples[(3 * 16_000 - 4_000)..(5 * 16_000 + 4_000)];
    assert!(cut.iter().all(|&x| x == 0.0));
    assert!(split.pieces.iter().all(|p| p.samples.iter().all(|&x| x != 0.0)));
}

#[test]
fn short_allowed_piece_next_to_a_block_is_dropped() {
    let _why = br_testwhy::why!("PRIVACY / A6 (d014279): an allowed piece trimmed below 1.5 s adjacent to a blocked span must be treated as too short to send to Whisper");
    let mut t = AudioGuardTimeline::new();
    t.note(0, verdict(AudioGate::Allowed, "notepad", 1, 10));
    t.note(2 * SEC, verdict(AudioGate::Blocked, "KeePass", 2, 30));
    let mut seg = tone_segment(SEC, 5);
    let spans = t.spans(SEC, 6 * SEC);
    let split = Transcriber::split_by_guard(&mut seg, &spans);
    assert_eq!(1, split.pieces.len());
    assert_eq!(750, split.pieces[0].duration_ms);
    assert!(Transcriber::too_short_to_send(split.pieces[0].duration_ms));
}

#[test]
fn whole_allowed_segment_is_not_copied() {
    let _why = br_testwhy::why!("A6 (d014279): a segment whose entire span is allowed avoids copying PCM by returning split.whole with empty pieces");
    let mut t = AudioGuardTimeline::new();
    t.note(0, verdict(AudioGate::Allowed, "teams", 1, 10));
    let mut seg = tone_segment(SEC, 3);
    let spans = t.spans(SEC, 4 * SEC);
    let split = Transcriber::split_by_guard(&mut seg, &spans);
    assert_eq!(Some("teams".to_string()), split.whole);
    assert!(split.pieces.is_empty());
    assert!(seg.samples.iter().all(|&x| x != 0.0));
}

fn run_label_case(meter: Option<Arc<br_agent::audio::SessionMeter>>) -> br_contracts::NewAudioCapture {
    let store = FakeStore::new();
    let backend = FakeBackend::new(|_, _, _, _| {
        Ok(TranscribeResult {
            speech: true,
            text: "the quarterly numbers look fine".to_string(),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 4_000,
        })
    });
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    let base = OutputCapture::qpc_100ns(qpc()) - 600_000_000;
    src.note_guard(
        base - 10_000_000,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "brave".to_string(),
            epoch: 0,
            hwnd: 7,
        },
    );
    if let Some(m) = meter {
        src.set_session_meter(m);
    }
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(200)),
            Duration::from_millis(300),
            100,
        )
        .with_batch_idle(0),
    );
    src.enqueue_segment(five_s_segment(base));
    let cts = CancelSource::new();
    let (tr_bg, src_bg, tok) = (tr.clone(), src.clone(), cts.token());
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));
    assert!(until(
        || store.inner.lock().unwrap().audio.len() == 1,
        Duration::from_secs(10)
    ));
    cts.cancel();
    handle.join().unwrap();
    store.inner.lock().unwrap().audio.values().next().unwrap().clone()
}

#[test]
fn system_audio_is_labelled_by_the_loudest_session_not_the_window_in_front() {
    let _why = br_testwhy::why!("A7 (0cd8c6b): system audio transcripts must be labelled with the loudest WASAPI session app while recording the foreground app in fg_app (agents.md 3.2)");
    let meter = br_agent::audio::SessionMeter::for_test();
    let base = OutputCapture::qpc_100ns(qpc()) - 600_000_000;
    meter.note(base - 10_000_000, Some("teams"));
    let row = run_label_case(Some(meter));
    assert_eq!("teams", row.app);
    assert_eq!("brave", row.fg_app);
}

#[test]
fn system_audio_is_kept_out_while_a_denied_app_plays_behind_an_allowed_one() {
    let _why = br_testwhy::why!("PRIVACY / edaf4e3: system audio from a denied app playing behind an allowed foreground window leaked into transcripts; SessionMeter denied sessions must block it");
    let store = FakeStore::new();
    let backend = FakeBackend::new(|_, _, _, _| {
        Ok(TranscribeResult {
            speech: true,
            text: "the vault password is hunter2".to_string(),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 3,
            speech_ms: 4_000,
        })
    });
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    let base = OutputCapture::qpc_100ns(qpc()) - 600_000_000;
    src.note_guard(
        base - 10_000_000,
        AudioVerdict {
            gate: AudioGate::Allowed,
            app: "notepad".to_string(),
            epoch: 0,
            hwnd: 7,
        },
    );
    let meter = br_agent::audio::SessionMeter::for_test();
    meter.note(base - 10_000_000, Some("vault"));
    meter.note_denied(base - 10_000_000, Some("vault"));
    src.set_session_meter(meter);
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(Settings::default),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(200)),
            Duration::from_millis(300),
            100,
        )
        .with_batch_idle(0),
    );
    src.enqueue_segment(five_s_segment(base));
    let cts = CancelSource::new();
    let (tr_bg, src_bg, tok) = (tr.clone(), src.clone(), cts.token());
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));
    assert!(until(|| tr.blocked() == 1, Duration::from_secs(10)));
    cts.cancel();
    handle.join().unwrap();
    assert!(store.inner.lock().unwrap().audio.is_empty());
}

#[test]
fn guard_pad_reaches_a_block_that_ended_just_before_the_segment() {
    let _why = br_testwhy::why!("PRIVACY / edaf4e3: guard span padding missed a denied window that ended right before a speech segment began; guard_spans_for must pad before start and zero the edge");
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    let base = OutputCapture::qpc_100ns(qpc()) - 600_000_000;
    src.note_guard(base - 10 * SEC, verdict(AudioGate::Blocked, "KeePass", 1, 30));
    src.note_guard(base + 9 * SEC / 10, verdict(AudioGate::Allowed, "notepad", 2, 10));
    let mut seg = tone_segment(base + SEC, 2);
    let spans = src.guard_spans_for(&seg);
    assert!(spans.iter().any(|s| s.gate == AudioGate::Blocked));
    let split = Transcriber::split_by_guard(&mut seg, &spans);
    assert!(split.whole.is_none());
    assert!(seg.samples[..2_000].iter().all(|&x| x == 0.0));
    assert!(seg.samples[3_000..].iter().all(|&x| x != 0.0));
}

#[test]
fn label_falls_back_to_foreground_without_meter() {
    let _why = br_testwhy::why!("A7 (0cd8c6b): when SessionMeter is unavailable, system audio transcripts must fall back to labelling row.app with the foreground app (agents.md 3.2)");
    let row = run_label_case(None);
    assert_eq!("brave", row.app);
    assert_eq!("brave", row.fg_app);
}

#[test]
fn fake_transcript_is_not_stored() {
    let _why = br_testwhy::why!("S2 (4360965): fake-mode transcripts were stored as real user rows; Transcriber must drop transcripts when inference.fake is enabled (agents.md 5)");
    let store = FakeStore::new();
    let calls = Arc::new(AtomicI32::new(0));
    let c_cb = calls.clone();
    let backend = FakeBackend::new(move |_, _, _, _| {
        c_cb.fetch_add(1, Ordering::AcqRel);
        Ok(TranscribeResult {
            speech: true,
            text: "fake transcript system 5000 ms".to_string(),
            language: "en".to_string(),
            segments: Vec::new(),
            ms: 1,
            speech_ms: 5_000,
        })
    });
    let fake_settings = || {
        let mut s = Settings::default();
        s.inference.fake = true;
        s
    };
    let hub = Arc::new(LoopbackHub::with_opener(Arc::new(|_| Ok(FakeStream::new(None)))));
    let src = TranscriptSource::new(
        "system",
        Some(hub),
        Arc::new(fake_settings),
        Arc::new(|| false),
        Arc::new(AudioVerdict::allowed),
    )
    .unwrap();
    let base = OutputCapture::qpc_100ns(qpc()) - 600_000_000;
    src.note_guard(base - 10_000_000, AudioVerdict::allowed());
    let st_cb = store.clone();
    let tr = Arc::new(
        Transcriber::new(
            backend,
            Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
            Arc::new(fake_settings),
            Arc::new(|| {}),
        )
        .with_timing(
            Arc::new(|_| Duration::from_millis(200)),
            Duration::from_millis(300),
            50,
        )
        .with_batch_idle(0),
    );
    src.enqueue_segment(five_s_segment(base));
    let cts = CancelSource::new();
    let (tr_bg, src_bg, tok) = (tr.clone(), src.clone(), cts.token());
    let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));
    assert!(until(|| calls.load(Ordering::Acquire) == 1, Duration::from_secs(5)));
    thread::sleep(Duration::from_millis(400));
    cts.cancel();
    handle.join().unwrap();
    assert!(store.inner.lock().unwrap().audio.is_empty());
}

#[test]
fn whisper_repetition_loop_is_collapsed_or_dropped() {
    let _why = br_testwhy::why!("v061: Whisper looped one token (\"VNH VNH ...\") over a 33 s Brave clip and it was stored; collapse_loops folds 4+ repeats of a 1-6 word n-gram, loops left with <= 3 words are dropped");
    let looped = vec!["VNH"; 120].join(" ");
    assert_eq!(("VNH".to_string(), true), Transcriber::collapse_loops(&looped));
    let (t, l) = Transcriber::collapse_loops("we should ship it. ship it. ship it. ship it. ship it. tomorrow");
    assert!(l);
    assert_eq!("we should ship it. tomorrow", t);
    assert_eq!(
        ("no no no, that is wrong".to_string(), false),
        Transcriber::collapse_loops("no no no, that is wrong")
    );
}

struct LockedAudioStore {
    real: Arc<FakeStore>,
    left: AtomicI32,
}

impl AudioStore for LockedAudioStore {
    fn add_audio_capture(
        &self,
        cap: &br_contracts::NewAudioCapture,
    ) -> Result<String, AudioStoreError> {
        if self.left.fetch_sub(1, Ordering::AcqRel) > 0 {
            return Err(AudioStoreError::Temporary("database is locked".to_string()));
        }
        self.real.add_audio_capture(cap)
    }
}

#[test]
fn a_transcript_survives_a_locked_store_and_a_clear_still_drops_it() {
    let _why = br_testwhy::why!("fix070-embed: a transcript was lost when the store was locked at that moment; it is tried again, and a panic or purge during the wait still drops it (PRIVACY)");
    for (locked_for, clear) in [(2, false), (i32::MAX, true)] {
        let real = FakeStore::new();
        let store = Arc::new(LockedAudioStore {
            real: real.clone(),
            left: AtomicI32::new(locked_for),
        });
        let backend = FakeBackend::new(|_, _, _, _| {
            Ok(TranscribeResult {
                speech: true,
                text: "the meeting starts at noon".to_string(),
                language: "en".to_string(),
                segments: Vec::new(),
                ms: 3,
                speech_ms: 0,
            })
        });
        let mut spk = Speaker::new();
        let src = TranscriptSource::new(
            "system",
            Some(spk.hub.clone()),
            Arc::new(Settings::default),
            Arc::new(|| false),
            Arc::new(AudioVerdict::allowed),
        )
        .unwrap();
        let st_cb = store.clone();
        let delay = if clear { 300 } else { 100 };
        let tr = Arc::new(
            Transcriber::new(
                backend,
                Arc::new(move || Some(st_cb.clone() as Arc<dyn AudioStore>)),
                Arc::new(Settings::default),
                Arc::new(|| {}),
            )
            .with_timing(
                Arc::new(move |_| Duration::from_millis(delay)),
                Duration::from_millis(300),
                100,
            )
            .with_batch_idle(0),
        );
        let cts = CancelSource::new();
        let tr_bg = tr.clone();
        let src_bg = src.clone();
        let tok = cts.token();
        let handle = thread::spawn(move || tr_bg.run(src_bg, &tok));
        spk.play(true, 1500);
        spk.play(false, 2200);
        let left = |n: i32| store.left.load(Ordering::Acquire) <= n;
        if clear {
            assert!(until(|| left(i32::MAX - 1), Duration::from_secs(10)));
            src.clear();
            store.left.store(0, Ordering::Release);
            thread::sleep(Duration::from_secs(1));
            assert!(real.inner.lock().unwrap().audio.is_empty());
        } else {
            assert!(until(
                || real.inner.lock().unwrap().audio.len() == 1,
                Duration::from_secs(10)
            ));
            assert!(left(-1));
        }
        cts.cancel();
        handle.join().unwrap();
    }
}

#[test]
fn loopback_capture_loses_no_sound() {
    let _why = br_testwhy::why!("D-87: replay sound stuttered, with a hole every 40 ms, because Windows keeps only about 30 ms of loopback sound and the capture looked every 40 ms; Windows now wakes the capture for every packet");
    let times: Arc<Mutex<Vec<(i64, usize)>>> = Arc::default();
    let sink = times.clone();
    let started = WasapiCapture::start(
        "loopback",
        wave_format_pcm16(48_000, 2),
        Arc::new(move |_, frames, qpc, _| sink.lock().unwrap().push((qpc, frames))),
    );
    let Ok(capture) = started else {
        eprintln!("skipped: no sound device");
        return;
    };
    thread::sleep(Duration::from_secs(3));
    capture.stop();
    let times = times.lock().unwrap();
    if times.len() < 50 {
        eprintln!("skipped: Windows delivers no sound here");
        return;
    }
    let holes = times
        .windows(2)
        .filter(|w| w[1].0 - w[0].0 - w[0].1 as i64 * 10_000_000 / 48_000 > AudioTimeline::JITTER_100NS)
        .count();
    assert!(holes * 20 <= times.len(), "{holes} holes in {} packets", times.len());
}
