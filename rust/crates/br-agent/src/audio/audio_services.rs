// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! LoopbackHub, AudioReplayEncoder, TranscriptSource, AudioGuardTimeline, and Transcriber (`Audio\AudioServices.cs`).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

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

/// One process-loopback stream (48 kHz stereo 16-bit, own process tree excluded) shared by the
/// replay and system transcripts. Restarts with backoff when the stream ends (A13).
pub struct LoopbackHub {
    open: OpenStreamFn,
    state: Mutex<HubState>,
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
            if g.capture.is_none() {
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
        if let Some(d) = dead {
            d.stop();
        }
        res
    }

    /// Called from status tick: restarts an ended stream once backoff allows.
    pub fn check_health(self: &Arc<Self>, now_ms: i64) -> bool {
        // D1: recover if a panic poisoned the state mutex instead of staying "busy" forever.
        let Some(mut g) = crate::util::try_lock_recover(&self.state, "loopback_hub") else {
            return false;
        };
        if g.subs.is_empty() {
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
        if let Some(c) = stop {
            c.stop();
        }
    }

    fn dispatch(&self, data: &[u8], frames: usize, qpc: i64, silent: bool) {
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

/// Desktop audio for the replay: AAC into a RAM ring with QPC timestamps (`AudioReplayEncoder`).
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

    /// The packet goes into the ring as silence: no sound, near silence, or muted by the guard (D1). Pure.
    pub fn quiet(silent: bool, muted: bool, data: &[u8]) -> bool {
        silent || muted || Self::is_near_silent_16(data)
    }

    pub fn is_all_zero(data: &[u8]) -> bool {
        data.iter().all(|&b| b == 0)
    }

    /// Peak below about -54 dBFS on 16-bit PCM: dither and idle-device noise.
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

/// Guard verdicts over time for one audio source (A-H2).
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

    /// Blocked when any verdict in `[start, end]` blocks, Unknown when one is still unresolved,
    /// else Allowed with the app in front for most of the span.
    pub fn check(&self, start: i64, end: i64) -> AudioVerdict {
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
            // 0.4.6 A6: a later scan vouches for the Unknown span when it saw the same
            // foreground event (epoch) or the same window (hwnd) under a later epoch.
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

    /// 0.4.6 A6: the verdicts over `[start, end]` as consecutive spans (neighbours with the same
    /// gate and app merged). Audio before the first entry (minus the start slack) is one
    /// Blocked span, as in [`Self::check`].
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

/// 0.4.6 A6: result of [`Transcriber::split_by_guard`].
#[derive(Debug, Default)]
pub struct GuardSplit {
    /// Set when the whole segment is allowed under this one label (no pieces made).
    pub whole: Option<String>,
    pub pieces: Vec<SpeechSegment>,
    pub blocked_spans: i64,
    pub blocked_ms: i64,
}

/// 0.4.6 A6: one stretch of a segment with a single guard verdict.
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

/// 0.4.6 A3: share of speech dropped over the last 10 minutes, in 1-minute buckets. Pure:
/// `now_ms` is injected (agent: `tick_count64`).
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
    /// Do not judge on less than a minute of speech (decision A-Q3).
    pub const MIN_PRODUCED_MS: i64 = 60_000;
    /// The warning turns on at this share and off below [`Self::OFF_SHARE`] (hysteresis).
    pub const ON_SHARE: f64 = 0.20;
    pub const OFF_SHARE: f64 = 0.10;

    pub fn new() -> Self {
        Self { buckets: [LossBucket::default(); Self::MINUTES], head_minute: i64::MIN }
    }

    /// Moves the head to `now_ms`'s minute, clearing buckets that fell out of the window.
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

    /// Dropped / produced over the last 10 minutes; `None` below [`Self::MIN_PRODUCED_MS`].
    pub fn share(&mut self, now_ms: i64) -> Option<f64> {
        self.advance(now_ms);
        let produced: i64 = self.buckets.iter().map(|b| b.produced_ms).sum();
        let dropped: i64 = self.buckets.iter().map(|b| b.dropped_ms).sum();
        if produced < Self::MIN_PRODUCED_MS {
            return None;
        }
        Some((dropped as f64 / produced as f64).min(1.0))
    }

    /// Next `dropping` flag: on at 20 %, off below 10 % or without enough speech to judge.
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

/// Speech transcripts for one source (`"system"` or `"mic"`): 16 kHz mono, energy gate and segmenter.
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
    /// 0.4.6 A3: audio dropped (queue eviction, gave up), total milliseconds.
    dropped_ms: AtomicI64,
    loss: Mutex<AudioLossWindow>,
    dropping: AtomicBool,
    /// 0.4.6 A4: "Model not installed" already logged (once until a transcript works again).
    model_missing_logged: AtomicBool,
    /// 0.4.6 A7: system audio only: which app made the sound.
    session_meter: Mutex<Option<Arc<SessionMeter>>>,
    disposed: AtomicBool,
}

/// Error returned by [`TranscriptSource::recv_timeout`] when the queue is closed and empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueClosed;

impl TranscriptSource {
    /// Initial queue capacity (segments). The bound is [`Self::QUEUE_MAX_AUDIO_MS`].
    pub const QUEUE_SEGMENTS: usize = 8;
    /// 0.4.6 A1 (decision A-Q1): the queue holds at most 120 s of audio per source (about
    /// 7.7 MB at 16 kHz float); the oldest segments beyond it are dropped and counted.
    pub const QUEUE_MAX_AUDIO_MS: i64 = 120_000;
    /// Safety cap on the number of queued segments (many tiny pieces).
    pub const QUEUE_MAX_SEGMENTS: usize = 64;
    pub const GUARD_PAD_100NS: i64 = 2_500_000;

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
        })
    }

