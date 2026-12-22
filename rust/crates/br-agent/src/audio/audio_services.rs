// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! LoopbackHub, AudioReplayEncoder, TranscriptSource, AudioGuardTimeline, and Transcriber (`Audio\AudioServices.cs`).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use br_contracts::{NewAudioCapture, Settings, TranscribeResult};
use br_core::{CancelSource, CancelToken, EncryptedStore, StoreError};
use chrono::{DateTime, Duration as ChronoDuration, Utc};

use crate::audio::aac_encoder::AacEncoder;
use crate::audio::session_meter::SessionMeter;
use crate::audio::speech_segmenter::{Pcm, Resampler, SpeechSegment, SpeechSegmenter};
use crate::audio::wasapi::{
    CaptureStream, PcmFormat, PcmHandler, WasapiCapture, wave_format_float32, wave_format_pcm16,
};
use crate::capture::output_capture::OutputCapture;
use crate::guardrails::{AudioGate, AudioVerdict};
use crate::native::{qpc, tick_count64};
use crate::privacy::{RedactionOptions, Redactor};
use crate::replay::packet_ring::PacketRing;
use crate::replay::replay_mux::AudioRingSource;
use crate::util::{AgentLog, RetryBackoff};
use crate::worker::{WorkerClient, WorkerError};

type OpenStreamFn = Arc<dyn Fn(PcmHandler) -> Result<Arc<dyn CaptureStream>, String> + Send + Sync>;

struct HubState {
    subs: Vec<(u64, PcmHandler)>,
    capture: Option<Arc<dyn CaptureStream>>,
    restart: RetryBackoff,
    up_since_ms: i64,
    restarts: i32,
}

pub struct LoopbackHub {
    open: OpenStreamFn,
    state: Mutex<HubState>,
    suspended: AtomicBool,
    next_id: AtomicU64,
}

impl Default for LoopbackHub {
    fn default() -> Self {
        Self::new()
    }
}

impl LoopbackHub {
    pub fn new() -> Self {
        Self::with_opener(Arc::new(|h| {
            WasapiCapture::start("loopback", wave_format_pcm16(48_000, 2), h)
                .map(|c| Arc::new(c) as Arc<dyn CaptureStream>)
        }))
    }

    pub fn with_opener(open: OpenStreamFn) -> Self {
        Self {
            open,
            state: Mutex::new(HubState {
                subs: Vec::new(),
                capture: None,
                restart: RetryBackoff::new(1000, 60_000),
                up_since_ms: 0,
                restarts: 0,
            }),
            suspended: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
        }
    }

    pub const fn format(&self) -> PcmFormat {
        PcmFormat {
            sample_rate: 48_000,
            channels: 2,
            is_float: false,
            bits_per_sample: 16,
        }
    }

    pub fn running(&self) -> bool {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.capture.as_ref().is_some_and(|c| !c.ended())
    }

    pub fn restarts(&self) -> i32 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).restarts
    }

    pub fn suspended(&self) -> bool {
        self.suspended.load(Ordering::Acquire)
    }

    // PRIVACY: a suspended hub keeps its subscribers but holds no loopback stream; a failed reopen is retried by check_health.
    pub fn set_suspended(self: &Arc<Self>, on: bool, now_ms: i64) {
        let old = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if self.suspended.swap(on, Ordering::AcqRel) == on {
                return;
            }
            g.restart.succeeded();
            if on {
                g.capture.take()
            } else {
                if !g.subs.is_empty() && g.capture.is_none() {
                    match (self.open)(self.dispatch_handler()) {
                        Ok(c) => {
                            g.capture = Some(c);
                            g.up_since_ms = now_ms;
                        }
                        Err(e) => {
                            let next_s = g.restart.failed(now_ms) / 1000;
                            AgentLog::warn_err(&format!("loopback start (retry in {next_s} s)"), &e);
                        }
                    }
                }
                None
            }
        };
        // LOCK: drop `state` before stopping the stream because the capture thread takes `state` inside `dispatch()`.
        if let Some(c) = old {
            c.stop();
        }
    }

    fn dispatch_handler(self: &Arc<Self>) -> PcmHandler {
        let weak = Arc::downgrade(self);
        Arc::new(move |data, frames, qpc, silent| {
            if let Some(hub) = weak.upgrade() {
                hub.dispatch(data, frames, qpc, silent);
            }
        })
    }

    pub fn subscribe(self: &Arc<Self>, h: PcmHandler) -> Result<u64, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut dead: Option<Arc<dyn CaptureStream>> = None;
        let res = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.subs.push((id, h));
            if g.capture.as_ref().is_some_and(|c| c.ended()) {
                dead = g.capture.take();
            }
            if g.capture.is_none() && !self.suspended() {
                let dispatch = self.dispatch_handler();
                match (self.open)(dispatch) {
                    Ok(c) => {
                        g.capture = Some(c);
                        g.restart.succeeded();
                        Ok(id)
                    }
                    Err(e) => {
                        AgentLog::warn_err("loopback start", &e);
                        g.subs.retain(|(i, _)| *i != id);
                        Err(e)
                    }
                }
            } else {
                Ok(id)
            }
        };
        // LOCK: drop `state` before stopping a dead capture stream because `stop()` joins the WASAPI thread that locks `state` in `dispatch()`.
        if let Some(d) = dead {
            d.stop();
        }
        res
    }

    pub fn check_health(self: &Arc<Self>, now_ms: i64) -> bool {
        let Some(mut g) = crate::util::try_lock_recover(&self.state, "loopback_hub") else {
            return false;
        };
        if g.subs.is_empty() || self.suspended() {
            return false;
        }
        let mut dead: Option<Arc<dyn CaptureStream>> = None;
        let mut restarted = false;
        if g.capture.as_ref().is_some_and(|c| c.ended()) {
            dead = g.capture.take();
            AgentLog::warn("loopback stream ended; restarting");
            g.restart.failed(now_ms);
        }
        if g.capture.is_none() && g.restart.due(now_ms) {
            let dispatch = self.dispatch_handler();
            match (self.open)(dispatch) {
                Ok(c) => {
                    g.capture = Some(c);
                    g.restarts += 1;
                    restarted = true;
                    g.up_since_ms = now_ms;
                    AgentLog::info("loopback stream restarted");
                }
                Err(e) => {
                    let next_s = g.restart.failed(now_ms) / 1000;
                    AgentLog::warn_err(&format!("loopback restart (next in {next_s} s)"), &e);
                }
            }
        } else if g.capture.as_ref().is_some_and(|c| !c.ended())
            && g.restart.failures() > 0
            && now_ms - g.up_since_ms >= 60_000
        {
            g.restart.succeeded();
        }
        // LOCK: drop `state` before stopping the old capture stream to avoid deadlocking with `dispatch()`.
        drop(g);
        if let Some(d) = dead {
            d.stop();
        }
        restarted
    }

    pub fn unsubscribe(&self, id: u64) {
        let stop = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.subs.retain(|(i, _)| *i != id);
            if g.subs.is_empty() {
                g.capture.take()
            } else {
                None
            }
        };
        // LOCK: drop `state` before calling `stop()` because the capture thread acquires `state` inside `dispatch()`.
        if let Some(c) = stop {
            c.stop();
        }
    }

    fn dispatch(&self, data: &[u8], frames: usize, qpc: i64, silent: bool) {
        // LOCK: clone subscriber handles and drop `state` before invoking callbacks so subscribers can safely re-enter `LoopbackHub`.
        let subs: Vec<PcmHandler> = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .subs
            .iter()
            .map(|(_, h)| h.clone())
            .collect();
        for s in subs {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                s(data, frames, qpc, silent);
            }));
        }
    }

    pub fn stop(&self) {
        let c = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.subs.clear();
            g.capture.take()
        };
        if let Some(cap) = c {
            cap.stop();
        }
    }
}

impl Drop for LoopbackHub {
    fn drop(&mut self) {
        self.stop();
    }
}

type BoolProvider = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct AudioReplayEncoder {
    aac: Arc<AacEncoder>,
    ring: Arc<PacketRing>,
    source: AudioRingSource,
    hub: Arc<LoopbackHub>,
    sub_id: u64,
    seconds: i32,
    paused: Arc<AtomicBool>,
    frames_captured: Arc<AtomicI64>,
    muted_packets: Arc<AtomicI64>,
    silent_packets: Arc<AtomicI64>,
    disposed: AtomicBool,
}

