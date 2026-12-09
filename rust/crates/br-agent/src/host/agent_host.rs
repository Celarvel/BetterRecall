// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Composition root and `br_core::AgentControl` implementation (`AgentHost.cs`).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use br_contracts::{
    AgentStatus, AudioState, BenchReport, BenchResult, CaptureDrops, CaptureMeta, DataPaths,
    HotkeySettings, InstallLayout, ModelsList, ModelsProgress, OsIntegrityState, PerfMode,
    PipeNames, PrivacySettings, PurgeNotice, PurgeScope, QueueState, ReplayClip,
    ReplayTextStatus, Settings, StorageSettings, StoreStats, UpdateProgress, UpdateStatus,
};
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
use crate::host::hotkey_parser::HotkeyParser;
use crate::host::message_window::{MenuStateSnapshot, MessageWindow, TrayCommand};
use crate::host::os_integrity::OsIntegrityService;
use crate::host::panic_press::{PanicPresses, PressAction};
use crate::host::shell::{StartupRegistration, UiLauncher};
use crate::host::storage_guard::{StorageGuard, StorageStore};
use crate::host::update::{
    AUTO_INITIAL_DELAY, AUTO_WAKE_INTERVAL, UpdateManager, UpdateTestConfig,
};
use crate::native::{
    WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT,
    WTS_SESSION_LOCK, WTS_SESSION_UNLOCK, session_locked_now, tick_count64, to_wide_z,
};
use crate::privacy::{AgentDescribeRedactor, RedactionMasks};
use crate::replay::{ReplayLibrary, ReplaySampler};
use crate::scheduling::{
    EmbeddingScheduler, EmbeddingStore, Governance, GovernanceInputs, ReindexRunner, ReindexStore,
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

#[derive(Debug, Clone)]
pub struct AgentOptions {
    pub install_dir: PathBuf,
    pub home: PathBuf,
    pub autostart: bool,
}

type StatusListener = Arc<dyn Fn(&AgentStatus) + Send + Sync>;
type CaptureListener = Arc<dyn Fn(&CaptureMeta) + Send + Sync>;
type PanicListener = Arc<dyn Fn() + Send + Sync>;
type RestartHook = Arc<dyn Fn(&str) + Send + Sync>;

struct QuitEventWatcher {
    stop_event: HANDLE,
    thread: Option<JoinHandle<()>>,
}

unsafe impl Send for QuitEventWatcher {}

impl QuitEventWatcher {
    fn start(home: &Path, on_quit: impl FnOnce() + Send + 'static) -> Option<Self> {
        let name = PipeNames::agent_quit_event_for(home);
        let name_w = to_wide_z(&name);
        let quit_ev = unsafe { CreateEventW(None, false, false, PCWSTR(name_w.as_ptr())) }.ok()?;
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
                let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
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
            unsafe {
                let _ = SetEvent(self.stop_event);
            }
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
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
    /// 0.4.6 A5 (F8): system audio wanted but no active output device.
    system_no_device: bool,
    /// 0.4.6 A5 (F8): microphone wanted but no recording device.
    mic_no_device: bool,
    /// A5: "device list unavailable" already logged.
    device_list_note_logged: bool,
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
        {
            // C4: wait for the thread at most 2 s (poll is_finished())
            let start = Instant::now();
            let mut finished = h.is_finished();
            while !finished && start.elapsed() < Duration::from_secs(2) {
                thread::sleep(Duration::from_millis(25));
                finished = h.is_finished();
            }
            if finished {
                let _ = h.join();
            } else {
                AgentLog::warn("auto-update thread still busy; shutdown continues");
            }
        }
    }
}

/// 0.4.6 C5: max time the message loop may stay running after quit is requested.
pub const QUIT_LOOP_LIMIT_MS: i64 = 15_000;

/// 0.4.6 C5: true when the message loop has not ended within [`QUIT_LOOP_LIMIT_MS`] of quit. Pure.
pub const fn quit_watchdog_due(requested_at_ms: i64, loop_ended: bool, now_ms: i64) -> bool {
    requested_at_ms > 0 && !loop_ended && now_ms - requested_at_ms >= QUIT_LOOP_LIMIT_MS
}

#[derive(Default)]
struct ReindexPushState {
    last_done: i64,
    last_eta: Option<i64>,
    last_push_ms: i64,
}

/// 0.4.6 P6: builds `AgentStatus.capture_drops` when any drop counter is positive. Pure.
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

/// 0.4.6 P6: snapshot of cumulative drop counters for the 10-minute delta log line.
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
}

/// 0.4.6 P6: formats the 10-minute `capture drops` log line when any counter increased. Pure.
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
    if a == 0 && b == 0 && c == 0 && d == 0 && e == 0 && f == 0 && g == 0 && h == 0 {
        return None;
    }
    Some(format!(
        "capture drops (10 min): unchecked {a}, ocr timeouts {b}, nsfw {c}, worker busy {d}, superseded {e}, held {f}/recovered {g}, replay_text_behind {h} s"
    ))
}

/// Composition root and `AgentControl`: wires `CoreHost`, worker supervision, embedding scheduler,
/// guardrails, tray/message window, hotkeys, read gate, pause controller, capture, replay, and audio.
pub struct AgentHost {
    core: Arc<CoreHost>,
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
    /// 0.4.6 A4: last `audio_models_ready` answer and when it was taken (`tick_count64`).
    audio_models_ok: AtomicBool,
    audio_models_checked_at: AtomicI64,
    /// Serializes `sync_audio_sources` (S2-4).
    audio_sync: Mutex<()>,
    save_lock: Mutex<()>,
    bench_lock: Mutex<()>,
    last_bench: Arc<Mutex<Option<BenchReport>>>,
    cts: CancelSource,
    window: Mutex<Option<Arc<MessageWindow>>>,
    /// 0.4.4: br-ui's window in front and the UI's process id (`hello-owner`).
    hello_owner: Mutex<Option<(isize, i32)>>,
    /// 0.4.4 item 7: over-limit state and the last CPU reading for the resource lines.
    resource_monitor: Mutex<(
        crate::host::diag_log::ResourceMonitor,
        Option<(u64, std::time::Instant)>,
    )>,
    usage_prev: Mutex<Option<br_contracts::usage::UsageSample>>,
    quit_watcher: Mutex<Option<QuitEventWatcher>>,
    /// 0.4.4 `inference.laptopMode`: power-limited laptop and the last AC/battery state.
    laptop_power: crate::host::laptop_power::LaptopPower,
    /// 0.4.5 `governance.gpuYield`: other programs running AI work on the GPU.
    gpu_yield: Arc<crate::host::gpu_yield::GpuYield>,
    guard: Mutex<Option<Arc<GuardrailService>>>,
    scheduler: Mutex<Option<Arc<EmbeddingScheduler>>>,
    reindex: Mutex<Option<Arc<ReindexRunner>>>,
    probe: Mutex<Option<Arc<Mutex<SystemProbe>>>>,
    storage: Mutex<Option<Arc<StorageGuard>>>,
    storage_gate: Mutex<()>,
    session_locked: AtomicBool,
    capture_started: AtomicBool,
    late_isolation_done: AtomicBool,
    retention_skip_logged: AtomicBool,
    hotkeys_failed: Mutex<Option<Vec<String>>>,
    key_lost_detail: Mutex<Option<String>>,
    /// `(guard_tampered, restored_keys)` for the UI warning banner.
    privacy_guard_notice: Mutex<Option<(bool, Vec<String>)>>,
    last_tpm_health_check: Mutex<Option<DateTime<Utc>>>,
    os_integrity: Arc<OsIntegrityService>,
    mcp_identity: crate::host::mcp_approval::McpIdentity,
    mcp_prompter: crate::host::mcp_approval::McpPrompter,
    /// Client label of the current MCP pause ("Paused by <client>").
    mcp_paused_by: Mutex<String>,
    last_status_key: Mutex<String>,
    last_reindex_push: Mutex<ReindexPushState>,
    stats_cache: Mutex<Option<(StoreStats, i64)>>,
    index_queue_long: AtomicBool,
    settings_snapshot: Mutex<Settings>,
    stored_snapshot: Mutex<Settings>,
    status_listeners: Arc<Mutex<Vec<(u64, StatusListener)>>>,
    capture_listeners: Arc<Mutex<Vec<(u64, CaptureListener)>>>,
    panic_listeners: Arc<Mutex<Vec<(u64, PanicListener)>>>,
    panic_presses: Arc<Mutex<PanicPresses>>,
    next_listener_id: AtomicU64,
    timer_stop: Arc<(Mutex<bool>, Condvar)>,
    timers: Mutex<Vec<JoinHandle<()>>>,
    stop_writers: Mutex<StopWritersState>,
    stop_writers_cv: Condvar,
    on_stop_pipes_for_test: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    end_session_writer_budget_ms_for_test: AtomicU64,
    models_downloading: Arc<AtomicBool>,
    ocr_choice_gate: Mutex<()>,
    /// `(was_failing, last_shown)` for the `ocr-failing-dropping` tray balloon.
    ocr_drop_balloon: Mutex<(bool, Option<Instant>)>,
    /// 0.4.6 C4: `(was_shown, stalled_since)` for the capture-stalled tray balloon (60 s).
    capture_stall_balloon: Mutex<(bool, Option<Instant>)>,
    /// True when the last tray balloon should open Home instead of Replays on click.
    balloon_click_home: AtomicBool,
    ocr_auto_fetch_tried: Mutex<HashSet<Vec<String>>>,
    update_downloading: Arc<AtomicBool>,
    updater: Arc<UpdateManager>,
    auto_update_thread: Mutex<Option<AutoUpdateHandle>>,
    catalog_for_test: Mutex<Option<br_fetch::Catalog>>,
    on_worker_restart_for_test: Mutex<Option<RestartHook>>,
    settings_guard: Mutex<Option<ListenerGuard>>,
    purged_guard: Mutex<Option<ListenerGuard>>,
    dev_mode_active: AtomicBool,
    dev_guard_logged: AtomicBool,
    /// 0.4.6 P6 (P-Q4): 24 h capped window `(since, base_counts, base_nsfw)` for `capture_drops`.
    capture_drops_window: Mutex<(DateTime<Utc>, KeyframeDropCounts, i64)>,
    /// 0.4.6 P6: `(last_logged_at, last_snapshot)` for the 10-minute `capture drops` log line.
    last_drops_log: Mutex<(Instant, DropLogSnapshot)>,
    /// 0.4.6 C5: quit watchdog state (`request_quit` -> `run` exit).
    weak_self: Mutex<Weak<Self>>,
    quit_requested_at: AtomicI64,
    loop_ended: AtomicBool,
    exit_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    last_perf_state: Mutex<PerfSnapshot>,
    power_hold: Mutex<(bool, Option<(bool, Instant)>)>,
}

type PerfSnapshot = (PerfMode, bool, Vec<(String, String, String)>);

impl AgentHost {
    /// Periodic check (15 s): shows a tray balloon on the rising edge of `ocr-failing-dropping`
    /// and repeats at most every 6 hours while it persists (skipped during fullscreen/quiet states,
    /// reset when cleared, paused, or OCR is turned off).
    fn check_ocr_drop_balloon(&self) {
        let s = self.settings();
        let paused = self.pause.current().0.is_some();
        let currently_failing = !paused
            && s.ocr.enabled
            && ocr_failure_drops_keyframes(&s)
            && self.keyframes().is_some_and(|k| k.ocr_failing());
        let quiet = is_balloon_quiet_state(SystemProbe::notification());
        let show = {
            let mut st = self
                .ocr_drop_balloon
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let d = ocr_drop_balloon_step(Instant::now(), st.1, currently_failing, st.0, quiet);
            *st = (d.next_was_failing, d.next_last_shown);
            d.show
        };
        if show
            && let Some(win) = self
                .window
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        {
            self.balloon_click_home.store(true, Ordering::Release);
            AgentLog::info("ocr-failing-dropping tray balloon shown");
            let win2 = win.clone();
            win.invoke(move || {
                win2.notify(
                    "BetterRecall is not saving new screens",
                    "Text recognition keeps failing, so new screens are dropped to protect your privacy. Open BetterRecall to retry.",
                );
            });
        }
        self.check_capture_stall_balloon();
    }