    /// 0.4.6 A7: labels this source's speech by the loudest audio session (system audio).
    /// The source owns the meter: it is stopped with the source.
    pub fn set_session_meter(&self, meter: Arc<SessionMeter>) {
        let old = self
            .session_meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(meter);
        if let Some(m) = old {
            m.stop();
        }
    }

    /// 0.4.6 A7: the app that made the sound over `[start, end]`, when known.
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

    /// Creates a detached source for unit tests (no WASAPI device opened).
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

    /// 0.4.6 A3: milliseconds of audio dropped so far (queue eviction and gave up).
    pub fn dropped_ms(&self) -> i64 {
        self.dropped_ms.load(Ordering::Acquire)
    }

    /// 0.4.6 A3: counts `ms` of audio as dropped (queue eviction, or the transcriber gave up).
    /// Guard-blocked, short, filler and cleared segments are not drops.
    pub fn note_dropped_at(&self, now_ms: i64, ms: i64) {
        let ms = ms.max(0);
        self.dropped_ms.fetch_add(ms, Ordering::AcqRel);
        self.loss.lock().unwrap_or_else(|e| e.into_inner()).note_dropped(now_ms, ms);
    }

    /// 0.4.6 A3: share of speech dropped in the last 10 minutes (`None`: under a minute of speech).
    pub fn loss_share_at(&self, now_ms: i64) -> Option<f64> {
        self.loss.lock().unwrap_or_else(|e| e.into_inner()).share(now_ms)
    }

    /// 0.4.6 A4: the worker answered "Model not installed"; true only the first time (log once
    /// per source until a transcript works again).
    pub fn note_model_missing(&self) -> bool {
        !self.model_missing_logged.swap(true, Ordering::AcqRel)
    }

    /// 0.4.6 A3: the drop warning is on (20 % on, below 10 % off).
    pub fn dropping(&self) -> bool {
        self.dropping.load(Ordering::Acquire)
    }

    /// 0.4.6 A3: re-evaluates the drop warning (status tick, 1 s). Returns the new value when it
    /// changed and logs the change once.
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