impl AudioReplayEncoder {
    pub fn new(
        hub: Arc<LoopbackHub>,
        seconds: i32,
        lock_memory: bool,
        muted: BoolProvider,
    ) -> Result<Self, String> {
        let cap = (16_000usize) * ((seconds + 4) as usize) * 5 / 4;
        let ring = Arc::new(PacketRing::new(
            cap,
            Duration::from_secs(seconds as u64),
            lock_memory,
        )?);
        let aac = Arc::new(AacEncoder::new(ring.clone())?);
        let source = AudioRingSource {
            ring: ring.clone(),
            sample_rate: AacEncoder::SAMPLE_RATE,
            channels: AacEncoder::CHANNELS,
            audio_specific_config: AacEncoder::AUDIO_SPECIFIC_CONFIG.to_vec(),
        };

        let paused = Arc::new(AtomicBool::new(false));
        let frames_captured = Arc::new(AtomicI64::new(0));
        let muted_packets = Arc::new(AtomicI64::new(0));
        let silent_packets = Arc::new(AtomicI64::new(0));

        let aac_cb = aac.clone();
        let paused_cb = paused.clone();
        let frames_cb = frames_captured.clone();
        let muted_cb = muted_packets.clone();
        let silent_cb = silent_packets.clone();

        let handler: PcmHandler = Arc::new(move |data, frames, qpc, silent| {
            if paused_cb.load(Ordering::Acquire) {
                return;
            }
            frames_cb.fetch_add(frames as i64, Ordering::Relaxed);
            let is_muted = muted();
            if is_muted {
                muted_cb.fetch_add(1, Ordering::Relaxed);
            }
            let quiet = Self::quiet(silent, is_muted, data);
            if quiet {
                silent_cb.fetch_add(1, Ordering::Relaxed);
            }
            aac_cb.push(data, qpc, quiet);
        });

        let sub_id = hub.subscribe(handler)?;
        Ok(Self {
            aac,
            ring,
            source,
            hub,
            sub_id,
            seconds,
            paused,
            frames_captured,
            muted_packets,
            silent_packets,
            disposed: AtomicBool::new(false),
        })
    }

    pub fn ring(&self) -> &Arc<PacketRing> {
        &self.ring
    }

    pub fn source(&self) -> AudioRingSource {
        self.source.clone()
    }

    pub fn seconds(&self) -> i32 {
        self.seconds
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn frames_captured(&self) -> i64 {
        self.frames_captured.load(Ordering::Acquire)
    }

    pub fn gaps(&self) -> i64 {
        self.aac.gaps()
    }

    pub fn muted_packets(&self) -> i64 {
        self.muted_packets.load(Ordering::Acquire)
    }

    pub fn silent_packets(&self) -> i64 {
        self.silent_packets.load(Ordering::Acquire)
    }

    pub fn quiet(silent: bool, muted: bool, data: &[u8]) -> bool {
        silent || muted || Self::is_near_silent_16(data)
    }

    pub fn is_all_zero(data: &[u8]) -> bool {
        data.iter().all(|&b| b == 0)
    }

    pub fn is_near_silent_16(data: &[u8]) -> bool {
        for chunk in data.as_chunks::<2>().0 {
            let v = i16::from_le_bytes([chunk[0], chunk[1]]);
            if !(-64..=64).contains(&v) {
                return false;
            }
        }
        true
    }

    pub fn stop(&self) {
        if self.disposed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.hub.unsubscribe(self.sub_id);
        self.aac.dispose();
    }
}

impl Drop for AudioReplayEncoder {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default)]
pub struct AudioGuardTimeline {
    entries: Vec<(i64, AudioVerdict)>,
}

impl AudioGuardTimeline {
    pub const KEEP_FOR_100NS: i64 = 10 * 60 * 10_000_000;
    pub const MAX_ENTRIES: usize = 4096;
    const START_SLACK_100NS: i64 = 5_000_000;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn count(&self) -> usize {
        self.entries.len()
    }

    pub fn note(&mut self, qpc_100ns: i64, v: AudioVerdict) {
        if self.entries.last().is_some_and(|(_, last)| *last == v) {
            return;
        }
        self.entries.push((qpc_100ns, v));
        let mut drop_n = 0usize;
        while drop_n + 1 < self.entries.len()
            && (qpc_100ns - self.entries[drop_n + 1].0 > Self::KEEP_FOR_100NS
                || self.entries.len() - drop_n > Self::MAX_ENTRIES)
        {
            drop_n += 1;
        }
        if drop_n > 0 {
            self.entries.drain(..drop_n);
        }
    }

    pub fn check(&self, start: i64, end: i64) -> AudioVerdict {
        // PRIVACY: fail closed as Blocked when the guard timeline has no coverage for the start of the audio span.
        if self.entries.is_empty() || start < self.entries[0].0 - Self::START_SLACK_100NS {
            return AudioVerdict {
                gate: AudioGate::Blocked,
                app: String::new(),
                epoch: 0,
                hwnd: 0,
            };
        }
        let mut i = 0usize;
        while i + 1 < self.entries.len() && self.entries[i + 1].0 <= start {
            i += 1;
        }
        let mut gate = AudioGate::Allowed;
        let mut time: HashMap<String, i64> = HashMap::new();
        let mut app = String::new();
        let mut best = -1i64;
        let mut j = i;
        while j < self.entries.len() && (j == i || self.entries[j].0 <= end) {
            let v = self.resolve(j);
            if v.gate == AudioGate::Blocked {
                return AudioVerdict {
                    gate: AudioGate::Blocked,
                    app: v.app,
                    epoch: 0,
                    hwnd: 0,
                };
            }
            if v.gate == AudioGate::Unknown {
                gate = AudioGate::Unknown;
            }
            let to = if j + 1 < self.entries.len() {
                end.min(self.entries[j + 1].0)
            } else {
                end
            };
            let dt = (to - start.max(self.entries[j].0)).max(0);
            let t = {
                let entry = time.entry(v.app.clone()).or_insert(0);
                *entry += dt;
                *entry
            };
            if t > best {
                best = t;
                app = v.app;
            }
            j += 1;
        }
        AudioVerdict {
            gate,
            app,
            epoch: 0,
            hwnd: 0,
        }
    }

    fn resolve(&self, j: usize) -> AudioVerdict {
        let u = &self.entries[j].1;
        if u.gate != AudioGate::Unknown {
            return u.clone();
        }
        for (_, v) in &self.entries[j + 1..] {
            if v.gate == AudioGate::Unknown {
                continue;
            }
            // PRIVACY: an Unknown verdict may only resolve from a later verdict for the same window or epoch; otherwise fail closed as Blocked.
            return if v.epoch == u.epoch || (u.hwnd != 0 && v.hwnd == u.hwnd) {
                AudioVerdict {
                    epoch: u.epoch,
                    ..v.clone()
                }
            } else {
                AudioVerdict {
                    gate: AudioGate::Blocked,
                    app: u.app.clone(),
                    epoch: u.epoch,
                    hwnd: u.hwnd,
                }
            };
        }
        u.clone()
    }

    pub fn spans(&self, start: i64, end: i64) -> Vec<GuardSpan> {
        let mut out: Vec<GuardSpan> = Vec::new();
        if end <= start {
            return out;
        }
        let mut push = |from: i64, to: i64, gate: AudioGate, app: String| {
            if to <= from {
                return;
            }
            if let Some(last) = out.last_mut()
                && last.gate == gate
                && last.app == app
                && last.to >= from
            {
                last.to = last.to.max(to);
                return;
            }
            out.push(GuardSpan {
                from,
                to,
                gate,
                app,
            });
        };
        // PRIVACY: empty or pre-coverage intervals fail closed as Blocked so unguarded audio is never transcribed.
        if self.entries.is_empty() {
            push(start, end, AudioGate::Blocked, String::new());
            return out;
        }
        let first_at = self.entries[0].0;
        let mut cur = start;
        if start < first_at - Self::START_SLACK_100NS {
            let to = end.min(first_at);
            push(start, to, AudioGate::Blocked, String::new());
            cur = to;
        }
        let mut i = 0usize;
        while i + 1 < self.entries.len() && self.entries[i + 1].0 <= cur {
            i += 1;
        }
        while cur < end && i < self.entries.len() {
            let to = if i + 1 < self.entries.len() {
                end.min(self.entries[i + 1].0)
            } else {
                end
            };
            let v = self.resolve(i);
            push(cur, to, v.gate, v.app);
            cur = cur.max(to);
            i += 1;
        }
        out
    }
}

#[derive(Debug, Default)]
pub struct GuardSplit {
    pub whole: Option<String>,
    pub pieces: Vec<SpeechSegment>,
    pub blocked_spans: i64,
    pub blocked_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardSpan {
    pub from: i64,
    pub to: i64,
    pub gate: AudioGate,
    pub app: String,
}

type SettingsProvider = Arc<dyn Fn() -> Settings + Send + Sync>;
type GuardProvider = Arc<dyn Fn() -> AudioVerdict + Send + Sync>;

struct QueueInner {
    items: VecDeque<SpeechSegment>,
    closed: bool,
}

#[derive(Debug, Clone)]
pub struct AudioLossWindow {
    buckets: [LossBucket; LOSS_WINDOW_MINUTES],
    head_minute: i64,
}

const LOSS_WINDOW_MINUTES: usize = 10;

#[derive(Debug, Default, Clone, Copy)]
struct LossBucket {
    produced_ms: i64,
    dropped_ms: i64,
}

impl Default for AudioLossWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioLossWindow {
    pub const MINUTES: usize = LOSS_WINDOW_MINUTES;
    pub const MIN_PRODUCED_MS: i64 = 60_000;
    pub const ON_SHARE: f64 = 0.20;
    pub const OFF_SHARE: f64 = 0.10;

