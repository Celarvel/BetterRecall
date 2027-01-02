// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Per-output capture coordinator, keyframe clock, event triggers, and replay mask merger.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use br_contracts::{ReplaySettings, ReplayTextReason, ReplayTextStatus, Settings};
use chrono::{DateTime, Duration as ChronoDuration, Utc};

use crate::audio::{AudioReplayEncoder, LoopbackHub, SessionMeter};
use crate::capture::change_map::CapturePolicy;
use crate::capture::gpu_devices::{AdapterInfo, GpuDeviceCache, GpuDevices, OutputInfo};
use crate::capture::keyframe_pipeline::{KeyframePipeline, UncheckedMonitors};
use crate::capture::monitor_selection::MonitorSelection;
use crate::capture::output_capture::{
    BackendKind, DownReason, GrabCheck, KeyframeRequest, OutputCapture,
};
use crate::capture::wgc_borderless::{Borderless, BorderlessGate};
use crate::guardrails::{
    AudioGate, GrabApproval, GuardReason, GuardSnapshot, GuardrailService, WindowInfo,
    WindowInspector,
};
use crate::native::{MASK_EVERYTHING, Rect, last_input_and_idle_ms, qpc, tick_count64};
use crate::privacy::window_text::{self, TitledWindow};
use crate::privacy::{RedactionMasks, RedactionOptions};
use crate::replay::{MediaFoundationRuntime, ReplayEngine, ReplayEngineConfig};
use crate::seams::CaptureSubsystem;
use crate::util::{AgentLog, RetryBackoff};

type SettingsProvider = Arc<dyn Fn() -> Settings + Send + Sync>;
type BoolProvider = Arc<dyn Fn() -> bool + Send + Sync>;

struct TickState {
    last_keyframe_tick: i64,
    last_sample_tick: i64,
    last_event_trigger: i64,
    last_input_tick: u32,
    input_burst: bool,
    was_paused: bool,
    pause_sample_grabs: i64,
    pause_ocr_at_start: i64,
    pause_start_ms: i64,
    sample_interval_logged_ms: i64,
}

struct OutputsState {
    outputs: Vec<Arc<OutputCapture>>,
    layout_gen: i32,
}