    /// 0.4.6 C4 (C-Q3): shows a tray balloon once per episode after capture has been stalled for 60 s.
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
        let quiet = is_balloon_quiet_state(SystemProbe::notification());
        let show = {
            let mut st = self
                .capture_stall_balloon
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let d = capture_stall_balloon_step(Instant::now(), st.1, st.0, stalled_now, quiet);
            *st = (d.next_was_shown, d.next_stalled_since);
            d.show
        };
        if show
            && let Some(win) = self
                .window
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        {
            self.balloon_click_home.store(true, Ordering::Release);
            AgentLog::info("capture-stalled tray balloon shown");
            let win2 = win.clone();
            win.invoke(move || {
                win2.notify(
                    "Screen capture stopped",
                    "Screen capture stopped: Windows gives BetterRecall no images. Open BetterRecall for details.",
                );
            });
        }
    }

    /// Slack on top of `replay.seconds` when deciding whether a purge reaches the replay ring.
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
            settings_for_idle.current().inference.idle_exit_s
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
        // 0.4.3: the UI pipe checks its own relock state before it gets here; MCP tools use the
        // pipe window. Replays are locked when both are closed.
        replays.set_locked(Some(Arc::new(move || {
            let require =
                br_contracts::developer::effective_require_unlock(&settings_for_locked.current());
            !gate_for_replays.is_open(require) && !gate_for_replays.is_ui_open(require)
        })));

        let models_downloading = Arc::new(AtomicBool::new(false));
        let update_downloading = Arc::new(AtomicBool::new(false));
        let updater = Arc::new(
            UpdateManager::new(
                opt.home.clone(),
                update_downloading.clone(),
                models_downloading.clone(),
            )
            .with_install_dir(opt.install_dir.clone()),
        );
        let os_integrity = Arc::new(OsIntegrityService::windows(&opt.home));
        let mcp_identity = crate::host::mcp_approval::McpIdentity::new(
            br_contracts::DataPaths::mcp_relay(&opt.home),
        );

        let host = Arc::new(Self {
            core,
            opt,
            gate,
            pause: Arc::new(PauseController::new()),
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
            }),
            audio_sync: Mutex::new(()),
            save_lock: Mutex::new(()),
            bench_lock: Mutex::new(()),
            last_bench,
            cts: CancelSource::new(),
            window: Mutex::new(None),
            hello_owner: Mutex::new(None),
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
            capture_started: AtomicBool::new(false),
            late_isolation_done: AtomicBool::new(false),
            retention_skip_logged: AtomicBool::new(false),
            hotkeys_failed: Mutex::new(None),
            key_lost_detail: Mutex::new(None),
            privacy_guard_notice: Mutex::new(None),
            last_tpm_health_check: Mutex::new(None),
            os_integrity,
            mcp_identity,
            mcp_prompter: crate::host::mcp_approval::McpPrompter::default(),
            mcp_paused_by: Mutex::new(String::new()),
            last_status_key: Mutex::new(String::new()),
            last_reindex_push: Mutex::new(ReindexPushState::default()),
            stats_cache: Mutex::new(None),
            index_queue_long: AtomicBool::new(false),
            settings_snapshot: Mutex::new(initial_settings),
            stored_snapshot: Mutex::new(initial_stored),
            status_listeners: Arc::new(Mutex::new(Vec::new())),
            capture_listeners: Arc::new(Mutex::new(Vec::new())),
            panic_listeners: Arc::new(Mutex::new(Vec::new())),
            panic_presses: Arc::new(Mutex::new(PanicPresses::default())),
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
            ocr_choice_gate: Mutex::new(()),
            ocr_drop_balloon: Mutex::new((false, None)),
            capture_stall_balloon: Mutex::new((false, None)),
            balloon_click_home: AtomicBool::new(false),
            ocr_auto_fetch_tried: Mutex::new(HashSet::new()),
            update_downloading,
            updater,
            auto_update_thread: Mutex::new(None),
            catalog_for_test: Mutex::new(None),
            on_worker_restart_for_test: Mutex::new(None),
            settings_guard: Mutex::new(None),
            purged_guard: Mutex::new(None),
            dev_mode_active: AtomicBool::new(false),
            dev_guard_logged: AtomicBool::new(false),
            capture_drops_window: Mutex::new((Utc::now(), KeyframeDropCounts::default(), 0)),
            last_drops_log: Mutex::new((Instant::now(), DropLogSnapshot::default())),
            weak_self: Mutex::new(Weak::new()),
            quit_requested_at: AtomicI64::new(0),
            loop_ended: AtomicBool::new(false),
            exit_hook: Mutex::new(None),
            last_perf_state: Mutex::new((
                initial_perf_mode,
                initial_on_bat,
                initial_perf_sources,
            )),
            power_hold: Mutex::new((initial_on_bat, None)),
        });
        *host.weak_self.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&host);
        host
    }

    /// 0.4.4: the window that owns a Windows Hello prompt. br-ui's window in front when it
    /// reported one that still belongs to its process and is shown, so the prompt opens above it
    /// (the search window is topmost, and the agent's own window is never in front); else the
    /// agent's message window.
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
            // 0.4.6 P0: the new capture is pulled ahead of queued backlog jobs.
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

    /// 0.4.6 C5: registers the pid-file cleanup hook run if the quit watchdog forces exit.
    pub fn set_exit_hook(&self, hook: Box<dyn Fn() + Send + Sync>) {
        *self
            .exit_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// 0.4.6 C5: requests quit from `source` (`"tray"`, `"event"`, `"end_session"`, `"diagnostics"`).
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

    /// 0.4.6 C5: non-blocking display-change callback (queues async capture rebuild).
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

    // ---------------- startup ----------------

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
        // Setup's edition choice becomes `inference.edition` (Setup never edits settings.json).
        if StartupRegistration::is_installed(&self.opt.install_dir, &self.opt.home)
            && let Some(edition) = StartupRegistration::read_setup_edition()
            && self.apply_setup_edition(&edition)
        {
            StartupRegistration::clear_setup_edition();
        }
        // Before the worker first starts: finish an edition switch's model cleanup.
        self.prune_stale_models();
        // 0.4.6 S8: an edition switched outside the app fetches its set, then prunes.
        if let Some(target) = self.edition_download_target() {
            let me = Arc::clone(self);
            let _ = std::thread::Builder::new()
                .name("edition-models".into())
                .spawn(move || me.download_edition_set(target));
        }
        // 0.4.5 (D1): OCR scripts 0.4.3/0.4.4 pruned come back after an in-app update too
        // (Setup /S keeps the model mode and downloads nothing).
        {
            let me = Arc::clone(self);
            let _ = std::thread::Builder::new()
                .name("ocr-scripts".into())
                .spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(90));
                    me.fetch_missing_ocr_scripts();
                });
        }
        // 0.4.6 X1g: missing nsfw-filter / embeddinggemma-2 head downloads immediately so
        // upgraded PCs have explicit-image protection without waiting.
        {
            let me = Arc::clone(self);
            let _ = std::thread::Builder::new()
                .name("nsfw-models".into())
                .spawn(move || me.run_nsfw_model_fetch());
        }
        if s.security.memory_isolation {
            MemoryIsolation::apply_early(&self.opt.install_dir);
        }
        if self.settings().budget.agent_eco_qos {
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
            window.set_on_balloon_clicked(Arc::new(move || {
                let open_home = me
                    .upgrade()
                    .is_some_and(|h| h.balloon_click_home.swap(false, Ordering::AcqRel));
                if open_home {
                    UiLauncher::start(&install_dir, &["--page", "home"]);
                } else {
                    UiLauncher::start(&install_dir, &["--replays"]);
                }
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
                    let (reason, _) = h.pause.current();
                    let stored = h.core.settings().current();
                    let ctx = h.core.settings().perf_context();
                    let active = br_contracts::performance::active_mode(&stored.performance, &ctx);
                    MenuStateSnapshot {
                        status: h.status_line(),
                        paused: matches!(reason.as_deref(), Some("user" | "ipc")),
                        replay_on: h.capture().is_some_and(|c| c.replay_active()),
                        perf_mode: active.as_str().to_string(),
                        on_battery: ctx.on_battery,
                        has_battery: ctx.has_battery,
                    }
                } else {
                    MenuStateSnapshot {
                        status: "BetterRecall".to_string(),
                        paused: false,
                        replay_on: false,
                        perf_mode: "normal".to_string(),
                        on_battery: false,
                        has_battery: false,
                    }
                }
            }));
        }

        window.show_tray("BetterRecall");
        self.register_hotkeys();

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

        let probe = Arc::new(Mutex::new(SystemProbe::new(
            HardwareProbe::intel_igpu_pdh_token(),
        )));
        *self.probe.lock().unwrap_or_else(|e| e.into_inner()) = Some(probe.clone());

        let core_for_sched = self.core.clone();
        let me_for_sched_s = Arc::downgrade(self);
        let pause_for_sched = self.pause.clone();
        let gpu_yield_for_sched = self.gpu_yield.clone();
        let me_for_dim = Arc::downgrade(self);
        let probe_for_sched = probe.clone();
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
                let mut p = probe_for_sched.lock().unwrap_or_else(|e| e.into_inner());
                GovernanceInputs {
                    cpu_percent: p.cpu_percent(),
                    igpu_percent: p.igpu_percent(),
                    on_battery: SystemProbe::on_battery(),
                    notification: SystemProbe::notification(),
                    user_idle_ms: crate::native::idle_milliseconds(),
                }
            }),
            Arc::new(move || {
                gpu_yield_for_sched.pausing()
                    || pause_for_sched.has("consent")
                    || pause_for_sched.has("keylocked")
                    || pause_for_sched.has("keylost")
                    || pause_for_sched.has("storeerror")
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
                let mut p = probe_for_rx.lock().unwrap_or_else(|e| e.into_inner());
                GovernanceInputs {
                    cpu_percent: p.cpu_percent(),
                    igpu_percent: p.igpu_percent(),
                    on_battery: SystemProbe::on_battery(),
                    notification: SystemProbe::notification(),
                    user_idle_ms: crate::native::idle_milliseconds(),
                }
            }),
            Arc::new(move || {
                gpu_yield_for_rx.pausing()
                    || pause_for_rx.has("user")
                    || pause_for_rx.has("ipc")
                    || pause_for_rx.has("mcp")
                    || pause_for_rx.has("consent")
                    || pause_for_rx.has("keylocked")
                    || pause_for_rx.has("keylost")
                    || pause_for_rx.has("storeerror")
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
            if let Some(h) = self.supervisor.hello() {
                reindex.on_hello(&h);
            }
        }
        {
            let rx_weak = Arc::downgrade(&reindex);
            scheduler.set_on_space_ensured(Arc::new(move || {
                if let Some(rx) = rx_weak.upgrade() {
                    rx.on_space_changed();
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
        {
            let g_weak = Arc::downgrade(&guard);
            window.set_on_foreground_changed(Arc::new(move || {
                if let Some(g) = g_weak.upgrade() {
                    g.on_foreground_event();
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
        if !s.ui.start_minimized {
            UiLauncher::start(&self.opt.install_dir, &["--page", "home"]);
        }

        // Diagnostics CPU mark after 15 s warm-up.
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
        window.run();
        self.loop_ended.store(true, Ordering::Release);
        AgentLog::info("message loop ended");
        if let Some(w) = self.window.lock().unwrap_or_else(|e| e.into_inner()).take() {
            w.dispose();
        }
        Ok(())
    }

    fn spawn_periodic_timers(self: &Arc<Self>) {
        // 0.4.5-beta.part3.hf1: an upgrade from part2 never wrote the NER variant choice,
        // so the Models page counted (and offered) both variants. Write it once at start.
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.NerChoiceAtStart".to_string())
            .spawn(move || me.ensure_ner_choice());
        let mut list = self.timers.lock().unwrap_or_else(|e| e.into_inner());
        // Status tick: 1 s
        list.push(self.spawn_timer(
            "BetterRecall.StatusTimer",
            Duration::from_secs(1),
            Duration::from_secs(1),
            |h| h.status_tick(),
        ));
        // 0.4.5 GPU yield: 5 s (PDH scan of other programs' GPU use)
        list.push(self.spawn_timer(
            "BetterRecall.GpuYieldTimer",
            Duration::from_secs(5),
            Duration::from_secs(5),
            |h| h.gpu_yield_tick(),
        ));
        // Maintenance: 1 h
        list.push(self.spawn_timer(
            "BetterRecall.MaintenanceTimer",
            Duration::from_secs(3600),
            Duration::from_secs(3600),
            |h| h.maintenance(),
        ));
        // OS Integrity: 20 s after start, then hourly; runs only when enabled and 24 h are up.
        list.push(self.spawn_timer(
            "BetterRecall.OsIntegrityTimer",
            Duration::from_secs(20),
            Duration::from_secs(3600),
            |h| h.os_integrity_tick(),
        ));
        // Storage check: 5 s initial, 30 s period
        list.push(self.spawn_timer(
            "BetterRecall.StorageTimer",
            Duration::from_secs(5),
            Duration::from_secs(30),
            |h| h.storage_check(),
        ));
        // 0.4.4 item 7: system and configuration once, then resource limits every minute.
        list.push(self.spawn_timer(
            "BetterRecall.DiagTimer",
            Duration::from_secs(10),
            Duration::from_secs(60),
            |h| h.diag_tick(),
        ));
        // Auto-fetch wanted-but-missing OCR files reported by the worker (e.g. fallback recogniser),
        // and check whether OCR failures are dropping keyframes so we can alert via tray balloon.
        list.push(self.spawn_timer(
            "BetterRecall.OcrAutoFetchTimer",
            Duration::from_secs(5),
            Duration::from_secs(15),
            |h| {
                h.maybe_auto_fetch_ocr();
                h.check_ocr_drop_balloon();
            },
        ));
        // Periodic per-process usage at Debug level: 60 s (no-op at Info and above).
        list.push(self.spawn_timer(
            "BetterRecall.UsageTimer",
            Duration::from_secs(60),
            Duration::from_secs(60),
            |h| h.usage_tick(),
        ));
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

        // 0.4.6 N5: per-part memory breakdown at Debug level (60 s) so any agent private rise
        // can be attributed directly.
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

    /// Worker pid for memory sampling, only while the worker runs (`pid()` keeps the last one).
    pub(crate) fn memory_report_worker_pid(&self) -> Option<u32> {
        self.supervisor
            .is_running()
            .then(|| self.supervisor.pid())
            .filter(|&p| p != 0)
    }

    /// UI pid for memory sampling: the hello-owner UI while its window still belongs to it.
    /// The `--approval-prompt` UI is not tracked here.
    pub(crate) fn memory_report_ui_pids(&self) -> Vec<u32> {
        let ui = *self.hello_owner.lock().unwrap_or_else(|e| e.into_inner());
        ui.filter(|&(h, p)| p > 0 && window_pid(h) == Some(p as u32))
            .map(|(_, p)| p as u32)
            .into_iter()
            .collect()
    }

    /// 0.4.4 item 7: the first tick logs the system and the whole configuration and takes the
    /// CPU baseline; every later tick checks the resource limits.
    fn diag_tick(self: &Arc<Self>) {
        use crate::host::diag_log;
        let limits = diag_log::ResourceLimits::from_settings(&self.settings());
        // 0.4.6 N1: worker and UI memory, read by pid (no worker pipe round trip).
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
            };
            let mut st = self
                .last_drops_log
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.0.elapsed() >= Duration::from_secs(600) {
                let line = capture_drops_log_line(&st.1, &cur);
                *st = (Instant::now(), cur);
                line
            } else {
                None
            }
        };
        if let Some(l) = drops_line {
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
                    // B2: wrap each tick in catch_unwind, log once per panic, keep timer running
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
                    self.pause.clear("keylocked");
                    self.pause.clear("storeerror");
                    self.pause.clear("keylost");
                    *self
                        .key_lost_detail
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    // Fix 2: verify the TPM can still unwrap the key at store open.
                    let _ = self.core.keys().check_tpm_health();
                    self.reconcile_settings_guard();
                    // Sweep 10 L18: a pause does not survive a restart (it lives in memory), so
                    // neither may its timeline span: end any span still open from before.
                    if let Some(st) = self.core.store()
                        && let Err(e) = st.end_pause_spans(Utc::now())
                    {
                        AgentLog::warn_err("ending stale pause spans", &e.to_string());
                    }
                    self.queue_vectorless_screens_in_full();
                    *self
                        .last_tpm_health_check
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(Utc::now());
                    // D5: prewarm worker so first search does not pay 10-15 s cold start.
                    let worker = self.worker.clone();
                    let _ = thread::Builder::new()
                        .name("BetterRecall.Prewarm".to_string())
                        .spawn(move || {
                            let _ = worker.prewarm(&CancelToken::none());
                        });
                    self.maintenance();
                    if let Some(sc) = self.scheduler() {
                        sc.signal();
                    }
                    self.raise_status(true);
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
                Err(e) => {
                    AgentLog::error_err("store open failed", &e.to_string());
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

    fn start_capture(self: &Arc<Self>) {
        if self.capture_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let s = self.settings();
        let lock_mem = s.security.memory_isolation;
        if lock_mem {
            // 0.4.6 N3: the replay's real locked bytes (each ring once), only when replay is on;
            // the audio ring alone when replay is off; nothing in Lite without audio.
            let outputs = if s.replay.enabled && s.replay.layout.eq_ignore_ascii_case("perMonitor") {
                crate::capture::gpu_devices::GpuDevices::outputs().len() as i32
            } else {
                1
            };
            MemoryIsolation::set_working_set_floor(crate::replay::ReplayEngine::reserve_bytes(&s, outputs));
        }
        if let Some(guard) = self.guard() {
            // 0.4.5: no UI Automation checks of browsers and password fields while nothing is
            // recorded (screens and replay both paused).
            let me_pg = Arc::downgrade(self);
            guard.set_probes_paused(move || {
                me_pg.upgrade().is_none_or(|h| {
                    let st = h.settings();
                    let screens_off = h.pause.keyframes_paused()
                        || !st.capture.enabled
                        || !st.capture.consented;
                    let replay_off = !st.replay.enabled
                        || Self::should_pause_replay(
                            &h.pause,
                            st.replay.during_fullscreen,
                            h.store().is_some(),
                            st.capture.consented,
                        );
                    screens_off && replay_off
                })
            });
            let me_s = Arc::downgrade(self);
            let me_kf = Arc::downgrade(self);
            let me_rp = Arc::downgrade(self);
            let pause_samples = self.pause.clone();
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
                    monitor_selection_file: Some(self.opt.home.join(MonitorSelection::FILE_NAME)),
                    loopback: Some(self.loopback.clone()),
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
                if h.settings().security.memory_isolation
                    && !h.late_isolation_done.swap(true, Ordering::AcqRel)
                {
                    if let Err(e) = EncryptedStore::warm_native_callbacks() {
                        AgentLog::warn_err("sqlite callback warm-up", &e.to_string());
                    }
                    let acg = std::env::var("BETTERRECALL_NO_ACG").as_deref() != Ok("1");
                    MemoryIsolation::apply_late(acg);
                }
            });
    }

    /// Runs `sync_audio_sources` on its own thread. Use from the Win32 message thread: opening or
    /// stopping WASAPI can block for seconds (S2-4).
    fn sync_audio_sources_async(self: &Arc<Self>) {
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.AudioSync".to_string())
            .spawn(move || me.sync_audio_sources());
    }

    /// Opens or closes the system and mic transcript sources to match settings. `audio_sync`
    /// serializes callers; `audio_sources` is held only to read and install, never across the
    /// blocking WASAPI open and stop calls, so lock, panic and `status` never wait on them (S2-4).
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

        let mut to_stop = Vec::new();
        let (open_system, open_mic) = {
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            if st.mic_audio.as_ref().is_some_and(|m| m.mic_lost()) {
                AgentLog::info("microphone lost, reopening");
                to_stop.extend(st.mic_audio.take());
            }
            if !want_system {
                to_stop.extend(st.system_audio.take());
                st.system_retry.succeeded();
                st.system_no_device = false;
            }
            if !want_mic {
                to_stop.extend(st.mic_audio.take());
                st.mic_retry.succeeded();
                st.mic_no_device = false;
            }
            (
                want_system && st.system_audio.is_none() && st.system_retry.due(now),
                want_mic && st.mic_audio.is_none() && st.mic_retry.due(now),
            )
        };
        for old in to_stop {
            old.stop();
        }

        let open = |name: &str, loopback: Option<Arc<LoopbackHub>>| {
            let me_s = Arc::downgrade(self);
            let pause_c = self.pause.clone();
            let g_c = guard.clone();
            TranscriptSource::new(
                name,
                loopback,
                Arc::new(move || me_s.upgrade().map(|h| h.settings()).unwrap_or_default()),
                Arc::new(move || pause_c.continuous_paused(true)),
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
                    // 0.4.6 A7: label system audio by the app that made the sound.
                    let me_p = Arc::downgrade(self);
                    let own = crate::native::current_process_id();
                    src.set_session_meter(SessionMeter::start(Arc::new(move |pid| {
                        pid == own
                            || me_p
                                .upgrade()
                                .and_then(|h| h.memory_report_worker_pid())
                                == Some(pid)
                    })));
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
                        // A5 (F8): log once, keep the backoff retry.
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
        let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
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
            // A5 (F8): output device count from the poll thread (one atomic read here).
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
        // Loopback state read outside the audio_sources lock.
        let mut a = Self::audio_state_with_devices(
            system_src,
            self.loopback.running(),
            mic_src,
            mic_lost,
            no_output,
            no_mic,
        );
        // 0.4.6 A3/A4.
        a.dropping = self.open_audio_sources().iter().any(|s| s.dropping());
        a.models_missing = !self.audio_models_ready_cached();
        a
    }

    /// 0.4.6 A4: [`Self::audio_models_ready`] at most once a minute (status path).
    fn audio_models_ready_cached(&self) -> bool {
        let now = tick_count64();
        let at = self.audio_models_checked_at.load(Ordering::Acquire);
        if at != i64::MIN && now.saturating_sub(at) < 60_000 {
            return self.audio_models_ok.load(Ordering::Acquire);
        }
        self.audio_models_ready()
    }

    /// 0.4.6 A5 (F8): [`Self::audio_state_of`] plus the "no audio device" flags; a source with no
    /// device reports off.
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

    /// A13: system audio is on only while its loopback capture runs (not while it waits to
    /// restart); the mic is on only while open and not lost.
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
        let (sys, mic) = {
            let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            (st.system_audio.clone(), st.mic_audio.clone())
        };
        if let Some(s) = sys {
            s.clear();
        }
        if let Some(m) = mic {
            m.clear();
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
        let (sys, mic) = {
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            (st.system_audio.take(), st.mic_audio.take())
        };
        if let Some(s) = sys {
            s.stop();
        }
        if let Some(m) = mic {
            m.stop();
        }
        self.loopback.stop();
    }

    /// Samples of `[start, end]` indexed for a saved replay. 0.4.6 P3: while text redaction is
    /// on, a sample whose masks were older than `sampleSeconds` at grab time is left out.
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
        for mut f in ReplaySampler::to_frames(id, start, duration_ms, &samples) {
            match store.add_replay_frame(&f) {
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

    /// Pure replay pause decision (`AgentHost.ShouldPauseReplay`).
    pub fn should_pause_replay(
        pause: &PauseController,
        during_fullscreen: bool,
        store_open: bool,
        consented: bool,
    ) -> bool {
        pause.continuous_paused(during_fullscreen) || !store_open || !consented
    }

    /// Pure audio sync decision (`AgentHost.AudioNeedsSync`).
    pub fn audio_needs_sync(
        want_system: bool,
        system_open: bool,
        want_mic: bool,
        mic_open: bool,
        mic_lost: bool,
    ) -> bool {
        mic_lost || (want_mic && !mic_open) || (want_system && !system_open)
    }

    /// Pure decision: `ocr.enabled` or a `privacy.redact*` text detector went from off to on.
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
        for (id, _, _) in all {
            win.unregister_hotkey(id);
        }
        let mut failed = Vec::new();
        for (id, name, text) in all {
            if text.trim().is_empty() {
                continue;
            }
            let Some(hk) = HotkeyParser::parse(Some(text)) else {
                AgentLog::warn(&format!("hotkey {name} invalid"));
                failed.push(name.to_string());
                continue;
            };
            if !win.register_hotkey(id, name, hk) {
                failed.push(name.to_string());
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

    // ---------------- events ----------------

    fn on_settings_changed(self: &Arc<Self>, s: Settings) {
        let stored = s;
        let ctx = self.core.settings().perf_context();
        let s = self.core.settings().effective_of(&stored);
        let old = {
            let mut snap = self
                .settings_snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *snap, s.clone())
        };
        let old_stored = {
            let mut snap = self
                .stored_snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *snap, stored.clone())
        };
        AgentLog::set_level(&s.log.level);
        for l in crate::host::diag_log::config_changes(&old, &s) {
            AgentLog::info(&l);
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
                    me.pause.clear("consent");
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
        if Self::text_detection_turned_on(&old, &s) {
            if let Some(kf) = self.keyframes() {
                kf.mark_all_unchecked();
            }
            if let Some(c) = self.capture() {
                c.retry_all();
            }
        }
        let bench = self.current_bench();
        if let Some(key) = WorkerSettingsDiff::changed_with_bench(&old, &s, bench.as_ref()) {
            self.supervisor.request_restart(key);
        }
        if (old.inference.fake != s.inference.fake || old.developer.mode != s.developer.mode)
            && let Some(rx) = self.reindex()
        {
            rx.on_space_changed();
        }
        if s.budget.agent_eco_qos != old.budget.agent_eco_qos {
            unsafe {
                Governance::set_process_eco_qos(GetCurrentProcess(), s.budget.agent_eco_qos);
            }
        }
        if let Some(kf) = self.keyframes() {
            kf.set_budget(&s.budget);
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
            let me = self.clone();
            let _ = thread::Builder::new()
                .name("BetterRecall.OcrChoice".to_string())
                .spawn(move || me.apply_ocr_choice());
        }
        if old.inference.model_dir != s.inference.model_dir {
            self.refresh_ocr_installed();
        }
        if old.update.auto != s.update.auto {
            self.sync_auto_updater();
        }
    }

    fn storage_check(&self) {
        // D1: recover if a previous panic poisoned the gate instead of skipping every future tick.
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
        if self.store().is_none() {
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
        if d.notify
            && let Some(win) = self
                .window
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        {
            let st = self.settings().storage;
            let body = if d.why == "disk" {
                format!(
                    "Less than {} GB free on the data drive. Capture is paused until there is room.",
                    st.min_free_gb
                )
            } else {
                format!(
                    "Stored captures reached {} GB. Capture is paused; raise the limit or turn on overwrite.",
                    st.max_gb
                )
            };
            win.notify("BetterRecall paused", &body);
        }
        self.raise_status(false);
    }

    fn on_hotkey(self: &Arc<Self>, name: &str) {
        AgentLog::info(&format!("hotkey {name}"));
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
                if self.pause.has("user") || self.pause.has("ipc") {
                    self.resume("user");
                } else {
                    self.pause(None, "user");
                }
            }
            "replay" => self.save_replay_from_hotkey(),
            "panic" => self.panic_hotkey(),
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
        // D2: refuse when replay is disabled
        if !self.settings().replay.enabled {
            AgentLog::warn("replay hotkey: Instant replay is off.");
            return;
        }
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.SaveReplay".to_string())
            .spawn(move || {
                if let Err(e) = me.save_replay(&CancelToken::none()) {
                    AgentLog::warn_err("replay save", &e.to_string());
                    if let Some(win) = me.window.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                        win.notify("BetterRecall", "Replay could not be saved.");
                    }
                }
            });
    }

    fn panic_off_loop(self: &Arc<Self>) {
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.Panic".to_string())
            .spawn(move || me.panic());
    }

    /// Panic hotkey: the first press locks at once; deleting the last minutes needs a second
    /// press within [`PanicPresses::WINDOW`]. The tray menu item stays one click (`panic_off_loop`).
    fn panic_hotkey(self: &Arc<Self>) {
        let s = self.settings();
        let minutes = s.privacy.panic_purge_minutes.max(0);
        let now = Instant::now();
        let action = self
            .panic_presses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .press(now, minutes);
        AgentLog::info(&format!("panic press: {action:?}"));
        let me = self.clone();
        let key = s.hotkeys.panic.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.Panic".to_string())
            .spawn(move || match action {
                PressAction::Ignore => {}
                PressAction::LockOnly => {
                    me.panic_lock();
                    me.panic_notify("BetterRecall is locked. Memory flushed.");
                }
                PressAction::LockAndArm => {
                    me.panic_lock();
                    let text = format!(
                        "BetterRecall is locked. Press {key} again within {} seconds to delete the last {minutes} min.",
                        PanicPresses::WINDOW.as_secs()
                    );
                    me.panic_notify(&text);
                    me.panic_tip(&format!(
                        "BetterRecall: locked. Press {key} again to delete the last {minutes} min."
                    ));
                    me.panic_arm_timeout(now);
                }
                PressAction::Purge => {
                    let purged = me.panic_purge(minutes);
                    me.panic_presses
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .purge_done();
                    AgentLog::info(&format!("panic purge: {purged} rows"));
                    me.panic_notify(&format!("Locked, last {minutes} min deleted."));
                    me.raise_status(true);
                    me.panic_tip_restore();
                }
            });
    }

    fn panic_arm_timeout(self: &Arc<Self>, armed: Instant) {
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.PanicWindow".to_string())
            .spawn(move || {
                thread::sleep(PanicPresses::WINDOW);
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
        if let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            win.notify("BetterRecall", text);
        }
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

    /// Everything a panic does except deleting: stop capture, clear memory, lock.
    fn panic_lock(&self) {
        let sw = Instant::now();
        // Sweep 12 Bc2: pause first, so nothing new is taken while the queues are cleared.
        self.pause.set("panic", None);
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
        self.gate.lock_by_user();
        // Sweep 10 M3: capture stays stopped until the user unlocks (spec 0.4.2 item 8); the
        // pause is set at the top.
        // 0.4.2 item 7.2: a panic turns Bypass Permissions off until the user turns it on again.
        let s = self.settings();
        if s.ai.bypass_permissions || s.mcp.bypass_permissions {
            let patch = serde_json::json!({
                "ai": { "bypassPermissions": false },
                "mcp": { "bypassPermissions": false },
            });
            if let Some(err) = self.core.settings().try_update(&patch) {
                AgentLog::warn(&format!(
                    "panic could not turn Bypass Permissions off: {err}"
                ));
            }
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

    /// Deletes the last `minutes` minutes; 0 deletes nothing.
    fn panic_purge(&self, minutes: i32) -> usize {
        if minutes <= 0 {
            return 0;
        }
        let Some(st) = self.store() else {
            return 0;
        };
        match st.purge(&PurgeScope::last(ChronoDuration::minutes(minutes as i64))) {
            Ok(n) => n,
            Err(e) => {
                AgentLog::warn_err("panic purge", &e.to_string());
                0
            }
        }
    }

    fn on_tray_command(self: &Arc<Self>, cmd: TrayCommand) {
        match cmd {
            TrayCommand::Search => self.on_hotkey("search"),
            TrayCommand::Pause15 => self.pause(Some(Duration::from_secs(15 * 60)), "user"),
            TrayCommand::Pause60 => self.pause(Some(Duration::from_secs(60 * 60)), "user"),
            TrayCommand::PauseUntilResume => self.pause(None, "user"),
            TrayCommand::Resume => self.resume("user"),
            TrayCommand::SaveReplay => self.save_replay_from_hotkey(),
            TrayCommand::Panic => self.panic_off_loop(),
            TrayCommand::Settings => {
                UiLauncher::start(&self.opt.install_dir, &["--settings"]);
            }
            TrayCommand::Quit => self.request_quit_with_source("tray"),
            TrayCommand::Status => {}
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

    pub fn on_session_changed(&self, code: i32) {
        let s = self.settings();
        match code {
            WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => {
                if s.privacy.pause_on_lock {
                    self.pause.set("lock", None);
                }
                self.flush_audio();
                self.session_locked.store(true, Ordering::Release);
                if s.security.lock_on_session_lock {
                    self.gate.close();
                    self.thumbs.clear_cache();
                }
                self.sampler.clear();
            }
            WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => {
                self.session_locked.store(false, Ordering::Release);
                self.pause.clear("lock");
                if let Some(c) = self.capture() {
                    if code == WTS_SESSION_UNLOCK {
                        c.retry_duplication_now();
                    } else {
                        c.request_rebuild("session connect");
                    }
                }
                // Fix 5: Hello can differ per session (remote desktop has no camera or reader).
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

    /// Pure decision: whether a purge reaches the live replay buffers (`AgentHost.ReachesRing`).
    /// A1: considers what replay actually holds (oldest packet in the ring and oldest replay
    /// sample) in addition to the wall-clock window, so range purges while paused still clear.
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

    pub fn on_purged(&self, n: &PurgeNotice) {
        self.thumbs.clear_cache();
        if n.reason == "all" {
            if let Some(sc) = self.scheduler() {
                sc.clear();
            }
            if let Some(rx) = self.reindex() {
                rx.on_space_changed();
            }
            self.replays().on_purge_all();
            if self.settings().security.key_protection == KeyVault::MODE_PASSPHRASE {
                self.pause.set("keylocked", None);
            }
            self.raise_status(true);
        } else if let Some(sc) = self.scheduler() {
            let ids: HashSet<String> = n.ids.iter().cloned().collect();
            let _ = sc.remove(&ids);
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
            // A1: drop replay samples that aged out of the ring window while paused.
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

    /// Raw `inference.imageTokens` setting and its resolved concrete budget (`70`/`140`/`280`).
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

    /// The worker's `--settings-stdin` JSON; while yielding the GPU its model devices are
    /// NPU-else-CPU (0.4.5 `governance.gpuYield`). Automatic (`0`) image tokens are resolved here.
    fn worker_json(s: &Settings, bench: Option<&BenchReport>, yielding: bool) -> String {
        if yielding {
            let mut y = s.clone();
            br_contracts::gpu_yield::worker_settings_while_yielding(&mut y);
            WorkerSettingsDiff::json_with_bench(&y, bench)
        } else {
            WorkerSettingsDiff::json_with_bench(s, bench)
        }
    }

    /// 0.4.5 `governance.gpuYield`, every 5 s: a yield that starts or ends restarts the worker
    /// when that moves a model (some device could use a GPU), and indexing picks up again.
    fn gpu_yield_tick(&self) {
        self.gpu_yield_tick_inner(false);
    }

    fn gpu_yield_tick_inner(&self, sync_stop: bool) {
        let s = self.settings();
        let Some(c) = self.gpu_yield.tick(&s, Utc::now()) else {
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

    /// 0.4.5 `gpu yield <seconds> [name]` / `gpu release` (IPC): an add-on asks for the GPU.
    /// Waits for any GPU-holding worker to stop before returning so VRAM is free when `gpu yield`
    /// replies `yielding: true`.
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
        if self.core.settings().set_perf_context(ctx.clone()) {
            let stored = self.core.settings().current();
            let mode = br_contracts::performance::active_mode(&stored.performance, &ctx);
            AgentLog::info(&format!(
                "power: {} -> mode {}",
                if ctx.has_battery && ctx.on_battery {
                    "battery"
                } else {
                    "plugged in"
                },
                mode.as_str()
            ));
            self.on_settings_changed(stored);
        }
    }

    fn laptop_power_tick(&self, s: &Settings) {
        let (_plan, t) = self.laptop_power.tick(s);
        if t.restart_worker {
            self.supervisor.request_restart("power");
        }
    }

    fn status_tick(self: &Arc<Self>) {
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
        let _ = self.loopback.check_health(tick_count64());
        // 0.4.6 A3: drop warning per source (20 % of speech over 10 min on, below 10 % off).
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
            || self.pause.has("keylocked"))
            && store_open
        {
            self.pause.clear("keylost");
            self.pause.clear("storeerror");
            self.pause.clear("keylocked");
            AgentLog::info("store open after purge all");
            self.maintenance();
            if let Some(sc) = self.scheduler() {
                sc.signal();
            }
        }
        self.raise_status(false);
        if let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            let tip = format!("BetterRecall: {}", self.status_line());
            let win_cb = win.clone();
            win.invoke(move || win_cb.update_tip(&tip));
        }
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
            "lock" => "Paused: session locked".to_string(),
            "panic" => "Paused after panic: unlock to resume".to_string(),
            "fullscreen" => "Paused: fullscreen".to_string(),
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
        // Sweep 12 Cc2: the pipes' own unlock window is part of the key, so its expiry (seen by
        // the 30 s storage tick) raises a status change even while the UI side stays put.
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
            "{}|{}|{:?}|{:?}|{}|{}|{}|{:?}|{}|{pipes_open}|{warnings_str}|{reindex_key}|{gpu_key}|{:?}",
            st.capturing,
            st.paused,
            st.pause_reason,
            st.paused_until,
            st.locked,
            st.device,
            st.queue.pending,
            st.audio,
            st.user_paused,
            st.wgc_border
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

    /// Fix 2: TPM round-trip check once a day while the store is open (also at store open).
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

    fn maintenance(&self) {
        self.daily_tpm_check();
        let Some(store) = self.store() else { return };
        let sw = Instant::now();
        let mut skip_logged = self.retention_skip_logged.load(Ordering::Acquire);
        let allowed = Self::retention_allowed(Some(self.core.settings()), &mut skip_logged);
        self.retention_skip_logged
            .store(skip_logged, Ordering::Release);
        match store.run_maintenance(&self.settings(), allowed) {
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

    /// Retention and thinning wait while `settings.json` is unreadable (S11).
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

    /// `(capturing, capture-stalled warning)` for the status. Capture that runs while no output
    /// delivers frames is not "Capturing" (sweep 12 V14: the status said Capturing for minutes
    /// while every duplication lost access before its first frame). Pure.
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
        if let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            let toast = if now_active {
                "Developer Mode is on. Security, privacy and integrity are not guaranteed."
            } else {
                "Developer Mode is off."
            };
            let win2 = win.clone();
            win.invoke(move || {
                win2.notify("BetterRecall", toast);
            });
        }
        self.raise_status(true);
    }

    fn reconcile_settings_guard(&self) {
        if br_contracts::developer::active(&self.settings()) {
            if !self.dev_guard_logged.swap(true, Ordering::AcqRel) {
                AgentLog::warn("dev mode: guard not enforced");
            }
            return;
        }
        use br_core::{GuardCheckOutcome, SettingsGuard};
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
                *self
                    .settings_snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = self.core.settings().effective();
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
                let toast_body = if guard_tampered {
                    format!(
                        "BetterRecall's privacy record was changed outside the app. Restored: {keys_str}"
                    )
                } else {
                    format!(
                        "Privacy settings were changed outside BetterRecall and were restored: {keys_str}"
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

    /// 0.4.6 A3: the transcript sources open now (system audio, microphone).
    fn open_audio_sources(&self) -> Vec<Arc<TranscriptSource>> {
        let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
        st.system_audio.iter().chain(st.mic_audio.iter()).cloned().collect()
    }

    /// 0.4.6 P6 (P-Q4): returns `(capture_drops, window_since)`, resetting the window if 24 h elapsed.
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
        // Sweep 9 F2: a worker refused to start on its install integrity check (exit 86).
        if self.supervisor.integrity_failed() {
            list.push("files-damaged".to_string());
        }
        if br_core::install_integrity::dev_mode_bypassed() {
            list.push("files-damaged-dev-mode".to_string());
        }
        if self.release_key_revoked() {
            list.push("release-key-revoked".to_string());
        }
        // Sweep 11 U10 (recheck): while models are removed the worker is held on purpose; the
        // masks stay closed, but that is no "cannot check screen text" problem to report.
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
                // 0.4.6 C1: the code carries the reason (hybrid GPU, screens gone, or plain).
                list.push(
                    self.capture()
                        .map_or("capture-stalled", |c| c.current_stall_code())
                        .to_string(),
                );
            } else if self.capture().is_some_and(|c| c.some_outputs_stalled()) {
                // Sweep 13 N10: one screen gets no images while the others do.
                list.push("capture-output-stalled".to_string());
            }
            if self.capture().is_some_and(|c| c.any_wgc_active()) {
                list.push("capture-wgc".to_string());
            }
        }
        let s = self.settings();
        if s.ocr.enabled {
            if self.keyframes().is_some_and(|k| k.ocr_failing()) {
                list.push(ocr_failure_warning_code(&s).to_string());
            }
            if self.keyframes().is_some_and(|k| k.entities_missing()) {
                list.push("ner-unavailable".to_string());
            }
        }
        if self.core.keys().tpm_key_at_risk() {
            list.push("tpm-key-at-risk".to_string());
        }
        if self.core.keys().dpapi_fallback_notice() {
            list.push("key-protection-dpapi".to_string());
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

    /// The user resumes everything; a script resumes script and MCP pauses; an MCP client
    /// resumes only MCP pauses (it never lifts a pause the user chose).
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

    // ---------------- shutdown ----------------

    /// Stops pipes and capture/keyframe/scheduler writers concurrently once (C4).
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

    /// Logoff work, bounded like the C# agent so a stuck writer cannot hold up the session end: writers and pipes
    /// get 2.5 s, held transcripts 0.5 s, the checkpoint 1.5 s. A step that overruns keeps running on its own thread.
    pub fn end_session_shutdown(self: &Arc<Self>) {
        self.cts.cancel();
        {
            let (lock, cv) = &*self.timer_stop;
            let mut stop = lock.lock().unwrap_or_else(|e| e.into_inner());
            *stop = true;
            cv.notify_all();
        }
        let store = self.store();
        if let Some(ref st) = store {
            st.cancel_maintenance();
        }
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

    /// Overrides the end-session writer stop budget (default 2500 ms; for tests).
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

    /// Tests: whether an update download still counts as running.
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

    pub fn is_busy_for_auto_update(&self) -> bool {
        self.models_downloading.load(Ordering::Acquire)
            || self.update_downloading.load(Ordering::Acquire)
            || self.core.is_export_running()
            // D1: recover poisoned bench_lock so a panicked benchmark does not block auto-updates forever.
            || crate::util::try_lock_recover(&self.bench_lock, "bench_lock").is_none()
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
        let want = self.settings().update.auto && self.updater.has_trust_root();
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
                    let idle_ms = crate::native::idle_milliseconds();
                    let busy = h.is_busy_for_auto_update();
                    let was_revoked = h.release_key_revoked();
                    let _ = h.updater.auto_step(Utc::now(), idle_ms, busy, auto_on, &ct);
                    if h.release_key_revoked() != was_revoked {
                        let _ = h.update_status();
                    }
                    wait = AUTO_WAKE_INTERVAL;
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

    /// Writes the edition Setup chose into the settings and the running snapshot.
    /// `true` when Setup's choice is settled (applied, or unknown and dropped); `false` keeps
    /// it for the next start (settings.json unreadable now).
    pub fn apply_setup_edition(&self, edition: &str) -> bool {
        if !br_contracts::edition::EDITIONS.contains(&edition) {
            AgentLog::warn(&format!("setup edition '{edition}' ignored"));
            return true;
        }
        let patch = serde_json::json!({ "inference": { "edition": edition } });
        if let Some(err) = self.core.settings().try_update(&patch) {
            AgentLog::warn_err("setup edition", &err);
            return false;
        }
        *self
            .settings_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = self.core.settings().effective();
        AgentLog::info(&format!("edition {edition} (from Setup)"));
        true
    }

    /// 0.4.6 A4 (F7): the speech detector and this PC's Whisper model are fully installed. An
    /// unreadable catalog does not block (same as `text_models_missing`).
    pub fn audio_models_ready(&self) -> bool {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return true;
        };
        let live = self.core.settings().effective();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live);
        let needed = crate::host::models::audio_components(&live);
        let ok = crate::host::models::audio_models_ready_in(
            &br_fetch::installed_state(&models_dir, &catalog),
            &needed,
        );
        self.audio_models_ok.store(ok, Ordering::Release);
        self.audio_models_checked_at.store(tick_count64(), Ordering::Release);
        ok
    }

    /// Text-recognition model components that are not fully installed: `ocr`, and `ner` while
    /// name or address redaction is on (0.4.3 OCR Retry).
    fn text_models_missing(&self) -> Vec<String> {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return Vec::new();
        };
        // Sweep 10 M13: the settings the agent runs with (Lite turns name redaction off), and
        // the Windows OCR engine needs no OCR model.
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

    /// Sweep 10 R1: in Full, screens Lite stored without a vector (no text) get embedded by the
    /// image model. Runs at store open and after a switch to Full.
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

    /// Deletes models the edition no longer uses (plan 0.4.2 item 9). The worker is stopped
    /// first so no file is open; it starts again on the next request. A failure is retried at
    /// the next agent start.
    pub fn prune_stale_models(&self) {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        let stored = self.core.settings().current();
        let edition = br_contracts::Edition::parse(&stored.inference.edition);
        let models_dir = DataPaths::models_dir(&self.opt.home, &stored);
        // 0.4.3: what the last benchmark and loads showed this PC does not use, and what earlier
        // versions left behind.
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

    /// 0.4.6 S8 (decision S-Q3): the edition whose model set to download in the background,
    /// when the edition was switched outside the app and the old edition's models stay because
    /// the new set is incomplete. Once per edition per agent run (an offline download ends Ok
    /// too); `None` while a model or update download runs. Logs one line either way.
    fn edition_download_target(&self) -> Option<&'static str> {
        static TRIED: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
        let Ok((catalog, _)) = self.effective_catalog() else {
            return None;
        };
        let stored = self.core.settings().current();
        let edition = br_contracts::Edition::parse(&stored.inference.edition);
        let models_dir = DataPaths::models_dir(&self.opt.home, &stored);
        if !crate::host::models::edition_set_pending(&models_dir, &catalog, edition) {
            return None;
        }
        let target = edition.as_str();
        if self.models_downloading.load(Ordering::Acquire)
            || self.update_downloading.load(Ordering::Acquire)
        {
            AgentLog::info(&format!(
                "edition {target}: model set incomplete, a download is running; not fetching now"
            ));
            return None;
        }
        let mut tried = TRIED.lock().unwrap_or_else(|e| e.into_inner());
        if tried.contains(&target) {
            return None;
        }
        tried.push(target);
        AgentLog::info(&format!("edition {target}: model set incomplete, fetching it"));
        Some(target)
    }

    /// 0.4.6 S8: downloads the edition's model set quietly; on success the download prunes the
    /// other edition's models ([`Self::prune_stale_models`]).
    fn download_edition_set(&self, target: &str) {
        match self.models_download(target, &mut |_| {}, &CancelToken::none()) {
            Ok(()) => AgentLog::info(&format!("edition {target}: model set fetched")),
            Err(e) => AgentLog::warn(&format!("edition {target}: model set not fetched: {e}")),
        }
    }

    /// 0.4.3 post-benchmark pruning. SigLIP 2 goes when the benchmark (`cache\device.json`)
    /// chose another model; of the NSFW classifier and OCR, the graphs and dictionaries the
    /// worker did not load (`cache\models-used.json`) go. Each is written to `selection.json`
    /// so no download brings it back unasked; when the worker later wants one, the Models page
    /// offers it. Then [`Self::tidy_models`] deletes.
    /// 0.4.6 X1g: downloads `nsfw-filter` (when `privacy.nsfwFilter` is on and incomplete) and
    /// any missing `manifest.json` / `nsfw_head.*.onnx` updates for `embeddinggemma-2`.
    /// Returns `true` when nothing is needed or all required downloads succeeded.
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
            && states.get(br_contracts::nsfw::FILTER_COMPONENT)
                != Some(&br_fetch::ComponentState::Complete)
        {
            targets.push(br_contracts::nsfw::FILTER_COMPONENT);
        }
        if states.get("embeddinggemma-2") == Some(&br_fetch::ComponentState::Partial)
            && let Some(comp) = catalog.component("embeddinggemma-2")
        {
            let sel = br_fetch::Selection::load(&models_dir);
            let comp_dir = models_dir.join("embeddinggemma-2");
            let wanted: Vec<&str> = comp
                .files
                .iter()
                .filter(|f| sel.wants_file("embeddinggemma-2", f))
                .map(|f| f.path.as_str())
                .filter(|p| !comp_dir.join(p).is_file())
                .collect();
            let only_head_or_manifest = !wanted.is_empty()
                && wanted
                    .iter()
                    .all(|p| *p == "manifest.json" || p.starts_with("nsfw_head."));
            if only_head_or_manifest {
                targets.push("embeddinggemma-2");
            }
        }
        if targets.is_empty() {
            return true;
        }
        AgentLog::info(&format!(
            "models: fetching explicit-image filter models: {}",
            targets.join(", ")
        ));
        let mut all_ok = true;
        for id in targets {
            match self.models_download(id, &mut |_| {}, &self.cts.token()) {
                Ok(()) => AgentLog::info(&format!("models: {id} fetched")),
                Err(e) => {
                    AgentLog::warn(&format!("models: {id} not fetched: {e}"));
                    all_ok = false;
                }
            }
        }
        all_ok
    }

    fn run_nsfw_model_fetch(&self) {
        let ct = self.cts.token();
        if ct.is_cancelled() || self.fetch_nsfw_models() {
            return;
        }
        for mins in [1u64, 5, 15] {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(mins * 60);
            while std::time::Instant::now() < deadline {
                if ct.is_cancelled() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            if !self.core.settings().current().capture.enabled {
                return;
            }
            if self.fetch_nsfw_models() {
                return;
            }
        }
    }

    /// 0.4.5 (D1): with OCR installed, downloads the recognisers missing from its folder
    /// (verified files are skipped). Quiet: no UI stream, a log line either way.
    pub fn fetch_missing_ocr_scripts(&self) {
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        let live = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live);
        let ocr_dir = models_dir.join("ocr");
        let Some(comp) = catalog.component("ocr") else {
            return;
        };
        if !ocr_dir.join("manifest.json").is_file() {
            return;
        }
        let missing: Vec<&str> = comp
            .files
            .iter()
            .map(|f| f.path.as_str())
            .filter(|p| !ocr_dir.join(p).is_file())
            .collect();
        if missing.is_empty() {
            return;
        }
        AgentLog::info(&format!("models: fetching OCR recognisers: {}", missing.join(", ")));
        match self.models_download("ocr", &mut |_| {}, &CancelToken::none()) {
            Ok(()) => AgentLog::info("models: OCR recognisers fetched"),
            Err(e) => AgentLog::warn(&format!("models: OCR recognisers not fetched: {e}")),
        }
    }

    /// Checks `models-needed.json` and, if the worker reported missing `ocr` files that are
    /// allowed for automatic download and not yet attempted in this agent run, marks that set
    /// as tried and returns it.
    fn plan_auto_fetch_ocr(&self) -> Option<Vec<String>> {
        let needed_path = DataPaths::models_needed(&self.opt.home);
        if !needed_path.is_file() {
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
        let files = crate::host::models::auto_fetch_ocr(
            &raw_needed,
            &catalog,
            lite,
            downloading,
            applying,
            &tried,
        )?;
        let mut ocr_only = br_contracts::ModelFileList::default();
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        ocr_only.add("ocr", &refs);
        if crate::host::models::needed_models(&models_dir, &catalog, &ocr_only).is_empty() {
            return None;
        }
        tried.insert(files.clone());
        Some(files)
    }

    /// Downloads only the reported missing `ocr` files through the same path as
    /// `models_download("needed")`, leaving other components in `models-needed.json` untouched.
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
        {
            let used_path = DataPaths::models_used(&self.opt.home);
            let mut used = br_contracts::ModelFileList::load(&used_path);
            if used.components.remove("ocr").is_some()
                && let Err(e) = used.save(&used_path)
            {
                AgentLog::warn(&format!("models-used.json: {e}"));
            }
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
        };
        let ct = self.cts.token();
        let res = crate::host::models::download_models(&ctx, "needed", &mut |_| {}, &ct, || {
            if let Some(ref hook) = *self
                .on_worker_restart_for_test
                .lock()
                .unwrap_or_else(|e| e.into_inner())
            {
                hook("models");
            }
            self.supervisor.request_restart("models");
        });
        if let Err(e) = res {
            AgentLog::warn(&format!("models: auto-download ocr failed: {e}"));
            return;
        }

        let mut ocr_only = br_contracts::ModelFileList::default();
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        ocr_only.add("ocr", &refs);
        if crate::host::models::needed_models(&models_dir, &catalog, &ocr_only).is_empty() {
            let mut current = br_contracts::ModelFileList::load(&needed_path);
            if let Some(set) = current.components.get_mut("ocr") {
                for f in files {
                    set.remove(f);
                }
                if set.is_empty() {
                    current.components.remove("ocr");
                }
            }
            if current.is_empty() {
                let _ = std::fs::remove_file(&needed_path);
            } else if let Err(e) = current.save(&needed_path) {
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
    pub fn auto_fetch_ocr_now_for_test(&self) -> bool {
        let Some(files) = self.plan_auto_fetch_ocr() else {
            return false;
        };
        self.download_needed_ocr(&files);
        true
    }

    /// 0.4.5-beta.part2: which of the OCR choice files this PC keeps for the settings `s`.
    /// 0.4.6 S7: the wanted recogniser counts as ready only once the worker loaded it
    /// (`cache\models-used.json`); until then the previous recogniser stays on disk too.
    fn ocr_keep(&self, models_dir: &std::path::Path, s: &Settings) -> Vec<&'static str> {
        static HW: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
        let &(intel_npu, intel_gpu) = HW.get_or_init(|| {
            let gpu = crate::host::hardware_probe::HardwareProbe::probe_gpus()
                .iter()
                .any(|g| g.vendor.eq_ignore_ascii_case("intel"));
            (crate::host::hardware_probe::HardwareProbe::probe_npu().is_some(), gpu)
        });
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
        br_contracts::ocr_models::keep_files(&s.ocr.model, lite, &wanted, |f| {
            let rec_wanted = wanted.contains(&f) && f != model.dict();
            dir.join(f).is_file()
                && (!rec_wanted || loaded.is_some_and(|l| l.is_empty() || l.contains(f)))
        })
    }

    /// Which of the NER model variant files this PC keeps for the settings `s`. A file counts as
    /// on disk only when its size matches the catalog entry for `ner/<file>` (so an older stock
    /// `model.onnx` on an upgrade does not cause a CPU PC to keep and re-download the new one).
    fn ner_keep(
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
        br_contracts::ner_models::keep_files(on_cpu, |f| {
            let Some(expected) = comp
                .and_then(|c| c.files.iter().find(|cf| cf.path == f))
                .map(|cf| cf.size)
            else {
                return false;
            };
            std::fs::metadata(dir.join(f))
                .map(|m| m.is_file() && m.len() == expected)
                .unwrap_or(false)
        })
    }

    fn embedding_keep(
        models_dir: &std::path::Path,
        catalog: &br_fetch::Catalog,
        s: &Settings,
        lite: bool,
        chosen_after_bench: Option<br_contracts::embedding_models::EmbeddingPrecision>,
    ) -> Option<(&'static str, Vec<&'static str>)> {
        let comp_id = if lite {
            br_contracts::embedding_models::COMPONENT_LITE
        } else {
            br_contracts::embedding_models::COMPONENT_FULL
        };
        let comp = catalog.component(comp_id)?;
        // Only apply precision selection when the catalog ships the multi-precision ONNX files.
        let has_precisions = comp.files.iter().any(|f| f.path == "text.fp16.onnx");
        if !has_precisions {
            return None;
        }
        let dir = models_dir.join(comp_id);
        let keep = br_contracts::embedding_models::keep_files(
            &s.inference.embedding_precision,
            lite,
            chosen_after_bench,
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

    /// 0.4.5-beta.part2: after an OCR, NER, or embedding precision setting change, writes the
    /// choices into `selection.json` and removes variant files no longer chosen. Serialized with
    /// `models_download` via `ocr_choice_gate` so a settings change right before or during
    /// `models download` never races `ModelsDirLock` or leaves the old variant behind.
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
            br_contracts::ocr_models::OcrModel::Original,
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
            me.on_settings_changed(self.core.settings().current());
        }
    }

    pub fn apply_ocr_choice(&self) {
        let gate = self
            .ocr_choice_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Ok((catalog, _)) = self.effective_catalog() else {
            return;
        };
        let s = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &s);
        let keep = self.ocr_keep(&models_dir, &s);
        let ner_keep = Self::ner_keep(&models_dir, &catalog, &s);
        let lite = s.inference.edition.trim() == "lite";
        let emb_keep = Self::embedding_keep(&models_dir, &catalog, &s, lite, None);
        if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
            sel.keep_only_in("ocr", &br_contracts::ocr_models::choice_files(), &keep);
            sel.keep_only_in("ner", &br_contracts::ner_models::choice_files(), &ner_keep);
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
        // 0.4.6 S7: the kept set still holds the previous recogniser (it reads until the new one
        // is on disk and loaded), so tidying first deletes nothing the worker reads with.
        self.tidy_models(&models_dir, &catalog);
        // Fetch the chosen recogniser now (not 90 s later through the worker's report); the
        // download refreshes `selection.json` and tidies again on success.
        let ocr_dir = models_dir.join("ocr");
        let missing: Vec<&str> =
            keep.iter().copied().filter(|f| !ocr_dir.join(f).is_file()).collect();
        drop(gate);
        if !missing.is_empty() && ocr_dir.join("manifest.json").is_file() {
            AgentLog::info(&format!("models: fetching chosen OCR files: {}", missing.join(", ")));
            match self.models_download("ocr", &mut |_| {}, &CancelToken::none()) {
                Ok(()) => AgentLog::info("models: chosen OCR files fetched"),
                Err(e) => AgentLog::warn(&format!("models: chosen OCR files not fetched: {e}")),
            }
        }
        if let Some(target) = self.edition_download_target() {
            self.download_edition_set(target);
        }
        self.refresh_ocr_installed();
    }

    /// 0.4.5-beta.part3.hf1: writes the NER variant this PC uses into `selection.json` when
    /// it holds no NER choice yet (an install upgraded from 0.4.5-beta.part2 or older). Only the
    /// NER entry changes and nothing is removed, so the embedding precision the benchmark pruned
    /// and the OCR choice stay as they are.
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
        let ner_keep = Self::ner_keep(&models_dir, &catalog, &s);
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
        let device_cache = DataPaths::device_cache(home);
        let device_cache_json = std::fs::read_to_string(&device_cache)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
        let chosen = device_cache_json
            .as_ref()
            .and_then(|v| v["chosen"]["model"].as_str().map(str::to_string));
        let chosen_precision = device_cache_json
            .as_ref()
            .and_then(|v| v["chosen"]["precision"].as_str())
            .and_then(br_contracts::embedding_models::EmbeddingPrecision::parse);
        // Sweep 13 N1: a benchmark older than the SigLIP 2 install never had SigLIP 2 to choose
        // (Setup's stage 2 writes device.json, then downloads SigLIP 2 on an NPU failure; a user
        // download comes later too), so it says nothing against keeping it.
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
        let ner_keep = Self::ner_keep(models_dir, catalog, &cur);
        let lite = cur.inference.edition.trim() == "lite";
        let emb_keep = Self::embedding_keep(models_dir, catalog, &cur, lite, chosen_precision);
        // Sweep 13 N12: changed under the selection lock (Setup may write it at the same time).
        let res = br_fetch::Selection::update(models_dir, |sel| {
            // 0.4.5-beta.part2: only the OCR recogniser `ocr.model`/`ocr.precision` choose, and
            // only the NER variant for the NER device setting.
            sel.keep_only_in(
                "ocr",
                &br_contracts::ocr_models::choice_files(),
                &ocr_keep,
            );
            sel.keep_only_in(
                "ner",
                &br_contracts::ner_models::choice_files(),
                &ner_keep,
            );
            if let Some((cid, ref files)) = emb_keep {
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
            // 0.4.5 (user decision D1) / 0.4.6 X1g: every OCR recogniser stays installed; only the
            // unused `nsfw-filter` CNN precision (`model.*.onnx`) is pruned once fetched.
            let nsfw_want = cur.privacy.nsfw_precision.trim();
            let nsfw_pending = matches!(nsfw_want, "fp32" | "fp16" | "int8")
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
                    let drop: Vec<String> = comp
                        .files
                        .iter()
                        .map(|f| f.path.clone())
                        .filter(|p| {
                            let fname = std::path::Path::new(p)
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(p.as_str());
                            fname.starts_with("model.") && p.ends_with(".onnx") && !files.contains(p)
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

    /// Deletes models of earlier versions and files `selection.json` leaves out, with the worker
    /// held stopped and the folder locked; nothing happens (no worker stop) when there is
    /// nothing to delete. A failure is retried at the next start.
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
    }

    /// Deletes model components with the worker held stopped and the models folder locked
    /// (sweep 10 L10: no worker restart and no download while the folders go).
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
        self.cts.cancel();
        {
            let (lock, cv) = &*self.timer_stop;
            let mut stop = lock.lock().unwrap_or_else(|e| e.into_inner());
            *stop = true;
            cv.notify_all();
        }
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
        if let Some(w) = self.window.lock().unwrap_or_else(|e| e.into_inner()).take() {
            w.dispose();
        }
        *self
            .settings_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self.purged_guard.lock().unwrap_or_else(|e| e.into_inner()) = None;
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
                pending: stats.pending_embeddings,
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
            user_paused: self.pause.has("user") || self.pause.has("ipc") || self.pause.has("mcp"),
            unlock_needs: None, // filled in by CommandProcessor for UI pipe
            pause_detail: if self.pause.has("keylost") {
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
                None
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
        // 0.4.2 item 7.4: the timeline marks the gap an MCP client leaves.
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
        // 0.4.6 A3: audio loss counts, one line per open source (counts only).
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
        // Only a window of the connected UI process may own the prompt.
        if client_pid > 0 && window_pid(hwnd) == Some(client_pid as u32) {
            *self.hello_owner.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd, client_pid));
        }
    }

    fn unlock_detailed(&self, ct: &CancelToken) -> HelloVerifyResult {
        let s = self.settings();
        if !br_contracts::developer::effective_require_unlock(&s) {
            self.gate.release_user_lock();
            // Sweep 12 Cc3: with no unlock required, the Unlock after a panic is what resumes.
            if !self.core.keys().needs_passphrase() {
                self.pause.clear("panic");
            }
            self.raise_status(true);
            return HelloVerifyResult::Verified;
        }
        let hwnd = self.hello_hwnd();
        let cancel_flag = Arc::new(AtomicBool::new(ct.is_cancelled()));
        let flag_cb = cancel_flag.clone();
        let _reg = ct.on_cancel(move || flag_cb.store(true, Ordering::Release));
        let res = self.core.keys().verify_user_detailed(
            hwnd,
            "Unlock BetterRecall to view your history",
            Some(&cancel_flag),
        );
        if res.is_verified() && !self.core.keys().needs_passphrase() {
            self.gate.open(s.security.unlock_timeout_min, ui_relock(&s));
            self.pause.clear("panic");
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
        self.core
            .keys()
            .verify_user_detailed(hwnd, message, Some(&cancel_flag))
    }

    fn notify_privacy(&self, title: &str, body: &str) {
        if let Some(win) = self
            .window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            win.notify(title, body);
        }
    }

    fn dismiss_privacy_restored_notice(&self) {
        *self
            .privacy_guard_notice
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn on_key_recovered(&self) {
        // The recovery code loaded the data key into RAM; open the store with it.
        match self.core.open_store_if_loaded(&self.cts.token()) {
            Ok(true) => {
                self.pause.clear("keylost");
                self.pause.clear("keylocked");
                self.pause.clear("storeerror");
                *self
                    .key_lost_detail
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                AgentLog::info("store open after recovery code");
                self.reconcile_settings_guard();
                self.maintenance();
                if let Some(sc) = self.scheduler() {
                    sc.signal();
                }
            }
            Ok(false) => {}
            Err(e) => AgentLog::warn_err("store open after recovery code failed", &e.to_string()),
        }
        self.raise_status(true);
    }

    fn on_warnings_changed(&self) {
        self.raise_status(true);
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
        // 0.4.4: sample every output again now (as turning text detection on does), so a screen
        // whose picture has not changed since the last failure is read again too.
        if let Some(c) = self.capture() {
            c.retry_all();
        }
        self.supervisor.clear_backoff();
        // A worker that failed to load a model keeps failing: restart it once idle (it starts
        // again on the next request), unless a model download is about to restart it anyway.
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
        // Sweep 12 Fc6 / 0.4.6 X1f: explicit-image filter without computing an embedding vector.
        let p = &s.privacy;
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
    ) -> br_core::ipc::mcp_gate::McpApprovalAnswer {
        let s = self.settings();
        let ui = crate::host::mcp_approval::FluentPromptUi {
            install_dir: &self.opt.install_dir,
            theme: &s.ui.theme,
            accent: &s.ui.catppuccin_accent,
        };
        let answer = self.mcp_prompter.ask(req, abandoned, Some(ui));
        AgentLog::info(&format!(
            "mcp: {} by {}: {answer:?}",
            req.tool,
            req.client.label()
        ));
        answer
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
        let s = self.settings();
        self.gate.open(s.security.unlock_timeout_min, ui_relock(&s));
        self.pause.clear("panic");
        self.raise_status(true);
    }

    fn lock(&self) {
        self.gate.lock_by_user();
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
        *self
            .settings_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = self.core.settings().effective();
        self.pause.clear("consent");
        self.raise_status(true);
    }

    fn save_replay(&self, ct: &CancelToken) -> Result<ReplayClip, AgentError> {
        // D2: refuse when replay is disabled
        if !self.settings().replay.enabled {
            return Err(AgentError::InvalidOperation(
                "Instant replay is off.".to_string(),
            ));
        }
        let capture = self
            .capture()
            .ok_or_else(|| AgentError::InvalidOperation("Replay is not running.".to_string()))?;
        let _guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        let replays = self.replays();
        let ts = Utc::now();
        let id = replays.unique_id(ts);
        let (path, encrypted) = replays.target_for(&id);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let sw = Instant::now();
        let duration_ms =
            replays.write_clip(&path, encrypted, |out| capture.save_replay(out), ct)?;
        let bytes = std::fs::metadata(&path)
            .map(|m| m.len() as i64)
            .unwrap_or(0);
        AgentLog::info(&format!(
            "replay saved: {duration_ms} ms, {} KiB, encrypted={encrypted}, {} ms",
            bytes / 1024,
            sw.elapsed().as_millis()
        ));
        if self.settings().replay.notify
            && let Some(win) = self
                .window
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        {
            self.balloon_click_home.store(false, Ordering::Release);
            win.notify(
                "Replay saved",
                &format!(
                    "Last {} s saved. Click to open the replay list.",
                    duration_ms / 1000
                ),
            );
        }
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

    fn delete_replay(&self, id: &str) -> Result<(), AgentError> {
        self.replays().delete(id)?;
        if let Some(st) = self.store()
            && let Err(e) = st.delete_replay_frames(id)
        {
            AgentLog::warn_err("replay frames delete", &e.to_string());
        }
        Ok(())
    }

    /// Tray menu Panic (one click): lock and delete the last `panicPurgeMinutes` at once.
    fn panic(&self) {
        let sw = Instant::now();
        self.panic_lock();
        let minutes = self.settings().privacy.panic_purge_minutes.max(0);
        let purged = self.panic_purge(minutes);
        AgentLog::info(&format!(
            "panic flush in {} ms, purged {purged} rows",
            sw.elapsed().as_millis()
        ));
        let text = if minutes > 0 {
            format!("Memory flushed, last {minutes} min deleted.")
        } else {
            "Memory flushed.".to_string()
        };
        self.panic_notify(&text);
        self.raise_status(true);
    }

    fn bench(&self, ct: &CancelToken) -> Result<BenchResult, AgentError> {
        let res = self.worker.bench(ct).map_err(|e| match e {
            WorkerError::Cancelled => AgentError::Cancelled,
            other => AgentError::Other(other.message().to_string()),
        })?;
        // 0.4.3: the benchmark wrote `cache\device.json`; prune what this PC does not use.
        self.prune_stale_models();
        let mut updated = self.current_bench().unwrap_or_else(|| BenchReport {
            ts: Utc::now(),
            took_ms: 0,
            hardware: br_contracts::HardwareInfo::default(),
            inference: None,
            encoders: Vec::new(),
            capture: None,
            search: None,
            recommendations: Vec::new(),
            cpu_threads: None,
        });
        updated.inference = Some(res.clone());
        self.apply_bench_report(updated);
        Ok(res)
    }

    fn bench_full(&self, ct: &CancelToken) -> Result<BenchReport, AgentError> {
        let capture = self
            .capture()
            .ok_or_else(|| AgentError::InvalidOperation("Capture is not running.".to_string()))?;
        // D1: recover poisoned bench_lock instead of rejecting every future benchmark as busy.
        let Some(_bench_guard) = crate::util::try_lock_recover(&self.bench_lock, "bench_lock")
        else {
            return Err(AgentError::InvalidOperation(
                "A benchmark is already running.".to_string(),
            ));
        };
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
        // 0.4.3: the benchmark wrote `cache\device.json`; prune what this PC does not use.
        self.prune_stale_models();
        self.apply_bench_report(report.clone());
        Ok(report)
    }

    fn models_list(&self) -> Result<ModelsList, AgentError> {
        let (catalog, _) = self.effective_catalog()?;
        let live_settings = self.core.settings().current();
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        // Sweep 9 E1: also busy while Setup downloads into the same folder.
        let downloading = self.models_downloading.load(Ordering::Acquire)
            || br_fetch::models_download_running(&models_dir);
        let needed = crate::host::models::needed_for_edition(
            br_contracts::ModelFileList::load(&DataPaths::models_needed(&self.opt.home)),
            &catalog,
            br_contracts::Edition::parse(&live_settings.inference.edition)
                == br_contracts::Edition::Lite,
        );
        Ok(crate::host::models::list_models(
            &models_dir,
            &catalog,
            downloading,
            &needed,
        ))
    }

    fn models_download(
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
        let (catalog, is_test) = self.effective_catalog()?;
        // B3: serialize with any in-flight `apply_ocr_choice` so `selection.json` and the
        // models folder lock never race, and read `live_settings` under the gate so the
        // download matches the final OCR choice. Skip when another download is already active
        // so `download_models` fails fast instead of blocking.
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
        // Sweep 10 M13: in Lite a single component outside the Lite set would be deleted again
        // at the next start; refuse it (whole sets stay allowed: the Full switch downloads
        // "full" after it saved the edition).
        if br_contracts::Edition::parse(&live_settings.inference.edition)
            == br_contracts::Edition::Lite
            && let Some(c) = catalog.component(target)
            && !c.sets.iter().any(|s| s == br_fetch::ModelSet::Lite.as_str())
        {
            return Err(AgentError::InvalidOperation(
                "Not in BetterRecall Lite.".to_string(),
            ));
        }
        let models_dir = DataPaths::models_dir(&self.opt.home, &live_settings);
        // 0.4.3: an explicit download takes what it names back into `selection.json`: a single
        // component wholly, `needed` the files the worker asked for. A set keeps what was pruned.
        let needed_path = DataPaths::models_needed(&self.opt.home);
        // Sweep 13 N4: Lite never fetches a "needed" model outside its set.
        let needed_list = crate::host::models::needed_for_edition(
            br_contracts::ModelFileList::load(&needed_path),
            &catalog,
            br_contracts::Edition::parse(&live_settings.inference.edition)
                == br_contracts::Edition::Lite,
        );
        let needed_ids: Vec<String> = if target.eq_ignore_ascii_case("needed") {
            crate::host::models::needed_models(&models_dir, &catalog, &needed_list)
                .into_iter()
                .map(|n| n.id)
                .collect()
        } else {
            Vec::new()
        };
        if target.eq_ignore_ascii_case("needed") && needed_ids.is_empty() {
            let _ = std::fs::remove_file(&needed_path);
            // Sweep 13 N19: nothing left to fetch still ends the stream, or the page spins.
            emit(ModelsProgress {
                phase: "done".to_string(),
                done_bytes: 0,
                total_bytes: 0,
                file: None,
                error: None,
            });
            return Ok(());
        }
        // Sweep 13 N12: changed under the selection lock.
        br_fetch::Selection::update(&models_dir, |sel| {
            if target.eq_ignore_ascii_case("needed") {
                for id in &needed_ids {
                    let files: Vec<String> = needed_list
                        .components
                        .get(id)
                        .map(|s| s.iter().cloned().collect())
                        .unwrap_or_default();
                    let whole =
                        files.is_empty() || !models_dir.join(id).join("manifest.json").is_file();
                    sel.include(&catalog, id, if whole { None } else { Some(&files) });
                }
            } else if catalog.component(target).is_some() {
                sel.include(&catalog, target, None);
            }
            // 0.4.5-beta.part2: a whole-component or set download brings only the OCR recogniser
            // and NER variant the settings choose (a "needed" download brings what the worker asked for).
            if !target.eq_ignore_ascii_case("needed") {
                sel.keep_only_in(
                    "ocr",
                    &br_contracts::ocr_models::choice_files(),
                    &self.ocr_keep(&models_dir, &live_settings),
                );
                sel.keep_only_in(
                    "ner",
                    &br_contracts::ner_models::choice_files(),
                    &Self::ner_keep(&models_dir, &catalog, &live_settings),
                );
                let lite = live_settings.inference.edition.trim() == "lite";
                if let Some((cid, ref files)) =
                    Self::embedding_keep(&models_dir, &catalog, &live_settings, lite, None)
                {
                    sel.keep_only_in(
                        cid,
                        &br_contracts::embedding_models::choice_files(lite),
                        files,
                    );
                }
            }
        })
        .map_err(|e| AgentError::Other(format!("selection.json: {e}")))?;
        // Sweep 13 N16: what the worker loaded before says nothing about files taken back in now;
        // without this an agent restart before the worker loads them prunes them again.
        {
            let used_path = DataPaths::models_used(&self.opt.home);
            let mut used = br_contracts::ModelFileList::load(&used_path);
            let taken: Vec<&str> = if target.eq_ignore_ascii_case("needed") {
                needed_ids.iter().map(String::as_str).collect()
            } else {
                vec![target]
            };
            let mut changed = false;
            for id in taken {
                changed |= used.components.remove(id).is_some();
            }
            if changed && let Err(e) = used.save(&used_path) {
                AgentLog::warn(&format!("models-used.json: {e}"));
            }
        }
        let ctx = crate::host::models::DownloadContext {
            models_dir: &models_dir,
            catalog: &catalog,
            fast_retries: is_test,
            downloading_flag: &self.models_downloading,
            update_downloading_flag: Some(&self.update_downloading),
            update_applying: Some(&|| self.updater.is_applying()),
            needed: Some(&needed_ids),
        };
        // Sweep 11: the UI reads the model list as soon as it sees "done", so "done" is held back
        // until the edition prune below has run (the Models page showed pruned models before).
        let mut held_done: Option<ModelsProgress> = None;
        let res = {
            let mut relay = |p: ModelsProgress| {
                if p.phase == "done" {
                    held_done = Some(p);
                } else {
                    emit(p);
                }
            };
            crate::host::models::download_models(&ctx, target, &mut relay, ct, || {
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
        // An offline or cancelled download also ends Ok: the list goes only once all of it is in.
        if target.eq_ignore_ascii_case("needed")
            && crate::host::models::needed_models(&models_dir, &catalog, &needed_list).is_empty()
        {
            let _ = std::fs::remove_file(&needed_path);
        }
        if res.is_ok() {
            // An edition switch deletes the other edition's models once its own set is in.
            if ["lite", "full"].iter().any(|t| target.eq_ignore_ascii_case(t)) {
                self.prune_stale_models();
            } else if target.eq_ignore_ascii_case("ocr") {
                // B3: refresh selection.json now that the chosen recogniser is on disk, then
                // prune the previous recogniser before reporting "done".
                let cur = self.core.settings().current();
                let keep = self.ocr_keep(&models_dir, &cur);
                if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
                    sel.keep_only_in("ocr", &br_contracts::ocr_models::choice_files(), &keep);
                }) {
                    AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
                }
                self.tidy_models(&models_dir, &catalog);
            } else if target.eq_ignore_ascii_case("ner") {
                // Refresh selection.json now that the chosen NER variant is on disk, then prune
                // the previous variant before reporting "done".
                let cur = self.core.settings().current();
                let keep = Self::ner_keep(&models_dir, &catalog, &cur);
                if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
                    sel.keep_only_in("ner", &br_contracts::ner_models::choice_files(), &keep);
                }) {
                    AgentLog::warn(&format!("models: saving selection.json failed: {e}"));
                }
                self.tidy_models(&models_dir, &catalog);
            } else if target.eq_ignore_ascii_case(br_contracts::embedding_models::COMPONENT_FULL)
                || target.eq_ignore_ascii_case(br_contracts::embedding_models::COMPONENT_LITE)
            {
                let cur = self.core.settings().current();
                let lite = target.eq_ignore_ascii_case(br_contracts::embedding_models::COMPONENT_LITE);
                if let Some((cid, ref keep)) =
                    Self::embedding_keep(&models_dir, &catalog, &cur, lite, None)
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
        res?;
        self.refresh_ocr_installed();
        Ok(())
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
            Ok(()) => AgentLog::info(&format!("models remove: {id}")),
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
            let _ = self.update_status();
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

/// Runs `f` on its own thread and waits at most `limit`, like C# `Task.Run(f).Wait(limit)`: logoff and quit must not
/// wait on a stuck step, which keeps running and is logged.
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

/// The UI relock timers from settings (0.4.3).
fn ui_relock(s: &br_contracts::Settings) -> UiRelock {
    UiRelock {
        foreground_min: s.security.foreground_relock_min,
        background_min: s.security.background_relock_min,
    }
}

/// 0.4.4: process id of a window's thread, `None` for no window.
fn window_pid(hwnd: isize) -> Option<u32> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if hwnd == 0 {
        return None;
    }
    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut std::ffi::c_void), Some(&mut pid)) };
    (tid != 0 && pid != 0).then_some(pid)
}

/// 0.4.4: the window is shown and not minimized.
fn window_shown(hwnd: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    let h = HWND(hwnd as *mut std::ffi::c_void);
    unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() }
}

/// 0.4.4: the Hello prompt's owner: the UI's reported window while `ui_pid_of` still finds it in
/// the UI's process, otherwise `own`. Pure.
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

/// True when any on-screen text redaction rule is on, so privacy fails closed and drops keyframes
/// while OCR is failing.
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

/// Warning code for OCR failure: `"ocr-failing-dropping"` when keyframes are dropped to protect
/// privacy, `"ocr-failing"` when keyframes are still saved without text.
pub fn ocr_failure_warning_code(s: &Settings) -> &'static str {
    if ocr_failure_drops_keyframes(s) {
        "ocr-failing-dropping"
    } else {
        "ocr-failing"
    }
}

/// Minimum interval between repeated tray balloons while `ocr-failing-dropping` persists.
pub const OCR_DROP_BALLOON_REPEAT: Duration = Duration::from_secs(6 * 3600);

/// True when Windows is in a fullscreen, presentation, busy, or quiet-time state where tray
/// balloons should wait.
pub fn is_balloon_quiet_state(state: UserNotificationState) -> bool {
    matches!(
        state,
        UserNotificationState::Busy
            | UserNotificationState::FullscreenD3D
            | UserNotificationState::Presentation
            | UserNotificationState::QuietTime
    )
}

/// Result of one pure OCR-dropping tray balloon step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OcrDropBalloonDecision {
    pub show: bool,
    pub next_was_failing: bool,
    pub next_last_shown: Option<Instant>,
}

/// Pure edge + 6-hour repeat state transition for the `ocr-failing-dropping` tray balloon.
pub fn ocr_drop_balloon_step(
    now: Instant,
    last_shown: Option<Instant>,
    currently_failing: bool,
    was_failing: bool,
    quiet: bool,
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
    if due && !quiet {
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

/// 0.4.6 C4: decision returned by [`capture_stall_balloon_step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureStallBalloonDecision {
    pub show: bool,
    pub next_was_shown: bool,
    pub next_stalled_since: Option<Instant>,
}

/// 0.4.6 C4 (C-Q3): shows a tray balloon once per stall episode after 60 s of no images. Pure.
pub fn capture_stall_balloon_step(
    now: Instant,
    stalled_since: Option<Instant>,
    was_shown: bool,
    currently_stalled: bool,
    quiet: bool,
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
    if due && !was_shown && !quiet {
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
    fn ocr_failure_dropping_vs_without_text_follows_redaction_flags() {
        let base = settings_no_redact();
        assert!(!ocr_failure_drops_keyframes(&base));
        assert_eq!(ocr_failure_warning_code(&base), "ocr-failing");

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
        }
    }

    #[test]
    fn ocr_drop_balloon_edge_six_hour_repeat_reset_and_quiet() {
        let t0 = Instant::now();

        // Quiet on rising edge: suppressed and keeps was_failing=false so it fires once quiet ends.
        let d0 = ocr_drop_balloon_step(t0, None, true, false, true);
        assert!(!d0.show);
        assert!(!d0.next_was_failing);
        assert_eq!(d0.next_last_shown, None);

        // Rising edge when not quiet: fires immediately.
        let t1 = t0 + Duration::from_secs(15);
        let d1 = ocr_drop_balloon_step(t1, d0.next_last_shown, true, d0.next_was_failing, false);
        assert!(d1.show);
        assert!(d1.next_was_failing);
        assert_eq!(d1.next_last_shown, Some(t1));

        // Still failing before 6 hours: does not repeat.
        let t2 = t1 + OCR_DROP_BALLOON_REPEAT - Duration::from_secs(1);
        let d2 = ocr_drop_balloon_step(t2, d1.next_last_shown, true, d1.next_was_failing, false);
        assert!(!d2.show);
        assert!(d2.next_was_failing);
        assert_eq!(d2.next_last_shown, Some(t1));

        // At 6 hours while quiet: deferred, keeping old last_shown.
        let t3 = t1 + OCR_DROP_BALLOON_REPEAT;
        let d3 = ocr_drop_balloon_step(t3, d2.next_last_shown, true, d2.next_was_failing, true);
        assert!(!d3.show);
        assert!(d3.next_was_failing);
        assert_eq!(d3.next_last_shown, Some(t1));

        // Quiet ends: repeat fires and updates last_shown.
        let t4 = t3 + Duration::from_secs(60);
        let d4 = ocr_drop_balloon_step(t4, d3.next_last_shown, true, d3.next_was_failing, false);
        assert!(d4.show);
        assert!(d4.next_was_failing);
        assert_eq!(d4.next_last_shown, Some(t4));

        // Clears (or paused / OCR off): resets state so a subsequent failure alerts immediately.
        let t5 = t4 + Duration::from_secs(30);
        let d5 = ocr_drop_balloon_step(t5, d4.next_last_shown, false, d4.next_was_failing, false);
        assert!(!d5.show);
        assert!(!d5.next_was_failing);
        assert_eq!(d5.next_last_shown, None);

        let t6 = t5 + Duration::from_secs(30);
        let d6 = ocr_drop_balloon_step(t6, d5.next_last_shown, true, d5.next_was_failing, false);
        assert!(d6.show);
        assert!(d6.next_was_failing);
        assert_eq!(d6.next_last_shown, Some(t6));
    }

    #[test]
    fn balloon_quiet_state_matches_fullscreen_and_dnd_states() {
        assert!(is_balloon_quiet_state(UserNotificationState::Busy));
        assert!(is_balloon_quiet_state(UserNotificationState::FullscreenD3D));
        assert!(is_balloon_quiet_state(UserNotificationState::Presentation));
        assert!(is_balloon_quiet_state(UserNotificationState::QuietTime));
        assert!(!is_balloon_quiet_state(UserNotificationState::AcceptsNotifications));
        assert!(!is_balloon_quiet_state(UserNotificationState::NotPresent));
        assert!(!is_balloon_quiet_state(UserNotificationState::Unknown));
        assert!(!is_balloon_quiet_state(UserNotificationState::App));
    }
}