    pub fn new() -> Self {
        Self { buckets: [LossBucket::default(); Self::MINUTES], head_minute: i64::MIN }
    }

    fn advance(&mut self, now_ms: i64) {
        let minute = now_ms.div_euclid(60_000);
        if self.head_minute == i64::MIN || minute - self.head_minute >= Self::MINUTES as i64 {
            self.buckets = [LossBucket::default(); Self::MINUTES];
        } else if minute > self.head_minute {
            for m in (self.head_minute + 1)..=minute {
                self.buckets[m.rem_euclid(Self::MINUTES as i64) as usize] = LossBucket::default();
            }
        } else {
            return;
        }
        self.head_minute = minute;
    }

    fn bucket(&mut self, now_ms: i64) -> &mut LossBucket {
        self.advance(now_ms);
        let idx = self.head_minute.rem_euclid(Self::MINUTES as i64) as usize;
        &mut self.buckets[idx]
    }

    pub fn note_produced(&mut self, now_ms: i64, ms: i64) {
        self.bucket(now_ms).produced_ms += ms.max(0);
    }

    pub fn note_dropped(&mut self, now_ms: i64, ms: i64) {
        self.bucket(now_ms).dropped_ms += ms.max(0);
    }

    pub fn share(&mut self, now_ms: i64) -> Option<f64> {
        self.advance(now_ms);
        let produced: i64 = self.buckets.iter().map(|b| b.produced_ms).sum();
        let dropped: i64 = self.buckets.iter().map(|b| b.dropped_ms).sum();
        if produced < Self::MIN_PRODUCED_MS {
            return None;
        }
        Some((dropped as f64 / produced as f64).min(1.0))
    }

    pub fn dropping_next(prev: bool, share: Option<f64>) -> bool {
        match share {
            None => false,
            Some(p) if prev => p >= Self::OFF_SHARE,
            Some(p) => p >= Self::ON_SHARE,
        }
    }
}

struct TranscriptInner {
    segmenter: SpeechSegmenter,
    buf: Vec<f32>,
    out: Vec<SpeechSegment>,
    resampler: Option<Resampler>,
    guard_timeline: AudioGuardTimeline,
    clear_cts: CancelSource,
    evict_warn_at: i64,
}

pub struct TranscriptSource {
    source: String,
    settings: SettingsProvider,
    paused: BoolProvider,
    guard: GuardProvider,
    queue: Mutex<QueueInner>,
    queue_cv: Condvar,
    inner: Mutex<TranscriptInner>,
    hub: Option<Arc<LoopbackHub>>,
    hub_sub_id: Mutex<Option<u64>>,
    mic: Mutex<Option<WasapiCapture>>,
    clear_gen: AtomicI32,
    has_buffered: AtomicBool,
    segments_count: AtomicI64,
    evicted: AtomicI64,
    dropped_ms: AtomicI64,
    loss: Mutex<AudioLossWindow>,
    dropping: AtomicBool,
    model_missing_logged: AtomicBool,
    session_meter: Mutex<Option<Arc<SessionMeter>>>,
    disposed: AtomicBool,
    backlog_hold: AtomicU8,
    worker_warming: Mutex<Option<BoolProvider>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueClosed;

impl TranscriptSource {
    pub const QUEUE_SEGMENTS: usize = 8;
    pub const QUEUE_MAX_AUDIO_MS: i64 = 120_000;
    pub const QUEUE_MAX_SEGMENTS: usize = 64;
    pub const LOADING_MAX_AUDIO_MS: i64 = 300_000;
    pub const LOADING_MAX_SEGMENTS: usize = 512;
    pub const GUARD_PAD_100NS: i64 = 2_500_000;
    const HOLD_NONE: u8 = 0;
    const HOLD_LOADING: u8 = 1;
    const HOLD_CATCH_UP: u8 = 2;

    fn alloc(
        source: &str,
        hub: Option<Arc<LoopbackHub>>,
        settings: SettingsProvider,
        paused: BoolProvider,
        guard: GuardProvider,
        resampler: Option<Resampler>,
    ) -> Arc<Self> {
        let settings_max = settings.clone();
        Arc::new(Self {
            source: source.to_string(),
            settings,
            paused,
            guard,
            queue: Mutex::new(QueueInner {
                items: VecDeque::with_capacity(Self::QUEUE_SEGMENTS),
                closed: false,
            }),
            queue_cv: Condvar::new(),
            inner: Mutex::new(TranscriptInner {
                segmenter: SpeechSegmenter::new(Arc::new(move || {
                    settings_max().audio.max_segment_s
                })),
                buf: Vec::new(),
                out: Vec::new(),
                resampler,
                guard_timeline: AudioGuardTimeline::new(),
                clear_cts: CancelSource::new(),
                evict_warn_at: i64::MIN,
            }),
            hub,
            hub_sub_id: Mutex::new(None),
            mic: Mutex::new(None),
            clear_gen: AtomicI32::new(0),
            has_buffered: AtomicBool::new(false),
            segments_count: AtomicI64::new(0),
            evicted: AtomicI64::new(0),
            dropped_ms: AtomicI64::new(0),
            loss: Mutex::new(AudioLossWindow::new()),
            dropping: AtomicBool::new(false),
            model_missing_logged: AtomicBool::new(false),
            session_meter: Mutex::new(None),
            disposed: AtomicBool::new(false),
            backlog_hold: AtomicU8::new(Self::HOLD_NONE),
            worker_warming: Mutex::new(None),
        })
    }

    pub fn set_worker_warming(&self, warming: BoolProvider) {
        *self
            .worker_warming
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(warming);
    }

    pub fn note_model_loading(&self, loading: bool) {
        if loading {
            self.backlog_hold.store(Self::HOLD_LOADING, Ordering::Release);
        } else {
            let _ = self.backlog_hold.compare_exchange(
                Self::HOLD_LOADING,
                Self::HOLD_CATCH_UP,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    pub fn backlog_held(&self) -> bool {
        self.backlog_hold.load(Ordering::Acquire) != Self::HOLD_NONE
    }

    pub fn set_session_meter(&self, meter: Arc<SessionMeter>) {
        *self
            .session_meter
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(meter);
    }

    pub fn sound_label(&self, start_qpc: i64, end_qpc: i64) -> Option<String> {
        self.session_meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|m| m.loudest_app(start_qpc, end_qpc))
            .filter(|a| !a.is_empty())
    }

    pub fn new(
        source: &str,
        hub: Option<Arc<LoopbackHub>>,
        settings: SettingsProvider,
        paused: BoolProvider,
        guard: GuardProvider,
    ) -> Result<Arc<Self>, String> {
        let ts = Self::alloc(source, hub.clone(), settings, paused, guard, None);

        let weak = Arc::downgrade(&ts);
        let handler: PcmHandler = Arc::new(move |data, frames, qpc, silent| {
            if let Some(src) = weak.upgrade() {
                src.on_pcm(data, frames, qpc, silent);
            }
        });

        if source == "system" {
            let h = hub.ok_or_else(|| "LoopbackHub required for system source.".to_string())?;
            ts.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .resampler = Some(Resampler::new(h.format()));
            let sub_id = h.subscribe(handler)?;
            *ts.hub_sub_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(sub_id);
        } else {
            let mic = WasapiCapture::start("mic", wave_format_float32(16_000, 1), handler)?;
            ts.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .resampler = Some(Resampler::new(mic.format()));
            *ts.mic.lock().unwrap_or_else(|e| e.into_inner()) = Some(mic);
        }
        Ok(ts)
    }

    pub fn new_detached(
        source: &str,
        settings: SettingsProvider,
        paused: BoolProvider,
        guard: GuardProvider,
        fmt: Option<PcmFormat>,
    ) -> Arc<Self> {
        Self::alloc(source, None, settings, paused, guard, fmt.map(Resampler::new))
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn mic_lost(&self) -> bool {
        self.mic
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(WasapiCapture::lost)
    }

    pub fn segments(&self) -> i64 {
        self.segments_count.load(Ordering::Acquire)
    }

    pub fn evicted(&self) -> i64 {
        self.evicted.load(Ordering::Acquire)
    }

    pub fn dropped_ms(&self) -> i64 {
        self.dropped_ms.load(Ordering::Acquire)
    }

    pub fn note_dropped_at(&self, now_ms: i64, ms: i64) {
        let ms = ms.max(0);
        self.dropped_ms.fetch_add(ms, Ordering::AcqRel);
        self.loss.lock().unwrap_or_else(|e| e.into_inner()).note_dropped(now_ms, ms);
    }

    pub fn loss_share_at(&self, now_ms: i64) -> Option<f64> {
        self.loss.lock().unwrap_or_else(|e| e.into_inner()).share(now_ms)
    }

    pub fn note_model_missing(&self) -> bool {
        !self.model_missing_logged.swap(true, Ordering::AcqRel)
    }

    pub fn dropping(&self) -> bool {
        self.dropping.load(Ordering::Acquire)
    }

    pub fn update_dropping_at(&self, now_ms: i64) -> Option<bool> {
        let share = self.loss_share_at(now_ms);
        let prev = self.dropping();
        let next = !self.disposed.load(Ordering::Acquire)
            && AudioLossWindow::dropping_next(prev, share);
        if next == prev {
            return None;
        }
        self.dropping.store(next, Ordering::Release);
        if next {
            AgentLog::warn(&format!(
                "audio {}: {:.0} % of speech dropped in the last 10 min, the worker transcribes too slowly",
                self.source,
                share.unwrap_or(0.0) * 100.0
            ));
        } else {
            AgentLog::info(&format!("audio {}: drop rate back to normal", self.source));
        }
        Some(next)
    }

    pub fn clear_gen(&self) -> i32 {
        self.clear_gen.load(Ordering::Acquire)
    }

    pub fn generation(&self) -> (i32, CancelToken) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (self.clear_gen.load(Ordering::Acquire), g.clear_cts.token())
    }

    pub fn open_segment_start(&self) -> Option<i64> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .segmenter
            .open_start_qpc()
    }

    pub fn segmenter_active(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .segmenter
            .active()
    }

    pub fn has_buffered_pcm(&self) -> bool {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.segmenter.active() || !g.buf.is_empty() || self.has_buffered.load(Ordering::Acquire)
    }

    pub fn note_guard(&self, qpc_100ns: i64, v: AudioVerdict) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .guard_timeline
            .note(qpc_100ns, v);
    }