    /// 0.4.6 A6: guard spans over the segment (no padding; the Transcriber pads Blocked spans).
    pub fn guard_spans_for(&self, s: &SpeechSegment) -> Vec<GuardSpan> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.guard_timeline.spans(
            s.start_qpc_100ns,
            s.start_qpc_100ns + (s.duration_ms as i64) * 10_000,
        )
    }

    pub fn guard_for(&self, s: &SpeechSegment) -> AudioVerdict {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.guard_timeline.check(
            s.start_qpc_100ns - Self::GUARD_PAD_100NS,
            s.start_qpc_100ns + (s.duration_ms as i64) * 10_000 + Self::GUARD_PAD_100NS,
        )
    }

    /// Feeds PCM directly (used by WASAPI callback and tests).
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
        for seg in produced {
            self.enqueue_segment(seg);
        }
    }

    /// Enqueues a segment directly (used by `on_pcm`, `flush`, and tests).
    pub fn enqueue_segment(&self, seg: SpeechSegment) {
        let _ = self.enqueue_segment_for_test(seg);
    }

    /// Enqueues a segment and, if an oldest segment was evicted, returns it after zeroization
    /// along with its original sample count (for tests).
    pub fn enqueue_segment_for_test(&self, seg: SpeechSegment) -> Option<(SpeechSegment, usize)> {
        self.enqueue_segment_at(seg, tick_count64())
    }

    /// [`Self::enqueue_segment_for_test`] with the loss-window clock injected (0.4.6 A3 tests).
    pub fn enqueue_segment_at(
        &self,
        seg: SpeechSegment,
        now_ms: i64,
    ) -> Option<(SpeechSegment, usize)> {
        self.segments_count.fetch_add(1, Ordering::AcqRel);
        let produced_ms = seg.duration_ms.max(0) as i64;
        let evicted = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.closed {
                let mut s = seg;
                s.zeroize_samples();
                return None;
            }
            let mut queued_ms: i64 = q.items.iter().map(|s| s.duration_ms.max(0) as i64).sum();
            let new_ms = seg.duration_ms.max(0) as i64;
            let mut ev = Vec::new();
            let cap = (self.settings)().budget.transcribe_queue.max(1);
            while !q.items.is_empty()
                && (queued_ms + new_ms > Self::QUEUE_MAX_AUDIO_MS || q.items.len() >= cap)
            {
                if let Some(old) = q.items.pop_front() {
                    queued_ms -= old.duration_ms.max(0) as i64;
                    ev.push(old);
                }
            }
            q.items.push_back(seg);
            self.queue_cv.notify_one();
            ev
        };
        self.loss
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_produced(now_ms, produced_ms);
        let dropped = evicted.len() as i64;
        if dropped > 0 {
            let ms: i64 = evicted.iter().map(|s| s.duration_ms.max(0) as i64).sum();
            self.note_dropped_at(now_ms, ms);
        }
        let mut first: Option<(SpeechSegment, usize)> = None;
        for mut old in evicted {
            let orig_len = old.samples.len();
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
                    "transcribe {}: the worker is behind, {} s of audio wait and the oldest was dropped ({n} so far{})",
                    self.source,
                    Self::QUEUE_MAX_AUDIO_MS / 1000,
                    self.loss_share_at(now_ms)
                        .map(|p| format!(", {:.0} % of speech in the last 10 min", p * 100.0))
                        .unwrap_or_default()
                ));
            }
            return Some((old, orig_len));
        }
        None
    }

    /// Waits up to `timeout` for a segment; returns `Ok(Some(seg))`, `Ok(None)` on timeout,
    /// or `Err(QueueClosed)` when the queue is closed and empty.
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

    /// 0.4.6 A1: `(start_qpc_100ns, duration_ms)` of the queue head, without copying PCM.
    pub fn peek_front_meta(&self) -> Option<(i64, i32)> {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .front()
            .map(|s| (s.start_qpc_100ns, s.duration_ms))
    }

    /// 0.4.6 A1: pops the queue head only when `take(start_qpc_100ns, duration_ms)` says so
    /// (checked under the queue lock, so an eviction between peek and pop cannot slip in).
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

    /// Panic or purge reaching replay window: drops buffered & queued audio and cancels waits.
    pub fn clear(&self) {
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
            m.clear();
        }
    }

    fn wipe(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.segmenter.clear();
        Pcm::wipe(&mut g.buf);
        if let Some(ref mut r) = g.resampler {
            r.reset();
        }
        {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            while let Some(mut s) = q.items.pop_front() {
                s.zeroize_samples();
            }
        }
        self.has_buffered.store(false, Ordering::Release);
    }

    pub fn stop(&self) {
        if self.disposed.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(m) = self
            .session_meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            m.stop();
        }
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
        {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.closed = true;
            self.queue_cv.notify_all();
        }
        self.wipe();
    }
}

impl Drop for TranscriptSource {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Minimal store surface for [`Transcriber`] (implemented for [`EncryptedStore`] and fakes).
pub trait AudioStore: Send + Sync {
    fn add_audio_capture(&self, cap: &NewAudioCapture) -> Result<String, AudioStoreError>;
}

#[derive(Debug, Clone)]
pub enum AudioStoreError {
    PurgedWindow,
    Other(String),
}

impl std::fmt::Display for AudioStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PurgedWindow => write!(f, "purged window"),
            Self::Other(s) => write!(f, "{s}"),
        }
    }
}

