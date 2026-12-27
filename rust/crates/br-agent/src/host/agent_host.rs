// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Composition root and `br_core::AgentControl` implementation (`AgentHost.cs`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use br_contracts::bypass::{BypassFeature, UNTIL_OFF, bypass_ids};
use br_core::program_bypass::{AskKind, ProgramId};
use br_core::backup::service::BackupEvent;
use br_core::bypass::Bypass;
use br_contracts::{
    AgentStatus, AudioState, BenchReport, BenchResult, CaptureDrops, CaptureMeta, DataPaths,
    Hotkey, HotkeySettings, InstallLayout, ModelsList, ModelsProgress, OsIntegrityState, PerfMode,
    PAUSE_HISTORY_NEWER, PipeNames, PrivacySettings, PurgeNotice, PurgeScope, QueueState, ReplayClip,
    ReplayTextStatus, Settings, StorageSettings, StoreStats, UpdateOffer, UpdateProgress, UpdateStatus,
};
use br_contracts::notifications::{Notification, NotifyDecision};
use br_core::{
    AgentControl, AgentError, CancelSource, CancelToken, CoreHost, EncryptedStore,
    HelloVerifyResult, KeyVault, ListenerGuard, SettingsStore, StoreError, Thumbnailer,
};
use chrono::{DateTime, Duration as ChronoDuration, Local, Utc};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, SetEvent, WaitForMultipleObjects,
};
use windows::core::PCWSTR;
use zeroize::Zeroize;

use crate::audio::audio_devices::{
    DEVICE_LIST_UNAVAILABLE, DeviceSource, RenderDevices, device_log_due, render_devices,
};
use crate::audio::{
    AudioStore, LoopbackHub, NO_AUDIO_DEVICE, SessionMeter, Transcriber, TranscriptSource,
};
use crate::capture::{
    CaptureService, CaptureServiceOptions, ImageCodec, ImageCodecDecoder, KeyframePipeline,
    KeyframeStore, MonitorSelection, WorkerKeyframeReader,
};
use crate::guardrails::GuardrailService;
use crate::host::agent_state::{PauseController, ReadGate, UiPresence, UiRelock};
use crate::host::bench::{AgentBenchTarget, BenchError, BenchRunner};
use crate::host::diagnostics::Diagnostics;
use crate::host::hardware_probe::HardwareProbe;
use crate::host::lang::Lang;
use crate::host::message_window::{MenuStateSnapshot, MessageWindow, TrayCommand};
use crate::host::os_integrity::OsIntegrityService;
use crate::host::panic_press::{PanicPresses, PressAction};
use crate::host::retention_clock::{RETENTION_CLOCK_META_KEY, RetentionClock};
use crate::host::shell::{StartupRegistration, UiLauncher};
use crate::host::storage_guard::{StorageGuard, StorageStore};
use crate::host::update::{
    AUTO_INITIAL_DELAY, AUTO_WAKE_INTERVAL, AutoStep, AutoStepOutcome, URGENT_WAKE_INTERVAL, UpdateManager,
    UpdateTestConfig, UrgentInstall,
};
use crate::native::{
    WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT,
    WTS_SESSION_LOCK, WTS_SESSION_UNLOCK, session_locked_now, tick_count64, to_wide_z,
};
use crate::privacy::{AgentDescribeRedactor, RedactionMasks};
use crate::replay::{ReplayLibrary, ReplaySampler};
use crate::scheduling::{
    EmbeddingScheduler, EmbeddingStore, Governance, ReindexRunner, ReindexStore,
    SystemProbe, UserNotificationState,
};
use crate::seams::{CaptureSubsystem, KeyframeDropCounts, KeyframeSubsystem};
use crate::security::MemoryIsolation;
use crate::thumbs::{AgentThumbnailer, KeyframeBlobStore};
use crate::util::{AgentLog, RetryBackoff};
use crate::worker::{
    ProcessWorkerLauncher, QueryEmbedderImpl, VcRuntime, WorkerClient, WorkerError,
    WorkerSettingsDiff, WorkerSupervisor,
};

const HK_SEARCH: i32 = 1;
const HK_PAUSE: i32 = 2;
const HK_REPLAY: i32 = 3;
const HK_PANIC: i32 = 4;
const HK_TIMELINE: i32 = 5;
const HK_HOME: i32 = 6;
const HK_LOCK: i32 = 7;
const TEXT_INDEX_STEP: Duration = Duration::from_secs(10);

const EDITION_SET_TARGET: &str = crate::host::metered::EDITION;
const HEAD_UPDATE_TARGET: &str = "embeddinggemma-2:head";

static STARTED_BY_SETUP: AtomicBool = AtomicBool::new(false);

pub fn mark_started_by_setup() {
    STARTED_BY_SETUP.store(true, Ordering::Release);
}

fn version_triple(v: &str) -> Option<(u32, u32, u32)> {
    let core = v.trim().split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
}

pub static SHOW_UI_AT_START: AtomicBool = AtomicBool::new(false);
const BACKUP_FALLBACK: &str = "backup-failed";
const RESTORED_RULES: &str = "restored-rules";
const RECOVERY_CHANGED: &str = "recovery-code";
const RESTORE_UNREAD: &str = "restore-unread";
const NO_PASSWORD: &str = "no-unlock-password";

pub fn ui_due_at_start(
    start_minimized: bool,
    consented: bool,
    from_setup: bool,
    onboarded: &str,
    current: &str,
) -> bool {
    if !start_minimized || !consented {
        return true;
    }
    from_setup
        && match (version_triple(onboarded), version_triple(current)) {
            (Some(done), Some(cur)) => done < cur,
            (None, Some(_)) => true,
            _ => false,
        }
}

// PRIVACY: BetterRecall opens no connection on its own before consent and the first-run pages are done. A copy that never saw those pages waits one day of run time, so it still gets security updates.
pub fn first_run_done(consented: bool, onboarded: &str, run_time: Duration) -> bool {
    consented && (!onboarded.is_empty() || run_time >= Duration::from_secs(24 * 60 * 60))
}

// PRIVACY: Captures exist only after consent, so the oldest one also shows how long this copy is in use; a PC that is shut down every night gets its updates too.
pub fn time_in_use(run_time: Duration, oldest: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Duration {
    oldest
        .and_then(|t| (now - t).to_std().ok())
        .map_or(run_time, |d| d.max(run_time))
}

#[derive(Debug, Clone)]
pub struct AgentOptions {
    pub install_dir: PathBuf,
    pub home: PathBuf,
    pub autostart: bool,
}

type StatusListener = Arc<dyn Fn(&AgentStatus) + Send + Sync>;
type CaptureListener = Arc<dyn Fn(&CaptureMeta) + Send + Sync>;
type GateEventListener = Arc<dyn Fn(&str) + Send + Sync>;
type PanicListener = Arc<dyn Fn() + Send + Sync>;
type RestartHook = Arc<dyn Fn(&str) + Send + Sync>;

struct QuitEventWatcher {
    stop_event: HANDLE,
    thread: Option<JoinHandle<()>>,
}

// SAFETY: stop_event is an owned Win32 event handle not bound to a thread and closed only after joining thread in stop().
unsafe impl Send for QuitEventWatcher {}

impl QuitEventWatcher {
    fn start(home: &Path, on_quit: impl FnOnce() + Send + 'static) -> Option<Self> {
        let name = PipeNames::agent_quit_event_for(home);
        let name_w = to_wide_z(&name);
        // SAFETY: name_w is NUL-terminated UTF-16 alive for the call; ownership of quit_ev transfers to the watcher thread below.
        let quit_ev = unsafe { CreateEventW(None, false, false, PCWSTR(name_w.as_ptr())) }.ok()?;
        // SAFETY: Creates an anonymous manual-reset Win32 event handle owned by QuitEventWatcher and closed in stop().
        let stop_ev = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        let q_raw = quit_ev.0 as isize;
        let s_raw = stop_ev.0 as isize;
        let thread = thread::Builder::new()
            .name("BetterRecall.QuitEvent".to_string())
            .spawn(move || {
                let handles = [
                    HANDLE(q_raw as *mut std::ffi::c_void),
                    HANDLE(s_raw as *mut std::ffi::c_void),
                ];
                // SAFETY: Both handles are valid open Win32 events; stop() joins this thread before closing stop_ev.
                let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                // SAFETY: handles[0] (quit_ev) is owned exclusively by this thread and closed once after the wait ends.
                unsafe {
                    let _ = CloseHandle(handles[0]);
                }
                if wait == WAIT_OBJECT_0 {
                    AgentLog::info("quit event set");
                    on_quit();
                }
            })
            .ok()?;
        Some(Self {
            stop_event: stop_ev,
            thread: Some(thread),
        })
    }

    fn stop(&mut self) {
        if !self.stop_event.is_invalid() && !self.stop_event.0.is_null() {
            // SAFETY: self.stop_event is a valid non-null owned Win32 event handle checked above.
            unsafe {
                let _ = SetEvent(self.stop_event);
            }
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
            // SAFETY: The watcher thread has joined so self.stop_event is no longer waited on and is closed once here.
            unsafe {
                let _ = CloseHandle(self.stop_event);
            }
            self.stop_event = HANDLE::default();
        }
    }
}

impl Drop for QuitEventWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

struct StopWritersState {
    started: bool,
    done: bool,
}

struct AudioSourcesState {
    system_audio: Option<Arc<TranscriptSource>>,
    mic_audio: Option<Arc<TranscriptSource>>,
    system_retry: RetryBackoff,
    mic_retry: RetryBackoff,
    system_no_device: bool,
    mic_no_device: bool,
    device_list_note_logged: bool,
    finishing: Vec<Arc<TranscriptSource>>,
}

impl AudioSourcesState {
    // PRIVACY: a source that was switched off is stopped and wiped even when a pause already closed its stream and queued speech is left.
    fn take_unwanted(&mut self, want_system: bool, want_mic: bool) -> Vec<Arc<TranscriptSource>> {
        let mut out = Vec::new();
        if !want_system {
            out.extend(self.system_audio.take());
            self.system_retry.succeeded();
            self.system_no_device = false;
        }
        if !want_mic {
            out.extend(self.mic_audio.take());
            self.mic_retry.succeeded();
            self.mic_no_device = false;
        }
        let (keep, off): (Vec<_>, Vec<_>) = std::mem::take(&mut self.finishing)
            .into_iter()
            .partition(|s| if s.source() == "mic" { want_mic } else { want_system });
        self.finishing = keep;
        out.extend(off);
        out
    }
}

struct AutoUpdateHandle {
    stop: Arc<(Mutex<bool>, Condvar)>,
    cts: CancelSource,
    thread: Option<JoinHandle<()>>,
}

impl AutoUpdateHandle {
    fn stop(&mut self) {
        self.cts.cancel();
        {
            let (lock, cv) = &*self.stop;
            let mut s = lock.lock().unwrap_or_else(|e| e.into_inner());
            *s = true;
            cv.notify_all();
        }
        if let Some(h) = self.thread.take()
            && h.thread().id() != thread::current().id()
            && !crate::util::join_within(h, Duration::from_secs(2))
        {
            AgentLog::warn("auto-update thread still busy; shutdown continues");
        }
    }
}

fn first_time_for<T>(done: &mut Weak<T>, now: &Arc<T>) -> bool {
    let first = !std::ptr::eq(done.as_ptr(), Arc::as_ptr(now));
    if first {
        *done = Arc::downgrade(now);
    }
    first
}
pub const CONNECT_UNLOCKED_CHECKS: u32 = 3;
pub const CONNECT_MIN_MS: i64 = 2_000;

pub const QUIT_LOOP_LIMIT_MS: i64 = 15_000;

pub const fn quit_watchdog_due(requested_at_ms: i64, loop_ended: bool, now_ms: i64) -> bool {
    requested_at_ms > 0 && !loop_ended && now_ms - requested_at_ms >= QUIT_LOOP_LIMIT_MS
}

#[derive(Default)]
struct ReindexPushState {
    last_done: i64,
    last_eta: Option<i64>,
    last_push_ms: i64,
}

pub fn capture_drops_of(
    counts: KeyframeDropCounts,
    nsfw: i64,
    since: DateTime<Utc>,
) -> Option<CaptureDrops> {
    if counts.unchecked <= 0
        && counts.ocr_timeouts <= 0
        && nsfw <= 0
        && counts.worker_busy <= 0
        && counts.superseded <= 0
    {
        return None;
    }
    Some(CaptureDrops {
        unchecked: counts.unchecked,
        ocr_timeouts: counts.ocr_timeouts,
        nsfw,
        worker_busy: counts.worker_busy,
        superseded: counts.superseded,
        guard: BTreeMap::new(),
        since,
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DropLogSnapshot {
    pub unchecked: i64,
    pub ocr_timeouts: i64,
    pub nsfw: i64,
    pub worker_busy: i64,
    pub superseded: i64,
    pub held_total: i64,
    pub hold_recovered: i64,
    pub replay_text_behind_secs: i64,
    pub near_duplicates: i64,
}

pub fn capture_drops_log_line(prev: &DropLogSnapshot, cur: &DropLogSnapshot) -> Option<String> {
    let a = cur.unchecked.saturating_sub(prev.unchecked);
    let b = cur.ocr_timeouts.saturating_sub(prev.ocr_timeouts);
    let c = cur.nsfw.saturating_sub(prev.nsfw);
    let d = cur.worker_busy.saturating_sub(prev.worker_busy);
    let e = cur.superseded.saturating_sub(prev.superseded);
    let f = cur.held_total.saturating_sub(prev.held_total);
    let g = cur.hold_recovered.saturating_sub(prev.hold_recovered);
    let h = cur
        .replay_text_behind_secs
        .saturating_sub(prev.replay_text_behind_secs);
    let n = cur.near_duplicates.saturating_sub(prev.near_duplicates);
    if a == 0 && b == 0 && c == 0 && d == 0 && e == 0 && f == 0 && g == 0 && h == 0 && n == 0 {
        return None;
    }
    Some(format!(
        "capture drops (10 min): unchecked {a}, ocr timeouts {b}, nsfw {c}, worker busy {d}, superseded {e}, held {f}/recovered {g}, replay_text_behind {h} s, near-duplicates while indexing is behind {n}"
    ))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BacklogLogSnapshot {
    pub keeps: crate::capture::change_map::KeepReasonCounts,
    pub index: crate::scheduling::embedding_scheduler::IndexBacklogCounts,
}

pub fn index_backlog_log_line(
    prev: &BacklogLogSnapshot,
    cur: &BacklogLogSnapshot,
    behind_now: bool,
) -> Option<String> {
    let k = cur.keeps.since(&prev.keeps);
    let takes = cur.index.takes.saturating_sub(prev.index.takes);
    let behind = cur.index.takes_behind.saturating_sub(prev.index.takes_behind);
    let text = cur.index.near_dup_text.saturating_sub(prev.index.near_dup_text);
    if k == Default::default() && takes == 0 && text == 0 {
        return None;
    }
    Some(format!(
        "index backlog (10 min): behind now {}, takes behind {behind}/{takes}, kept first {} switch {} trigger {} change {} hash {} force {}, kept under the near-duplicate change limit {}, near-duplicate screens embedded by text {text}",
        if behind_now { "yes" } else { "no" },
        k.first,
        k.switch,
        k.trigger,
        k.change,
        k.hash,
        k.force,
        k.low_change,
    ))
}

pub struct AgentHost {
    core: Arc<CoreHost>,
    restart_asked: AtomicBool,
    opt: AgentOptions,
    gate: Arc<ReadGate>,
    pause: Arc<PauseController>,
    supervisor: Arc<WorkerSupervisor>,
    worker: Arc<WorkerClient>,
    redactions: Arc<RedactionMasks>,
    thumbs: Arc<AgentThumbnailer>,
    capture: Mutex<Option<Arc<CaptureService>>>,
    keyframes: Mutex<Option<Arc<KeyframePipeline>>>,
    replays: Mutex<Arc<ReplayLibrary>>,
    sampler: Arc<ReplaySampler>,
    loopback: Arc<LoopbackHub>,
    transcriber: Mutex<Option<Arc<Transcriber>>>,
    audio_sources: Mutex<AudioSourcesState>,
    session_meter: Mutex<Weak<SessionMeter>>,
    audio_models_ok: AtomicBool,
    audio_models_checked_at: AtomicI64,
    audio_sync: Mutex<()>,
    audio_paused_at: AtomicI64,
    save_lock: Mutex<()>,
    bench_lock: Mutex<()>,
    bench_cancels: Mutex<Vec<std::sync::Weak<CancelSource>>>,
    last_bench: Arc<Mutex<Option<BenchReport>>>,
    cts: CancelSource,
    window: Mutex<Option<Arc<MessageWindow>>>,
    hello_owner: Mutex<Option<(isize, i32)>>,
    last_ui_pid: AtomicU32,
    side_windows: crate::host::ui_tether::SideWindows,
    ui_tether: crate::host::ui_tether::UiTether,
    ui_restarted_at: Mutex<Option<i64>>,
    ui_restart_pid: AtomicU32,
    resource_monitor: Mutex<(
        crate::host::diag_log::ResourceMonitor,
        Option<(u64, std::time::Instant)>,
    )>,
    usage_prev: Mutex<Option<br_contracts::usage::UsageSample>>,
    quit_watcher: Mutex<Option<QuitEventWatcher>>,
    laptop_power: crate::host::laptop_power::LaptopPower,
    gpu_yield: Arc<crate::host::gpu_yield::GpuYield>,
    guard: Mutex<Option<Arc<GuardrailService>>>,
    scheduler: Mutex<Option<Arc<EmbeddingScheduler>>>,
    reindex: Mutex<Option<Arc<ReindexRunner>>>,
    probe: Mutex<Option<Arc<Mutex<SystemProbe>>>>,
    storage: Mutex<Option<Arc<StorageGuard>>>,
    storage_gate: Mutex<()>,
    session_locked: AtomicBool,
    connect_checks_left: AtomicU32,
    session_locks: AtomicU32,
    maintaining: Mutex<()>,
    connected_at_ms: AtomicI64,
    capture_started: AtomicBool,
    early_isolation_done: AtomicBool,
    late_isolation_due: AtomicBool,
    late_isolation_done: AtomicBool,
    retention_skip_logged: AtomicBool,
    retention_clock: Mutex<RetentionClock>,
    created_at: std::time::Instant,
    model_fetches_started: AtomicBool,
    models_to_finish: Mutex<Option<br_fetch::ModelPlan>>,
    hotkeys_failed: Mutex<Option<Vec<String>>>,
    key_lost_detail: Mutex<Option<String>>,
    // LOCK: held during the whole store-open step list so two threads never run it together; taken before every other lock.
    store_open_done: Mutex<Weak<EncryptedStore>>,
    privacy_guard_notice: Mutex<Option<(bool, Vec<String>)>>,
    bypass_notice_shown: AtomicBool,
    update_notice: Mutex<UpdateNotice>,
    held_ticks: AtomicU32,
    is_update_step: AtomicBool,
    bypass_balloon: AtomicBool,
    names_ignore_over: AtomicBool,
    setup_lowered: AtomicBool,
    last_tpm_health_check: Mutex<Option<DateTime<Utc>>>,
    os_integrity: Arc<OsIntegrityService>,
    mcp_identity: crate::host::mcp_approval::McpIdentity,
    mcp_prompter: crate::host::mcp_approval::McpPrompter,
    mcp_paused_by: Mutex<String>,
    owed_purges: Mutex<Vec<(i64, i64)>>,
    screens_unread: AtomicBool,
    owed_images: Mutex<HashMap<(i64, i64), (u32, i64)>>,
    holds: crate::host::hold_file::HoldFile,
    last_status_key: Mutex<String>,
    last_reindex_push: Mutex<ReindexPushState>,
    stats_cache: Mutex<Option<(StoreStats, i64)>>,
    index_queue_long: AtomicBool,
    settings_snapshot: Mutex<Settings>,
    replay_blackouts: AtomicU64,
    replay_blackouts_open: AtomicU32,
    stored_snapshot: Mutex<Settings>,
    status_listeners: Arc<Mutex<Vec<(u64, StatusListener)>>>,
    capture_listeners: Arc<Mutex<Vec<(u64, CaptureListener)>>>,
    gate_event_listeners: Arc<Mutex<Vec<(u64, GateEventListener)>>>,
    panic_listeners: Arc<Mutex<Vec<(u64, PanicListener)>>>,
    panic_presses: Arc<Mutex<PanicPresses>>,
    panic_lock_no: AtomicU64,
    next_listener_id: AtomicU64,
    timer_stop: Arc<(Mutex<bool>, Condvar)>,
    timers: Mutex<Vec<JoinHandle<()>>>,
    stop_writers: Mutex<StopWritersState>,
    stop_writers_cv: Condvar,
    on_stop_pipes_for_test: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    end_session_writer_budget_ms_for_test: AtomicU64,
    models_downloading: Arc<AtomicBool>,
    agent_download: Mutex<Option<(br_contracts::AgentDownload, Arc<CancelSource>)>>,
    ocr_choice_gate: Mutex<()>,
    ocr_drop_balloon: Mutex<(bool, Option<Instant>)>,
    fallback_gen_seen: AtomicU64,
    capture_stall_balloon: Mutex<(bool, Option<Instant>)>,
    gate_stays_on_due: AtomicBool,
    notify_held: AtomicU32,
    security_notice: Mutex<Option<(String, u64)>>,
    ocr_auto_fetch_tried: Mutex<HashSet<Vec<String>>>,
    ocr_auto_fetch_failed: Mutex<Option<OcrFetchFailed>>,
    edition_fetches: Mutex<Vec<&'static str>>,
    edition_fetch_cancelled: Mutex<Option<&'static str>>,
    filter_choice_seq: AtomicU64,
    filter_download_cancelled: AtomicBool,
    filter_sync_missed: AtomicBool,
    filter_fetch_seq: AtomicU64,
    filter_fetch_running: AtomicBool,
    update_downloading: Arc<AtomicBool>,
    updater: Arc<UpdateManager>,
    auto_update_thread: Mutex<Option<AutoUpdateHandle>>,
    catalog_for_test: Mutex<Option<br_fetch::Catalog>>,
    on_worker_restart_for_test: Mutex<Option<RestartHook>>,
    settings_guard: Mutex<Option<ListenerGuard>>,
    gate_rt: Mutex<Option<Arc<crate::host::gate_host::GateRuntime>>>,
    gate_guards: Mutex<Vec<ListenerGuard>>,
    gate_flags: Mutex<(bool, bool)>,
    purged_guard: Mutex<Option<ListenerGuard>>,
    dev_mode_active: AtomicBool,
    dev_guard_logged: AtomicBool,
    capture_drops_window: Mutex<(DateTime<Utc>, KeyframeDropCounts, i64)>,
    last_drops_log: Mutex<(Instant, DropLogSnapshot)>,
    last_backlog_log: Mutex<BacklogLogSnapshot>,
    last_thread_cpu: Mutex<(Instant, Vec<crate::native::ThreadCpu>)>,
    weak_self: Mutex<Weak<Self>>,
    quit_requested_at: AtomicI64,
    loop_ended: AtomicBool,
    early_keys: Mutex<Option<crate::host::early_keys::EarlyKeys>>,
    last_acts: Mutex<Vec<JoinHandle<()>>>,
    exit_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    last_perf_state: Mutex<PerfSnapshot>,
    power_hold: Mutex<(bool, Option<(bool, Instant)>)>,
    battery_level: Mutex<Option<u8>>,
}

type PerfSnapshot = (PerfMode, bool, Vec<(String, String, String)>);

impl AgentHost {
    fn no_windows_language(&self, s: &Settings) -> bool {
        s.ocr.engine == "windows" && self.keyframes().is_some_and(|k| k.windows_ocr_unusable())
    }

    fn check_ocr_drop_balloon(&self) {
        let s = self.settings();
        let paused = self.pause.current().0.is_some();
        let no_language = self.no_windows_language(&s);
        let missing = s.privacy.require_text_recognition
            && (no_language || self.keyframes().is_some_and(|k| k.ocr_not_installed()));
        let currently_failing = !paused
            && s.ocr.enabled
            && ocr_failure_drops_keyframes(&s)
            && !(missing && !no_language && self.models_downloading.load(Ordering::Acquire))
            && (missing || self.keyframes().is_some_and(|k| k.ocr_failing()));
        let show = self.can_notify() && {
            let mut st = self
                .ocr_drop_balloon
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let d = ocr_drop_balloon_step(Instant::now(), st.1, currently_failing, st.0);
            *st = (d.next_was_failing, d.next_last_shown);
            d.show
        };
        if show
            && self.notify(
                Notification::OcrDropped,
                "BetterRecall is not saving new screens",
                if no_language {
                    "Windows has no language with text recognition installed, so new screens are dropped to protect your privacy. Open BetterRecall to see how to fix it."
                } else if missing {
                    "Text recognition is not installed, so new screens are dropped to protect your privacy. Open BetterRecall to download it."
                } else {
                    "Text recognition keeps failing, so new screens are dropped to protect your privacy. Open BetterRecall to retry."
                },
                None,
            )
        {
            AgentLog::info("ocr-failing-dropping tray balloon shown");
        }
        self.check_capture_stall_balloon();
        self.check_fallbacks();
        self.flush_held_notifications();
        self.flush_gate_stays_on(&Self::fullscreen_now, &|title, body| {
            self.say_balloon(title, body, balloon_click_page_for(Notification::RecallGate))
        });
        self.flush_security_notice();
    }

    fn flush_gate_stays_on(&self, fullscreen: &dyn Fn() -> bool, show: &dyn Fn(&str, &str) -> bool) {
        if !self.gate_stays_on_due.load(Ordering::Acquire) {
            return;
        }
        let s = self.settings();
        let kind = Notification::RecallGate;
        let fullscreen = s.notifications.quiet_fullscreen && s.notifications.is_on(kind) && fullscreen();
        let told = !s.gate.enabled
            || match br_contracts::notifications::decide_for(&s.notifications, kind, fullscreen) {
                NotifyDecision::Muted => true,
                NotifyDecision::Held => false,
                NotifyDecision::Show => show(
                    "Recall Gate stays on",
                    "Recall Gate is now off by default, but it stays on because you have saved rules. Rules can run programs and reach the internet. Turn it off in Settings > Recall Gate.",
                ),
            };
        if told {
            self.gate_stays_on_due.store(false, Ordering::Release);
            let notice = DataPaths::gate_stays_on_notice(&self.opt.home);
            if notice.exists()
                && let Err(e) = std::fs::remove_file(&notice)
            {
                AgentLog::warn_err("Recall Gate notice not removed", &e.to_string());
            }
        }
    }

    fn can_notify(&self) -> bool {
        self.window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|w| w.can_notify())
    }

    #[doc(hidden)]
    pub fn check_fallbacks(&self) {
        let paused = self.pause.current().0.is_some();
        let enabled = self.settings().capture.enabled;
        if !enabled {
            super::fallbacks::clear("capture-wgc");
        } else if !paused {
            if self.capture().is_some_and(|c| c.any_wgc_active()) {
                super::fallbacks::set(
                    "capture-wgc",
                    "Windows screen capture stands in for desktop duplication",
                    None,
                    3,
                );
            } else {
                super::fallbacks::clear("capture-wgc");
            }
        }
        if surface_alert_wanted(enabled, &self.pause, self.guard().is_some_and(|g| g.surface_stuck())) {
            super::fallbacks::set(
                super::fallbacks::SHELL_SURFACE_ID,
                "Alt+Tab, Task View or a taskbar preview stays open, all screens are masked",
                None,
                1,
            );
        } else {
            super::fallbacks::clear(super::fallbacks::SHELL_SURFACE_ID);
        }
        // PRIVACY: tell the user when a memory-isolation step that protects captured screens did not
        // take effect, and clear the alert when the step recovers or memory isolation is turned off.
        let mem_iso = self.settings().security.memory_isolation;
        let skipped = MemoryIsolation::skipped();
        let dacl_failed = skipped.iter().any(|e| e.starts_with("process-dacl"));
        let wer_failed = skipped.iter().any(|e| e.starts_with("wer-exclusion"));
        let ring_failed = self
            .capture()
            .and_then(|c| c.engine())
            .is_some_and(|e| e.any_ring_lock_failed());
        for (id, label, active) in
            isolation_alert_states(mem_iso, dacl_failed, wer_failed, ring_failed)
        {
            if active {
                super::fallbacks::set(id, label, None, 1);
            } else {
                super::fallbacks::clear(id);
            }
        }
        let fb_gen = super::fallbacks::generation();
        if self.fallback_gen_seen.swap(fb_gen, Ordering::AcqRel) != fb_gen {
            self.raise_status(true);
        }
        if !self.can_notify() {
            return;
        }
        let due = super::fallbacks::due_notifications(Instant::now());
        if due.is_empty() {
            return;
        }
        let ns = self.settings().notifications;
        let due: Vec<_> = due
            .into_iter()
            .filter(|f| ns.is_on(Notification::for_fallback(&f.component)))
            .collect();
        let Some(first) = due.first() else {
            return;
        };
        let kind = Notification::for_fallback(&first.component);
        let (title, body) = if due.len() == 1 {
            let (t, b) = super::fallbacks::balloon_text(first);
            (t.to_string(), b)
        } else {
            (
                "BetterRecall needs your attention".to_string(),
                format!("{} BetterRecall alerts need your attention. Open BetterRecall for details.", due.len()),
            )
        };
        let ids: Vec<&str> = due.iter().map(|f| f.id.as_str()).collect();
        if self.notify(kind, &title, &body, Some("home")) {
            AgentLog::info(&format!("fallback tray balloon shown: {}", ids.join(",")));
        }
    }

    fn check_capture_stall_balloon(&self) {
        let s = self.settings();
        let paused = self.pause.current().0.is_some();
        let stalled_now = Self::capture_state(
            self.capture_started.load(Ordering::Acquire),
            paused,
            s.capture.enabled,
            self.capture().is_some_and(|c| c.capture_stalled()),
        )
        .1;
        let show = self.can_notify() && {
            let mut st = self
                .capture_stall_balloon
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let d = capture_stall_balloon_step(Instant::now(), st.1, st.0, stalled_now);
            *st = (d.next_was_shown, d.next_stalled_since);
            d.show
        };
        if show
            && self.notify(
                Notification::CaptureStalled,
                "Screen capture stopped",
                "Screen capture stopped: Windows gives BetterRecall no images. Open BetterRecall for details.",
                None,
            )
        {
            AgentLog::info("capture-stalled tray balloon shown");
        }
    }

    fn fullscreen_now() -> bool {
        is_balloon_quiet_state(SystemProbe::notification())
    }

    fn lang(&self) -> Lang {
        Lang::of(&self.settings().ui.language)
    }

    fn say_balloon(&self, title: &str, body: &str, click_page: &str) -> bool {
        let lang = self.lang();
        self.show_balloon(&lang.say(title), &lang.say(body), click_page)
    }

    fn notify(&self, kind: Notification, title: &str, body: &str, click_page: Option<&str>) -> bool {
        let lang = self.lang();
        self.notify_as_written(kind, &lang.say(title), &lang.say(body), click_page)
    }

    fn notify_as_written(&self, kind: Notification, title: &str, body: &str, click_page: Option<&str>) -> bool {
        let ns = self.settings().notifications;
        let fullscreen = ns.quiet_fullscreen && ns.is_on(kind) && Self::fullscreen_now();
        match br_contracts::notifications::decide_for(&ns, kind, fullscreen) {
            NotifyDecision::Muted => {
                AgentLog::info(&format!("notification muted: {}", kind.id()));
                false
            }
            NotifyDecision::Held => {
                let n = self.notify_held.fetch_add(1, Ordering::AcqRel).saturating_add(1);
                AgentLog::info(&format!("notification held while full screen: {} ({n} held)", kind.id()));
                false
            }
            NotifyDecision::Show => {
                self.show_balloon(title, body, click_page.unwrap_or_else(|| balloon_click_page_for(kind)))
            }
        }
    }

    fn take_balloon_back(&self) {
        let win = self.window.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(win) = win {
            let win2 = win.clone();
            win.invoke(move || win2.take_back_notification());
        }
    }

    fn show_balloon(&self, title: &str, body: &str, click_page: &str) -> bool {
        let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return false;
        };
        if !win.can_notify() {
            return false;
        }
        self.bypass_balloon.store(false, Ordering::Release);
        let (title, body, page) = (title.to_string(), body.to_string(), click_page.to_string());
        let win2 = win.clone();
        win.invoke(move || win2.notify_raw(&title, &body, &page));
        true
    }

    fn flush_held_notifications(&self) {
        if self.notify_held.load(Ordering::Acquire) == 0 {
            return;
        }
        let ns = self.settings().notifications;
        if ns.quiet_fullscreen && Self::fullscreen_now() {
            return;
        }
        let held = self.notify_held.swap(0, Ordering::AcqRel);
        if let Some((title, body)) = br_contracts::notifications::held_summary(held) {
            if self.say_balloon(title, &body, "home") {
                AgentLog::info(&format!("held notifications summary: {held}"));
            } else {
                self.notify_held.fetch_add(held, Ordering::AcqRel);
            }
        }
    }

    pub const RING_SLACK_SECS: i64 = 60;

    pub fn new(core: Arc<CoreHost>, opt: AgentOptions) -> Arc<Self> {
        let initial_stored = core.settings().current();
        let ocr_dir = DataPaths::models_dir(&opt.home, &initial_stored).join("ocr");
        let (installed_ocr, installed_ocr_precisions) = Self::scan_installed_ocr(&ocr_dir);
        let mut initial_ctx = core.settings().perf_context();
        initial_ctx.has_battery = HardwareProbe::probe_battery();
        initial_ctx.on_battery = initial_ctx.has_battery && SystemProbe::on_battery();
        initial_ctx.installed_ocr = installed_ocr;
        initial_ctx.installed_ocr_precisions = installed_ocr_precisions;
        core.settings().set_perf_context(initial_ctx.clone());
        let initial_settings = core.settings().effective_of(&initial_stored);
        let initial_perf_mode =
            br_contracts::performance::active_mode(&initial_stored.performance, &initial_ctx);
        let initial_on_bat = initial_ctx.has_battery && initial_ctx.on_battery;
        let initial_perf_sources: Vec<(String, String, String)> =
            br_contracts::performance::sources(&initial_stored, &initial_settings, &initial_ctx)
                .into_iter()
                .map(|(k, v, s)| (k, v, s.diag_label()))
                .collect();
        let worker_exe = InstallLayout::full(&opt.install_dir, InstallLayout::WORKER_EXE);
        VcRuntime::set_worker_dir(worker_exe.parent().map(PathBuf::from));

        let settings_store = core.settings().clone();
        let settings_for_eco = settings_store.clone();
        let settings_for_json = settings_store.clone();
        let gpu_yield = Arc::new(crate::host::gpu_yield::GpuYield::new(&opt.install_dir));
        let gpu_yield_for_json = gpu_yield.clone();
        let last_bench = Arc::new(Mutex::new(core.load_bench_report()));
        let last_bench_for_json = last_bench.clone();
        let core_for_json = core.clone();
        let launcher = Arc::new(ProcessWorkerLauncher::new(
            worker_exe,
            move || settings_for_eco.effective().budget.worker_eco_qos,
            Some(Arc::new(move || {
                let bench = Self::cached_bench(&last_bench_for_json, &core_for_json);
                Self::worker_json(
                    &settings_for_json.effective(),
                    bench.as_ref(),
                    gpu_yield_for_json.active(),
                )
            })),
        ));
        let settings_for_idle = settings_store.clone();
        let supervisor = WorkerSupervisor::new(launcher, opt.home.clone(), move || {
            settings_for_idle.effective().inference.idle_exit_s
        });
        let worker = Arc::new(WorkerClient::new(supervisor.clone()));
        let core_for_thumbs = core.clone();
        let settings_for_thumbs = settings_store.clone();
        let thumbs = Arc::new(AgentThumbnailer::new(
            Arc::new(move || {
                core_for_thumbs
                    .store()
                    .map(|st| st as Arc<dyn KeyframeBlobStore>)
            }),
            Arc::new(move || settings_for_thumbs.effective()),
        ));

        let gate = Arc::new(ReadGate::new());
        let settings_for_replays = settings_store.clone();
        let replays = Arc::new(ReplayLibrary::new(
            opt.home.clone(),
            Arc::new(move || settings_for_replays.effective()),
            Some(core.blobs().clone() as Arc<dyn crate::replay::ReplayBlobCipher>),
        ));
        let core_for_purging = core.clone();
        replays.set_purging_all(Some(Arc::new(move || core_for_purging.purging_all())));
        let gate_for_replays = gate.clone();
        let settings_for_locked = settings_store.clone();
        replays.set_locked(Some(Arc::new(move || {
            let require =
                br_contracts::developer::effective_require_unlock(&settings_for_locked.current());
            !gate_for_replays.is_open_for_rules(require)
        })));

        let models_downloading = Arc::new(AtomicBool::new(false));
        let update_downloading = Arc::new(AtomicBool::new(false));
        let updater = Arc::new(
            UpdateManager::new(
                opt.home.clone(),
                update_downloading.clone(),
                models_downloading.clone(),
            )
            .with_install_dir(opt.install_dir.clone())
            .with_models_dir({
                let (settings, home) = (settings_store.clone(), opt.home.clone());
                Arc::new(move || DataPaths::models_dir(&home, &settings.current()))
            }),
        );
        let os_integrity = Arc::new(OsIntegrityService::windows(&opt.home));
        let mcp_identity = crate::host::mcp_approval::McpIdentity::new(
            br_contracts::DataPaths::mcp_relay(&opt.home),
        );

        let pause = Arc::new(PauseController::new());
        let holds = crate::host::hold_file::HoldFile::new(&opt.home);
        let kept = holds.restore(&gate, &pause, Utc::now());

        let host = Arc::new(Self {
            core,
            restart_asked: AtomicBool::new(false),
            opt,
            gate,
            pause,
            supervisor,
            worker,
            redactions: Arc::new(RedactionMasks::new()),
            thumbs,
            capture: Mutex::new(None),
            keyframes: Mutex::new(None),
            replays: Mutex::new(replays),
            sampler: Arc::new(ReplaySampler::new()),
            loopback: Arc::new(LoopbackHub::new()),
            transcriber: Mutex::new(None),
            audio_models_ok: AtomicBool::new(true),
            audio_models_checked_at: AtomicI64::new(i64::MIN),
            audio_sources: Mutex::new(AudioSourcesState {
                system_audio: None,
                mic_audio: None,
                system_retry: RetryBackoff::new(2000, 120_000),
                mic_retry: RetryBackoff::new(2000, 120_000),
                system_no_device: false,
                mic_no_device: false,
                device_list_note_logged: false,
                finishing: Vec::new(),
            }),
            session_meter: Mutex::new(Weak::new()),
            audio_sync: Mutex::new(()),
            audio_paused_at: AtomicI64::new(0),
            save_lock: Mutex::new(()),
            bench_lock: Mutex::new(()),
            bench_cancels: Mutex::new(Vec::new()),
            last_bench,
            cts: CancelSource::new(),
            window: Mutex::new(None),
            hello_owner: Mutex::new(None),
            last_ui_pid: AtomicU32::new(0),
            side_windows: crate::host::ui_tether::SideWindows::default(),
            ui_tether: crate::host::ui_tether::UiTether::new(),
            ui_restarted_at: Mutex::new(None),
            ui_restart_pid: AtomicU32::new(0),
            resource_monitor: Mutex::new(Default::default()),
            usage_prev: Mutex::new(None),
            laptop_power: crate::host::laptop_power::LaptopPower::new(),
            gpu_yield,
            quit_watcher: Mutex::new(None),
            guard: Mutex::new(None),
            scheduler: Mutex::new(None),
            reindex: Mutex::new(None),
            probe: Mutex::new(None),
            storage: Mutex::new(None),
            storage_gate: Mutex::new(()),
            session_locked: AtomicBool::new(false),
            connect_checks_left: AtomicU32::new(0),
            session_locks: AtomicU32::new(0),
            maintaining: Mutex::new(()),
            connected_at_ms: AtomicI64::new(0),
            capture_started: AtomicBool::new(false),
            early_isolation_done: AtomicBool::new(false),
            late_isolation_due: AtomicBool::new(false),
            late_isolation_done: AtomicBool::new(false),
            retention_skip_logged: AtomicBool::new(false),
            retention_clock: Mutex::new(RetentionClock::default()),
            created_at: std::time::Instant::now(),
            model_fetches_started: AtomicBool::new(false),
            models_to_finish: Mutex::new(None),
            hotkeys_failed: Mutex::new(None),
            key_lost_detail: Mutex::new(None),
            store_open_done: Mutex::new(Weak::new()),
            privacy_guard_notice: Mutex::new(None),
            bypass_notice_shown: AtomicBool::new(false),
            update_notice: Mutex::new(UpdateNotice::default()),
            held_ticks: AtomicU32::new(0),
            is_update_step: AtomicBool::new(false),
            bypass_balloon: AtomicBool::new(false),
            names_ignore_over: AtomicBool::new(false),
            setup_lowered: AtomicBool::new(false),
            last_tpm_health_check: Mutex::new(None),
            os_integrity,
            mcp_identity,
            mcp_prompter: crate::host::mcp_approval::McpPrompter::default(),
            mcp_paused_by: Mutex::new(kept.paused_by),
            owed_purges: Mutex::new(kept.owed_purges),
            screens_unread: AtomicBool::new(kept.screens_unread),
            owed_images: Mutex::new(HashMap::new()),
            holds,
            last_status_key: Mutex::new(String::new()),
            last_reindex_push: Mutex::new(ReindexPushState::default()),
            stats_cache: Mutex::new(None),
            index_queue_long: AtomicBool::new(false),
            settings_snapshot: Mutex::new(initial_settings),
            replay_blackouts: AtomicU64::new(0),
            replay_blackouts_open: AtomicU32::new(0),
            stored_snapshot: Mutex::new(initial_stored),
            status_listeners: Arc::new(Mutex::new(Vec::new())),
            capture_listeners: Arc::new(Mutex::new(Vec::new())),
            gate_event_listeners: Arc::new(Mutex::new(Vec::new())),
            panic_listeners: Arc::new(Mutex::new(Vec::new())),
            panic_presses: Arc::new(Mutex::new(PanicPresses::default())),
            panic_lock_no: AtomicU64::new(0),
            next_listener_id: AtomicU64::new(1),
            timer_stop: Arc::new((Mutex::new(false), Condvar::new())),
            timers: Mutex::new(Vec::new()),
            stop_writers: Mutex::new(StopWritersState {
                started: false,
                done: false,
            }),
            stop_writers_cv: Condvar::new(),
            on_stop_pipes_for_test: Mutex::new(None),
            end_session_writer_budget_ms_for_test: AtomicU64::new(2500),
            models_downloading,
            agent_download: Mutex::new(None),
            ocr_choice_gate: Mutex::new(()),
            ocr_drop_balloon: Mutex::new((false, None)),
            fallback_gen_seen: AtomicU64::new(0),
            capture_stall_balloon: Mutex::new((false, None)),
            gate_stays_on_due: AtomicBool::new(false),
            notify_held: AtomicU32::new(0),
            security_notice: Mutex::new(None),
            ocr_auto_fetch_tried: Mutex::new(HashSet::new()),
            ocr_auto_fetch_failed: Mutex::new(None),
            edition_fetches: Mutex::new(Vec::new()),
            edition_fetch_cancelled: Mutex::new(None),
            filter_choice_seq: AtomicU64::new(0),
            filter_download_cancelled: AtomicBool::new(false),
            filter_sync_missed: AtomicBool::new(false),
            filter_fetch_seq: AtomicU64::new(0),
            filter_fetch_running: AtomicBool::new(false),
            update_downloading,
            updater,
            auto_update_thread: Mutex::new(None),
            catalog_for_test: Mutex::new(None),
            on_worker_restart_for_test: Mutex::new(None),
            settings_guard: Mutex::new(None),
            gate_rt: Mutex::new(None),
            gate_guards: Mutex::new(Vec::new()),
            gate_flags: Mutex::new((false, false)),
            purged_guard: Mutex::new(None),
            dev_mode_active: AtomicBool::new(false),
            dev_guard_logged: AtomicBool::new(false),
            capture_drops_window: Mutex::new((Utc::now(), KeyframeDropCounts::default(), 0)),
            last_drops_log: Mutex::new((Instant::now(), DropLogSnapshot::default())),
            last_backlog_log: Mutex::new(BacklogLogSnapshot::default()),
            last_thread_cpu: Mutex::new((Instant::now(), crate::native::own_thread_cpu())),
            weak_self: Mutex::new(Weak::new()),
            quit_requested_at: AtomicI64::new(0),
            loop_ended: AtomicBool::new(false),
            early_keys: Mutex::new(None),
            last_acts: Mutex::new(Vec::new()),
            exit_hook: Mutex::new(None),
            last_perf_state: Mutex::new((
                initial_perf_mode,
                initial_on_bat,
                initial_perf_sources,
            )),
            power_hold: Mutex::new((initial_on_bat, None)),
            battery_level: Mutex::new(None),
        });
        *host.weak_self.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&host);
        host
    }

    fn hello_hwnd(&self) -> isize {
        let own = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|w| w.handle())
            .unwrap_or(0);
        let ui = *self.hello_owner.lock().unwrap_or_else(|e| e.into_inner());
        pick_hello_owner(ui, |h| window_pid(h).filter(|_| window_shown(h)), own)
    }

    fn settings(&self) -> Settings {
        self.settings_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn store(&self) -> Option<Arc<EncryptedStore>> {
        self.core.store()
    }

    fn save_holds(&self) {
        self.holds.save(&self.gate, &self.pause, || crate::host::hold_file::HoldExtra {
            paused_by: if self.pause.has("mcp") {
                self.mcp_paused_by.lock().unwrap_or_else(|e| e.into_inner()).clone()
            } else {
                String::new()
            },
            owed_purges: self.owed_purges.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            screens_unread: self.screens_unread.load(Ordering::Acquire),
        });
    }

    fn sync_screens_unread(&self) {
        let Some(kf) = self.keyframes() else {
            return;
        };
        let unread = CaptureService::text_masks_needed(&self.settings()) && !kf.hidden_monitors().is_empty();
        if self.screens_unread.swap(unread, Ordering::AcqRel) != unread {
            self.save_holds();
        }
    }

    // PRIVACY: the last run ended before the screens were read for a new redaction, so they start black as they were.
    fn hide_unread_screens(&self, kf: &KeyframePipeline) {
        if self.screens_unread.load(Ordering::Acquire) && CaptureService::text_masks_needed(&self.settings()) {
            kf.hide_until_read();
        }
    }

    pub fn held_by_user(&self) -> bool {
        self.gate.is_user_locked()
            || ["panic", "user", "ipc", "mcp"].iter().any(|r| self.pause.has(r))
    }

    pub fn supervisor(&self) -> &Arc<WorkerSupervisor> {
        &self.supervisor
    }

    pub fn scheduler(&self) -> Option<Arc<EmbeddingScheduler>> {
        self.scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn reindex(&self) -> Option<Arc<ReindexRunner>> {
        self.reindex
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn guard(&self) -> Option<Arc<GuardrailService>> {
        self.guard.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn thumbs(&self) -> &Arc<AgentThumbnailer> {
        &self.thumbs
    }

    pub fn capture(&self) -> Option<Arc<CaptureService>> {
        self.capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn keyframes(&self) -> Option<Arc<KeyframePipeline>> {
        self.keyframes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn capture_diagnostics(&self) -> Option<String> {
        self.capture().and_then(|c| c.diagnostics())
    }

    pub fn keyframe_diagnostics(&self) -> Option<String> {
        self.keyframes().and_then(|k| k.diagnostics())
    }

    fn on_capture_stored(&self, meta: CaptureMeta) {
        *self.stats_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(sc) = self.scheduler() {
            sc.signal_fresh();
        }
        let listeners: Vec<CaptureListener> = self
            .capture_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, cb)| cb.clone())
            .collect();
        for cb in listeners {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(&meta))).is_err() {
                AgentLog::warn("CaptureStored handler panicked");
            }
        }
    }

    pub fn set_exit_hook(&self, hook: Box<dyn Fn() + Send + Sync>) {
        *self
            .exit_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn request_quit_with_source(&self, source: &str) {
        AgentLog::info(&format!("quit requested ({source})"));
        let win = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(ref w) = win {
            let now = tick_count64().max(1);
            if self
                .quit_requested_at
                .compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
                && !self.loop_ended.load(Ordering::Acquire)
            {
                let weak = self
                    .weak_self
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let _ = thread::Builder::new()
                    .name("BetterRecall.QuitWatchdog".to_string())
                    .spawn(move || {
                        loop {
                            thread::sleep(Duration::from_millis(250));
                            let Some(h) = weak.upgrade() else { return };
                            let ended = h.loop_ended.load(Ordering::Acquire);
                            if ended {
                                return;
                            }
                            let req_at = h.quit_requested_at.load(Ordering::Acquire);
                            if quit_watchdog_due(req_at, ended, tick_count64()) {
                                AgentLog::error(
                                    "quit: message loop did not end within 15 s; forcing shutdown",
                                );
                                let h_sd = h.clone();
                                run_bounded("shutdown", Duration::from_secs(10), move || {
                                    h_sd.shutdown();
                                });
                                let core_sd = h.core.clone();
                                run_bounded("core shutdown", Duration::from_secs(10), move || {
                                    core_sd.shutdown();
                                });
                                h.finish_last_acts();
                                AgentLog::flush();
                                if let Some(hook) = h
                                    .exit_hook
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .take()
                                {
                                    hook();
                                }
                                std::process::exit(0);
                            }
                        }
                    });
            }
            w.quit();
        }
    }

    pub fn request_quit(&self) {
        self.request_quit_with_source("unknown");
    }

    pub fn handle_display_change(&self) {
        if let Some(c) = self.capture() {
            c.request_rebuild("display change");
        }
    }

    pub fn set_capture_started_for_test(&self, started: bool) {
        self.capture_started.store(started, Ordering::Release);
    }

    pub fn pause_controller(&self) -> &Arc<PauseController> {
        &self.pause
    }

    pub fn replays(&self) -> Arc<ReplayLibrary> {
        self.replays
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_replays_for_test(&self, lib: Arc<ReplayLibrary>) {
        *self.replays.lock().unwrap_or_else(|e| e.into_inner()) = lib;
    }

    pub fn set_system_audio_for_test(&self, src: Option<Arc<TranscriptSource>>) {
        self.audio_sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .system_audio = src;
    }

    pub fn run(self: &Arc<Self>) -> Result<(), String> {
        let s = self.settings();
        AgentLog::set_level(&s.log.level);
        if br_contracts::developer::active(&s) {
            self.dev_mode_active.store(true, Ordering::Release);
            AgentLog::warn(
                "developer mode is on: security, privacy and integrity are not guaranteed",
            );
            if !br_contracts::developer::taint_file_exists(&self.opt.home)
                && let Err(e) = br_contracts::developer::record_taint(
                    &self.opt.home,
                    &Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
                )
            {
                AgentLog::warn_err("developer-mode-used write failed", &e.to_string());
            }
            if !self.dev_guard_logged.swap(true, Ordering::AcqRel) {
                AgentLog::warn("dev mode: guard not enforced");
            }
        }
        if br_contracts::developer::ignored_stored_fake(&s, br_integrity::is_release_build()) {
            AgentLog::warn(
                "inference.fake=true ignored in release build (turn on Developer Mode to use fake inference)",
            );
        }
        if StartupRegistration::is_installed(&self.opt.install_dir, &self.opt.home) {
            use br_contracts::{
                edition::{SETUP_EDITION_VALUE, SETUP_MODELS_LATER_VALUE}, languages::SETUP_LANGUAGE_VALUE, settings::SETUP_THEME_VALUE,
            };
            if let Some(edition) = StartupRegistration::read_setup_value(SETUP_EDITION_VALUE)
                && self.apply_setup_edition(&edition.to_ascii_lowercase())
            {
                StartupRegistration::clear_setup_value(SETUP_EDITION_VALUE);
            }
            if let Some(later) = StartupRegistration::read_setup_value(SETUP_MODELS_LATER_VALUE)
                && self.apply_setup_models_later(later == "1")
            {
                StartupRegistration::clear_setup_value(SETUP_MODELS_LATER_VALUE);
            }
            if let Some(code) = StartupRegistration::read_setup_value(SETUP_LANGUAGE_VALUE)
                && self.apply_setup_language(&code)
            {
                StartupRegistration::clear_setup_value(SETUP_LANGUAGE_VALUE);
            }
            if let Some(theme) = StartupRegistration::read_setup_value(SETUP_THEME_VALUE)
                && self.apply_setup_theme(&theme)
            {
                StartupRegistration::clear_setup_value(SETUP_THEME_VALUE);
            }
        }
        if self.settle_update_models() {
            self.finish_model_updates();
        }
        self.prune_stale_models();
        if s.security.memory_isolation && !self.early_isolation_done.swap(true, Ordering::AcqRel) {
            MemoryIsolation::apply_early(&self.opt.install_dir);
        }
        if self.settings().budget.agent_eco_qos {
            // SAFETY: GetCurrentProcess returns the current-process pseudo-handle with rights to set power throttling on self.
            unsafe {
                Governance::apply_eco_qos(GetCurrentProcess(), false);
            }
        }

        let window = MessageWindow::new()?;
        *self.window.lock().unwrap_or_else(|e| e.into_inner()) = Some(window.clone());

        let me_quit = Arc::downgrade(self);
        if let Some(watcher) = QuitEventWatcher::start(&self.opt.home, move || {
            if let Some(h) = me_quit.upgrade() {
                h.request_quit_with_source("event");
            }
        }) {
            *self.quit_watcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(watcher);
        }

        {
            let me = Arc::downgrade(self);
            window.set_on_hotkey(Arc::new(move |name| {
                if let Some(h) = me.upgrade() {
                    h.on_hotkey(name);
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_on_command(Arc::new(move |cmd| {
                if let Some(h) = me.upgrade() {
                    h.on_tray_command(cmd);
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            let install_dir = self.opt.install_dir.clone();
            window.set_on_balloon_clicked(Arc::new(move |page| {
                if let Some(ask) = page.strip_prefix(PROGRAM_ASK_CLICK) {
                    if let Some(h) = me.upgrade() {
                        h.side_windows.start(|| {
                            let child = UiLauncher::spawn(&install_dir, &["--program-ask", ask])?;
                            h.ui_tether.end_with_agent(&child);
                            Some(child)
                        });
                    }
                    return;
                }
                UiLauncher::start(&install_dir, &["--page", page, InstallLayout::UI_SHOW_FLAG]);
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_on_session_changed(Arc::new(move |code| {
                if let Some(h) = me.upgrade() {
                    h.on_session_changed(code);
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_on_display_changed(Arc::new(move || {
                if let Some(h) = me.upgrade() {
                    h.handle_display_change();
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_on_end_session(Arc::new(move || {
                if let Some(h) = me.upgrade() {
                    h.on_end_session();
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_on_power_changed(Arc::new(move || {
                if let Some(h) = me.upgrade() {
                    h.power_mode_tick();
                }
            }));
        }
        {
            let me = Arc::downgrade(self);
            window.set_menu_state(Arc::new(move || {
                if let Some(h) = me.upgrade() {
                    let stored = h.core.settings().current();
                    let ctx = h.core.settings().perf_context();
                    let active = br_contracts::performance::active_mode(&stored.performance, &ctx);
                    MenuStateSnapshot {
                        status: h.status_line(),
                        paused: h.pause.paused_by_request(),
                        replay_on: h.capture().is_some_and(|c| c.replay_active()),
                        perf_mode: active.as_str().to_string(),
                        on_battery: ctx.on_battery,
                        has_battery: ctx.has_battery,
                        bypass: bypass_line(&h.bypass_ends(), Local::now()),
                        panic: h.tray_panic_text(),
                    }
                } else {
                    MenuStateSnapshot {
                        status: "BetterRecall".to_string(),
                        paused: false,
                        replay_on: false,
                        perf_mode: "normal".to_string(),
                        on_battery: false,
                        has_battery: false,
                        bypass: None,
                        panic: "Panic: lock and pause".to_string(),
                    }
                }
            }));
        }

        window.show_tray("BetterRecall");
        let early = self.early_keys.lock().unwrap_or_else(|e| e.into_inner()).take();
        let pressed = early.map(|k| k.stop()).unwrap_or_default();
        self.register_hotkeys();
        self.take_early_keys(&pressed);

        self.gate_init();
        {
            let me = Arc::downgrade(self);
            let guard = self.core.settings().on_changed_guarded(move |next| {
                if let Some(h) = me.upgrade() {
                    h.on_settings_changed(next.clone());
                }
            });
            *self
                .settings_guard
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(guard);
        }

        self.replays().delete_partials();
        self.updater.cleanup_on_start();

        let probe = Arc::new(Mutex::new(SystemProbe::new()));
        *self.probe.lock().unwrap_or_else(|e| e.into_inner()) = Some(probe.clone());

        let core_for_sched = self.core.clone();
        let me_for_sched_s = Arc::downgrade(self);
        let pause_for_sched = self.pause.clone();
        let gpu_yield_for_sched = self.gpu_yield.clone();
        let me_for_dim = Arc::downgrade(self);
        let probe_for_sched = probe.clone();
        let me_for_sched_gpu = Arc::downgrade(self);
        let scheduler = EmbeddingScheduler::with_decoder(
            Arc::new(move || {
                core_for_sched
                    .store()
                    .map(|st| st as Arc<dyn EmbeddingStore>)
            }),
            Arc::new(move || {
                me_for_sched_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            }),
            self.worker.clone(),
            Arc::new(move || {
                let s = me_for_sched_gpu.upgrade().map(|h| h.settings()).unwrap_or_default();
                probe_for_sched
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .inputs(&s, || Self::own_gpu_pids(&me_for_sched_gpu))
            }),
            Arc::new(move || {
                gpu_yield_for_sched.pausing() || Self::embedding_paused(&pause_for_sched)
            }),
            Some(Arc::new(move || {
                me_for_dim
                    .upgrade()
                    .map(|h| h.settings().index.dim)
                    .unwrap_or(768)
            })),
            Arc::new(ImageCodecDecoder),
        );
        *self.scheduler.lock().unwrap_or_else(|e| e.into_inner()) = Some(scheduler.clone());

        let core_for_rx = self.core.clone();
        let me_for_rx_s = Arc::downgrade(self);
        let probe_for_rx = probe.clone();
        let me_for_rx_gpu = Arc::downgrade(self);
        let pause_for_rx = self.pause.clone();
        let gpu_yield_for_rx = self.gpu_yield.clone();
        let sched_for_rx = Arc::downgrade(&scheduler);
        let me_for_rx_prog = Arc::downgrade(self);
        let reindex = ReindexRunner::new(
            Arc::new(move || {
                core_for_rx
                    .store()
                    .map(|st| st as Arc<dyn ReindexStore>)
            }),
            Arc::new(move || {
                me_for_rx_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            }),
            Some(Arc::new(WorkerKeyframeReader::new(self.worker.clone()))),
            Arc::new(ImageCodecDecoder),
            Arc::new(move || {
                let s = me_for_rx_gpu.upgrade().map(|h| h.settings()).unwrap_or_default();
                probe_for_rx
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .inputs(&s, || Self::own_gpu_pids(&me_for_rx_gpu))
            }),
            Arc::new(move || {
                gpu_yield_for_rx.pausing() || Self::reindex_paused(&pause_for_rx)
            }),
            Arc::new(move || {
                if let Some(sc) = sched_for_rx.upgrade() {
                    sc.signal();
                }
            }),
            Arc::new(move || {
                if let Some(h) = me_for_rx_prog.upgrade() {
                    h.raise_status(false);
                }
            }),
        );
        {
            let rx_weak = Arc::downgrade(&reindex);
            let lid = self.supervisor.on_hello_received(Arc::new(move |h| {
                if let Some(rx) = rx_weak.upgrade() {
                    rx.on_hello(h);
                }
            }));
            reindex.set_hello_listener_id(lid);
            let me = Arc::downgrade(self);
            self.supervisor.on_hello_received(Arc::new(move |h| {
                let Some(me) = me.upgrade() else { return };
                match h.nsfw_head {
                    Some(false) => me.filter_model_lacking(),
                    Some(true) => me.filter_model_spare(),
                    None => {}
                }
            }));
            let me = Arc::downgrade(self);
            self.supervisor.set_on_filter_missing(Arc::new(move || {
                if let Some(me) = me.upgrade() {
                    me.filter_model_lacking();
                }
            }));
            if let Some(h) = self.supervisor.hello() {
                reindex.on_hello(&h);
            }
        }
        {
            let thumbs = self.thumbs.clone();
            let sched = Arc::downgrade(&scheduler);
            reindex.set_on_picture(
                Arc::new(move |id: &str| {
                    if let Some(sc) = sched.upgrade() {
                        let _ = sc.remove(&HashSet::from([id.to_string()]));
                    }
                }),
                Arc::new(move || thumbs.clear_cache()),
            );
        }
        {
            let rx_weak = Arc::downgrade(&reindex);
            scheduler.set_on_space_ensured(Arc::new(move || {
                if let Some(rx) = rx_weak.upgrade() {
                    rx.on_space_changed();
                }
            }));
            let me = Arc::downgrade(self);
            scheduler.set_on_job_done(Arc::new(move |id: &str| {
                if let Some(rt) = me.upgrade().and_then(|h| h.gate_rt()) {
                    rt.capture_checked(id);
                }
            }));
        }
        *self.reindex.lock().unwrap_or_else(|e| e.into_inner()) = Some(reindex.clone());

        let core_for_kf = self.core.clone();
        let me_for_kf_s = Arc::downgrade(self);
        let me_for_kf_stored = Arc::downgrade(self);
        let pipeline = KeyframePipeline::new(
            Arc::new(move || core_for_kf.store().map(|st| st as Arc<dyn KeyframeStore>)),
            Arc::new(move || {
                me_for_kf_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            }),
            Arc::new(move |meta| {
                if let Some(h) = me_for_kf_stored.upgrade() {
                    h.on_capture_stored(meta);
                }
            }),
            Some(Arc::new(WorkerKeyframeReader::new(self.worker.clone()))),
            Some(self.redactions.clone()),
            None,
        );
        pipeline.set_sampler(Some(self.sampler.clone()));
        pipeline.set_budget(&self.settings().budget);
        pipeline.set_ocr_installed(self.ocr_manifest_present(&self.core.settings().current()));
        self.hide_unread_screens(&pipeline);
        *self.keyframes.lock().unwrap_or_else(|e| e.into_inner()) = Some(pipeline.clone());

        let core_for_tr = self.core.clone();
        let me_for_tr_s = Arc::downgrade(self);
        let me_for_tr_stored = Arc::downgrade(self);
        let transcriber = Arc::new(Transcriber::new(
            self.worker.clone(),
            Arc::new(move || core_for_tr.store().map(|st| st as Arc<dyn AudioStore>)),
            Arc::new(move || {
                me_for_tr_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            }),
            Arc::new(move || {
                if let Some(h) = me_for_tr_stored.upgrade() {
                    *h.stats_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    if let Some(sc) = h.scheduler() {
                        sc.signal();
                    }
                }
            }),
        ));
        *self.transcriber.lock().unwrap_or_else(|e| e.into_inner()) = Some(transcriber);

        let me_for_desc_s = Arc::downgrade(self);
        let core_for_desc = self.core.clone();
        let pipe_for_desc = Arc::downgrade(&pipeline);
        let describe_redactor = Arc::new(AgentDescribeRedactor::new(
            Arc::new(WorkerKeyframeReader::new(self.worker.clone())),
            Arc::new(move || {
                me_for_desc_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            }),
            Some(Arc::new(move || {
                core_for_desc
                    .store()
                    .map(|st| st as Arc<dyn KeyframeBlobStore>)
            })),
            Some(Arc::new(move || {
                pipe_for_desc
                    .upgrade()
                    .map(|p| p.ocr_wait())
                    .unwrap_or(KeyframePipeline::OCR_TIMEOUT)
            })),
        ));
        self.core.set_describe_redactor(Some(describe_redactor));

        let me_for_guard_s = Arc::downgrade(self);
        let me_for_guard_lock = Arc::downgrade(self);
        let me_for_guard_bounds = Arc::downgrade(self);
        let guard = GuardrailService::new(
            move || {
                me_for_guard_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            },
            move || {
                me_for_guard_lock
                    .upgrade()
                    .is_some_and(|h| h.session_locked.load(Ordering::Acquire))
            },
            move || {
                me_for_guard_bounds
                    .upgrade()
                    .and_then(|h| h.capture())
                    .map(|c| c.monitor_bounds())
                    .unwrap_or_default()
            },
            &self.opt.install_dir,
        );
        {
            let me = Arc::downgrade(self);
            guard.on_foreground_changed(Arc::new(move |_| {
                if let Some(h) = me.upgrade()
                    && let Some(c) = h.capture()
                {
                    c.on_foreground_changed();
                }
            }));
        }
        if let Some(rt) = self.gate_rt() {
            let rt = Arc::downgrade(&rt);
            let me = Arc::downgrade(self);
            let g_weak = Arc::downgrade(&guard);
            guard.on_foreground_changed(Arc::new(move |info| {
                if let (Some(rt), Some(w), Some(h), Some(g)) = (rt.upgrade(), info, me.upgrade(), g_weak.upgrade()) {
                    rt.event(crate::host::gate::GateEvent::AppSwitch {
                        app: w.process_name().to_string(),
                        title: crate::host::gate_host::app_switch_title(&g.current(2_000), w, &h.settings().privacy),
                    });
                }
            }));
        }
        {
            let g_weak = Arc::downgrade(&guard);
            window.set_on_foreground_changed(Arc::new(move || {
                if let Some(g) = g_weak.upgrade() {
                    g.on_foreground_event();
                }
            }));
            let g_weak = Arc::downgrade(&guard);
            window.set_on_window_shown(Arc::new(move |hwnd| {
                if let Some(g) = g_weak.upgrade() {
                    g.on_window_shown(hwnd);
                }
            }));
        }
        *self.guard.lock().unwrap_or_else(|e| e.into_inner()) = Some(guard.clone());

        {
            let me = Arc::downgrade(self);
            let pg = self.core.on_purged(move |n| {
                if let Some(h) = me.upgrade() {
                    h.on_purged(n);
                }
            });
            *self.purged_guard.lock().unwrap_or_else(|e| e.into_inner()) = Some(pg);
        }

        {
            let me = Arc::downgrade(self);
            self.core.backup().set_rules_off(super::gate::model::all_rules_off);
            self.core.backup().set_listener(move |e| {
                if let Some(h) = me.upgrade() {
                    h.on_backup(&e);
                }
            });
            self.note_restored();
        }

        let embedder = Arc::new(QueryEmbedderImpl::new(self.worker.clone()));
        self.core
            .start_pipes(self.clone(), embedder, self.thumbs.clone());

        if !s.capture.consented {
            self.pause.set("consent", None);
        }
        self.pause.set("keylocked", None);

        {
            let me = self.clone();
            let _ = thread::Builder::new()
                .name("BetterRecall.OpenStore".to_string())
                .spawn(move || me.open_store_loop());
        }

        {
            let me = Arc::downgrade(self);
            self.pause.on_changed(move || {
                if let Some(h) = me.upgrade()
                    && let Some(c) = h.capture()
                {
                    c.apply_settings();
                }
            });
        }
        {
            let me = Arc::downgrade(self);
            self.pause.on_changed(move || {
                if let Some(h) = me.upgrade() {
                    let was_paused = h.audio_paused_at.load(Ordering::Acquire) != 0;
                    if !h.audio_pause(tick_count64()).0 && was_paused {
                        h.sync_audio_sources_async();
                    }
                }
            });
        }
        self.pause.on_expired(|r| {
            if r == "user" || r == "ipc" {
                AgentLog::info(&format!("resumed ({r} pause ended)"));
            }
        });

        if session_locked_now() == Some(true) {
            AgentLog::info("session is locked at start");
            self.on_session_changed(WTS_SESSION_LOCK);
        }

        guard.start();
        scheduler.start();
        reindex.start_thread();

        let core_for_storage = self.core.clone();
        let me_for_storage_s = Arc::downgrade(self);
        let home_for_storage = self.opt.home.clone();
        let storage = Arc::new(StorageGuard::new(
            move || {
                core_for_storage
                    .store()
                    .map(|st| st as Arc<dyn StorageStore>)
            },
            move || {
                me_for_storage_s
                    .upgrade()
                    .map(|h| h.settings())
                    .unwrap_or_default()
            },
            move || StorageGuard::free_bytes_of(&home_for_storage),
        ));
        *self.storage.lock().unwrap_or_else(|e| e.into_inner()) = Some(storage);

        self.spawn_periodic_timers();
        self.sync_auto_updater();

        if self.opt.autostart
            && StartupRegistration::is_installed(&self.opt.install_dir, &self.opt.home)
            && let Err(e) = StartupRegistration::register(&self.opt.install_dir)
        {
            AgentLog::warn_err("startup registration", &e);
        }
        if s.capture.consented {
            self.start_capture();
        }
        if ui_due_at_start(
            s.ui.start_minimized,
            s.capture.consented,
            STARTED_BY_SETUP.load(Ordering::Acquire),
            &s.ui.onboarded,
            env!("CARGO_PKG_VERSION"),
        ) || SHOW_UI_AT_START.load(Ordering::Acquire)
        {
            UiLauncher::start(&self.opt.install_dir, &InstallLayout::UI_SHOW_HOME);
        }

        {
            let stop_pair = self.timer_stop.clone();
            if let Ok(h) = thread::Builder::new()
                .name("BetterRecall.DiagMark".to_string())
                .spawn(move || {
                    let (lock, cv) = &*stop_pair;
                    let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *g {
                        return;
                    }
                    let (g2, _) = cv
                        .wait_timeout(g, Duration::from_secs(15))
                        .unwrap_or_else(|e| e.into_inner());
                    if !*g2 {
                        Diagnostics::mark();
                    }
                })
            {
                self.timers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(h);
            }
        }

        AgentLog::info("agent running");
        window.pump();
        self.loop_ended.store(true, Ordering::Release);
        AgentLog::info("message loop ended");
        Ok(())
    }

    pub fn set_early_keys(&self, keys: Option<crate::host::early_keys::EarlyKeys>) {
        *self.early_keys.lock().unwrap_or_else(|e| e.into_inner()) = keys;
    }

    #[doc(hidden)]
    pub fn take_early_keys(self: &Arc<Self>, pressed: &[&str]) {
        for name in pressed {
            match *name {
                "pause" => self.pause(None, "user"),
                // PRIVACY: this press can be minutes old and its message was never seen, so it locks but does not count as the first of two presses that delete.
                "panic" => {
                    self.hold_now("panic");
                    let me = self.clone();
                    self.run_act(move || {
                        me.panic_lock();
                        me.panic_notify("BetterRecall is locked and capture is paused.");
                    });
                }
                key => self.on_hotkey(key),
            }
        }
    }

    // PRIVACY: the panic, lock and pause keys and the tray work until the last moment of this process: the loop of the window runs on while everything else stops, and what they set is on disk before the process ends.
    pub fn wind_down(self: &Arc<Self>, work: impl Fn() + Send + Sync + 'static) {
        let Some(window) = self.window.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            work();
            self.finish_last_acts();
            return;
        };
        self.loop_ended.store(true, Ordering::Release);
        window.keep_keys_only();
        let (work, over) = (Arc::new(work), Arc::new(AtomicBool::new(false)));
        let end = LoopEnd { over: over.clone(), window: window.clone() };
        let (work_bg, me) = (work.clone(), self.clone());
        let spawned = thread::Builder::new().name("BetterRecall.WindDown".to_string()).spawn(move || {
            let _end = end;
            work_bg();
            me.finish_last_acts();
            me.end_if_the_loop_hangs();
        });
        if let Err(e) = spawned {
            AgentLog::warn_err("wind down", &e.to_string());
            work();
            self.finish_last_acts();
        } else {
            while !over.load(Ordering::Acquire) {
                window.pump();
            }
        }
        self.window.lock().unwrap_or_else(|e| e.into_inner()).take();
        window.dispose();
        self.finish_last_acts();
    }

    // LOCK: the watchdog of a quit ends with the first loop, so a key or a menu that blocks the window thread now must not keep the process alive.
    fn end_if_the_loop_hangs(self: &Arc<Self>) {
        let (Some(window), me) = (self.window.lock().unwrap_or_else(|e| e.into_inner()).clone(), Arc::downgrade(self)) else {
            return;
        };
        let _ = thread::Builder::new().name("BetterRecall.LastWatch".to_string()).spawn(move || {
            thread::sleep(Duration::from_secs(10));
            if window.handle() == 0 {
                return;
            }
            AgentLog::error("quit: the window did not end; the process ends now");
            if let Some(h) = me.upgrade() {
                h.finish_last_acts();
            }
            AgentLog::flush();
            if let Some(hook) = me.upgrade().and_then(|h| h.exit_hook.lock().unwrap_or_else(|e| e.into_inner()).take()) {
                hook();
            }
            std::process::exit(0);
        });
    }

    fn quitting(&self) -> bool {
        self.quit_requested_at.load(Ordering::Acquire) != 0 || self.loop_ended.load(Ordering::Acquire)
    }

    fn finish_last_acts(&self) {
        let acts: Vec<_> = self.last_acts.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        if !acts.is_empty() {
            run_bounded("last keys", Duration::from_secs(5), move || {
                for a in acts {
                    let _ = a.join();
                }
            });
        }
    }

    #[doc(hidden)]
    pub fn set_window_for_test(&self, window: Arc<MessageWindow>) {
        *self.window.lock().unwrap_or_else(|e| e.into_inner()) = Some(window);
    }

    fn spawn_periodic_timers(self: &Arc<Self>) {
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.NerChoiceAtStart".to_string())
            .spawn(move || me.ensure_ner_choice());
        let mut list = self.timers.lock().unwrap_or_else(|e| e.into_inner());
        list.push(self.spawn_timer(
            "BetterRecall.StatusTimer",
            Duration::from_secs(1),
            Duration::from_secs(1),
            |h| h.status_tick(),
        ));
        list.push(self.spawn_timer(
            "BetterRecall.GpuYieldTimer",
            Duration::from_secs(5),
            Duration::from_secs(5),
            |h| h.gpu_yield_tick(),
        ));
        list.push(self.spawn_timer(
            "BetterRecall.MaintenanceTimer",
            Duration::from_secs(3600),
            Duration::from_secs(3600),
            |h| h.maintenance(),
        ));
        list.push(self.spawn_timer(
            "BetterRecall.BackupTimer",
            Duration::from_secs(60),
            Duration::from_secs(60),
            |h| h.backup_tick(),
        ));
        list.push(self.spawn_timer(
            "BetterRecall.OsIntegrityTimer",
            Duration::from_secs(20),
            Duration::from_secs(3600),
            |h| h.os_integrity_tick(),
        ));
        list.push(self.spawn_timer(
            "BetterRecall.StorageTimer",
            Duration::from_secs(5),
            Duration::from_secs(30),
            |h| {
                h.retry_owed_purges();
                h.tell_months_set_aside();
                h.storage_check();
                h.text_index_step();
            },
        ));
        list.push(self.spawn_timer(
            "BetterRecall.DiagTimer",
            Duration::from_secs(10),
            Duration::from_secs(60),
            |h| {
                h.diag_tick();
                h.retry_failed_hotkeys();
            },
        ));
        list.push(self.spawn_timer(
            "BetterRecall.OcrAutoFetchTimer",
            Duration::from_secs(5),
            Duration::from_secs(15),
            |h| {
                if h.is_first_run_done() {
                    h.start_model_fetches();
                    h.maybe_auto_fetch_ocr();
                }
                h.check_ocr_drop_balloon();
            },
        ));
        list.push(self.spawn_timer(
            "BetterRecall.UsageTimer",
            Duration::from_secs(60),
            Duration::from_secs(60),
            |h| h.usage_tick(),
        ));
    }

    fn is_first_run_done(&self) -> bool {
        let s = self.settings();
        let mut used = self.created_at.elapsed();
        if s.capture.consented && s.ui.onboarded.is_empty() {
            used = time_in_use(used, self.store_stats().oldest, Utc::now());
        }
        first_run_done(s.capture.consented, &s.ui.onboarded, used)
    }

    fn start_model_fetches(self: &Arc<Self>) {
        if self.model_fetches_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let rest = self.models_to_finish.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(plan) = rest {
            let me = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("update-models".into())
                .spawn(move || {
                    if me.finish_update_models(plan) {
                        me.start_other_model_fetches();
                    }
                });
            return;
        }
        self.start_other_model_fetches();
    }

    fn start_other_model_fetches(self: &Arc<Self>) {
        if self.cts.token().is_cancelled() {
            return;
        }
        if let Some(target) = self.edition_download_target() {
            let me = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("edition-models".into())
                .spawn(move || me.download_edition_set(target));
        }
        {
            let me = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("ocr-scripts".into())
                .spawn(move || {
                    if me.cts.token().wait_timeout(Duration::from_secs(90)) {
                        return;
                    }
                    me.fetch_missing_ocr_scripts();
                });
        }
        {
            self.start_filter_fetch();
        }
    }

    fn usage_tick(self: &Arc<Self>) {
        if br_core::Log::level() != br_core::LogLevel::Debug {
            return;
        }
        let cur = br_contracts::usage::sample_process(std::process::id());
        let private_mb = cur.private_mb;
        let mut prev = self.usage_prev.lock().unwrap_or_else(|e| e.into_inner());
        AgentLog::debug(&br_contracts::usage::format_process_usage(
            "agent",
            &cur,
            prev.as_ref(),
        ));
        *prev = Some(cur);
        drop(prev);

        let thumbs_bytes = self.thumbs.cache().bytes();
        let thumbs_cap_mb = self.core.settings().current().keyframes.thumb_cache_mb;
        let (index_rows, index_bytes) = self
            .store()
            .map_or((0, 0), |s| (s.index().count(), s.index().memory_bytes()));
        let (sched_q, sched_bytes) = self
            .scheduler()
            .map_or((0, 0), |sc| (sc.queued(), sc.queued_bytes()));
        let cap_ref = self.capture.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let ring_committed = cap_ref.as_ref().map_or(0, |c| c.replay_ring_bytes());
        let audio_ring = cap_ref.as_ref().map_or(0, |c| c.audio_ring_bytes());
        AgentLog::debug(&format!(
            "agent mem parts: thumbs={thumbs_bytes} (cap {thumbs_cap_mb}) index_rows={index_rows} index_bytes={index_bytes} sched_queue={sched_q}/{sched_bytes} ring_committed={ring_committed} audio_ring={audio_ring} heap_private={private_mb}"
        ));
    }

    fn own_gpu_pids(me: &Weak<Self>) -> Vec<u32> {
        let mut own = vec![std::process::id()];
        if let Some(pid) = me.upgrade().and_then(|h| h.memory_report_worker_pid()) {
            own.push(pid);
        }
        own
    }

    pub(crate) fn memory_report_worker_pid(&self) -> Option<u32> {
        self.supervisor
            .is_running()
            .then(|| self.supervisor.pid())
            .filter(|&p| p != 0)
    }

    fn is_side_window(&self, pid: u32) -> bool {
        self.side_windows.holds(pid) || br_contracts::process_args::is_side_window(pid)
    }

    pub(crate) fn memory_report_ui_pids(&self) -> Vec<u32> {
        let ui = *self.hello_owner.lock().unwrap_or_else(|e| e.into_inner());
        let owner = ui
            .filter(|&(h, p)| p > 0 && window_pid(h) == Some(p as u32))
            .map(|(_, p)| p as u32)
            .filter(|&p| !self.is_side_window(p));
        let last = self.last_ui_pid.load(Ordering::Acquire);
        owner
            .or_else(|| (last != 0 && is_ui_process(last)).then_some(last))
            .into_iter()
            .collect()
    }

    fn diag_tick(self: &Arc<Self>) {
        use crate::host::diag_log;
        let limits = diag_log::ResourceLimits::from_settings(&self.settings());
        let mem = diag_log::memory_report(
            self.memory_report_worker_pid(),
            &self.memory_report_ui_pids(),
        );
        let (first, lines, mem_line) = {
            let mut g = self
                .resource_monitor
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let first = g.1.is_none();
            let r = diag_log::sample(&self.opt.home, &mut g.1, &mem);
            let now = std::time::Instant::now();
            let lines = if first {
                Vec::new()
            } else {
                g.0.check(r, limits, now)
            };
            (first, lines, g.0.memory_line(&mem, now))
        };
        for l in lines {
            AgentLog::warn(&l);
        }
        if let Some(l) = mem_line {
            AgentLog::info(&l);
        }
        let drops_line = {
            let counts = self
                .keyframes()
                .map(|k| k.drop_counts())
                .unwrap_or_default();
            let nsfw = self.scheduler().map_or(0, |sc| sc.dropped() as i64);
            let behind_secs = self
                .capture()
                .map_or(0, |c| c.replay_text_behind_secs());
            let cur = DropLogSnapshot {
                unchecked: counts.unchecked,
                ocr_timeouts: counts.ocr_timeouts,
                nsfw,
                worker_busy: counts.worker_busy,
                superseded: counts.superseded,
                held_total: counts.held_total,
                hold_recovered: counts.hold_recovered,
                replay_text_behind_secs: behind_secs,
                near_duplicates: self.keyframes().map_or(0, |k| k.skipped_behind()),
            };
            let mut st = self
                .last_drops_log
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.0.elapsed() >= Duration::from_secs(600) {
                let line = capture_drops_log_line(&st.1, &cur);
                *st = (Instant::now(), cur);
                let bcur = BacklogLogSnapshot {
                    keeps: self.keyframes().map(|k| k.keep_reasons()).unwrap_or_default(),
                    index: self.scheduler().map(|sc| sc.backlog_counts()).unwrap_or_default(),
                };
                let mut bprev = self
                    .last_backlog_log
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let bline = index_backlog_log_line(
                    &bprev,
                    &bcur,
                    crate::scheduling::embedding_scheduler::index_behind(),
                );
                *bprev = bcur;
                drop(bprev);
                let tcur = crate::native::own_thread_cpu();
                let mut tprev = self
                    .last_thread_cpu
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let tline = crate::native::thread_cpu_log_line(
                    &tprev.1,
                    &tcur,
                    tprev.0.elapsed().as_secs_f64(),
                    10,
                );
                *tprev = (Instant::now(), tcur);
                (line, bline, tline)
            } else {
                (None, None, None)
            }
        };
        if let Some(l) = drops_line.0 {
            AgentLog::info(&l);
        }
        if let Some(l) = drops_line.1 {
            AgentLog::info(&l);
        }
        if let Some(l) = drops_line.2 {
            AgentLog::info(&l);
        }
        if first {
            AgentLog::info(&diag_log::system_line(
                &self.opt.home,
                br_core::ipc::command_processor::CommandProcessor::APP_VERSION,
            ));
            for l in diag_log::config_lines(&self.settings()) {
                AgentLog::info(&l);
            }
        }
    }

    fn os_integrity_tick(self: &Arc<Self>) {
        if !self.settings().security.os_integrity {
            return;
        }
        if self.os_integrity.run_if_due() {
            self.raise_status(true);
        }
    }

    fn spawn_timer(
        self: &Arc<Self>,
        name: &str,
        initial: Duration,
        period: Duration,
        tick: fn(&Arc<Self>),
    ) -> JoinHandle<()> {
        let weak = Arc::downgrade(self);
        let stop_pair = self.timer_stop.clone();
        let timer_name = name.to_string();
        thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let mut wait = initial;
                loop {
                    let (lock, cv) = &*stop_pair;
                    let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *g {
                        return;
                    }
                    let (g2, _) = cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner());
                    if *g2 {
                        return;
                    }
                    drop(g2);
                    let Some(h) = weak.upgrade() else { return };
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        tick(&h);
                    }));
                    if let Err(e) = res {
                        let msg = if let Some(s) = e.downcast_ref::<&str>() {
                            *s
                        } else if let Some(s) = e.downcast_ref::<String>() {
                            s.as_str()
                        } else {
                            "unknown panic"
                        };
                        AgentLog::warn(&format!("timer {timer_name} panicked: {msg}"));
                    }
                    wait = period;
                }
            })
            .expect("spawn timer thread")
    }

    #[doc(hidden)]
    pub fn spawn_timer_for_test(
        self: &Arc<Self>,
        name: &str,
        initial: Duration,
        period: Duration,
        tick: fn(&Arc<Self>),
    ) -> JoinHandle<()> {
        self.spawn_timer(name, initial, period, tick)
    }

    fn open_store_loop(self: &Arc<Self>) {
        let ct = self.cts.token();
        loop {
            if ct.is_cancelled() {
                return;
            }
            let sw = Instant::now();
            match self.core.open_store(&ct) {
                Ok(()) => {
                    AgentLog::info(&format!(
                        "store open in {} ms ({})",
                        sw.elapsed().as_millis(),
                        self.core.keys().protection()
                    ));
                    self.on_store_open();
                    return;
                }
                Err(StoreError::Cancelled) => return,
                Err(StoreError::KeyLost(msg)) => {
                    AgentLog::error_err("store open failed", &msg);
                    *self
                        .key_lost_detail
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(msg);
                    self.pause.set("keylost", None);
                    self.pause.clear("keylocked");
                    self.raise_status(true);
                    return;
                }
                // PRIVACY: nothing is tried again and nothing is touched; the history waits for a newer app or for "Delete everything".
                Err(e @ StoreError::NewerIndex { history, .. }) => {
                    AgentLog::error_err("store open failed", &e.to_string());
                    *self
                        .key_lost_detail
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = history.is_none().then(|| br_contracts::HISTORY_UNREADABLE.to_string());
                    self.pause.set(PAUSE_HISTORY_NEWER, None);
                    self.pause.clear("keylocked");
                    self.pause.clear("storeerror");
                    self.raise_status(true);
                    return;
                }
                Err(e) => {
                    AgentLog::error_err("store open failed", &e.to_string());
                    *self
                        .key_lost_detail
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = match e {
                        StoreError::NoSpace(mb) => Some(format!("no-space:{mb}")),
                        _ => None,
                    };
                    self.pause.set("storeerror", None);
                    self.pause.clear("keylocked");
                    self.raise_status(true);
                    let (lock, cv) = &*self.timer_stop;
                    let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *g || ct.is_cancelled() {
                        return;
                    }
                    let _ = cv.wait_timeout(g, Duration::from_secs(30));
                }
            }
        }
    }

    fn on_store_open(&self) {
        let mut done = self.store_open_done.lock().unwrap_or_else(|e| e.into_inner());
        self.store_open_steps(&mut done);
    }

    fn store_open_steps(&self, done: &mut Weak<EncryptedStore>) -> bool {
        let first = self.store().is_none_or(|store| first_time_for(done, &store));
        if first {
            self.reconcile_settings_guard();
        }
        self.pause.clear("keylocked");
        self.pause.clear("storeerror");
        self.pause.clear("keylost");
        self.pause.clear(PAUSE_HISTORY_NEWER);
        *self
            .key_lost_detail
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        if !first {
            self.raise_status(true);
            return false;
        }
        let _ = self.core.keys().check_tpm_health();
        if !self.pause.has("mcp")
            && let Some(st) = self.core.store()
            && let Err(e) = st.end_pause_spans(Utc::now())
        {
            AgentLog::warn_err("ending stale pause spans", &e.to_string());
        }
        self.queue_vectorless_screens_in_full();
        *self
            .last_tpm_health_check
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Utc::now());
        let worker = self.worker.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.Prewarm".to_string())
            .spawn(move || {
                let _ = worker.prewarm(&CancelToken::none());
            });
        self.gate_start();
        self.maintenance_beside();
        if let Some(sc) = self.scheduler() {
            sc.signal();
        }
        self.raise_status(true);
        true
    }

    fn start_capture(self: &Arc<Self>) {
        if self.capture_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let s = self.settings();
        let lock_mem = s.security.memory_isolation;
        if lock_mem {
            self.raise_working_set_floor(&s);
        }
        if let Some(guard) = self.guard() {
            let me_pg = Arc::downgrade(self);
            guard.set_probes_paused(move || {
                me_pg.upgrade().is_none_or(|h| {
                    Self::guard_probes_paused(&h.settings(), &h.pause, h.store().is_some())
                })
            });
            let me_s = Arc::downgrade(self);
            let me_kf = Arc::downgrade(self);
            let me_rp = Arc::downgrade(self);
            let pause_samples = self.pause.clone();
            let me_pc = Arc::downgrade(self);
            let me_sm = Arc::downgrade(self);
            let cap = CaptureService::with_options(
                Arc::new(move || me_s.upgrade().map(|h| h.settings()).unwrap_or_default()),
                Arc::new(move || {
                    me_kf.upgrade().is_none_or(|h| {
                        let st = h.settings();
                        h.pause.keyframes_paused()
                            || h.store().is_none()
                            || !st.capture.enabled
                            || !st.capture.consented
                    })
                }),
                Arc::new(move || {
                    me_rp.upgrade().is_none_or(|h| {
                        let st = h.settings();
                        Self::should_pause_replay(
                            &h.pause,
                            st.replay.during_fullscreen,
                            h.store().is_some(),
                            st.capture.consented,
                        )
                    })
                }),
                guard,
                self.keyframes(),
                Some(self.redactions.clone()),
                CaptureServiceOptions {
                    lock_memory: lock_mem,
                    samples_paused: Some(Arc::new(move || pause_samples.continuous_paused(true))),
                    perf_context: Some(Arc::new(move || {
                        me_pc.upgrade().map(|h| h.core.settings().perf_context()).unwrap_or_default()
                    })),
                    monitor_selection_file: Some(self.opt.home.join(MonitorSelection::FILE_NAME)),
                    loopback: Some(self.loopback.clone()),
                    session_meter: Some(Arc::new(move || {
                        me_sm.upgrade().map(|h| h.shared_session_meter())
                    })),
                },
            );
            *self.capture.lock().unwrap_or_else(|e| e.into_inner()) = Some(cap.clone());
            cap.start();
        }
        ImageCodec::preload();
        self.sync_audio_sources_async();

        let me = Arc::downgrade(self);
        let stop_pair = self.timer_stop.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.LateIsolation".to_string())
            .spawn(move || {
                let (lock, cv) = &*stop_pair;
                let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                if *g {
                    return;
                }
                let (g2, _) = cv
                    .wait_timeout(g, Duration::from_secs(8))
                    .unwrap_or_else(|e| e.into_inner());
                if *g2 {
                    return;
                }
                drop(g2);
                let Some(h) = me.upgrade() else { return };
                h.late_isolation_due.store(true, Ordering::Release);
                h.apply_late_isolation();
            });
    }

    fn raise_working_set_floor(&self, s: &Settings) {
        let outputs = if s.replay.enabled && s.replay.layout.eq_ignore_ascii_case("perMonitor") {
            crate::capture::gpu_devices::GpuDevices::outputs().len() as i32
        } else {
            1
        };
        MemoryIsolation::reserve_replay(crate::replay::ReplayEngine::reserve_bytes(
            s,
            outputs,
            &self.core.settings().perf_context(),
        ));
    }

    fn apply_late_isolation(&self) {
        if !self.late_isolation_due.load(Ordering::Acquire)
            || !self.settings().security.memory_isolation
            || self.late_isolation_done.swap(true, Ordering::AcqRel)
        {
            return;
        }
        if let Err(e) = EncryptedStore::warm_native_callbacks() {
            AgentLog::warn_err("sqlite callback warm-up", &e.to_string());
        }
        let acg = std::env::var("BETTERRECALL_NO_ACG").as_deref() != Ok("1");
        MemoryIsolation::apply_late(acg);
    }

    fn turn_on_memory_isolation(&self, s: &Settings) {
        if !self.early_isolation_done.swap(true, Ordering::AcqRel) {
            MemoryIsolation::apply_early(&self.opt.install_dir);
        }
        let capture = self.capture.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(cap) = capture {
            self.raise_working_set_floor(s);
            cap.set_lock_memory(true);
        }
        self.apply_late_isolation();
    }

    fn sync_audio_sources_async(self: &Arc<Self>) {
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.AudioSync".to_string())
            .spawn(move || me.sync_audio_sources());
    }

    fn shared_session_meter(self: &Arc<Self>) -> Arc<SessionMeter> {
        let mut slot = self.session_meter.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = slot.upgrade() {
            return m;
        }
        let me_p = Arc::downgrade(self);
        let own = crate::native::current_process_id();
        let me_d = me_p.clone();
        let m = SessionMeter::start(
            Arc::new(move |pid| {
                pid == own
                    || me_p
                        .upgrade()
                        .and_then(|h| h.memory_report_worker_pid())
                        == Some(pid)
            }),
            Arc::new(move |exe, name, host| {
                me_d.upgrade().is_some_and(|h| {
                    crate::guardrails::GuardrailPolicy::is_denied_sound(
                        exe,
                        name,
                        host,
                        &h.settings().privacy,
                    )
                })
            }),
        );
        *slot = Arc::downgrade(&m);
        m
    }

    pub const AUDIO_PAUSE_CLOSE_MS: i64 = 10_000;

    pub fn audio_pause_state(paused_at: &AtomicI64, paused: bool, now_ms: i64) -> (bool, bool) {
        if !paused {
            paused_at.store(0, Ordering::Release);
            return (false, false);
        }
        let now = now_ms.max(1);
        let since = match paused_at.compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => now,
            Err(at) => at,
        };
        (true, now - since >= Self::AUDIO_PAUSE_CLOSE_MS)
    }

    fn audio_pause(&self, now_ms: i64) -> (bool, bool) {
        Self::audio_pause_state(&self.audio_paused_at, self.pause.transcripts_paused(), now_ms)
    }

    // PRIVACY: a pause or lock that lasts closes the microphone and loopback streams and rests the session meter; the meter wakes before any stream opens again.
    fn sync_audio_pause(&self, paused: bool, close: bool, now_ms: i64) {
        let meter = self
            .session_meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade();
        if close {
            self.loopback.set_suspended(true, now_ms);
            if let Some(m) = meter {
                m.set_idle(true);
            }
        } else if !paused {
            if let Some(m) = meter {
                m.set_idle(false);
            }
            self.loopback.set_suspended(false, now_ms);
        }
    }

    fn drop_finished_audio(&self) {
        let done: Vec<Arc<TranscriptSource>> = {
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            let (done, busy) = std::mem::take(&mut st.finishing)
                .into_iter()
                .partition(|s| Arc::strong_count(s) == 1);
            st.finishing = busy;
            done
        };
        drop(done);
    }

    fn sync_audio_sources(self: &Arc<Self>) {
        if !self.capture_started.load(Ordering::Acquire) {
            return;
        }
        let _sync = self.audio_sync.lock().unwrap_or_else(|e| e.into_inner());
        let Some(guard) = self.guard() else {
            return;
        };
        let Some(transcriber) = self
            .transcriber
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let s = self.settings();
        let want_system = s.audio.system && s.capture.consented;
        let want_mic = s.audio.mic && s.capture.consented;
        let now = tick_count64();
        let (paused, close) = self.audio_pause(now);
        let hub_paused = self.pause.continuous_paused(true);
        self.sync_audio_pause(hub_paused, close && hub_paused, now);

        let mut to_stop = Vec::new();
        let mut to_finish = Vec::new();
        let (open_system, open_mic) = {
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            if st.mic_audio.as_ref().is_some_and(|m| m.mic_lost()) {
                AgentLog::info("microphone lost, reopening");
                to_stop.extend(st.mic_audio.take());
            }
            to_stop.extend(st.take_unwanted(want_system, want_mic));
            if close {
                to_finish.extend(st.system_audio.take());
                to_finish.extend(st.mic_audio.take());
                st.finishing.extend(to_finish.iter().cloned());
                st.system_retry.succeeded();
                st.mic_retry.succeeded();
                st.system_no_device = false;
                st.mic_no_device = false;
            }
            (
                want_system && !paused && st.system_audio.is_none() && st.system_retry.due(now),
                want_mic && !paused && st.mic_audio.is_none() && st.mic_retry.due(now),
            )
        };
        for old in to_stop {
            old.stop();
        }
        if !to_finish.is_empty() {
            AgentLog::info("audio streams closed while paused");
        }
        for old in to_finish {
            old.finish();
        }

        let open = |name: &str, loopback: Option<Arc<LoopbackHub>>| {
            let me_s = Arc::downgrade(self);
            let pause_c = self.pause.clone();
            let g_c = guard.clone();
            TranscriptSource::new(
                name,
                loopback,
                Arc::new(move || me_s.upgrade().map(|h| h.settings()).unwrap_or_default()),
                Arc::new(move || pause_c.transcripts_paused()),
                Arc::new(move || g_c.audio_now()),
            )
        };
        let start = |src: &Arc<TranscriptSource>, thread_name: &str| {
            let tr = transcriber.clone();
            let src_bg = src.clone();
            let ct = self.cts.token();
            let _ = thread::Builder::new()
                .name(thread_name.to_string())
                .spawn(move || tr.run(src_bg, &ct));
        };

        if open_system {
            let res = open("system", Some(self.loopback.clone()));
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            match res {
                Ok(src) => {
                    src.set_session_meter(self.shared_session_meter());
                    start(&src, "BetterRecall.TranscribeSystem");
                    st.system_audio = Some(src);
                    st.system_retry.succeeded();
                }
                Err(e) => {
                    let next_s = st.system_retry.failed(now) / 1000;
                    AgentLog::warn_err(&format!("system audio (retry in {next_s} s)"), &e);
                }
            }
        }

        if open_mic {
            let res = open("mic", None);
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            match res {
                Ok(src) => {
                    start(&src, "BetterRecall.TranscribeMic");
                    st.mic_audio = Some(src);
                    st.mic_retry.succeeded();
                    if let Some(msg) = device_log_due(DeviceSource::Mic, st.mic_no_device, false) {
                        AgentLog::info(msg);
                    }
                    st.mic_no_device = false;
                }
                Err(e) => {
                    let next_s = st.mic_retry.failed(now) / 1000;
                    if e == NO_AUDIO_DEVICE {
                        if let Some(msg) =
                            device_log_due(DeviceSource::Mic, st.mic_no_device, true)
                        {
                            AgentLog::info(msg);
                        }
                        st.mic_no_device = true;
                    } else {
                        AgentLog::warn_err(&format!("microphone (retry in {next_s} s)"), &e);
                    }
                }
            }
        }
    }

    fn audio_needs_sync_now(&self, s: &Settings) -> bool {
        let (paused, close) = self.audio_pause(tick_count64());
        let hub_paused = self.pause.continuous_paused(true);
        let suspended = self.loopback.suspended();
        let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
        if paused {
            return (suspended && !hub_paused)
                || close && ((hub_paused && !suspended) || st.system_audio.is_some() || st.mic_audio.is_some());
        }
        if suspended {
            return true;
        }
        Self::audio_needs_sync(
            s.audio.system && s.capture.consented,
            st.system_audio.is_some(),
            s.audio.mic && s.capture.consented,
            st.mic_audio.is_some(),
            st.mic_audio.as_ref().is_some_and(|m| m.mic_lost()),
        )
    }

    fn audio_state(&self) -> AudioState {
        let (system_src, mic_src, mic_lost, no_output, no_mic) = {
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            if st.system_audio.is_some() {
                let devices = render_devices();
                if devices == RenderDevices::Unavailable && !st.device_list_note_logged {
                    st.device_list_note_logged = true;
                    AgentLog::info(DEVICE_LIST_UNAVAILABLE);
                }
                let none = devices.count() == Some(0);
                if let Some(msg) = device_log_due(DeviceSource::System, st.system_no_device, none)
                {
                    AgentLog::info(msg);
                }
                st.system_no_device = none;
            } else {
                st.system_no_device = false;
            }
            (
                st.system_audio.is_some(),
                st.mic_audio.is_some(),
                st.mic_audio.as_ref().is_some_and(|m| m.mic_lost()),
                st.system_no_device,
                st.mic_no_device,
            )
        };
        let mut a = Self::audio_state_with_devices(
            system_src,
            self.loopback.running(),
            mic_src,
            mic_lost,
            no_output,
            no_mic,
        );
        a.dropping = self.open_audio_sources().iter().any(|s| s.dropping());
        a.models_missing = !self.audio_models_ready_cached();
        a
    }

    fn audio_models_ready_cached(&self) -> bool {
        let now = tick_count64();
        let at = self.audio_models_checked_at.load(Ordering::Acquire);
        if at != i64::MIN && now.saturating_sub(at) < 60_000 {
            return self.audio_models_ok.load(Ordering::Acquire);
        }
        self.audio_models_ready()
    }

    pub fn audio_state_with_devices(
        system_src: bool,
        loopback_running: bool,
        mic_src: bool,
        mic_lost: bool,
        no_output_device: bool,
        no_mic_device: bool,
    ) -> AudioState {
        let base = Self::audio_state_of(system_src, loopback_running, mic_src, mic_lost);
        AudioState {
            system: base.system && !no_output_device,
            mic: base.mic && !no_mic_device,
            no_output_device,
            no_mic_device,
            ..AudioState::default()
        }
    }

    pub fn audio_state_of(
        system_src: bool,
        loopback_running: bool,
        mic_src: bool,
        mic_lost: bool,
    ) -> AudioState {
        AudioState {
            system: system_src && loopback_running,
            mic: mic_src && !mic_lost,
            ..AudioState::default()
        }
    }

    fn flush_audio(&self) {
        let (sys, mic) = {
            let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            (st.system_audio.clone(), st.mic_audio.clone())
        };
        if let Some(s) = sys {
            s.flush();
        }
        if let Some(m) = mic {
            m.flush();
        }
    }

    fn clear_audio(&self) {
        crate::host::gate_signals::clear();
        let sources: Vec<Arc<TranscriptSource>> = {
            let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            let open = st.system_audio.iter().chain(st.mic_audio.iter());
            open.chain(st.finishing.iter()).cloned().collect()
        };
        for s in sources {
            s.clear();
        }
    }

    fn flush_held_transcripts(&self) {
        if let Some(tr) = self
            .transcriber
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            tr.flush_held();
        }
    }

    fn stop_audio(&self) {
        let sources = {
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            let mut list = std::mem::take(&mut st.finishing);
            list.extend(st.system_audio.take());
            list.extend(st.mic_audio.take());
            list
        };
        for s in sources {
            s.stop();
        }
        self.loopback.stop();
    }

    pub fn replay_index_samples(
        sampler: &ReplaySampler,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        s: &Settings,
    ) -> Vec<crate::replay::Sample> {
        let sample_seconds = s.replay.sample_seconds.clamp(2, 60);
        ReplaySampler::drop_stale_masks(
            sampler.take(start, end, sample_seconds),
            sample_seconds,
            CaptureService::text_masks_needed(s),
        )
    }

    pub const REPLAY_STORE_RETRIES: u32 = 3;

    pub fn add_replay_frame_retrying(
        store: &EncryptedStore,
        f: &br_contracts::NewReplayFrame,
        retries: &mut u32,
    ) -> Result<String, StoreError> {
        loop {
            match store.add_replay_frame(f) {
                Err(e)
                    if *retries > 0 && e.is_temporary() && !matches!(e, StoreError::Disposed) =>
                {
                    *retries -= 1;
                    AgentLog::debug(&format!("replay frames: {e}, tried again"));
                    std::thread::sleep(Duration::from_secs(1));
                }
                r => return r,
            }
        }
    }

    fn index_replay_frames(&self, id: &str, end: DateTime<Utc>, duration_ms: i32) {
        let s = self.settings();
        if !s.replay.searchable {
            return;
        }
        let Some(store) = self.store() else {
            return;
        };
        let start = end - ChronoDuration::milliseconds(duration_ms as i64);
        let samples = Self::replay_index_samples(&self.sampler, start, end, &s);
        let mut n = 0usize;
        let mut retries = Self::REPLAY_STORE_RETRIES;
        for mut f in ReplaySampler::to_frames(id, start, duration_ms, &samples) {
            match Self::add_replay_frame_retrying(&store, &f, &mut retries) {
                Ok(_) => n += 1,
                Err(StoreError::PurgedWindow(_)) => {}
                Err(e) => AgentLog::warn_err("replay frames", &e.to_string()),
            }
            f.image.zeroize();
        }
        if n > 0
            && let Some(sc) = self.scheduler()
        {
            sc.signal();
        }
        AgentLog::info(&format!("replay {id}: {n} frames queued for search"));
    }

    pub const EMBEDDING_PAUSE_REASONS: [&'static str; 7] =
        ["consent", "keylocked", "keylost", "storeerror", PAUSE_HISTORY_NEWER, "panic", "bench"];

    pub fn embedding_paused(pause: &PauseController) -> bool {
        Self::EMBEDDING_PAUSE_REASONS.iter().any(|r| pause.has(r))
    }

    pub fn reindex_paused(pause: &PauseController) -> bool {
        Self::embedding_paused(pause) || pause.paused_by_request()
    }

    pub fn guard_probes_paused(st: &Settings, pause: &PauseController, store_open: bool) -> bool {
        let screens_off =
            pause.keyframes_paused() || !st.capture.enabled || !st.capture.consented;
        let replay_off = !st.replay.enabled
            || Self::should_pause_replay(
                pause,
                st.replay.during_fullscreen,
                store_open,
                st.capture.consented,
            );
        let audio_on = (st.audio.system || st.audio.mic) && !pause.transcripts_paused();
        screens_off && replay_off && !audio_on
    }

    pub fn should_pause_replay(
        pause: &PauseController,
        during_fullscreen: bool,
        store_open: bool,
        consented: bool,
    ) -> bool {
        pause.continuous_paused(during_fullscreen) || !store_open || !consented
    }

    pub fn audio_needs_sync(
        want_system: bool,
        system_open: bool,
        want_mic: bool,
        mic_open: bool,
        mic_lost: bool,
    ) -> bool {
        mic_lost || (want_mic && !mic_open) || (want_system && !system_open)
    }

    pub fn text_detection_turned_on(old: &Settings, s: &Settings) -> bool {
        let any_text = |p: &PrivacySettings| {
            p.redact_passwords
                || p.redact_cards
                || p.redact_ids
                || p.redact_birth_dates
                || p.redact_emails
                || p.redact_phones
                || p.redact_names
                || p.redact_addresses
        };
        if !s.ocr.enabled || !any_text(&s.privacy) {
            return false;
        }
        let a = &old.privacy;
        let b = &s.privacy;
        !old.ocr.enabled
            || (b.redact_passwords && !a.redact_passwords)
            || (b.redact_cards && !a.redact_cards)
            || (b.redact_ids && !a.redact_ids)
            || (b.redact_birth_dates && !a.redact_birth_dates)
            || (b.redact_emails && !a.redact_emails)
            || (b.redact_phones && !a.redact_phones)
            || (b.redact_names && !a.redact_names)
            || (b.redact_addresses && !a.redact_addresses)
            || (b.require_text_recognition && !a.require_text_recognition)
    }

    fn text_reader_changed(old: &Settings, s: &Settings) -> bool {
        s.ocr.enabled
            && (old.ocr.engine != s.ocr.engine
                || old.ocr.device != s.ocr.device
                || old.ocr.languages != s.ocr.languages
                || old.inference.laptop_mode != s.inference.laptop_mode)
    }

    // PRIVACY: password fields are blacked out in the replay without text recognition too.
    fn replay_got_stricter(old: &Settings, s: &Settings) -> bool {
        Self::text_detection_turned_on(old, s)
            || (s.privacy.redact_passwords && !old.privacy.redact_passwords)
    }

    // PRIVACY: a clip that was started before the older video turned black is thrown away and saved again.
    fn write_replay_clip(
        &self,
        save: impl Fn(&mut dyn std::io::Write) -> Result<i32, String>,
        ct: &CancelToken,
    ) -> Result<(DateTime<Utc>, String, PathBuf, bool, i32), AgentError> {
        let replays = self.replays();
        let mut tries = 0;
        loop {
            let ts = Utc::now();
            let id = replays.unique_id(ts);
            let (path, encrypted) = replays.target_for(&id);
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let seen = self.replay_blackouts.load(Ordering::SeqCst);
            let stale = || {
                self.replay_blackout_due() || self.replay_blackouts.load(Ordering::SeqCst) != seen
            };
            let moved = || "The replay moved on while saving; try again.".to_string();
            let res = replays.write_clip(
                &path,
                encrypted,
                |out| {
                    if stale() {
                        return Err(moved());
                    }
                    let ms = save(out)?;
                    if stale() { Err(moved()) } else { Ok(ms) }
                },
                ct,
            );
            if !stale() {
                return res.map(|ms| (ts, id, path, encrypted, ms));
            }
            if res.is_ok() {
                std::fs::remove_file(&path).map_err(|e| AgentError::Other(e.to_string()))?;
            }
            tries += 1;
            if ct.is_cancelled() {
                return Err(AgentError::Cancelled);
            }
            if tries >= 100 {
                return Err(AgentError::InvalidOperation(moved()));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    // PRIVACY: true from the moment a stricter setting is saved until the video recorded before it is black.
    fn replay_blackout_due(&self) -> bool {
        Self::replay_got_stricter(&self.settings(), &self.core.settings().effective())
            || self.replay_blackouts_open.load(Ordering::SeqCst) > 0
    }

    // PRIVACY: while on_settings_changed listens it alone replaces the snapshot, because it compares the old one with the new one to see that a redaction was turned on.
    fn snapshot_without_listener(&self) {
        let listening = self
            .settings_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if !listening {
            *self
                .settings_snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = self.core.settings().effective();
        }
    }

    fn read_screens_again(&self) {
        if let Some(kf) = self.keyframes() {
            kf.mark_all_unchecked();
        }
        if let Some(c) = self.capture() {
            c.retry_all();
        }
    }

    fn retry_failed_hotkeys(self: &Arc<Self>) {
        let win = self.window.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let failed = self.hotkeys_failed.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if let (true, Some(win)) = (failed, win) {
            let (me, win_cb) = (Arc::downgrade(self), win.clone());
            win.invoke(move || {
                if let Some(h) = me.upgrade() {
                    h.register_hotkeys_with(true, &mut |id, name, hk| {
                        win_cb.register_hotkey(id, name, hk, false)
                    });
                }
            });
        }
    }

    fn register_hotkeys(&self) {
        let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        for id in [HK_SEARCH, HK_PAUSE, HK_REPLAY, HK_PANIC, HK_TIMELINE, HK_HOME, HK_LOCK] {
            win.unregister_hotkey(id);
        }
        self.register_hotkeys_with(false, &mut |id, name, hk| win.register_hotkey(id, name, hk, true));
    }

    #[doc(hidden)]
    pub fn register_hotkeys_with(
        &self,
        only_failed: bool,
        register: &mut dyn FnMut(i32, &str, Hotkey) -> bool,
    ) {
        let before = self.hotkeys_failed.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let s = self.settings();
        let h = &s.hotkeys;
        let all = [
            (HK_SEARCH, "search", h.search.as_str()),
            (HK_PAUSE, "pause", h.pause.as_str()),
            (HK_REPLAY, "replay", h.replay.as_str()),
            (HK_PANIC, "panic", h.panic.as_str()),
            (HK_TIMELINE, "timeline", h.timeline.as_str()),
            (HK_HOME, "home", h.home.as_str()),
            (HK_LOCK, "lock", h.lock.as_str()),
        ];
        let mut failed = Vec::new();
        for (id, name, text) in all {
            let was_failed = before.as_ref().is_some_and(|b| b.iter().any(|n| n == name));
            if text.trim().is_empty() || (only_failed && !was_failed) {
                continue;
            }
            let Some(hk) = Hotkey::parse(text) else {
                if !only_failed {
                    AgentLog::warn(&format!("hotkey {name} invalid"));
                }
                failed.push(name.to_string());
                continue;
            };
            if !register(id, name, hk) {
                failed.push(name.to_string());
            } else if only_failed {
                AgentLog::info(&format!("hotkey {name} registered now"));
            }
        }
        *self
            .hotkeys_failed
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = if failed.is_empty() {
            None
        } else {
            Some(failed)
        };
    }

    fn on_settings_changed(self: &Arc<Self>, s: Settings) {
        super::fallbacks::local_ai_settings(&s.ai);
        if let Some(g) = self.gate_rt() {
            g.set_enabled(s.gate.enabled);
            g.settings_changed(&s);
        }
        let stored = s;
        let ctx = self.core.settings().perf_context();
        let s = self.core.settings().effective_of(&stored);
        let bench = self.current_bench();
        let (old, stricter) = {
            let mut snap = self
                .settings_snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let stricter = Self::replay_got_stricter(&snap, &s);
            // LOCK: counted before the snapshot is released, so a save that reads the new settings also sees that the old video is not black yet.
            if stricter {
                self.replay_blackouts_open.fetch_add(1, Ordering::SeqCst);
            }
            (std::mem::replace(&mut *snap, s.clone()), stricter)
        };
        // PRIVACY: the worker has the filter's strength from its start, so its restart is asked for before anything else reads the new settings; a check that starts now waits for the new worker.
        if let Some(key) = WorkerSettingsDiff::changed_with_bench(&old, &s, bench.as_ref()) {
            self.supervisor.request_restart_drain(key);
        }
        if stricter {
            // PRIVACY: samples and video recorded before the change lack the redaction that is on now, so neither the history nor a replay saved later may show them (B20-N5, D-15).
            if s.privacy.redact_passwords && !old.privacy.redact_passwords {
                // PRIVACY: the last scan did not look for password fields. As after a change of the window in front, that window is black in the replay and no screenshot is taken until a newer scan is done.
                if let Some(g) = self.guard() {
                    g.on_foreground_event();
                }
                if let Some(c) = self.capture() {
                    c.drop_screenshots_in_flight();
                }
            }
            self.sampler.clear();
            if let Some(kf) = self.keyframes() {
                kf.hide_until_read();
            }
            self.read_screens_again();
            if let Some(c) = self.capture() {
                c.black_out_replay();
                c.read_soon();
            }
            self.replay_blackouts.fetch_add(1, Ordering::SeqCst);
            self.replay_blackouts_open.fetch_sub(1, Ordering::SeqCst);
            self.sync_screens_unread();
        }
        let old_stored = {
            let mut snap = self
                .stored_snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *snap, stored.clone())
        };
        if old.capture.consented && !s.capture.consented {
            self.pause.set("consent", None);
        }
        AgentLog::set_level(&s.log.level);
        for l in crate::host::diag_log::config_changes(&old, &s) {
            AgentLog::info(&l);
        }
        if s.security.memory_isolation && !old.security.memory_isolation {
            self.turn_on_memory_isolation(&s);
        }
        let active_mode = br_contracts::performance::active_mode(&stored.performance, &ctx);
        let on_bat = ctx.has_battery && ctx.on_battery;
        let next_sources: Vec<(String, String, String)> =
            br_contracts::performance::sources(&stored, &s, &ctx)
                .into_iter()
                .map(|(k, v, src)| (k, v, src.diag_label()))
                .collect();
        {
            let mut prev = self
                .last_perf_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if prev.0 != active_mode || prev.1 != on_bat {
                AgentLog::info(&format!(
                    "performance: mode {} ({}), {} custom keys",
                    active_mode.as_str(),
                    if on_bat { "on battery" } else { "plugged in" },
                    stored.performance.custom.len()
                ));
            }
            for entry in &next_sources {
                if !prev.2.contains(entry) {
                    AgentLog::info(&format!(
                        "diag perf: {}={} ({})",
                        entry.0, entry.1, entry.2
                    ));
                }
            }
            *prev = (active_mode, on_bat, next_sources);
        }

        if let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            let me = self.clone();
            let old_hk = old.hotkeys.clone();
            let old_consented = old.capture.consented;
            let old_monitors = old.capture.monitors.clone();
            let next = s.clone();
            win.invoke(move || {
                if !hotkeys_equal(&old_hk, &next.hotkeys) {
                    me.register_hotkeys();
                }
                let need_start_capture = next.capture.consented && !old_consented;
                if need_start_capture {
                    me.clear_consent_pause();
                }
                let monitors_changed = old_monitors != next.capture.monitors;
                if monitors_changed && let Some(c) = me.capture() {
                    c.request_rebuild("monitors setting");
                }
                if need_start_capture || !monitors_changed {
                    let me_apply = me.clone();
                    let _ = thread::Builder::new()
                        .name("BetterRecall.CaptureApply".to_string())
                        .spawn(move || {
                            if need_start_capture {
                                me_apply.start_capture();
                            }
                            if !monitors_changed && let Some(c) = me_apply.capture() {
                                c.apply_settings();
                            }
                        });
                }
                me.sync_audio_sources_async();
                me.raise_status(true);
            });
        }

        self.sync_dev_mode_active(&s, true);

        if s.security.os_integrity != old.security.os_integrity {
            if s.security.os_integrity {
                let me = self.clone();
                let _ = thread::Builder::new()
                    .name("BetterRecall.OsIntegrity".to_string())
                    .spawn(move || {
                        me.os_integrity.run(OsIntegrityService::MANUAL_BUDGET);
                        me.raise_status(true);
                    });
            } else {
                self.raise_status(true);
            }
        }
        if !storage_equal(&old.storage, &s.storage) {
            let me = self.clone();
            let _ = thread::Builder::new()
                .name("BetterRecall.StorageCheck".to_string())
                .spawn(move || me.storage_check());
        }
        // PRIVACY: the restart is requested first, so a grab taken after this mark waits for the new worker and the old engine cannot mark it as checked.
        if Self::text_reader_changed(&old, &s) {
            self.read_screens_again();
        }
        if (old.inference.fake != s.inference.fake || old.developer.mode != s.developer.mode)
            && let Some(rx) = self.reindex()
        {
            rx.on_space_changed();
        }
        if s.budget.agent_eco_qos != old.budget.agent_eco_qos {
            // SAFETY: GetCurrentProcess returns the current-process pseudo-handle with rights to set power throttling on self.
            unsafe {
                Governance::set_process_eco_qos(GetCurrentProcess(), s.budget.agent_eco_qos);
            }
        }
        if let Some(kf) = self.keyframes() {
            kf.set_budget(&s.budget);
        }
        if hiding_turned_on(&old_stored.privacy, &stored.privacy) {
            self.names_ignore_over.store(true, Ordering::Release);
        }
        if old_stored.ocr.model != stored.ocr.model
            || old_stored.ocr.precision != stored.ocr.precision
            || old_stored.ocr.device != stored.ocr.device
            || old_stored.inference.device != stored.inference.device
            || old_stored.inference.edition != stored.inference.edition
            || old_stored.inference.embedding_precision != stored.inference.embedding_precision
            || old_stored.inference.embedding_model != stored.inference.embedding_model
            || old_stored.inference.ner_precision != stored.inference.ner_precision
        {
            let edition_changed = old_stored.inference.edition != stored.inference.edition;
            if edition_changed {
                *self.edition_fetch_cancelled.lock().unwrap_or_else(|e| e.into_inner()) = None;
                self.forget_models_later();
            }
            let ocr_by_user = edition_changed
                || old_stored.ocr.model != stored.ocr.model
                || old_stored.ocr.precision != stored.ocr.precision
                || old_stored.ocr.device != stored.ocr.device
                || old_stored.inference.device != stored.inference.device;
            let set_by_user = edition_changed
                || old_stored.inference.embedding_precision != stored.inference.embedding_precision
                || old_stored.inference.embedding_model != stored.inference.embedding_model
                || old_stored.inference.ner_precision != stored.inference.ner_precision;
            let me = self.clone();
            let _ = thread::Builder::new()
                .name("BetterRecall.OcrChoice".to_string())
                .spawn(move || me.apply_model_choice(ocr_by_user, set_by_user));
        }
        if old.inference.model_dir != s.inference.model_dir {
            self.refresh_ocr_installed();
            let (me, old_dir) = (self.clone(), DataPaths::models_dir(&self.opt.home, &old));
            let _ = thread::Builder::new()
                .name("BetterRecall.OldModels".to_string())
                .spawn(move || me.leave_models_dir(&old_dir));
        }
        if old.update.auto != s.update.auto {
            self.sync_auto_updater();
        }
        let choice = br_contracts::nsfw::filter_state;
        let filter_changed = choice(&old.privacy) != choice(&s.privacy);
        if filter_changed {
            self.filter_choice_seq.fetch_add(1, Ordering::AcqRel);
        }
        let wanted = br_contracts::nsfw::filter_model_wanted(&s);
        let was_wanted = br_contracts::nsfw::filter_model_wanted(&old);
        if filter_changed || wanted != was_wanted {
            self.filter_download_cancelled.store(false, Ordering::Release);
            self.sync_filter_selection(true);
        }
        self.record_settings_needs(&s);
        if (wanted && !was_wanted) || (s.privacy.nsfw_filter && !old.privacy.nsfw_filter) {
            self.start_filter_fetch();
        }
    }

    // PRIVACY: Runs later on the window thread, so consent may be off again by then.
    #[doc(hidden)]
    pub fn clear_consent_pause(&self) {
        if self.core.settings().current().capture.consented {
            self.pause.clear("consent");
        }
    }

    fn storage_floor_detail(&self) -> Option<&'static str> {
        if !self.pause.has("storage") {
            return None;
        }
        self.storage.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|g| g.floor_detail())
    }

    fn backup_tick(&self) {
        let backup = self.core.backup();
        backup.watch();
        backup.look_at_folder();
        backup.delete_expired_restore();
        self.note_restored();
        match backup.automatic_failed() {
            Some(Some(text)) => super::fallbacks::set(BACKUP_FALLBACK, &text, None, 1),
            Some(None) => super::fallbacks::clear(BACKUP_FALLBACK),
            None => {}
        }
        if self.created_at.elapsed() < Duration::from_secs(5 * 60) {
            return;
        }
        if HardwareProbe::battery_saver() {
            backup.cancel_automatic();
        } else {
            if let Ok(_pass) = self.core.enter_work() {
                backup.run_if_due();
            }
        }
    }

    // PRIVACY: said as long as every rule of the backup is still off, so nobody relies on a rule that does not run.
    fn note_restored(&self) {
        let home = self.core.home();
        let state = br_core::backup::restore::state(home);
        // PRIVACY: the notes about a restore were unreadable. Whether this is the right history is for the user to see first.
        if state.as_ref().is_some_and(|s| s.unread) {
            self.pause.set("restore", None);
            super::fallbacks::set(RESTORE_UNREAD, "notes about a restore unreadable", None, 1);
        } else {
            self.pause.clear("restore");
            super::fallbacks::clear(RESTORE_UNREAD);
        }
        let state = state
            .filter(|s| !matches!(s.phase, br_contracts::backup::RestorePhase::Ready | br_contracts::backup::RestorePhase::Failed));
        match state.as_ref().filter(|s| s.no_password && !DataPaths::unlock_password_file(home).exists()) {
            Some(s) => super::fallbacks::set(NO_PASSWORD, if s.password_was_asked { "asked" } else { "" }, None, 1),
            None => super::fallbacks::clear(NO_PASSWORD),
        }
        use br_contracts::backup::RecoveryCode;
        match state.as_ref().map(|s| br_core::backup::restore::recovery_to_tell(home, s)).unwrap_or_default() {
            RecoveryCode::Same => super::fallbacks::clear(RECOVERY_CHANGED),
            RecoveryCode::Other => super::fallbacks::set(RECOVERY_CHANGED, "", None, 1),
            RecoveryCode::Gone => super::fallbacks::set(RECOVERY_CHANGED, "gone", None, 1),
        }
        let waiting = state
            .is_some_and(|s| s.rules_off)
            && std::fs::read_to_string(DataPaths::gate_rules_file(home))
                .is_ok_and(|t| t.contains("[[rule]]") && super::gate::model::all_rules_off(&t).is_some_and(|off| off == t));
        if waiting {
            super::fallbacks::set(RESTORED_RULES, "restored rules are off", None, 1);
        } else {
            super::fallbacks::clear(RESTORED_RULES);
        }
    }

    fn on_backup(&self, e: &BackupEvent) {
        match e {
            BackupEvent::Done { .. } => super::fallbacks::clear(BACKUP_FALLBACK),
            BackupEvent::RestoreReady => AgentControl::restart(self),
            BackupEvent::Noted => self.note_restored(),
            BackupEvent::Failed { automatic: true, first: true, text } => {
                super::fallbacks::set(BACKUP_FALLBACK, text, None, 1);
            }
            _ => {}
        }
        self.raise_status(true);
    }

    pub fn restart_asked(&self) -> bool {
        self.restart_asked.load(Ordering::Acquire)
    }

    // PRIVACY: at the size limit old captures are deleted every half minute, which would end every backup. They wait for it as long as the drive keeps the free space the user asked for.
    fn space_can_wait(&self) -> bool {
        self.store().filter(|s| s.snapshot_running()).and_then(|s| s.get_storage_use().ok()).is_some_and(|u| {
            let disk = StorageGuard::free_bytes_of(self.core.home());
            !StorageGuard::low_disk(&self.settings().storage, disk, u, 0) && disk.is_none_or(|d| d > 1 << 29)
        })
    }

    fn storage_check(&self) {
        if self.space_can_wait() {
            return;
        }
        // PRIVACY: the log that grew during a backup takes free space too; it is given back before old captures are deleted for space.
        if let Some(s) = self.store()
            && s.snapshot_running()
        {
            s.let_go_of_snapshot();
        }
        let Some(_gate) = crate::util::try_lock_recover(&self.storage_gate, "storage_gate") else {
            return;
        };
        let Some(sg) = self
            .storage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        if self.store().is_none()
            || (!self.core.settle_limits() && self.core.settings().load_error().is_none())
        {
            return;
        }
        let d = sg.check();
        if d.deleted > 0 {
            *self.stats_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
            AgentLog::info(&format!(
                "storage: {} captures deleted to make room",
                d.deleted
            ));
        }
        if d.pause && !self.pause.has("storage") {
            self.pause.set("storage", None);
            AgentLog::warn(&format!("capture paused: storage ({})", d.why));
        } else if !d.pause && self.pause.has("storage") {
            self.pause.clear("storage");
            AgentLog::info("capture resumed: storage back within limits");
        }
        if d.notify {
            let body = d.note(&self.settings().storage);
            self.notify(Notification::CapturePaused, "BetterRecall paused", &body, Some("settings:storage"));
        }
        self.raise_status(false);
    }

    #[doc(hidden)]
    pub fn on_hotkey_for_test(self: &Arc<Self>, name: &str) {
        self.on_hotkey(name);
    }

    // PRIVACY: while the agent stops, the state is set and written first, because the rest may wait for parts that are ending.
    fn hold_now(&self, name: &str) {
        match name {
            "panic" => self.set_panic(),
            "lock" => self.gate.lock_by_user(),
            _ => return,
        }
        self.save_holds();
    }

    fn on_hotkey(self: &Arc<Self>, name: &str) {
        AgentLog::info(&format!("hotkey {name}"));
        if self.quitting() {
            match name {
                "panic" => {}
                "lock" => return self.hold_now(name),
                "pause" if self.pause.paused_by_request() => return self.set_pause_while_quitting(false, None),
                "pause" => return self.set_pause_while_quitting(true, None),
                _ => return,
            }
        }
        match name {
            "search" => {
                let w = self.worker.clone();
                let _ = thread::Builder::new()
                    .name("BetterRecall.Prewarm".to_string())
                    .spawn(move || {
                        let _ = w.prewarm(&CancelToken::none());
                    });
                UiLauncher::show_launcher(&self.opt.install_dir, &self.opt.home);
            }
            "pause" => {
                if self.pause.paused_by_request() {
                    self.resume("user");
                } else {
                    self.pause(None, "user");
                }
            }
            "replay" => self.save_replay_from_hotkey(),
            "panic" => self.panic_off_loop(format!("Press {}", self.settings().hotkeys.panic), false),
            "timeline" => {
                UiLauncher::start(&self.opt.install_dir, &["--page", "timeline"]);
            }
            "home" => {
                UiLauncher::start(&self.opt.install_dir, &["--page", "home"]);
            }
            "lock" => self.lock(),
            _ => {}
        }
    }

    fn save_replay_from_hotkey(self: &Arc<Self>) {
        let s = self.settings();
        if !s.replay.enabled {
            AgentLog::warn("replay hotkey: Instant replay is off.");
            let (text, page) = replay_off_note(&s.inference.edition);
            self.notify(Notification::ReplayFailed, "Replay not saved", text, Some(page));
            return;
        }
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.SaveReplay".to_string())
            .spawn(move || {
                if let Err(e) = me.save_replay(&CancelToken::none()) {
                    AgentLog::warn_err("replay save", &e.to_string());
                    me.notify(Notification::ReplayFailed, "Replay not saved", replay_failed_note(&e), None);
                }
            });
    }

    fn panic_off_loop(self: &Arc<Self>, again: String, tray: bool) {
        if self.quitting() {
            self.hold_now("panic");
        }
        let act = self.panic_press(again, tray);
        self.run_act(act);
    }

    fn run_act(&self, act: impl FnOnce() + Send + 'static) {
        if let Ok(t) = thread::Builder::new().name("BetterRecall.Panic".to_string()).spawn(act) {
            let mut acts = self.last_acts.lock().unwrap_or_else(|e| e.into_inner());
            acts.retain(|a| !a.is_finished());
            acts.push(t);
        }
    }

    fn set_pause_while_quitting(&self, on: bool, minutes: Option<i64>) {
        if on {
            self.pause.set("user", minutes.map(|m| Utc::now() + ChronoDuration::minutes(m)));
        } else {
            Self::clear_for_resume(&self.pause, "user");
        }
        self.save_holds();
    }

    // PRIVACY: hotkey, tray and Danger zone share these presses: the first locks at once, only a second one within the window deletes.
    fn panic_press(self: &Arc<Self>, again: String, tray: bool) -> impl FnOnce() + Send + 'static {
        let minutes = self.settings().privacy.panic_purge_minutes.max(0);
        let now = Instant::now();
        let (action, window) = {
            let mut p = self.panic_presses.lock().unwrap_or_else(|e| e.into_inner());
            let action = if tray { p.press_in_tray(now, minutes) } else { p.press(now, minutes) };
            (action, p.window())
        };
        AgentLog::info(&format!("panic press: {action:?}"));
        let me = self.clone();
        move || match action {
            PressAction::Ignore => me.panic_lock(),
            PressAction::LockOnly => {
                me.panic_lock();
                me.panic_notify("BetterRecall is locked and capture is paused.");
            }
            PressAction::LockAndArm => {
                me.panic_lock();
                let text = format!(
                    "BetterRecall is locked. {again} again within {} seconds to delete the last {minutes} min.",
                    window.as_secs()
                );
                me.panic_notify(&text);
                me.panic_tip(&format!("BetterRecall: locked. {again} again to delete the last {minutes} min."));
                me.panic_arm_timeout(now, window);
            }
            PressAction::Purge => {
                me.panic_lock();
                let (purged, text) = me.panic_purge(minutes, "Locked");
                me.panic_presses
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .purge_done();
                AgentLog::info(&format!("panic purge: {purged} rows"));
                me.panic_notify(&text);
                me.raise_status(true);
                me.panic_tip_restore();
            }
        }
    }

    // PRIVACY: a panic after an unlock is a first press again: it locks and deletes nothing.
    fn end_panic(&self, locks: u64) {
        self.pause.clear("panic");
        if self.panic_lock_no.load(Ordering::SeqCst) > locks {
            self.pause.set("panic", None);
            return;
        }
        self.panic_presses.lock().unwrap_or_else(|e| e.into_inner()).disarm();
    }

    // PRIVACY: the lock comes before the pause, so an unlock that ends now either fails or sees this panic and leaves its pause.
    fn set_panic(&self) {
        self.panic_lock_no.store(self.gate.lock_numbered(), Ordering::SeqCst);
        self.pause.set("panic", None);
    }

    #[doc(hidden)]
    pub fn panic_armed_for_test(&self) -> bool {
        self.panic_armed()
    }

    fn panic_armed(&self) -> bool {
        let p = self.panic_presses.lock().unwrap_or_else(|e| e.into_inner());
        p.armed_at().is_some_and(|at| at.elapsed() <= p.window())
    }

    fn tray_panic_text(&self) -> String {
        let minutes = self.settings().privacy.panic_purge_minutes;
        if minutes > 0 && self.panic_armed() {
            format!("Panic: delete the last {minutes} min")
        } else {
            "Panic: lock and pause".to_string()
        }
    }

    fn panic_arm_timeout(self: &Arc<Self>, armed: Instant, window: Duration) {
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.PanicWindow".to_string())
            .spawn(move || {
                thread::sleep(window);
                let expired = me
                    .panic_presses
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .expire(armed);
                if expired {
                    me.panic_notify("Locked, nothing deleted.");
                    me.panic_tip_restore();
                }
            });
    }

    fn panic_notify(&self, text: &str) {
        let text = if self.core.settings().bypass_end_unsaved() {
            format!("{text} Bypass permissions are off, but this could not be saved yet and may not last after a restart.")
        } else {
            text.to_string()
        };
        self.notify(Notification::Panic, "BetterRecall", &text, None);
    }

    fn panic_tip(&self, tip: &str) {
        if let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            let tip = tip.to_string();
            let win_cb = win.clone();
            win.invoke(move || win_cb.update_tip(&tip));
        }
    }

    fn panic_tip_restore(&self) {
        self.panic_tip(&format!("BetterRecall: {}", self.status_line()));
    }

    // PRIVACY: Pause capture, wipe in-RAM rings/samples/thumbs/scheduler/audio, lock the read gate, and ask for every permission again on panic.
    fn panic_lock(&self) {
        let sw = Instant::now();
        self.core.settings().bypass().end_all();
        if let Some(g) = self.gate_rt() {
            g.cancel_shots();
        }
        self.set_panic();
        if let Some(c) = self.capture() {
            c.panic();
        }
        self.sampler.clear();
        self.replays().discard_saves_in_flight();
        if let Some(sc) = self.scheduler() {
            sc.clear();
        }
        self.thumbs.clear_cache();
        self.clear_audio();
        self.gate_lock_now();
        self.save_holds();
        if let Err(err) = self.core.settings().end_bypass(&BypassFeature::ALL, self.store().as_deref()) {
            AgentLog::warn(&format!("panic: bypass is off, not saved yet: {err}"));
        }
        let listeners: Vec<PanicListener> = self
            .panic_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, cb)| cb.clone())
            .collect();
        for cb in listeners {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb())).is_err() {
                AgentLog::warn("panic listener panicked");
            }
        }
        AgentLog::info(&format!("panic lock in {} ms", sw.elapsed().as_millis()));
        self.raise_status(true);
    }

    fn panic_purge(&self, minutes: i32, done: &str) -> (usize, String) {
        if minutes <= 0 {
            return (0, format!("{done}."));
        }
        if let Some(g) = self.gate_rt() {
            g.cancel_shots();
        }
        let scope = PurgeScope::last(ChronoDuration::minutes(minutes as i64));
        let (Some(from), Some(to)) = (scope.from, scope.to) else {
            return (0, format!("{done}."));
        };
        let range = (from.timestamp_millis(), to.timestamp_millis());
        let owed = || self.owed_purges.lock().unwrap_or_else(|e| e.into_inner());
        // PRIVACY: the process can end before a long delete is through, so it is owed first; deleting the same minutes again does no harm.
        owed().push(range);
        self.save_holds();
        let res = match self.store() {
            Some(st) => st.purge(&scope),
            None => Err(StoreError::NotOpen),
        };
        if res.is_ok() {
            owed().retain(|r| *r != range);
            self.save_holds();
        }
        if let Err(ref e) = res {
            AgentLog::warn_err("panic purge failed, tried again until it works", &e.to_string());
            // PRIVACY: a purge that failed or found the store closed tells nobody, so the rule variables in memory go now; the retry clears the saved ones.
            if let Some(g) = self.gate_rt() {
                g.on_purged(&PurgeNotice {
                    reason: "purge".to_string(),
                    ids: Vec::new(),
                    from: scope.from,
                    to: scope.to,
                    newest: None,
                    scope: None,
                });
            }
            if matches!(e, StoreError::ImagesLeft { .. }) {
                self.note_owed_images(range);
            }
            self.save_holds();
        }
        let kept = self
            .replays()
            .list()
            .iter()
            .filter(|c| c.overlaps(from, to))
            .count();
        let unreadable = matches!(res, Err(StoreError::ImagesLeft { unreadable: true, .. }));
        let only_unreadable = matches!(res, Err(StoreError::ImagesLeft { images: 0, unreadable: true, .. }));
        let mut text = Self::panic_result_text(done, minutes, res.is_ok() || only_unreadable, kept);
        if unreadable {
            text.push(' ');
            text.push_str(br_core::CommandProcessor::IMAGES_UNREADABLE);
        }
        let rows = match res {
            Ok(n) | Err(StoreError::ImagesLeft { rows: n, .. }) => n,
            Err(_) => 0,
        };
        (rows, text)
    }

    pub fn panic_result_text(done: &str, minutes: i32, deleted: bool, kept_replays: usize) -> String {
        let mut text = if deleted {
            format!("{done}, last {minutes} min deleted.")
        } else {
            format!("{done}, but the last {minutes} min are not deleted yet. BetterRecall deletes them as soon as it can.")
        };
        match kept_replays {
            0 => {}
            1 => text.push_str(" 1 saved replay from that time was kept."),
            n => text.push_str(&format!(" {n} saved replays from that time were kept.")),
        }
        text
    }

    fn note_owed_images(&self, range: (i64, i64)) {
        let mut g = self.owed_images.lock().unwrap_or_else(|e| e.into_inner());
        let e = g.entry(range).or_insert((0, i64::MIN));
        e.0 += 1;
        if e.0 > 2 {
            e.1 = tick_count64() + (30_000i64 << (e.0 - 2).min(6)).min(1_800_000);
        }
    }

    fn tell_months_set_aside(&self) {
        for month in self.store().map(|st| st.take_months_set_aside()).unwrap_or_default() {
            self.notify_privacy("Some images cannot be shown", &Self::month_set_aside_text(&month));
        }
        for (month, images) in self.store().map(|st| st.take_images_lost()).unwrap_or_default() {
            self.notify_privacy("Some images cannot be shown", &Self::images_lost_text(&month, images));
        }
    }

    pub fn images_lost_text(month: &str, images: usize) -> String {
        format!("Images from {month} that are damaged and cannot be recovered: {images}. You can still search the text of these captures.")
    }

    pub fn month_set_aside_text(month: &str) -> String {
        format!("The image file of {month} is damaged or cannot be read. Captures up to now from that month have no image any more, but you can still search their text. New captures are not affected.")
    }

    // PRIVACY: A panic delete that failed or found the store closed stays owed, also across a restart, until it went through.
    pub fn retry_owed_purges(&self) {
        let owed = self.owed_purges.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (false, Some(st)) = (owed.is_empty(), self.store()) else {
            return;
        };
        let mut done = Vec::new();
        for (from, to) in owed {
            let (Some(f), Some(t)) = (
                DateTime::from_timestamp_millis(from),
                DateTime::from_timestamp_millis(to),
            ) else {
                done.push((from, to));
                continue;
            };
            // PRIVACY: the minutes count as deleted only when the images a purge could not remove are gone too; once the rows are gone only the images are tried again.
            let waits = self
                .owed_images
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(from, to))
                .map(|w| w.1);
            let rows = match waits {
                Some(due) if tick_count64() < due => continue,
                Some(_) => Ok(0),
                None => match st.purge(&PurgeScope::range(f, t)) {
                    Err(StoreError::ImagesLeft { rows, .. }) => Ok(rows),
                    r => r,
                },
            };
            let res = rows.and_then(|n| {
                st.delete_images_left_in(f, t)
                    .map(|_| n)
                    .inspect_err(|_| self.note_owed_images((from, to)))
            });
            match res {
                Ok(n) => {
                    AgentLog::info(&format!("panic purge caught up: {n} rows"));
                    done.push((from, to));
                }
                Err(e) => AgentLog::debug(&format!("panic purge still failing: {e}")),
            }
        }
        if done.is_empty() {
            return;
        }
        self.owed_purges
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|r| !done.contains(r));
        self.owed_images
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|r, _| !done.contains(r));
        self.save_holds();
        self.panic_notify("The minutes before the panic key was used are deleted now.");
        self.raise_status(true);
    }

    fn on_tray_command(self: &Arc<Self>, cmd: TrayCommand) {
        if self.quitting() {
            match cmd {
                TrayCommand::Pause15 => self.set_pause_while_quitting(true, Some(15)),
                TrayCommand::Pause60 => self.set_pause_while_quitting(true, Some(60)),
                TrayCommand::PauseUntilResume => self.set_pause_while_quitting(true, None),
                TrayCommand::Resume => self.set_pause_while_quitting(false, None),
                TrayCommand::Panic => self.panic_off_loop("Choose Panic".to_string(), true),
                _ => {}
            }
            return;
        }
        match cmd {
            TrayCommand::Search => self.on_hotkey("search"),
            TrayCommand::Pause15 => self.pause(Some(Duration::from_secs(15 * 60)), "user"),
            TrayCommand::Pause60 => self.pause(Some(Duration::from_secs(60 * 60)), "user"),
            TrayCommand::PauseUntilResume => self.pause(None, "user"),
            TrayCommand::Resume => self.resume("user"),
            TrayCommand::SaveReplay => self.save_replay_from_hotkey(),
            TrayCommand::Panic => self.panic_off_loop("Choose Panic".to_string(), true),
            TrayCommand::Settings => {
                UiLauncher::start(&self.opt.install_dir, &["--settings"]);
            }
            TrayCommand::Quit => self.request_quit_with_source("tray"),
            TrayCommand::Status => {}
            TrayCommand::AskAgain => self.ask_again(),
            other => {
                if let Some(mode) = other.perf_mode() {
                    let ctx = self.core.settings().perf_context();
                    let field = if ctx.has_battery && ctx.on_battery {
                        "batteryMode"
                    } else {
                        "mode"
                    };
                    let patch = serde_json::json!({
                        "performance": {
                            field: mode.as_str(),
                        }
                    });
                    if let Some(err) = self.core.settings().try_update(&patch) {
                        AgentLog::warn(&format!("tray performance mode update failed: {err}"));
                    }
                }
            }
        }
    }

    // PRIVACY: A console or remote connection can end on the Windows lock screen, so only an unlock event, or CONNECT_UNLOCKED_CHECKS unlocked readings in a row and CONNECT_MIN_MS since the connection, end the lock pause. An unknown state is no unlock.
    pub fn check_lock_after_connect(&self, locked: Option<bool>, now_ms: i64) {
        let locks = self.session_locks.load(Ordering::SeqCst);
        let left = self.connect_checks_left.load(Ordering::Acquire);
        if left == 0 {
            return;
        }
        let connected = self.connected_at_ms.load(Ordering::Acquire);
        match locked {
            None => {}
            Some(true) => self
                .connect_checks_left
                .store(CONNECT_UNLOCKED_CHECKS, Ordering::Release),
            Some(false) if left > 1 => {
                self.connect_checks_left.store(left - 1, Ordering::Release);
            }
            Some(false) if now_ms.saturating_sub(connected) < CONNECT_MIN_MS => {}
            Some(false) => self.session_changed(WTS_SESSION_UNLOCK, Some(locks)),
        }
    }

    // PRIVACY: an unlock that was only inferred is taken back when Windows locked at the same moment.
    fn end_lock(&self, locks_seen: Option<u32>, pause_on_lock: bool) {
        self.connect_checks_left.store(0, Ordering::SeqCst);
        self.session_locked.store(false, Ordering::SeqCst);
        self.pause.clear("lock");
        if locks_seen.is_some_and(|n| n != self.session_locks.load(Ordering::SeqCst)) {
            self.session_locked.store(true, Ordering::SeqCst);
            if pause_on_lock {
                self.pause.set("lock", None);
            }
        }
    }

    pub fn lock_before_prompt(&self) -> Option<u32> {
        self.session_locked
            .load(Ordering::Acquire)
            .then(|| self.session_locks.load(Ordering::SeqCst))
    }

    // PRIVACY: Windows shows its sign-in prompt for an app only on an unlocked desktop. After a remote connection without an unlock event a passed prompt ends the lock pause, but not when a new lock came while it was open, and not while Windows sends no lock events at all.
    pub fn end_stale_lock(&self, before: Option<u32>) {
        let events = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|w| w.session_events_on());
        if before.is_some() && events && self.lock_before_prompt() == before {
            AgentLog::info("session is unlocked: the sign-in prompt was passed");
            self.session_changed(WTS_SESSION_UNLOCK, before);
        }
    }

    // PRIVACY: While Windows sends no lock events, the lock state is read once a second instead.
    pub fn match_lock_state(&self, locked: Option<bool>, now_ms: i64) {
        if self.session_locked.load(Ordering::Acquire) {
            if self.connect_checks_left.load(Ordering::Acquire) == 0 {
                self.connect_checks_left
                    .store(CONNECT_UNLOCKED_CHECKS, Ordering::Release);
            }
            self.check_lock_after_connect(locked, now_ms);
        } else if locked == Some(true) {
            self.on_session_changed(WTS_SESSION_LOCK);
        }
    }

    pub fn on_session_changed(&self, code: i32) {
        self.session_changed(code, None);
    }

    fn session_changed(&self, code: i32, locks_seen: Option<u32>) {
        let s = self.settings();
        let connect = matches!(code, WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT);
        match code {
            WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => {
                self.connect_checks_left.store(0, Ordering::SeqCst);
                // LOCK: counted before the pause is set; end_lock looks at the count after it cleared the pause, so one of the two always leaves it set. No mutex, because the listeners of the pause run inside set and clear.
                self.session_locks.fetch_add(1, Ordering::SeqCst);
                self.session_locked.store(true, Ordering::SeqCst);
                if s.privacy.pause_on_lock {
                    self.pause.set("lock", None);
                }
                self.flush_audio();
                if s.security.lock_on_session_lock {
                    if let Some(g) = self.gate_rt() {
                        g.cancel_shots();
                    }
                    self.gate.close();
                    self.gate_lock_now();
                    self.thumbs.clear_cache();
                }
                self.sampler.clear();
            }
            WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => {
                if connect && self.session_locked.load(Ordering::Acquire) {
                    self.connected_at_ms
                        .store(tick_count64(), Ordering::Release);
                    self.connect_checks_left
                        .store(CONNECT_UNLOCKED_CHECKS, Ordering::Release);
                } else {
                    self.end_lock(locks_seen, s.privacy.pause_on_lock);
                }
                if let Some(c) = self.capture() {
                    if code == WTS_SESSION_UNLOCK {
                        c.retry_duplication_now();
                    } else {
                        c.request_rebuild("session connect");
                    }
                }
                let keys = self.core.keys().clone();
                let _ = thread::Builder::new()
                    .name("BetterRecall.HelloReprobe".to_string())
                    .spawn(move || {
                        let _ = keys.reprobe_hello();
                    });
            }
            _ => {}
        }
        if let Some(g) = self.guard() {
            g.refresh();
        }
        self.raise_status(true);
    }

    pub fn reaches_ring(
        n: &PurgeNotice,
        now: DateTime<Utc>,
        replay_seconds: i32,
        oldest_ring: Option<DateTime<Utc>>,
        oldest_sample: Option<DateTime<Utc>>,
    ) -> bool {
        if !n.by_user() {
            return false;
        }
        if n.reason == "all" || matches!(n.scope.as_deref(), Some("app" | "site")) {
            return true;
        }
        let span = replay_seconds.clamp(15, 600) as i64 + Self::RING_SLACK_SECS;
        let mut edge = now - ChronoDuration::seconds(span);
        if let Some(t) = oldest_ring {
            edge = edge.min(t);
        }
        if let Some(t) = oldest_sample {
            edge = edge.min(t);
        }
        n.to.is_some_and(|to| to >= edge) || n.newest.is_some_and(|newest| newest >= edge)
    }

    // PRIVACY: Clear thumbnails, pending embeddings, and (when the purge reaches the replay window) replay rings, samples, audio, and in-flight saves so purged data leaves RAM.
    pub fn on_purged(&self, n: &PurgeNotice) {
        if let Some(g) = self.gate_rt() {
            g.cancel_shots();
        }
        self.thumbs.clear_cache();
        crate::host::gate_signals::clear();
        if n.reason == "all" {
            if let Some(sc) = self.scheduler() {
                sc.clear();
            }
            if let Some(rx) = self.reindex() {
                rx.on_space_changed();
            }
            self.replays().on_purge_all();
            self.owed_purges.lock().unwrap_or_else(|e| e.into_inner()).clear();
            self.screens_unread.store(false, Ordering::Release);
            self.owed_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
            self.save_holds();
            if let Some(g) = self.gate_rt() {
                g.on_purge_all();
            }
            if self.settings().security.key_protection == KeyVault::MODE_PASSPHRASE {
                self.pause.set("keylocked", None);
            }
            self.raise_status(true);
        } else {
            if let Some(g) = self.gate_rt() {
                g.on_purged(n);
            }
            if let Some(sc) = self.scheduler() {
                let ids: HashSet<String> = n.ids.iter().cloned().collect();
                let _ = sc.remove(&ids);
            }
        }
        *self.stats_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let now = Utc::now();
        let replay_seconds = self.settings().replay.seconds;
        let oldest_ring = self.capture().and_then(|c| c.oldest_replay_time(now));
        let oldest_sample = self.sampler.oldest_time();
        if Self::reaches_ring(n, now, replay_seconds, oldest_ring, oldest_sample) {
            if let Some(c) = self.capture() {
                c.forget_recent();
            }
            self.sampler.clear();
            self.clear_audio();
            self.replays().discard_saves_in_flight();
            AgentLog::info(&format!(
                "purge ({}) reached the replay window: replay ring, samples and pending audio cleared",
                n.reason
            ));
        } else {
            self.sampler.trim(replay_seconds);
        }
    }

    fn cached_bench(cache: &Mutex<Option<BenchReport>>, core: &CoreHost) -> Option<BenchReport> {
        if let Some(rep) = cache.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return Some(rep);
        }
        let loaded = core.load_bench_report()?;
        *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(loaded.clone());
        Some(loaded)
    }

    fn current_bench(&self) -> Option<BenchReport> {
        Self::cached_bench(&self.last_bench, &self.core)
    }

    pub fn resolved_image_tokens(&self) -> (i32, i32) {
        let s = self.settings();
        let bench = self.current_bench();
        (
            s.inference.image_tokens,
            br_core::Recommender::resolve_image_tokens(&s, bench.as_ref()),
        )
    }

    fn apply_bench_report(&self, report: BenchReport) {
        let s = self.settings();
        let prev = self.current_bench();
        let old_tokens = br_core::Recommender::resolve_image_tokens(&s, prev.as_ref());
        let new_tokens = br_core::Recommender::resolve_image_tokens(&s, Some(&report));
        *self.last_bench.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
        if old_tokens != new_tokens {
            AgentLog::info(&format!(
                "inference.imageTokens: {}",
                br_contracts::format_image_tokens(s.inference.image_tokens, new_tokens)
            ));
            self.supervisor.request_restart("inference.imageTokens");
        }
    }

    fn worker_json(s: &Settings, bench: Option<&BenchReport>, yielding: bool) -> String {
        if yielding {
            let mut y = s.clone();
            br_contracts::gpu_yield::worker_settings_while_yielding(&mut y);
            WorkerSettingsDiff::json_with_bench(&y, bench)
        } else {
            WorkerSettingsDiff::json_with_bench(s, bench)
        }
    }

    fn gpu_yield_tick(&self) {
        self.gpu_yield_tick_inner(false);
    }

    fn gpu_yield_tick_inner(&self, sync_stop: bool) {
        let s = self.settings();
        let fullscreen = crate::scheduling::fullscreen::foreground_fullscreen_pid();
        let Some(c) = self.gpu_yield.tick(&s, Utc::now(), fullscreen) else {
            return;
        };
        AgentLog::info(&self.gpu_yield.describe(c, &s));
        let bench = self.current_bench();
        if Self::worker_json(&s, bench.as_ref(), true)
            != Self::worker_json(&s, bench.as_ref(), false)
        {
            if c.active {
                if sync_stop {
                    self.supervisor.restart_now("gpu-yield");
                } else {
                    self.supervisor.request_restart_now("gpu-yield");
                }
            } else {
                self.supervisor.request_restart("gpu-yield");
            }
        }
        if !c.active
            && let Some(sc) = self.scheduler()
        {
            sc.signal();
        }
        self.raise_status(false);
    }

    pub fn request_gpu(&self, seconds: Option<u64>, by: &str) {
        match seconds {
            Some(sec) => self.gpu_yield.request(
                Utc::now() + ChronoDuration::seconds(sec.min(crate::host::gpu_yield::GpuYield::MAX_REQUEST_S) as i64),
                by,
            ),
            None => self.gpu_yield.release(),
        }
        self.gpu_yield_tick_inner(seconds.is_some());
        if seconds.is_some() && self.gpu_yield.active() {
            let s = self.settings();
            let bench = self.current_bench();
            if Self::worker_json(&s, bench.as_ref(), true)
                != Self::worker_json(&s, bench.as_ref(), false)
                && (self.supervisor.restart_pending() || !self.supervisor.is_running())
            {
                self.supervisor.restart_now("gpu-yield");
            }
        }
    }

    pub fn power_mode_tick(self: &Arc<Self>) {
        let has_battery = HardwareProbe::probe_battery();
        let raw_on_battery = has_battery && SystemProbe::on_battery();
        self.power_mode_tick_at(has_battery, raw_on_battery, Instant::now());
    }

    pub fn note_battery_level(last: &mut Option<u8>, percent: Option<u8>) -> Option<u8> {
        let before = *last;
        *last = percent.or(before);
        before
    }

    pub fn power_event(on_battery: bool, switched: bool, before: Option<u8>, percent: Option<u8>) -> Option<crate::host::gate::GateEvent> {
        let fell = matches!((before, percent), (Some(b), Some(p)) if p < b);
        (switched || fell).then_some(crate::host::gate::GateEvent::Power { on_battery, percent: percent.or(before), before, switched })
    }

    pub fn power_mode_tick_at(self: &Arc<Self>, has_battery: bool, raw_on_battery: bool, now: Instant) {
        const POWER_SWITCH_HOLD: Duration = Duration::from_secs(30);
        let applied_on_battery = {
            let mut hold = self
                .power_hold
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let cur = hold.0;
            if raw_on_battery == cur {
                hold.1 = None;
                cur
            } else {
                match hold.1 {
                    Some((pending, since)) if pending == raw_on_battery => {
                        if now.duration_since(since) >= POWER_SWITCH_HOLD {
                            hold.0 = raw_on_battery;
                            hold.1 = None;
                            raw_on_battery
                        } else {
                            cur
                        }
                    }
                    _ => {
                        hold.1 = Some((raw_on_battery, now));
                        cur
                    }
                }
            }
        };
        let mut ctx = self.core.settings().perf_context();
        ctx.has_battery = has_battery;
        ctx.on_battery = has_battery && applied_on_battery;
        let switched = self.core.settings().set_perf_context(ctx.clone());
        let percent = has_battery.then(HardwareProbe::battery_percent).flatten();
        let before = Self::note_battery_level(&mut self.battery_level.lock().unwrap_or_else(|e| e.into_inner()), percent);
        if let Some(e) = Self::power_event(ctx.has_battery && ctx.on_battery, switched, before, percent)
            && let Some(g) = self.gate_rt()
        {
            g.event(e);
        }
        if switched {
            let mode = br_contracts::performance::active_mode(
                &self.core.settings().current().performance,
                &ctx,
            );
            AgentLog::info(&format!(
                "power: {} -> mode {}",
                if ctx.has_battery && ctx.on_battery {
                    "battery"
                } else {
                    "plugged in"
                },
                mode.as_str()
            ));
            self.reapply_settings();
        }
    }

    // LOCK: Goes through the settings store's ordered notifier, so an older copy cannot replace a newer one in on_settings_changed.
    fn reapply_settings(self: &Arc<Self>) {
        let listening = self
            .settings_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if listening {
            self.core.settings().renotify();
        } else {
            self.on_settings_changed(self.core.settings().current());
        }
    }

    fn laptop_power_tick(&self, s: &Settings) {
        let (_plan, t) = self
            .laptop_power
            .tick(s, self.core.settings().perf_context().on_battery);
        if t.restart_worker {
            self.supervisor.request_restart("power");
        }
    }

    fn gate_rt(&self) -> Option<Arc<crate::host::gate_host::GateRuntime>> {
        self.gate_rt.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    // PRIVACY: Recall Gate screenshots run the same deny-list, affinity, private-browser, OCR redaction and NSFW checks as MCP live capture, fail closed.
    fn take_gate_shot(
        &self,
        req: &crate::host::gate::shots::ShotRequest,
        cancel: &AtomicBool,
    ) -> Result<crate::host::gate::shots::ShotImage, String> {
        use crate::host::gate::shots::{
            ERR_SHOT_CANCELLED, ERR_SHOT_LOCKED, ERR_SHOT_TOO_BIG, ERR_SHOTS_OFF, MAX_SHOT_BYTES,
            ShotFormat, ShotImage, ShotSource, epoch, locked,
        };
        let s = self.settings();
        if !s.gate.screenshots_out {
            return Err(ERR_SHOTS_OFF.to_string());
        }
        let start_epoch = epoch();
        if locked() || !self.is_unlocked() {
            return Err(ERR_SHOT_LOCKED.to_string());
        }
        if cancel.load(Ordering::Acquire) {
            return Err(ERR_SHOT_CANCELLED.to_string());
        }
        let (raw, redact_id) = match req.source {
            ShotSource::Now => {
                if !s.capture.consented || !s.capture.enabled {
                    return Err("Capture is off.".to_string());
                }
                if self.get_status().paused {
                    return Err("Capture is paused.".to_string());
                }
                let thumb = if let Some(app) = req.app.as_deref() {
                    crate::host::capture_app::capture_app_max(app, &s.privacy, req.max_px as i32)?
                } else if let Some(mon) = req.monitor {
                    let guard = self.guard();
                    crate::host::capture_app::capture_monitor(
                        mon,
                        &s.privacy,
                        req.max_px as i32,
                        || guard.as_ref().map(|g| g.denied_rects()).unwrap_or_default(),
                    )?
                } else {
                    return Err("screenshot needs app or monitor.".to_string());
                };
                (thumb, "now".to_string())
            }
            ShotSource::Capture => {
                let id = req.id.as_deref().ok_or("screenshot needs id.")?;
                let st = self.store().ok_or("Store is not open.")?;
                let detail = st
                    .get(id)
                    .map_err(|_| "Could not read that capture.".to_string())?
                    .ok_or("No capture with that id.")?;
                if detail.kind != br_contracts::CaptureKind::Screen {
                    return Err("That capture is not a screenshot.".to_string());
                }
                let info = crate::guardrails::WindowInfo {
                    hwnd: 0,
                    pid: 0,
                    exe_path: detail.app,
                    title: detail.title,
                    class_name: String::new(),
                };
                if crate::guardrails::GuardrailPolicy::match_deny_lists(&info, &s.privacy)
                    != crate::guardrails::GuardReason::None
                {
                    return Err("That app or window is excluded from capture in BetterRecall.".to_string());
                }
                let kf = st
                    .get_keyframe(id)
                    .map_err(|_| "Could not read that screenshot.".to_string())?
                    .ok_or("No stored image for that capture.")?;
                if kf.bytes.is_empty() {
                    return Err("No stored image for that capture.".to_string());
                }
                (kf, id.to_string())
            }
        };
        let redactor = match self.core.describe_redactor() {
            Some(r) => r,
            None => {
                let mut b = raw.bytes;
                b.zeroize();
                return Err("Text recognition is not available, so the screenshot was not sent.".to_string());
            }
        };
        let cs = Arc::new(CancelSource::new());
        let ct = cs.token();
        struct JoinWatch {
            done: Arc<AtomicBool>,
            handle: Option<std::thread::JoinHandle<()>>,
        }
        impl Drop for JoinWatch {
            fn drop(&mut self) {
                self.done.store(true, Ordering::Release);
                if let Some(w) = self.handle.take() {
                    let _ = w.join();
                }
            }
        }
        let watch_done = Arc::new(AtomicBool::new(false));
        let watch_done_bg = watch_done.clone();
        let cs_bg = cs.clone();
        let cancel_ptr = cancel as *const AtomicBool as usize;
        // SAFETY: `_watch` joins the watcher thread on drop (including early return or unwind) before `cancel` can be invalidated.
        let watcher = std::thread::Builder::new()
            .name("BetterRecall.GateShotCancel".to_string())
            .spawn(move || {
                while !watch_done_bg.load(Ordering::Acquire) {
                    // SAFETY: `cancel_ptr` points to the caller's live `AtomicBool` until `JoinWatch::drop` sets `watch_done` and joins this thread.
                    let c = unsafe { &*(cancel_ptr as *const AtomicBool) };
                    if c.load(Ordering::Acquire) || locked() || epoch() != start_epoch {
                        cs_bg.cancel();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
            .ok();
        let _watch = JoinWatch { done: watch_done, handle: watcher };
        let redaction = br_contracts::mcp_prompt::RedactionLevel::of(&self.settings().privacy);
        let redacted = redactor.redact(
            &redact_id,
            br_core::OutgoingImage {
                bytes: raw.bytes,
                mime: raw.mime,
                width: raw.width,
                height: raw.height,
                redacted: false,
            },
            &ct,
        );
        let mut out = match redacted {
            Ok(img) if img.redacted => img,
            Ok(mut img) => {
                img.bytes.zeroize();
                return Err("Text recognition could not check the screenshot, so it was not sent.".to_string());
            }
            Err(e) => {
                return Err(e.to_string());
            }
        };
        let gate = crate::host::capture_app::nsfw_gate(s.privacy.nsfw_filter, || {
            self.worker
                .nsfw_check(&out.bytes, &out.mime, s.privacy.nsfw_threshold, &ct)
                .map(|r| r.dropped)
                .map_err(|e| e.to_string())
        });
        drop(_watch);
        if let Err(why) = gate {
            out.bytes.zeroize();
            return Err(why.to_string());
        }
        if cancel.load(Ordering::Acquire) || locked() || epoch() != start_epoch {
            out.bytes.zeroize();
            return Err(ERR_SHOT_CANCELLED.to_string());
        }
        let target_fmt = match req.format {
            ShotFormat::Png => "png",
            ShotFormat::Jpg => "jpeg",
        };
        let encoded = ImageCodec::scale_and_encode(
            &out.bytes,
            &out.mime,
            target_fmt,
            req.max_px as i32,
            85,
        );
        out.bytes.zeroize();
        let (mut bytes, _mime, w, h) = encoded?;
        if bytes.len() > MAX_SHOT_BYTES {
            bytes.zeroize();
            return Err(ERR_SHOT_TOO_BIG.to_string());
        }
        if cancel.load(Ordering::Acquire) || locked() || epoch() != start_epoch {
            bytes.zeroize();
            return Err(ERR_SHOT_CANCELLED.to_string());
        }
        let mut img = ShotImage::new(bytes, req.format, w, h);
        img.redaction = redaction;
        if img.epoch != start_epoch {
            return Err(ERR_SHOT_CANCELLED.to_string());
        }
        Ok(img)
    }

    fn confirm_gate_shot(
        &self,
        rule: &str,
        dest: &crate::host::gate::shots::ShotDest,
        img: &crate::host::gate::shots::ShotImage,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let s = self.settings();
        if !s.gate.screenshots_out_confirm {
            return Ok(false);
        }
        let bypass = self.core.settings().bypass();
        let (who, kind) = (ProgramId::rule(rule), AskKind::SendScreenshots(shot_target(dest)));
        if let Some(by) = bypass.covers(Some(&who), &kind) {
            self.audit_agent(&format!("gate screenshot bypass {by} (rule {rule})"));
            return Ok(false);
        }
        let answer = crate::host::gate_host::ask_shot_prompt(
            &self.opt.install_dir,
            rule,
            dest,
            img,
            &s.ui.theme,
            &s.ui.catppuccin_accent,
            &s.ui.language,
            cancel,
        );
        if answer == Ok(true) {
            bypass.note_approved(Some(&who), rule, kind);
        }
        answer
    }

    fn gate_init(self: &Arc<Self>) {
        br_core::GateGuard::sweep_leftovers(&self.opt.home);
        let me = Arc::downgrade(self);
        let notify: crate::host::gate_host::NotifyFn = Arc::new(move |title: &str, text: &str| {
            if let Some(h) = me.upgrade() {
                h.notify_as_written(Notification::RecallGate, title, &h.lang().say_about_rules(title, text), None);
            }
        });
        let me_shot = Arc::downgrade(self);
        let me_confirm = Arc::downgrade(self);
        let shots = crate::host::gate_host::ShotHooks {
            take: Arc::new(move |_rule, req, cancel| {
                let Some(h) = me_shot.upgrade() else {
                    return Err("BetterRecall is stopping.".to_string());
                };
                h.take_gate_shot(req, cancel)
            }),
            confirm: Arc::new(move |rule, dest, img, cancel| {
                let Some(h) = me_confirm.upgrade() else {
                    return Err(crate::host::gate::shots::ERR_SHOT_CANCELLED.to_string());
                };
                h.confirm_gate_shot(rule, dest, img, cancel)
            }),
        };
        let rt = crate::host::gate_host::GateRuntime::new(self.core.clone(), notify, shots);
        let listeners = self.gate_event_listeners.clone();
        rt.set_public_sink(Some(Arc::new(move |line: &str| {
            let list: Vec<GateEventListener> = listeners
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(_, cb)| cb.clone())
                .collect();
            for cb in list {
                cb(line);
            }
        })));
        *self.gate_rt.lock().unwrap_or_else(|e| e.into_inner()) = Some(rt.clone());
        let notice = DataPaths::gate_stays_on_notice(&self.opt.home);
        if SettingsStore::gate_auto_enabled() {
            self.gate_stays_on_due.store(true, Ordering::Release);
            if let Err(e) = std::fs::write(&notice, b"") {
                AgentLog::warn_err("Recall Gate notice not kept for the next start", &e.to_string());
            }
        } else if notice.exists() {
            self.gate_stays_on_due.store(true, Ordering::Release);
        }
        let mut guards = Vec::new();
        {
            let rt = Arc::downgrade(&rt);
            guards.push(AgentControl::on_panicked(
                self.as_ref(),
                Arc::new(move || {
                    if let Some(rt) = rt.upgrade() {
                        rt.on_panic();
                    }
                }),
            ));
        }
        {
            let rt = Arc::downgrade(&rt);
            guards.push(AgentControl::on_capture_stored(
                self.as_ref(),
                Arc::new(move |m: &CaptureMeta| {
                    if let Some(rt) = rt.upgrade() {
                        rt.capture_event(m);
                    }
                }),
            ));
        }
        *self.gate_guards.lock().unwrap_or_else(|e| e.into_inner()) = guards;
    }

    fn gate_start(&self) {
        if let Some(g) = self.gate_rt() {
            let s = self.core.settings().current();
            if self.gate.is_user_locked() {
                g.update_lock(true, true, s.ipc.work_while_locked);
            }
            g.set_enabled(s.gate.enabled);
            g.start();
        }
    }

    fn is_unlocked_for_rules(&self, s: &Settings) -> bool {
        self.gate.is_open_for_rules(br_contracts::developer::effective_require_unlock(s))
    }

    fn sync_gate_lock(&self, g: &crate::host::gate_host::GateRuntime, s: &Settings) {
        let stopped = self.gate.is_user_locked() || self.pause.has("keylocked") || self.pause.has("panic");
        g.update_lock(stopped, !self.is_unlocked_for_rules(s), s.ipc.work_while_locked);
    }

    // LOCK: rules learn of a lock at once; the status tick alone leaves up to a second in which a rule still starts.
    fn gate_lock_now(&self) {
        if let Some(g) = self.gate_rt() {
            self.sync_gate_lock(&g, &self.settings());
        }
    }

    fn gate_tick(&self, s: &Settings, store_open: bool) {
        let Some(g) = self.gate_rt() else {
            return;
        };
        g.set_enabled(s.gate.enabled);
        if !s.gate.enabled {
            return;
        }
        let user_locked = self.gate.is_user_locked();
        // LOCK: rules stop on user Lock, panic and passphrase wait; after an automatic relock a rule follows its while_locked key, else ipc.workWhileLocked.
        let allowed = !user_locked && (s.ipc.work_while_locked || self.is_unlocked_for_rules(s));
        let needs_pass = self.core.keys().needs_passphrase();
        g.wait_check(store_open, needs_pass, allowed, user_locked);
        g.set_wait_reason(if !store_open && needs_pass {
            crate::host::gate_host::WaitReason::Passphrase
        } else if user_locked && self.pause.has("panic") {
            crate::host::gate_host::WaitReason::Panic
        } else if user_locked {
            crate::host::gate_host::WaitReason::UserLock
        } else if !allowed {
            crate::host::gate_host::WaitReason::TimedRelock
        } else {
            crate::host::gate_host::WaitReason::None
        });
        if !store_open {
            g.reset_watch();
            return;
        }
        g.restart_after_purge();
        self.sync_gate_lock(&g, s);
        let paused = self.pause.paused_by_request();
        {
            let mut f = self.gate_flags.lock().unwrap_or_else(|e| e.into_inner());
            if f.0 != paused {
                f.0 = paused;
                g.pause_changed(paused);
            }
        }
        g.idle_tick();
        g.process_tick();
        g.file_tick();
        g.model_tick(self.pause.current().0.is_some());
        g.signal_tick();
        g.ha_tick();
    }

    fn status_tick(self: &Arc<Self>) {
        if self.core.settings().retry_failed_read() {
            self.reconcile_settings_guard();
            self.core.settings().renotify();
        }
        self.sync_screens_unread();
        self.power_mode_tick();
        let s = self.settings();
        self.laptop_power_tick(&s);
        let n = SystemProbe::notification();
        if Governance::pause_keyframes(n, &s.capture) {
            if !self.pause.has("fullscreen") {
                self.pause.set("fullscreen", None);
            }
        } else {
            self.pause.clear("fullscreen");
        }
        let cap_started = self.capture_started.load(Ordering::Acquire);
        if cap_started && self.audio_needs_sync_now(&s) {
            self.sync_audio_sources();
        }
        self.drop_finished_audio();
        let _ = self.loopback.check_health(tick_count64());
        let now_ms = tick_count64();
        let mut dropping_changed = false;
        for src in self.open_audio_sources() {
            dropping_changed |= src.update_dropping_at(now_ms).is_some();
        }
        if dropping_changed {
            self.raise_status(true);
        }

        let store_open = self.store().is_some();
        Self::sync_key_lock_pause(&self.pause, store_open, self.core.keys().needs_passphrase());
        if (self.pause.has("keylost")
            || self.pause.has("storeerror")
            || self.pause.has(PAUSE_HISTORY_NEWER)
            || self.pause.has("keylocked"))
            && store_open
            && let Some(mut done) =
                crate::util::try_lock_recover(&self.store_open_done, "store_open_done")
            && self.store_open_steps(&mut done)
        {
            AgentLog::info("store open, found by the status check");
        }
        self.gate_tick(&s, store_open);
        self.bypass_tick();
        self.names_ignore_tick();
        let offer = self.updater.offer(s.update.auto);
        self.urgent_tick();
        self.update_notice_tick(offer.as_ref());
        self.raise_status(false);
        let check_lock = self.connect_checks_left.load(Ordering::Acquire) != 0;
        if let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            if !win.session_events_on() {
                let (me, win_cb) = (Arc::downgrade(self), win.clone());
                win.invoke(move || {
                    win_cb.register_session_events();
                    if let Some(h) = me.upgrade() {
                        h.match_lock_state(session_locked_now(), tick_count64());
                    }
                });
            } else if check_lock {
                let me = Arc::downgrade(self);
                win.invoke(move || {
                    if let Some(h) = me.upgrade() {
                        h.check_lock_after_connect(session_locked_now(), tick_count64());
                    }
                });
            }
            let tip = self.status_tip();
            let win_cb = win.clone();
            win.invoke(move || {
                win_cb.set_update_dot(offer.is_some());
                if let Some(tip) = tip {
                    win_cb.update_tip(&tip);
                }
            });
        }
    }

    fn update_notice_tick(&self, offer: Option<&UpdateOffer>) {
        let page = balloon_click_page_for(Notification::UpdateAvailable);
        self.update_notice_tick_with(offer, &Self::fullscreen_now, &|title, body| self.say_balloon(title, body, page));
    }

    #[doc(hidden)]
    pub fn update_notice_tick_with(
        &self,
        offer: Option<&UpdateOffer>,
        fullscreen: &dyn Fn() -> bool,
        show: &dyn Fn(&str, &str) -> bool,
    ) {
        let version = offer.map(|o| o.version.clone());
        let is_due = {
            let mut st = self.update_notice.lock().unwrap_or_else(|e| e.into_inner());
            let is_same = st.seen == version;
            st.seen = version;
            is_same && !st.is_told
        };
        let Some(offer) = offer.filter(|o| is_due && o.urgent.is_none() && !self.updater.is_loading() && self.is_first_run_done()) else {
            return;
        };
        let told = self.told(Notification::UpdateAvailable, fullscreen, &|| {
            show("Update available", &format!("BetterRecall {} is available. Click to open the update page.", offer.version))
        });
        if told {
            self.update_notice.lock().unwrap_or_else(|e| e.into_inner()).is_told = true;
        }
    }

    fn told(&self, kind: Notification, fullscreen: &dyn Fn() -> bool, show: &dyn Fn() -> bool) -> bool {
        let ns = self.settings().notifications;
        match br_contracts::notifications::decide_for(&ns, kind, ns.quiet_fullscreen && ns.is_on(kind) && fullscreen()) {
            NotifyDecision::Muted => {
                AgentLog::info(&format!("notification muted: {}", kind.id()));
                true
            }
            NotifyDecision::Held => false,
            NotifyDecision::Show => {
                let is_shown = show();
                if is_shown {
                    self.update_notice.lock().unwrap_or_else(|e| e.into_inner()).is_told = true;
                }
                is_shown
            }
        }
    }

    // PRIVACY: what ran out says so once; the suggestion never turns anything on, it only opens the page for the features that asked.
    fn bypass_tick(&self) {
        let store = self.store();
        let tick = Bypass::tick(self.core.settings(), store.as_deref());
        if !tick.timed_out.is_empty() {
            self.audit_agent(&format!("bypass ended time {}", bypass_ids(&tick.timed_out)));
            let names: Vec<&str> = tick.timed_out.iter().map(|f| f.label()).collect();
            self.notify(
                Notification::Privacy,
                "BetterRecall asks again",
                &format!("The time without asking is over: {}.", names.join(", ")),
                Some("settings:security"),
            );
            self.bypass_balloon.store(true, Ordering::Release);
            self.raise_status(true);
        }
        let on = !self.core.settings().bypass().active().is_empty();
        if self.settings().ui.bypass_notice && !self.bypass_notice_shown.swap(true, Ordering::AcqRel) && !on {
            self.notify(Notification::Privacy, "Bypass permissions was turned off", BYPASS_NOTICE_TEXT, Some("settings:security"));
            self.bypass_balloon.store(true, Ordering::Release);
        }
        if on && tick.timed_out.is_empty() && self.bypass_balloon.swap(false, Ordering::AcqRel) {
            self.take_balloon_back();
        }
        if !tick.programs_ended.is_empty() {
            self.audit_agent(&format!("bypass ended time program ({})", tick.programs_ended.join(", ")));
            self.raise_status(true);
        }
        let can_allow = || {
            self.core.keys().hello_available() || br_core::crypto::UnlockPassword::new(&self.opt.home).is_set()
        };
        for ask in tick.asks.into_iter().filter(|_| can_allow()) {
            self.notify(
                Notification::BypassHint,
                "BetterRecall",
                &format!(
                    "{} asked {} times in a minute. Block it, or allow only this program for {} minutes?",
                    ask.name, ask.count, ask.minutes
                ),
                Some(&format!("{PROGRAM_ASK_CLICK}{}", ask.id)),
            );
        }
    }

    // PRIVACY: "Ignore" holds for one outage. It ends when the detector has worked or when hiding names or addresses is switched on again.
    fn names_ignore_tick(&self) {
        let worked = self.keyframes().is_some_and(|k| k.take_entities_worked());
        if !self.names_ignore_over.swap(false, Ordering::AcqRel) && !worked {
            return;
        }
        let Some(left) = br_contracts::notices::without(&self.settings().ui.notices_hidden, br_contracts::notices::NAMES_READABLE) else {
            return;
        };
        if let Some(err) = self.core.settings().try_update(&serde_json::json!({ "ui": { "noticesHidden": left } })) {
            AgentLog::warn(&format!("notice about readable names not reset, tried again: {err}"));
            self.names_ignore_over.store(true, Ordering::Release);
        }
    }

    fn bypass_ends(&self) -> Vec<BypassEnd> {
        let bypass = self.core.settings().bypass();
        let features = bypass.active().into_iter().filter_map(|b| {
            BypassFeature::parse(&b.feature).map(|f| (f.label().to_string(), b.until))
        });
        features.chain(bypass.programs().into_iter().map(|p| (p.name, Some(p.until)))).collect()
    }

    fn ask_again(&self) {
        let bypass = self.core.settings().bypass();
        if bypass.active().is_empty() && bypass.programs().is_empty() {
            return;
        }
        bypass.end_all();
        if let Err(e) = self.core.settings().end_bypass(&BypassFeature::ALL, self.store().as_deref()) {
            AgentLog::warn_err("bypass: end not saved, tried again", &e);
        }
        self.audit_agent("bypass off tray");
        self.raise_status(true);
    }

    fn audit_agent(&self, verb: &str) {
        if let Some(st) = self.store()
            && let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                ts: Utc::now(),
                pipe: "agent".to_string(),
                client_pid: std::process::id() as i32,
                client_image: String::new(),
                verb: verb.to_string(),
                result_count: 1,
                query_sha256: String::new(),
            })
        {
            AgentLog::warn_err("audit append failed", &e.to_string());
        }
    }

    fn status_tip(&self) -> Option<String> {
        if self.panic_armed() {
            return None;
        }
        let bypass = bypass_until(&self.bypass_ends(), Local::now());
        let name = if self.updater.offer(false).is_some() { "BetterRecall (update available)" } else { "BetterRecall" };
        Some(match bypass {
            Some(until) => format!("{name}: {until}. {}", self.status_line()),
            None => format!("{name}: {}", self.status_line()),
        })
    }

    pub fn sync_key_lock_pause(pause: &PauseController, store_open: bool, needs_passphrase: bool) {
        if !store_open && needs_passphrase {
            pause.set("keylocked", None);
        }
    }

    fn status_line(&self) -> String {
        let (reason, until) = self.pause.current();
        let s = self.settings();
        let Some(reason) = reason else {
            if !self.capture_started.load(Ordering::Acquire) {
                return "Starting".to_string();
            }
            if self.release_key_revoked() {
                return "BetterRecall's installed files are signed with a key that has been withdrawn. Update BetterRecall.".to_string();
            }
            if !VcRuntime::present() {
                return "Capturing (search off: install the Microsoft Visual C++ 2015-2022 Redistributable, x64)".to_string();
            }
            if Self::capture_state(
                true,
                false,
                s.capture.enabled,
                self.capture().is_some_and(|c| c.capture_stalled()),
            )
            .1
            {
                return "Not capturing: no images from the screen".to_string();
            }
            if s.ocr.enabled
                && self.keyframes().is_some_and(|k| {
                    ocr_missing_warning(k.ocr_not_installed() || self.no_windows_language(&s), &s)
                })
            {
                return if !s.privacy.require_text_recognition {
                    "Capturing (screens saved without text redaction: text recognition not installed)"
                } else if self.no_windows_language(&s) {
                    "Not saving new screens: no Windows language with text recognition"
                } else {
                    "Not saving new screens: text recognition not installed"
                }
                .to_string();
            }
            if s.ocr.enabled && self.keyframes().is_some_and(|k| k.ocr_failing()) {
                return if ocr_failure_drops_keyframes(&s) {
                    "Not saving new screens: text recognition failing".to_string()
                } else {
                    "Capturing (keyframes without text: text recognition failing)".to_string()
                };
            }
            if s.replay.enabled
                && let Some(err) = self.capture().and_then(|c| c.replay_last_error())
                && err.starts_with("encoder failed")
            {
                return format!("Capturing (replay {err})");
            }
            if let Some(budget) = self.keyframes().and_then(|k| k.budget_status()) {
                return budget;
            }
            return "Capturing".to_string();
        };

        match reason.as_str() {
            "consent" if self.core.settings().load_error().is_some() => {
                "Waiting for consent (settings.json unreadable, defaults in use until you save)"
                    .to_string()
            }
            "consent" => "Waiting for consent".to_string(),
            "keylocked" => "Locked: enter passphrase".to_string(),
            "keylost" => "Data key missing: purge all in Danger zone to start over".to_string(),
            "storeerror" => "Paused: storage could not be opened, retrying".to_string(),
            PAUSE_HISTORY_NEWER if self.key_lost_detail.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(br_contracts::HISTORY_UNREADABLE) => {
                "Paused: the history is damaged. Restore a backup".to_string()
            }
            PAUSE_HISTORY_NEWER => "Paused: the history was made by a newer version. Update BetterRecall".to_string(),
            "lock" => "Paused: session locked".to_string(),
            "panic" => "Paused after panic: unlock to resume".to_string(),
            "fullscreen" => "Paused: fullscreen".to_string(),
            "bench" => "Paused: testing this PC".to_string(),
            "restore" => "Paused: read the message about the restore first".to_string(),
            "storage" if self.storage_floor_detail().is_some() => "Paused: drive nearly full".to_string(),
            "storage" => "Paused: storage limit".to_string(),
            "mcp" => {
                let by = self
                    .mcp_paused_by
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                match until {
                    Some(u) => {
                        let local: DateTime<Local> = u.with_timezone(&Local);
                        format!("Paused by {by} until {}", local.format("%H:%M"))
                    }
                    None => format!("Paused by {by}"),
                }
            }
            _ => match until {
                Some(u) => {
                    let local: DateTime<Local> = u.with_timezone(&Local);
                    format!("Paused until {}", local.format("%H:%M"))
                }
                None => "Paused".to_string(),
            },
        }
    }

    fn raise_status(&self, force: bool) {
        let st = self.get_status();
        let warnings_str = st
            .warnings
            .as_ref()
            .map(|w| w.join(","))
            .unwrap_or_default();
        let pipes_open = self.is_unlocked_for_pipes();
        let now_ms = tick_count64();
        let reindex_key = {
            let mut rp = self
                .last_reindex_push
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match st.reindex.as_ref() {
                None => {
                    *rp = ReindexPushState::default();
                    String::new()
                }
                Some(rx) => {
                    let (push_done, push_eta) = if !rx.active {
                        (rx.done, rx.eta_secs)
                    } else {
                        let pct_changed = (rx.done - rp.last_done).abs() * 100 >= rx.total.max(1);
                        let finished = rx.total > 0 && rx.done >= rx.total && rx.done != rp.last_done;
                        let time_elapsed = (rx.done != rp.last_done || rx.eta_secs != rp.last_eta)
                            && now_ms.saturating_sub(rp.last_push_ms) >= 10_000;
                        if force || pct_changed || finished || time_elapsed {
                            (rx.done, rx.eta_secs)
                        } else {
                            (rp.last_done, rp.last_eta)
                        }
                    };
                    format!(
                        "{},{},{},{:?},{:?},{},{},{:?}",
                        rx.offer_ocr,
                        rx.offer_embed,
                        rx.active,
                        rx.phase,
                        rx.state,
                        rx.total,
                        push_done,
                        push_eta
                    )
                }
            }
        };
        let gpu_key = st
            .gpu_yield
            .as_ref()
            .map(|g| {
                let names: Vec<&str> = g.programs.iter().map(|p| p.name.as_str()).collect();
                format!("{}:{}", g.mode, names.join(","))
            })
            .unwrap_or_default();
        let key = format!(
            "{}|{}|{:?}|{:?}|{}|{}|{}|{:?}|{}|{pipes_open}|{warnings_str}|{reindex_key}|{gpu_key}|{:?}|{:?}|{}|{}|{:?}|{:?}|{:?}|{:?}",
            st.capturing,
            st.paused,
            st.pause_reason,
            st.paused_until,
            st.locked,
            st.device,
            st.queue.pending,
            st.audio,
            st.user_paused,
            st.wgc_border,
            st.amd_ep,
            super::fallbacks::generation(),
            st.excluded_visible,
            st.bypass,
            st.bypass_programs,
            st.pause_detail,
            st.update_offer
        );
        {
            let mut last = self
                .last_status_key
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !force && *last == key {
                return;
            }
            *last = key;
        }
        if let Some(ref rx) = st.reindex {
            let mut rp = self
                .last_reindex_push
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            rp.last_done = rx.done;
            rp.last_eta = rx.eta_secs;
            rp.last_push_ms = now_ms;
        }
        let listeners: Vec<StatusListener> = self
            .status_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, cb)| cb.clone())
            .collect();
        for cb in listeners {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(&st))).is_err() {
                AgentLog::warn("StatusChanged handler panicked");
            }
        }
    }

    fn text_index_step(&self) {
        let Some(store) = self.store() else { return };
        match store.rebuild_text_index(TEXT_INDEX_STEP) {
            Ok(_) | Err(StoreError::Disposed | StoreError::Cancelled) => {}
            Err(e) => AgentLog::warn_err("text index", &e.to_string()),
        }
    }

    fn daily_tpm_check(&self) {
        if self.store().is_none() {
            return;
        }
        let due = {
            let last = self
                .last_tpm_health_check
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            last.is_none_or(|t| Utc::now().signed_duration_since(t) >= ChronoDuration::hours(24))
        };
        if !due {
            return;
        }
        let was = self.core.keys().tpm_key_at_risk();
        let _ = self.core.keys().check_tpm_health();
        *self
            .last_tpm_health_check
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Utc::now());
        if self.core.keys().tpm_key_at_risk() != was {
            self.raise_status(true);
        }
    }

    // LOCK: the store-open steps run in the reply to a recovery code and on the status timer, and a maintenance can take minutes, so it gets its own thread.
    fn maintenance_beside(&self) {
        let me = self.weak_self.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Err(e) = thread::Builder::new()
            .name("BetterRecall.Maintenance".to_string())
            .spawn(move || {
                if let Some(h) = me.upgrade() {
                    h.maintenance();
                }
            })
        {
            AgentLog::warn_err("maintenance not started, the next one is in an hour", &e.to_string());
        }
    }

    fn maintenance(&self) {
        let _one = self.maintaining.lock().unwrap_or_else(|e| e.into_inner());
        self.daily_tpm_check();
        let Some(store) = self.store() else { return };
        let sw = Instant::now();
        let mut skip_logged = self.retention_skip_logged.load(Ordering::Acquire);
        let allowed = Self::retention_allowed(Some(self.core.settings()), &mut skip_logged);
        self.retention_skip_logged
            .store(skip_logged, Ordering::Release);
        let allowed = self.core.settle_limits() && allowed;
        let s = self.settings();
        let allowed = allowed && self.date_trusted(&store, s.retention.days);
        match store.run_maintenance(&s, allowed) {
            Ok(()) => {
                AgentLog::info(&format!(
                    "maintenance done in {} ms",
                    sw.elapsed().as_millis()
                ));
                self.storage_check();
            }
            Err(e) => AgentLog::warn_err("maintenance", &e.to_string()),
        }
    }

    fn date_trusted(&self, store: &EncryptedStore, retention_days: i32) -> bool {
        let mut clock = self.retention_clock.lock().unwrap_or_else(|e| e.into_inner());
        let saved = store.get_meta(RETENTION_CLOCK_META_KEY).ok().flatten();
        clock.load(saved.as_deref());
        let newest = if saved.is_none() {
            store.stats().ok().and_then(|s| s.newest).map(|t| t.timestamp_millis())
        } else {
            None
        };
        let ok = clock.allow(
            Utc::now().timestamp_millis(),
            tick_count64(),
            retention_days,
            newest,
        );
        if let Err(e) = store.set_meta(RETENTION_CLOCK_META_KEY, Some(&clock.to_json())) {
            AgentLog::warn_err("maintenance: clock state not saved", &e.to_string());
        }
        ok
    }

    pub fn retention_allowed(settings: Option<&SettingsStore>, skip_logged: &mut bool) -> bool {
        let ok = settings.is_none_or(|s| s.load_error().is_none());
        if !ok && !*skip_logged {
            AgentLog::warn(
                "maintenance: settings.json is unreadable; retention and thinning skipped until it is reset or fixed",
            );
        } else if ok && *skip_logged {
            AgentLog::info(
                "maintenance: settings.json readable again; retention and thinning resume",
            );
        }
        *skip_logged = !ok;
        ok
    }

    fn release_key_revoked(&self) -> bool {
        br_integrity::startup_key_revoked() || self.updater.installed_key_revoked()
    }

    pub fn capture_state(
        started: bool,
        paused: bool,
        enabled: bool,
        stalled: bool,
    ) -> (bool, bool) {
        let running = started && !paused && enabled;
        (running && !stalled, running && stalled)
    }

    fn sync_dev_mode_active(&self, s: &Settings, from_settings_change: bool) {
        let now_active = br_contracts::developer::active(s);
        let was_active = self.dev_mode_active.swap(now_active, Ordering::AcqRel);
        if now_active == was_active {
            return;
        }
        let db = self.store();
        if now_active {
            AgentLog::warn(
                "developer mode is on: security, privacy and integrity are not guaranteed",
            );
            if let Err(e) = br_contracts::developer::record_taint(
                &self.opt.home,
                &Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            ) {
                AgentLog::warn_err("developer-mode-used write failed", &e.to_string());
            }
            if !self.dev_guard_logged.swap(true, Ordering::AcqRel) {
                AgentLog::warn("dev mode: guard not enforced");
            }
            if !from_settings_change {
                if let Some(ref st) = db
                    && let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                        ts: Utc::now(),
                        pipe: "agent".to_string(),
                        client_pid: std::process::id() as i32,
                        client_image: String::new(),
                        verb: "developer mode on".to_string(),
                        result_count: 1,
                        query_sha256: String::new(),
                    })
                {
                    AgentLog::warn_err("audit append for developer mode on failed", &e.to_string());
                }
                if let Err(e) = br_core::privacy_log::append(
                    &self.opt.home,
                    Utc::now(),
                    "developer mode on",
                    &[],
                ) {
                    AgentLog::warn_err("privacy.log append failed", &e.to_string());
                }
            }
        } else {
            if !from_settings_change || !br_contracts::developer::machine_flag_present() {
                if let Some(ref st) = db
                    && let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                        ts: Utc::now(),
                        pipe: "agent".to_string(),
                        client_pid: std::process::id() as i32,
                        client_image: String::new(),
                        verb: "developer mode off".to_string(),
                        result_count: 1,
                        query_sha256: String::new(),
                    })
                {
                    AgentLog::warn_err("audit append for developer mode off failed", &e.to_string());
                }
                if let Err(e) = br_core::privacy_log::append(
                    &self.opt.home,
                    Utc::now(),
                    "developer mode off",
                    &[],
                ) {
                    AgentLog::warn_err("privacy.log append failed", &e.to_string());
                }
            }
            self.reconcile_settings_guard();
        }
        let toast = if now_active {
            "Developer Mode is on. Security, privacy and integrity are not guaranteed."
        } else {
            "Developer Mode is off."
        };
        self.notify(Notification::DeveloperMode, "BetterRecall", toast, Some("settings:about"));
        self.raise_status(true);
    }

    // PRIVACY: Reconcile privacy settings against the HMAC-protected guard file and restore out-of-app weakenings unless Developer Mode is active.
    fn reconcile_settings_guard(&self) {
        if br_contracts::developer::active(&self.settings()) {
            if !self.dev_guard_logged.swap(true, Ordering::AcqRel) {
                AgentLog::warn("dev mode: guard not enforced");
            }
            br_core::SettingsGuard::settle_bypass(
                &self.opt.home,
                self.core.keys(),
                self.core.settings(),
                self.store().as_deref(),
            );
            return;
        }
        use br_core::{GuardCheckOutcome, SettingsGuard};
        if self.setup_lowered.swap(false, Ordering::AcqRel) {
            self.notify(
                Notification::Privacy,
                "BetterRecall privacy changed",
                "BetterRecall Lite was chosen in Setup. Lite does not remove names and addresses from captured text.",
                Some("settings:redaction"),
            );
        }
        let db = self.store();
        match SettingsGuard::check_and_reconcile(
            &self.opt.home,
            self.core.keys(),
            self.core.settings(),
            db.as_deref(),
        ) {
            GuardCheckOutcome::Restored {
                keys,
                guard_tampered,
                ..
            } => {
                self.snapshot_without_listener();
                let keys_str = keys.join(", ");
                *self
                    .privacy_guard_notice
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) =
                    Some((guard_tampered, keys.iter().map(|k| (*k).to_string()).collect()));
                if let Some(ref st) = db {
                    if guard_tampered
                        && let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                            ts: Utc::now(),
                            pipe: "agent".to_string(),
                            client_pid: std::process::id() as i32,
                            client_image: String::new(),
                            verb: "settings guard tampered".to_string(),
                            result_count: 1,
                            query_sha256: String::new(),
                        })
                    {
                        AgentLog::warn_err(
                            "audit append for guard tamper failed",
                            &e.to_string(),
                        );
                    }
                    if let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                        ts: Utc::now(),
                        pipe: "agent".to_string(),
                        client_pid: std::process::id() as i32,
                        client_image: String::new(),
                        verb: format!("settings restored {keys_str}"),
                        result_count: keys.len() as i32,
                        query_sha256: String::new(),
                    }) {
                        AgentLog::warn_err(
                            "audit append for settings restore failed",
                            &e.to_string(),
                        );
                    }
                }
                if guard_tampered
                    && let Err(e) = br_core::privacy_log::append(
                        &self.opt.home,
                        Utc::now(),
                        "settings_guard_tampered",
                        &keys,
                    )
                {
                    AgentLog::warn_err("privacy.log append failed", &e.to_string());
                }
                if let Err(e) = br_core::privacy_log::append(
                    &self.opt.home,
                    Utc::now(),
                    "settings_restored",
                    &keys,
                ) {
                    AgentLog::warn_err("privacy.log append failed", &e.to_string());
                }
                let names = br_contracts::guarded_key_names(&keys);
                let toast_body = if guard_tampered {
                    format!(
                        "BetterRecall's privacy record was changed outside the app. Restored: {names}"
                    )
                } else {
                    format!(
                        "Privacy settings were changed outside BetterRecall and were restored: {names}"
                    )
                };
                self.notify_privacy("BetterRecall privacy restored", &toast_body);
                AgentLog::warn(&format!(
                    "settings restored from guard (tampered={guard_tampered}): {keys_str}"
                ));
            }
            GuardCheckOutcome::GuardTampered | GuardCheckOutcome::BadMac => {
                *self
                    .privacy_guard_notice
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some((true, Vec::new()));
                if let Some(ref st) = db
                    && let Err(e) = st.append_audit(&br_contracts::AuditEntry {
                        ts: Utc::now(),
                        pipe: "agent".to_string(),
                        client_pid: std::process::id() as i32,
                        client_image: String::new(),
                        verb: "settings guard tampered".to_string(),
                        result_count: 1,
                        query_sha256: String::new(),
                    })
                {
                    AgentLog::warn_err("audit append for guard tamper failed", &e.to_string());
                }
                if let Err(e) = br_core::privacy_log::append(
                    &self.opt.home,
                    Utc::now(),
                    "settings_guard_tampered",
                    &[],
                ) {
                    AgentLog::warn_err("privacy.log append failed", &e.to_string());
                }
                self.notify_privacy(
                    "BetterRecall privacy record changed",
                    "BetterRecall's privacy record was changed outside the app.",
                );
                AgentLog::warn("settings guard tampered outside the app");
            }
            GuardCheckOutcome::FirstUseWritten => {
                AgentLog::info("settings-guard.json created (first use)");
            }
            GuardCheckOutcome::UpdatedStronger => {
                AgentLog::info("settings-guard.json updated to keep stronger privacy settings");
            }
            GuardCheckOutcome::Unchanged | GuardCheckOutcome::Skipped(_) => {}
        }
    }

    fn open_audio_sources(&self) -> Vec<Arc<TranscriptSource>> {
        let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
        st.system_audio.iter().chain(st.mic_audio.iter()).cloned().collect()
    }

    pub fn capture_drops_status(&self) -> (Option<CaptureDrops>, DateTime<Utc>) {
        let counts = self
            .keyframes()
            .map(|k| k.drop_counts())
            .unwrap_or_default();
        let nsfw = self.scheduler().map_or(0, |sc| sc.dropped() as i64);
        let now = Utc::now();
        let mut w = self
            .capture_drops_window
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if now - w.0 >= ChronoDuration::hours(24) {
            *w = (now, counts, nsfw);
        }
        let delta = KeyframeDropCounts {
            unchecked: counts.unchecked.saturating_sub(w.1.unchecked),
            ocr_timeouts: counts.ocr_timeouts.saturating_sub(w.1.ocr_timeouts),
            worker_busy: counts.worker_busy.saturating_sub(w.1.worker_busy),
            superseded: counts.superseded.saturating_sub(w.1.superseded),
            held_total: counts.held_total.saturating_sub(w.1.held_total),
            hold_recovered: counts.hold_recovered.saturating_sub(w.1.hold_recovered),
        };
        let delta_nsfw = nsfw.saturating_sub(w.2);
        (capture_drops_of(delta, delta_nsfw, w.0), w.0)
    }

    pub fn replay_text_behind_secs(&self) -> i64 {
        self.capture()
            .map_or(0, |c| c.replay_text_behind_secs())
    }

    fn warnings_with(&self, replay_text: Option<&ReplayTextStatus>) -> Option<Vec<String>> {
        let mut list = Vec::new();
        if self.open_audio_sources().iter().any(|s| s.dropping()) {
            list.push("audio-dropping".to_string());
        }
        if self.core.settings().load_error().is_some() {
            list.push("settings-unreadable".to_string());
        }
        if !VcRuntime::present() {
            list.push("vc-runtime-missing".to_string());
        }
        if self.supervisor.integrity_failed() {
            list.push("files-damaged".to_string());
        }
        if br_core::install_integrity::dev_mode_bypassed() {
            list.push("files-damaged-dev-mode".to_string());
        }
        if self.release_key_revoked() {
            list.push("release-key-revoked".to_string());
        }
        if !self.supervisor.is_held()
            && let Some(rt) = replay_text
        {
            list.push(CaptureService::replay_text_warning_code(rt.reason).to_string());
        }
        let capture_running =
            self.capture_started.load(Ordering::Acquire) && self.pause.current().0.is_none() && self.settings().capture.enabled;
        if capture_running {
            if let Some(code) = self.capture().and_then(|c| c.wgc_blocked_warning()) {
                list.push(code.to_string());
            } else if self.capture().is_some_and(|c| c.capture_stalled()) {
                list.push(
                    self.capture()
                        .map_or("capture-stalled", |c| c.current_stall_code())
                        .to_string(),
                );
            } else if self.capture().is_some_and(|c| c.some_outputs_stalled()) {
                list.push("capture-output-stalled".to_string());
            }
            if self.capture().is_some_and(|c| c.any_wgc_active()) {
                list.push("capture-wgc".to_string());
            }
        }
        let s = self.settings();
        if s.ocr.enabled {
            let no_language = self.no_windows_language(&s);
            if self.keyframes().is_some_and(|k| ocr_missing_warning(k.ocr_not_installed() || no_language, &s)) {
                list.push(ocr_missing_code(no_language, s.privacy.require_text_recognition).to_string());
            } else if self.keyframes().is_some_and(|k| k.ocr_failing()) {
                list.push(ocr_failure_warning_code(&s).to_string());
            }
            if (s.privacy.redact_names || s.privacy.redact_addresses) && self.keyframes().is_some_and(|k| k.entities_missing()) {
                list.push("ner-unavailable".to_string());
            }
        } else if ocr_off_warning(&s) {
            list.push("ocr-off".to_string());
        }
        let scheduler = self.scheduler();
        if scheduler.as_ref().is_some_and(|sc| sc.search_model_unfit()) {
            list.push(br_contracts::SEARCH_MODEL_UNFIT.to_string());
        }
        match scheduler.map(|sc| sc.last_decision()).as_deref() {
            Some("model-missing") => list.push(br_contracts::SEARCH_MODEL_MISSING.to_string()),
            Some(br_contracts::FILTER_MODEL_MISSING) => list.push(br_contracts::FILTER_MODEL_MISSING.to_string()),
            _ => {}
        }
        if self.core.keys().tpm_key_at_risk() {
            list.push("tpm-key-at-risk".to_string());
        }
        if self.core.keys().dpapi_fallback_notice() {
            list.push("key-protection-dpapi".to_string());
        }
        if self.settings().ui.bypass_notice && self.core.settings().bypass().active().is_empty() {
            list.push(br_core::ipc::command_processor::BYPASS_REPLACED.to_string());
        }
        if self.settings().security.os_integrity && self.os_integrity.critical_open() {
            list.push("os-integrity".to_string());
        }
        if let Some((tampered, ref keys)) = *self
            .privacy_guard_notice
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            if tampered && keys.is_empty() {
                list.push("privacy-tampered".to_string());
            } else if tampered {
                list.push(format!("privacy-tampered:{}", keys.join(", ")));
            } else if !keys.is_empty() {
                list.push(format!("privacy-restored:{}", keys.join(", ")));
            }
        }
        if list.is_empty() { None } else { Some(list) }
    }

    fn store_stats(&self) -> StoreStats {
        let now = tick_count64();
        {
            let cache = self.stats_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((ref st, at)) = *cache
                && now.saturating_sub(at) < 5000
            {
                return st.clone();
            }
        }
        let st = self
            .store()
            .and_then(|s| s.stats().ok())
            .unwrap_or_default();
        *self.stats_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((st.clone(), now));
        st
    }

    fn index_queue(&self, stats: &StoreStats) -> Option<br_contracts::IndexQueueStatus> {
        let rate = self.scheduler().and_then(|s| s.jobs_per_min());
        let was = self.index_queue_long.load(Ordering::Acquire);
        let (status, long) = crate::scheduling::index_queue_status(
            i64::from(stats.pending_embeddings),
            stats.pending_new,
            rate,
            was,
        );
        self.index_queue_long.store(long, Ordering::Release);
        status
    }

    pub fn clear_for_resume(pause: &PauseController, reason: &str) {
        match reason {
            "mcp" => {}
            "ipc" => pause.clear("ipc"),
            _ => {
                pause.clear("user");
                pause.clear("ipc");
            }
        }
        pause.clear("mcp");
    }

    pub fn stop_session_writers(&self) {
        let should_run = {
            let mut st = self.stop_writers.lock().unwrap_or_else(|e| e.into_inner());
            if st.started {
                while !st.done {
                    st = self
                        .stop_writers_cv
                        .wait(st)
                        .unwrap_or_else(|e| e.into_inner());
                }
                return;
            }
            st.started = true;
            true
        };
        if should_run {
            let core = self.core.clone();
            let stop_hook = self
                .on_stop_pipes_for_test
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let cap = self.capture();
            let kf = self.keyframes();
            let sched = self.scheduler();
            let rx = self.reindex();
            let sup = self.supervisor.clone();

            let t1 = thread::spawn(move || {
                core.stop_pipes();
                if let Some(h) = stop_hook {
                    h();
                }
            });
            let t2 = thread::spawn(move || {
                if let Some(c) = cap {
                    c.stop();
                }
            });
            let t3 = thread::spawn(move || {
                if let Some(k) = kf {
                    k.stop();
                }
            });
            let t4 = thread::spawn(move || {
                if let Some(s) = sched {
                    s.stop();
                }
            });
            let t5 = thread::spawn(move || {
                if let Some(r) = rx {
                    let lid = r.take_hello_listener_id();
                    if lid != 0 {
                        sup.remove_hello_listener(lid);
                    }
                    r.shutdown();
                }
            });
            let _ = t1.join();
            let _ = t2.join();
            let _ = t3.join();
            let _ = t4.join();
            let _ = t5.join();

            let mut st = self.stop_writers.lock().unwrap_or_else(|e| e.into_inner());
            st.done = true;
            self.stop_writers_cv.notify_all();
        }
    }

    fn stop_background_work(&self) {
        self.cts.cancel();
        {
            let (lock, cv) = &*self.timer_stop;
            let mut stop = lock.lock().unwrap_or_else(|e| e.into_inner());
            *stop = true;
            cv.notify_all();
        }
        if let Some(st) = self.store() {
            st.cancel_maintenance();
        }
    }

    pub fn end_session_shutdown(self: &Arc<Self>) {
        self.core.backup().cancel();
        self.stop_background_work();
        let store = self.store();
        let me = self.clone();
        let writer_budget = Duration::from_millis(
            self.end_session_writer_budget_ms_for_test
                .load(Ordering::Acquire),
        );
        run_bounded("end session: stop writers", writer_budget, move || {
            me.stop_session_writers()
        });
        let me = self.clone();
        run_bounded(
            "end session: held transcripts",
            Duration::from_millis(500),
            move || me.flush_held_transcripts(),
        );
        if let Some(ref st) = store
            && let Err(e) = st.checkpoint_timeout(Duration::from_millis(1500))
        {
            AgentLog::warn_err("end session: checkpoint", &e.to_string());
        }
    }

    fn on_end_session(self: &Arc<Self>) {
        AgentLog::info("session ending: stopping pipes and writers, checkpointing the store");
        self.end_session_shutdown();
        AgentLog::flush();
        self.request_quit_with_source("end_session");
    }

    pub fn set_on_stop_pipes_for_test(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .on_stop_pipes_for_test
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    pub fn set_end_session_writer_budget_for_test(&self, budget: Duration) {
        self.end_session_writer_budget_ms_for_test
            .store(budget.as_millis().max(1) as u64, Ordering::Release);
    }

    pub fn set_catalog_for_test(&self, catalog: Option<br_fetch::Catalog>) {
        *self
            .catalog_for_test
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = catalog;
    }

    pub fn set_on_worker_restart_for_test(&self, hook: Option<RestartHook>) {
        *self
            .on_worker_restart_for_test
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[doc(hidden)]
    pub fn update_downloading_for_test(&self) -> bool {
        self.update_downloading.load(Ordering::Acquire)
    }

    pub fn set_update_test_config(&self, cfg: Option<UpdateTestConfig>) {
        self.updater.set_test_config(cfg);
    }

    pub fn updater(&self) -> &Arc<UpdateManager> {
        &self.updater
    }

    fn bench_cancel_source(&self) -> Arc<CancelSource> {
        let local = Arc::new(CancelSource::new());
        let mut list = self
            .bench_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        list.retain(|w| w.strong_count() > 0);
        list.push(Arc::downgrade(&local));
        local
    }

    pub fn is_busy_for_auto_update(&self) -> bool {
        self.models_downloading.load(Ordering::Acquire)
            || self.update_downloading.load(Ordering::Acquire)
            || self.core.is_export_running()
            || crate::util::try_lock_recover(&self.bench_lock, "bench_lock").is_none()
    }

    // PRIVACY: an urgent update interrupts nothing that writes or deletes the user's data: new work is refused first, then it goes on only if none runs. Pause, lock and panic are kept in holds.json over the restart.
    #[doc(hidden)]
    pub fn hold_work_for_update(&self) -> bool {
        self.core.hold_work(true);
        let is_loading = self.models_downloading.load(Ordering::Acquire) || self.update_downloading.load(Ordering::Acquire);
        let is_free = !(is_loading || self.is_user_work_running());
        if is_free {
            self.save_holds();
        } else {
            AgentLog::info("auto-update: the urgent update waits for work that must not be cut off");
            self.core.hold_work(false);
        }
        is_free
    }

    fn is_user_work_running(&self) -> bool {
        crate::util::try_lock_recover(&self.save_lock, "save_lock").is_none()
            || self.last_acts.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|a| !a.is_finished())
            || self.core.is_work_running()
    }

    // LOCK: a Setup that still runs after `limit` no longer holds the user's work. From then on work and Setup exclude each other through the fence: Setup gives up while work runs, and no work starts once Setup closes BetterRecall.
    #[doc(hidden)]
    pub fn late_setup_tick(&self, limit: Duration) {
        let fence = self.updater.fence();
        if self.updater.is_setup_late(limit) {
            if self.core.is_work_held() && !self.is_update_step.load(Ordering::Acquire) && !fence.is_setup_closing() {
                AgentLog::warn("auto-update: Setup takes too long; saving, export, backup and delete work again");
                let gate = fence.clone();
                self.core.set_work_gate(Some(Arc::new(move || gate.enter().map(|u| Box::new(u) as _))));
                self.core.hold_work(false);
            }
            if self.core.has_work_gate() && self.is_user_work_running() {
                drop(fence.enter());
            }
        } else if self.core.has_work_gate() && !self.updater.is_applying() {
            self.core.set_work_gate(None);
        }
        fence.leave_if(|| !self.is_user_work_running());
    }

    #[doc(hidden)]
    pub fn urgent_tick(&self) {
        self.updater.settle_install(Utc::now());
        self.late_setup_tick(LATE_SETUP);
        if !self.core.is_work_held() || self.updater.is_applying() || self.is_update_step.load(Ordering::Acquire) {
            self.held_ticks.store(0, Ordering::Release);
        } else if self.held_ticks.fetch_add(1, Ordering::AcqRel) > 0 {
            self.core.hold_work(false);
        }
        self.urgent_told_tick_with(&Self::fullscreen_now, &|title, body| {
            self.say_balloon(title, body, balloon_click_page_for(Notification::UpdateAvailable))
        });
    }

    #[doc(hidden)]
    pub fn urgent_told_tick_with(&self, fullscreen: &dyn Fn() -> bool, show: &dyn Fn(&str, &str) -> bool) {
        let (done, failed) = (self.updater.urgent_install_to_tell(), self.updater.urgent_failure_to_tell());
        if (done.is_none() && failed.is_none()) || (self.settings().notifications.quiet_fullscreen && fullscreen()) {
            return;
        }
        if done.is_some_and(|d| show("Urgent update installed", &urgent_done_text(&d))) {
            self.updater.note_urgent_install(None);
        }
        if failed.is_some_and(|f| show("Urgent update not installed", &urgent_failed_text(&f.version))) {
            self.updater.note_urgent_failure_told();
        }
    }

    // LOCK: new work stays refused from `may_cut_in` until the step has ended, whatever the status tick sees; then only a started Setup keeps the hold.
    #[doc(hidden)]
    pub fn run_update_step(&self, step: impl FnOnce() -> AutoStepOutcome) -> AutoStepOutcome {
        struct Hold<'a>(&'a AgentHost, Option<AutoStepOutcome>);
        impl Drop for Hold<'_> {
            fn drop(&mut self) {
                if self.1 != Some(AutoStepOutcome::Applied) {
                    self.0.core.hold_work(false);
                }
                self.0.is_update_step.store(false, Ordering::Release);
            }
        }
        self.is_update_step.store(true, Ordering::Release);
        let mut hold = Hold(self, None);
        let out = step();
        hold.1 = Some(out);
        out
    }

    fn tell_urgent_update(&self, version: &str, reason: &str) -> bool {
        self.say_balloon(
            "Urgent update",
            &format!("BetterRecall {version} repairs a critical problem and is installed now. BetterRecall restarts. Reason: {reason}"),
            balloon_click_page_for(Notification::UpdateAvailable),
        )
    }

    // PRIVACY: An install restarts the agent, so it waits while the user paused, locked or used panic.
    #[doc(hidden)]
    pub fn idle_and_busy_for_auto_update(&self, idle_ms: i64) -> (i64, bool) {
        let idle_ms = if self.held_by_user() { 0 } else { idle_ms };
        (idle_ms, self.is_busy_for_auto_update())
    }

    #[doc(hidden)]
    pub fn set_capture_for_test(&self, cap: Arc<CaptureService>) {
        *self.capture.lock().unwrap_or_else(|e| e.into_inner()) = Some(cap);
    }

    #[doc(hidden)]
    pub fn sampler_for_test(&self) -> Arc<ReplaySampler> {
        self.sampler.clone()
    }

    fn sync_auto_updater(self: &Arc<Self>) {
        let want = self.settings().update.auto && self.updater.can_install();
        let mut slot = self
            .auto_update_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !want {
            if let Some(mut handle) = slot.take() {
                drop(slot);
                handle.stop();
            }
            return;
        }
        if slot.is_some() {
            return;
        }
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let cts = CancelSource::new();
        let ct = cts.token();
        let stop_bg = stop.clone();
        let weak = Arc::downgrade(self);
        let thread = thread::Builder::new()
            .name("BetterRecall.AutoUpdate".to_string())
            .spawn(move || {
                let mut wait = AUTO_INITIAL_DELAY;
                loop {
                    let (lock, cv) = &*stop_bg;
                    let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *g || ct.is_cancelled() {
                        return;
                    }
                    let (g2, _) = cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner());
                    if *g2 || ct.is_cancelled() {
                        return;
                    }
                    drop(g2);
                    let Some(h) = weak.upgrade() else { return };
                    let auto_on = h.settings().update.auto;
                    if !auto_on {
                        return;
                    }
                    if !h.is_first_run_done() {
                        wait = AUTO_WAKE_INTERVAL;
                        continue;
                    }
                    let was_revoked = h.release_key_revoked();
                    let step = AutoStep {
                        idle_and_busy: &|| h.idle_and_busy_for_auto_update(crate::native::idle_milliseconds()),
                        on_metered_download: &|version, bytes| h.notify_security_update(version, bytes),
                        on_new_models: &|version, app, models| h.notify_model_update(version, app, models),
                        may_cut_in: &|| h.hold_work_for_update(),
                        tell_urgent: &|version, reason| h.tell_urgent_update(version, reason),
                    };
                    let out = h.run_update_step(|| h.updater.auto_step_as(Utc::now(), auto_on, &step, &ct));
                    if h.release_key_revoked() != was_revoked {
                        h.raise_status(true);
                    }
                    wait = if out == AutoStepOutcome::WaitsForWork { URGENT_WAKE_INTERVAL } else { AUTO_WAKE_INTERVAL };
                }
            })
            .ok();
        if let Some(t) = thread {
            *slot = Some(AutoUpdateHandle {
                stop,
                cts,
                thread: Some(t),
            });
        }
    }

    #[doc(hidden)]
    pub fn notify_security_update(&self, version: &str, bytes: u64) {
        *self.security_notice.lock().unwrap_or_else(|e| e.into_inner()) = Some((version.to_string(), bytes));
        self.flush_security_notice();
    }

    fn notify_model_update(&self, version: &str, app: u64, models: u64) -> bool {
        let page = balloon_click_page_for(Notification::ModelUpdate);
        self.notify_model_update_with(version, app, models, &Self::fullscreen_now, &|title, body| {
            self.say_balloon(title, body, page)
        })
    }

    #[doc(hidden)]
    pub fn notify_model_update_with(
        &self,
        version: &str,
        app: u64,
        models: u64,
        fullscreen: &dyn Fn() -> bool,
        show: &dyn Fn(&str, &str) -> bool,
    ) -> bool {
        self.told(Notification::ModelUpdate, fullscreen, &|| {
            show("New AI models", &model_update_text(version, app, models))
        })
    }

    fn flush_security_notice(&self) {
        let page = balloon_click_page_for(Notification::SecurityUpdate);
        self.flush_security_notice_with(&Self::fullscreen_now, &|title, body| self.say_balloon(title, body, page));
    }

    #[doc(hidden)]
    pub fn flush_security_notice_with(&self, fullscreen: &dyn Fn() -> bool, show: &dyn Fn(&str, &str) -> bool) {
        let mut slot = self.security_notice.lock().unwrap_or_else(|e| e.into_inner());
        let Some((version, bytes)) = slot.as_ref() else {
            return;
        };
        let Some(done) = self.updater.is_downloaded(version) else {
            return;
        };
        let told = self.told(Notification::SecurityUpdate, fullscreen, &|| {
            show("Security update", &security_update_text(version, *bytes, done))
        });
        if told {
            self.updater.metered_notice_told(version);
            *slot = None;
        }
    }

    fn stop_auto_updater(&self) {
        let handle = self
            .auto_update_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mut h) = handle {
            h.stop();
        }
    }

    #[doc(hidden)]
    pub fn set_auto_updater_handle_for_test(&self, cts: CancelSource, thread: JoinHandle<()>) {
        let mut slot = self
            .auto_update_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = Some(AutoUpdateHandle {
            stop: Arc::new((Mutex::new(false), Condvar::new())),
            cts,
            thread: Some(thread),
        });
    }

    #[doc(hidden)]
    pub fn stop_auto_updater_for_test(&self) {
        self.stop_auto_updater();
    }

    pub fn apply_setup_language(&self, code: &str) -> bool {
        if !br_contracts::settings::UI_LANGUAGES.contains(&code) {
            AgentLog::warn("setup language ignored");
            return true;
        }
        let patch = serde_json::json!({ "ui": { "language": code } });
        if let Some(err) = self.core.settings().try_update(&patch) {
            AgentLog::warn_err("setup language", &err);
            return false;
        }
        self.snapshot_without_listener();
        AgentLog::info(&format!("language {code} (from Setup)"));
        true
    }

    pub fn apply_setup_theme(&self, theme: &str) -> bool {
        if !br_contracts::settings::UI_THEMES.contains(&theme) || !self.core.settings().is_new() {
            AgentLog::info("setup theme ignored: not a new install or not a theme");
            return true;
        }
        let patch = serde_json::json!({ "ui": { "theme": theme } });
        if let Some(err) = self.core.settings().try_update(&patch) {
            AgentLog::warn_err("setup theme", &err);
            return false;
        }
        self.snapshot_without_listener();
        AgentLog::info(&format!("theme {theme} (from Setup)"));
        true
    }

    pub fn apply_setup_edition(&self, edition: &str) -> bool {
        if !br_contracts::edition::EDITIONS.contains(&edition) {
            AgentLog::warn(&format!("setup edition '{edition}' ignored"));
            return true;
        }
        let patch = serde_json::json!({ "inference": { "edition": edition } });
        let before = self.core.settings().current();
        if let Some(err) = self.core.settings().try_update(&patch) {
            AgentLog::warn_err("setup edition", &err);
            return false;
        }
        // PRIVACY: Lite drops name and address redaction. The choice made in Setup stands, but it is written to privacy.log and shown once the baseline is checked.
        let weakened = br_contracts::weakened_keys(&before, &self.core.settings().current());
        if !weakened.is_empty() && DataPaths::settings_guard_file(&self.opt.home).exists() {
            self.core.settings().approve_weaker(&weakened);
            self.setup_lowered.store(true, Ordering::Release);
            if let Err(e) = br_core::privacy_log::append(
                &self.opt.home,
                Utc::now(),
                "settings_weakened",
                &weakened,
            ) {
                AgentLog::warn_err("privacy.log append failed", &e.to_string());
            }
        }
        if before.inference.edition != edition {
            self.forget_models_later();
        }
        self.snapshot_without_listener();
        AgentLog::info(&format!("edition {edition} (from Setup)"));
        true
    }

    pub fn apply_setup_models_later(&self, later: bool) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return false;
        };
        let stored = self.core.settings().current();
        let edition = br_contracts::Edition::parse(&stored.inference.edition);
        let models_dir = DataPaths::models_dir(&self.opt.home, &stored);
        let missing = if later && self.is_edition_set_pending() {
            crate::host::models::edition_set_missing(&models_dir, &catalog, edition)
        } else {
            Vec::new()
        };
        let mark = (!missing.is_empty()).then(|| edition.as_str().to_string());
        if let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_needed(&self.opt.home), |l| {
            let mut changed = l.later != mark;
            if changed || mark.is_none() {
                changed |= l.drop_later(|_| true);
            }
            l.later.clone_from(&mark);
            for id in &missing {
                if l.add(id, &[]) {
                    l.later_added.insert(id.clone());
                    changed = true;
                }
            }
            changed
        }) {
            AgentLog::warn(&format!("models-needed.json: {e}"));
            return false;
        }
        if mark.is_some() {
            AgentLog::info(&format!(
                "edition {}: models later (from Setup), offered: {}",
                edition.as_str(),
                missing.join(", ")
            ));
        }
        true
    }

    fn models_later(&self, edition: br_contracts::Edition) -> bool {
        br_contracts::ModelFileList::load(&DataPaths::models_needed(&self.opt.home)).later.as_deref()
            == Some(edition.as_str())
    }

    fn forget_models_later(&self) {
        if let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_needed(&self.opt.home), |l| {
            let dropped = l.drop_later(|_| true);
            l.later.take().is_some() || dropped
        }) {
            AgentLog::warn(&format!("models-needed.json: {e}"));
        }
    }

    fn settle_models_later(&self, models_dir: &std::path::Path, catalog: &br_fetch::Catalog) {
        let pending = self.is_edition_set_pending();
        let states = br_fetch::installed_state(models_dir, catalog);
        let complete =
            |id: &str| states.iter().any(|(c, st)| c == id && *st == br_fetch::ComponentState::Complete);
        if let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_needed(&self.opt.home), |l| {
            let dropped = l.drop_later(complete);
            (!pending && l.later.take().is_some()) || dropped
        }) {
            AgentLog::warn(&format!("models-needed.json: {e}"));
        }
    }

    pub fn audio_models_ready(&self) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return true;
        };
        let live = self.core.settings().effective();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live);
        let states = br_fetch::installed_state(&models_dir, &catalog);
        let installed = |id: &str| {
            states
                .iter()
                .any(|(cid, st)| cid == id && *st == br_fetch::ComponentState::Complete)
        };
        let needed = crate::host::models::audio_components(&live, &installed);
        let ok = crate::host::models::audio_models_ready_in(&states, &needed);
        self.audio_models_ok.store(ok, Ordering::Release);
        self.audio_models_checked_at.store(tick_count64(), Ordering::Release);
        ok
    }

    fn text_models_missing(&self) -> Vec<String> {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return Vec::new();
        };
        let live = self.core.settings().effective();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live);
        let entities = crate::privacy::RedactionOptions::from_privacy(&live.privacy).entities();
        let needs_ocr_model = !live.ocr.engine.eq_ignore_ascii_case("windows");
        br_fetch::installed_state(&models_dir, &catalog)
            .into_iter()
            .filter(|(id, state)| {
                ((id == "ocr" && needs_ocr_model) || (id == "ner" && entities))
                    && *state != br_fetch::ComponentState::Complete
            })
            .map(|(id, _)| id)
            .collect()
    }

    fn queue_vectorless_screens_in_full(&self) {
        let edition = br_contracts::Edition::parse(&self.core.settings().current().inference.edition);
        if edition != br_contracts::Edition::Full {
            return;
        }
        let Some(st) = self.store() else { return };
        match st.queue_vectorless_screens() {
            Ok(0) => {}
            Ok(n) => {
                AgentLog::info(&format!(
                    "{n} screen{} without a vector queued for the image model",
                    if n == 1 { "" } else { "s" }
                ));
                if let Some(sc) = self.scheduler() {
                    sc.signal();
                }
            }
            Err(e) => AgentLog::warn(&format!("queueing screens without a vector failed: {e}")),
        }
    }

    fn tell_setup_model_mode(&self, models_dir: &std::path::Path, catalog: &br_fetch::Catalog, lite: bool, target: &str) {
        use br_contracts::edition::SETUP_MODEL_MODE_VALUE;
        if !StartupRegistration::is_installed(&self.opt.install_dir, &self.opt.home) {
            return;
        }
        let stored = StartupRegistration::read_setup_value(SETUP_MODEL_MODE_VALUE);
        if let Some(mode) =
            crate::host::models::setup_mode_after_download(models_dir, catalog, lite, target, stored.as_deref())
            && stored.as_deref() != Some(mode)
            && let Err(e) = StartupRegistration::write_setup_value(SETUP_MODEL_MODE_VALUE, mode)
        {
            AgentLog::warn_err("model set for Setup not saved", &e);
        }
    }

    fn finish_model_updates(&self) {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        let models_dir = DataPaths::models_dir(&self.opt.home, &self.core.settings().current());
        match br_fetch::finish_model_updates(&models_dir, &catalog) {
            Ok(ids) if ids.is_empty() => {}
            Ok(ids) => AgentLog::info(&format!(
                "models: finished an update that had stopped halfway: {}",
                ids.join(", ")
            )),
            Err(e) => AgentLog::warn(&format!("models: finishing an update failed: {e}")),
        }
    }

    pub fn prune_stale_models(&self) {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        let stored = self.core.settings().current();
        let edition = br_contracts::Edition::parse(&stored.inference.edition);
        let models_dir = DataPaths::models_dir(&self.opt.home, &stored);
        self.prune_after_bench(&models_dir, &catalog);
        let stale = crate::host::models::stale_components(&models_dir, &catalog, edition);
        if stale.is_empty() || self.models_downloading.load(Ordering::Acquire) {
            return;
        }
        let ids: Vec<&str> = stale.iter().map(String::as_str).collect();
        match self.remove_models_held(&models_dir, &catalog, &ids) {
            Ok(()) => AgentLog::info(&format!(
                "edition {}: removed models {}",
                edition.as_str(),
                stale.join(", ")
            )),
            Err(e) => AgentLog::warn(&format!(
                "edition {}: removing {} failed, retried at next start: {e}",
                edition.as_str(),
                stale.join(", ")
            )),
        }
    }

    fn edition_download_target(&self) -> Option<&'static str> {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return None;
        };
        let stored = self.core.settings().current();
        let edition = br_contracts::Edition::parse(&stored.inference.edition);
        let models_dir = DataPaths::models_dir(&self.opt.home, &stored);
        let cancelled = {
            let mut slot = self.edition_fetch_cancelled.lock().unwrap_or_else(|e| e.into_inner());
            *slot = slot.filter(|t| *t == edition.as_str());
            slot.is_some()
        };
        if cancelled
            || !crate::host::models::edition_set_pending(&models_dir, &catalog, edition)
            || self.models_later(edition)
        {
            return None;
        }
        let target = edition.as_str();
        let mut tried = self.edition_fetches.lock().unwrap_or_else(|e| e.into_inner());
        if tried.contains(&target) {
            return None;
        }
        tried.push(target);
        AgentLog::info(&format!("edition {target}: model set incomplete, fetching it"));
        Some(target)
    }

    fn ui_leaving(&self) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
        self.quit_requested_at.load(Ordering::Acquire) != 0
            || self.loop_ended.load(Ordering::Acquire)
            || self.updater.is_applying()
            || crate::setup_running(&self.opt.home)
            // SAFETY: GetSystemMetrics takes only a constant index.
            || unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0
    }

    fn on_ui_ended(self: &Arc<Self>, pid: u32, code: u32) {
        use crate::host::ui_tether::{UiEndAction, ui_end_action};
        let leaving = self.ui_leaving();
        let action = {
            let mut at = self.ui_restarted_at.lock().unwrap_or_else(|e| e.into_inner());
            let now = tick_count64();
            let action = ui_end_action(code, leaving, *at, now);
            if action == UiEndAction::Restart {
                *at = Some(now);
            }
            action
        };
        if action == UiEndAction::Restart {
            AgentLog::warn(&format!(
                "UI pid {pid} crashed (exit code 0x{code:08X}); starting it again once"
            ));
            if self.restart_crashed_ui() {
                return;
            }
        }
        AgentLog::info(&format!(
            "UI pid {pid} ended (exit code 0x{code:08X}); quitting with it"
        ));
        self.request_quit_with_source("UI ended");
    }

    fn restart_crashed_ui(self: &Arc<Self>) -> bool {
        use crate::host::ui_tether::{RestartedUi, UI_CONNECT_WAIT, wait_for_restarted_ui};
        // PRIVACY: the unlock belonged to the window that crashed; the new one asks again.
        if let Some(g) = self.gate_rt() {
            g.cancel_shots();
        }
        self.gate.close();
        self.gate_lock_now();
        self.thumbs.clear_cache();
        self.raise_status(true);
        let Some(mut child) = UiLauncher::spawn(&self.opt.install_dir, &["--hidden"]) else {
            return false;
        };
        let pid = child.id();
        self.ui_restart_pid.store(pid, Ordering::Release);
        if self.ui_tether.tracked() == pid {
            self.ui_restart_pid.store(0, Ordering::Release);
        }
        let weak = Arc::downgrade(self);
        let spawned = thread::Builder::new()
            .name("BetterRecall.UiRestart".to_string())
            .spawn(move || {
                let waits = || {
                    weak.upgrade()
                        .is_some_and(|h| h.ui_restart_pid.load(Ordering::Acquire) == pid)
                };
                let end = wait_for_restarted_ui(&mut child, UI_CONNECT_WAIT, &waits);
                let why = match end {
                    RestartedUi::Connected | RestartedUi::Ended(0) => return,
                    RestartedUi::Ended(code) => {
                        format!("ended before it connected (exit code 0x{code:08X})")
                    }
                    RestartedUi::Hung => {
                        format!("did not connect within {} s", UI_CONNECT_WAIT.as_secs())
                    }
                };
                let Some(h) = weak.upgrade() else { return };
                if h.ui_restart_pid
                    .compare_exchange(pid, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return;
                }
                if end == RestartedUi::Hung {
                    let _ = child.kill();
                }
                AgentLog::warn(&format!("UI pid {pid} {why}; quitting with it"));
                h.request_quit_with_source("UI ended");
            });
        if spawned.is_err() {
            AgentLog::warn("UI restart: wait thread did not start");
        }
        true
    }

    fn edition_model_set(&self) -> br_fetch::ModelSet {
        match br_contracts::Edition::parse(&self.core.settings().current().inference.edition) {
            br_contracts::Edition::Lite => br_fetch::ModelSet::Lite,
            br_contracts::Edition::Full => br_fetch::ModelSet::Full,
        }
    }

    #[doc(hidden)]
    pub fn settle_update_models(&self) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return true;
        };
        let models_dir = DataPaths::models_dir(&self.opt.home, &self.core.settings().current());
        let running = self.updater.running_version();
        match br_fetch::settle_staged(&models_dir, &catalog, self.edition_model_set(), &running, &|v| self.updater.is_offered(v)) {
            Ok(br_fetch::Leftover::Nothing) => {}
            Ok(br_fetch::Leftover::Switched(ids)) => {
                AgentLog::info(&format!("models: new ones from the update are in place: {}", ids.join(", ")));
            }
            Ok(br_fetch::Leftover::Unfinished(plan)) => {
                AgentLog::info("models: the update came without all of its new models; loading the rest");
                *self.models_to_finish.lock().unwrap_or_else(|e| e.into_inner()) = Some(plan);
            }
            Ok(other) => AgentLog::info(&format!("models: staged for an update: {other:?}")),
            Err(e) => {
                AgentLog::warn(&format!("models: the new ones from the update were not switched in: {e}"));
                return !models_dir.join(br_fetch::STAGED_DIR).exists();
            }
        }
        true
    }

    #[doc(hidden)]
    pub fn start_model_fetches_for_test(self: &Arc<Self>) {
        self.start_model_fetches();
    }

    #[doc(hidden)]
    pub fn finish_update_models(&self, mut plan: br_fetch::ModelPlan) -> bool {
        plan.install_bytes = 0;
        let ct = self.cts.token();
        let mut failures = 0;
        loop {
            let models_dir = DataPaths::models_dir(&self.opt.home, &self.core.settings().current());
            if br_fetch::staged_plan(&models_dir).is_none_or(|(p, _)| p.version != plan.version) {
                return true;
            }
            let Ok((catalog, _)) = self.effective_catalog() else {
                return true;
            };
            let (set, selection) = (self.edition_model_set(), br_fetch::Selection::load(&models_dir));
            plan.components.retain(|c| br_fetch::wants_staged(&catalog, set, &selection, &c.id));
            let Some(first) = plan.components.first().map(|c| c.id.clone()) else {
                self.drop_update_models(&models_dir);
                return true;
            };
            let metered = self.updater.metered();
            if metered.holds(&first) {
                if !metered.wait(&first, &ct) {
                    return true;
                }
                continue;
            }
            match self.load_update_models(&models_dir, &plan, &first) {
                Ok(loaded) => return loaded,
                Err(br_fetch::FetchError::Cancelled) if ct.is_cancelled() => return true,
                Err(br_fetch::FetchError::Cancelled) => {}
                Err(e) if e.may_pass() => {
                    AgentLog::warn(&format!("models: the update's new models were not loaded, trying again later: {e}"));
                    if !self.fetch_later(&first, &mut failures) {
                        return true;
                    }
                }
                Err(e) => {
                    AgentLog::warn(&format!("models: the update's new models were not loaded, the old ones stay: {e}"));
                    self.drop_update_models(&models_dir);
                    return true;
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn leave_models_dir(&self, old_dir: &std::path::Path) {
        let is_current = || DataPaths::models_dir(&self.opt.home, &self.core.settings().current()) == old_dir;
        if std::fs::symlink_metadata(old_dir.join(br_fetch::STAGED_DIR)).is_err() {
            return;
        }
        let ct = self.cts.token();
        let dropped = br_fetch::ModelsDirLock::acquire(old_dir, None, &|| ct.is_cancelled() || is_current())
            .and_then(|lock| if is_current() { Ok(()) } else { br_fetch::discard_staged(old_dir, &lock) });
        match dropped {
            Ok(()) | Err(br_fetch::FetchError::Cancelled) => {}
            Err(e) => AgentLog::warn(&format!("models: the old folder's staging folder was not removed: {e}")),
        }
    }

    fn drop_update_models(&self, models_dir: &std::path::Path) {
        let dropped = br_fetch::ModelsDirLock::try_acquire(models_dir)
            .and_then(|l| l.map_or(Err(br_fetch::FetchError::InUse), |l| br_fetch::discard_staged(models_dir, &l)));
        if let Err(e) = dropped {
            AgentLog::warn(&format!("models: the staging folder was not removed: {e}"));
        }
    }

    fn load_update_models(
        &self,
        models_dir: &std::path::Path,
        plan: &br_fetch::ModelPlan,
        target: &str,
    ) -> Result<bool, br_fetch::FetchError> {
        use br_fetch::FetchError;
        let (catalog, is_test) = self.effective_catalog().map_err(|e| FetchError::Catalog(e.to_string()))?;
        let applying = || self.updater.is_applying();
        let ctx = crate::host::models::DownloadContext {
            models_dir,
            catalog: &catalog,
            fast_retries: is_test,
            downloading_flag: &self.models_downloading,
            update_downloading_flag: Some(&self.update_downloading),
            update_applying: Some(&applying),
            needed: None,
            audio: &[],
            worker: None,
        };
        let _claim = crate::host::models::claim_download(&ctx).map_err(|_| FetchError::InUse)?;
        let mut opts = plan.install_options();
        opts.base_url.clone_from(&catalog.base_url);
        let lock = br_fetch::ModelsDirLock::try_acquire(models_dir)?.ok_or(FetchError::InUse)?;
        let (res, stop) = self.run_agent_download(target, |note, ct| {
            let mut emit = |p: ModelsProgress| note(&p);
            let sink = crate::host::models::ThrottledSink::new(&mut emit);
            br_fetch::stage(models_dir, plan, &opts, &lock, &sink, &|| ct.is_cancelled())
        });
        if stop == AgentStop::User && res.is_err() {
            AgentLog::info("models: the user stopped the update's new models; the next start loads the rest");
            self.updater.metered().set_user_started(target, false);
            let edition = br_contracts::Edition::parse(&self.core.settings().current().inference.edition);
            *self.edition_fetch_cancelled.lock().unwrap_or_else(|e| e.into_inner()) = Some(edition.as_str());
            self.filter_download_cancelled.store(true, Ordering::Release);
            return Ok(false);
        }
        res?;
        let ids = {
            let _hold = self.supervisor.hold_stopped();
            let (set, selection) = (self.edition_model_set(), br_fetch::Selection::load(models_dir));
            let wanted = |id: &str| br_fetch::wants_staged(&catalog, set, &selection, id);
            br_fetch::switch_staged(models_dir, &catalog, &plan.version, &wanted, &lock)?
        };
        AgentLog::info(&format!("models: new ones from the update are in place: {}", ids.join(", ")));
        self.updater.metered().models_changed();
        self.settle_models_later(models_dir, &catalog);
        self.audio_models_checked_at.store(i64::MIN, Ordering::Release);
        self.refresh_ocr_installed();
        Ok(true)
    }

    fn run_agent_download<T>(
        &self,
        target: &str,
        download: impl FnOnce(&dyn Fn(&ModelsProgress), &CancelToken) -> T,
    ) -> (T, AgentStop) {
        let slot = || self.agent_download.lock().unwrap_or_else(|e| e.into_inner());
        let cancel = Arc::new(CancelSource::linked(&self.cts.token()));
        let note = |p: &ModelsProgress| {
            *slot() = Some((
                br_contracts::AgentDownload { target: target.to_string(), progress: p.clone() },
                cancel.clone(),
            ));
        };
        let (out, metered) = self
            .updater
            .metered()
            .run_unmetered(target, &cancel.token(), |ct| download(&note, ct));
        let mut running = slot();
        if running.as_ref().is_some_and(|(_, c)| Arc::ptr_eq(c, &cancel)) {
            *running = None;
        }
        let stop = if metered {
            AgentStop::Metered
        } else if cancel.token().is_cancelled() && !self.cts.token().is_cancelled() {
            AgentStop::User
        } else {
            AgentStop::None
        };
        (out, stop)
    }

    fn models_download_to_end(&self, target: &str) -> Result<(), AgentError> {
        self.models_download_part_to_end(target, target)
    }

    fn models_download_part_to_end(&self, target: &str, part: &str) -> Result<(), AgentError> {
        let mut last = None;
        let (res, stop) = self.run_agent_download(target, |note, ct| {
            self.models_download_synced(
                part,
                &mut |p| {
                    note(&p);
                    last = Some(p);
                },
                ct,
            )
        });
        let stopped = stop == AgentStop::Metered;
        if stop == AgentStop::User && last.as_ref().is_none_or(|p| p.phase != "done") {
            AgentLog::info(&format!("models: the user stopped the download of {target}"));
            self.updater.metered().set_user_started(target, false);
            if Self::brings_filter(target) {
                self.filter_download_cancelled.store(true, Ordering::Release);
            }
            return Err(AgentError::InvalidOperation(STOPPED_BY_USER.to_string()));
        }
        res?;
        match last {
            Some(p) if stopped && p.phase == "cancelled" => {
                Err(AgentError::InvalidOperation(STOPPED_METERED.to_string()))
            }
            Some(p) if p.phase != "done" => {
                Err(AgentError::Other(p.error.unwrap_or(p.phase)))
            }
            _ => Ok(()),
        }
    }

    fn fetch_later(&self, target: &str, failures: &mut usize) -> bool {
        let metered = self.updater.metered();
        metered.set_user_started(target, false);
        let pause = crate::host::metered::retry_pause(*failures);
        *failures += 1;
        metered.pause(target, pause, &self.cts.token())
    }

    fn is_edition_set_pending(&self) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return false;
        };
        let stored = self.core.settings().current();
        crate::host::models::edition_set_pending(
            &DataPaths::models_dir(&self.opt.home, &stored),
            &catalog,
            br_contracts::Edition::parse(&stored.inference.edition),
        )
    }

    fn download_edition_set(&self, target: &'static str) {
        self.fetch_edition_set(target);
        self.edition_fetches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|t| *t != target);
    }

    fn fetch_edition_set(&self, target: &'static str) {
        let ct = self.cts.token();
        let mut busy = 0;
        let mut failures = 0;
        loop {
            if self.updater.metered().holds(EDITION_SET_TARGET) {
                if !self.updater.metered().wait(EDITION_SET_TARGET, &ct)
                    || !self.is_edition_set_pending()
                {
                    return;
                }
                continue;
            }
            match self.models_download_to_end(EDITION_SET_TARGET) {
                Ok(()) => {
                    self.updater.metered().set_user_started(EDITION_SET_TARGET, false);
                    AgentLog::info(&format!("edition {target}: model set fetched"));
                    return;
                }
                Err(AgentError::InvalidOperation(ref m))
                    if m == br_core::CommandProcessor::ERR_MODELS_BUSY && busy < 30 =>
                {
                    busy += 1;
                    if !self.updater.metered().pause(EDITION_SET_TARGET, Duration::from_secs(10), &ct) {
                        return;
                    }
                    if !self.is_edition_set_pending() {
                        self.updater.metered().set_user_started(EDITION_SET_TARGET, false);
                        return;
                    }
                }
                Err(ref e) if stopped_metered(e) => {}
                Err(ref e) if stopped_by_user(e) => {
                    *self.edition_fetch_cancelled.lock().unwrap_or_else(|e| e.into_inner()) = Some(target);
                    return;
                }
                Err(e) => {
                    AgentLog::warn(&format!(
                        "edition {target}: model set not fetched, trying again later: {e}"
                    ));
                    busy = 0;
                    if !self.fetch_later(EDITION_SET_TARGET, &mut failures)
                        || !self.is_edition_set_pending()
                    {
                        return;
                    }
                }
            }
        }
    }

    pub fn fetch_nsfw_models(&self) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return true;
        };
        let live = self.core.settings().current();
        let eff = br_contracts::edition::effective_settings(&live, br_core::win32::windows_build());
        if !eff.privacy.nsfw_filter {
            return true;
        }
        let models_dir = DataPaths::models_dir(&self.opt.home, &live);
        let states: std::collections::HashMap<String, br_fetch::ComponentState> =
            br_fetch::installed_state(&models_dir, &catalog)
                .into_iter()
                .collect();
        let mut targets: Vec<&'static str> = Vec::new();
        if catalog.component(br_contracts::nsfw::FILTER_COMPONENT).is_some()
            && self.filter_wanted_now(&eff)
            && !self.filter_download_cancelled.load(Ordering::Acquire)
            && !crate::host::models::filter_removed(&models_dir, &catalog)
            && !self.models_later(br_contracts::Edition::parse(&live.inference.edition))
            && states.get(br_contracts::nsfw::FILTER_COMPONENT)
                != Some(&br_fetch::ComponentState::Complete)
        {
            targets.push(br_contracts::nsfw::FILTER_COMPONENT);
        }
        if states.get("embeddinggemma-2") == Some(&br_fetch::ComponentState::Partial)
            && br_contracts::Edition::parse(&live.inference.edition) != br_contracts::Edition::Lite
            && crate::host::models::head_update(&models_dir, &catalog).is_some()
        {
            targets.push("embeddinggemma-2");
        }
        if targets.is_empty() {
            return true;
        }
        if self.updater.metered().holds(targets[0]) {
            return self.updater.metered().wait(targets[0], &self.cts.token())
                && self.fetch_nsfw_models();
        }
        AgentLog::info(&format!(
            "models: fetching explicit-image filter models: {}",
            targets.join(", ")
        ));
        let mut all_ok = true;
        for id in targets {
            let part = if id == br_contracts::embedding_models::COMPONENT_FULL { HEAD_UPDATE_TARGET } else { id };
            match self.models_download_part_to_end(id, part) {
                Ok(()) => AgentLog::info(&format!("models: {id} fetched")),
                Err(ref e) if stopped_metered(e) => return self.fetch_nsfw_models(),
                Err(ref e) if stopped_by_user(e) => return true,
                Err(e) => {
                    AgentLog::warn(&format!("models: {id} not fetched: {e}"));
                    all_ok = false;
                }
            }
        }
        all_ok
    }

    pub fn nsfw_fetch_wanted(&self) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return false;
        };
        let models_dir = DataPaths::models_dir(&self.opt.home, &self.core.settings().current());
        crate::host::models::any_model_here(&models_dir, &catalog)
            && (!crate::host::models::filter_removed(&models_dir, &catalog)
                || crate::host::models::head_update(&models_dir, &catalog).is_some())
    }

    fn filter_model_lacking(self: &Arc<Self>) {
        let s = self.core.settings().effective();
        let models_dir = DataPaths::models_dir(&self.opt.home, &s);
        let filter = br_contracts::nsfw::FILTER_COMPONENT;
        if models_dir.join(filter).join("manifest.json").is_file()
            || !(br_contracts::nsfw::filter_model_wanted(&s)
                || crate::host::models::search_model_without_head(&models_dir, &s))
        {
            return;
        }
        let path = DataPaths::models_needed(&self.opt.home);
        if !br_contracts::ModelFileList::load(&path).components.contains_key(filter) {
            AgentLog::info("models: the search model cannot check images here, so the image filter model is needed");
            if let Err(e) = br_contracts::ModelFileList::record(&path, filter, &[]) {
                AgentLog::warn(&format!("models-needed.json: {e}"));
            }
        }
        self.sync_filter_selection(false);
        if !self.filter_download_cancelled.load(Ordering::Acquire)
            && !self.filter_fetch_running.load(Ordering::Acquire)
        {
            self.start_filter_fetch();
        }
    }

    fn filter_model_spare(&self) {
        let needed = br_contracts::ModelFileList::load(&DataPaths::models_needed(&self.opt.home));
        if needed.components.contains_key(br_contracts::nsfw::FILTER_COMPONENT)
            && !br_contracts::nsfw::filter_model_wanted(&self.core.settings().effective())
        {
            self.sync_filter_selection(true);
        }
    }

    #[doc(hidden)]
    pub fn filter_model_spare_for_test(&self) {
        self.filter_model_spare();
    }

    fn brings_filter(target: &str) -> bool {
        let (target, _) = br_contracts::nsfw::level_after_download(target);
        [br_contracts::nsfw::FILTER_COMPONENT, EDITION_SET_TARGET, "needed", "full", "minimal", "lite"]
            .iter()
            .any(|t| target.eq_ignore_ascii_case(t))
    }

    #[doc(hidden)]
    pub fn settings_changed_for_test(self: &Arc<Self>) {
        self.on_settings_changed(self.core.settings().current());
    }

    #[doc(hidden)]
    pub fn filter_model_lacking_for_test(self: &Arc<Self>) {
        self.filter_model_lacking();
    }

    fn start_filter_fetch(self: &Arc<Self>) {
        self.filter_fetch_seq.fetch_add(1, Ordering::AcqRel);
        if self.filter_fetch_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = Arc::clone(self);
        let run = move || {
            loop {
                let seq = me.filter_fetch_seq.load(Ordering::Acquire);
                me.run_nsfw_model_fetch(seq);
                me.filter_fetch_running.store(false, Ordering::Release);
                if me.cts.token().is_cancelled()
                    || me.filter_fetch_seq.load(Ordering::Acquire) == seq
                    || me.filter_fetch_running.swap(true, Ordering::AcqRel)
                {
                    return;
                }
            }
        };
        if thread::Builder::new().name("nsfw-models".into()).spawn(run).is_err() {
            self.filter_fetch_running.store(false, Ordering::Release);
        }
    }

    fn filter_fetch_pause(&self, seq: u64, mins: u64) -> bool {
        const LOOK: Duration = Duration::from_secs(2);
        let until = Instant::now() + Duration::from_secs(mins * 60);
        while Instant::now() < until {
            if self.cts.token().wait_timeout(LOOK) || self.filter_fetch_seq.load(Ordering::Acquire) != seq {
                return true;
            }
        }
        false
    }

    fn run_nsfw_model_fetch(&self, seq: u64) {
        let ct = self.cts.token();
        self.sync_filter_selection(false);
        if ct.is_cancelled() || !self.nsfw_fetch_wanted() || self.fetch_nsfw_models() {
            return;
        }
        for mins in [1u64, 5, 15, 60].into_iter().chain(std::iter::repeat(360)) {
            if self.filter_fetch_pause(seq, mins) {
                return;
            }
            if !self.core.settings().current().capture.enabled {
                continue;
            }
            if !self.nsfw_fetch_wanted() {
                return;
            }
            if self.fetch_nsfw_models() {
                return;
            }
        }
    }

    fn missing_ocr_scripts(&self) -> Vec<String> {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return Vec::new();
        };
        let live = self.core.settings().current();
        let ocr_dir = DataPaths::models_dir(&self.opt.home, &live).join("ocr");
        let Some(comp) = catalog.component("ocr") else {
            return Vec::new();
        };
        if !ocr_dir.join("manifest.json").is_file() {
            return Vec::new();
        }
        comp.files
            .iter()
            .map(|f| f.path.clone())
            .filter(|p| !ocr_dir.join(p).is_file())
            .collect()
    }

    pub fn fetch_missing_ocr_scripts(&self) {
        let mut failures = 0;
        loop {
            let missing = self.missing_ocr_scripts();
            let edition = br_contracts::Edition::parse(&self.core.settings().current().inference.edition);
            if missing.is_empty() || self.models_later(edition) {
                return;
            }
            if self.updater.metered().holds("ocr") {
                if !self.updater.metered().wait("ocr", &self.cts.token()) {
                    return;
                }
                continue;
            }
            AgentLog::info(&format!("models: fetching OCR recognisers: {}", missing.join(", ")));
            match self.models_download_to_end("ocr") {
                Ok(()) => {
                    AgentLog::info("models: OCR recognisers fetched");
                    return;
                }
                Err(ref e) if stopped_metered(e) => {}
                Err(ref e) if stopped_by_user(e) => return,
                Err(e) => {
                    AgentLog::warn(&format!(
                        "models: OCR recognisers not fetched, trying again later: {e}"
                    ));
                    if !self.fetch_later("ocr", &mut failures) {
                        return;
                    }
                }
            }
        }
    }

    fn plan_auto_fetch_ocr(&self) -> Option<Vec<String>> {
        let needed_path = DataPaths::models_needed(&self.opt.home);
        use crate::host::metered::{NEEDED, OCR};
        let metered = self.updater.metered();
        if !needed_path.is_file() {
            metered.set_waiting(NEEDED, false);
            return None;
        }
        let Ok((catalog, _)) = self.effective_catalog() else {
            return None;
        };
        let live_settings = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        if !models_dir.join("ocr").join("manifest.json").is_file() {
            return None;
        }
        let raw_needed = br_contracts::ModelFileList::load(&needed_path);
        let lite = br_contracts::Edition::parse(&live_settings.inference.edition)
            == br_contracts::Edition::Lite;
        let downloading = self.models_downloading.load(Ordering::Acquire)
            || self.update_downloading.load(Ordering::Acquire)
            || br_fetch::models_download_running(&models_dir);
        let applying = self.updater.is_applying();
        let mut tried = self
            .ocr_auto_fetch_tried
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref f) = *self
            .ocr_auto_fetch_failed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            && tick_count64() >= f.again_at
        {
            tried.remove(&f.files);
        }
        let Some(files) = crate::host::models::auto_fetch_ocr(
            &raw_needed,
            &catalog,
            lite,
            downloading,
            applying,
            &tried,
        ) else {
            metered.set_waiting(NEEDED, false);
            return None;
        };
        let mut ocr_only = br_contracts::ModelFileList::default();
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        ocr_only.add("ocr", &refs);
        if crate::host::models::needed_models(&models_dir, &catalog, &ocr_only).is_empty() {
            metered.set_waiting(NEEDED, false);
            return None;
        }
        let waits = metered.holds(OCR);
        metered.set_waiting(NEEDED, waits);
        if waits {
            return None;
        }
        tried.insert(files.clone());
        Some(files)
    }

    fn ocr_fetch_failed(&self, files: &[String]) {
        self.updater.metered().set_user_started("ocr", false);
        let mut slot = self
            .ocr_auto_fetch_failed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let failures = slot
            .take()
            .filter(|f| f.files == files)
            .map_or(0, |f| f.failures + 1);
        let pause = crate::host::metered::retry_pause(failures);
        *slot = Some(OcrFetchFailed {
            files: files.to_vec(),
            failures,
            again_at: tick_count64() + pause.as_millis() as i64,
        });
    }

    fn download_needed_ocr(&self, files: &[String]) {
        if self.update_downloading.load(Ordering::Acquire) || self.updater.is_applying() {
            return;
        }
        let Ok((catalog, is_test)) = self.effective_catalog() else {
            return;
        };
        let live_settings = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        let needed_path = DataPaths::models_needed(&self.opt.home);

        AgentLog::info(&format!(
            "models: auto-downloading needed ocr files: {}",
            files.join(", ")
        ));

        if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
            sel.include(&catalog, "ocr", Some(files));
        }) {
            AgentLog::warn(&format!(
                "models: auto-download ocr selection.json failed: {e}"
            ));
            return;
        }
        if let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_used(&self.opt.home), |used| {
            used.components.remove("ocr").is_some()
        }) {
            AgentLog::warn(&format!("models-used.json: {e}"));
        }

        let needed_ids = vec!["ocr".to_string()];
        let ctx = crate::host::models::DownloadContext {
            models_dir: &models_dir,
            catalog: &catalog,
            fast_retries: is_test,
            downloading_flag: &self.models_downloading,
            update_downloading_flag: Some(&self.update_downloading),
            update_applying: Some(&|| self.updater.is_applying()),
            needed: Some(&needed_ids),
            audio: &[],
            worker: Some(&self.supervisor),
        };
        let mut last_phase = String::new();
        let (res, stop) = self.run_agent_download("ocr", |note, ct| {
            let mut emit = |p: ModelsProgress| {
                note(&p);
                last_phase = p.phase;
            };
            crate::host::models::download_models(&ctx, "needed", &mut emit, ct, || {
                if let Some(ref hook) = *self
                    .on_worker_restart_for_test
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                {
                    hook("models");
                }
                self.supervisor.request_restart("models");
            })
        });
        if stop == AgentStop::User && last_phase != "done" {
            AgentLog::info("models: the user stopped the download of ocr");
            *self
                .ocr_auto_fetch_failed
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            return;
        }
        let stopped = stop == AgentStop::Metered;
        if stopped {
            self.ocr_auto_fetch_tried
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(files);
        }
        if let Err(e) = res {
            AgentLog::warn(&format!("models: auto-download ocr failed: {e}"));
            self.ocr_fetch_failed(files);
            return;
        }
        if !stopped && last_phase != "done" {
            self.ocr_fetch_failed(files);
        }

        let mut ocr_only = br_contracts::ModelFileList::default();
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        ocr_only.add("ocr", &refs);
        if crate::host::models::needed_models(&models_dir, &catalog, &ocr_only).is_empty() {
            self.updater.metered().set_user_started("ocr", false);
            *self
                .ocr_auto_fetch_failed
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            if let Err(e) = br_contracts::ModelFileList::update(&needed_path, |current| {
                let Some(set) = current.components.get_mut("ocr") else {
                    return false;
                };
                set.retain(|f| !files.contains(f));
                if set.is_empty() {
                    current.components.remove("ocr");
                }
                true
            }) {
                AgentLog::warn(&format!("models-needed.json: {e}"));
            }
        }
    }

    fn maybe_auto_fetch_ocr(self: &Arc<Self>) {
        let Some(files) = self.plan_auto_fetch_ocr() else {
            return;
        };
        let me = Arc::clone(self);
        let _ = thread::Builder::new()
            .name("BetterRecall.OcrAutoFetch".to_string())
            .spawn(move || me.download_needed_ocr(&files));
    }

    #[doc(hidden)]
    pub fn record_settings_needs_for_test(&self) {
        self.record_settings_needs(&self.core.settings().effective());
    }

    pub fn auto_fetch_ocr_now_for_test(&self) -> bool {
        let Some(files) = self.plan_auto_fetch_ocr() else {
            return false;
        };
        self.download_needed_ocr(&files);
        true
    }

    fn intel_npu_gpu() -> (bool, bool) {
        static HW: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
        *HW.get_or_init(|| {
            let gpu = crate::host::hardware_probe::HardwareProbe::probe_gpus()
                .iter()
                .any(|g| g.vendor.eq_ignore_ascii_case("intel"));
            (crate::host::hardware_probe::HardwareProbe::probe_npu().is_some(), gpu)
        })
    }

    fn settings_needs_now(&self, s: &Settings) -> Option<br_contracts::ModelFileList> {
        let (catalog, _) = self.effective_catalog().ok()?;
        let models_dir = DataPaths::models_dir(&self.opt.home, s);
        let (intel_npu, intel_gpu) = if s.ocr.enabled && s.ocr.model.trim() != "auto" {
            Self::intel_npu_gpu()
        } else {
            (false, false)
        };
        let mut out = crate::host::models::settings_needs(&models_dir, &catalog, s);
        let runtime = crate::host::models::runtime_setting_needs(
            &models_dir,
            &catalog,
            s,
            intel_npu,
            intel_gpu,
        );
        for (id, files) in &runtime.components {
            let files: Vec<&str> = files.iter().map(String::as_str).collect();
            out.add(id, &files);
        }
        Some(out)
    }

    fn filter_wanted_now(&self, s: &Settings) -> bool {
        let filter = br_contracts::nsfw::FILTER_COMPONENT;
        let asked_for = || {
            let needed = br_contracts::ModelFileList::load(&DataPaths::models_needed(&self.opt.home));
            needed.components.contains_key(filter) && !crate::host::models::put_off(&needed, filter)
        };
        br_contracts::nsfw::filter_model_wanted(s) || (s.privacy.nsfw_filter && asked_for())
    }

    fn head_reported_lost(&self, s: &Settings, models_dir: &std::path::Path) -> bool {
        self.supervisor.hello().and_then(|h| h.nsfw_head) == Some(false)
            && crate::host::models::search_model_without_head(models_dir, s)
    }

    fn sync_filter_selection(&self, level_changed: bool) {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        let s = self.core.settings().effective();
        let models_dir = DataPaths::models_dir(&self.opt.home, &s);
        if !models_dir.is_dir() {
            return;
        }
        if level_changed {
            self.filter_sync_missed.store(true, Ordering::Release);
        }
        if self.models_downloading.load(Ordering::Acquire) {
            return;
        }
        let level_changed = self.filter_sync_missed.swap(false, Ordering::AcqRel);
        let filter = br_contracts::nsfw::FILTER_COMPONENT;
        if level_changed
            && !br_contracts::nsfw::filter_model_wanted(&s)
            && !self.head_reported_lost(&s, &models_dir)
            && let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_needed(&self.opt.home), |l| {
                l.components.remove(filter).is_some()
            })
        {
            AgentLog::warn(&format!("models-needed.json: {e}"));
        }
        let wanted = self.filter_wanted_now(&s);
        if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
            sel.set_wanted_if_absent(&models_dir, &catalog, filter, wanted);
        }) {
            AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
        }
    }

    fn models_download_synced(
        &self,
        target: &str,
        emit: &mut dyn FnMut(ModelsProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        let res = self.models_download_claimed(target, emit, ct);
        let level_asked = br_contracts::nsfw::level_after_download(target).1.is_some();
        if level_asked || self.filter_sync_missed.load(Ordering::Acquire) {
            self.sync_filter_selection(false);
        }
        res
    }

    fn models_download_claimed(
        &self,
        target: &str,
        emit: &mut dyn FnMut(ModelsProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        if self.update_downloading.load(Ordering::Acquire) {
            return Err(AgentError::InvalidOperation(
                br_core::CommandProcessor::ERR_UPDATE_RUNNING_FOR_MODELS.to_string(),
            ));
        }
        if self.updater.is_applying() {
            return Err(AgentError::InvalidOperation(
                br_core::CommandProcessor::ERR_UPDATE_APPLYING_FOR_MODELS.to_string(),
            ));
        }
        let (target, level_after) = br_contracts::nsfw::level_after_download(target);
        let filter_seq = self.filter_choice_seq.load(Ordering::Acquire);
        let (catalog, is_test) = self.effective_catalog()?;
        let _ocr_gate = if !target.eq_ignore_ascii_case("needed")
            && !self.models_downloading.load(Ordering::Acquire)
        {
            Some(
                self.ocr_choice_gate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()),
            )
        } else {
            None
        };
        let live_settings = self.core.settings().current();
        if level_after.is_some_and(|a| !Self::still_chosen(a, &live_settings)) {
            AgentLog::info("models: the filter setting changed before the download started, so it is not started");
            return Err(AgentError::Cancelled);
        }
        let edition = br_contracts::Edition::parse(&live_settings.inference.edition);
        let lite_edition = edition == br_contracts::Edition::Lite;
        let automatic = target == EDITION_SET_TARGET;
        let head_only = target == HEAD_UPDATE_TARGET;
        let target = match target {
            EDITION_SET_TARGET => edition.as_str(),
            HEAD_UPDATE_TARGET => br_contracts::embedding_models::COMPONENT_FULL,
            other => other,
        };
        let not_lite = |id: &str| {
            catalog
                .component(id)
                .is_some_and(|c| !c.sets.iter().any(|s| s == br_fetch::ModelSet::Lite.as_str()))
        };
        if lite_edition && (target.eq_ignore_ascii_case("audio") || not_lite(target)) {
            return Err(AgentError::InvalidOperation(
                "Not in BetterRecall Lite.".to_string(),
            ));
        }
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        let audio_ids = {
            let eff = self.core.settings().effective();
            let states = br_fetch::installed_state(&models_dir, &catalog);
            let installed = |id: &str| {
                states
                    .iter()
                    .any(|(cid, st)| cid == id && *st == br_fetch::ComponentState::Complete)
            };
            crate::host::models::audio_components(&eff, &installed)
        };
        let needed_path = DataPaths::models_needed(&self.opt.home);
        let mut needed_list = crate::host::models::needed_for_edition(
            br_contracts::ModelFileList::load(&needed_path),
            &catalog,
            lite_edition,
        );
        if target.eq_ignore_ascii_case("needed")
            && let Some(from_settings) = self.settings_needs_now(&self.core.settings().effective())
        {
            for (id, files) in &from_settings.components {
                let files: Vec<&str> = files.iter().map(String::as_str).collect();
                needed_list.add(id, &files);
            }
        }
        let needed_ids: Vec<String> = if target.eq_ignore_ascii_case("needed") {
            crate::host::models::needed_models(&models_dir, &catalog, &needed_list)
                .into_iter()
                .map(|n| n.id)
                .collect()
        } else {
            Vec::new()
        };
        if target.eq_ignore_ascii_case("needed") && needed_ids.is_empty() {
            let _ = br_contracts::ModelFileList::update(&needed_path, |l| !std::mem::take(l).is_empty());
            emit(ModelsProgress {
                phase: "done".to_string(),
                done_bytes: 0,
                total_bytes: 0,
                file: None,
                error: None,
            });
            return Ok(());
        }
        let ctx = crate::host::models::DownloadContext {
            models_dir: &models_dir,
            catalog: &catalog,
            fast_retries: is_test,
            downloading_flag: &self.models_downloading,
            update_downloading_flag: Some(&self.update_downloading),
            update_applying: Some(&|| self.updater.is_applying()),
            needed: Some(&needed_ids),
            audio: &audio_ids,
            worker: Some(&self.supervisor),
        };
        let variants = target.eq_ignore_ascii_case("variants");
        let head = if head_only { crate::host::models::head_update(&models_dir, &catalog) } else { None };
        if head_only && head.is_none() {
            emit(ModelsProgress {
                phase: "done".to_string(),
                done_bytes: 0,
                total_bytes: 0,
                file: None,
                error: None,
            });
            return Ok(());
        }
        let mut components = if let Some(part) = &head {
            vec![part]
        } else if variants {
            crate::host::models::variant_components(&models_dir, &catalog, lite_edition)
        } else {
            crate::host::models::resolve_download(&ctx, target)?
        };
        // PRIVACY: A model the user removed stays removed when the download starts on its own.
        if automatic {
            let removed = br_fetch::Selection::load(&models_dir).removed_components;
            components.retain(|c| !removed.contains(&c.id));
        }
        let claim = crate::host::models::claim_download(&ctx)?;
        br_fetch::Selection::update(&models_dir, |sel| {
            for c in &components {
                sel.removed_components.remove(&c.id);
            }
            if head_only {
                return;
            }
            let filter = br_contracts::nsfw::FILTER_COMPONENT;
            sel.set_wanted_if_absent(&models_dir, &catalog, filter, self.filter_wanted_now(&live_settings));
            if variants {
                for c in &components {
                    sel.include(&catalog, &c.id, None);
                }
                return;
            }
            if target.eq_ignore_ascii_case("needed") {
                for id in needed_ids.iter().filter(|id| !crate::host::models::put_off(&needed_list, id)) {
                    let files: Vec<String> = needed_list
                        .components
                        .get(id)
                        .map(|s| s.iter().cloned().collect())
                        .unwrap_or_default();
                    let whole =
                        files.is_empty() || !models_dir.join(id).join("manifest.json").is_file();
                    sel.include(&catalog, id, if whole { None } else { Some(&files) });
                }
            } else if target.eq_ignore_ascii_case("audio") {
                for id in &audio_ids {
                    sel.include(&catalog, id, None);
                }
            } else if catalog.component(target).is_some() {
                sel.include(&catalog, target, None);
            }
            if !target.eq_ignore_ascii_case("needed")
                || needed_ids.iter().any(|id| crate::host::models::put_off(&needed_list, id))
            {
                self.keep_measured_files(sel, &models_dir, &catalog, &live_settings);
            }
        })
        .map_err(|e| AgentError::Other(format!("selection.json: {e}")))?;
        if let Err(e) = br_contracts::ModelFileList::update(&DataPaths::models_used(&self.opt.home), |used| {
            let before = used.components.len();
            used.components.retain(|id, _| !components.iter().any(|c| c.id == *id));
            used.components.len() != before
        }) {
            AgentLog::warn(&format!("models-used.json: {e}"));
        }
        let mut held_done: Option<ModelsProgress> = None;
        let res = {
            let mut relay = |p: ModelsProgress| {
                if p.phase == "done" {
                    held_done = Some(p);
                } else {
                    emit(p);
                }
            };
            crate::host::models::download_claimed(&ctx, target, &components, claim, &mut relay, ct, || {
                if let Some(ref hook) = *self
                    .on_worker_restart_for_test
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                {
                    hook("models");
                }
                self.supervisor.request_restart("models");
            })
        };
        if target.eq_ignore_ascii_case("needed")
            && crate::host::models::needed_models(&models_dir, &catalog, &needed_list).is_empty()
        {
            let _ = br_contracts::ModelFileList::update(&needed_path, |l| !std::mem::take(l).is_empty());
        }
        if held_done.is_some() {
            self.updater.metered().models_changed();
            self.settle_models_later(&models_dir, &catalog);
            self.tell_setup_model_mode(&models_dir, &catalog, lite_edition, target);
        }
        if res.is_ok()
            && held_done.is_some()
            && let Some(after) = level_after
        {
            self.raise_filter_level(after, filter_seq, &models_dir, &catalog);
        }
        if res.is_ok() {
            if ["lite", "full"].iter().any(|t| target.eq_ignore_ascii_case(t)) {
                self.prune_stale_models();
            } else if target.eq_ignore_ascii_case("ocr")
                && self.measured_kinds(&models_dir).iter().any(|k| k == br_contracts::model_pick::KIND_OCR)
            {
                let cur = self.core.settings().current();
                let keep = self.ocr_keep(&models_dir, &cur);
                if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
                    sel.keep_only_in("ocr", &br_contracts::ocr_models::choice_files(), &keep);
                }) {
                    AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
                }
                self.tidy_models(&models_dir, &catalog);
            } else if target.eq_ignore_ascii_case("ner")
                && self.measured_kinds(&models_dir).iter().any(|k| k == br_contracts::model_pick::KIND_NER)
            {
                let cur = self.core.settings().current();
                let keep = self.ner_keep(&models_dir, &catalog, &cur);
                if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
                    sel.keep_only_in("ner", &br_contracts::ner_models::choice_files(), &keep);
                }) {
                    AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
                }
                self.tidy_models(&models_dir, &catalog);
            } else if (target.eq_ignore_ascii_case(br_contracts::embedding_models::COMPONENT_FULL)
                || target.eq_ignore_ascii_case(br_contracts::embedding_models::COMPONENT_LITE))
                && self
                    .measured_kinds(&models_dir)
                    .iter()
                    .any(|k| k == br_contracts::model_pick::KIND_EMBEDDER)
            {
                let cur = self.core.settings().current();
                let lite = target.eq_ignore_ascii_case(br_contracts::embedding_models::COMPONENT_LITE);
                if let Some((cid, ref keep)) =
                    self.embedding_keep(&models_dir, &catalog, &cur, lite)
                {
                    if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
                        sel.keep_only_in(
                            cid,
                            &br_contracts::embedding_models::choice_files(lite),
                            keep,
                        );
                    }) {
                        AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
                    }
                    self.tidy_models(&models_dir, &catalog);
                }
            }
            if target.eq_ignore_ascii_case("full") {
                self.queue_vectorless_screens_in_full();
            }
        }
        if let Some(p) = held_done {
            emit(p);
        }
        self.audio_models_checked_at.store(i64::MIN, Ordering::Release);
        res?;
        self.refresh_ocr_installed();
        Ok(())
    }

    fn raise_filter_level(
        &self,
        after: br_contracts::nsfw::LevelAfter<'_>,
        seq: u64,
        models_dir: &std::path::Path,
        catalog: &br_fetch::Catalog,
    ) {
        let filter = br_contracts::nsfw::FILTER_COMPONENT;
        if !models_dir.join(filter).join("manifest.json").is_file() {
            return;
        }
        let _ = br_fetch::Selection::update(models_dir, |sel| {
            sel.set_wanted_if_absent(models_dir, catalog, filter, true);
        });
        let level = after.level;
        let now = self.core.settings().current();
        let same = self.filter_choice_seq.load(Ordering::Acquire) == seq && Self::still_chosen(after, &now);
        // PRIVACY: Only a stronger check is set here; a weaker one needs the user's confirmation.
        let stronger = !now.privacy.nsfw_filter
            || br_contracts::nsfw::level_rank(level) > br_contracts::nsfw::level_rank(&now.privacy.nsfw_level);
        if !same || !stronger {
            AgentLog::info("models: the filter level changed during the download and stays as it is");
            return;
        }
        let partial = serde_json::json!({"privacy": {"nsfwFilter": true, "nsfwLevel": level}});
        match self.core.settings().try_update(&partial) {
            None => AgentLog::info(&format!("models: explicit-image filter level is now {level}")),
            Some(e) => AgentLog::warn(&format!("models: the filter level could not be saved: {e}")),
        }
    }

    fn still_chosen(after: br_contracts::nsfw::LevelAfter<'_>, now: &Settings) -> bool {
        after.chosen_at == br_contracts::nsfw::filter_state(&now.privacy)
    }

    #[doc(hidden)]
    pub fn sync_filter_selection_for_test(&self) {
        self.sync_filter_selection(true);
        self.record_settings_needs(&self.core.settings().effective());
    }

    fn record_settings_needs(&self, s: &Settings) {
        let Some(needs) = self.settings_needs_now(s) else {
            return;
        };
        let path = DataPaths::models_needed(&self.opt.home);
        for (id, files) in &needs.components {
            let files: Vec<&str> = files.iter().map(String::as_str).collect();
            if let Err(e) = br_contracts::ModelFileList::record(&path, id, &files) {
                AgentLog::warn(&format!("models-needed.json: {e}"));
                return;
            }
        }
    }

    fn ocr_keep(&self, models_dir: &std::path::Path, s: &Settings) -> Vec<&'static str> {
        let (intel_npu, intel_gpu) = Self::intel_npu_gpu();
        let lite = s.inference.edition.trim() == "lite";
        let wanted = br_contracts::ocr_models::wanted_files(
            &s.ocr.model,
            &s.ocr.precision,
            &s.ocr.device,
            lite,
            intel_npu,
            intel_gpu,
        );
        let dir = models_dir.join("ocr");
        let used = br_contracts::ModelFileList::load(&DataPaths::models_used(&self.opt.home));
        let loaded = used.components.get("ocr");
        let model = br_contracts::ocr_models::OcrModel::resolve(&s.ocr.model, lite);
        let any_wanted_loaded = |l: &std::collections::BTreeSet<String>| {
            l.is_empty() || wanted.iter().any(|w| *w != model.dict() && l.contains(*w))
        };
        let mut keep = br_contracts::ocr_models::keep_files(&s.ocr.model, lite, &wanted, |f| {
            let rec_wanted = wanted.contains(&f) && f != model.dict();
            dir.join(f).is_file() && (!rec_wanted || loaded.is_some_and(any_wanted_loaded))
        });
        for f in br_contracts::ocr_models::choice_files() {
            let in_use = loaded.is_some_and(|l| l.contains(f));
            if in_use && dir.join(f).is_file() && !keep.contains(&f) {
                keep.push(f);
            }
        }
        let pick = br_contracts::model_pick::read_pick_of_kind(
            &DataPaths::ocr_cache(&self.opt.home),
            br_contracts::model_pick::KIND_OCR,
        );
        if let Some(files) = pick.and_then(|p| {
            br_contracts::ocr_models::pick_files(&s.ocr.model, &s.ocr.precision, &s.ocr.device, lite, &p)
        }) {
            for f in files {
                if dir.join(f).is_file() && !keep.contains(&f) {
                    keep.push(f);
                }
            }
        }
        for f in crate::host::models::ocr_pick_files(&self.opt.home, lite) {
            if dir.join(f).is_file() && !keep.contains(&f) {
                keep.push(f);
            }
        }
        keep
    }

    fn measured_kinds(&self, models_dir: &std::path::Path) -> Vec<String> {
        crate::host::models::benchmarked_kinds(&self.opt.home, models_dir)
    }

    fn ner_keep(
        &self,
        models_dir: &std::path::Path,
        catalog: &br_fetch::Catalog,
        s: &Settings,
    ) -> Vec<&'static str> {
        let on_cpu = br_contracts::ner_models::uses_cpu_file(
            &s.ocr.device,
            &s.inference.device,
            &s.inference.ner_precision,
        );
        let dir = models_dir.join("ner");
        let comp = catalog.component("ner");
        let on_disk = |f: &str| {
            let Some(expected) = comp
                .and_then(|c| c.files.iter().find(|cf| cf.path == f))
                .map(|cf| cf.size)
            else {
                return false;
            };
            std::fs::metadata(dir.join(f))
                .map(|m| m.is_file() && m.len() == expected)
                .unwrap_or(false)
        };
        let mut keep = br_contracts::ner_models::keep_files(on_cpu, on_disk);
        let pick = br_contracts::model_pick::read_pick_of_kind(
            &DataPaths::ner_cache(&self.opt.home),
            br_contracts::model_pick::KIND_NER,
        );
        if let Some(f) = pick.and_then(|p| br_contracts::ner_models::pick_file(&s.inference.ner_precision, &p))
            && on_disk(f)
            && !keep.contains(&f)
        {
            keep.push(f);
        }
        keep
    }

    fn benchmarked_embedding_precision(
        &self,
        models_dir: &std::path::Path,
        comp_id: &str,
    ) -> Option<br_contracts::embedding_models::EmbeddingPrecision> {
        let cache = DataPaths::device_cache(&self.opt.home);
        let mtime = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cache).ok()?).ok()?;
        let entry = std::iter::once(&v)
            .chain(v["others"].as_array().into_iter().flatten())
            .find(|e| e["chosen"]["model"].as_str() == Some(comp_id))?;
        let measured_at = entry["writtenUtc"]
            .as_str()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(std::time::SystemTime::from)
            .or_else(|| mtime(&cache))?;
        if measured_at < mtime(&models_dir.join(comp_id).join("manifest.json"))? {
            return None;
        }
        br_contracts::embedding_models::EmbeddingPrecision::parse(
            entry["chosen"]["precision"].as_str()?,
        )
    }

    fn embedding_keep(
        &self,
        models_dir: &std::path::Path,
        catalog: &br_fetch::Catalog,
        s: &Settings,
        lite: bool,
    ) -> Option<(&'static str, Vec<&'static str>)> {
        let comp_id = if lite {
            br_contracts::embedding_models::COMPONENT_LITE
        } else {
            br_contracts::embedding_models::COMPONENT_FULL
        };
        let comp = catalog.component(comp_id)?;
        let has_precisions = comp.files.iter().any(|f| f.path == "text.fp16.onnx");
        if !has_precisions {
            return None;
        }
        let dir = models_dir.join(comp_id);
        let keep = br_contracts::embedding_models::keep_files(
            &s.inference.embedding_precision,
            lite,
            self.benchmarked_embedding_precision(models_dir, comp_id),
            |f| {
                comp.files
                    .iter()
                    .find(|cf| cf.path == f)
                    .is_some_and(|cf| {
                        std::fs::metadata(dir.join(f))
                            .map(|m| m.is_file() && m.len() == cf.size)
                            .unwrap_or(false)
                    })
            },
        );
        Some((comp_id, keep))
    }

    fn keep_measured_files(
        &self,
        sel: &mut br_fetch::Selection,
        models_dir: &std::path::Path,
        catalog: &br_fetch::Catalog,
        s: &Settings,
    ) {
        let measured = self.measured_kinds(models_dir);
        let was_measured = |kind: &str| measured.iter().any(|k| k == kind);
        if was_measured(br_contracts::model_pick::KIND_OCR) {
            sel.keep_only_in(
                "ocr",
                &br_contracts::ocr_models::choice_files(),
                &self.ocr_keep(models_dir, s),
            );
        }
        if was_measured(br_contracts::model_pick::KIND_NER) {
            sel.keep_only_in(
                "ner",
                &br_contracts::ner_models::choice_files(),
                &self.ner_keep(models_dir, catalog, s),
            );
        }
        let lite = s.inference.edition.trim() == "lite";
        if was_measured(br_contracts::model_pick::KIND_EMBEDDER)
            && let Some((cid, ref files)) =
                self.embedding_keep(models_dir, catalog, s, lite)
        {
            sel.keep_only_in(
                cid,
                &br_contracts::embedding_models::choice_files(lite),
                files,
            );
        }
    }

    fn ocr_manifest_present(&self, s: &Settings) -> bool {
        DataPaths::models_dir(&self.opt.home, s)
            .join("ocr")
            .join("manifest.json")
            .is_file()
    }

    fn scan_installed_ocr(ocr_dir: &std::path::Path) -> (Vec<String>, Vec<String>) {
        let mut models = Vec::new();
        let mut precisions = Vec::new();
        for m in [
            br_contracts::ocr_models::OcrModel::Lite,
            br_contracts::ocr_models::OcrModel::Medium,
        ] {
            if m.precisions().iter().any(|&p| ocr_dir.join(m.file(p)).is_file()) {
                models.push(m.as_str().to_string());
            }
        }
        for p in [
            br_contracts::ocr_models::OcrPrecision::Int8,
            br_contracts::ocr_models::OcrPrecision::Fp16,
            br_contracts::ocr_models::OcrPrecision::Fp32,
        ] {
            let has_p = [
                br_contracts::ocr_models::OcrModel::Lite,
                br_contracts::ocr_models::OcrModel::Medium,
            ]
            .iter()
            .any(|m| ocr_dir.join(m.file(p)).is_file());
            if has_p {
                precisions.push(p.as_str().to_string());
            }
        }
        (models, precisions)
    }

    fn refresh_ocr_installed(&self) {
        let s = self.core.settings().current();
        let ocr_dir = DataPaths::models_dir(&self.opt.home, &s).join("ocr");
        let present = ocr_dir.join("manifest.json").is_file();
        if let Some(kp) = self.keyframes() {
            kp.set_ocr_installed(present);
        }
        let (installed_ocr, installed_ocr_precisions) = Self::scan_installed_ocr(&ocr_dir);
        let mut ctx = self.core.settings().perf_context();
        ctx.installed_ocr = installed_ocr;
        ctx.installed_ocr_precisions = installed_ocr_precisions;
        if self.core.settings().set_perf_context(ctx)
            && let Some(me) = self
                .weak_self
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .upgrade()
        {
            me.reapply_settings();
        }
    }

    pub fn apply_ocr_choice(&self) {
        self.apply_model_choice(true, true);
    }

    fn apply_model_choice(&self, ocr_by_user: bool, set_by_user: bool) {
        let gate = self
            .ocr_choice_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        let s = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &s);
        let measured = self.measured_kinds(&models_dir);
        let was_measured = |kind: &str| measured.iter().any(|k| k == kind);
        let keep = self.ocr_keep(&models_dir, &s);
        let ner_keep = self.ner_keep(&models_dir, &catalog, &s);
        let lite = s.inference.edition.trim() == "lite";
        let emb_keep = self
            .embedding_keep(&models_dir, &catalog, &s, lite)
            .filter(|_| was_measured(br_contracts::model_pick::KIND_EMBEDDER));
        if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
            if was_measured(br_contracts::model_pick::KIND_OCR) {
                sel.keep_only_in("ocr", &br_contracts::ocr_models::choice_files(), &keep);
            }
            if was_measured(br_contracts::model_pick::KIND_NER) {
                sel.keep_only_in("ner", &br_contracts::ner_models::choice_files(), &ner_keep);
            }
            if let Some((cid, ref files)) = emb_keep {
                sel.keep_only_in(
                    cid,
                    &br_contracts::embedding_models::choice_files(lite),
                    files,
                );
            }
            if s.inference.embedding_model.trim() == "siglip2" {
                sel.include(&catalog, br_fetch::selection::SIGLIP, None);
            }
        }) {
            AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
            return;
        }
        AgentLog::info(&format!(
            "model choice: ocr keeps {}, ner keeps {}",
            keep.join(", "),
            ner_keep.join(", ")
        ));
        self.tidy_models(&models_dir, &catalog);
        let ocr_dir = models_dir.join("ocr");
        let missing: Vec<&str> =
            keep.iter().copied().filter(|f| !ocr_dir.join(f).is_file()).collect();
        if ocr_by_user || missing.is_empty() {
            self.updater.metered().set_user_started("ocr", !missing.is_empty());
        }
        let set_pending = self.is_edition_set_pending();
        if set_by_user || !set_pending {
            self.updater.metered().set_user_started(EDITION_SET_TARGET, set_pending);
        }
        drop(gate);
        if !missing.is_empty() && ocr_dir.join("manifest.json").is_file() {
            if self.updater.metered().holds("ocr") {
                self.refresh_ocr_installed();
                if self.updater.metered().wait("ocr", &self.cts.token()) {
                    self.apply_model_choice(false, false);
                }
                return;
            }
            AgentLog::info(&format!("models: fetching chosen OCR files: {}", missing.join(", ")));
            match self.models_download_to_end("ocr") {
                Ok(()) => {
                    self.updater.metered().set_user_started("ocr", false);
                    AgentLog::info("models: chosen OCR files fetched");
                }
                Err(ref e) if stopped_metered(e) => return self.apply_model_choice(false, false),
                Err(ref e) if stopped_by_user(e) => return self.refresh_ocr_installed(),
                Err(e) => {
                    self.updater.metered().set_user_started("ocr", false);
                    AgentLog::warn(&format!("models: chosen OCR files not fetched: {e}"));
                }
            }
        }
        if let Some(target) = self.edition_download_target() {
            self.refresh_ocr_installed();
            self.download_edition_set(target);
        }
        self.refresh_ocr_installed();
    }

    pub fn ensure_ner_choice(&self) {
        let _gate = self
            .ocr_choice_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        if catalog.component("ner").is_none() {
            return;
        }
        let s = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &s);
        if br_fetch::Selection::load(&models_dir)
            .exclude_files
            .contains_key("ner")
        {
            return;
        }
        if !crate::host::models::benchmarked_kinds(&self.opt.home, &models_dir)
            .iter()
            .any(|k| k == br_contracts::model_pick::KIND_NER)
        {
            return;
        }
        let ner_keep = self.ner_keep(&models_dir, &catalog, &s);
        if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
            sel.keep_only_in("ner", &br_contracts::ner_models::choice_files(), &ner_keep);
        }) {
            AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
            return;
        }
        AgentLog::info(&format!("model choice at start: ner keeps {}", ner_keep.join(", ")));
    }

    fn prune_after_bench(&self, models_dir: &std::path::Path, catalog: &br_fetch::Catalog) {
        if self.models_downloading.load(Ordering::Acquire) {
            return;
        }
        let home = &self.opt.home;
        let measured = crate::host::models::benchmarked_kinds(home, models_dir);
        if measured.is_empty() {
            return;
        }
        let was_measured = |kind: &str| measured.iter().any(|k| k == kind);
        let device_cache = DataPaths::device_cache(home);
        let chosen = std::fs::read_to_string(&device_cache)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v["chosen"]["model"].as_str().map(str::to_string));
        let siglip_manifest = models_dir
            .join(br_fetch::selection::SIGLIP)
            .join("manifest.json");
        let mtime = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let bench_saw_siglip = match (mtime(&device_cache), mtime(&siglip_manifest)) {
            (Some(bench), Some(installed)) => bench >= installed,
            _ => true,
        };
        let chosen = chosen.filter(|_| bench_saw_siglip);
        let used = br_contracts::ModelFileList::load(&DataPaths::models_used(home));
        let cur = self.core.settings().current();
        let ocr_keep = self.ocr_keep(models_dir, &cur);
        let ner_keep = self.ner_keep(models_dir, catalog, &cur);
        let lite = cur.inference.edition.trim() == "lite";
        let emb_keep = self.embedding_keep(models_dir, catalog, &cur, lite);
        let whisper_keep = crate::host::models::whisper_keep(home, catalog);
        let res = br_fetch::Selection::update(models_dir, |sel| {
            if was_measured(br_contracts::model_pick::KIND_OCR) {
                sel.keep_only_in(
                    "ocr",
                    &br_contracts::ocr_models::choice_files(),
                    &ocr_keep,
                );
            }
            if was_measured(br_contracts::model_pick::KIND_NER) {
                sel.keep_only_in(
                    "ner",
                    &br_contracts::ner_models::choice_files(),
                    &ner_keep,
                );
            }
            if was_measured(br_contracts::model_pick::KIND_WHISPER)
                && let Some(ref keep) = whisper_keep
            {
                for c in catalog.components.iter().filter(|c| c.id.starts_with("whisper-")) {
                    if !keep.contains(&c.id) && models_dir.join(&c.id).is_dir() {
                        sel.exclude(&c.id, None);
                    }
                }
            }
            if was_measured(br_contracts::model_pick::KIND_EMBEDDER)
                && let Some((cid, ref files)) = emb_keep
            {
                sel.keep_only_in(
                    cid,
                    &br_contracts::embedding_models::choice_files(lite),
                    files,
                );
            }
            if cur.inference.embedding_model.trim() != "siglip2"
                && let Some(model) = chosen
                && !model.is_empty()
                && model != br_fetch::selection::SIGLIP
                && models_dir.join(br_fetch::selection::SIGLIP).is_dir()
            {
                sel.exclude(br_fetch::selection::SIGLIP, None);
            }
            let nsfw_want = cur.privacy.nsfw_precision.trim();
            let nsfw_pending = !was_measured(br_contracts::model_pick::KIND_NSFW)
                || matches!(nsfw_want, "fp32" | "fp16" | "int8")
                && !models_dir
                    .join(br_contracts::nsfw::FILTER_COMPONENT)
                    .join(br_contracts::nsfw::filter_file(nsfw_want))
                    .is_file();
            if !nsfw_pending {
                for id in [br_contracts::nsfw::FILTER_COMPONENT] {
                    let (Some(files), Some(comp)) = (used.components.get(id), catalog.component(id))
                    else {
                        continue;
                    };
                    if files.is_empty() {
                        continue;
                    }
                    let picked = crate::host::models::nsfw_pick_file(home);
                    let drop: Vec<String> = comp
                        .files
                        .iter()
                        .map(|f| f.path.clone())
                        .filter(|p| {
                            let fname = std::path::Path::new(p)
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(p.as_str());
                            fname.starts_with("model.")
                                && p.ends_with(".onnx")
                                && !files.contains(p)
                                && picked.as_deref() != Some(fname)
                                && picked.as_deref() != Some(p.as_str())
                        })
                        .collect();
                    if !drop.is_empty() {
                        sel.exclude(id, Some(&drop));
                    }
                }
            }
        });
        if let Err(e) = res {
            AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
            return;
        }
        self.tidy_models(models_dir, catalog);
    }

    fn tidy_models(&self, models_dir: &std::path::Path, catalog: &br_fetch::Catalog) {
        if self.models_downloading.load(Ordering::Acquire) {
            return;
        }
        let sel = br_fetch::Selection::load(models_dir);
        let old = br_fetch::remove_old_models(models_dir, catalog, true).unwrap_or_default();
        let unwanted =
            br_fetch::prune_unwanted(models_dir, catalog, &sel, true).unwrap_or_default();
        if old.is_empty() && unwanted.is_empty() {
            return;
        }
        let _hold = self.supervisor.hold_stopped();
        let _lock = match br_fetch::ModelsDirLock::try_acquire(models_dir) {
            Ok(Some(l)) => l,
            Ok(None) => {
                AgentLog::info("models: folder busy, tidying at the next start");
                return;
            }
            Err(e) => {
                AgentLog::warn(&format!("models: folder lock failed: {e}"));
                return;
            }
        };
        match br_fetch::remove_old_models(models_dir, catalog, false) {
            Ok(v) if !v.is_empty() => {
                AgentLog::info(&format!(
                    "models: removed from earlier versions: {}",
                    v.join(", ")
                ));
            }
            Ok(_) => {}
            Err(e) => AgentLog::warn(&format!("models: removing old models failed: {e}")),
        }
        match br_fetch::prune_unwanted(models_dir, catalog, &sel, false) {
            Ok(v) if !v.is_empty() => {
                AgentLog::info(&format!(
                    "models: removed what this PC does not use: {}",
                    v.join(", ")
                ));
            }
            Ok(_) => {}
            Err(e) => AgentLog::warn(&format!("models: pruning failed: {e}")),
        }
        drop(_lock);
        drop(_hold);
        self.refresh_ocr_installed();
    }

    fn remove_models_held(
        &self,
        models_dir: &std::path::Path,
        catalog: &br_fetch::Catalog,
        ids: &[&str],
    ) -> Result<(), String> {
        let _hold = self.supervisor.hold_stopped();
        let _lock = match br_fetch::ModelsDirLock::try_acquire(models_dir) {
            Ok(Some(l)) => l,
            Ok(None) => return Err("the models folder is busy".to_string()),
            Err(e) => return Err(format!("models folder lock failed: {e}")),
        };
        let out = br_fetch::remove_components_from_catalog(models_dir, catalog, ids)
            .map_err(|e| e.to_string());
        self.refresh_ocr_installed();
        out
    }

    fn effective_catalog(&self) -> Result<(br_fetch::Catalog, bool), AgentError> {
        if let Some(cat) = self
            .catalog_for_test
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Ok((cat, true));
        }
        br_fetch::Catalog::embedded()
            .map(|c| (c, false))
            .map_err(|e| AgentError::Other(e.to_string()))
    }

    pub fn on_end_session_for_test(self: &Arc<Self>) {
        self.on_end_session();
    }

    pub fn shutdown(&self) {
        self.gate_guards.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let gate = self.gate_rt.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(g) = gate {
            g.stop();
        }
        let ui_pid = self.ui_tether.release();
        let ui_signalled = crate::host::ui_tether::UiTether::signal_ui_quit(&self.opt.home);
        if let Some(mut w) = self
            .quit_watcher
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            w.stop();
        }
        self.flush_held_transcripts();
        self.stop_auto_updater();
        self.stop_background_work();
        let timers: Vec<JoinHandle<()>> = self
            .timers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for h in timers {
            if h.thread().id() != thread::current().id() {
                let _ = h.join();
            }
        }
        self.stop_session_writers();
        self.stop_audio();
        self.supervisor.dispose();
        if let Some(g) = self.guard.lock().unwrap_or_else(|e| e.into_inner()).take() {
            g.stop();
        }
        *self.probe.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.thumbs.clear_cache();
        *self
            .settings_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self.purged_guard.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if ui_signalled
            && !crate::host::ui_tether::UiTether::wait_gone(
                ui_pid,
                crate::host::ui_tether::UI_QUIT_WAIT,
            )
        {
            AgentLog::warn("UI still running after the quit signal; it ends with the agent");
        }
    }
}

impl AgentControl for AgentHost {
    fn get_status(&self) -> AgentStatus {
        let (reason, until) = self.pause.current();
        let paused = reason.is_some();
        let mcp_paused = reason.as_deref() == Some("mcp");
        let s = self.settings();
        let stats = self.store_stats();
        let index_queue = self.index_queue(&stats);
        let device = if self.supervisor.is_running() {
            self.supervisor
                .hello()
                .map(|h| h.device)
                .unwrap_or_else(|| "none".to_string())
        } else if self.supervisor.is_starting() {
            "starting".to_string()
        } else {
            "none".to_string()
        };
        let replay_text = if !self.supervisor.is_held() {
            self.capture().and_then(|c| c.replay_text())
        } else {
            None
        };
        let warnings = self.warnings_with(replay_text.as_ref());
        AgentStatus {
            capturing: Self::capture_state(
                self.capture_started.load(Ordering::Acquire),
                paused,
                s.capture.enabled,
                self.capture().is_some_and(|c| c.capture_stalled()),
            )
            .0,
            paused,
            paused_until: until,
            pause_reason: reason,
            locked: !self.is_unlocked(),
            unlocked_until: self.gate.until(),
            audio: self.audio_state(),
            queue: QueueState {
                pending: i32::try_from(stats.pending_new.max(0)).unwrap_or(i32::MAX),
            },
            device,
            store: stats,
            retention_days: s.retention.days,
            hotkeys_failed: self
                .hotkeys_failed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            warnings,
            user_paused: self.pause.paused_by_request(),
            unlock_needs: None,
            pause_detail: if self.pause.has("keylost") || self.pause.has("storeerror") || self.pause.has(PAUSE_HISTORY_NEWER) {
                self.key_lost_detail
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            } else if mcp_paused {
                Some(format!(
                    "Paused by {}",
                    self.mcp_paused_by.lock().unwrap_or_else(|e| e.into_inner())
                ))
            } else {
                self.storage_floor_detail().map(str::to_string)
            },
            wrong_account: self.pause.has("keylost") && self.core.keys().wrong_account(),
            developer_mode_used: {
                self.sync_dev_mode_active(&s, false);
                br_contracts::developer::taint_file_exists(&self.opt.home)
            },
            reindex: self.reindex().and_then(|r| r.status()),
            gpu_yield: self.gpu_yield.status(&s),
            ocr_not_installed: s.ocr.enabled
                && self.keyframes().is_some_and(|k| k.ocr_not_installed()),
            capture_drops: self.capture_drops_status().0,
            replay_text,
            wgc_border: self
                .capture()
                .and_then(|c| c.wgc_border_status().map(str::to_string)),
            index_queue,
            nsfw_engine: self
                .supervisor()
                .hello()
                .as_ref()
                .and_then(br_contracts::NsfwEngineStatus::from_hello),
            amd_ep: if s.inference.amd_experimental {
                br_contracts::AmdEpStatus::load(&DataPaths::amd_ep_status(&self.opt.home))
            } else {
                None
            },
            fallbacks: Some(super::fallbacks::snapshot()).filter(|f| !f.is_empty()),
            excluded_visible: self.capture().is_some_and(|c| c.excluded_visible()),
            bypass: Some(self.core.settings().bypass().active()).filter(|b| !b.is_empty()),
            bypass_programs: Some(self.core.settings().bypass().programs()).filter(|b| !b.is_empty()),
            update_offer: self.updater.offer(s.update.auto),
            gate_programs: self.gate_rt().is_some_and(|g| g.runs_programs()),
            gate_program_ran: self.gate_rt().is_some_and(|g| g.program_ran()),
            network_folder: network_folder_key(&s)
                .or_else(|| self.core.backup().uses_network_folder().then_some("backup.folder"))
                .map(str::to_string),
        }
    }

    fn gpu_request(&self, seconds: Option<u64>, by: &str) {
        self.request_gpu(seconds, by);
    }

    fn pause(&self, duration: Option<Duration>, reason: &str) {
        let r = if reason == "ipc" {
            "ipc"
        } else if let Some(label) = reason.strip_prefix("mcp:") {
            *self.mcp_paused_by.lock().unwrap_or_else(|e| e.into_inner()) = label.to_string();
            "mcp"
        } else {
            "user"
        };
        let now = Utc::now();
        let until = duration.map(|d| now + ChronoDuration::from_std(d).unwrap_or_default());
        self.pause.set(r, until);
        if r == "mcp"
            && let Some(st) = self.store()
            && let Err(e) = st.add_pause_span(
                now,
                until.unwrap_or(now + ChronoDuration::minutes(60)),
                reason.strip_prefix("mcp:").unwrap_or_default(),
            )
        {
            AgentLog::warn(&format!("pause span not recorded: {e}"));
        }
        self.save_holds();
        self.flush_audio();
        let desc = match duration {
            None => "until resume".to_string(),
            Some(d) => format!("for {:.0} min", d.as_secs_f64() / 60.0),
        };
        AgentLog::info(&format!("paused ({r}) {desc}"));
        self.raise_status(true);
    }

    fn resume(&self, reason: &str) {
        Self::clear_for_resume(&self.pause, reason);
        self.save_holds();
        if let Some(g) = self.guard.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            g.refresh();
        }
        if let Some(st) = self.store()
            && let Err(e) = st.end_pause_spans(Utc::now())
        {
            AgentLog::warn(&format!("pause span not ended: {e}"));
        }
        let msg = if reason != "ipc" {
            "resumed"
        } else if self.pause.has("user") {
            "resumed (ipc), user pause kept"
        } else {
            "resumed (ipc)"
        };
        AgentLog::info(msg);
        self.raise_status(true);
    }

    fn is_panic_paused(&self) -> bool {
        self.pause.has("panic")
    }

    fn is_unlocked(&self) -> bool {
        self.gate
            .is_ui_open(br_contracts::developer::effective_require_unlock(&self.settings()))
    }

    fn is_unlocked_for_pipes(&self) -> bool {
        self.gate
            .is_open(br_contracts::developer::effective_require_unlock(&self.settings()))
    }

    fn ui_presence(&self, presence: &str) {
        if let Some(p) = UiPresence::parse(presence) {
            self.gate.presence(p, ui_relock(&self.settings()));
            self.raise_status(false);
        }
    }

    fn is_user_locked(&self) -> bool {
        self.gate.is_user_locked()
    }

    fn ui_busy(&self, busy: bool) {
        if busy {
            self.gate.hold_ui();
        } else if self.gate.release_ui(ui_relock(&self.settings())) {
            self.raise_status(false);
        }
    }

    fn unlock(&self, ct: &CancelToken) -> bool {
        self.unlock_detailed(ct).is_verified()
    }

    fn audio_models_ready(&self) -> bool {
        AgentHost::audio_models_ready(self)
    }

    fn diag_report(&self) -> String {
        use crate::host::diag_log;
        let mut out = diag_log::system_line(
            &self.opt.home,
            br_core::ipc::command_processor::CommandProcessor::APP_VERSION,
        );
        out.push('\n');
        for l in diag_log::config_lines(&self.settings()) {
            out.push_str(&l);
            out.push('\n');
        }
        out.push_str("Performance:\n");
        for l in diag_log::performance_lines(
            &self.core.settings().current(),
            &self.settings(),
            &self.core.settings().perf_context(),
        ) {
            out.push_str(&l);
            out.push('\n');
        }
        out.push('\n');
        out.push_str(&crate::host::diagnostics::Diagnostics::report(self));
        let now_ms = tick_count64();
        let tr = self.transcriber.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for src in self.open_audio_sources() {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!(
                "audio {}: segments {}, queue dropped {}, dropped audio {} s, last 10 min dropped {}",
                src.source(),
                src.segments(),
                src.evicted(),
                src.dropped_ms() / 1000,
                src.loss_share_at(now_ms)
                    .map_or_else(|| "n/a".to_string(), |p| format!("{:.0} %", p * 100.0)),
            ));
            if let Some(tr) = tr.as_ref() {
                out.push_str(&format!(
                    ", transcriber gave up {}, blocked {}",
                    tr.gave_up(),
                    tr.blocked()
                ));
            }
            out.push('\n');
        }
        out
    }

    fn set_hello_owner(&self, hwnd: isize, client_pid: i32) {
        if client_pid > 0 && window_pid(hwnd) == Some(client_pid as u32) {
            *self.hello_owner.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd, client_pid));
        }
    }

    fn note_ui_pid(&self, pid: i32) {
        if pid > 0 && !self.is_side_window(pid as u32) {
            self.last_ui_pid.store(pid as u32, Ordering::Release);
        }
    }

    fn ui_client_seen(&self, pid: i32) {
        let Ok(pid) = u32::try_from(pid) else {
            return;
        };
        if pid == 0
            || self.ui_tether.tracked() == pid
            || self.quit_requested_at.load(Ordering::Acquire) != 0
            || self.is_side_window(pid)
            || !is_ui_process(pid)
        {
            return;
        }
        let weak = self
            .weak_self
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let _ = self
            .ui_restart_pid
            .compare_exchange(pid, 0, Ordering::AcqRel, Ordering::Acquire);
        self.ui_tether.attach(pid, move |pid, code| {
            if let Some(h) = weak.upgrade() {
                h.on_ui_ended(pid, code);
            }
        });
    }

    fn unlock_detailed(&self, ct: &CancelToken) -> HelloVerifyResult {
        let s = self.settings();
        let locks = self.gate.locks();
        if !br_contracts::developer::effective_require_unlock(&s) {
            self.gate.release_user_lock();
            if !self.core.keys().needs_passphrase() {
                self.end_panic(locks);
            }
            self.save_holds();
            self.raise_status(true);
            return HelloVerifyResult::Verified;
        }
        let lock_before = self.lock_before_prompt();
        let hwnd = self.hello_hwnd();
        let cancel_flag = Arc::new(AtomicBool::new(ct.is_cancelled()));
        let flag_cb = cancel_flag.clone();
        let _reg = ct.on_cancel(move || flag_cb.store(true, Ordering::Release));
        let mut res = self.core.keys().verify_user_detailed(
            hwnd,
            "Unlock BetterRecall to view your history",
            Some(&cancel_flag),
        );
        if res.is_verified() {
            self.end_stale_lock(lock_before);
        }
        if res.is_verified() && !self.core.keys().needs_passphrase() {
            if self
                .gate
                .open_since(locks, s.security.unlock_timeout_min, ui_relock(&s))
            {
                self.end_panic(locks);
                self.save_holds();
            } else {
                AgentLog::info("unlock: BetterRecall was locked meanwhile and stays locked");
                res = HelloVerifyResult::Canceled;
            }
        }
        self.raise_status(true);
        res
    }

    fn verify_user(&self, ct: &CancelToken) -> HelloVerifyResult {
        self.verify_user_message(
            "Confirm it is you to set a new BetterRecall unlock password",
            ct,
        )
    }

    fn verify_user_message(&self, message: &str, ct: &CancelToken) -> HelloVerifyResult {
        let hwnd = self.hello_hwnd();
        let cancel_flag = Arc::new(AtomicBool::new(ct.is_cancelled()));
        let flag_cb = cancel_flag.clone();
        let _reg = ct.on_cancel(move || flag_cb.store(true, Ordering::Release));
        let lock_before = self.lock_before_prompt();
        let res = self
            .core
            .keys()
            .verify_user_detailed(hwnd, message, Some(&cancel_flag));
        if res.is_verified() {
            self.end_stale_lock(lock_before);
        }
        res
    }

    fn gate(&self, call: br_core::GateCall) -> Result<String, AgentError> {
        let Some(g) = self.gate_rt() else {
            return Err(AgentError::NotSupported);
        };
        if matches!(call, br_core::GateCall::Run { source: br_core::GateSource::Ui, .. }) {
            self.sync_gate_lock(&g, &self.settings());
        }
        g.call(call, self.is_unlocked())
    }

    fn note_local_ai(&self, failure_code: Option<&str>) {
        super::fallbacks::note_local_ai(failure_code.is_some());
    }

    fn notify_privacy(&self, title: &str, body: &str) {
        self.notify(Notification::Privacy, title, body, None);
    }

    fn dismiss_privacy_restored_notice(&self) {
        *self
            .privacy_guard_notice
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    // LOCK: an unlock with the passphrase answers only after the store is open; open_store_loop does the rest of the start.
    fn open_store_now(&self) {
        if let Err(e) = self.core.open_store_if_loaded(&self.cts.token()) {
            AgentLog::warn_err("store open after the passphrase failed", &e.to_string());
        }
    }

    fn on_key_recovered(&self) {
        match self.core.open_store_if_loaded(&self.cts.token()) {
            Ok(true) => {
                AgentLog::info("store open after recovery code");
                self.on_store_open();
                return;
            }
            Ok(false) => {}
            Err(e) => AgentLog::warn_err("store open after recovery code failed", &e.to_string()),
        }
        self.raise_status(true);
    }

    fn on_warnings_changed(&self) {
        self.raise_status(true);
    }

    fn restart(&self) {
        self.restart_asked.store(true, Ordering::Release);
        self.take_balloon_back();
        self.request_quit_with_source("restart for a restore");
    }

    fn capture_recheck(&self) -> Result<br_contracts::CaptureRecheck, AgentError> {
        let borderless = self
            .capture()
            .map(|c| c.recheck_borderless())
            .unwrap_or_else(|| "unknown".to_string());
        Ok(br_contracts::CaptureRecheck { borderless })
    }

    fn ocr_retry(&self) -> Result<br_contracts::OcrRetry, AgentError> {
        let models_missing = self.text_models_missing();
        if models_missing.iter().any(|m| m == "ocr") {
            AgentLog::info("ocr retry: the OCR model is not installed; download it in Settings > Models");
            return Ok(br_contracts::OcrRetry { retried: false, models_missing });
        }
        if let Some(k) = self.keyframes() {
            k.retry_ocr();
        }
        if let Some(c) = self.capture() {
            c.retry_all();
        }
        self.supervisor.clear_backoff();
        if !self.models_downloading.load(Ordering::Acquire) {
            if let Some(ref hook) = *self
                .on_worker_restart_for_test
                .lock()
                .unwrap_or_else(|e| e.into_inner())
            {
                hook("ocr retry");
            }
            self.supervisor.request_restart("ocr retry");
        }
        AgentLog::info("ocr retry: text recognition is tested again on the next keyframe");
        Ok(br_contracts::OcrRetry { retried: true, models_missing })
    }

    fn reindex_start(&self) -> Result<br_contracts::ReindexStatus, AgentError> {
        let rx = self
            .reindex()
            .ok_or_else(|| AgentError::InvalidOperation("Reindex runner not ready.".to_string()))?;
        let st = rx.start_reindex().map_err(AgentError::InvalidOperation)?;
        self.raise_status(true);
        Ok(st)
    }

    fn reindex_stop(&self) -> Result<br_contracts::ReindexStatus, AgentError> {
        let rx = self
            .reindex()
            .ok_or_else(|| AgentError::InvalidOperation("Reindex runner not ready.".to_string()))?;
        let st = rx.stop_reindex().map_err(AgentError::InvalidOperation)?;
        self.raise_status(true);
        Ok(st)
    }

    fn embedding_switch_estimate(
        &self,
        family: &str,
    ) -> Result<br_contracts::EmbeddingSwitchEstimate, AgentError> {
        let norm = family.trim();
        if !br_contracts::embedding_models::EMBEDDING_MODELS.contains(&norm) {
            return Err(AgentError::InvalidOperation(
                "Unknown embedding model family.".to_string(),
            ));
        }
        let Some(store) = self.store() else {
            return Ok(br_contracts::EmbeddingSwitchEstimate {
                captures: 0,
                eta_s: 0,
            });
        };
        let to_siglip = norm == "siglip2";
        let (images, text) = store
            .count_switch_captures(to_siglip)
            .map_err(|e| AgentError::InvalidOperation(e.to_string()))?;
        let (img_ms, txt_ms) = Self::cached_bench(&self.last_bench, &self.core)
            .and_then(|r| r.inference)
            .and_then(|inf| {
                let row = inf
                    .devices
                    .iter()
                    .find(|d| d.ok && d.device == inf.chosen)
                    .or_else(|| inf.devices.iter().find(|d| d.ok))?;
                Some((row.image_ms.max(0.0), row.text_ms.max(0.0)))
            })
            .unwrap_or((150.0, 20.0));
        let captures = images + text;
        let total_ms = if norm == "text" {
            captures as f64 * txt_ms
        } else {
            images as f64 * img_ms + text as f64 * txt_ms
        };
        let eta_s = (total_ms / 1000.0).ceil() as i64;
        Ok(br_contracts::EmbeddingSwitchEstimate { captures, eta_s })
    }

    fn mcp_client(&self, server_pid: i32) -> br_core::ipc::mcp_gate::McpClientInfo {
        self.mcp_identity.resolve(server_pid)
    }

    fn process_created(&self, pid: i32) -> Option<u64> {
        let pid = u32::try_from(pid).ok()?;
        crate::native::get_process_image_path_and_creation(pid)?.1
    }

    fn gate_caller(
        &self,
        client_pid: i32,
        created: Option<u64>,
        image: &str,
    ) -> br_core::ipc::gate_callers::OutsideCaller {
        crate::host::mcp_approval::describe_caller(client_pid, created, image, &self.opt.install_dir)
    }

    fn gate_caller_prompt(&self, _id: &str, display: &str, script_host: bool) {
        let extra = if script_host
            && (display.contains(" running inline:") || display.contains(" running cmd:"))
        {
            "This program runs code typed on its command line, so it can only be allowed once."
        } else if script_host {
            "This is a script host: allowing it trusts any program on your account that can start this script, so prefer Allow once."
        } else {
            ""
        };
        let lang = self.lang();
        self.notify_as_written(
            Notification::RecallGate,
            &lang.say("A program wants to use Recall Gate"),
            &caller_prompt_text(lang, display, extra),
            Some("settings:gate"),
        );
        self.on_warnings_changed();
    }

    fn mcp_capture_app(
        &self,
        app: &str,
        ct: &CancelToken,
    ) -> Result<br_contracts::ThumbData, AgentError> {
        let s = self.settings();
        if !s.capture.consented || !s.capture.enabled {
            return Err(AgentError::InvalidOperation("Capture is off.".to_string()));
        }
        if self.get_status().paused {
            return Err(AgentError::InvalidOperation(
                "Capture is paused.".to_string(),
            ));
        }
        let mut shot = crate::host::capture_app::capture_app(app, &s.privacy)
            .map_err(AgentError::InvalidOperation)?;
        let p = &s.privacy;
        // PRIVACY: Enforce the explicit-image filter before returning a live MCP capture and zeroize the image bytes on refusal or error.
        let gate = crate::host::capture_app::nsfw_gate(p.nsfw_filter, || {
            self.worker
                .nsfw_check(&shot.bytes, &shot.mime, p.nsfw_threshold, ct)
                .map(|r| r.dropped)
                .map_err(|e| e.to_string())
        });
        if let Err(why) = gate {
            shot.bytes.zeroize();
            AgentLog::info(&format!("mcp capture_app_now: {why}"));
            return Err(AgentError::InvalidOperation(why.to_string()));
        }
        Ok(shot)
    }

    fn mcp_approve(
        &self,
        req: &br_core::ipc::mcp_gate::McpApprovalRequest,
        abandoned: &dyn Fn() -> bool,
    ) -> br_core::ipc::mcp_gate::McpApprovalReply {
        let s = self.settings();
        let ui = crate::host::mcp_approval::FluentPromptUi {
            install_dir: &self.opt.install_dir,
            theme: &s.ui.theme,
            accent: &s.ui.catppuccin_accent,
            language: &s.ui.language,
        };
        let reply = self.mcp_prompter.ask(req, abandoned, Some(ui));
        AgentLog::info(&format!(
            "approval: {} by {}: {:?}",
            req.tool,
            req.client.label(),
            reply.answer
        ));
        reply
    }

    fn os_integrity_state(&self) -> Result<OsIntegrityState, AgentError> {
        Ok(self
            .os_integrity
            .state(self.settings().security.os_integrity))
    }

    fn os_integrity_run(&self, _ct: &CancelToken) -> Result<OsIntegrityState, AgentError> {
        if self.os_integrity.run(OsIntegrityService::MANUAL_BUDGET) {
            self.raise_status(true);
        }
        self.os_integrity_state()
    }

    fn os_integrity_ignore(
        &self,
        check: &str,
        fingerprint: &str,
        ignore: bool,
    ) -> Result<OsIntegrityState, AgentError> {
        let before = self.os_integrity.critical_open();
        self.os_integrity
            .set_ignored(check, fingerprint, ignore)
            .map_err(AgentError::InvalidOperation)?;
        if before != self.os_integrity.critical_open() {
            self.raise_status(true);
        }
        self.os_integrity_state()
    }

    fn os_integrity_ignore_all(&self) -> Result<OsIntegrityState, AgentError> {
        let before = self.os_integrity.critical_open();
        self.os_integrity
            .ignore_all()
            .map_err(AgentError::InvalidOperation)?;
        if before != self.os_integrity.critical_open() {
            self.raise_status(true);
        }
        self.os_integrity_state()
    }

    fn open_read_gate(&self) {
        self.open_read_gate_since(self.gate.locks());
    }

    fn read_gate_locks(&self) -> u64 {
        self.gate.locks()
    }

    fn open_read_gate_since(&self, locks: u64) -> bool {
        let s = self.settings();
        if !self
            .gate
            .open_since(locks, s.security.unlock_timeout_min, ui_relock(&s))
        {
            return false;
        }
        self.end_panic(locks);
        self.save_holds();
        self.raise_status(true);
        true
    }

    // PRIVACY: Lock the read gate and flush thumbnails, replay samples, and held keyframes from RAM.
    fn lock(&self) {
        if let Some(g) = self.gate_rt() {
            g.cancel_shots();
        }
        self.gate.lock_by_user();
        self.gate_lock_now();
        self.save_holds();
        self.thumbs.clear_cache();
        self.sampler.clear();
        if let Some(k) = self.keyframes() {
            k.clear_hold("lock");
        }
        self.raise_status(true);
    }

    fn consent(&self) {
        let patch = serde_json::json!({ "capture": { "consented": true } });
        if let Some(err) = self.core.settings().try_update(&patch) {
            AgentLog::warn_err("consent update failed", &err);
            return;
        }
        self.snapshot_without_listener();
        self.pause.clear("consent");
        self.raise_status(true);
    }

    fn save_replay(&self, ct: &CancelToken) -> Result<ReplayClip, AgentError> {
        let s = self.settings();
        if !s.replay.enabled {
            let lite = br_contracts::Edition::parse(&s.inference.edition) == br_contracts::Edition::Lite;
            return Err(AgentError::InvalidOperation(
                if lite { br_core::CommandProcessor::ERR_NOT_IN_LITE } else { br_core::CommandProcessor::ERR_REPLAY_OFF }.to_string(),
            ));
        }
        let capture = self
            .capture()
            .ok_or_else(|| AgentError::InvalidOperation("Replay is not running.".to_string()))?;
        let _pass = self.core.enter_work().map_err(|e| AgentError::InvalidOperation(e.to_string()))?;
        // LOCK: Serialize replay saves via save_lock so concurrent saves do not collide on export scratch or clip IDs.
        let guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        let sw = Instant::now();
        let (ts, id, path, encrypted, duration_ms) =
            self.write_replay_clip(|out| capture.save_replay(out), ct)?;
        let bytes = std::fs::metadata(&path)
            .map(|m| m.len() as i64)
            .unwrap_or(0);
        AgentLog::info(&format!(
            "replay saved: {duration_ms} ms, {} KiB, encrypted={encrypted}, {} ms",
            bytes / 1024,
            sw.elapsed().as_millis()
        ));
        if self.settings().replay.notify {
            self.notify(
                Notification::ReplaySaved,
                "Replay saved",
                &format!(
                    "Last {} s saved. Click to open the replay list.",
                    duration_ms / 1000
                ),
                None,
            );
        }
        // LOCK: storing the search frames can wait for a busy store, so save_lock is released first.
        drop(guard);
        self.index_replay_frames(&id, ts, duration_ms);
        Ok(ReplayClip {
            id,
            ts,
            duration_ms,
            bytes,
            encrypted,
            path: path.to_string_lossy().into_owned(),
        })
    }

    fn list_replays(&self) -> Vec<ReplayClip> {
        self.replays().list()
    }

    fn export_replay(&self, id: &str, path: &Path, ct: &CancelToken) -> Result<(), AgentError> {
        self.replays().export(id, path, ct)
    }

    fn read_replay(&self, id: &str, offset: u64) -> Result<br_contracts::ReplayPart, AgentError> {
        self.replays().read_part(id, offset)
    }

    fn delete_replay(&self, id: &str) -> Result<(), AgentError> {
        self.replays().delete(id)?;
        if let Some(st) = self.store()
            && let Err(e) = st.delete_replay_frames(id)
        {
            AgentLog::warn_err("replay frames delete", &e.to_string());
            if let StoreError::ImagesLeft { images, unreadable, .. } = e {
                self.notify_privacy(
                    "Some images are not deleted yet",
                    &br_core::CommandProcessor::images_left_text(images, unreadable),
                );
            }
        }
        Ok(())
    }

    fn panic(&self) {
        let me = self.weak_self.lock().unwrap_or_else(|e| e.into_inner()).upgrade();
        match me {
            Some(me) => me.panic_press("Choose Panic".to_string(), false)(),
            None => self.panic_lock(),
        }
    }

    fn bench(&self, ct: &CancelToken) -> Result<BenchResult, AgentError> {
        // LOCK: Non-blocking try-lock on bench_lock ensures only one benchmark runs at a time while holding pause reason "bench".
        let Some(_bench_guard) = crate::util::try_lock_recover(&self.bench_lock, "bench_lock")
        else {
            return Err(AgentError::InvalidOperation(
                "A benchmark is already running.".to_string(),
            ));
        };
        let _paused = self.pause.hold("bench");
        let local = self.bench_cancel_source();
        let l2 = local.clone();
        let _link = ct.on_cancel(move || l2.cancel());
        let ct = &local.token();
        let res = self.worker.bench(ct).map_err(|e| match e {
            WorkerError::Cancelled => AgentError::Cancelled,
            other => AgentError::Other(other.message().to_string()),
        })?;
        self.prune_stale_models();
        let mut updated = self.current_bench().unwrap_or_else(|| BenchReport {
            ts: Utc::now(),
            took_ms: 0,
            hardware: br_contracts::HardwareInfo::default(),
            inference: None,
            encoders: Vec::new(),
            replay_skipped: false,
            capture: None,
            search: None,
            recommendations: Vec::new(),
            cpu_threads: None,
            undo: None,
        });
        updated.inference = Some(res.clone());
        self.apply_bench_report(updated);
        Ok(res)
    }

    fn bench_full(&self, ct: &CancelToken) -> Result<BenchReport, AgentError> {
        let capture = self
            .capture()
            .ok_or_else(|| AgentError::InvalidOperation("Capture is not running.".to_string()))?;
        // LOCK: Non-blocking try-lock on bench_lock ensures only one benchmark runs at a time while holding pause reason "bench".
        let Some(_bench_guard) = crate::util::try_lock_recover(&self.bench_lock, "bench_lock")
        else {
            return Err(AgentError::InvalidOperation(
                "A benchmark is already running.".to_string(),
            ));
        };
        let _paused = self.pause.hold("bench");
        let local = self.bench_cancel_source();
        let l2 = local.clone();
        let _link = ct.on_cancel(move || l2.cancel());
        let ct = &local.token();
        let worker = self.worker.clone();
        let threads_worker = self.worker.clone();
        let settings_store = self.core.settings().clone();
        let devices = capture.devices().clone();
        let target = AgentBenchTarget::from_capture(
            capture,
            Arc::new(move |ct2| match worker.bench(ct2) {
                Ok(res) => Ok(Some(res)),
                Err(WorkerError::Cancelled) => Err(BenchError::Cancelled),
                Err(e) => Err(BenchError::Failed(e.message().to_string())),
            }),
            Arc::new(move || settings_store.effective()),
            devices,
        )
        .map_err(|e| match e {
            BenchError::Cancelled => AgentError::Cancelled,
            BenchError::Failed(msg) => AgentError::InvalidOperation(msg),
        })?
        .with_cpu_threads_bench(Arc::new(move |ct2| match threads_worker.bench_threads(ct2) {
            Ok(res) => Ok(res),
            Err(WorkerError::Cancelled) => Err(BenchError::Cancelled),
            Err(e) => Err(BenchError::Failed(e.message().to_string())),
        }));
        let report =
            BenchRunner::run(&target, Duration::from_millis(2500), Utc::now, ct).map_err(|e| {
                match e {
                    BenchError::Cancelled => AgentError::Cancelled,
                    BenchError::Failed(msg) => AgentError::Other(msg),
                }
            })?;
        AgentLog::info(&format!(
            "full benchmark completed in {} ms with {} encoder results",
            report.took_ms,
            report.encoders.len()
        ));
        self.prune_stale_models();
        self.apply_bench_report(report.clone());
        Ok(report)
    }

    fn bench_cancel(&self) {
        // LOCK: Drain bench_cancels before calling cancel() so cancellation callbacks cannot re-enter bench_cancels.
        let list = std::mem::take(
            &mut *self
                .bench_cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        let mut n = 0;
        for c in list.iter().filter_map(std::sync::Weak::upgrade) {
            c.cancel();
            n += 1;
        }
        if n > 0 {
            AgentLog::info("benchmark cancelled");
        }
    }

    fn models_list(&self) -> Result<ModelsList, AgentError> {
        let (catalog, _) = self.effective_catalog()?;
        let live_settings = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        let downloading = self.models_downloading.load(Ordering::Acquire)
            || br_fetch::models_download_running(&models_dir);
        let needed = crate::host::models::needed_for_edition(
            br_contracts::ModelFileList::load(&DataPaths::models_needed(&self.opt.home)),
            &catalog,
            br_contracts::Edition::parse(&live_settings.inference.edition)
                == br_contracts::Edition::Lite,
        );
        let lite = br_contracts::Edition::parse(&live_settings.inference.edition)
            == br_contracts::Edition::Lite;
        let mut list = crate::host::models::list_models(&models_dir, &catalog, downloading, &needed);
        let selection = br_fetch::Selection::load(&models_dir);
        let bytes_in = |edition: br_contracts::Edition, sets: &[br_fetch::ModelSet]| -> Vec<u64> {
            let mut s = Settings::clone(&live_settings);
            s.inference.edition = edition.as_str().to_string();
            let mut sel = selection.clone();
            self.keep_measured_files(&mut sel, &models_dir, &catalog, &s);
            let filter = br_contracts::nsfw::FILTER_COMPONENT;
            sel.set_wanted_if_absent(&models_dir, &catalog, filter, br_contracts::nsfw::filter_model_wanted(&s));
            sets.iter()
                .map(|set| crate::host::models::set_bytes(&models_dir, &catalog, *set, &sel))
                .collect()
        };
        let full = bytes_in(
            br_contracts::Edition::Full,
            &[br_fetch::ModelSet::Full, br_fetch::ModelSet::Minimal],
        );
        list.full_bytes = full[0];
        list.minimal_bytes = full[1];
        list.lite_bytes = bytes_in(br_contracts::Edition::Lite, &[br_fetch::ModelSet::Lite])[0];
        list.variant_bytes = crate::host::models::variant_missing_bytes(&models_dir, &catalog, lite);
        list.waits_for_unmetered = self.updater.metered().waiting();
        list.agent_download = self
            .agent_download
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(d, _)| d.clone());
        Ok(list)
    }

    fn models_cancel(&self) -> Result<ModelsList, AgentError> {
        let running = self
            .agent_download
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, cancel)| cancel.clone());
        if let Some(cancel) = running {
            cancel.cancel();
        }
        self.models_list()
    }

    fn models_download(
        &self,
        target: &str,
        emit: &mut dyn FnMut(ModelsProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        self.filter_download_cancelled.store(false, Ordering::Release);
        let seq = self.filter_choice_seq.load(Ordering::Acquire);
        let res = self.models_download_synced(target, emit, ct);
        if ct.is_cancelled()
            && Self::brings_filter(target)
            && self.filter_choice_seq.load(Ordering::Acquire) == seq
        {
            self.filter_download_cancelled.store(true, Ordering::Release);
        }
        res
    }

    fn models_remove(&self, id: &str) -> Result<ModelsList, AgentError> {
        let busy = || {
            Err(AgentError::InvalidOperation(
                "Wait until the model download ends.".to_string(),
            ))
        };
        if self.models_downloading.load(Ordering::Acquire) {
            return busy();
        }
        let (catalog, _) = self.effective_catalog()?;
        if catalog.component(id).is_none() {
            return Err(AgentError::InvalidOperation("Unknown model.".to_string()));
        }
        let live_settings = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        if br_fetch::models_download_running(&models_dir) {
            return busy();
        }
        let installed = br_fetch::installed_state(&models_dir, &catalog)
            .into_iter()
            .any(|(cid, st)| cid == id && st != br_fetch::ComponentState::Missing);
        if !installed {
            return Err(AgentError::InvalidOperation("This model is not installed.".to_string()));
        }
        match self.remove_models_held(&models_dir, &catalog, &[id]) {
            Ok(()) => {
                self.audio_models_checked_at.store(i64::MIN, Ordering::Release);
                AgentLog::info(&format!("models remove: {id}"));
                if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
                    sel.removed_components.insert(id.to_string());
                }) {
                    AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
                }
            }
            Err(e) => {
                AgentLog::warn(&format!("models remove {id} failed: {e}"));
                return Err(AgentError::InvalidOperation(format!(
                    "The model could not be removed: {e}."
                )));
            }
        }
        self.models_list()
    }

    fn update_status(&self) -> Result<UpdateStatus, AgentError> {
        Ok(self
            .updater
            .status(self.core.settings().current().update.auto))
    }

    fn update_check(&self, ct: &CancelToken) -> Result<UpdateStatus, AgentError> {
        let was_revoked = self.release_key_revoked();
        let res = self
            .updater
            .check(self.core.settings().current().update.auto, ct);
        if self.release_key_revoked() != was_revoked {
            self.raise_status(true);
        }
        res
    }

    fn update_download(
        &self,
        emit: &mut dyn FnMut(UpdateProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        self.updater.download(emit, ct)
    }

    fn update_apply(&self) -> Result<UpdateStatus, AgentError> {
        self.updater
            .apply(self.core.settings().current().update.auto)
    }

    fn on_panicked(&self, cb: Arc<dyn Fn() + Send + Sync>) -> ListenerGuard {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        let list = self.panic_listeners.clone();
        list.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, cb));
        ListenerGuard::new(move || {
            list.lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(i, _)| *i != id);
        })
    }

    fn on_status_changed(&self, cb: Arc<dyn Fn(&AgentStatus) + Send + Sync>) -> ListenerGuard {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        let list = self.status_listeners.clone();
        list.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, cb));
        ListenerGuard::new(move || {
            list.lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(i, _)| *i != id);
        })
    }

    fn on_gate_event(&self, cb: Arc<dyn Fn(&str) + Send + Sync>) -> ListenerGuard {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        let list = self.gate_event_listeners.clone();
        list.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, cb));
        ListenerGuard::new(move || {
            list.lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(i, _)| *i != id);
        })
    }

    fn on_capture_stored(&self, cb: Arc<dyn Fn(&CaptureMeta) + Send + Sync>) -> ListenerGuard {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        let list = self.capture_listeners.clone();
        list.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, cb));
        ListenerGuard::new(move || {
            list.lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(i, _)| *i != id);
        })
    }
}

fn storage_equal(a: &StorageSettings, b: &StorageSettings) -> bool {
    a.min_free_gb == b.min_free_gb && a.max_gb == b.max_gb && a.overwrite == b.overwrite
}

fn hotkeys_equal(a: &HotkeySettings, b: &HotkeySettings) -> bool {
    a.search == b.search
        && a.pause == b.pause
        && a.replay == b.replay
        && a.panic == b.panic
        && a.timeline == b.timeline
        && a.home == b.home
        && a.lock == b.lock
}

struct LoopEnd {
    over: Arc<AtomicBool>,
    window: Arc<MessageWindow>,
}

impl Drop for LoopEnd {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Release);
        self.window.quit();
    }
}

pub(crate) fn run_bounded(name: &'static str, limit: Duration, f: impl FnOnce() + Send + 'static) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let spawned = thread::Builder::new()
        .name(format!("BetterRecall.Bounded.{name}"))
        .spawn(move || {
            f();
            let _ = tx.send(());
        });
    match spawned {
        Ok(_) => match rx.recv_timeout(limit) {
            Ok(()) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => AgentLog::warn(&format!(
                "{name} still running after {} ms",
                limit.as_millis()
            )),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                AgentLog::warn(&format!("{name} failed"))
            }
        },
        Err(e) => AgentLog::warn_err(name, &e.to_string()),
    }
}

fn ui_relock(s: &br_contracts::Settings) -> UiRelock {
    UiRelock {
        foreground_min: s.security.foreground_relock_min,
        background_min: s.security.background_relock_min,
    }
}

fn window_pid(hwnd: isize) -> Option<u32> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if hwnd == 0 {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: pid is a valid writable stack u32 and GetWindowThreadProcessId validates hwnd.
    let tid = unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut std::ffi::c_void), Some(&mut pid)) };
    (tid != 0 && pid != 0).then_some(pid)
}

fn window_shown(hwnd: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    let h = HWND(hwnd as *mut std::ffi::c_void);
    // SAFETY: Win32 visibility queries validate h and safely return false if the window has closed.
    unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() }
}

struct OcrFetchFailed {
    files: Vec<String>,
    failures: usize,
    again_at: i64,
}

const STOPPED_METERED: &str = "The connection became metered.";

const STOPPED_BY_USER: &str = "The download was cancelled.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentStop {
    None,
    Metered,
    User,
}

fn stopped_by_user(e: &AgentError) -> bool {
    matches!(e, AgentError::InvalidOperation(m) if m == STOPPED_BY_USER)
}

fn stopped_metered(e: &AgentError) -> bool {
    matches!(e, AgentError::InvalidOperation(m) if m == STOPPED_METERED)
}

fn is_ui_process(pid: u32) -> bool {
    crate::native::get_process_image_path_and_creation(pid).is_some_and(|(path, _)| {
        std::path::Path::new(&path)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("BetterRecall.UI.exe"))
    })
}

pub fn pick_hello_owner(
    ui: Option<(isize, i32)>,
    ui_pid_of: impl Fn(isize) -> Option<u32>,
    own: isize,
) -> isize {
    match ui {
        Some((hwnd, pid)) if pid > 0 && ui_pid_of(hwnd) == Some(pid as u32) => hwnd,
        _ => own,
    }
}

pub fn ocr_failure_drops_keyframes(s: &Settings) -> bool {
    s.privacy.redact_passwords
        || s.privacy.redact_cards
        || s.privacy.redact_ids
        || s.privacy.redact_birth_dates
        || s.privacy.redact_emails
        || s.privacy.redact_phones
        || s.privacy.redact_names
        || s.privacy.redact_addresses
}

// PRIVACY: without the text recognition model screens are dropped while a text redaction is on (user decision 2026-12-23), so the user must see it.
pub fn ocr_missing_warning(not_installed: bool, s: &Settings) -> bool {
    not_installed && ocr_failure_drops_keyframes(s)
}

fn network_folder_key(s: &Settings) -> Option<&'static str> {
    let away = crate::host::gate::engine::on_network_drive;
    if s.gate.enabled && s.gate.write_folders.iter().any(|f| away(f)) {
        Some("gate.writeFolders")
    } else if s.replay.enabled && !s.replay.encrypt_exports && away(&s.replay.export_dir) {
        Some("replay.exportDir")
    } else {
        None
    }
}

fn replay_failed_note(e: &AgentError) -> &str {
    match e {
        AgentError::InvalidOperation(m) => m,
        _ => "Replay could not be saved.",
    }
}

fn replay_off_note(edition: &str) -> (&'static str, &'static str) {
    if br_contracts::Edition::parse(edition) == br_contracts::Edition::Lite {
        ("Instant replay is not in BetterRecall Lite.", "home")
    } else {
        ("Instant replay is off. You can turn it on in Settings.", "settings:replay")
    }
}

// PRIVACY: with text recognition switched off, screens are saved with readable private text, so the user must see it while a text redaction is on. No warning when every text redaction is off, because that is the user's choice.
pub fn ocr_off_warning(s: &Settings) -> bool {
    s.capture.consented
        && s.capture.enabled
        && !s.ocr.enabled
        && (s.keyframes.enabled || s.replay.enabled)
        && ocr_failure_drops_keyframes(s)
}

pub fn ocr_failure_warning_code(s: &Settings) -> &'static str {
    if ocr_failure_drops_keyframes(s) {
        "ocr-failing-dropping"
    } else {
        "ocr-failing"
    }
}

fn ocr_missing_code(no_windows_language: bool, drops: bool) -> &'static str {
    match (no_windows_language, drops) {
        (true, true) => "ocr-windows-language",
        (true, false) => "ocr-windows-language-saving",
        (false, true) => "ocr-missing",
        (false, false) => "ocr-missing-saving",
    }
}

fn caller_prompt_text(lang: Lang, display: &str, extra: &str) -> String {
    const BALLOON_UNITS: usize = 255;
    let text = |display: String| {
        let refused = lang.fill("{0} was refused. Open BetterRecall to allow it or not.", &[display]);
        if extra.is_empty() {
            refused
        } else {
            format!("{refused}{}{}", lang.gap(), lang.say(extra))
        }
    };
    let room = BALLOON_UNITS.saturating_sub(text(String::new()).encode_utf16().count());
    if display.encode_utf16().count() <= room {
        return text(display.to_string());
    }
    let half = room.saturating_sub(1) / 2;
    let take = |chars: &mut dyn Iterator<Item = char>| {
        let mut used = 0;
        chars
            .take_while(|c| {
                used += c.len_utf16();
                used <= half
            })
            .collect::<String>()
    };
    let start = take(&mut display.chars());
    let end: String = take(&mut display.chars().rev()).chars().rev().collect();
    text(format!("{start}\u{2026}{end}"))
}

pub const OCR_DROP_BALLOON_REPEAT: Duration = Duration::from_secs(6 * 3600);

// PRIVACY: Task View itself covers the whole screen and so sets the full-screen pause; the replay still runs and is black, so only the other pauses keep the alert away.
pub fn surface_alert_wanted(enabled: bool, pause: &PauseController, stuck: bool) -> bool {
    enabled && stuck && !pause.continuous_paused(true)
}

pub fn is_balloon_quiet_state(state: UserNotificationState) -> bool {
    matches!(
        state,
        UserNotificationState::Busy
            | UserNotificationState::FullscreenD3D
            | UserNotificationState::Presentation
    )
}

fn security_update_text(version: &str, bytes: u64, done: bool) -> String {
    let what = if done { "was downloaded" } else { "is downloading" };
    format!(
        "BetterRecall {version} ({} MB) {what} on a metered connection, because the key that signed the installed version has been withdrawn.",
        bytes.div_ceil(1_000_000)
    )
}

fn hiding_turned_on(old: &br_contracts::PrivacySettings, new: &br_contracts::PrivacySettings) -> bool {
    (new.redact_names && !old.redact_names) || (new.redact_addresses && !old.redact_addresses)
}

const BYPASS_NOTICE_TEXT: &str = "Bypass permissions now has one switch for each feature, a time limit, and covers more questions. Turn it on again if you still want it.";

const PROGRAM_ASK_CLICK: &str = "program-ask:";

type BypassEnd = (String, Option<DateTime<Utc>>);

fn shot_target(dest: &crate::host::gate::shots::ShotDest) -> String {
    use crate::host::gate::shots::ShotDest;
    match dest {
        ShotDest::Http { host } => host.clone(),
        ShotDest::File { path } => path.clone(),
        ShotDest::Pipe { name } => name.clone(),
        ShotDest::Caller { display } => display.clone(),
    }
}

fn bypass_until(active: &[BypassEnd], now: DateTime<Local>) -> Option<String> {
    if active.is_empty() {
        return None;
    }
    let ends: Option<Vec<DateTime<Utc>>> = active.iter().map(|(_, until)| *until).collect();
    let Some(last) = ends.and_then(|e| e.into_iter().max()) else {
        return Some(format!("Without asking: {UNTIL_OFF}"));
    };
    let last = last.with_timezone(&Local);
    let how = if last.date_naive() == now.date_naive() { "%H:%M" } else { "%Y-%m-%d %H:%M" };
    Some(format!("Without asking until {}", last.format(how)))
}

fn bypass_line(active: &[BypassEnd], now: DateTime<Local>) -> Option<String> {
    let names: Vec<&str> = active.iter().map(|(name, _)| name.as_str()).collect();
    bypass_until(active, now).map(|until| format!("{until} ({})", names.join(", ")))
}

fn urgent_done_text(done: &UrgentInstall) -> String {
    format!("BetterRecall {} was installed because it repairs a critical problem. Reason: {}", done.version, done.reason)
}

const LATE_SETUP: Duration = Duration::from_secs(10 * 60);

fn urgent_failed_text(version: &str) -> String {
    format!(
        "BetterRecall {version} repairs a critical problem, but it could not be installed. Click to open the update page and install it yourself. BetterRecall now tries again only while you are away."
    )
}

#[derive(Default)]
struct UpdateNotice {
    is_told: bool,
    seen: Option<String>,
}

fn model_update_text(version: &str, app: u64, models: u64) -> String {
    format!(
        "BetterRecall {version} ({} MB) comes with new AI models ({} MB). They are downloading now, replace the old ones and are installed with the update.",
        app.div_ceil(1_000_000),
        models.div_ceil(1_000_000)
    )
}

pub fn balloon_click_page_for(kind: Notification) -> &'static str {
    match kind {
        Notification::ReplaySaved | Notification::ReplayFailed => "replays",
        Notification::RecallGate => "gate",
        Notification::SecurityUpdate | Notification::ModelUpdate | Notification::UpdateAvailable => "settings:update",
        _ => "home",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OcrDropBalloonDecision {
    pub show: bool,
    pub next_was_failing: bool,
    pub next_last_shown: Option<Instant>,
}

pub fn ocr_drop_balloon_step(
    now: Instant,
    last_shown: Option<Instant>,
    currently_failing: bool,
    was_failing: bool,
) -> OcrDropBalloonDecision {
    if !currently_failing {
        return OcrDropBalloonDecision {
            show: false,
            next_was_failing: false,
            next_last_shown: None,
        };
    }
    let due = !was_failing
        || last_shown.is_none_or(|t| now.saturating_duration_since(t) >= OCR_DROP_BALLOON_REPEAT);
    if due {
        OcrDropBalloonDecision {
            show: true,
            next_was_failing: true,
            next_last_shown: Some(now),
        }
    } else {
        OcrDropBalloonDecision {
            show: false,
            next_was_failing: was_failing,
            next_last_shown: last_shown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureStallBalloonDecision {
    pub show: bool,
    pub next_was_shown: bool,
    pub next_stalled_since: Option<Instant>,
}

pub fn capture_stall_balloon_step(
    now: Instant,
    stalled_since: Option<Instant>,
    was_shown: bool,
    currently_stalled: bool,
) -> CaptureStallBalloonDecision {
    if !currently_stalled {
        return CaptureStallBalloonDecision {
            show: false,
            next_was_shown: false,
            next_stalled_since: None,
        };
    }
    let since = stalled_since.unwrap_or(now);
    let due = now.saturating_duration_since(since) >= Duration::from_secs(60);
    if due && !was_shown {
        CaptureStallBalloonDecision {
            show: true,
            next_was_shown: true,
            next_stalled_since: Some(since),
        }
    } else {
        CaptureStallBalloonDecision {
            show: false,
            next_was_shown: was_shown,
            next_stalled_since: Some(since),
        }
    }
}

// PRIVACY: decide which memory-isolation failures to alert on. Pure so the set/clear logic is tested.
// Each tuple is (fallback id, short log label, active). Active only while memory isolation is on and
// that step actually failed, so the banner clears when the step recovers or the setting is turned off.
pub fn isolation_alert_states(
    memory_isolation: bool,
    dacl_failed: bool,
    wer_failed: bool,
    ring_lock_failed: bool,
) -> [(&'static str, &'static str, bool); 3] {
    [
        ("isolation-process-dacl", "process memory is not locked down", memory_isolation && dacl_failed),
        ("isolation-wer", "crash reports are not opted out", memory_isolation && wer_failed),
        ("isolation-replay-lock", "replay video can be paged to disk", memory_isolation && ring_lock_failed),
    ]
}

#[cfg(test)]
mod isolation_alert_tests {
    use super::*;

    fn active(states: &[(&'static str, &'static str, bool); 3], id: &str) -> bool {
        states.iter().find(|(i, _, _)| *i == id).unwrap().2
    }

    #[test]
    fn isolation_alert_sets_and_clears() {
        let _why = br_testwhy::why!(
            "F1 review HIGH: the memory-isolation alert only set and never cleared, and the banner is closable:false, so it stayed until the agent restarted; it must clear when the step recovers, when replay is off (no ring), and when memory isolation is turned off"
        );
        assert!(active(&isolation_alert_states(true, true, false, false), "isolation-process-dacl"));
        assert!(active(&isolation_alert_states(true, false, true, false), "isolation-wer"));
        assert!(active(&isolation_alert_states(true, false, false, true), "isolation-replay-lock"));
        for s in isolation_alert_states(true, false, false, false) {
            assert!(!s.2, "{} must clear once the step recovers", s.0);
        }
        for s in isolation_alert_states(false, true, true, true) {
            assert!(!s.2, "{} must clear when memory isolation is off", s.0);
        }
    }
}

#[cfg(test)]
mod ocr_alert_tests {
    use super::*;

    fn settings_no_redact() -> Settings {
        let mut s = Settings::default();
        s.privacy.redact_passwords = false;
        s.privacy.redact_cards = false;
        s.privacy.redact_ids = false;
        s.privacy.redact_birth_dates = false;
        s.privacy.redact_emails = false;
        s.privacy.redact_phones = false;
        s.privacy.redact_names = false;
        s.privacy.redact_addresses = false;
        s
    }

    #[test]
    fn text_recognition_off_warns_only_while_private_text_is_saved_m7() {
        let _why = br_testwhy::why!("M7: with text recognition switched off, card numbers were saved readable and no page said so; a warning shows while capture is allowed and on and a text redaction is on, and not when the user turned every text redaction off");
        let mut s = settings_no_redact();
        s.privacy.redact_cards = true;
        s.capture.consented = true;
        assert!(!ocr_off_warning(&s), "text recognition is on");
        s.ocr.enabled = false;
        assert!(ocr_off_warning(&s));
        s.capture.enabled = false;
        assert!(!ocr_off_warning(&s), "capture is off");
        s.capture.enabled = true;
        s.capture.consented = false;
        assert!(!ocr_off_warning(&s), "no consent yet");
        s.capture.consented = true;
        s.keyframes.enabled = false;
        s.replay.enabled = false;
        assert!(!ocr_off_warning(&s), "no picture is saved");
        s.replay.enabled = true;
        assert!(ocr_off_warning(&s));
        s.privacy.redact_cards = false;
        assert!(!ocr_off_warning(&s), "redaction is off on purpose");
    }

    #[test]
    fn ocr_failure_dropping_vs_without_text_follows_redaction_flags() {
        let _why = br_testwhy::why!("documented: OCR failure raises ocr-failing-dropping when any text redaction flag is on and ocr-failing otherwise (6b6e002, agents.md 3.2)");
        let base = settings_no_redact();
        assert!(!ocr_failure_drops_keyframes(&base));
        assert_eq!(ocr_failure_warning_code(&base), "ocr-failing");

        assert!(!ocr_missing_warning(true, &base));

        let toggles: [fn(&mut Settings); 8] = [
            |s| s.privacy.redact_passwords = true,
            |s| s.privacy.redact_cards = true,
            |s| s.privacy.redact_ids = true,
            |s| s.privacy.redact_birth_dates = true,
            |s| s.privacy.redact_emails = true,
            |s| s.privacy.redact_phones = true,
            |s| s.privacy.redact_names = true,
            |s| s.privacy.redact_addresses = true,
        ];
        for toggle in toggles {
            let mut s = settings_no_redact();
            toggle(&mut s);
            assert!(ocr_failure_drops_keyframes(&s));
            assert_eq!(ocr_failure_warning_code(&s), "ocr-failing-dropping");
            assert!(ocr_missing_warning(true, &s) && !ocr_missing_warning(false, &s));
        }
    }

    #[test]
    fn a_missing_windows_text_language_has_its_own_warning() {
        let _why = br_testwhy::why!("V4 (B17): with Windows OCR chosen and no usable Windows language the banner said to download the model, which did not help and then dropped every screen; this case has its own code");
        assert_eq!("ocr-windows-language", ocr_missing_code(true, true));
        assert_eq!("ocr-missing", ocr_missing_code(false, true));
        assert_eq!("ocr-windows-language-saving", ocr_missing_code(true, false));
        assert_eq!("ocr-missing-saving", ocr_missing_code(false, false));
    }

    #[test]
    fn ocr_drop_balloon_edge_six_hour_repeat_and_reset() {
        let _why = br_testwhy::why!("documented: OCR drop tray balloon fires on edge, repeats every 6 hours, resets on recovery (6b6e002, agents.md 3.2); s23 2026-12-21: quiet moved to AgentHost::notify");
        let t0 = Instant::now();

        let t1 = t0 + Duration::from_secs(15);
        let d1 = ocr_drop_balloon_step(t1, None, true, false);
        assert!(d1.show);
        assert!(d1.next_was_failing);
        assert_eq!(d1.next_last_shown, Some(t1));

        let t2 = t1 + OCR_DROP_BALLOON_REPEAT - Duration::from_secs(1);
        let d2 = ocr_drop_balloon_step(t2, d1.next_last_shown, true, d1.next_was_failing);
        assert!(!d2.show);
        assert!(d2.next_was_failing);
        assert_eq!(d2.next_last_shown, Some(t1));

        let t4 = t1 + OCR_DROP_BALLOON_REPEAT;
        let d4 = ocr_drop_balloon_step(t4, d2.next_last_shown, true, d2.next_was_failing);
        assert!(d4.show);
        assert!(d4.next_was_failing);
        assert_eq!(d4.next_last_shown, Some(t4));

        let t5 = t4 + Duration::from_secs(30);
        let d5 = ocr_drop_balloon_step(t5, d4.next_last_shown, false, d4.next_was_failing);
        assert!(!d5.show);
        assert!(!d5.next_was_failing);
        assert_eq!(d5.next_last_shown, None);

        let t6 = t5 + Duration::from_secs(30);
        let d6 = ocr_drop_balloon_step(t6, d5.next_last_shown, true, d5.next_was_failing);
        assert!(d6.show);
        assert!(d6.next_was_failing);
        assert_eq!(d6.next_last_shown, Some(t6));
    }

    #[test]
    fn task_view_does_not_silence_its_own_alert() {
        let _why = br_testwhy::why!("hand check r2 replay-box: Task View open for 57 s with an excluded window gave no alert, because the full-screen Task View counts as a full-screen program and its pause switched the alert off; only other pauses may do that");
        use crate::scheduling::fullscreen::is_fullscreen;
        assert!(is_fullscreen("XamlExplorerHostIslandWindow", 0x9000_0000, true), "why the pause is set");
        let p = PauseController::new();
        assert!(surface_alert_wanted(true, &p, true));
        assert!(!surface_alert_wanted(true, &p, false));
        assert!(!surface_alert_wanted(false, &p, true));
        p.set("fullscreen", None);
        assert!(surface_alert_wanted(true, &p, true), "Task View is open");
        p.set("user", None);
        assert!(!surface_alert_wanted(true, &p, true), "paused by the user");
    }

    #[test]
    fn balloon_quiet_state_matches_fullscreen_and_dnd_states() {
        let _why = br_testwhy::why!("D5 fix: quiet-in-full-screen holds only for Busy, FullscreenD3D, and Presentation, not QuietTime");
        assert!(is_balloon_quiet_state(UserNotificationState::Busy));
        assert!(is_balloon_quiet_state(UserNotificationState::FullscreenD3D));
        assert!(is_balloon_quiet_state(UserNotificationState::Presentation));
        assert!(!is_balloon_quiet_state(UserNotificationState::QuietTime));
        assert!(!is_balloon_quiet_state(UserNotificationState::AcceptsNotifications));
        assert!(!is_balloon_quiet_state(UserNotificationState::NotPresent));
        assert!(!is_balloon_quiet_state(UserNotificationState::Unknown));
        assert!(!is_balloon_quiet_state(UserNotificationState::App));
    }
}

#[cfg(test)]
mod gate_lock_tests {
    use super::*;

    #[test]
    fn a_history_of_a_newer_version_stops_capture_until_everything_is_deleted() {
        let _why = br_testwhy::why!("D-53 e: an app with a lower index version than its history has to stop capture and indexing with its own state, keep lock and panic working, and start again after Delete everything");
        let home = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("history-newer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let settings = r#"{"security":{"keyProtection":"dpapi","requireUnlock":false},"capture":{"consented":true}}"#;
        std::fs::write(br_contracts::DataPaths::settings_file(&home), settings).unwrap();
        let options = || br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() };
        let first = CoreHost::create_with_hello_probe(options(), false);
        first.open_store(&CancelToken::none()).unwrap();
        first.store().unwrap().set_meta(br_core::store::index_version::INDEX_VERSION_KEY, Some(&(br_contracts::embedding_models::INDEX_VERSION + 1).to_string())).unwrap();
        first.shutdown();
        drop(first);
        let db = br_contracts::DataPaths::store_db(&home);
        let before = std::fs::read(&db).unwrap();

        let core = CoreHost::create_with_hello_probe(options(), false);
        let host = AgentHost::new(core.clone(), AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false });
        host.open_store_loop();
        let st = host.get_status();
        assert_eq!((true, false, Some(PAUSE_HISTORY_NEWER)), (st.paused, st.capturing, st.pause_reason.as_deref()));
        assert!(AgentHost::embedding_paused(&host.pause) && host.pause.keyframes_paused() && host.store().is_none());
        assert!(host.status_line().contains("newer version"));
        AgentControl::resume(&*host, "user");
        assert!(host.pause.has(PAUSE_HISTORY_NEWER), "Resume does not end it");
        AgentControl::lock(&*host);
        host.panic_lock();
        host.status_tick();
        assert_eq!(before, std::fs::read(&db).unwrap());
        assert!(host.pause.has(PAUSE_HISTORY_NEWER) && host.store().is_none());

        core.purge_all(&CancelToken::none());
        host.status_tick();
        assert!(!host.pause.has(PAUSE_HISTORY_NEWER) && host.store().is_some());
        host.shutdown();
        core.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_history_whose_version_cannot_be_read_names_the_damage() {
        let _why = br_testwhy::why!("review of U2, 2: a history with neither a number nor a label that can be read told people to update, which never helps; it says that it is damaged and names a backup");
        let home = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("history-damaged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let settings = r#"{"security":{"keyProtection":"dpapi","requireUnlock":false},"capture":{"consented":true}}"#;
        std::fs::write(br_contracts::DataPaths::settings_file(&home), settings).unwrap();
        let options = || br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() };
        let first = CoreHost::create_with_hello_probe(options(), false);
        first.open_store(&CancelToken::none()).unwrap();
        let space = format!("{}\nindex-x\n768", br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0);
        first.store().unwrap().set_meta("space", Some(&space)).unwrap();
        first.shutdown();
        drop(first);

        let core = CoreHost::create_with_hello_probe(options(), false);
        let host = AgentHost::new(core.clone(), AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false });
        host.open_store_loop();
        let st = host.get_status();
        assert_eq!((Some(PAUSE_HISTORY_NEWER), Some(br_contracts::HISTORY_UNREADABLE)), (st.pause_reason.as_deref(), st.pause_detail.as_deref()));
        assert!(host.status_line().contains("Restore a backup"));
        host.shutdown();
        core.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn rules_are_held_as_soon_as_betterrecall_locks() {
        let _why = br_testwhy::why!("s21 D17: Recall Gate learned of a lock or panic on the next status tick, so rules could still start for up to a second after it; lock and panic tell it at once");
        let home = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("gate-lock-now-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let settings = r#"{"security":{"keyProtection":"dpapi","requireUnlock":false},"gate":{"enabled":true}}"#;
        std::fs::write(br_contracts::DataPaths::settings_file(&home), settings).unwrap();
        let options = br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() };
        let core = CoreHost::create_with_hello_probe(options, false);
        core.open_store(&CancelToken::none()).unwrap();
        let host = AgentHost::new(core.clone(), AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false });
        host.gate_init();
        host.gate_start();
        let rt = host.gate_rt().unwrap();
        let toml = "version = 1\n[[rule]]\nname = \"a\"\noutside = true\nmax_running = 8\ntrigger = { manual = true }\nstep = []\n".to_string();
        rt.call(br_core::GateCall::Set { toml, base: None, presence_ok: true }, true).unwrap();
        let run = || {
            let source = br_core::GateSource::Outside;
            rt.call(br_core::GateCall::Run { rule: "a".to_string(), dry: false, source, payload: None, caller: None }, true).unwrap()
        };
        for lock in [|h: &AgentHost| AgentControl::lock(h), |h: &AgentHost| h.panic_lock()] {
            host.open_read_gate();
            host.gate_lock_now();
            assert!(run().contains("runId"));
            lock(&host);
            assert_eq!(run(), r#"{"held":true}"#);
        }
        rt.stop();
        host.shutdown();
        core.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[cfg(test)]
mod notify_gate_tests {
    #[test]
    fn every_windows_notification_goes_through_the_gate() {
        let _why = br_testwhy::why!("s23 verified 2026-12-21: MessageWindow::notify_raw is called only from AgentHost::show_balloon, so every sender passes notifications.muted and quietFullscreen with a Notification id");
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![src];
        let mut calls = Vec::new();
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    let n = text.matches(".notify_raw(").count();
                    if n > 0 {
                        calls.push((p.file_name().unwrap().to_string_lossy().to_string(), n));
                    }
                }
            }
        }
        assert_eq!(vec![("agent_host.rs".to_string(), 2)], calls, "notify_raw must only be called from show_balloon");
    }
}

#[cfg(test)]
mod audio_switch_off_tests {
    use super::*;

    fn finished_with_speech(name: &str) -> Arc<TranscriptSource> {
        let src = TranscriptSource::new_detached(
            name,
            Arc::new(Settings::default),
            Arc::new(|| false),
            Arc::new(crate::guardrails::AudioVerdict::allowed),
            None,
        );
        src.enqueue_segment_for_test(crate::audio::SpeechSegment {
            samples: vec![0.25f32; 16_000],
            start_qpc_100ns: 7,
            duration_ms: 1000,
            app: String::new(),
        });
        src.finish();
        src
    }

    #[test]
    fn switching_a_source_off_wipes_speech_left_from_a_pause() {
        let _why = br_testwhy::why!("PRIVACY / K4 review: a pause moves open sources to the finishing list, and switching the microphone or system audio off then left their queued speech to be transcribed and stored; take_unwanted hands those sources to stop() too");
        let (system, mic) = (finished_with_speech("system"), finished_with_speech("mic"));
        let mut st = AudioSourcesState {
            system_audio: None,
            mic_audio: None,
            system_retry: RetryBackoff::new(1000, 60_000),
            mic_retry: RetryBackoff::new(1000, 60_000),
            system_no_device: false,
            mic_no_device: false,
            device_list_note_logged: false,
            finishing: vec![system.clone(), mic.clone()],
        };
        assert!(st.take_unwanted(true, true).is_empty());
        for s in st.take_unwanted(true, false) {
            s.stop();
        }
        let wait = Duration::from_millis(1);
        assert!(mic.recv_timeout(wait).is_err(), "microphone speech is wiped");
        assert_eq!(1, st.finishing.len());
        assert!(matches!(system.recv_timeout(wait), Ok(Some(_))), "system speech stays");
        assert_eq!(1, st.take_unwanted(false, true).len());
        assert!(st.finishing.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_store_open_steps_run_once_per_opened_store_a14() {
        let _why = br_testwhy::why!("0.8.0 A14 review: the recovery code, the open loop and the status check could each run the store-open steps for the same store; they run once per store instance and again for the new store after purge all");
        let mut done = Weak::new();
        let first = Arc::new(1);
        assert!(first_time_for(&mut done, &first));
        assert!(!first_time_for(&mut done, &first));
        drop(first);
        let reopened = Arc::new(1);
        assert!(first_time_for(&mut done, &reopened));
        assert!(!first_time_for(&mut done, &reopened));
    }
}

#[cfg(test)]
mod tray_text_tests {
    use super::*;

    #[test]
    fn a_replay_that_was_not_saved_names_the_reason_ui_6() {
        let _why = br_testwhy::why!("UI-6 (6d7c8c39): the save-replay shortcut said only 'Replay could not be saved.' when the agent knew the reason; the text of an InvalidOperation error is shown");
        let known = AgentError::InvalidOperation("Replay is not running.".to_string());
        assert_eq!("Replay is not running.", replay_failed_note(&known));
        assert_eq!("Replay could not be saved.", replay_failed_note(&AgentError::Other("os error 5".to_string())));
    }

    #[test]
    fn a_long_caller_path_keeps_the_warning_in_the_notification() {
        let _why = br_testwhy::why!("S21-B16: Windows cuts a notification at 255 characters, so a long program path cut off the warning that a script host should only be allowed once; the path is shortened in the middle instead");
        let extra = "This is a script host: allowing it trusts any program on your account that can start this script, so prefer Allow once.";
        let long = format!("C:\\{}\\python.exe running {}\\tool.py", "a".repeat(200), "\u{1F600}".repeat(90));
        let text = caller_prompt_text(Lang::of("en"), &long, extra);
        assert!(text.encode_utf16().count() <= 255);
        assert!(text.starts_with("C:\\aaa") && text.contains("tool.py was refused."));
        assert!(text.ends_with("Allow once is the better choice."));
        assert_eq!(
            "C:\\x.exe was refused. Open BetterRecall to decide if you want to allow it.",
            caller_prompt_text(Lang::of("en"), "C:\\x.exe", "")
        );
    }

    #[test]
    fn screens_are_read_again_when_another_engine_reads_text() {
        let _why = br_testwhy::why!("B20-N4: after ocr.engine or inference.laptopMode changed (P3: or ocr.device or ocr.languages, which decide in laptop mode whether Windows OCR reads), screens checked by the other engine still counted as checked, so what Windows OCR had missed stayed readable in replays; all screens are read again");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("b20-n4-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let pipe = KeyframePipeline::new(
            Arc::new(|| None),
            Arc::new(Settings::default),
            Arc::new(|_| {}),
            None,
            None,
            None,
        );
        pipe.track_monitors(&[0]);
        *host.keyframes.lock().unwrap() = Some(pipe.clone());
        let mut s = Settings::default();
        let changes: [fn(&mut Settings); 6] = [
            |s| s.ocr.engine = "windows".to_string(),
            |s| s.ocr.engine = "onnx".to_string(),
            |s| s.inference.laptop_mode = "npuElseWindowsOcr".to_string(),
            |s| s.ocr.device = "cpu".to_string(),
            |s| s.ocr.languages = "ja".to_string(),
            |s| s.inference.laptop_mode = "npuElseCpu".to_string(),
        ];
        host.on_settings_changed(s.clone());
        for change in changes {
            assert!(pipe.mark_checked_for_test(0));
            host.on_settings_changed(s.clone());
            assert!(!pipe.monitor_unchecked(0), "no change, no new read");
            change(&mut s);
            host.on_settings_changed(s.clone());
            assert!(pipe.monitor_unchecked(0));
        }
        pipe.stop();
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn samples_from_before_a_redaction_was_turned_on_are_left_out() {
        let _why = br_testwhy::why!("B20-N5: after a redaction was turned on, a replay saved later put search frames from the unprotected seconds into the history; turning one on clears the samples taken before");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("b20-n5-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let mut s = Settings::default();
        s.ocr.enabled = true;
        s.privacy.redact_cards = true;
        s.privacy.redact_emails = false;
        host.on_settings_changed(s.clone());
        host.sampler.push_for_test(crate::replay::Sample {
            ts: Utc::now(),
            monitor: 0,
            app: "app".to_string(),
            title: String::new(),
            site: String::new(),
            width: 64,
            height: 32,
            bytes: vec![1, 2, 3],
            mime: "image/webp".to_string(),
            grabbed: None,
            masks_age_ms: Some(0),
        });
        host.on_settings_changed(s.clone());
        assert_eq!(1, host.sampler.count());
        s.privacy.redact_emails = true;
        host.on_settings_changed(s);
        assert_eq!(0, host.sampler.count());
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    fn h264(key: bool, picture: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        if key {
            v.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x64, 0x01, 0x28, 0x11, 0, 0, 0, 1, 0x68, 0x11, 0x12]);
        }
        v.extend_from_slice(&[0, 0, 0, 1, if key { 0x65 } else { 0x41 }]);
        v.extend_from_slice(picture);
        v
    }

    fn holds(data: &[u8], what: &[u8]) -> bool {
        data.windows(what.len()).any(|w| w == what)
    }

    #[test]
    fn older_video_is_black_after_a_redaction_was_turned_on() {
        let _why = br_testwhy::why!("D-15 (P4): video recorded before a redaction was turned on stayed readable in every replay saved later, also in one that was being saved; the older video turns black, a running save starts again, and other changes leave the video alone");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("d15-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let mut s = Settings::default();
        s.ocr.enabled = true;
        s.privacy.redact_cards = true;
        s.privacy.redact_emails = false;
        s.privacy.redact_phones = false;
        s.replay.enabled = true;
        s.replay.seconds = 30;
        s.replay.encrypt_exports = false;
        core.settings().replace(s.clone()).unwrap();
        let host = AgentHost::new(
            core.clone(),
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let store = core.settings().clone();
        let guard = GuardrailService::new(
            move || store.current(),
            || false,
            Vec::new,
            &home,
        );
        let store = core.settings().clone();
        let capture = CaptureService::new(
            Arc::new(move || store.current()),
            Arc::new(|| true),
            Arc::new(|| true),
            guard,
            None,
            None,
            false,
        );
        let eng = crate::replay::ReplayEngine::new(
            Arc::new(crate::capture::GpuDeviceCache::new()),
            Arc::new(Vec::new),
            Arc::new(Vec::new),
        );
        let stream = Arc::new(
            crate::replay::VideoStream::new("0", 1 << 20, Duration::from_secs(30), false).unwrap(),
        );
        let now = crate::capture::OutputCapture::qpc_100ns(crate::native::qpc());
        let session = stream.begin_session(crate::replay::VideoCodec::H264, 640, 480, 10);
        let start = now - 100_000_000;
        stream.expect_black(start - 1_000_000);
        stream.on_packet(session, &h264(true, b"BLACK-PICTURE"), start - 1_000_000, true);
        for i in 0..100i64 {
            stream.on_packet(
                session,
                &h264(i % 10 == 0, b"SECRET-PICTURE"),
                start + i * 1_000_000,
                i % 10 == 0,
            );
        }
        eng.insert_stream_for_test(stream.clone(), true);
        capture.attach_engine_for_test(eng);
        host.set_capture_for_test(capture.clone());

        let clip = |host: &AgentHost| {
            let c = host.save_replay(&CancelToken::none()).unwrap();
            (c.duration_ms, std::fs::read(&c.path).unwrap())
        };
        let (long, before) = clip(&host);
        assert!(holds(&before, b"SECRET-PICTURE") && !holds(&before, b"BLACK-PICTURE"));

        s.ui.theme = "dark".to_string();
        host.on_settings_changed(s.clone());
        s.privacy.redact_cards = false;
        host.on_settings_changed(s.clone());
        assert_eq!(100, stream.ring().count(), "turning one off or another setting changes nothing");

        s.ocr.enabled = false;
        s.privacy.redact_passwords = false;
        let mut with_passwords = s.clone();
        with_passwords.privacy.redact_passwords = true;
        assert!(AgentHost::replay_got_stricter(&s, &with_passwords), "password fields need no text recognition");
        assert!(!AgentHost::replay_got_stricter(&with_passwords, &s));
        s.ocr.enabled = true;
        s.privacy.redact_passwords = true;

        s.privacy.redact_emails = true;
        core.settings().replace(s.clone()).unwrap();
        let saving = {
            let host = host.clone();
            thread::spawn(move || {
                let c = host.save_replay(&CancelToken::none()).unwrap();
                (c.duration_ms, std::fs::read(&c.path).unwrap())
            })
        };
        thread::sleep(Duration::from_millis(300));
        assert!(!saving.is_finished(), "no clip between the saved setting and the black video");
        host.on_settings_changed(s.clone());
        let (ms, black) = saving.join().unwrap();
        assert!(!holds(&black, b"SECRET-PICTURE") && holds(&black, b"BLACK-PICTURE"));
        assert_eq!(long, ms, "the clip keeps its length");

        let runs = std::cell::Cell::new(0);
        s.privacy.redact_phones = true;
        core.settings().replace(s.clone()).unwrap();
        host.settings_snapshot.lock().unwrap().privacy.redact_phones = true;
        let (_, id, path, _, _) = host
            .write_replay_clip(
                |out| {
                    runs.set(runs.get() + 1);
                    if runs.get() == 1 {
                        host.settings_snapshot.lock().unwrap().privacy.redact_phones = false;
                        host.on_settings_changed(s.clone());
                        out.write_all(b"SECRET-PICTURE").map_err(|e| e.to_string())?;
                    }
                    out.write_all(b"new").map_err(|e| e.to_string())?;
                    Ok(1)
                },
                &CancelToken::none(),
            )
            .unwrap();
        assert_eq!(2, runs.get(), "a save that runs during the change starts again");
        assert_eq!(b"new".to_vec(), std::fs::read(&path).unwrap());
        assert_eq!(1, host.list_replays().iter().filter(|c| c.id == id).count());
        assert_eq!(3, host.list_replays().len());
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_status_says_when_the_drive_is_nearly_full() {
        let _why = br_testwhy::why!("Optiplex full drive 2026-12-24: with the free space check off a full drive dropped captures while Home said Capturing; the pause below 100 MB has its own detail in the status and its own tray text, and a change from one storage reason to the other is sent to the window (review)");
        struct NoStore;
        impl StorageStore for NoStore {
            fn get_storage_use(&self) -> br_contracts::StorageUse {
                br_contracts::StorageUse { file_bytes: 0, free_bytes: 0 }
            }
            fn delete_for_space(&self, _batch: i32) -> i32 {
                0
            }
        }
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("floor-status-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        host.pause.clear("consent");
        host.pause.set("storage", None);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let told = heard.clone();
        let _listener = host.on_status_changed(Arc::new(move |s: &AgentStatus| told.lock().unwrap().push(s.pause_detail.clone())));
        for (min_free_gb, overwrite, detail, line) in [
            (0, true, Some("drive-nearly-full"), "Paused: drive nearly full"),
            (1, true, Some("drive-nearly-full-overwrite"), "Paused: drive nearly full"),
            (1, false, None, "Paused: storage limit"),
        ] {
            let mut s = Settings::default();
            s.storage.min_free_gb = min_free_gb;
            s.storage.overwrite = overwrite;
            let guard = Arc::new(StorageGuard::new(|| Some(Arc::new(NoStore) as Arc<dyn StorageStore>), move || s.clone(), || Some(0)));
            assert!(guard.check().pause);
            *host.storage.lock().unwrap() = Some(guard);
            assert_eq!(detail, host.get_status().pause_detail.as_deref());
            assert_eq!(line, host.status_line());
            host.raise_status(false);
            assert_eq!(Some(&detail.map(str::to_string)), heard.lock().unwrap().last(), "the window hears of the new reason");
        }
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ignore_of_readable_names_ends_when_hiding_is_switched_on_again_d36() {
        let _why = br_testwhy::why!("D-36 (0.8.0) verified 2026-12-25: Ignore on the banner about readable names stays over ticks and other settings, and ends when hiding names or addresses is switched on again; other hidden notices stay hidden");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("names-ignore-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(core, AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false });
        let set = |patch: serde_json::Value| {
            assert_eq!(None, host.core.settings().try_update(&patch));
            host.on_settings_changed(host.core.settings().current());
            host.names_ignore_tick();
            host.core.settings().current().ui.notices_hidden
        };
        assert_eq!("a,namesReadable", set(serde_json::json!({"ui": {"noticesHidden": "a,namesReadable"}})));
        assert_eq!("a,namesReadable", set(serde_json::json!({"privacy": {"redactNames": false}})));
        assert_eq!("a", set(serde_json::json!({"privacy": {"redactNames": true}})));
        drop(host);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_panic_after_an_unlock_locks_and_deletes_nothing_m9() {
        let _why = br_testwhy::why!("M9 review: Panic, unlock and Panic again within 10 seconds deleted the last minutes, did not lock and let capture go on while the notification said Locked; an unlock ends the first press, and the press that deletes locks first");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("panic-unlock-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        assert_eq!(None, core.settings().try_update(&serde_json::json!({"privacy": {"panicPurgeMinutes": 5}})));
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let owed = || host.owed_purges.lock().unwrap().len();
        let locked = || host.gate.is_user_locked() && host.pause.has("panic");
        AgentControl::panic(&*host);
        AgentControl::open_read_gate(&*host);
        assert!(!locked());
        AgentControl::panic(&*host);
        assert!(locked() && owed() == 0, "a first press again");
        host.gate.release_user_lock();
        host.pause.clear("panic");
        AgentControl::panic(&*host);
        assert!(locked() && owed() == 1, "the press that deletes locks too");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_panic_during_a_delete_still_locks_m9() {
        let _why = br_testwhy::why!("M9 review: a Panic press while the delete of an earlier one was running did nothing, so after an unlock BetterRecall stayed open; it locks and starts no second delete");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("panic-during-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        assert_eq!(None, core.settings().try_update(&serde_json::json!({"privacy": {"panicPurgeMinutes": 5}})));
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        {
            let mut p = host.panic_presses.lock().unwrap();
            p.press(Instant::now(), 5);
            assert_eq!(PressAction::Purge, p.press(Instant::now(), 5));
        }
        AgentControl::open_read_gate(&*host);
        AgentControl::panic(&*host);
        assert!(host.gate.is_user_locked() && host.pause.has("panic"));
        assert_eq!(0, host.owed_purges.lock().unwrap().len(), "no second delete");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_panic_while_an_unlock_ends_keeps_its_pause_s24_a1() {
        let _why = br_testwhy::why!("sweep 24 A1: Panic pressed just as an unlock finished locked BetterRecall, but the unlock then cleared the pause of the panic key and recording went on; an unlock ends only a panic from before it");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("panic-unlock-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let before = host.gate.locks();
        assert!(host.gate.open_since(before, 5, ui_relock(&host.settings())));
        host.panic_lock();
        host.end_panic(before);
        assert!(host.gate.is_user_locked() && host.pause.has("panic"));
        host.end_panic(host.gate.locks());
        assert!(!host.pause.has("panic"), "a later unlock ends it");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_recall_gate_note_is_kept_until_it_was_shown_b11() {
        let _why = br_testwhy::why!("B11 rest: the one-time note that Recall Gate stays on was lost when BetterRecall stopped before it, or when a full-screen app held it; it is due, also at the next start, until it was handed to Windows");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("gate-note-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        assert_eq!(None, core.settings().try_update(&serde_json::json!({"gate": {"enabled": true}, "notifications": {"quietFullscreen": true}})));
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let notice = DataPaths::gate_stays_on_notice(&home);
        std::fs::write(&notice, b"").unwrap();
        host.gate_stays_on_due.store(true, Ordering::Release);
        let shown = std::cell::Cell::new(0);
        let show = |ok: bool| {
            let shown = &shown;
            move |_: &str, _: &str| {
                shown.set(shown.get() + 1);
                ok
            }
        };
        host.flush_gate_stays_on(&|| true, &show(true));
        assert!(notice.exists() && shown.get() == 0, "a full-screen app is open");
        host.flush_gate_stays_on(&|| false, &show(false));
        assert!(notice.exists() && shown.get() == 1, "no tray icon yet");
        host.flush_gate_stays_on(&|| false, &show(true));
        assert!(!notice.exists() && shown.get() == 2);
        host.flush_gate_stays_on(&|| false, &show(true));
        assert_eq!(2, shown.get(), "once");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn network_folders_are_reported_h1() {
        let _why = br_testwhy::why!("H1: rules and unencrypted replays could be saved to a network folder while the no-network guarantee read On; the agent names the setting that does it");
        let mut s = Settings::default();
        s.replay.enabled = true;
        s.gate.write_folders = vec![r"C:\Out".to_string(), r"\\server\share".to_string()];
        assert_eq!(None, network_folder_key(&s), "Recall Gate is off");
        s.gate.enabled = true;
        assert_eq!(Some("gate.writeFolders"), network_folder_key(&s));
        s.gate.write_folders.pop();
        s.replay.export_dir = r"\\server\share".to_string();
        s.replay.encrypt_exports = true;
        assert_eq!(None, network_folder_key(&s), "encrypted replays do not use this folder");
        s.replay.encrypt_exports = false;
        assert_eq!(Some("replay.exportDir"), network_folder_key(&s));
    }

    #[test]
    fn panic_from_the_tray_or_danger_zone_deletes_only_on_the_second_press_m9() {
        let _why = br_testwhy::why!("M9: one click on Panic in the tray or Danger zone deleted the last minutes at once, the key needs two presses; every way now shares the presses of the key, and the first one still locks at once");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("panic-two-steps-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        assert_eq!(None, core.settings().try_update(&serde_json::json!({"privacy": {"panicPurgeMinutes": 5}})));
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let owed = || host.owed_purges.lock().unwrap().len();
        assert_eq!("Panic: lock and pause", host.tray_panic_text());
        AgentControl::panic(&*host);
        assert!(host.gate.is_user_locked() && host.pause.has("panic"));
        assert_eq!(0, owed(), "nothing is deleted yet");
        assert_eq!("Panic: delete the last 5 min", host.tray_panic_text());
        AgentControl::panic(&*host);
        assert_eq!(1, owed(), "the delete waits for the store, which is closed here");
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn screenshots_wait_for_the_first_look_for_password_fields() {
        let _why = br_testwhy::why!("D-15 follow-up: a screenshot asked for just before or after password redaction was turned on did not know where the password fields are and was stored readable; screenshots under way are dropped and new ones wait for a scan that began after the change");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("d15-pw-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        let guard = GuardrailService::new(Settings::default, || false, Vec::new, &home);
        let front = crate::guardrails::WindowInspector::foreground_root();
        guard.set_snapshot_for_test(crate::guardrails::GuardSnapshot {
            taken_at_ms: tick_count64() + 60_000,
            foreground: crate::guardrails::WindowInspector::describe(front),
            decision: crate::guardrails::GuardDecision::ALLOWED,
            is_closed_sentinel: false,
            ..crate::guardrails::GuardSnapshot::closed()
        });
        *host.guard.lock().unwrap() = Some(guard.clone());
        let capture = CaptureService::new(
            Arc::new(Settings::default),
            Arc::new(|| true),
            Arc::new(|| true),
            guard.clone(),
            None,
            None,
            false,
        );
        let output = Arc::new(crate::capture::OutputCapture::new(
            crate::capture::OutputInfo {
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
            capture.devices().clone(),
            Arc::new(|_| {}),
        ));
        capture.set_outputs_for_test(vec![output.clone()], false);
        host.set_capture_for_test(capture);
        let moved = || {
            guard.unscanned_foreground(&guard.current(2000)).is_some()
        };
        let mut s = Settings::default();
        s.ocr.enabled = true;
        s.privacy.redact_passwords = false;
        s.privacy.redact_emails = false;
        host.on_settings_changed(s.clone());
        let ask = || output.set_pending_keyframe(Some(crate::capture::KeyframeRequest {
            ts: Utc::now(),
            app: String::new(),
            exe_path: String::new(),
            title: String::new(),
            context: String::new(),
            force: false,
            max_width: 640,
            dirty_min_percent: 0.0,
            site: String::new(),
            keyframe: true,
            replay_sample: false,
            trigger: false,
            secrets: None,
            bounds: crate::native::Rect::new(0, 0, 1920, 1080),
            mask_only: false,
            bench: false,
            foreground: true,
        }));
        ask();
        s.privacy.redact_emails = true;
        host.on_settings_changed(s.clone());
        assert!(output.pending_keyframe().is_some(), "another redaction does not need a look for password fields");
        assert!(front == 0 || !moved());
        s.privacy.redact_passwords = true;
        host.on_settings_changed(s.clone());
        assert!(output.pending_keyframe().is_none());
        assert!(front == 0 || moved(), "no new screenshot, and the front window is black in the replay");
        ask();
        s.ui.theme = "dark".to_string();
        host.on_settings_changed(s.clone());
        s.privacy.redact_passwords = false;
        host.on_settings_changed(s);
        assert!(output.pending_keyframe().is_some());
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn settings_restored_during_a_change_are_seen_as_stricter() {
        let _why = br_testwhy::why!("D-15 B2: when Developer Mode went off, the restored privacy settings were written over the last known ones before their own notification came, so it saw no change and neither blacked out the older video nor cleared the samples nor read the screens again");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("d15-b2-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(DataPaths::settings_file(&home), r#"{"security":{"keyProtection":"dpapi"}}"#).unwrap();
        let open = || {
            let core = CoreHost::create_with_hello_probe(
                br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
                false,
            );
            core.open_store(&CancelToken::none()).unwrap();
            core
        };
        let core = open();
        let mut s = core.settings().current();
        s.ocr.enabled = true;
        s.privacy.redact_emails = true;
        core.settings().replace(s.clone()).unwrap();
        br_core::SettingsGuard::check_and_reconcile(&home, core.keys(), core.settings(), core.store().as_deref());
        core.shutdown();
        drop(core);
        s.privacy.redact_emails = false;
        std::fs::write(DataPaths::settings_file(&home), serde_json::to_string(&s).unwrap()).unwrap();
        let core = open();
        let host = AgentHost::new(
            core.clone(),
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        assert!(!host.settings().privacy.redact_emails);

        let pipe = KeyframePipeline::new(
            Arc::new(|| None),
            Arc::new(Settings::default),
            Arc::new(|_| {}),
            None,
            None,
            None,
        );
        pipe.track_monitors(&[0]);
        *host.keyframes.lock().unwrap() = Some(pipe.clone());
        let me = Arc::downgrade(&host);
        let listener = core.settings().on_changed_guarded(move |next| {
            if let Some(h) = me.upgrade() {
                h.on_settings_changed(next.clone());
            }
        });
        *host.settings_guard.lock().unwrap() = Some(listener);
        host.reapply_settings();
        assert_eq!(0, host.replay_blackouts.load(Ordering::SeqCst));
        assert!(pipe.hidden_monitors().is_empty());

        host.dev_mode_active.store(true, Ordering::Release);
        host.reapply_settings();
        assert!(core.settings().current().privacy.redact_emails, "control: the guard restored it");
        assert!(host.settings().privacy.redact_emails);
        assert_eq!(1, host.replay_blackouts.load(Ordering::SeqCst));
        assert_eq!(vec![0], pipe.hidden_monitors());
        pipe.stop();
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }

    struct NoModel;

    impl crate::capture::keyframe_pipeline::KeyframeReader for NoModel {
        fn read(&self, _: &[u8], _: i32, _: i32, _: i32, _: bool, _: &CancelToken) -> Result<br_contracts::OcrResult, crate::worker::WorkerError> {
            Err(crate::worker::WorkerError::Reply("Model not installed: ocr.".to_string()))
        }
    }

    #[test]
    fn screens_still_to_be_read_for_a_new_redaction_stay_black_after_a_restart() {
        let _why = br_testwhy::why!("D-15 follow-up: when the agent restarted before the screens were read for a redaction that was just turned on, only the front window was black in the replay; holds.json keeps one flag until the last screen was read, and drops it when nothing can or needs to be read");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("d15-wait-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(DataPaths::settings_file(&home), r#"{"security":{"keyProtection":"dpapi"}}"#).unwrap();
        let file = DataPaths::holds_file(&home);
        let start = || {
            let core = CoreHost::create_with_hello_probe(
                br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
                false,
            );
            core.open_store(&CancelToken::none()).unwrap();
            let host = AgentHost::new(
                core.clone(),
                AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
            );
            let (st, me) = (core.clone(), Arc::downgrade(&host));
            let pipe = KeyframePipeline::new(
                Arc::new(move || st.store().map(|s| s as Arc<dyn KeyframeStore>)),
                Arc::new(move || me.upgrade().map(|h| h.settings()).unwrap_or_default()),
                Arc::new(|_| {}),
                Some(Arc::new(NoModel)),
                Some(host.redactions.clone()),
                None,
            );
            host.hide_unread_screens(&pipe);
            pipe.track_monitors(&[0, 1]);
            *host.keyframes.lock().unwrap() = Some(pipe.clone());
            (core, host, pipe)
        };
        let stop = |(core, host, pipe): (Arc<CoreHost>, Arc<AgentHost>, Arc<KeyframePipeline>)| {
            pipe.stop();
            host.shutdown();
            core.shutdown();
        };
        let change = |host: &Arc<AgentHost>, core: &Arc<CoreHost>, f: &dyn Fn(&mut Settings)| {
            let mut s = core.settings().current();
            f(&mut s);
            core.settings().replace(s.clone()).unwrap();
            host.on_settings_changed(s);
        };

        let a = start();
        a.1.sync_screens_unread();
        assert!(a.2.hidden_monitors().is_empty() && !file.exists(), "nothing is black without a reason");
        change(&a.1, &a.0, &|s| {
            s.ocr.enabled = true;
            s.privacy.redact_emails = true;
        });
        assert_eq!(2, a.2.hidden_monitors().len());
        assert!(file.exists(), "kept at once, not with the next status check");
        stop(a);

        let b = start();
        assert_eq!(2, b.2.hidden_monitors().len(), "black again after the restart");
        assert!(!b.1.held_by_user());
        assert!(b.2.mark_checked_for_test(0));
        b.1.sync_screens_unread();
        assert!(file.exists(), "one screen is still to be read");
        assert!(b.2.mark_checked_for_test(1));
        b.1.sync_screens_unread();
        assert!(!file.exists());
        stop(b);

        let c = start();
        assert!(c.2.hidden_monitors().is_empty());
        change(&c.1, &c.0, &|s| s.privacy.redact_names = true);
        assert!(file.exists());
        change(&c.1, &c.0, &|s| s.ocr.enabled = false);
        stop(c);
        let d = start();
        assert!(d.2.hidden_monitors().is_empty(), "no redaction needs a read any more");
        d.1.sync_screens_unread();
        assert!(!file.exists());

        change(&d.1, &d.0, &|s| s.ocr.enabled = true);
        assert!(file.exists());
        change(&d.1, &d.0, &|s| s.privacy.require_text_recognition = false);
        stop(d);
        let e = start();
        assert_eq!(2, e.2.hidden_monitors().len(), "until it is known that there is no model");
        let req = crate::capture::output_capture::KeyframeRequest {
            ts: Utc::now(),
            app: "app".to_string(),
            exe_path: String::new(),
            title: String::new(),
            context: String::new(),
            force: true,
            max_width: 64,
            dirty_min_percent: 0.0,
            site: String::new(),
            keyframe: true,
            replay_sample: false,
            trigger: false,
            secrets: None,
            bounds: crate::native::Rect::new(0, 0, 64, 64),
            mask_only: false,
            bench: false,
            foreground: false,
        };
        e.2.post(crate::capture::output_capture::KeyframeGrab::alloc(0, req, 64, 64, 0));
        let end = Instant::now() + Duration::from_secs(20);
        while !e.2.hidden_monitors().is_empty() {
            assert!(Instant::now() < end, "black for good without a model");
            thread::sleep(Duration::from_millis(5));
        }
        e.1.sync_screens_unread();
        assert!(!file.exists());
        stop(e);

        let f = start();
        std::fs::create_dir_all(&file).unwrap();
        change(&f.1, &f.0, &|s| s.privacy.require_text_recognition = true);
        assert!(file.is_dir());
        assert_eq!(2, f.2.hidden_monitors().len(), "a flag that cannot be written stops nothing");
        assert!(!f.1.held_by_user());
        stop(f);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_tray_line_names_what_runs_without_asking_and_until_when() {
        let _why = br_testwhy::why!("0.8.0 bypass section 6: the tray shows the latest end of all switches, with the date when it is another day, and never a time while one of them has no end");
        let now = Local::now();
        let at = now.date_naive().and_hms_opt(12, 0, 0).unwrap().and_local_timezone(Local).unwrap();
        let on = |name: &str, until: Option<DateTime<Local>>| (name.to_string(), until.map(|u| u.with_timezone(&Utc)));
        assert_eq!(None, bypass_line(&[], at));
        let soon = at + ChronoDuration::minutes(5);
        let two = [on("Other programs", Some(soon)), on("Claude", Some(soon + ChronoDuration::minutes(5)))];
        assert_eq!(Some("Without asking until 12:10 (Other programs, Claude)".to_string()), bypass_line(&two, at));
        let next = at + ChronoDuration::days(1);
        let day = next.format("%Y-%m-%d 12:00");
        assert_eq!(Some(format!("Without asking until {day}")), bypass_until(&[on("x", Some(next))], at));
        let open = [on("x", Some(soon)), on("y", None)];
        assert_eq!(Some("Without asking: Until I turn it off".to_string()), bypass_until(&open, at));
    }

    #[test]
    fn the_press_again_hint_stays_in_the_tray_tip() {
        let _why = br_testwhy::why!("S21-B15: the status tick replaced the tray tip 'Press the key again to delete' within a second of the first panic press; it leaves the tip alone while the second press is awaited");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = base.join(format!("s21-b15-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let core = CoreHost::create_with_hello_probe(
            br_contracts::CoreHostOptions { home: home.clone(), install_dir: home.clone() },
            false,
        );
        let host = AgentHost::new(
            core,
            AgentOptions { install_dir: home.clone(), home: home.clone(), autostart: false },
        );
        assert!(host.status_tip().is_some());
        let now = Instant::now();
        host.panic_presses.lock().unwrap().press(now, 5);
        assert_eq!(None, host.status_tip());
        host.panic_presses.lock().unwrap().expire(now);
        assert!(host.status_tip().is_some());
        host.shutdown();
        let _ = std::fs::remove_dir_all(&home);
    }
}