    pub fn guard_spans_for(&self, s: &SpeechSegment) -> Vec<GuardSpan> {
        let start = s.start_qpc_100ns - Self::GUARD_PAD_100NS;
        let end = s.start_qpc_100ns + (s.duration_ms as i64) * 10_000 + Self::GUARD_PAD_100NS;
        let mut spans = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.guard_timeline.spans(start, end)
        };
        // PRIVACY: overlay denied-app audio sessions as Blocked even when the denied app is not in the foreground.
        let denied = self
            .session_meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|m| m.denied_spans(start, end))
            .unwrap_or_default();
        spans.extend(denied.into_iter().map(|(from, to, app)| GuardSpan {
            from,
            to,
            gate: AudioGate::Blocked,
            app,
        }));
        spans
    }

    pub fn guard_for(&self, s: &SpeechSegment) -> AudioVerdict {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.guard_timeline.check(
            s.start_qpc_100ns - Self::GUARD_PAD_100NS,
            s.start_qpc_100ns + (s.duration_ms as i64) * 10_000 + Self::GUARD_PAD_100NS,
        )
    }

    pub fn on_pcm(&self, data: &[u8], frames: usize, qpc: i64, silent: bool) {
        if (self.paused)() {
            if self.has_buffered.load(Ordering::Acquire) {
                self.flush();
            }
            return;
        }
        let verdict = (self.guard)();
        let quiet = silent || AudioReplayEncoder::is_all_zero(data);
        let mut produced = Vec::new();
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if (self.paused)() {
                self.flush_locked(&mut g, &mut produced);
            } else {
                g.guard_timeline.note(qpc, verdict);
                if quiet && !g.segmenter.active() {
                    if let Some(ref mut r) = g.resampler {
                        r.reset();
                    }
                    g.segmenter.reanchor();
                    return;
                }
                self.has_buffered.store(true, Ordering::Release);
                Pcm::wipe(&mut g.buf);
                let inner_ref = &mut *g;
                if let Some(ref mut r) = inner_ref.resampler {
                    r.process(data, frames, quiet, &mut inner_ref.buf);
                }
                inner_ref.out.clear();
                inner_ref
                    .segmenter
                    .push(&inner_ref.buf, qpc, &mut inner_ref.out);
                produced.append(&mut inner_ref.out);
                Pcm::wipe(&mut inner_ref.buf);
            }
        }
        // LOCK: release `inner` before calling `enqueue_segment()` (which takes `queue` then `inner`) to preserve lock order (`inner` before `queue`).
        for seg in produced {
            self.enqueue_segment(seg);
        }
    }

    pub fn enqueue_segment(&self, seg: SpeechSegment) {
        let _ = self.enqueue_segment_for_test(seg);
    }

    pub fn enqueue_segment_for_test(&self, seg: SpeechSegment) -> Option<(SpeechSegment, usize)> {
        self.enqueue_segment_at(seg, tick_count64())
    }

    pub fn enqueue_segment_at(
        &self,
        seg: SpeechSegment,
        now_ms: i64,
    ) -> Option<(SpeechSegment, usize)> {
        self.segments_count.fetch_add(1, Ordering::AcqRel);
        let produced_ms = seg.duration_ms.max(0) as i64;
        let warming = self
            .worker_warming
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .is_some_and(|f| f());
        let (evicted, loading, max_ms) = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.closed {
                // PRIVACY: zeroize rejected PCM samples when the queue is closed so audio does not linger in heap memory.
                let mut s = seg;
                s.zeroize_samples();
                return None;
            }
            let mut queued_ms: i64 = q.items.iter().map(|s| s.duration_ms.max(0) as i64).sum();
            let new_ms = seg.duration_ms.max(0) as i64;
            let mut ev = Vec::new();
            let mut cap = (self.settings)().budget.transcribe_queue.max(1);
            let mut max_ms = Self::QUEUE_MAX_AUDIO_MS;
            let hold = self.backlog_hold.load(Ordering::Acquire);
            let caught_up = queued_ms + new_ms <= Self::QUEUE_MAX_AUDIO_MS && q.items.len() < cap;
            if hold == Self::HOLD_CATCH_UP && caught_up {
                let _ = self.backlog_hold.compare_exchange(
                    Self::HOLD_CATCH_UP,
                    Self::HOLD_NONE,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
            let loading = hold == Self::HOLD_LOADING;
            if warming || loading || (hold == Self::HOLD_CATCH_UP && !caught_up) {
                max_ms = Self::LOADING_MAX_AUDIO_MS;
                cap = Self::LOADING_MAX_SEGMENTS;
            }
            while !q.items.is_empty()
                && (queued_ms + new_ms > max_ms || q.items.len() >= cap)
            {
                if let Some(old) = q.items.pop_front() {
                    queued_ms -= old.duration_ms.max(0) as i64;
                    ev.push(old);
                }
            }
            q.items.push_back(seg);
            self.queue_cv.notify_one();
            (ev, loading, max_ms)
        };
        self.loss
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_produced(now_ms, produced_ms);
        let dropped = evicted.len() as i64;
        if dropped > 0 {
            let ms: i64 = evicted.iter().map(|s| s.duration_ms.max(0) as i64).sum();
            if loading {
                self.dropped_ms.fetch_add(ms, Ordering::AcqRel);
            } else {
                self.note_dropped_at(now_ms, ms);
            }
        }
        let mut first: Option<(SpeechSegment, usize)> = None;
        for mut old in evicted {
            let orig_len = old.samples.len();
            // PRIVACY: zeroize evicted PCM samples before dropping them when the transcribe queue overflows.
            old.zeroize_samples();
            if first.is_none() {
                first = Some((old, orig_len));
            }
        }
        if let Some((old, orig_len)) = first {
            let n = self.evicted.fetch_add(dropped, Ordering::AcqRel) + dropped;
            let now = tick_count64();
            let should_warn = {
                let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if g.evict_warn_at == i64::MIN || now - g.evict_warn_at >= 600_000 {
                    g.evict_warn_at = now;
                    true
                } else {
                    false
                }
            };
            if should_warn {
                AgentLog::warn(&format!(
                    "transcribe {}: the worker is {}, {} s of audio wait and the oldest was dropped ({n} so far{})",
                    self.source,
                    if loading { "loading Whisper" } else { "behind" },
                    max_ms / 1000,
                    self.loss_share_at(now_ms)
                        .map(|p| format!(", {:.0} % of speech in the last 10 min", p * 100.0))
                        .unwrap_or_default()
                ));
            }
            return Some((old, orig_len));
        }
        None
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<SpeechSegment>, QueueClosed> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(seg) = q.items.pop_front() {
            return Ok(Some(seg));
        }
        if q.closed {
            return Err(QueueClosed);
        }
        if timeout.is_zero() {
            return Ok(None);
        }
        let (mut q2, _) = self
            .queue_cv
            .wait_timeout(q, timeout)
            .unwrap_or_else(|e| e.into_inner());
        if let Some(seg) = q2.items.pop_front() {
            Ok(Some(seg))
        } else if q2.closed {
            Err(QueueClosed)
        } else {
            Ok(None)
        }
    }

    pub fn peek_front_meta(&self) -> Option<(i64, i32)> {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .front()
            .map(|s| (s.start_qpc_100ns, s.duration_ms))
    }

    pub fn recv_if_timeout(
        &self,
        timeout: Duration,
        take: impl Fn(&SpeechSegment) -> bool,
    ) -> RecvIf {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.items.is_empty() && !q.closed && !timeout.is_zero() {
            q = self
                .queue_cv
                .wait_timeout(q, timeout)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        match q.items.front() {
            Some(s) if take(s) => {
                q.items.pop_front().map_or(RecvIf::Empty, RecvIf::Took)
            }
            Some(_) => RecvIf::Refused,
            None if q.closed => RecvIf::Closed,
            None => RecvIf::Empty,
        }
    }

    pub fn try_recv_if(&self, take: impl FnOnce(i64, i32) -> bool) -> Option<SpeechSegment> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let ok = q
            .items
            .front()
            .is_some_and(|s| take(s.start_qpc_100ns, s.duration_ms));
        if ok { q.items.pop_front() } else { None }
    }

    pub fn try_recv(&self) -> Option<SpeechSegment> {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .pop_front()
    }

    pub fn flush(&self) {
        let mut produced = Vec::new();
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            self.flush_locked(&mut g, &mut produced);
        }
        // LOCK: release `inner` before calling `enqueue_segment()` (which takes `queue` then `inner`) to preserve lock order (`inner` before `queue`).
        for seg in produced {
            self.enqueue_segment(seg);
        }
    }

    fn flush_locked(&self, g: &mut TranscriptInner, produced: &mut Vec<SpeechSegment>) {
        if !self.has_buffered.load(Ordering::Acquire) {
            return;
        }
        g.out.clear();
        g.segmenter.flush(&mut g.out);
        g.segmenter.clear();
        g.segmenter.reanchor();
        Pcm::wipe(&mut g.buf);
        if let Some(ref mut r) = g.resampler {
            r.reset();
        }
        produced.append(&mut g.out);
        self.has_buffered.store(false, Ordering::Release);
    }

    pub fn clear(&self) {
        // LOCK: bump `clear_gen` and rotate `clear_cts` under `inner` so in-flight transcribes observe cancellation, then cancel outside the lock.
        let old = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            self.clear_gen.fetch_add(1, Ordering::AcqRel);
            std::mem::replace(&mut g.clear_cts, CancelSource::new())
        };
        old.cancel();
        self.wipe();
        if let Some(m) = self
            .session_meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            m.clear_history();
        }
    }

    fn wipe(&self) {
        // LOCK: acquire `inner` before `queue`; never hold `queue` when acquiring `inner`.
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.segmenter.clear();
        Pcm::wipe(&mut g.buf);
        if let Some(ref mut r) = g.resampler {
            r.reset();
        }
        {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            // PRIVACY: zeroize every queued PCM segment during clear, panic, purge, or shutdown.
            while let Some(mut s) = q.items.pop_front() {
                s.zeroize_samples();
            }
        }
        self.has_buffered.store(false, Ordering::Release);
    }

    fn close_stream(&self) {
        if let (Some(hub), Some(id)) = (
            self.hub.as_ref(),
            self.hub_sub_id
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
        ) {
            hub.unsubscribe(id);
        }
        if let Some(mic) = self.mic.lock().unwrap_or_else(|e| e.into_inner()).take() {
            mic.stop();
        }
    }

    fn close_queue(&self) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.closed = true;
        self.queue_cv.notify_all();
    }

    pub fn finish(&self) {
        self.close_stream();
        self.flush();
        self.close_queue();
    }

    pub fn stop(&self) {
        if self.disposed.swap(true, Ordering::AcqRel) {
            return;
        }
        let meter = self
            .session_meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(meter);
        self.close_stream();
        self.close_queue();
        self.wipe();
    }
}