impl AudioStore for EncryptedStore {
    fn add_audio_capture(&self, cap: &NewAudioCapture) -> Result<String, AudioStoreError> {
        self.add_audio_capture(cap).map_err(|e| match e {
            StoreError::PurgedWindow(_) => AudioStoreError::PurgedWindow,
            other => AudioStoreError::Other(other.to_string()),
        })
    }
}

/// Transcription backend (implemented for [`WorkerClient`] and test fakes).
pub trait TranscribeBackend: Send + Sync {
    fn transcribe(
        &self,
        pcm_16k_mono: &[f32],
        source: &str,
        language: &str,
        ct: &CancelToken,
    ) -> Result<TranscribeResult, WorkerError>;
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
}

struct HeldTranscript {
    ts: DateTime<Utc>,
    duration_ms: i32,
    raw: String,
    language: String,
    app: String,
    /// 0.4.6 A7: the app in front (the guard's label); `app` is the sound source.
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
/// Character-index span pair `(first_spans, second_spans)` returned by [`Transcriber::boundary_spans`].
pub type BoundarySpanPair = (Vec<(usize, usize)>, Vec<(usize, usize)>);

/// Sends speech segments to the worker and stores redacted transcripts (`Transcriber`).
pub struct Transcriber {
    worker: Arc<dyn TranscribeBackend>,
    store: AudioStoreProvider,
    settings: SettingsProvider,
    stored: Arc<dyn Fn() + Send + Sync>,
    retry_delay: RetryDelayFn,
    guard_wait: Duration,
    hold_for_ms: i64,
    slots: Mutex<HeldSlotMap>,
    retried: AtomicI64,
    gave_up: AtomicI64,
    blocked: AtomicI64,
    blocked_spans: AtomicI64,
    blocked_ms: AtomicI64,
    /// 0.4.6 S2: "transcripts not stored" logged once per run.
    fake_logged: AtomicBool,
    filler: AtomicI64,
    short: AtomicI64,
}

/// 0.4.6 A2: Whisper outputs on short or nearly silent clips that are not real speech
/// (normalised: lowercase, no punctuation). English only (decision A-Q2).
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
    // "Subtitles by the Amara.org community" after normalising (the dot is stripped).
    "subtitles by the amara org community",
];

impl Transcriber {
    pub const MAX_ATTEMPTS: i32 = 7;
    pub const HOLD_MS: i64 = 4000;
    pub const JOIN_GAP_100NS: i64 = 30_000_000;
    pub const MAX_HOLD_MS: i64 = 120_000;
    /// How long a segment waits before asking again while the worker loads Whisper in the
    /// background (0.4.4-beta.hotfix1). Loading does not count as a failed try.
    pub const LOADING_WAIT: Duration = Duration::from_secs(5);
    /// 0.4.6 A2: a joined group shorter than this is not sent to Whisper.
    pub const MIN_TRANSCRIBE_MS: i32 = 1_500;
    /// A2: filler outputs are dropped only on clips shorter than this ...
    pub const FILLER_MAX_DURATION_MS: i32 = 5_000;
    /// ... or with less VAD speech than this.
    pub const FILLER_MAX_SPEECH_MS: i64 = 2_000;
    /// 0.4.6 A1: queued segments are joined only when the next starts at most this long
    /// after the previous one ends.
    pub const COALESCE_GAP_100NS: i64 = 100_000_000;
    /// A1: silence put between joined pieces (300 ms at 16 kHz).
    pub const COALESCE_SILENCE_SAMPLES: usize = 4_800;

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

    pub fn retried(&self) -> i64 {
        self.retried.load(Ordering::Acquire)
    }

    pub fn gave_up(&self) -> i64 {
        self.gave_up.load(Ordering::Acquire)
    }

    /// 0.4.6 A6: blocked stretches cut out of segments that were otherwise kept.
    pub fn blocked_spans(&self) -> i64 {
        self.blocked_spans.load(Ordering::Acquire)
    }

    /// 0.4.6 A6: audio cut out by blocked stretches, in ms.
    pub fn blocked_ms(&self) -> i64 {
        self.blocked_ms.load(Ordering::Acquire)
    }