type RebuildWake = (Mutex<(Option<&'static str>, bool)>, Condvar);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplayTextInput {
    pub unchecked_ms: i64,
    pub applies: bool,
    pub starting: bool,
    pub reads_working: bool,
    pub ocr_failing: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplayTextLatch {
    pub shown: Option<ReplayTextReason>,
    pub ok_since_ms: Option<i64>,
}

pub struct CaptureService {
    settings: SettingsProvider,
    keyframes_paused: BoolProvider,
    replay_paused_fn: BoolProvider,
    samples_paused: Option<BoolProvider>,
    pause_keeps_held: Option<BoolProvider>,
    perf_context: Option<PerfContextProvider>,
    guard: Arc<GuardrailService>,
    pipeline: Option<Arc<KeyframePipeline>>,
    redactions: Option<Arc<RedactionMasks>>,
    loopback: Arc<LoopbackHub>,
    session_meter: Option<SessionMeterProvider>,
    replay_meter: Mutex<Option<Arc<SessionMeter>>>,
    monitor_selection_file: Option<PathBuf>,
    devices: Arc<GpuDeviceCache>,
    engine: Mutex<Option<Arc<ReplayEngine>>>,
    audio: Mutex<Option<Arc<AudioReplayEncoder>>>,
    audio_retry: Mutex<RetryBackoff>,
    audio_sync: Mutex<()>,
    audio_resync: AtomicBool,
    outputs: Mutex<OutputsState>,
    tick_state: Mutex<TickState>,
    pending_trigger_at: AtomicI64,
    replay_paused_cached: AtomicBool,
    skipped_by_guard: AtomicI64,
    guard_skips: [AtomicU64; GuardReason::COUNT],
    skip_no_monitor_entry: AtomicU64,
    skip_denied_visible: AtomicU64,
    ocr_ms_estimate: AtomicU64,
    replay_text_latch: Mutex<(ReplayTextLatch, Option<(ReplayTextReason, i64)>)>,
    replay_text_behind_ms: AtomicI64,
    guard_held: Mutex<Vec<i32>>,
    monitor_choice: Mutex<Option<br_contracts::MonitorChoice>>,
    excluded_visible: AtomicBool,
    keyframe_owed: AtomicBool,
    lock_memory: AtomicBool,
    timer_stop: Arc<(Mutex<bool>, Condvar)>,
    timer_thread: Mutex<Option<JoinHandle<()>>>,
    adapters: Mutex<Vec<AdapterInfo>>,
    weak_self: Mutex<Weak<Self>>,
    rebuild_wake: Arc<RebuildWake>,
    rebuild_thread: Mutex<Option<JoinHandle<()>>>,
    rebuild_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    rescan_backoff: Mutex<RetryBackoff>,
    started_outputs: AtomicBool,
    zero_outputs_since: AtomicI64,
    adapter_memo: Arc<Mutex<HashMap<String, i64>>>,
    borderless: Arc<BorderlessGate>,
}

pub type PerfContextProvider = Arc<dyn Fn() -> br_contracts::performance::PerfContext + Send + Sync>;
pub type SessionMeterProvider = Arc<dyn Fn() -> Option<Arc<SessionMeter>> + Send + Sync>;

pub struct CaptureServiceOptions {
    pub lock_memory: bool,
    pub samples_paused: Option<BoolProvider>,
    pub pause_keeps_held: Option<BoolProvider>,
    pub perf_context: Option<PerfContextProvider>,
    pub monitor_selection_file: Option<PathBuf>,
    pub loopback: Option<Arc<LoopbackHub>>,
    pub session_meter: Option<SessionMeterProvider>,
}

impl CaptureService {
    pub const MASK_EVERYTHING: Rect = MASK_EVERYTHING;

    pub const WARN_AFTER_MS: i64 = 5000;
    pub const WARN_AFTER_STARTING_MS: i64 = 90_000;
    pub const WARN_AFTER_BEHIND_MS: i64 = 60_000;
    pub const CLEAR_AFTER_OK_MS: i64 = 10_000;

    pub const fn replay_text_warning_code(reason: ReplayTextReason) -> &'static str {
        match reason {
            ReplayTextReason::Failing => "replay-text-unchecked",
            ReplayTextReason::Starting => "replay-text-starting",
            ReplayTextReason::Behind => "replay-text-behind",
        }
    }

    pub fn replay_text_step(
        prev: ReplayTextLatch,
        i: ReplayTextInput,
        now_ms: i64,
    ) -> ReplayTextLatch {
        let unchecked = i.applies && i.unchecked_ms > 0;
        if unchecked {
            let reason = if i.starting {
                ReplayTextReason::Starting
            } else if i.ocr_failing || !i.reads_working {
                ReplayTextReason::Failing
            } else {
                ReplayTextReason::Behind
            };
            let due = i.unchecked_ms
                >= match reason {
                    ReplayTextReason::Failing => Self::WARN_AFTER_MS,
                    ReplayTextReason::Starting => Self::WARN_AFTER_STARTING_MS,
                    ReplayTextReason::Behind => Self::WARN_AFTER_BEHIND_MS,
                };
            let shown = if due || prev.shown.is_some() {
                Some(reason)
            } else {
                None
            };
            return ReplayTextLatch {
                shown,
                ok_since_ms: None,
            };
        }
        match prev.shown {
            None | Some(ReplayTextReason::Failing) => ReplayTextLatch::default(),
            Some(r) => {
                let since = prev.ok_since_ms.unwrap_or(now_ms);
                if now_ms - since >= Self::CLEAR_AFTER_OK_MS {
                    ReplayTextLatch::default()
                } else {
                    ReplayTextLatch {
                        shown: Some(r),
                        ok_since_ms: Some(since),
                    }
                }
            }
        }
    }

    pub fn new(
        settings: SettingsProvider,
        keyframes_paused: BoolProvider,
        replay_paused: BoolProvider,
        guard: Arc<GuardrailService>,
        pipeline: Option<Arc<KeyframePipeline>>,
        redactions: Option<Arc<RedactionMasks>>,
        lock_memory: bool,
    ) -> Arc<Self> {
        Self::with_options(
            settings,
            keyframes_paused,
            replay_paused,
            guard,
            pipeline,
            redactions,
            CaptureServiceOptions {
                lock_memory,
                samples_paused: None,
                pause_keeps_held: None,
                perf_context: None,
                monitor_selection_file: None,
                loopback: None,
                session_meter: None,
            },
        )
    }

    pub fn with_options(
        settings: SettingsProvider,
        keyframes_paused: BoolProvider,
        replay_paused: BoolProvider,
        guard: Arc<GuardrailService>,
        pipeline: Option<Arc<KeyframePipeline>>,
        redactions: Option<Arc<RedactionMasks>>,
        opts: CaptureServiceOptions,
    ) -> Arc<Self> {
        let devices = Arc::new(GpuDeviceCache::new());
        let wake_weak: Arc<Mutex<Weak<Self>>> = Arc::new(Mutex::new(Weak::new()));
        let wake_target = wake_weak.clone();
        let borderless = BorderlessGate::new(Arc::new(move || {
            if let Some(cs) = wake_target
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .upgrade()
            {
                cs.retry_duplication_now();
            }
        }));
        let cs = Arc::new(Self {
            settings,
            keyframes_paused,
            replay_paused_fn: replay_paused,
            samples_paused: opts.samples_paused,
            pause_keeps_held: opts.pause_keeps_held,
            perf_context: opts.perf_context,
            guard,
            pipeline: pipeline.clone(),
            redactions,
            loopback: opts.loopback.unwrap_or_else(|| Arc::new(LoopbackHub::new())),
            session_meter: opts.session_meter,
            replay_meter: Mutex::new(None),
            monitor_selection_file: opts.monitor_selection_file,
            devices: devices.clone(),
            engine: Mutex::new(None),
            audio: Mutex::new(None),
            audio_retry: Mutex::new(RetryBackoff::new(2000, 120_000)),
            audio_sync: Mutex::new(()),
            audio_resync: AtomicBool::new(false),
            outputs: Mutex::new(OutputsState {
                outputs: Vec::new(),
                layout_gen: 0,
            }),
            tick_state: Mutex::new(TickState {
                last_keyframe_tick: 0,
                last_sample_tick: 0,
                last_event_trigger: 0,
                last_input_tick: 0,
                input_burst: false,
                was_paused: false,
                pause_sample_grabs: 0,
                pause_ocr_at_start: 0,
                pause_start_ms: 0,
                sample_interval_logged_ms: 0,
            }),
            pending_trigger_at: AtomicI64::new(0),
            replay_paused_cached: AtomicBool::new(false),
            skipped_by_guard: AtomicI64::new(0),
            guard_skips: std::array::from_fn(|_| AtomicU64::new(0)),
            skip_no_monitor_entry: AtomicU64::new(0),
            skip_denied_visible: AtomicU64::new(0),
            ocr_ms_estimate: AtomicU64::new(0),
            replay_text_latch: Mutex::new((ReplayTextLatch::default(), None)),
            replay_text_behind_ms: AtomicI64::new(0),
            guard_held: Mutex::new(Vec::new()),
            monitor_choice: Mutex::new(None),
            excluded_visible: AtomicBool::new(false),
            keyframe_owed: AtomicBool::new(false),
            lock_memory: AtomicBool::new(opts.lock_memory),
            timer_stop: Arc::new((Mutex::new(false), Condvar::new())),
            timer_thread: Mutex::new(None),
            adapters: Mutex::new(Vec::new()),
            weak_self: Mutex::new(Weak::new()),
            rebuild_wake: Arc::new((Mutex::new((None, false)), Condvar::new())),
            rebuild_thread: Mutex::new(None),
            rebuild_hook: Mutex::new(None),
            rescan_backoff: Mutex::new(RetryBackoff::new(5_000, 60_000)),
            started_outputs: AtomicBool::new(false),
            zero_outputs_since: AtomicI64::new(0),
            adapter_memo: Arc::new(Mutex::new(HashMap::new())),
            borderless,
        });
        *wake_weak.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&cs);
        *cs.weak_self.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&cs);
        let weak_out = Arc::downgrade(&cs);
        let weak_masks = Arc::downgrade(&cs);
        let engine = ReplayEngine::new(
            devices,
            Arc::new(move || weak_out.upgrade().map(|c| c.outputs()).unwrap_or_default()),
            Arc::new(move || weak_masks.upgrade().map(|c| c.masks()).unwrap_or_default()),
        );
        *cs.engine.lock().unwrap_or_else(|e| e.into_inner()) = Some(engine);
        if let Some(ref p) = pipeline {
            let weak = Arc::downgrade(&cs);
            p.set_ocr_dropped(Some(Arc::new(move |monitor| {
                if let Some(c) = weak.upgrade() {
                    c.retry_keyframe(monitor);
                }
            })));
            let weak_ocr = Arc::downgrade(&cs);
            p.set_ocr_time(Some(Arc::new(move |ms| {
                if let Some(c) = weak_ocr.upgrade() {
                    c.note_ocr_ms(ms);
                }
            })));
        }
        cs
    }

    pub fn engine(&self) -> Option<Arc<ReplayEngine>> {
        self.engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn audio(&self) -> Option<Arc<AudioReplayEncoder>> {
        self.audio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn devices(&self) -> &Arc<GpuDeviceCache> {
        &self.devices
    }

    pub fn outputs(&self) -> Vec<Arc<OutputCapture>> {
        self.outputs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .outputs
            .clone()
    }

    pub fn all_stalled(stalled: &[bool]) -> bool {
        !stalled.is_empty() && stalled.iter().all(|s| *s)
    }

    pub fn some_stalled(stalled: &[bool]) -> bool {
        stalled.iter().any(|s| *s) && !Self::all_stalled(stalled)
    }

    pub fn stalled_outputs(&self) -> Vec<i32> {
        self.outputs()
            .iter()
            .filter(|o| o.stalled())
            .map(|o| o.info().index)
            .collect()
    }

    pub fn some_outputs_stalled(&self) -> bool {
        let flags: Vec<bool> = self.outputs().iter().map(|o| o.stalled()).collect();
        Self::some_stalled(&flags)
    }

    pub fn text_warning_applies(unchecked: &[i32], stalled: &[i32]) -> bool {
        unchecked.is_empty() || unchecked.iter().any(|m| !stalled.contains(m))
    }

    pub fn guard_held_monitors(
        allow: bool,
        refreshes_masks: bool,
        monitors: &[(i32, Option<bool>)],
    ) -> Vec<i32> {
        monitors
            .iter()
            .filter(|(_, denied_visible)| {
                (!allow && !refreshes_masks) || denied_visible.is_none_or(|d| d)
            })
            .map(|(m, _)| *m)
            .collect()
    }

    pub fn exclusion_holds_all(
        allow: bool,
        reason: GuardReason,
        monitors: &[(i32, Option<bool>)],
    ) -> bool {
        let in_front = !allow
            && matches!(
                reason,
                GuardReason::DenyProcess
                    | GuardReason::DenyPath
                    | GuardReason::DenyTitle
                    | GuardReason::PrivateBadge
            );
        in_front || (!monitors.is_empty() && monitors.iter().all(|(_, denied)| *denied == Some(true)))
    }

    fn set_guard_held(&self, held: Vec<i32>) {
        let mut cur = self.guard_held.lock().unwrap_or_else(|e| e.into_inner());
        if *cur == held {
            return;
        }
        if let Some(p) = self.pipeline.as_ref() {
            for m in cur.iter().filter(|m| !held.contains(m)) {
                p.restart_unchecked_clock_for(*m);
            }
            // PRIVACY: what a monitor shows from now on is hidden, so its last replay sample no longer stands for the screen.
            for m in held.iter().filter(|m| !cur.contains(m)) {
                p.note_screen_change(*m, None);
            }
        }
        *cur = held;
    }

    pub fn guard_held(&self) -> Vec<i32> {
        self.guard_held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn update_guard_held(&self, snap: &GuardSnapshot) {
        let monitors: Vec<(i32, Option<bool>)> = {
            let st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
            st.outputs
                .iter()
                .map(|o| {
                    let index = o.info().index;
                    let key = Self::guard_key(st.layout_gen, index);
                    (index, snap.per_monitor.get(&key).map(|mt| mt.denied_visible))
                })
                .collect()
        };
        self.excluded_visible.store(
            Self::exclusion_holds_all(snap.decision.allow, snap.decision.reason, &monitors),
            Ordering::Release,
        );
        self.set_guard_held(Self::guard_held_monitors(
            snap.decision.allow,
            Self::refresh_masks_while_denied(snap.decision.reason),
            &monitors,
        ));
    }

    pub const fn sample_forced(force: bool, sample: bool, unchecked: bool) -> bool {
        force || (sample && unchecked)
    }

    pub fn stall_code(reasons: &[DownReason], hybrid: bool, wgc_failed: bool) -> &'static str {
        if hybrid
            && wgc_failed
            && reasons.contains(&DownReason::Unsupported)
        {
            "capture-stalled-hybrid"
        } else if !reasons.is_empty()
            && reasons.iter().all(|r| {
                matches!(
                    r,
                    DownReason::OutputGone | DownReason::AdapterGone | DownReason::NoOutputs
                )
            })
        {
            "capture-stalled-gone"
        } else {
            "capture-stalled"
        }
    }

    pub const fn hybrid(display_luid: i64, effective_luid: i64, hardware_adapters: usize) -> bool {
        (display_luid != 0 && display_luid != effective_luid) || hardware_adapters > 1
    }

    pub fn current_stall_code(&self) -> &'static str {
        let outs = self.outputs();
        if outs.is_empty() {
            return Self::stall_code(&[DownReason::NoOutputs], false, false);
        }
        let hardware = self
            .adapters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|a| !a.software)
            .count();
        let reasons: Vec<DownReason> = outs.iter().map(|o| o.down_reason()).collect();
        let hybrid = outs.iter().any(|o| {
            Self::hybrid(o.display_adapter_luid(), o.effective_adapter_luid(), hardware)
        });
        let wgc_failed =
            outs.iter().any(|o| o.wgc_failed()) || self.borderless.state() == Borderless::NoApi;
        Self::stall_code(&reasons, hybrid, wgc_failed)
    }

    pub fn wgc_blocked_warning(&self) -> Option<&'static str> {
        self.outputs()
            .into_iter()
            .find_map(|o| o.wgc_blocked().and_then(Borderless::warning_code))
    }

    pub fn wgc_border_status(&self) -> Option<&'static str> {
        let outs = self.outputs();
        if outs.iter().any(|o| o.backend_kind() == BackendKind::Wgc) {
            return Some(Borderless::Allowed.as_str());
        }
        outs.into_iter()
            .find_map(|o| o.wgc_blocked().map(Borderless::as_str))
    }

    pub fn recheck_borderless(&self) -> String {
        self.borderless.evaluate().as_str().to_string()
    }

    pub const fn nothing_to_capture(
        outputs: usize,
        started: bool,
        zero_since: i64,
        now: i64,
    ) -> bool {
        started
            && outputs == 0
            && zero_since > 0
            && now - zero_since >= OutputCapture::DOWN_STALL_MS
    }

    pub fn capture_stalled(&self) -> bool {
        let outs = self.outputs();
        let flags: Vec<bool> = outs.iter().map(|o| o.stalled()).collect();
        Self::all_stalled(&flags)
            || Self::nothing_to_capture(
                outs.len(),
                self.started_outputs.load(Ordering::Acquire),
                self.zero_outputs_since.load(Ordering::Acquire),
                tick_count64(),
            )
    }

    pub fn retry_duplication_now(&self) {
        for o in self.outputs() {
            o.retry_duplication_now();
        }
    }

    pub fn set_outputs_for_test(&self, list: Vec<Arc<OutputCapture>>, bump_gen: bool) {
        let empty = list.is_empty();
        let mut st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
        st.outputs = list;
        if bump_gen {
            st.layout_gen = st.layout_gen.wrapping_add(1);
        }
        drop(st);
        self.started_outputs.store(true, Ordering::Release);
        if empty {
            let _ = self.zero_outputs_since.compare_exchange(
                0,
                tick_count64().max(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        } else {
            self.zero_outputs_since.store(0, Ordering::Release);
        }
    }

    pub fn set_lock_memory(&self, on: bool) {
        self.lock_memory.store(on, Ordering::Release);
    }

    pub fn keyframe_interval_ms(interval_ms: i32) -> i64 {
        i64::from(interval_ms.clamp(500, 60_000))
    }

    pub fn skipped_by_guard(&self) -> i64 {
        self.skipped_by_guard.load(Ordering::Acquire)
    }

    pub fn guard_skip_count(&self, reason: GuardReason) -> u64 {
        self.guard_skips[reason.index()].load(Ordering::Acquire)
    }

    pub fn skip_no_monitor_entry(&self) -> u64 {
        self.skip_no_monitor_entry.load(Ordering::Acquire)
    }

    pub fn skip_denied_visible(&self) -> u64 {
        self.skip_denied_visible.load(Ordering::Acquire)
    }

    fn format_guard_skip_reasons(
        by_reason: &[u64; GuardReason::COUNT],
        no_monitor_entry: u64,
        denied_visible: u64,
    ) -> String {
        let mut parts: Vec<String> = GuardReason::ALL
            .iter()
            .filter_map(|r| {
                let c = by_reason[r.index()];
                (c > 0).then(|| format!("{} {c}", r.as_str()))
            })
            .collect();
        if no_monitor_entry > 0 {
            parts.push(format!("no-monitor-entry {no_monitor_entry}"));
        }
        if denied_visible > 0 {
            parts.push(format!("denied-visible {denied_visible}"));
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", parts.join(", "))
        }
    }

    fn guard_key(layout_gen: i32, index: i32) -> i32 {
        layout_gen.wrapping_mul(64).wrapping_add(index)
    }

    fn retry_keyframe(&self, monitor: i32) {
        let st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
        for o in &st.outputs {
            if o.info().index == monitor {
                o.retry_keyframe();
            }
        }
    }

    pub fn set_rebuild_hook_for_test(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .rebuild_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    fn ensure_rebuild_thread(&self) {
        let mut slot = self
            .rebuild_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return;
        }
        let weak = self
            .weak_self
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let wake = self.rebuild_wake.clone();
        *slot = thread::Builder::new()
            .name("BetterRecall.CaptureRebuild".to_string())
            .spawn(move || {
                loop {
                    let why = {
                        let (lock, cv) = &*wake;
                        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while g.0.is_none() && !g.1 {
                            g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                        if g.1 {
                            return;
                        }
                        g.0.take()
                    };
                    let Some(why) = why else { continue };
                    let Some(cs) = weak.upgrade() else { return };
                    AgentLog::info(&format!("capture rebuild: {why}"));
                    cs.rebuild();
                }
            })
            .ok();
    }

    pub fn monitor_choice(&self) -> Option<br_contracts::MonitorChoice> {
        self.monitor_choice.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn request_rebuild(&self, why: &'static str) {
        self.ensure_rebuild_thread();
        let (lock, cv) = &*self.rebuild_wake;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !g.1 {
            g.0 = Some(why);
            cv.notify_all();
        }
    }

    pub fn start(self: &Arc<Self>) {
        if let Err(e) = MediaFoundationRuntime::ensure_started() {
            AgentLog::warn_err("MediaFoundation startup", &e);
        }
        self.ensure_rebuild_thread();
        self.rebuild();
        if let Some(eng) = self.engine() {
            eng.start();
        }
        let mut slot = self.timer_thread.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return;
        }
        let weak = Arc::downgrade(self);
        let stop_pair = self.timer_stop.clone();
        *slot = thread::Builder::new()
            .name("BetterRecall.CaptureTick".to_string())
            .spawn(move || {
                loop {
                    let (lock, cv) = &*stop_pair;
                    let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *g {
                        return;
                    }
                    let (g2, _) = cv
                        .wait_timeout(g, Duration::from_millis(250))
                        .unwrap_or_else(|e| e.into_inner());
                    if *g2 {
                        return;
                    }
                    drop(g2);
                    let Some(cs) = weak.upgrade() else { return };
                    cs.tick();
                }
            })
            .ok();
    }

    pub fn rebuild(&self) {
        if let Some(hook) = self
            .rebuild_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            hook();
            return;
        }
        // LOCK: take old outputs and drop `self.outputs` before stopping their threads so capture callbacks cannot deadlock on `self.outputs`.
        let old: Vec<Arc<OutputCapture>> = {
            let mut st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut st.outputs)
        };
        if !old.is_empty() {
            thread::scope(|sc| {
                for o in &old {
                    sc.spawn(move || o.stop());
                }
            });
        }
        let s = (self.settings)();
        let all = GpuDevices::outputs();
        *self.adapters.lock().unwrap_or_else(|e| e.into_inner()) = GpuDevices::adapters();
        let monitors_file = self.monitor_selection_file.as_deref();
        let pinned = MonitorSelection::load(monitors_file);
        let (selected, pin) = MonitorSelection::resolve(
            &s.capture.monitors,
            &all,
            MonitorSelection::stable_id,
            pinned.as_ref(),
        );
        let mut excluded_away = false;
        if s.capture.monitors.is_empty() {
            MonitorSelection::forget(monitors_file);
        } else {
            let attached: Vec<String> = all.iter().map(MonitorSelection::stable_id).collect();
            let captured: Vec<String> = selected.iter().map(MonitorSelection::stable_id).collect();
            let known = MonitorSelection::load_excluded(monitors_file);
            let excluded = MonitorSelection::excluded(&known, &attached, &captured);
            let all_known = pin.is_some() || MonitorSelection::all_known(monitors_file);
            if let Some(p) = pin.as_ref().or(pinned.as_ref())
                && (pin.is_some() || excluded != known)
            {
                MonitorSelection::save_with_excluded(monitors_file, p, &excluded, all_known);
            }
            excluded_away = MonitorSelection::excluded_away(all_known, &excluded, &attached);
        }
        *self.monitor_choice.lock().unwrap_or_else(|e| e.into_inner()) = Some(br_contracts::MonitorChoice {
            setting: s.capture.monitors.clone(),
            captured: selected.iter().map(|o| o.index).collect(),
            excluded_away,
        });
        let mut list = Vec::with_capacity(selected.len());
        let mut indices = Vec::with_capacity(selected.len());
        for o in selected {
            indices.push(o.index);
            let pipe = self.pipeline.clone();
            let cap = Arc::new(OutputCapture::with_adapter_memo_and_borderless(
                o,
                self.devices.clone(),
                Arc::new(move |grab| {
                    if let Some(ref p) = pipe {
                        p.post(grab);
                    }
                }),
                self.adapter_memo.clone(),
                self.borderless.clone(),
            ));
            if let Some(p) = self.pipeline.clone() {
                cap.set_on_change(Arc::new(move |monitor, grabbed| p.note_screen_change(monitor, grabbed)));
            }
            list.push(cap);
        }
        {
            let mut st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
            st.outputs = list.clone();
            st.layout_gen = st.layout_gen.wrapping_add(1);
        }
        self.started_outputs.store(true, Ordering::Release);
        if list.is_empty() {
            let _ = self.zero_outputs_since.compare_exchange(
                0,
                tick_count64().max(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        } else {
            self.zero_outputs_since.store(0, Ordering::Release);
        }
        if let Some(ref p) = self.pipeline {
            p.track_monitors(&indices);
        }
        if let Some(ref r) = self.redactions {
            r.clear();
        }
        self.apply_settings();
        for o in &list {
            o.start();
        }
        if let Some(eng) = self.engine() {
            eng.request_rebuild("outputs");
        }
        AgentLog::info(&format!("capturing {} output(s)", list.len()));
        self.guard.refresh();
    }

    pub fn apply_settings(&self) {
        let s = (self.settings)();
        let r = &s.replay;
        let clamped_seconds = r.seconds.clamp(15, 600);
        if let Some(eng) = self.engine() {
            eng.configure(ReplayEngineConfig {
                enabled: r.enabled,
                layout: r.layout.clone(),
                fps: r.fps,
                kbps: r.bitrate_kbps.clamp(500, 50_000),
                seconds: clamped_seconds,
                encoder: r.encoder.clone(),
                encoder_adapter: r.encoder_adapter.clone(),
                resolution: r.resolution.clone(),
                scale_percent: r.scale_percent,
                lock_memory: self.lock_memory.load(Ordering::Acquire),
                uncapped: ReplayEngine::mode_uncapped(
                    &s,
                    &self.perf_context.as_ref().map(|f| f()).unwrap_or_default(),
                ),
            });
            let rp = (self.replay_paused_fn)();
            self.replay_paused_cached.store(rp, Ordering::Release);
            eng.set_paused(rp);
            self.sync_replay_audio(&s, rp);
        } else {
            let rp = (self.replay_paused_fn)();
            self.replay_paused_cached.store(rp, Ordering::Release);
        }
    }

    fn sync_replay_audio(&self, s: &Settings, replay_paused: bool) {
        let _sync = match self.audio_sync.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                self.audio_resync.store(true, Ordering::Release);
                return;
            }
        };
        self.audio_resync.store(false, Ordering::Release);
        self.sync_replay_audio_locked(s, replay_paused);
        while self.audio_resync.swap(false, Ordering::AcqRel) {
            let s = (self.settings)();
            let rp = (self.replay_paused_fn)();
            self.sync_replay_audio_locked(&s, rp);
        }
    }

    fn sync_replay_audio_locked(&self, s: &Settings, replay_paused: bool) {
        let r = &s.replay;
        let clamped_seconds = r.seconds.clamp(15, 600);
        let want_audio = r.enabled && r.audio;
        let now = tick_count64();
        let (old, start_new) = {
            let mut audio_slot = self.audio.lock().unwrap_or_else(|e| e.into_inner());
            let retry = self.audio_retry.lock().unwrap_or_else(|e| e.into_inner());
            if want_audio
                && audio_slot
                    .as_ref()
                    .is_none_or(|a| a.seconds() != clamped_seconds)
            {
                if audio_slot.is_some() || retry.due(now) {
                    (audio_slot.take(), true)
                } else {
                    (None, false)
                }
            } else if !want_audio {
                (audio_slot.take(), false)
            } else {
                (None, false)
            }
        };
        if let Some(old) = old {
            old.stop();
            *self.replay_meter.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        if start_new {
            let guard = self.guard.clone();
            let meter = self.session_meter.as_ref().and_then(|f| f());
            *self.replay_meter.lock().unwrap_or_else(|e| e.into_inner()) = meter.clone();
            let muted: BoolProvider =
                Arc::new(move || Self::replay_mute_now(&guard, meter.as_deref()));
            match AudioReplayEncoder::new(
                self.loopback.clone(),
                clamped_seconds,
                self.lock_memory.load(Ordering::Acquire),
                muted,
            ) {
                Ok(enc) => {
                    *self.audio.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(enc));
                    self.audio_retry
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .succeeded();
                }
                Err(e) => {
                    *self.replay_meter.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    let next_s = self
                        .audio_retry
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .failed(now)
                        / 1000;
                    AgentLog::warn_err(
                        &format!("replay audio unavailable (retry in {next_s} s)"),
                        &e,
                    );
                }
            }
        }
        if !want_audio {
            self.audio_retry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .succeeded();
        }
        if let Some(ref a) = *self.audio.lock().unwrap_or_else(|e| e.into_inner()) {
            a.set_paused(replay_paused);
        }
    }

    pub fn replay_audio_muted(&self) -> bool {
        let meter = self
            .replay_meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Self::replay_mute_now(&self.guard, meter.as_deref())
    }

    // PRIVACY: replay audio is muted while the window in front is not allowed or a denied app plays sound behind it.
    pub fn replay_mute_now(guard: &GuardrailService, meter: Option<&SessionMeter>) -> bool {
        guard.audio_now().gate != AudioGate::Allowed || meter.is_some_and(|m| m.denied_now())
    }

    pub fn save_replay(&self, output: &mut dyn Write) -> Result<i32, String> {
        let s = (self.settings)();
        if !s.replay.enabled {
            return Err("Instant replay is off.".to_string());
        }
        let eng = self
            .engine()
            .ok_or_else(|| "Replay is not running.".to_string())?;
        let audio_src = self.audio().map(|a| a.source());
        eng.save(output, audio_src.as_ref(), s.replay.seconds.clamp(15, 600))
    }

    pub fn black_out_replay(&self) {
        if let Some(eng) = self.engine() {
            eng.black_out();
        }
    }

    pub fn audio_ring_bytes(&self) -> usize {
        self.audio().map_or(0, |a| a.ring().committed_bytes())
    }

    pub fn replay_ring_bytes(&self) -> usize {
        let v = self.engine().map_or(0, |e| e.ring_bytes());
        v + self.audio_ring_bytes()
    }

    pub fn oldest_replay_time(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let mut oldest_pts: Option<i64> = None;
        if let Some(pts) = self.engine().and_then(|e| e.oldest_packet_pts()) {
            oldest_pts = Some(oldest_pts.map_or(pts, |cur| cur.min(pts)));
        }
        if let Some(pts) = self.audio().and_then(|a| a.ring().oldest_pts()) {
            oldest_pts = Some(oldest_pts.map_or(pts, |cur| cur.min(pts)));
        }
        let pts = oldest_pts?;
        let now_qpc = OutputCapture::qpc_100ns(qpc());
        let age_100ns = now_qpc.saturating_sub(pts).max(0);
        Some(now - ChronoDuration::microseconds(age_100ns / 10))
    }

    #[doc(hidden)]
    pub fn attach_engine_for_test(&self, engine: Arc<ReplayEngine>) {
        *self.engine.lock().unwrap_or_else(|e| e.into_inner()) = Some(engine);
    }

    pub fn masks(&self) -> Vec<Rect> {
        let snap = self.guard.current(2000);
        let s = (self.settings)();
        let no_reader = self.pipeline.as_ref().is_some_and(|p| p.no_text_reader(s.ocr.engine == "windows") || Self::no_windows_language(p, &s));
        let (red_all, unchecked) = match (&self.redactions, &self.pipeline) {
            (Some(r), Some(p)) => p.boxes_with_state(r),
            (None, Some(p)) => p.boxes_with_state(&RedactionMasks::new()),
            (r, None) => (r.as_ref().map(|r| r.all()).unwrap_or_default(), UncheckedMonitors::default()),
        };
        let unscanned = self.guard.unscanned_foreground(&snap);
        let mut masks = Self::merge_masks(&snap, s.privacy.redact_passwords, &red_all, unscanned);
        for r in self.guard.denied_rects() {
            if !masks.contains(&r) {
                masks.push(r);
            }
        }
        // PRIVACY: without the text recognition model nothing on any window can be checked, so the replay stays black (user decision 2026-12-23).
        if s.privacy.require_text_recognition && Self::text_masks_needed(&s) && no_reader {
            masks.push(Self::MASK_EVERYTHING);
            return masks;
        }
        if Self::text_masks_needed(&s) {
            masks.extend(self.hidden_rects(&unchecked.hidden));
        }
        if !unchecked.any() || !Self::text_masks_needed(&s) {
            return masks;
        }
        masks.extend(self.unread_rects(&unchecked));
        masks
    }

    // PRIVACY: a hidden monitor that is not in the list hides everything.
    fn hidden_rects(&self, hidden: &[i32]) -> Vec<Rect> {
        let st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
        hidden
            .iter()
            .map(|&m| {
                st.outputs.iter().map(|o| o.info()).find(|i| i.index == m).map_or(
                    Self::MASK_EVERYTHING,
                    |i| Rect::new(i.left, i.top, i.left + i.width, i.top + i.height),
                )
            })
            .collect()
    }

    // PRIVACY: nothing on a screen counts as checked before it was read, not only the window in front (after a start or restart too).
    fn unread_rects(&self, unchecked: &UncheckedMonitors) -> Vec<Rect> {
        let st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
        if st.outputs.is_empty() {
            return vec![Self::MASK_EVERYTHING];
        }
        st.outputs
            .iter()
            .map(|o| o.info())
            .filter(|i| unchecked.contains(i.index) && !unchecked.hidden.contains(&i.index))
            .map(|i| Rect::new(i.left, i.top, i.left + i.width, i.top + i.height))
            .collect()
    }

    fn no_windows_language(p: &KeyframePipeline, s: &Settings) -> bool {
        s.ocr.engine == "windows" && p.windows_ocr_unusable()
    }

    pub fn text_masks_needed(s: &Settings) -> bool {
        s.ocr.enabled && (RedactionOptions::from_privacy(&s.privacy).any_text() || window_text::wanted(&s.privacy))
    }

    pub fn replay_text_state_at(&self, now_ms: i64) -> Option<ReplayTextStatus> {
        let s = (self.settings)();
        let enabled = s.replay.enabled
            && !self.replay_paused_cached.load(Ordering::Acquire)
            && Self::text_masks_needed(&s)
            && !self
                .pipeline
                .as_ref()
                .is_some_and(|p| p.ocr_not_installed() || Self::no_windows_language(p, &s));
        let (input, screens, unchecked_secs) = if enabled
            && let Some(ref p) = self.pipeline
        {
            let held = self.guard_held();
            let mut skip = self.stalled_outputs();
            skip.extend_from_slice(&held);
            let unchecked_monitors = p.unchecked_monitors();
            let masks_unchecked = p.masks_unchecked();
            let unchecked_ms = if masks_unchecked {
                p.unchecked_for_ms_except(&skip)
            } else {
                0
            };
            let applies = masks_unchecked && Self::text_warning_applies(&unchecked_monitors, &skip);
            let screens = if masks_unchecked {
                if unchecked_monitors.is_empty() {
                    1
                } else {
                    unchecked_monitors
                        .iter()
                        .filter(|m| !skip.contains(m))
                        .count() as i32
                }
            } else {
                0
            };
            (
                ReplayTextInput {
                    unchecked_ms,
                    applies,
                    starting: p.worker_starting(),
                    reads_working: p.reads_working(),
                    ocr_failing: crate::seams::KeyframeSubsystem::ocr_failing(p.as_ref()),
                },
                screens,
                (unchecked_ms / 1000).max(0),
            )
        } else {
            (ReplayTextInput::default(), 0, 0)
        };

        enum LogEvent {
            None,
            Failing,
            BehindOrStarting,
            Cleared(i64),
        }

        let (shown, log_event) = {
            let mut st = self
                .replay_text_latch
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let prev = st.0;
            let next = if enabled {
                Self::replay_text_step(prev, input, now_ms)
            } else {
                ReplayTextLatch::default()
            };
            st.0 = next;
            let ev = if prev.shown != next.shown {
                if let Some((old_reason, entered_ms)) = st.1.take() {
                    if old_reason == ReplayTextReason::Behind {
                        self.replay_text_behind_ms
                            .fetch_add((now_ms - entered_ms).max(0), Ordering::AcqRel);
                    }
                    if next.shown.is_none() {
                        Some(LogEvent::Cleared(((now_ms - entered_ms).max(0)) / 1000))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            let ev = if prev.shown != next.shown
                && let Some(new_reason) = next.shown
            {
                st.1 = Some((new_reason, now_ms));
                match new_reason {
                    ReplayTextReason::Failing => LogEvent::Failing,
                    ReplayTextReason::Behind | ReplayTextReason::Starting => {
                        LogEvent::BehindOrStarting
                    }
                }
            } else {
                ev.unwrap_or(LogEvent::None)
            };
            (next.shown, ev)
        };

        match log_event {
            LogEvent::None => {}
            LogEvent::Failing => {
                let masks = self
                    .pipeline
                    .as_ref()
                    .map(|p| p.mask_state_text())
                    .unwrap_or_default();
                let outputs =
                    <Self as crate::seams::CaptureSubsystem>::diagnostics(self).unwrap_or_default();
                AgentLog::warn(&format!(
                    "replay text unchecked: {masks}; {}",
                    outputs.trim_end().replace('\n', "; ")
                ));
            }
            LogEvent::BehindOrStarting => {
                let (masks, lanes) = self
                    .pipeline
                    .as_ref()
                    .map(|p| (p.mask_state_text(), p.waiting_lanes_summary()))
                    .unwrap_or_else(|| (String::new(), "none".to_string()));
                AgentLog::info(&format!(
                    "replay text behind ({unchecked_secs} s): {masks}; worker waiting {lanes}"
                ));
            }
            LogEvent::Cleared(secs) => {
                if self.pipeline.as_ref().is_some_and(|p| p.masks_unchecked()) {
                    AgentLog::info(&format!(
                        "replay text warning ended after {secs} s, the text is still unchecked"
                    ));
                } else {
                    AgentLog::info(&format!("replay text checked again after {secs} s"));
                }
            }
        }

        shown.map(|reason| ReplayTextStatus {
            reason,
            unchecked_secs,
            screens,
        })
    }

    pub fn replay_text_state(&self) -> Option<ReplayTextStatus> {
        self.replay_text_state_at(tick_count64())
    }

    pub fn replay_text_behind_secs(&self) -> i64 {
        let base = self.replay_text_behind_ms.load(Ordering::Acquire);
        let active = {
            let st = self
                .replay_text_latch
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match st.1 {
                Some((ReplayTextReason::Behind, entered_ms)) => {
                    (tick_count64() - entered_ms).max(0)
                }
                _ => 0,
            }
        };
        (base + active) / 1000
    }

    pub fn replay_text_unchecked(&self) -> bool {
        self.replay_text_state()
            .is_some_and(|s| s.reason == ReplayTextReason::Failing)
    }

    fn force_for_unchecked(&self, index: i32) -> bool {
        self.pipeline
            .as_ref()
            .is_some_and(|p| p.monitor_unchecked(index))
    }

    pub fn merge_masks(
        snap: &GuardSnapshot,
        passwords: bool,
        redactions: &[Rect],
        unscanned_foreground: Option<Rect>,
    ) -> Vec<Rect> {
        // PRIVACY: fail closed when the guardrail returned a closed sentinel by masking the entire screen.
        if snap.is_closed_sentinel {
            return vec![Self::MASK_EVERYTHING];
        }
        let secrets = if passwords { snap.secret_rects() } else { &[] };
        if secrets.is_empty() && redactions.is_empty() && unscanned_foreground.is_none() {
            return snap.mask_rects.clone();
        }
        let mut out = Vec::with_capacity(
            snap.mask_rects.len()
                + secrets.len()
                + redactions.len()
                + usize::from(unscanned_foreground.is_some()),
        );
        out.extend_from_slice(&snap.mask_rects);
        out.extend_from_slice(secrets);
        out.extend_from_slice(redactions);
        if let Some(fg) = unscanned_foreground {
            out.push(fg);
        }
        out
    }

    pub fn on_foreground_changed(&self) {
        if !(self.settings)().capture.event_triggers {
            return;
        }
        self.pending_trigger_at
            .store(tick_count64() + 600, Ordering::Release);
    }

    pub fn tick_rescan(&self) {
        self.tick_rescan_at(tick_count64());
    }

    pub fn tick_rescan_at(&self, now: i64) {
        let outs = self.outputs();
        if outs.is_empty() {
            if self.started_outputs.load(Ordering::Acquire) {
                let _ = self.zero_outputs_since.compare_exchange(
                    0,
                    now.max(1),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                let bo = self
                    .rescan_backoff
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if bo.due(now) {
                    bo.failed(now);
                    drop(bo);
                    self.request_rebuild("no outputs");
                }
            }
            return;
        }
        self.zero_outputs_since.store(0, Ordering::Release);
        let any_rescan = outs.iter().any(|o| o.needs_rescan());
        let all_up = !any_rescan
            && outs
                .iter()
                .all(|o| !o.stalled() && o.down_reason() == DownReason::None);
        if all_up {
            self.rescan_backoff
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .succeeded();
        }
        if any_rescan {
            let bo = self
                .rescan_backoff
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if bo.due(now) {
                for o in &outs {
                    let _ = o.take_needs_rescan();
                }
                bo.failed(now);
                drop(bo);
                self.request_rebuild("output gone");
            }
        }
    }

    fn tick(&self) {
        self.tick_rescan();
        let s = (self.settings)();
        let now = tick_count64();
        let replay_paused = (self.replay_paused_fn)();
        self.replay_paused_cached
            .store(replay_paused, Ordering::Release);
        if let Some(eng) = self.engine() {
            eng.set_paused(replay_paused);
        }
        if let Some(a) = self.audio() {
            a.set_paused(replay_paused);
        } else if s.replay.enabled && s.replay.audio {
            self.sync_replay_audio(&s, replay_paused);
        }

        let kf_paused = (self.keyframes_paused)();
        self.note_pause_samples(kf_paused);
        if let Some(ref p) = self.pipeline {
            // PRIVACY: a screenshot that no picture was taken for yet must not be taken in the pause.
            if p.set_keyframes_paused(kf_paused) {
                for o in self.outputs() {
                    o.clear_pending_capture_keyframe();
                }
            }
        }

        let samples_paused = self.samples_paused.as_ref().is_some_and(|f| f());
        let pipelines = self.engine().map_or(0, |e| e.pipelines_count());
        let since_last_sample = {
            let ts = self.tick_state.lock().unwrap_or_else(|e| e.into_inner());
            now - ts.last_sample_tick
        };
        let sample_interval = self.effective_sample_interval_ms(&s);
        let sample_due = Self::sample_due(
            &s.replay,
            replay_paused,
            samples_paused,
            pipelines,
            since_last_sample,
            self.mask_refresh_wanted(kf_paused, &s),
            sample_interval,
        );
        if kf_paused {
            // PRIVACY: only the automatic full-screen pause lets a screen that was taken before it be read; every other pause drops it.
            if let Some(ref p) = self.pipeline
                && !self.pause_keeps_held.as_ref().is_some_and(|f| f())
            {
                p.clear_hold("paused");
            }
            if sample_due {
                {
                    let mut ts = self.tick_state.lock().unwrap_or_else(|e| e.into_inner());
                    ts.last_sample_tick = now;
                    ts.pause_sample_grabs += 1;
                }
                self.request_keyframes(false, false, true, false);
            }
            return;
        }

        let interval = Self::keyframe_interval_ms(s.capture.interval_ms);
        let (due, trigger) = {
            let mut guard = self.tick_state.lock().unwrap_or_else(|e| e.into_inner());
            let ts = &mut *guard;
            let due = now - ts.last_keyframe_tick >= interval
                || self.keyframe_owed.load(Ordering::Acquire);
            let mut trigger = false;
            if s.capture.event_triggers {
                let pending = self.pending_trigger_at.load(Ordering::Acquire);
                if pending != 0 && now >= pending {
                    trigger = true;
                    self.pending_trigger_at.store(0, Ordering::Release);
                }
                if let Some((last_input, idle)) = last_input_and_idle_ms()
                    && Self::advance_input_burst(
                        &mut ts.last_input_tick,
                        &mut ts.input_burst,
                        last_input,
                        idle,
                    )
                {
                    trigger = true;
                }
                if trigger && now - ts.last_event_trigger < s.budget.event_gap_ms {
                    trigger = false;
                }
            }
            if !due && !trigger {
                if sample_due {
                    ts.last_sample_tick = now;
                }
                (false, false)
            } else {
                if due {
                    ts.last_keyframe_tick = now;
                }
                if trigger {
                    ts.last_event_trigger = now;
                }
                if sample_due {
                    ts.last_sample_tick = now;
                }
                (due, trigger)
            }
        };

        if !due && !trigger {
            if sample_due {
                self.request_keyframes(false, false, true, false);
            }
            return;
        }
        self.request_keyframes(false, true, sample_due, trigger);
    }

    pub fn request_keyframes(&self, force: bool, keyframe: bool, sample: bool, trigger: bool) {
        let snap = self.guard.current_for_keyframe(2000);
        self.request_keyframes_with_snap(snap, force, keyframe, sample, trigger);
    }

    fn grab_check(
        &self,
        snap: &GuardSnapshot,
        monitor: i32,
        bounds: Rect,
        mask_only: bool,
    ) -> GrabCheck {
        let guard = self.guard.clone();
        let approval = GrabApproval {
            at_ms: tick_count64(),
            fg_epoch: snap.fg_epoch,
            hwnd: snap.foreground.as_ref().map_or(0, |w| w.hwnd),
            monitor,
            bounds,
            mask_only,
        };
        Arc::new(move || guard.grab_still_allowed(&approval))
    }

    pub fn request_keyframes_with_snap(
        &self,
        snap: GuardSnapshot,
        force: bool,
        keyframe: bool,
        sample: bool,
        trigger: bool,
    ) {
        let s = (self.settings)();
        self.update_guard_held(&snap);
        if keyframe
            && !matches!(
                snap.decision.reason,
                GuardReason::ForegroundChanged | GuardReason::NoForeground
            )
        {
            self.keyframe_owed.store(false, Ordering::Release);
        }
        // PRIVACY: refuse keyframe capture when the guardrail snapshot denies capture, or on any monitor missing a guard entry or showing a denied window.
        if !snap.decision.allow {
            for o in self.outputs() {
                o.clear_pending_capture_keyframe();
            }
            self.skipped_by_guard.fetch_add(1, Ordering::Relaxed);
            let gate_reason = match snap.decision.reason {
                GuardReason::DenyProcess | GuardReason::DenyPath | GuardReason::DenyTitle => Some("deny_list"),
                GuardReason::DisplayAffinity => Some("capture_excluded"),
                GuardReason::PrivateBadge => Some("private_browser"),
                _ => None,
            };
            if let Some(reason) = gate_reason {
                let app = snap.foreground.as_ref().map(|w| w.process_name()).unwrap_or("");
                crate::host::gate_signals::blocked(app, reason);
            }
            self.guard_skips[snap.decision.reason.index()].fetch_add(1, Ordering::Relaxed);
            if (keyframe || sample) && Self::refresh_masks_while_denied(snap.decision.reason) {
                self.request_mask_refresh(&snap, &s);
            }
            return;
        }
        let ts = Utc::now();
        let windows = if keyframe && s.capture.ignore_wallpaper { WindowInspector::windows_over_desktop() } else { None };
        let titled: Arc<[TitledWindow]> = if window_text::wanted(&s.privacy) { WindowInspector::titled_over_desktop().into() } else { Arc::default() };
        let st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
        for o in &st.outputs {
            let key = Self::guard_key(st.layout_gen, o.info().index);
            let Some(mt) = snap.per_monitor.get(&key) else {
                self.skipped_by_guard.fetch_add(1, Ordering::Relaxed);
                self.skip_no_monitor_entry.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            if mt.denied_visible {
                o.clear_pending_capture_keyframe();
                self.skipped_by_guard.fetch_add(1, Ordering::Relaxed);
                crate::host::gate_signals::blocked("", "deny_list");
                self.skip_denied_visible.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let w: Option<&WindowInfo> = mt.window.as_ref().or_else(|| {
                snap.foreground
                    .as_ref()
                    .filter(|fg| is_on_monitor(fg, o.info()))
            });
            let exe = w.map(|x| x.exe_path.as_str()).unwrap_or("");
            let app = if exe.is_empty() {
                String::new()
            } else {
                std::path::Path::new(exe)
                    .file_stem()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            let title = w.map(|x| x.title.as_str()).unwrap_or("");
            let site = if w.is_some()
                && snap.foreground.as_ref().is_some_and(|f| Some(f.hwnd) == w.map(|x| x.hwnd))
            {
                snap.site.clone()
            } else {
                String::new()
            };
            let info = o.info();
            let bounds = Rect::new(info.left, info.top, info.left + info.width, info.top + info.height);
            let req = KeyframeRequest {
                ts,
                app: app.clone(),
                exe_path: exe.to_string(),
                title: title.to_string(),
                context: format!("{app}\u{0001}{title}"),
                force: Self::sample_forced(
                    force,
                    sample,
                    Self::text_masks_needed(&s) && self.force_for_unchecked(info.index),
                ),
                max_width: s.capture.max_width.clamp(640, 3840),
                dirty_min_percent: s
                    .capture
                    .dirty_min_percent
                    .clamp(0.0, 100.0)
                    .min(CapturePolicy::TRIGGER_MIN_SCORE),
                site,
                keyframe,
                replay_sample: sample,
                trigger,
                secrets: if s.privacy.redact_passwords {
                    snap.secrets.clone()
                } else {
                    None
                },
                bounds,
                mask_only: false,
                foreground: snap.foreground.as_ref().is_some_and(|f| is_on_monitor(f, info)),
                windows: windows.clone(),
                titled: titled.clone(),
                hwnd: w.map_or(0, |x| x.hwnd),
            };
            o.set_guarded_keyframe(req, self.grab_check(&snap, key, bounds, false));
        }
    }

    pub fn advance_input_burst(
        last_input_tick: &mut u32,
        input_burst: &mut bool,
        dw_time: u32,
        idle_ms: u32,
    ) -> bool {
        if dw_time != *last_input_tick {
            *last_input_tick = dw_time;
            *input_burst = true;
            false
        } else if *input_burst && idle_ms >= 700 {
            *input_burst = false;
            true
        } else {
            false
        }
    }

    pub const fn refresh_masks_while_denied(r: GuardReason) -> bool {
        matches!(
            r,
            GuardReason::DenyProcess
                | GuardReason::DenyPath
                | GuardReason::DenyTitle
                | GuardReason::DisplayAffinity
                | GuardReason::PrivateBadge
                | GuardReason::BadgeCheckFailed
                | GuardReason::NotResponding
        )
    }

    fn waits_for_read(&self) -> bool {
        let hidden = self.pipeline.as_ref().map_or_else(Vec::new, |p| p.hidden_monitors());
        if hidden.is_empty() {
            return false;
        }
        let snap = self.guard.current(2000);
        let layout = self.outputs.lock().unwrap_or_else(|e| e.into_inner()).layout_gen;
        hidden.iter().any(|&m| {
            snap.per_monitor
                .get(&Self::guard_key(layout, m))
                .is_none_or(|t| !t.denied_visible)
        })
    }

    fn mask_refresh_wanted(&self, keyframes_paused: bool, s: &Settings) -> bool {
        (keyframes_paused || self.waits_for_read()) && Self::text_masks_needed(s)
    }

    pub fn read_soon(&self) {
        self.keyframe_owed.store(true, Ordering::Release);
        self.tick_state.lock().unwrap_or_else(|e| e.into_inner()).last_sample_tick = 0;
    }

    // PRIVACY: screenshots asked for before the change do not say where the password fields are, so they are dropped at every step and taken again.
    pub fn drop_screenshots_in_flight(&self) {
        for o in self.outputs() {
            o.discard_pending_keyframe();
        }
        if let Some(ref p) = self.pipeline {
            p.flush();
            p.reset_dedup();
        }
    }

    fn request_mask_refresh(&self, snap: &GuardSnapshot, s: &Settings) {
        if !s.replay.enabled || !Self::text_masks_needed(s) {
            return;
        }
        let ts = Utc::now();
        let titled: Arc<[TitledWindow]> = if window_text::wanted(&s.privacy) { WindowInspector::titled_over_desktop().into() } else { Arc::default() };
        let st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
        for o in &st.outputs {
            let key = Self::guard_key(st.layout_gen, o.info().index);
            let Some(mt) = snap.per_monitor.get(&key) else {
                continue;
            };
            if mt.denied_visible {
                continue;
            }
            let info = o.info();
            let bounds = Rect::new(info.left, info.top, info.left + info.width, info.top + info.height);
            let req = KeyframeRequest {
                ts,
                app: String::new(),
                exe_path: String::new(),
                title: String::new(),
                context: String::new(),
                force: self.force_for_unchecked(info.index),
                max_width: s.capture.max_width.clamp(640, 3840),
                dirty_min_percent: s
                    .capture
                    .dirty_min_percent
                    .clamp(0.0, 100.0)
                    .min(CapturePolicy::TRIGGER_MIN_SCORE),
                site: String::new(),
                keyframe: false,
                replay_sample: true,
                trigger: false,
                secrets: None,
                bounds,
                mask_only: true,
                foreground: false,
                windows: None,
                titled: titled.clone(),
                hwnd: 0,
            };
            o.set_guarded_keyframe(req, self.grab_check(snap, key, bounds, true));
        }
    }

    fn note_pause_samples(&self, paused: bool) {
        let mut ts = self.tick_state.lock().unwrap_or_else(|e| e.into_inner());
        if paused == ts.was_paused {
            return;
        }
        ts.was_paused = paused;
        let ocr_now = self
            .pipeline
            .as_ref()
            .map_or(0, |p| p.sample_ocr_reads());
        if paused {
            ts.pause_sample_grabs = 0;
            ts.pause_ocr_at_start = ocr_now;
            ts.pause_start_ms = tick_count64();
            return;
        }
        let reads = ocr_now - ts.pause_ocr_at_start;
        if ts.pause_sample_grabs > 0 || reads > 0 {
            AgentLog::info(&format!(
                "keyframe pause ended after {} s: {} sample requests, {reads} sample OCR reads (replay masks)",
                (tick_count64() - ts.pause_start_ms) / 1000,
                ts.pause_sample_grabs
            ));
        }
    }

    pub fn sample_due(
        r: &ReplaySettings,
        replay_paused: bool,
        samples_paused: bool,
        pipelines: i32,
        since_last_ms: i64,
        mask_refresh: bool,
        interval_ms: i64,
    ) -> bool {
        r.enabled
            && (r.searchable || mask_refresh)
            && !replay_paused
            && !samples_paused
            && pipelines > 0
            && since_last_ms >= interval_ms
    }

    pub fn sample_interval_ms(sample_seconds: i32, ocr_ms: f64, monitors: usize) -> i64 {
        let base = i64::from(sample_seconds.clamp(2, 60)) * 1000;
        let ocr_ms = if ocr_ms.is_finite() { ocr_ms.max(0.0) } else { 0.0 };
        let need = (ocr_ms * monitors.max(1) as f64 * 1.25).ceil() as i64;
        base.max(need).min(60_000)
    }

    pub fn ocr_ewma_ms(prev_ms: f64, read_ms: f64) -> f64 {
        if !read_ms.is_finite() || read_ms < 0.0 {
            return prev_ms;
        }
        if prev_ms <= 0.0 {
            read_ms
        } else {
            prev_ms * 0.7 + read_ms * 0.3
        }
    }

    pub fn note_ocr_ms(&self, read_ms: f64) {
        let prev = f64::from_bits(self.ocr_ms_estimate.load(Ordering::Acquire));
        let next = Self::ocr_ewma_ms(prev, read_ms);
        self.ocr_ms_estimate.store(next.to_bits(), Ordering::Release);
    }

    pub fn ocr_ms_estimate(&self) -> f64 {
        f64::from_bits(self.ocr_ms_estimate.load(Ordering::Acquire))
    }

    fn effective_sample_interval_ms(&self, s: &Settings) -> i64 {
        let monitors = self
            .outputs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .outputs
            .len();
        let ocr_ms = self.ocr_ms_estimate();
        let interval = Self::sample_interval_ms(s.replay.sample_seconds, ocr_ms, monitors);
        if !s.replay.enabled {
            return interval;
        }
        let mut ts = self.tick_state.lock().unwrap_or_else(|e| e.into_inner());
        let logged = ts.sample_interval_logged_ms;
        if (logged == 0 && interval > i64::from(s.replay.sample_seconds.clamp(2, 60)) * 1000)
            || (logged != 0 && (interval - logged).abs() > 1000)
        {
            ts.sample_interval_logged_ms = interval;
            drop(ts);
            AgentLog::info(&format!(
                "replay samples every {} s (ocr {ocr_ms:.0} ms x {} monitors)",
                interval / 1000,
                monitors.max(1)
            ));
        } else if logged == 0 {
            ts.sample_interval_logged_ms = interval;
        }
        interval
    }

    pub fn retry_all(&self) {
        let st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
        for o in &st.outputs {
            o.retry_keyframe();
        }
    }

    pub fn forget_recent(&self) {
        // PRIVACY: invalidate pending grabs, wipe replay and audio rings, and flush the keyframe pipeline so recent unredacted frames cannot survive a clear.
        for o in &self.outputs.lock().unwrap_or_else(|e| e.into_inner()).outputs {
            o.discard_pending_keyframe();
        }
        if let Some(eng) = self.engine() {
            eng.panic();
        }
        if let Some(a) = self.audio() {
            a.ring().clear();
        }
        if let Some(ref p) = self.pipeline {
            p.flush();
        }
        self.retry_all();
    }

    pub fn panic(&self) {
        // PRIVACY: panic clear discards staged grabs, wipes replay and audio rings, resets dedup, and flushes queued/held keyframes.
        for o in &self.outputs.lock().unwrap_or_else(|e| e.into_inner()).outputs {
            o.discard_pending_keyframe();
        }
        if let Some(eng) = self.engine() {
            eng.panic();
        }
        if let Some(a) = self.audio() {
            a.ring().clear();
        }
        if let Some(ref p) = self.pipeline {
            p.reset_dedup();
            p.flush();
        }
    }

    pub fn monitor_bounds(&self) -> Vec<(i32, Rect)> {
        let st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
        st.outputs
            .iter()
            .map(|o| {
                let i = o.info();
                (
                    Self::guard_key(st.layout_gen, i.index),
                    Rect::new(i.left, i.top, i.left + i.width, i.top + i.height),
                )
            })
            .collect()
    }

    pub fn stop(&self) {
        self.borderless.stop();
        {
            let (lock, cv) = &*self.rebuild_wake;
            lock.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
            cv.notify_all();
        }
        if let Some(h) = self
            .rebuild_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && h.thread().id() != thread::current().id()
        {
            crate::util::join_within(h, Duration::from_millis(OutputCapture::STOP_WAIT_MS + 1000));
        }
        {
            let (lock, cv) = &*self.timer_stop;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        }
        if let Some(h) = self
            .timer_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
        if let Some(eng) = self.engine.lock().unwrap_or_else(|e| e.into_inner()).take() {
            eng.stop();
        }
        // LOCK: drain and drop `self.outputs` before joining capture threads on shutdown.
        let old: Vec<Arc<OutputCapture>> = {
            let mut st = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut st.outputs)
        };
        if !old.is_empty() {
            thread::scope(|sc| {
                for o in &old {
                    sc.spawn(move || o.stop());
                }
            });
        }
        if let Some(a) = self.audio.lock().unwrap_or_else(|e| e.into_inner()).take() {
            a.stop();
        }
        *self.replay_meter.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.devices.clear();
    }
}

impl CaptureSubsystem for CaptureService {
    fn apply_settings(&self) {
        CaptureService::apply_settings(self);
    }

    fn rebuild(&self) {
        CaptureService::rebuild(self);
    }

    fn request_rebuild(&self, why: &'static str) {
        CaptureService::request_rebuild(self, why);
    }

    fn retry_all(&self) {
        CaptureService::retry_all(self);
    }

    fn on_foreground_changed(&self) {
        CaptureService::on_foreground_changed(self);
    }

    fn forget_recent(&self) {
        CaptureService::forget_recent(self);
    }

    fn panic(&self) {
        CaptureService::panic(self);
    }

    fn monitor_bounds(&self) -> Vec<(i32, Rect)> {
        CaptureService::monitor_bounds(self)
    }

    fn replay_text(&self) -> Option<ReplayTextStatus> {
        CaptureService::replay_text_state(self)
    }

    fn replay_text_behind_secs(&self) -> i64 {
        CaptureService::replay_text_behind_secs(self)
    }

    fn replay_active(&self) -> bool {
        self.engine().is_some_and(|e| e.pipelines_count() > 0)
    }

    fn replay_last_error(&self) -> Option<String> {
        self.engine().and_then(|e| e.last_error())
    }


    fn wgc_blocked_warning(&self) -> Option<&'static str> {
        CaptureService::wgc_blocked_warning(self)
    }

    fn excluded_visible(&self) -> bool {
        self.excluded_visible.load(Ordering::Acquire)
    }

    fn wgc_border_status(&self) -> Option<&'static str> {
        CaptureService::wgc_border_status(self)
    }

    fn recheck_borderless(&self) -> String {
        CaptureService::recheck_borderless(self)
    }

    fn diagnostics(&self) -> Option<String> {
        let outs = self.outputs();
        let by_reason: [u64; GuardReason::COUNT] =
            std::array::from_fn(|i| self.guard_skips[i].load(Ordering::Acquire));
        let reasons_part = Self::format_guard_skip_reasons(
            &by_reason,
            self.skip_no_monitor_entry(),
            self.skip_denied_visible(),
        );
        let mut s = format!(
            "capture: {} output(s), skipped_by_guard {}{reasons_part}\n",
            outs.len(),
            self.skipped_by_guard()
        );
        let adapters = self
            .adapters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let name_of = |luid: i64| {
            adapters
                .iter()
                .find(|a| a.luid == luid)
                .map(|a| (a.name.clone(), a.vendor_id))
        };
        for o in outs {
            let i = o.info();
            let (adapter, vendor) = name_of(o.effective_adapter_luid())
                .unwrap_or_else(|| (i.adapter_name.clone(), i.vendor_id));
            let display = match o.display_adapter_luid() {
                0 => "unknown".to_string(),
                l => name_of(l).map_or_else(|| "unknown".to_string(), |(n, _)| n),
            };
            let borderless_note = if o.backend_kind() == BackendKind::Wgc {
                format!(", borderless {}", Borderless::Allowed.as_str())
            } else if let Some(b) = o.wgc_blocked() {
                format!(", borderless {}", b.as_str())
            } else {
                String::new()
            };
            s.push_str(&format!(
                "  output {} ({}x{}): state {}, backend {}, adapter '{}' (0x{:04X}), display adapter '{}', last error {} 0x{:08X} x{}, frames {}, grabs {}, skipped_no_change {}, access_lost {}, dropped: panic {}, device-changed {}, map-failed {}, rotation {}, guard-changed {}{borderless_note}\n",
                i.index,
                i.width,
                i.height,
                o.state(),
                o.backend_name(),
                adapter,
                vendor,
                display,
                o.last_reason().name(),
                o.last_hr() as u32,
                o.fail_count(),
                o.frame_count(),
                o.grab_count(),
                o.skipped_no_change(),
                o.access_lost(),
                o.drop_panic(),
                o.drop_device_changed(),
                o.drop_map_failed(),
                o.drop_rotation_blocked(),
                o.drop_guard()
            ));
        }
        Some(s)
    }

    fn stop(&self) {
        CaptureService::stop(self);
    }
}

impl Drop for CaptureService {
    fn drop(&mut self) {
        self.stop();
    }
}

fn is_on_monitor(w: &WindowInfo, o: &OutputInfo) -> bool {
    WindowInspector::try_get_bounds(w.hwnd).is_some_and(|r| {
        r.left < o.left + o.width
            && o.left < r.right
            && r.top < o.top + o.height
            && o.top < r.bottom
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guardrails::{GuardDecision, MonitorTop};

    #[test]
    fn an_excluded_window_ends_what_the_last_sample_stands_for() {
        let _why = br_testwhy::why!("0.7.1 hand check p-80: a replay that began while an excluded window was open got a search frame of the page from before it; a monitor that becomes hidden counts as changed, so no older sample is carried to 0:00");
        let guard = GuardrailService::new(Settings::default, || false, Vec::new, std::path::Path::new("C:\\none"));
        let pipe = KeyframePipeline::new(Arc::new(|| None), Arc::new(Settings::default), Arc::new(|_| {}), None, None, None);
        let cs = CaptureService::new(
            Arc::new(Settings::default),
            Arc::new(|| false),
            Arc::new(|| true),
            guard,
            Some(pipe.clone()),
            None,
            false,
        );
        let sampler = Arc::new(crate::replay::ReplaySampler::new());
        pipe.set_sampler(Some(sampler.clone()));
        let now = Utc::now();
        for monitor in [0, 1] {
            sampler.push_for_test(crate::replay::Sample {
                ts: now - chrono::Duration::seconds(5),
                monitor,
                app: "browser".to_string(),
                title: String::new(),
                site: String::new(),
                width: 1,
                height: 1,
                bytes: vec![1],
                mime: "image/webp".to_string(),
                grabbed: None,
                masks_age_ms: None,
            });
        }
        let carried = || {
            let start = Utc::now() + chrono::Duration::seconds(1);
            let taken = sampler.take(start, start + chrono::Duration::seconds(30), 5);
            taken.iter().map(|s| s.monitor).collect::<Vec<_>>()
        };
        assert_eq!(vec![0, 1], carried(), "control: a still screen keeps its sample");
        cs.set_guard_held(vec![0]);
        assert_eq!(vec![1], carried());
        pipe.stop();
    }

    #[test]
    fn a_screenshot_that_waited_for_the_scan_is_taken_right_after_it() {
        let _why = br_testwhy::why!("D-15 follow-up: a screenshot refused while the scan after a privacy change runs was only taken an interval later; it stays due until the scan is done. A monitor that waits for its first read asks for one even when replay search is off, unless an excluded window keeps it from being read");
        let mut s = Settings::default();
        s.capture.interval_ms = 600_000;
        s.capture.event_triggers = false;
        s.ocr.enabled = true;
        s.privacy.redact_emails = true;
        let guard = GuardrailService::new(Settings::default, || false, Vec::new, std::path::Path::new("C:\\none"));
        let pipe = KeyframePipeline::new(Arc::new(|| None), Arc::new(Settings::default), Arc::new(|_| {}), None, None, None);
        let st = s.clone();
        let cs = CaptureService::new(
            Arc::new(move || st.clone()),
            Arc::new(|| false),
            Arc::new(|| true),
            guard.clone(),
            Some(pipe.clone()),
            None,
            false,
        );
        let output = Arc::new(OutputCapture::new(
            OutputInfo {
                index: 0,
                device_name: r"\\.\DISPLAY1".to_string(),
                adapter_luid: 1,
                vendor_id: 0x8086,
                adapter_name: "gpu".to_string(),
                left: 0,
                top: 0,
                width: 1920,
                height: 1080,
                monitor: 0,
                refresh_hz: 60,
            },
            cs.devices().clone(),
            Arc::new(|_| {}),
        ));
        cs.set_outputs_for_test(vec![output.clone()], false);
        pipe.track_monitors(&[0]);
        let scanned = |refused: Option<GuardReason>, excluded: bool| {
            let front = WindowInspector::foreground_root();
            guard.set_snapshot_for_test(GuardSnapshot {
                taken_at_ms: tick_count64(),
                foreground: WindowInspector::describe(front),
                decision: refused.map_or(GuardDecision::ALLOWED, GuardDecision::deny),
                per_monitor: HashMap::from([(
                    CaptureService::guard_key(0, 0),
                    MonitorTop { monitor: 0, window: None, denied_visible: excluded },
                )]),
                is_closed_sentinel: false,
                ..GuardSnapshot::closed()
            });
        };
        cs.tick_state.lock().unwrap().last_keyframe_tick = tick_count64();
        scanned(None, false);
        cs.tick();
        assert!(output.pending_keyframe().is_none(), "control: not due");
        cs.read_soon();
        for refused in [GuardReason::ForegroundChanged, GuardReason::NoForeground] {
            scanned(Some(refused), false);
            cs.tick();
            cs.tick();
        }
        assert!(output.pending_keyframe().is_none());
        scanned(None, false);
        cs.tick();
        assert!(output.pending_keyframe().is_some_and(|k| k.keyframe));
        output.set_pending_keyframe(None);
        cs.tick();
        assert!(output.pending_keyframe().is_none(), "once is enough");

        assert!(!cs.mask_refresh_wanted(false, &s));
        pipe.hide_until_read();
        assert!(cs.mask_refresh_wanted(false, &s));
        scanned(None, true);
        assert!(!cs.mask_refresh_wanted(false, &s), "a monitor with an excluded window is not read anyway");
        scanned(None, false);
        s.privacy = Default::default();
        s.ocr.enabled = false;
        assert!(!cs.mask_refresh_wanted(false, &s));
        pipe.stop();
    }
}