impl Drop for TranscriptSource {
    fn drop(&mut self) {
        self.stop();
    }
}

pub trait AudioStore: Send + Sync {
    fn add_audio_capture(&self, cap: &NewAudioCapture) -> Result<String, AudioStoreError>;
}

#[derive(Debug, Clone)]
pub enum AudioStoreError {
    PurgedWindow,
    Temporary(String),
    Other(String),
}

impl std::fmt::Display for AudioStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PurgedWindow => write!(f, "purged window"),
            Self::Temporary(s) | Self::Other(s) => write!(f, "{s}"),
        }
    }
}

impl AudioStore for EncryptedStore {
    fn add_audio_capture(&self, cap: &NewAudioCapture) -> Result<String, AudioStoreError> {
        self.add_audio_capture(cap).map_err(|e| match e {
            StoreError::PurgedWindow(_) => AudioStoreError::PurgedWindow,
            other if other.is_temporary() => AudioStoreError::Temporary(other.to_string()),
            other => AudioStoreError::Other(other.to_string()),
        })
    }
}

pub trait TranscribeBackend: Send + Sync {
    fn transcribe(
        &self,
        pcm_16k_mono: &[f32],
        source: &str,
        language: &str,
        ct: &CancelToken,
    ) -> Result<TranscribeResult, WorkerError>;

    fn warming(&self) -> bool {
        false
    }
}

impl TranscribeBackend for WorkerClient {
    fn transcribe(
        &self,
        pcm_16k_mono: &[f32],
        source: &str,
        language: &str,
        ct: &CancelToken,
    ) -> Result<TranscribeResult, WorkerError> {
        WorkerClient::transcribe(self, pcm_16k_mono, source, language, ct)
    }

    fn warming(&self) -> bool {
        self.supervisor().is_starting()
    }
}

struct HeldTranscript {
    ts: DateTime<Utc>,
    duration_ms: i32,
    raw: String,
    language: String,
    app: String,
    fg_app: String,
    clear_gen: i32,
    end_qpc: i64,
    due_at: i64,
    held_at: i64,
    forced: Vec<(usize, usize)>,
}

#[derive(Default)]
struct HeldSlot {
    held: Mutex<Option<HeldTranscript>>,
}

impl HeldSlot {
    fn has_held(&self) -> bool {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    fn due_and_meta(&self) -> Option<(i64, i64, i64)> {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|h| (h.due_at, h.end_qpc, h.held_at))
    }

    fn set_due_at(&self, due_at: i64) {
        if let Some(ref mut h) = *self.held.lock().unwrap_or_else(|e| e.into_inner()) {
            h.due_at = due_at;
        }
    }

    fn take(&self) -> Option<HeldTranscript> {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn put(&self, h: HeldTranscript) {
        *self.held.lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }
}

type AudioStoreProvider = Arc<dyn Fn() -> Option<Arc<dyn AudioStore>> + Send + Sync>;
type RetryDelayFn = Arc<dyn Fn(i32) -> Duration + Send + Sync>;
type HeldSlotMap = HashMap<usize, (Arc<TranscriptSource>, Arc<HeldSlot>)>;
pub type BoundarySpanPair = (Vec<(usize, usize)>, Vec<(usize, usize)>);

pub struct Transcriber {
    worker: Arc<dyn TranscribeBackend>,
    store: AudioStoreProvider,
    settings: SettingsProvider,
    stored: Arc<dyn Fn() + Send + Sync>,
    retry_delay: RetryDelayFn,
    guard_wait: Duration,
    hold_for_ms: i64,
    batch_idle_ms: i64,
    slots: Mutex<HeldSlotMap>,
    retried: AtomicI64,
    gave_up: AtomicI64,
    blocked: AtomicI64,
    blocked_spans: AtomicI64,
    blocked_ms: AtomicI64,
    fake_logged: AtomicBool,
    filler: AtomicI64,
    short: AtomicI64,
}

pub const FILLER_OUTPUTS: &[&str] = &[
    "you",
    "thank you",
    "thanks",
    "thank you very much",
    "thanks for watching",
    "thank you for watching",
    "bye",
    "what",
    "okay",
    "ok",
    "so",
    "oh",
    "uh",
    "um",
    "hmm",
    "music",
    "subtitles by the amara org community",
];

pub enum RecvIf {
    Took(SpeechSegment),
    Refused,
    Empty,
    Closed,
}

impl Transcriber {
    pub const MAX_ATTEMPTS: i32 = 7;
    pub const STORE_ATTEMPTS: i32 = 4;
    pub const HOLD_MS: i64 = 4000;
    pub const JOIN_GAP_100NS: i64 = 30_000_000;
    pub const MAX_HOLD_MS: i64 = 120_000;
    pub const LOADING_WAIT: Duration = Duration::from_secs(5);
    pub const MIN_TRANSCRIBE_MS: i32 = 1_500;
    pub const FILLER_MAX_DURATION_MS: i32 = 5_000;
    pub const FILLER_MAX_SPEECH_MS: i64 = 2_000;
    pub const COALESCE_GAP_100NS: i64 = 100_000_000;
    pub const COALESCE_SILENCE_SAMPLES: usize = 4_800;
    pub const WHISPER_WINDOW_SAMPLES: usize = 480_000;
    pub const BATCH_IDLE_MS: i64 = 10_000;
    pub const BATCH_MAX_WAIT_MS: i64 = 90_000;
    pub const SILENT_DBFS: f64 = -50.0;

    pub fn new(
        worker: Arc<dyn TranscribeBackend>,
        store: AudioStoreProvider,
        settings: SettingsProvider,
        stored: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            worker,
            store,
            settings,
            stored,
            retry_delay: Arc::new(|n| {
                let shift = (n - 1).clamp(0, 5) as u32;
                Duration::from_secs((2u64 << shift).min(60))
            }),
            guard_wait: Duration::from_secs(2),
            hold_for_ms: Self::HOLD_MS,
            batch_idle_ms: Self::BATCH_IDLE_MS,
            slots: Mutex::new(HashMap::new()),
            retried: AtomicI64::new(0),
            gave_up: AtomicI64::new(0),
            blocked: AtomicI64::new(0),
            blocked_spans: AtomicI64::new(0),
            blocked_ms: AtomicI64::new(0),
            fake_logged: AtomicBool::new(false),
            filler: AtomicI64::new(0),
            short: AtomicI64::new(0),
        }
    }