    /// 0.4.6 A6: splits `seg` by guard verdict. Blocked and still-Unknown stretches, padded by
    /// [`TranscriptSource::GUARD_PAD_100NS`] on both sides, are zeroed in `seg` itself; every
    /// allowed stretch with one app label becomes its own piece (exact-size copy, `app` set to
    /// the label). When the whole segment is allowed under one label, `whole` is that label and
    /// no copy is made.
    pub fn split_by_guard(seg: &mut SpeechSegment, spans: &[GuardSpan]) -> GuardSplit {
        let start = seg.start_qpc_100ns;
        let n = seg.samples.len();
        let idx = |t: i64| -> usize {
            (((t - start).max(0) as i128 * 16_000 / 10_000_000) as usize).min(n)
        };
        let end = start + (n as i64) * 10_000_000 / 16_000;
        // Blocked ranges (Unknown counts as Blocked), padded, clipped and merged.
        let mut blocked: Vec<(i64, i64)> = Vec::new();
        for s in spans.iter().filter(|s| s.gate != AudioGate::Allowed) {
            let a = (s.from - TranscriptSource::GUARD_PAD_100NS).max(start);
            let b = (s.to + TranscriptSource::GUARD_PAD_100NS).min(end);
            if b <= a {
                continue;
            }
            match blocked.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => blocked.push((a, b)),
            }
        }
        if blocked.is_empty() {
            let mut apps = spans.iter().map(|s| s.app.as_str());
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
            seg.samples[ia..ib].fill(0.0);
            out.blocked_spans += 1;
            out.blocked_ms += (ib - ia) as i64 * 1000 / 16_000;
        }
        // Allowed stretches: allowed spans minus the padded blocked ranges.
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

    /// 0.4.6 A6: guard spans for `seg`, waiting up to `guard_wait` while any is Unknown.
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

    /// A2: transcripts dropped as filler (never held or stored).
    pub fn filler(&self) -> i64 {
        self.filler.load(Ordering::Acquire)
    }

    /// A2: segments or joined groups not sent because they were under [`Self::MIN_TRANSCRIBE_MS`].
    pub fn short(&self) -> i64 {
        self.short.load(Ordering::Acquire)
    }

    /// 0.4.6 A1: joins pieces into one buffer of exact capacity with
    /// [`Self::COALESCE_SILENCE_SAMPLES`] zeros between them. The caller wipes it with
    /// [`Pcm::wipe`] after use.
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

    /// 0.4.6 A1: when the worker is behind, takes more queued segments of the same source
    /// while each starts within [`Self::COALESCE_GAP_100NS`] of the previous end and the
    /// sum stays within `audio.maxSegmentS`. When the worker keeps up the queue is empty.
    fn take_batch(&self, src: &TranscriptSource, first: SpeechSegment) -> Vec<SpeechSegment> {
        let max_ms = ((self.settings)().audio.max_segment_s.clamp(5, 30) as i64) * 1000;
        let mut total = first.duration_ms.max(0) as i64;
        let mut prev_end = first.start_qpc_100ns + (first.duration_ms as i64) * 10_000;
        let mut batch = vec![first];
        loop {
            let (pe, tot) = (prev_end, total);
            let Some(next) = src.try_recv_if(move |start, dur| {
                start - pe <= Self::COALESCE_GAP_100NS && tot + dur.max(0) as i64 <= max_ms
            }) else {
                break;
            };
            total += next.duration_ms.max(0) as i64;
            prev_end = next.start_qpc_100ns + (next.duration_ms as i64) * 10_000;
            batch.push(next);
        }
        batch
    }

    /// 0.4.6 A2: a segment or joined group under [`Self::MIN_TRANSCRIBE_MS`] is not sent.
    pub fn too_short_to_send(duration_ms: i32) -> bool {
        duration_ms < Self::MIN_TRANSCRIBE_MS
    }

    /// A2: trim, lowercase, strip `. , ! ? ... " ' ( ) [ ]` and the music note, collapse spaces.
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

    /// 0.4.6 A2: true when a short or nearly silent clip's text is a known Whisper filler
    /// output, or nothing but punctuation and music notes. Filler words inside long speech are
    /// kept.
    pub fn is_filler(text: &str, duration_ms: i32, speech_ms: i64) -> bool {
        let short =
            duration_ms < Self::FILLER_MAX_DURATION_MS || speech_ms < Self::FILLER_MAX_SPEECH_MS;
        if !short {
            return false;
        }
        let norm = Self::normalize_transcript(text);
        norm.is_empty() || FILLER_OUTPUTS.contains(&norm.as_str())
    }

    /// Stores every held transcript now (session end, shutdown).
    pub fn flush_held(&self) {
        let pairs: Vec<(Arc<TranscriptSource>, Arc<HeldSlot>)> = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for (src, slot) in pairs {
            if let Some(h) = slot.take() {
                self.store_held(&src, h);
            }
        }
    }