    pub fn with_timing(
        mut self,
        retry_delay: RetryDelayFn,
        guard_wait: Duration,
        hold_for_ms: i64,
    ) -> Self {
        self.retry_delay = retry_delay;
        self.guard_wait = guard_wait;
        self.hold_for_ms = hold_for_ms;
        self
    }

    pub fn with_batch_idle(mut self, ms: i64) -> Self {
        self.batch_idle_ms = ms.max(0);
        self
    }

    pub fn retried(&self) -> i64 {
        self.retried.load(Ordering::Acquire)
    }

    pub fn gave_up(&self) -> i64 {
        self.gave_up.load(Ordering::Acquire)
    }

    pub fn blocked_spans(&self) -> i64 {
        self.blocked_spans.load(Ordering::Acquire)
    }

    pub fn blocked_ms(&self) -> i64 {
        self.blocked_ms.load(Ordering::Acquire)
    }

    pub fn split_by_guard(seg: &mut SpeechSegment, spans: &[GuardSpan]) -> GuardSplit {
        let start = seg.start_qpc_100ns;
        let n = seg.samples.len();
        let idx = |t: i64| -> usize {
            (((t - start).max(0) as i128 * 16_000 / 10_000_000) as usize).min(n)
        };
        let end = start + (n as i64) * 10_000_000 / 16_000;
        // PRIVACY: treat both Blocked and unresolved Unknown guard spans (padded by GUARD_PAD_100NS) as blocked so guarded audio fails closed.
        let mut raw: Vec<(i64, i64)> = spans
            .iter()
            .filter(|s| s.gate != AudioGate::Allowed)
            .map(|s| {
                (
                    (s.from - TranscriptSource::GUARD_PAD_100NS).max(start),
                    (s.to + TranscriptSource::GUARD_PAD_100NS).min(end),
                )
            })
            .filter(|(a, b)| b > a)
            .collect();
        raw.sort_unstable();
        let mut blocked: Vec<(i64, i64)> = Vec::new();
        for (a, b) in raw {
            match blocked.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => blocked.push((a, b)),
            }
        }
        if blocked.is_empty() {
            let mut apps = spans
                .iter()
                .filter(|s| s.to > start && s.from < end)
                .map(|s| s.app.as_str());
            let first = apps.next().unwrap_or("");
            if apps.all(|a| a == first) {
                return GuardSplit {
                    whole: Some(first.to_string()),
                    ..GuardSplit::default()
                };
            }
        }
        let mut out = GuardSplit::default();
        for &(a, b) in &blocked {
            let (ia, ib) = (idx(a), idx(b));
            // PRIVACY: zero blocked PCM intervals in place before extracting any allowed pieces.
            seg.samples[ia..ib].fill(0.0);
            out.blocked_spans += 1;
            out.blocked_ms += (ib - ia) as i64 * 1000 / 16_000;
        }
        for s in spans.iter().filter(|s| s.gate == AudioGate::Allowed) {
            let mut cur = s.from.max(start);
            let to = s.to.min(end);
            for &(a, b) in blocked.iter().chain(std::iter::once(&(i64::MAX, i64::MAX))) {
                if cur >= to {
                    break;
                }
                if b <= cur {
                    continue;
                }
                let piece_end = a.min(to);
                if piece_end > cur {
                    let (ia, ib) = (idx(cur), idx(piece_end));
                    if ib > ia {
                        let mut samples = Vec::with_capacity(ib - ia);
                        samples.extend_from_slice(&seg.samples[ia..ib]);
                        out.pieces.push(SpeechSegment {
                            samples,
                            start_qpc_100ns: start + (ia as i64) * 10_000_000 / 16_000,
                            duration_ms: ((ib - ia) as i64 * 1000 / 16_000) as i32,
                            app: s.app.clone(),
                        });
                    }
                }
                cur = cur.max(b);
            }
        }
        out
    }

    fn wait_guard_spans(
        &self,
        src: &TranscriptSource,
        seg: &SpeechSegment,
        ct: &CancelToken,
    ) -> Vec<GuardSpan> {
        let mut spans = src.guard_spans_for(seg);
        let until = tick_count64() + self.guard_wait.as_millis() as i64;
        while spans.iter().any(|s| s.gate == AudioGate::Unknown) && tick_count64() < until {
            if ct.wait_timeout(Duration::from_millis(100)) {
                break;
            }
            spans = src.guard_spans_for(seg);
        }
        spans
    }

    pub fn blocked(&self) -> i64 {
        self.blocked.load(Ordering::Acquire)
    }

    pub fn filler(&self) -> i64 {
        self.filler.load(Ordering::Acquire)
    }

    pub fn short(&self) -> i64 {
        self.short.load(Ordering::Acquire)
    }

    pub fn join_pieces(pieces: &[&SpeechSegment]) -> Vec<f32> {
        let total: usize = pieces.iter().map(|p| p.samples.len()).sum::<usize>()
            + pieces.len().saturating_sub(1) * Self::COALESCE_SILENCE_SAMPLES;
        let mut out = Vec::with_capacity(total);
        for (i, p) in pieces.iter().enumerate() {
            if i > 0 {
                out.resize(out.len() + Self::COALESCE_SILENCE_SAMPLES, 0.0);
            }
            out.extend_from_slice(&p.samples);
        }
        out
    }

    fn take_batch(
        &self,
        src: &TranscriptSource,
        first: SpeechSegment,
        ct: &CancelToken,
    ) -> Vec<SpeechSegment> {
        let max_ms = ((self.settings)().audio.max_segment_s.clamp(5, 30) as i64) * 1000;
        let max_samples = (max_ms as usize * 16).min(Self::WHISPER_WINDOW_SAMPLES);
        let mut joined = first.samples.len();
        let mut prev_end = first.start_qpc_100ns + (first.duration_ms as i64) * 10_000;
        let mut batch = vec![first];
        let gen0 = src.generation().0;
        let started = tick_count64();
        let mut last_at = started;
        while joined < max_samples {
            let (pe, len) = (prev_end, joined);
            let wait = if self.batch_idle_ms > 0 {
                Duration::from_millis(100)
            } else {
                Duration::ZERO
            };
            match src.recv_if_timeout(wait, move |next| {
                next.start_qpc_100ns - pe <= Self::COALESCE_GAP_100NS
                    && len + Self::COALESCE_SILENCE_SAMPLES + next.samples.len() <= max_samples
            }) {
                RecvIf::Took(next) => {
                    joined += Self::COALESCE_SILENCE_SAMPLES + next.samples.len();
                    prev_end = next.start_qpc_100ns + (next.duration_ms as i64) * 10_000;
                    batch.push(next);
                    last_at = tick_count64();
                }
                RecvIf::Refused | RecvIf::Closed => break,
                RecvIf::Empty => {
                    let now = tick_count64();
                    if self.batch_idle_ms == 0
                        || ct.is_cancelled()
                        || src.generation().0 != gen0
                        || now - started >= Self::BATCH_MAX_WAIT_MS
                        || (src.open_segment_start().is_none() && now - last_at >= self.batch_idle_ms)
                    {
                        break;
                    }
                }
            }
        }
        batch
    }

    pub fn is_silent(samples: &[f32]) -> bool {
        if samples.is_empty() {
            return true;
        }
        let sum: f64 = samples.iter().map(|&v| (v as f64) * (v as f64)).sum();
        let rms = (sum / samples.len() as f64).sqrt();
        20.0 * rms.max(1e-9).log10() < Self::SILENT_DBFS
    }

    pub const LOOP_MAX_NGRAM: usize = 6;
    pub const LOOP_MIN_REPEATS: usize = 4;
    pub const LOOP_DROP_MAX_WORDS: usize = 3;

    pub fn too_short_to_send(duration_ms: i32) -> bool {
        duration_ms < Self::MIN_TRANSCRIBE_MS
    }

    pub fn normalize_transcript(text: &str) -> String {
        const STRIP: &[char] = &[
            '.', ',', '!', '?', '\u{2026}', '"', '\'', '(', ')', '[', ']', '\u{266A}',
        ];
        let lower = text.trim().to_lowercase();
        let cleaned: String = lower
            .chars()
            .map(|c| if STRIP.contains(&c) { ' ' } else { c })
            .collect();
        cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    pub fn is_filler(text: &str, duration_ms: i32, speech_ms: i64) -> bool {
        let short =
            duration_ms < Self::FILLER_MAX_DURATION_MS || speech_ms < Self::FILLER_MAX_SPEECH_MS;
        if !short {
            return false;
        }
        let norm = Self::normalize_transcript(text);
        norm.is_empty() || FILLER_OUTPUTS.contains(&norm.as_str())
    }

    pub fn collapse_loops(text: &str) -> (String, bool) {
        let toks: Vec<&str> = text.split_whitespace().collect();
        let keys: Vec<String> = toks.iter().map(|t| Self::normalize_transcript(t)).collect();
        let mut out: Vec<&str> = Vec::with_capacity(toks.len());
        let mut looped = false;
        let mut i = 0;
        while i < toks.len() {
            let mut skipped = false;
            for n in 1..=Self::LOOP_MAX_NGRAM {
                if i + n * Self::LOOP_MIN_REPEATS > toks.len() {
                    break;
                }
                let mut reps = 1;
                while i + (reps + 1) * n <= toks.len()
                    && keys[i + reps * n..i + (reps + 1) * n] == keys[i..i + n]
                {
                    reps += 1;
                }
                if reps >= Self::LOOP_MIN_REPEATS {
                    out.extend_from_slice(&toks[i..i + n]);
                    i += reps * n;
                    looped = true;
                    skipped = true;
                    break;
                }
            }
            if !skipped {
                out.push(toks[i]);
                i += 1;
            }
        }
        (out.join(" "), looped)
    }

    pub fn flush_held(&self) {
        // LOCK: snapshot `slots` and drop the map lock before taking each slot and writing to the store.
        let pairs: Vec<(Arc<TranscriptSource>, Arc<HeldSlot>)> = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for (src, slot) in pairs {
            if let Some(h) = slot.take() {
                self.store_held(&src, h, None);
            }
        }
    }

    pub fn run(&self, src: Arc<TranscriptSource>, ct: &CancelToken) {
        let key = Arc::as_ptr(&src) as usize;
        let slot = {
            let mut map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            map.entry(key)
                .or_insert_with(|| (src.clone(), Arc::new(HeldSlot::default())))
                .1
                .clone()
        };
        let worker = self.worker.clone();
        src.set_worker_warming(Arc::new(move || worker.warming()));

        loop {
            if ct.is_cancelled() {
                if let Some(h) = slot.take() {
                    self.store_held(&src, h, Some(ct));
                }
                break;
            }
            let wait = if let Some((due_at, end_qpc, held_at)) = slot.due_and_meta() {
                let rem = due_at - tick_count64();
                if rem <= 0 {
                    let now = tick_count64();
                    if let Some(open) = src.open_segment_start()
                        && open - end_qpc <= Self::JOIN_GAP_100NS
                        && now - held_at < Self::MAX_HOLD_MS
                    {
                        slot.set_due_at(now + 500);
                        Duration::from_millis(100)
                    } else {
                        if let Some(h) = slot.take() {
                            self.store_held(&src, h, Some(ct));
                        }
                        continue;
                    }
                } else {
                    Duration::from_millis((rem as u64).min(100))
                }
            } else {
                Duration::from_millis(100)
            };

            match src.recv_timeout(wait) {
                Ok(Some(seg)) => {
                    let batch = self.take_batch(&src, seg, ct);
                    self.process_batch(&src, batch, &slot, ct);
                }
                Ok(None) => continue,
                Err(QueueClosed) => {
                    if let Some(last) = slot.take() {
                        self.store_held(&src, last, Some(ct));
                    }
                    break;
                }
            }
        }

        let _ = slot.has_held();
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
    }

    fn process_batch(
        &self,
        src: &TranscriptSource,
        batch: Vec<SpeechSegment>,
        slot: &HeldSlot,
        ct: &CancelToken,
    ) {
        let (clear_gen, cleared) = src.generation();
        let combined = Arc::new(CancelSource::new());
        let c1 = combined.clone();
        let _g1 = ct.on_cancel(move || c1.cancel());
        let c2 = combined.clone();
        let _g2 = cleared.on_cancel(move || c2.cancel());
        let tok = combined.token();

        let mut pieces: Vec<(SpeechSegment, Option<AudioVerdict>)> =
            Vec::with_capacity(batch.len());
        let mut spent: Vec<SpeechSegment> = Vec::new();
        let mut cancelled = false;
        for mut seg in batch {
            if cancelled {
                pieces.push((seg, None));
                continue;
            }
            let spans = self.wait_guard_spans(src, &seg, &tok);
            if tok.is_cancelled() {
                if cleared.is_cancelled() && !ct.is_cancelled() {
                    AgentLog::debug(&format!(
                        "transcribe {}: segment cleared (panic or purge) while it waited",
                        src.source()
                    ));
                }
                cancelled = true;
                pieces.push((seg, None));
                continue;
            }
            let split = Self::split_by_guard(&mut seg, &spans);
            if let Some(app) = split.whole {
                let verdict = AudioVerdict {
                    gate: AudioGate::Allowed,
                    app,
                    ..AudioVerdict::default()
                };
                pieces.push((seg, Some(verdict)));
                continue;
            }
            if split.pieces.is_empty() {
                self.blocked.fetch_add(1, Ordering::AcqRel);
                AgentLog::debug(&format!(
                    "transcribe {}: segment spoken while the guard kept audio out, dropped",
                    src.source()
                ));
                pieces.push((seg, None));
                continue;
            }
            self.blocked_spans
                .fetch_add(split.blocked_spans, Ordering::AcqRel);
            self.blocked_ms.fetch_add(split.blocked_ms, Ordering::AcqRel);
            AgentLog::debug(&format!(
                "transcribe {}: {} ms kept out of a segment by the guard, {} piece(s) kept",
                src.source(),
                split.blocked_ms,
                split.pieces.len()
            ));
            for mut piece in split.pieces {
                let verdict = AudioVerdict {
                    gate: AudioGate::Allowed,
                    app: std::mem::take(&mut piece.app),
                    ..AudioVerdict::default()
                };
                pieces.push((piece, Some(verdict)));
            }
            spent.push(seg);
        }

        let labels: Vec<Option<String>> = pieces
            .iter()
            .map(|(p, v)| {
                v.as_ref().map(|v| {
                    let end = p.start_qpc_100ns + (p.duration_ms as i64) * 10_000;
                    src.sound_label(p.start_qpc_100ns, end)
                        .unwrap_or_else(|| v.app.clone())
                })
            })
            .collect();
        let mut i = 0;
        while !cancelled && i < pieces.len() {
            let Some(verdict) = pieces[i].1.clone() else {
                i += 1;
                continue;
            };
            let mut j = i + 1;
            let mut len = pieces[i].0.samples.len();
            while j < pieces.len()
                && labels[j].is_some()
                && labels[j] == labels[i]
                && len + Self::COALESCE_SILENCE_SAMPLES + pieces[j].0.samples.len()
                    <= Self::WHISPER_WINDOW_SAMPLES
            {
                len += Self::COALESCE_SILENCE_SAMPLES + pieces[j].0.samples.len();
                j += 1;
            }
            let start = pieces[i].0.start_qpc_100ns;
            let last = &pieces[j - 1].0;
            let end = last.start_qpc_100ns + (last.duration_ms as i64) * 10_000;
            let duration_ms = ((end - start) / 10_000).clamp(0, i32::MAX as i64) as i32;
            let sent_ms: i64 = pieces[i..j]
                .iter()
                .map(|p| p.0.samples.len() as i64 * 1000 / 16_000)
                .sum();
            if Self::too_short_to_send(sent_ms.clamp(0, i32::MAX as i64) as i32) {
                self.short.fetch_add(1, Ordering::AcqRel);
                AgentLog::debug(&format!(
                    "transcribe {}: segment under {} ms, not sent",
                    src.source(),
                    Self::MIN_TRANSCRIBE_MS
                ));
            } else if pieces[i..j].iter().all(|p| Self::is_silent(&p.0.samples)) {
                self.short.fetch_add(1, Ordering::AcqRel);
                AgentLog::debug(&format!(
                    "transcribe {}: no sound in the window, not sent",
                    src.source()
                ));
            } else if j - i == 1 {
                self.send_group(
                    src,
                    &pieces[i].0.samples,
                    start,
                    duration_ms,
                    verdict,
                    clear_gen,
                    &cleared,
                    &tok,
                    slot,
                    ct,
                );
            } else {
                let mut joined = {
                    let refs: Vec<&SpeechSegment> = pieces[i..j].iter().map(|p| &p.0).collect();
                    Self::join_pieces(&refs)
                };
                self.send_group(
                    src,
                    &joined,
                    start,
                    duration_ms,
                    verdict,
                    clear_gen,
                    &cleared,
                    &tok,
                    slot,
                    ct,
                );
                Pcm::wipe(&mut joined);
            }
            if tok.is_cancelled() {
                cancelled = true;
            }
            i = j;
        }
        // PRIVACY: zeroize all PCM buffers once transcription finishes or is cancelled so audio does not linger in RAM.
        for (mut seg, _) in pieces {
            seg.zeroize_samples();
        }
        for mut seg in spent {
            seg.zeroize_samples();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn send_group(
        &self,
        src: &TranscriptSource,
        samples: &[f32],
        start_qpc: i64,
        duration_ms: i32,
        verdict: AudioVerdict,
        clear_gen: i32,
        cleared: &CancelToken,
        tok: &CancelToken,
        slot: &HeldSlot,
        ct: &CancelToken,
    ) {
        let res = match self.transcribe_with_retry(src, samples, clear_gen, tok) {
            Ok(Some(r)) => {
                src.model_missing_logged.store(false, Ordering::Release);
                r
            }
            Ok(None) => return,
            Err(e) => {
                let model_missing = e.contains("Model not installed");
                if model_missing && !ct.is_cancelled() && !src.note_model_missing() {
                    AgentLog::debug(&format!(
                        "transcribe {}: speech models not installed, segment dropped",
                        src.source()
                    ));
                } else if cleared.is_cancelled() && !ct.is_cancelled() {
                    AgentLog::debug(&format!(
                        "transcribe {}: segment cleared (panic or purge) while it waited",
                        src.source()
                    ));
                } else if !ct.is_cancelled() {
                    AgentLog::warn_err(&format!("transcribe {}", src.source()), &e);
                }
                return;
            }
        };
        if !res.speech || res.text.trim().is_empty() {
            return;
        }
        let speech_ms = if res.speech_ms > 0 { res.speech_ms } else { i64::MAX };
        if Self::is_filler(&res.text, duration_ms, speech_ms) {
            self.filler.fetch_add(1, Ordering::AcqRel);
            AgentLog::debug(&format!(
                "transcribe {}: filler output on a short clip, dropped",
                src.source()
            ));
            return;
        }
        let (text, looped) = Self::collapse_loops(res.text.trim());
        if looped && text.split_whitespace().count() <= Self::LOOP_DROP_MAX_WORDS {
            self.filler.fetch_add(1, Ordering::AcqRel);
            AgentLog::debug(&format!(
                "transcribe {}: repetition loop output, dropped",
                src.source()
            ));
            return;
        }
        let end = start_qpc + (duration_ms as i64) * 10_000;
        let now_ms = tick_count64();
        let mut cur = HeldTranscript {
            ts: Self::qpc_to_wall(start_qpc),
            duration_ms,
            raw: text,
            language: res.language,
            app: src
                .sound_label(start_qpc, end)
                .unwrap_or_else(|| verdict.app.clone()),
            fg_app: verdict.app,
            clear_gen,
            end_qpc: end,
            due_at: now_ms + self.hold_for_ms,
            held_at: now_ms,
            forced: Vec::new(),
        };
        if let Some(mut held) = slot.take() {
            if held.clear_gen == clear_gen && start_qpc - held.end_qpc <= Self::JOIN_GAP_100NS {
                // PRIVACY: scan across adjacent segment boundaries so sensitive tokens split between two clips are still redacted before either is stored.
                let opts = RedactionOptions::from_privacy(&(self.settings)().privacy);
                let (a, b) = Self::boundary_spans(&held.raw, &cur.raw, opts);
                held.forced.extend(a);
                cur.forced.extend(b);
            }
            self.store_held(src, held, Some(ct));
        }
        slot.put(cur);
    }

    fn transcribe_with_retry(
        &self,
        src: &TranscriptSource,
        samples: &[f32],
        clear_gen: i32,
        ct: &CancelToken,
    ) -> Result<Option<TranscribeResult>, String> {
        let mut attempt = 1;
        loop {
            let lang = (self.settings)().audio.language;
            match self.worker.transcribe(samples, src.source(), &lang, ct) {
                Ok(r) => {
                    src.note_model_loading(false);
                    return Ok(Some(r));
                }
                Err(e) if e.model_loading() => {
                    src.note_model_loading(true);
                    AgentLog::debug(&format!(
                        "transcribe {}: {} Segment kept",
                        src.source(),
                        e.message()
                    ));
                    if ct.wait_timeout(Self::LOADING_WAIT) {
                        return Ok(None);
                    }
                    if src.clear_gen() != clear_gen {
                        return Ok(None);
                    }
                }
                Err(WorkerError::Reply(msg)) => {
                    src.note_model_loading(false);
                    return Err(msg);
                }
                Err(WorkerError::Cancelled) if ct.is_cancelled() => return Ok(None),
                Err(e) if attempt < Self::MAX_ATTEMPTS => {
                    self.retried.fetch_add(1, Ordering::AcqRel);
                    let delay = (self.retry_delay)(attempt);
                    AgentLog::debug(&format!(
                        "transcribe {}: {} Segment kept, try {} in {:.1} s",
                        src.source(),
                        e.message(),
                        attempt + 1,
                        delay.as_secs_f64()
                    ));
                    if ct.wait_timeout(delay) {
                        return Ok(None);
                    }
                    if src.clear_gen() != clear_gen {
                        AgentLog::debug(&format!(
                            "transcribe {}: segment cleared while it waited for the worker",
                            src.source()
                        ));
                        return Ok(None);
                    }
                    attempt += 1;
                }
                Err(e) => {
                    src.note_model_loading(false);
                    self.gave_up.fetch_add(1, Ordering::AcqRel);
                    src.note_dropped_at(tick_count64(), samples.len() as i64 / 16);
                    return Err(format!(
                        "segment dropped after {} tries: {}",
                        Self::MAX_ATTEMPTS,
                        e.message()
                    ));
                }
            }
        }
    }

    fn store_held(&self, src: &TranscriptSource, h: HeldTranscript, ct: Option<&CancelToken>) {
        // PRIVACY: drop held transcripts if `clear_gen` advanced during a panic or purge while the clip waited.
        if src.clear_gen() != h.clear_gen {
            AgentLog::debug(&format!("transcribe {}: held transcript cleared", src.source()));
            return;
        }
        if br_contracts::developer::effective_fake_inference(
            &(self.settings)(),
            br_integrity::is_release_build(),
        ) {
            if !self.fake_logged.swap(true, Ordering::AcqRel) {
                AgentLog::info("fake inference: transcripts not stored");
            }
            return;
        }
        let Some(mut store) = (self.store)() else {
            return;
        };
        // PRIVACY: redact the transcript (including cross-boundary spans) before writing to the store.
        let opts = RedactionOptions::from_privacy(&(self.settings)().privacy);
        let text = Self::redact(&h.raw, opts, Some(&h.forced));
        if text.is_empty() {
            return;
        }
        let cap = NewAudioCapture {
            ts: h.ts,
            source: src.source().to_string(),
            duration_ms: h.duration_ms,
            text,
            language: h.language,
            app: h.app,
            fg_app: h.fg_app,
        };
        let mut res = store.add_audio_capture(&cap);
        for attempt in 1..Self::STORE_ATTEMPTS {
            let (Err(AudioStoreError::Temporary(msg)), Some(ct)) = (&res, ct) else {
                break;
            };
            AgentLog::debug(&format!(
                "transcribe {}: store: {msg} Transcript kept, tried again",
                src.source()
            ));
            // PRIVACY: a transcript cleared by a panic or purge while it waited is not stored.
            let until = Instant::now() + (self.retry_delay)(attempt);
            while Instant::now() < until && src.clear_gen() == h.clear_gen {
                if ct.wait_timeout(Duration::from_millis(100)) {
                    break;
                }
            }
            if ct.is_cancelled() || src.clear_gen() != h.clear_gen {
                break;
            }
            let Some(now_open) = (self.store)() else {
                break;
            };
            store = now_open;
            res = store.add_audio_capture(&cap);
        }
        match res {
            Ok(_) => {
                crate::host::gate_signals::transcript(cap.ts.timestamp_millis(), src.source(), &cap.text);
                (self.stored)()
            }
            // PRIVACY: honor the store purge fence by dropping segments whose timestamp falls inside a purged window.
            Err(AudioStoreError::PurgedWindow) => {
                AgentLog::debug(&format!(
                    "transcribe {}: segment inside a purged window dropped",
                    src.source()
                ));
            }
            Err(e) => {
                AgentLog::warn_err(&format!("transcribe {}: store", src.source()), &e.to_string());
            }
        }
    }

    pub fn redact(raw: &str, o: RedactionOptions, forced: Option<&[(usize, usize)]>) -> String {
        let mut spans = Redactor::transcript_spans(raw, o);
        if let Some(extra) = forced
            && !extra.is_empty()
        {
            spans.extend_from_slice(extra);
            spans = Redactor::merge(&spans, raw.chars().count());
        }
        Redactor::remove(raw, &spans)
    }

    pub fn boundary_spans(
        first: &str,
        second: &str,
        o: RedactionOptions,
    ) -> BoundarySpanPair {
        let mut a = Vec::new();
        let mut b = Vec::new();
        let first_len = first.chars().count();
        let cut = first_len + 1;
        let joined = format!("{first} {second}");
        for (s, e) in Redactor::transcript_spans(&joined, o) {
            if s < first_len {
                a.push((s, e.min(first_len)));
            }
            if e > cut {
                b.push((s.saturating_sub(cut), e - cut));
            }
        }
        (a, b)
    }

    pub fn qpc_to_wall(qpc_100ns: i64) -> DateTime<Utc> {
        let now = OutputCapture::qpc_100ns(qpc());
        let delta_ns = (now - qpc_100ns).saturating_mul(100);
        Utc::now() - ChronoDuration::nanoseconds(delta_ns)
    }
}