    /// Blocking consumer loop for one [`TranscriptSource`].
    pub fn run(&self, src: Arc<TranscriptSource>, ct: &CancelToken) {
        let key = Arc::as_ptr(&src) as usize;
        let slot = {
            let mut map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            map.entry(key)
                .or_insert_with(|| (src.clone(), Arc::new(HeldSlot::default())))
                .1
                .clone()
        };

        loop {
            if ct.is_cancelled() {
                if let Some(h) = slot.take() {
                    self.store_held(&src, h);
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
                            self.store_held(&src, h);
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
                    let batch = self.take_batch(&src, seg);
                    self.process_batch(&src, batch, &slot, ct);
                }
                Ok(None) => continue,
                Err(QueueClosed) => {
                    if let Some(last) = slot.take() {
                        self.store_held(&src, last);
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

    /// A1/A2: guard per piece, join consecutive allowed pieces with the same app label, drop
    /// groups under [`Self::MIN_TRANSCRIBE_MS`], send each group as one call. Every piece is
    /// zeroized at the end; a joined buffer is wiped right after its call.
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
        // 0.4.6 A6: segments split into pieces; their (partly zeroed) PCM is wiped at the end.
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

        let mut i = 0;
        while !cancelled && i < pieces.len() {
            let Some(verdict) = pieces[i].1.clone() else {
                i += 1;
                continue;
            };
            let mut j = i + 1;
            while j < pieces.len() && pieces[j].1.as_ref().is_some_and(|w| w.app == verdict.app) {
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
                // 0.4.6 A4 (F7): models missing: one warning per source, then debug only.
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
        // 0.4.6 A2: VAD speech length from the worker; 0 means a worker before 0.4.6 (unknown),
        // then only the clip length decides "short".
        let speech_ms = if res.speech_ms > 0 { res.speech_ms } else { i64::MAX };
        if Self::is_filler(&res.text, duration_ms, speech_ms) {
            self.filler.fetch_add(1, Ordering::AcqRel);
            AgentLog::debug(&format!(
                "transcribe {}: filler output on a short clip, dropped",
                src.source()
            ));
            return;
        }
        let end = start_qpc + (duration_ms as i64) * 10_000;
        let now_ms = tick_count64();
        let mut cur = HeldTranscript {
            ts: Self::qpc_to_wall(start_qpc),
            duration_ms,
            raw: res.text.trim().to_string(),
            language: res.language,
            // 0.4.6 A7: system audio is labelled by the app that made the sound.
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
                let opts = RedactionOptions::from_privacy(&(self.settings)().privacy);
                let (a, b) = Self::boundary_spans(&held.raw, &cur.raw, opts);
                held.forced.extend(a);
                cur.forced.extend(b);
            }
            self.store_held(src, held);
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
                Ok(r) => return Ok(Some(r)),
                Err(e) if e.model_loading() => {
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
                Err(WorkerError::Reply(msg)) => return Err(msg),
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
                    self.gave_up.fetch_add(1, Ordering::AcqRel);
                    // 0.4.6 A3: 16 kHz mono, so samples / 16 = milliseconds.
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

    fn store_held(&self, src: &TranscriptSource, h: HeldTranscript) {
        if src.clear_gen() != h.clear_gen {
            AgentLog::debug(&format!("transcribe {}: held transcript cleared", src.source()));
            return;
        }
        // 0.4.6 S2: fake transcripts are never stored as if a real model heard them.
        if br_contracts::developer::effective_fake_inference(
            &(self.settings)(),
            br_integrity::is_release_build(),
        ) {
            if !self.fake_logged.swap(true, Ordering::AcqRel) {
                AgentLog::info("fake inference: transcripts not stored");
            }
            return;
        }
        let Some(store) = (self.store)() else {
            return;
        };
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
        match store.add_audio_capture(&cap) {
            Ok(_) => (self.stored)(),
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

    /// Transcript text with the text detectors' spans and `forced` spans left out. Pure.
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

    /// Spans of two neighbouring transcripts found in their joined text, split back onto each (A-M7). Pure.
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

    /// Maps a QPC time (100 ns) to wall clock using the current offset.
    pub fn qpc_to_wall(qpc_100ns: i64) -> DateTime<Utc> {
        let now = OutputCapture::qpc_100ns(qpc());
        let delta_ns = (now - qpc_100ns).saturating_mul(100);
        Utc::now() - ChronoDuration::nanoseconds(delta_ns)
    }
}
