// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Per-output DXGI Desktop Duplication thread.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Resource,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutput5, IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONULL, MonitorFromPoint};
use windows::Win32::System::Memory::{VirtualLock, VirtualUnlock};
use windows::Win32::System::Performance::QueryPerformanceFrequency;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, GetThreadDesktop, HDESK,
    OpenInputDesktop, SetThreadDesktop,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Graphics::SizeInt32;
use windows::core::Interface;
use zeroize::Zeroize;

use crate::capture::change_gate::ChangeGate;
use crate::capture::gpu_devices::{
    AdapterCandidate, GpuDevice, GpuDeviceCache, GpuDevices, OutputInfo, candidate_adapters,
    output_matches_dxgi,
};
use crate::capture::keyframe_pipeline::KeyframePipeline;
use crate::capture::monitor_selection::MonitorSelection;
use crate::capture::output_rotation::OutputRotation;
use crate::capture::video_scaler::{VideoScaler, VideoScalerError, VideoScalerParams};
use crate::capture::wgc_borderless::{Borderless, BorderlessGate, BorderlessGateOps};
use crate::capture::wgc_capture::WgcCapture;
use crate::native::{Rect, qpc, tick_count64};
use crate::util::{AgentLog, HighResTimer, RetryBackoff};

#[derive(Debug, Clone)]
pub struct KeyframeRequest {
    pub ts: DateTime<Utc>,
    pub app: String,
    pub exe_path: String,
    pub title: String,
    pub context: String,
    pub force: bool,
    pub max_width: i32,
    pub dirty_min_percent: f64,
    pub site: String,
    pub keyframe: bool,
    pub replay_sample: bool,
    pub trigger: bool,
    pub secrets: Option<Vec<Rect>>,
    pub bounds: Rect,
    pub mask_only: bool,
    pub bench: bool,
    pub foreground: bool,
}

pub struct KeyframeGrab {
    pub monitor: i32,
    pub request: KeyframeRequest,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pixels: Vec<u8>,
    pub grab_ticks: i64,
    live_counter: Option<Arc<AtomicI64>>,
    locked: bool,
}

impl KeyframeGrab {
    pub fn alloc(monitor: i32, request: KeyframeRequest, w: i32, h: i32, grab_ticks: i64) -> Self {
        let stamp = if grab_ticks <= 0 {
            KeyframePipeline::next_stamp()
        } else {
            grab_ticks
        };
        let stride = w * 4;
        Self {
            monitor,
            request,
            width: w,
            height: h,
            stride,
            pixels: vec![0u8; (stride as usize) * (h as usize)],
            grab_ticks: stamp,
            live_counter: None,
            locked: false,
        }
    }

    pub fn with_live_counter(mut self, counter: Arc<AtomicI64>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        self.live_counter = Some(counter);
        self
    }

    pub fn lock_pixels(&mut self) -> bool {
        if self.locked || self.pixels.is_empty() {
            return self.locked;
        }
        // PRIVACY: pin raw unredacted screen pixels in RAM so Windows cannot page them to disk.
        // SAFETY: `self.pixels` is a live, non-empty heap allocation valid for `self.pixels.len()` bytes.
        let ok = unsafe {
            VirtualLock(
                self.pixels.as_ptr().cast::<c_void>(),
                self.pixels.len(),
            )
        }
        .is_ok();
        if ok {
            self.locked = true;
        }
        ok
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }
}

impl Drop for KeyframeGrab {
    fn drop(&mut self) {
        let ptr = self.pixels.as_ptr();
        let len = self.pixels.len();
        // PRIVACY: zeroize raw screen pixels before unlocking and freeing the buffer.
        self.pixels.zeroize();
        if self.locked && len > 0 {
            // SAFETY: `ptr` and `len` match the preceding `VirtualLock` call and the backing buffer is still live during `drop`.
            unsafe {
                let _ = VirtualUnlock(ptr.cast::<c_void>(), len);
            }
        }
        if let Some(ref c) = self.live_counter {
            c.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

pub struct DirtyMapper;

impl DirtyMapper {
    pub const fn is_empty(r: Rect) -> bool {
        r.right <= r.left || r.bottom <= r.top
    }

    pub const fn union(a: Rect, b: Rect) -> Rect {
        if Self::is_empty(a) {
            return b;
        }
        if Self::is_empty(b) {
            return a;
        }
        let left = if a.left < b.left { a.left } else { b.left };
        let top = if a.top < b.top { a.top } else { b.top };
        let right = if a.right > b.right { a.right } else { b.right };
        let bottom = if a.bottom > b.bottom {
            a.bottom
        } else {
            b.bottom
        };
        Rect::new(left, top, right, bottom)
    }
}

pub struct FramePacer {
    fps: i32,
    frequency: i64,
    base: i64,
    index: i64,
}

impl FramePacer {
    pub fn new(fps: i32, frequency: i64) -> Self {
        Self {
            fps,
            frequency,
            base: 0,
            index: 0,
        }
    }

    pub fn base(&self) -> i64 {
        self.base
    }

    pub fn next_deadline(&self) -> i64 {
        self.base + ((self.index as i128) * (self.frequency as i128) / (self.fps as i128)) as i64
    }

    pub fn reset(&mut self, now: i64) {
        self.base = now;
        self.index = 0;
    }

    pub fn try_tick(&mut self, now: i64) -> Option<i64> {
        if self.base == 0 {
            self.reset(now);
        }
        let next = self.next_deadline();
        if now < next {
            return None;
        }
        if now - next > 4 * self.frequency / self.fps as i64 {
            self.reset(now);
        }
        let pts = Self::to_hundred_ns(self.base, self.frequency)
            + (((self.index as i128) * 20_000_000 + (self.fps as i128)) / (2 * self.fps as i128))
                as i64;
        self.index += 1;
        Some(pts)
    }

    pub fn to_hundred_ns(ticks: i64, frequency: i64) -> i64 {
        ((ticks as i128) * 10_000_000 / (frequency as i128)) as i64
    }
}

pub type GrabCallback = Arc<dyn Fn(KeyframeGrab) + Send + Sync>;

pub type ChangeCallback = Arc<dyn Fn(i32, Option<DateTime<Utc>>) + Send + Sync>;

pub type GrabCheck = Arc<dyn Fn() -> bool + Send + Sync>;

struct QueuedKeyframe {
    req: KeyframeRequest,
    check: Option<GrabCheck>,
}

type TestLoopFn = Box<dyn FnOnce(Arc<AtomicBool>) + Send>;

struct SharedCapture {
    info: OutputInfo,
    devices: Arc<GpuDeviceCache>,
    on_grab: GrabCallback,
    on_change: OnceLock<ChangeCallback>,
    stop: Arc<AtomicBool>,
    exited: (Mutex<bool>, Condvar),
    test_loop: Mutex<Option<TestLoopFn>>,
    pending_keyframe: Mutex<Option<QueuedKeyframe>>,
    retry_keyframe: AtomicBool,
    replay_poll_fps: AtomicI32,
    grab_override: Mutex<Option<GrabCallback>>,
    state: Mutex<String>,
    feed_dirty: Mutex<Rect>,
    dev_shared: Mutex<Option<Arc<GpuDevice>>>,
    latest_shared: Mutex<Option<ID3D11Texture2D>>,
    picture_current: AtomicBool,
    src_w: AtomicI32,
    src_h: AtomicI32,
    rotation: AtomicI32,
    feed_generation: AtomicI32,
    disposed: AtomicBool,
    acquire_count: AtomicU64,
    frame_count: AtomicU64,
    access_lost: AtomicU64,
    grab_ticks: AtomicU64,
    grab_count: AtomicU64,
    skipped_no_change: AtomicU64,
    panic_epoch: AtomicU64,
    barren_streak: AtomicI32,
    down_since: AtomicI64,
    retry_now: AtomicBool,
    last_hr: AtomicI32,
    last_reason: AtomicU8,
    fail_count: AtomicU64,
    backend: AtomicU8,
    effective_luid: AtomicI64,
    display_luid: AtomicI64,
    needs_rescan: AtomicBool,
    adapter_memo: Arc<Mutex<HashMap<String, i64>>>,
    drop_panic: AtomicU64,
    drop_device_changed: AtomicU64,
    drop_map_failed: AtomicU64,
    drop_rotation_blocked: AtomicU64,
    drop_bench_orphan: AtomicU64,
    drop_guard: AtomicU64,
    wgc_blocked: AtomicU8,
    wgc_failed: AtomicBool,
    borderless: Option<Arc<dyn BorderlessGateOps>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Duplication,
    Wgc,
}

pub const WGC_AFTER_UNSUPPORTED: i32 = 3;
pub const WGC_AFTER_NO_FIRST_FRAME_MS: i64 = 10_000;
pub const WGC_AFTER_BARREN: i32 = 10;
pub const TRIAL_LOSSES: i32 = 3;
pub const WGC_TRIAL_FIRST_MS: i64 = 10 * 60_000;
const WGC_TRIAL_MAX_MS: i64 = 160 * 60_000;

pub const fn counted_losses(barren_streak: i32, trial: bool) -> i32 {
    if trial && barren_streak >= TRIAL_LOSSES && barren_streak < WGC_AFTER_BARREN {
        WGC_AFTER_BARREN
    } else {
        barren_streak
    }
}

pub const fn duplication_trial_due(from_count_at: i64, now: i64, wait_ms: i64, asked: bool) -> bool {
    from_count_at > 0 && (asked || now - from_count_at >= wait_ms)
}

pub const fn next_trial_wait(wait_ms: i64) -> i64 {
    if wait_ms * 2 > WGC_TRIAL_MAX_MS {
        WGC_TRIAL_MAX_MS
    } else {
        wait_ms * 2
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchInput {
    pub kind: BackendKind,
    pub unsupported_streak: i32,
    pub h1_exhausted: bool,
    pub dup_up: bool,
    pub up_ms: i64,
    pub frames_since_up: u64,
    pub barren_streak: i32,
    pub wgc_supported: bool,
    pub wgc_failed: bool,
    pub borderless: Borderless,
}

pub const fn wgc_wanted(i: &SwitchInput) -> bool {
    matches!(i.kind, BackendKind::Duplication)
        && i.wgc_supported
        && !i.wgc_failed
        && ((i.unsupported_streak >= WGC_AFTER_UNSUPPORTED && i.h1_exhausted)
            || (i.dup_up && i.frames_since_up == 0 && i.up_ms >= WGC_AFTER_NO_FIRST_FRAME_MS)
            || i.barren_streak >= WGC_AFTER_BARREN)
}

pub const fn next_backend(i: &SwitchInput) -> BackendKind {
    if wgc_wanted(i) && matches!(i.borderless, Borderless::Allowed) {
        BackendKind::Wgc
    } else {
        i.kind
    }
}

pub const fn wgc_must_stop(kind: BackendKind, borderless: Borderless) -> bool {
    matches!(kind, BackendKind::Wgc) && !matches!(borderless, Borderless::Allowed)
}

pub fn apply_switch_decision(
    input: &mut SwitchInput,
    gate: Option<&dyn BorderlessGateOps>,
    requested: &mut bool,
) -> (BackendKind, u8) {
    if !wgc_wanted(input) {
        return (input.kind, 0);
    }
    let Some(g) = gate else {
        return (input.kind, 0);
    };
    if !*requested {
        *requested = true;
        g.ensure_watching();
        g.evaluate();
    }
    let b = g.state();
    input.borderless = b;
    let next = next_backend(input);
    let blocked = if matches!(next, BackendKind::Wgc) {
        0
    } else {
        b.as_blocked_u8()
    };
    (next, blocked)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DownReason {
    None = 0,
    AdapterGone = 1,
    OutputGone = 2,
    Unsupported = 3,
    AccessDenied = 4,
    Device = 5,
    Hr = 6,
    Setup = 7,
    WgcFailed = 8,
    NoOutputs = 9,
    BorderRequired = 10,
}

impl DownReason {
    pub const HR_UNSUPPORTED: i32 = 0x887A_0004_u32 as i32;
    pub const HR_ACCESS_DENIED: i32 = 0x8007_0005_u32 as i32;

    pub const fn from_hr(hr: i32) -> Self {
        if hr == Self::HR_UNSUPPORTED {
            Self::Unsupported
        } else if hr == Self::HR_ACCESS_DENIED {
            Self::AccessDenied
        } else {
            Self::Hr
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::AdapterGone,
            2 => Self::OutputGone,
            3 => Self::Unsupported,
            4 => Self::AccessDenied,
            5 => Self::Device,
            6 => Self::Hr,
            7 => Self::Setup,
            8 => Self::WgcFailed,
            9 => Self::NoOutputs,
            10 => Self::BorderRequired,
            _ => Self::None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::AdapterGone => "adapter gone",
            Self::OutputGone => "output gone",
            Self::Unsupported => "desktop duplication unsupported",
            Self::AccessDenied => "access denied",
            Self::Device => "GPU device failed",
            Self::Hr => "error",
            Self::Setup => "frame setup failed",
            Self::WgcFailed => "Windows.Graphics.Capture failed",
            Self::NoOutputs => "no screens",
            Self::BorderRequired => "border required",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureFailure {
    pub reason: DownReason,
    pub hr: i32,
    pub detail: String,
}

impl CaptureFailure {
    pub fn new(reason: DownReason, detail: impl Into<String>) -> Self {
        Self {
            reason,
            hr: 0,
            detail: detail.into(),
        }
    }

    pub fn from_error(e: &windows::core::Error) -> Self {
        let hr = e.code().0;
        Self {
            reason: DownReason::from_hr(hr),
            hr,
            detail: format!("0x{:08X}", hr as u32),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownLog {
    Error,
    Debug,
    Silent,
}

// SAFETY: all COM pointers in `SharedCapture` (`dev_shared`, `latest_shared`) live behind Mutexes on a multithread-protected D3D11 device.
unsafe impl Send for SharedCapture {}
// SAFETY: every mutable field in `SharedCapture` is synchronized by atomics or Mutexes, and D3D11 access uses `GpuDevice::gate`.
unsafe impl Sync for SharedCapture {}

pub struct OutputCapture {
    shared: Arc<SharedCapture>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl OutputCapture {
    pub const BARREN_MS: i64 = 5000;
    pub const BARREN_MAX_MS: i64 = 15_000;
    pub const STOP_WAIT_MS: u64 = 3000;

    pub fn new(info: OutputInfo, devices: Arc<GpuDeviceCache>, on_grab: GrabCallback) -> Self {
        Self::with_test_loop(info, devices, on_grab, None, Arc::new(Mutex::new(HashMap::new())), None)
    }

    pub fn with_adapter_memo(
        info: OutputInfo,
        devices: Arc<GpuDeviceCache>,
        on_grab: GrabCallback,
        adapter_memo: Arc<Mutex<HashMap<String, i64>>>,
    ) -> Self {
        Self::with_test_loop(info, devices, on_grab, None, adapter_memo, None)
    }

    pub fn with_adapter_memo_and_borderless(
        info: OutputInfo,
        devices: Arc<GpuDeviceCache>,
        on_grab: GrabCallback,
        adapter_memo: Arc<Mutex<HashMap<String, i64>>>,
        borderless: Arc<BorderlessGate>,
    ) -> Self {
        Self::with_test_loop(
            info,
            devices,
            on_grab,
            None,
            adapter_memo,
            Some(borderless as Arc<dyn BorderlessGateOps>),
        )
    }

    pub fn new_with_loop_for_test(
        info: OutputInfo,
        devices: Arc<GpuDeviceCache>,
        on_grab: GrabCallback,
        loop_fn: TestLoopFn,
    ) -> Self {
        Self::with_test_loop(
            info,
            devices,
            on_grab,
            Some(loop_fn),
            Arc::new(Mutex::new(HashMap::new())),
            None,
        )
    }

    fn with_test_loop(
        info: OutputInfo,
        devices: Arc<GpuDeviceCache>,
        on_grab: GrabCallback,
        test_loop: Option<TestLoopFn>,
        adapter_memo: Arc<Mutex<HashMap<String, i64>>>,
        borderless: Option<Arc<dyn BorderlessGateOps>>,
    ) -> Self {
        Self {
            shared: Arc::new(SharedCapture {
                devices,
                on_grab,
                on_change: OnceLock::new(),
                stop: Arc::new(AtomicBool::new(false)),
                exited: (Mutex::new(false), Condvar::new()),
                test_loop: Mutex::new(test_loop),
                pending_keyframe: Mutex::new(None),
                retry_keyframe: AtomicBool::new(false),
                replay_poll_fps: AtomicI32::new(0),
                grab_override: Mutex::new(None),
                state: Mutex::new("starting".to_string()),
                feed_dirty: Mutex::new(Rect::default()),
                dev_shared: Mutex::new(None),
                latest_shared: Mutex::new(None),
                picture_current: AtomicBool::new(false),
                src_w: AtomicI32::new(0),
                src_h: AtomicI32::new(0),
                rotation: AtomicI32::new(0),
                feed_generation: AtomicI32::new(0),
                disposed: AtomicBool::new(false),
                acquire_count: AtomicU64::new(0),
                frame_count: AtomicU64::new(0),
                access_lost: AtomicU64::new(0),
                grab_ticks: AtomicU64::new(0),
                grab_count: AtomicU64::new(0),
                panic_epoch: AtomicU64::new(0),
                skipped_no_change: AtomicU64::new(0),
                barren_streak: AtomicI32::new(0),
                down_since: AtomicI64::new(0),
                retry_now: AtomicBool::new(false),
                last_hr: AtomicI32::new(0),
                last_reason: AtomicU8::new(DownReason::None as u8),
                fail_count: AtomicU64::new(0),
                backend: AtomicU8::new(0),
                effective_luid: AtomicI64::new(info.adapter_luid),
                display_luid: AtomicI64::new(0),
                needs_rescan: AtomicBool::new(false),
                adapter_memo,
                drop_panic: AtomicU64::new(0),
                drop_device_changed: AtomicU64::new(0),
                drop_map_failed: AtomicU64::new(0),
                drop_rotation_blocked: AtomicU64::new(0),
                drop_bench_orphan: AtomicU64::new(0),
                drop_guard: AtomicU64::new(0),
                wgc_blocked: AtomicU8::new(0),
                wgc_failed: AtomicBool::new(false),
                borderless,
                info,
            }),
            thread: Mutex::new(None),
        }
    }

    pub fn info(&self) -> &OutputInfo {
        &self.shared.info
    }

    pub fn set_on_change(&self, cb: ChangeCallback) {
        let _ = self.shared.on_change.set(cb);
    }

    pub fn start(&self) {
        let mut slot = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return;
        }
        let shared = self.shared.clone();
        let name = format!("capture-{}", shared.info.index);
        *slot = thread::Builder::new()
            .name(name)
            .spawn(move || run_capture(shared))
            .ok();
    }

    pub fn set_pending_keyframe(&self, req: Option<KeyframeRequest>) {
        self.queue_keyframe(req.map(|req| QueuedKeyframe { req, check: None }));
    }

    pub fn set_guarded_keyframe(&self, req: KeyframeRequest, check: GrabCheck) {
        self.queue_keyframe(Some(QueuedKeyframe {
            req,
            check: Some(check),
        }));
    }

    fn queue_keyframe(&self, next: Option<QueuedKeyframe>) {
        let mut slot = self
            .shared
            .pending_keyframe
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = match (slot.take(), next) {
            (Some(mut prev), Some(mut next)) if !prev.req.bench && !next.req.bench => {
                let (p, n) = (&mut prev.req, &mut next.req);
                if !p.mask_only && n.mask_only {
                    p.force |= n.force;
                    p.keyframe |= n.keyframe;
                    p.replay_sample |= n.replay_sample;
                    p.trigger |= n.trigger;
                    Some(prev)
                } else {
                    n.force |= p.force;
                    n.keyframe |= p.keyframe;
                    n.replay_sample |= p.replay_sample;
                    n.trigger |= p.trigger;
                    n.mask_only &= p.mask_only;
                    Some(next)
                }
            }
            (Some(prev), Some(next)) if !prev.req.bench && next.req.bench => Some(prev),
            (_, next) => next,
        };
    }

    pub fn clear_pending_capture_keyframe(&self) {
        let mut slot = self
            .shared
            .pending_keyframe
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|q| !q.req.bench) {
            *slot = None;
        }
    }

    pub fn discard_pending_keyframe(&self) {
        // PRIVACY: bump `panic_epoch` and drop any queued request so frames grabbed before a panic cannot be delivered.
        self.shared.panic_epoch.fetch_add(1, Ordering::AcqRel);
        *self
            .shared
            .pending_keyframe
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn pending_keyframe(&self) -> Option<KeyframeRequest> {
        self.shared
            .pending_keyframe
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|q| q.req.clone())
    }

    pub fn clear_pending_bench_keyframe(&self) {
        let mut slot = self
            .shared
            .pending_keyframe
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|q| q.req.bench) {
            *slot = None;
        }
    }

    pub fn retry_keyframe(&self) {
        self.shared.retry_keyframe.store(true, Ordering::Release);
    }

    pub fn is_retry_keyframe_set(&self) -> bool {
        self.shared.retry_keyframe.load(Ordering::Acquire)
    }

    pub fn set_replay_poll_fps(&self, fps: i32) {
        self.shared.replay_poll_fps.store(fps, Ordering::Release);
    }

    pub fn replay_poll_fps(&self) -> i32 {
        self.shared.replay_poll_fps.load(Ordering::Acquire)
    }

    pub fn device(&self) -> Option<Arc<GpuDevice>> {
        self.shared
            .dev_shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn latest(&self) -> Option<ID3D11Texture2D> {
        self.shared
            .latest_shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    // PRIVACY: false from an outage or a new texture until the first new frame; until then `latest` is the old picture and no mask may be lifted from it.
    pub fn picture_current(&self) -> bool {
        self.shared.picture_current.load(Ordering::Acquire)
    }

    pub fn disposed(&self) -> bool {
        self.shared.disposed.load(Ordering::Acquire)
    }

    pub fn state(&self) -> String {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn frame_count(&self) -> u64 {
        self.shared.frame_count.load(Ordering::Acquire)
    }

    pub fn access_lost(&self) -> u64 {
        self.shared.access_lost.load(Ordering::Acquire)
    }

    pub fn grab_count(&self) -> u64 {
        self.shared.grab_count.load(Ordering::Acquire)
    }

    pub fn acquire_count(&self) -> u64 {
        self.shared.acquire_count.load(Ordering::Acquire)
    }

    pub fn grab_ticks(&self) -> u64 {
        self.shared.grab_ticks.load(Ordering::Acquire)
    }

    pub fn set_grab_override(&self, cb: Option<GrabCallback>) {
        *self
            .shared
            .grab_override
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = cb;
    }

    pub fn skipped_no_change(&self) -> u64 {
        self.shared.skipped_no_change.load(Ordering::Acquire)
    }

    pub fn drop_panic(&self) -> u64 {
        self.shared.drop_panic.load(Ordering::Acquire)
    }

    pub fn drop_device_changed(&self) -> u64 {
        self.shared.drop_device_changed.load(Ordering::Acquire)
    }

    pub fn drop_map_failed(&self) -> u64 {
        self.shared.drop_map_failed.load(Ordering::Acquire)
    }

    pub fn drop_rotation_blocked(&self) -> u64 {
        self.shared.drop_rotation_blocked.load(Ordering::Acquire)
    }

    pub fn drop_bench_orphan(&self) -> u64 {
        self.shared.drop_bench_orphan.load(Ordering::Acquire)
    }

    pub fn drop_guard(&self) -> u64 {
        self.shared.drop_guard.load(Ordering::Acquire)
    }

    pub fn source_width(&self) -> i32 {
        self.shared.src_w.load(Ordering::Acquire)
    }

    pub fn source_height(&self) -> i32 {
        self.shared.src_h.load(Ordering::Acquire)
    }

    pub fn rotation(&self) -> i32 {
        self.shared.rotation.load(Ordering::Acquire)
    }

    pub fn feed_generation(&self) -> i32 {
        self.shared.feed_generation.load(Ordering::Acquire)
    }

    pub fn take_feed_dirty(&self) -> Rect {
        let mut g = self
            .shared
            .feed_dirty
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    }

    pub fn mark_feed_full(&self) {
        *self
            .shared
            .feed_dirty
            .lock()
            .unwrap_or_else(|e| e.into_inner()) =
            Rect::new(0, 0, self.source_width(), self.source_height());
    }

    pub fn stop_within(&self, limit: Duration) -> bool {
        self.shared.stop.store(true, Ordering::Release);
        let mut clean = true;
        // LOCK: take the JoinHandle and release `self.thread` before waiting on `exited` and joining.
        if let Some(h) = self
            .thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && h.thread().id() != thread::current().id()
        {
            let deadline = Instant::now() + limit;
            let (lock, cv) = &self.shared.exited;
            let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*done {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                let (next, res) = cv.wait_timeout(done, rem).unwrap_or_else(|e| e.into_inner());
                done = next;
                if res.timed_out() && !*done {
                    break;
                }
            }
            if *done {
                drop(done);
                let _ = h.join();
            } else {
                drop(done);
                clean = false;
                AgentLog::warn(&format!(
                    "capture-{} did not stop within {} ms; left running",
                    self.shared.info.index,
                    limit.as_millis()
                ));
                drop(h);
            }
        }
        self.shared.disposed.store(true, Ordering::Release);
        clean
    }

    pub fn stop(&self) {
        let _ = self.stop_within(Duration::from_millis(Self::STOP_WAIT_MS));
    }

    pub const fn same_frames(
        have_frames: bool,
        old: (i32, i32, i32, i32, i32),
        now: (i32, i32, i32, i32, i32),
    ) -> bool {
        have_frames
            && old.0 == now.0
            && old.1 == now.1
            && old.2 == now.2
            && old.3 == now.3
            && old.4 == now.4
    }

    pub const fn barren(frames_since_up: i64, lived_ms: i64) -> bool {
        frames_since_up == 0 && lived_ms < Self::BARREN_MS
    }

    pub const WGC_RETRY_MS: i64 = 60_000;

    pub const fn wgc_retry_due(now: i64, failed_at: i64) -> bool {
        failed_at > 0 && now - failed_at >= Self::WGC_RETRY_MS
    }

    pub const fn retry_due(now: i64, last_try: i64, barren_next_at: i64) -> bool {
        now - last_try >= 1000 && now >= barren_next_at
    }

    pub const STALL_STREAK: i32 = 2;
    pub const RENEW_DEVICE_EVERY: i32 = 3;

    pub const fn stalled_streak(streak: i32) -> bool {
        streak >= Self::STALL_STREAK
    }

    pub const fn renew_device_due(streak: i32) -> bool {
        streak > 0 && streak % Self::RENEW_DEVICE_EVERY == 0
    }

    pub const DOWN_STALL_MS: i64 = 10_000;
    pub const DOWN_DEBUG_EVERY_MS: i64 = 60_000;
    pub const DOWN_ERROR_AGAIN_MS: i64 = 600_000;

    pub const fn down_log(
        first_in_episode: bool,
        reason_changed: bool,
        last_error_at: i64,
        last_debug_at: i64,
        now: i64,
    ) -> DownLog {
        let never = last_error_at == 0;
        if (first_in_episode && (never || now - last_error_at >= Self::DOWN_ERROR_AGAIN_MS))
            || (reason_changed && (never || now - last_error_at >= Self::DOWN_DEBUG_EVERY_MS))
        {
            DownLog::Error
        } else if last_debug_at == 0 || now - last_debug_at >= Self::DOWN_DEBUG_EVERY_MS {
            DownLog::Debug
        } else {
            DownLog::Silent
        }
    }

    pub const RESCAN_AFTER_TRIES: i32 = 3;

    pub const fn rescan_due(reason: DownReason, gone_streak: i32) -> bool {
        matches!(reason, DownReason::OutputGone | DownReason::AdapterGone)
            && gone_streak >= Self::RESCAN_AFTER_TRIES
    }

    pub const fn geometry_drift(info: (i32, i32), desk: (i32, i32)) -> bool {
        info.0 != desk.0 || info.1 != desk.1
    }

    pub fn needs_rescan(&self) -> bool {
        self.shared.needs_rescan.load(Ordering::Acquire)
    }

    pub fn take_needs_rescan(&self) -> bool {
        self.shared.needs_rescan.swap(false, Ordering::AcqRel)
    }

    pub fn set_needs_rescan_for_test(&self, v: bool) {
        self.shared.needs_rescan.store(v, Ordering::Release);
    }

    pub fn down_reason(&self) -> DownReason {
        if self.shared.down_since.load(Ordering::Acquire) == 0 {
            DownReason::None
        } else {
            self.last_reason()
        }
    }

    pub fn last_reason(&self) -> DownReason {
        DownReason::from_u8(self.shared.last_reason.load(Ordering::Acquire))
    }

    pub fn last_hr(&self) -> i32 {
        self.shared.last_hr.load(Ordering::Acquire)
    }

    pub fn fail_count(&self) -> u64 {
        self.shared.fail_count.load(Ordering::Acquire)
    }

    pub fn backend_name(&self) -> &'static str {
        Self::backend_label(self.shared.backend.load(Ordering::Acquire))
    }

    pub const fn backend_label(backend: u8) -> &'static str {
        match backend {
            1 => "duplication",
            2 => "wgc",
            _ => "none",
        }
    }

    pub fn effective_adapter_luid(&self) -> i64 {
        self.shared.effective_luid.load(Ordering::Acquire)
    }

    pub fn display_adapter_luid(&self) -> i64 {
        self.shared.display_luid.load(Ordering::Acquire)
    }

    pub fn backend_kind(&self) -> BackendKind {
        match self.shared.backend.load(Ordering::Acquire) {
            2 => BackendKind::Wgc,
            _ => BackendKind::Duplication,
        }
    }

    pub fn wgc_blocked_raw(&self) -> u8 {
        self.shared.wgc_blocked.load(Ordering::Acquire)
    }

    pub fn wgc_blocked(&self) -> Option<Borderless> {
        Borderless::from_blocked_u8(self.shared.wgc_blocked.load(Ordering::Acquire))
    }

    pub fn wgc_failed(&self) -> bool {
        self.shared.wgc_failed.load(Ordering::Acquire)
    }

    pub fn set_wgc_state_for_test(&self, active_wgc: bool, blocked: Option<Borderless>) {
        self.shared
            .backend
            .store(if active_wgc { 2 } else { 1 }, Ordering::Release);
        self.shared.wgc_blocked.store(
            blocked.map_or(0, Borderless::as_blocked_u8),
            Ordering::Release,
        );
    }

    pub fn set_down_for_test(&self, reason: DownReason, hr: i32, display_luid: i64) {
        self.shared
            .down_since
            .store(if reason == DownReason::None { 0 } else { tick_count64().max(1) }, Ordering::Release);
        self.shared.last_reason.store(reason as u8, Ordering::Release);
        self.shared.last_hr.store(hr, Ordering::Release);
        self.shared.display_luid.store(display_luid, Ordering::Release);
    }

    pub const fn down_stalled(down_since: i64, now: i64) -> bool {
        down_since > 0 && now - down_since >= Self::DOWN_STALL_MS
    }

    pub fn stalled(&self) -> bool {
        Self::stalled_streak(self.shared.barren_streak.load(Ordering::Acquire))
            || Self::down_stalled(
                self.shared.down_since.load(Ordering::Acquire),
                tick_count64(),
            )
    }

    pub fn retry_duplication_now(&self) {
        self.shared.retry_now.store(true, Ordering::Release);
    }

    pub fn qpc_100ns(qpc_ticks: i64) -> i64 {
        FramePacer::to_hundred_ns(qpc_ticks, qpc_frequency())
    }
}

impl Drop for OutputCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn qpc_frequency() -> i64 {
    let mut f = 0i64;
    // SAFETY: `f` is a valid stack out-pointer for QueryPerformanceFrequency.
    unsafe {
        let _ = QueryPerformanceFrequency(&mut f);
    }
    f.max(1)
}

struct DupSuccess {
    dev: Arc<GpuDevice>,
    dup: IDXGIOutputDuplication,
    tex_w: i32,
    tex_h: i32,
    desk_w: i32,
    desk_h: i32,
    rotation: i32,
}

struct PendingGrab {
    req: KeyframeRequest,
    epoch: u64,
    w: i32,
    h: i32,
    stamp: i64,
}

enum Backend {
    Duplication(IDXGIOutputDuplication),
    Wgc(WgcCapture),
}

struct CaptureWorker {
    shared: Arc<SharedCapture>,
    timer: HighResTimer,
    dev: Option<Arc<GpuDevice>>,
    backend: Option<Backend>,
    kind: BackendKind,
    latest: Option<ID3D11Texture2D>,
    src_w: i32,
    src_h: i32,
    tex_w: i32,
    tex_h: i32,
    rotation: i32,
    rotation_blocked: bool,
    raw: Option<ID3D11Texture2D>,
    rotator: Option<VideoScaler>,
    kf_scaler: Option<VideoScaler>,
    kf_scaler_dev: Option<Arc<GpuDevice>>,
    kf_scaler_width: i32,
    kf_scaler_src_w: i32,
    kf_scaler_src_h: i32,
    dirty_buf: Vec<RECT>,
    move_buf: Vec<DXGI_OUTDUPL_MOVE_RECT>,
    last_retry: i64,
    keyframe_gate: ChangeGate,
    sample_gate: ChangeGate,
    sample_min_percent: f64,
    change_told: bool,
    sample_owed: bool,
    poll_pacer: Option<FramePacer>,
    last_poll_fps: i32,
    pending_grab: Option<PendingGrab>,
    pending_check: Option<GrabCheck>,
    resets: i64,
    reset_logged_at: i64,
    up_at: i64,
    frames_at_up: u64,
    lost_why: Option<String>,
    barren: RetryBackoff,
    down_error_at: i64,
    down_debug_at: i64,
    down_error_reason: DownReason,
    down_tries_since_log: u64,
    display_checked: bool,
    gone_streak: i32,
    candidates: Option<Vec<(AdapterCandidate, Option<IDXGIOutput>)>>,
    h1_exhausted: bool,
    unsupported_streak: i32,
    wgc_failed: bool,
    wgc_failed_at: i64,
    wgc_from_count_at: i64,
    dup_trial: bool,
    dup_trial_wait: i64,
    borderless_requested: bool,
    desktop: ThreadDesktop,
}

impl CaptureWorker {
    fn new(shared: Arc<SharedCapture>) -> Self {
        Self {
            shared,
            timer: HighResTimer::new(),
            dev: None,
            backend: None,
            kind: BackendKind::Duplication,
            latest: None,
            src_w: 0,
            src_h: 0,
            tex_w: 0,
            tex_h: 0,
            rotation: 0,
            rotation_blocked: false,
            raw: None,
            rotator: None,
            kf_scaler: None,
            kf_scaler_dev: None,
            kf_scaler_width: 0,
            kf_scaler_src_w: 0,
            kf_scaler_src_h: 0,
            dirty_buf: vec![RECT::default(); 64],
            move_buf: vec![DXGI_OUTDUPL_MOVE_RECT::default(); 16],
            last_retry: 0,
            keyframe_gate: ChangeGate::new(),
            sample_gate: ChangeGate::new(),
            sample_min_percent: 0.0,
            change_told: false,
            sample_owed: false,
            poll_pacer: None,
            last_poll_fps: 0,
            pending_grab: None,
            pending_check: None,
            resets: 0,
            reset_logged_at: 0,
            up_at: 0,
            frames_at_up: 0,
            lost_why: None,
            barren: RetryBackoff::new(1000, OutputCapture::BARREN_MAX_MS),
            down_error_at: 0,
            down_debug_at: 0,
            down_error_reason: DownReason::None,
            down_tries_since_log: 0,
            display_checked: false,
            gone_streak: 0,
            candidates: None,
            h1_exhausted: false,
            unsupported_streak: 0,
            wgc_failed: false,
            wgc_failed_at: 0,
            wgc_from_count_at: 0,
            dup_trial: false,
            dup_trial_wait: WGC_TRIAL_FIRST_MS,
            borderless_requested: false,
            desktop: ThreadDesktop::new(),
        }
    }

    fn note_down(&mut self, f: &CaptureFailure) {
        let now = tick_count64();
        let first = self
            .shared
            .down_since
            .compare_exchange(0, now.max(1), Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if first {
            self.shared.fail_count.store(0, Ordering::Release);
        }
        if !self.display_checked {
            self.display_checked = true;
            if let Some(luid) = GpuDevices::display_adapter_luid(&self.shared.info.device_name) {
                self.shared.display_luid.store(luid, Ordering::Release);
            }
        }
        self.shared.last_reason.store(f.reason as u8, Ordering::Release);
        self.shared.last_hr.store(f.hr, Ordering::Release);
        if f.reason == DownReason::Unsupported {
            self.unsupported_streak += 1;
        } else {
            self.unsupported_streak = 0;
        }
        if matches!(f.reason, DownReason::OutputGone | DownReason::AdapterGone) {
            self.gone_streak += 1;
            if OutputCapture::rescan_due(f.reason, self.gone_streak) {
                self.shared.needs_rescan.store(true, Ordering::Release);
            }
        } else {
            self.gone_streak = 0;
        }
        self.shared.fail_count.fetch_add(1, Ordering::AcqRel);
        self.down_tries_since_log += 1;
        let i = self.shared.info.index;
        match OutputCapture::down_log(
            first,
            f.reason != self.down_error_reason,
            self.down_error_at,
            self.down_debug_at,
            now,
        ) {
            DownLog::Error => {
                self.down_error_at = now;
                self.down_debug_at = now;
                self.down_error_reason = f.reason;
                self.down_tries_since_log = 0;
                AgentLog::error(&self.down_error_text(f));
            }
            DownLog::Debug => {
                self.down_debug_at = now;
                AgentLog::debug(&format!(
                    "output {i}: still down: {} (0x{:08X}), {} tries in the last minute",
                    f.reason.name(),
                    f.hr as u32,
                    self.down_tries_since_log
                ));
                self.down_tries_since_log = 0;
            }
            DownLog::Silent => {}
        }
    }

    fn down_error_text(&self, f: &CaptureFailure) -> String {
        let i = self.shared.info.index;
        let device = &self.shared.info.adapter_name;
        let display = self.shared.display_luid.load(Ordering::Acquire);
        let effective = self.shared.effective_luid.load(Ordering::Acquire);
        if f.reason == DownReason::Unsupported && display != 0 && display != effective {
            let display_name = GpuDevices::adapters()
                .into_iter()
                .find(|a| a.luid == display)
                .map_or_else(|| "another adapter".to_string(), |a| a.name);
            let next = if !self.h1_exhausted {
                "trying the other graphics adapters"
            } else if !self.wgc_failed
                && self
                    .shared
                    .borderless
                    .as_ref()
                    .is_some_and(|g| g.state() != Borderless::NoApi)
            {
                "switching to Windows screen capture if needed"
            } else {
                "no other capture path"
            };
            format!(
                "output {i}: desktop duplication unsupported (0x{:08X}): BetterRecall runs on {device}, the screen is on {display_name}; {next}",
                f.hr as u32
            )
        } else {
            format!(
                "output {i}: screen capture cannot start: {} (0x{:08X}) on {device}; trying again ({})",
                f.reason.name(),
                f.hr as u32,
                f.detail
            )
        }
    }

    fn set_state(&self, s: &str) {
        *self
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = s.to_string();
    }

    fn check_backend_switch(&mut self) {
        if self.kind == BackendKind::Wgc {
            if let Some(ref gate) = self.shared.borderless {
                let b = gate.state();
                if wgc_must_stop(self.kind, b) {
                    self.shared
                        .wgc_blocked
                        .store(b.as_blocked_u8(), Ordering::Release);
                    self.reset_backend("screenshot border no longer allowed");
                    self.kind = BackendKind::Duplication;
                    self.last_retry = 0;
                    return;
                }
            }
            if self.wgc_from_count_at > 0
                && duplication_trial_due(
                    self.wgc_from_count_at,
                    tick_count64(),
                    self.dup_trial_wait,
                    self.shared.retry_now.swap(false, Ordering::AcqRel),
                )
            {
                self.reset_backend("trying desktop duplication again");
                self.kind = BackendKind::Duplication;
                self.last_retry = 0;
                self.wgc_from_count_at = 0;
                self.dup_trial = true;
            }
            return;
        }
        let dup_up = matches!(self.backend, Some(Backend::Duplication(_)));
        let frames_since_up = if dup_up {
            self.shared
                .frame_count
                .load(Ordering::Acquire)
                .saturating_sub(self.frames_at_up)
        } else {
            0
        };
        if frames_since_up > 0 && self.dup_trial {
            self.dup_trial = false;
            self.dup_trial_wait = WGC_TRIAL_FIRST_MS;
        }
        let up_ms = if dup_up {
            (tick_count64() - self.up_at).max(0)
        } else {
            0
        };
        let mut input = SwitchInput {
            kind: self.kind,
            unsupported_streak: self.unsupported_streak,
            h1_exhausted: self.h1_exhausted,
            dup_up,
            up_ms,
            frames_since_up,
            barren_streak: counted_losses(
                self.shared.barren_streak.load(Ordering::Acquire),
                self.dup_trial,
            ),
            wgc_supported: self.shared.borderless.is_some(),
            wgc_failed: self.wgc_failed,
            borderless: self
                .shared
                .borderless
                .as_ref()
                .map_or(Borderless::Unknown, |g| g.state()),
        };
        let wanted = wgc_wanted(&input);
        let (next, blocked) = apply_switch_decision(
            &mut input,
            self.shared.borderless.as_deref(),
            &mut self.borderless_requested,
        );
        if wanted {
            self.shared.wgc_blocked.store(blocked, Ordering::Release);
        }
        if next == BackendKind::Wgc {
            self.shared.wgc_blocked.store(0, Ordering::Release);
            if dup_up {
                self.reset_backend("switch to wgc");
            }
            if input.barren_streak >= WGC_AFTER_BARREN {
                AgentLog::info(&format!(
                    "output {}: {} duplications in a row lost before a frame; switching to Windows screen capture",
                    self.shared.info.index,
                    self.shared.barren_streak.load(Ordering::Acquire)
                ));
                self.shared.retry_now.store(false, Ordering::Release);
                self.wgc_from_count_at = tick_count64().max(1);
                if self.dup_trial {
                    self.dup_trial_wait = next_trial_wait(self.dup_trial_wait);
                }
                self.barren.succeeded();
                self.shared.barren_streak.store(0, Ordering::Release);
            } else {
                self.wgc_from_count_at = 0;
            }
            self.dup_trial = false;
            self.kind = BackendKind::Wgc;
            self.last_retry = 0;
        }
    }

    fn run(&mut self) {
        // SAFETY: GetCurrentThread() returns the valid pseudo-handle for this capture thread.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        }
        let freq = qpc_frequency();
        while !self.shared.stop.load(Ordering::Acquire) {
            self.check_backend_switch();
            if self.backend.is_none() && !self.try_start_backend() {
                thread::sleep(Duration::from_millis(500));
                continue;
            }
            let poll_fps = self.shared.replay_poll_fps.load(Ordering::Acquire);
            if poll_fps > 0 {
                if self.poll_pacer.is_none() || self.last_poll_fps != poll_fps {
                    self.poll_pacer = Some(FramePacer::new(poll_fps, freq));
                    self.last_poll_fps = poll_fps;
                }
                let now = qpc();
                let mut deadline = self
                    .poll_pacer
                    .as_ref()
                    .map_or(now, |p| if p.base() == 0 { now } else { p.next_deadline() });
                if self.pending_grab.is_some() {
                    deadline = deadline.min(now + freq / 30);
                }
                if deadline > now {
                    self.timer
                        .sleep(((deadline - now) as i128 * 10_000_000 / freq as i128) as i64);
                }
                if self.pending_grab.is_some() {
                    self.finish_grab();
                }
                if let Err(e) = self.acquire(0) {
                    self.handle_error(&e);
                    continue;
                }
                if let Some(ref mut p) = self.poll_pacer {
                    let _ = p.try_tick(qpc());
                }
            } else {
                self.poll_pacer = None;
                self.last_poll_fps = 0;
                let now = qpc();
                let has_pending = self
                    .shared
                    .pending_keyframe
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some();
                let mut deadline = match (has_pending, self.has_new_frame()) {
                    (true, true) => now,
                    (true, false) => now + freq / 30,
                    (false, _) => now + freq / 4,
                };
                if self.pending_grab.is_some() {
                    deadline = deadline.min(now + freq / 30);
                }
                if deadline > now {
                    self.timer
                        .sleep(((deadline - now) as i128 * 10_000_000 / freq as i128) as i64);
                }
                if self.pending_grab.is_some() {
                    self.finish_grab();
                }
                if let Err(e) = self.acquire(0) {
                    self.handle_error(&e);
                    continue;
                }
            }

            // PRIVACY: `latest` still holds the picture from before an outage until the first new frame arrives, so nothing is grabbed until then.
            if !self.has_new_frame() {
                continue;
            }
            let epoch = self.shared.panic_epoch.load(Ordering::Acquire);
            if let Some(q) = self.take_approved()
                && let Err(e) = self.grab(q, epoch)
            {
                self.handle_error(&e);
            }
        }
        self.reset_backend("stop");
        self.dispose_frame_resources();
    }

    fn has_new_frame(&self) -> bool {
        self.backend.is_some()
            && self.shared.picture_current.load(Ordering::Acquire)
            && self.shared.frame_count.load(Ordering::Acquire) > self.frames_at_up
    }

    fn take_approved(&mut self) -> Option<QueuedKeyframe> {
        let q = self
            .shared
            .pending_keyframe
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()?;
        if q.check.as_ref().is_some_and(|c| !c()) {
            self.shared.drop_guard.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        Some(q)
    }

    fn handle_error(&mut self, msg: &str) {
        AgentLog::warn(&format!("capture {}: {msg}", self.shared.info.index));
        self.reset_backend("error");
        self.drop_device_if_removed();
        thread::sleep(Duration::from_millis(500));
    }

    fn find_dxgi_output(&self, luid: i64) -> Option<IDXGIOutput> {
        // SAFETY: CreateDXGIFactory1 has no pointer preconditions.
        let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok()?;
        let adapter = GpuDevices::find_adapter(&factory, luid)?;
        let mut i = 0u32;
        // SAFETY: `adapter` is a live IDXGIAdapter1 returned by `find_adapter`.
        while let Ok(o) = unsafe { adapter.EnumOutputs(i) } {
            i += 1;
            // SAFETY: `o` is a live IDXGIOutput returned by EnumOutputs.
            if let Ok(od) = unsafe { o.GetDesc() } {
                let len = od
                    .DeviceName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(od.DeviceName.len());
                let name = String::from_utf16_lossy(&od.DeviceName[..len]);
                if output_matches_dxgi(&self.shared.info, &name, od.Monitor.0 as isize) {
                    return Some(o);
                }
            }
        }
        None
    }

    fn duplicate_on(
        &self,
        luid: i64,
        pre_output: Option<IDXGIOutput>,
    ) -> Result<DupSuccess, CaptureFailure> {
        let dev = if let Some(ref held) = self.dev
            && held.luid == luid
            && self.shared.devices.is_current(held)
        {
            held.clone()
        } else {
            self.shared
                .devices
                .get(luid)
                .map_err(|e| CaptureFailure::new(DownReason::Device, e))?
        };
        let output = match pre_output {
            Some(o) => o,
            None => {
                // SAFETY: CreateDXGIFactory1 has no pointer preconditions.
                let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }
                    .map_err(|e| CaptureFailure::from_error(&e))?;
                let adapter = GpuDevices::find_adapter(&factory, luid)
                    .ok_or_else(|| CaptureFailure::new(DownReason::AdapterGone, "adapter gone"))?;
                let mut found: Option<IDXGIOutput> = None;
                let mut i = 0u32;
                // SAFETY: `adapter` is a live IDXGIAdapter1 returned by `find_adapter`.
                while let Ok(o) = unsafe { adapter.EnumOutputs(i) } {
                    i += 1;
                    // SAFETY: `o` is a live IDXGIOutput returned by EnumOutputs.
                    if let Ok(od) = unsafe { o.GetDesc() } {
                        let len = od
                            .DeviceName
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(od.DeviceName.len());
                        let name = String::from_utf16_lossy(&od.DeviceName[..len]);
                        if output_matches_dxgi(&self.shared.info, &name, od.Monitor.0 as isize) {
                            found = Some(o);
                            break;
                        }
                    }
                }
                found.ok_or_else(|| CaptureFailure::new(DownReason::OutputGone, "output gone"))?
            }
        };
        let dup = if let Ok(o5) = output.cast::<IDXGIOutput5>() {
            // SAFETY: `o5` and `dev.device` are live DXGI/D3D11 interfaces and the format slice is valid.
            unsafe { o5.DuplicateOutput1(&dev.device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) }
        } else {
            let o1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| CaptureFailure::from_error(&e))?;
            // SAFETY: `o1` and `dev.device` are live DXGI/D3D11 interfaces.
            unsafe { o1.DuplicateOutput(&dev.device) }
        }
        .map_err(|e| CaptureFailure::from_error(&e))?;

        // SAFETY: `dup` is a live IDXGIOutputDuplication just created above.
        let desc = unsafe { dup.GetDesc() };
        // SAFETY: `output` is a live IDXGIOutput.
        let desk = unsafe { output.GetDesc() }
            .map_err(|e| CaptureFailure::from_error(&e))?
            .DesktopCoordinates;
        let rotation = OutputRotation::degrees(desc.Rotation);
        let (tex_w, tex_h) = OutputRotation::texture_size_for(
            desc.ModeDesc.Width as i32,
            desc.ModeDesc.Height as i32,
            desk.right - desk.left,
            desk.bottom - desk.top,
            rotation,
        );
        let (desk_w, desk_h) = OutputRotation::desktop_size(tex_w, tex_h, rotation);
        Ok(DupSuccess {
            dev,
            dup,
            tex_w,
            tex_h,
            desk_w,
            desk_h,
            rotation,
        })
    }

    fn try_start_backend(&mut self) -> bool {
        let now = tick_count64();
        if self.shared.retry_now.swap(false, Ordering::AcqRel) {
            self.barren.succeeded();
            self.last_retry = 0;
            self.wgc_failed = false;
            self.wgc_failed_at = 0;
            self.shared.wgc_failed.store(false, Ordering::Release);
        }
        if self.wgc_failed && OutputCapture::wgc_retry_due(now, self.wgc_failed_at) {
            self.wgc_failed = false;
            self.wgc_failed_at = 0;
            self.shared.wgc_failed.store(false, Ordering::Release);
        }
        if !OutputCapture::retry_due(now, self.last_retry, self.barren.next_at()) {
            return false;
        }
        self.last_retry = now;
        self.desktop.attach_input();
        let streak = self.shared.barren_streak.load(Ordering::Acquire);
        if OutputCapture::renew_device_due(streak)
            && let Some(d) = self.dev.as_ref().map(|d| d.luid)
        {
            AgentLog::info(&format!(
                "output {}: {streak} duplications in a row lost before a frame; making a new GPU device",
                self.shared.info.index
            ));
            self.drop_device();
            self.shared.devices.invalidate(d);
        }
        if let Some(ref held) = self.dev
            && !self.shared.devices.is_current(held)
        {
            self.drop_device();
        }
        match self.kind {
            BackendKind::Duplication => self.start_duplication(),
            BackendKind::Wgc => self.start_wgc(),
        }
    }

    fn start_duplication(&mut self) -> bool {
        let stable_id = MonitorSelection::stable_id(&self.shared.info);
        let memo_luid = self
            .shared
            .adapter_memo
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&stable_id)
            .copied();
        let first = memo_luid.unwrap_or(self.shared.info.adapter_luid);
        let mut res = self.duplicate_on(first, None);

        if !self.display_checked {
            self.display_checked = true;
            if let Some(luid) = GpuDevices::display_adapter_luid(&self.shared.info.device_name) {
                self.shared.display_luid.store(luid, Ordering::Release);
            }
        }
        let display_luid = self.shared.display_luid.load(Ordering::Acquire);
        let try_h1 = match &res {
            Err(f) if f.reason == DownReason::Unsupported => true,
            Err(f)
                if f.reason == DownReason::OutputGone
                    && display_luid != 0
                    && display_luid != first =>
            {
                true
            }
            _ => false,
        };
        if try_h1 {
            if self.candidates.is_none() {
                self.candidates = Some(GpuDevices::adapter_candidates(&self.shared.info));
            }
            let cands = self.candidates.as_ref().expect("candidates populated");
            let cand_metas: Vec<AdapterCandidate> =
                cands.iter().map(|(c, _)| c.clone()).collect();
            let order = candidate_adapters(&self.shared.info, &cand_metas, &[first]);
            let orig_out = self.find_dxgi_output(self.shared.info.adapter_luid);
            for luid in order {
                let pre = cands
                    .iter()
                    .find(|(c, _)| c.luid == luid)
                    .and_then(|(_, o)| o.clone())
                    .or_else(|| orig_out.clone());
                if let Ok(ok) = self.duplicate_on(luid, pre) {
                    res = Ok(ok);
                    break;
                }
            }
            self.h1_exhausted = res.is_err();
        } else if res.is_ok() {
            self.h1_exhausted = false;
        }

        let final_res = res.and_then(|ok| {
            self.setup_frames(
                &ok.dev,
                ok.tex_w,
                ok.tex_h,
                ok.desk_w,
                ok.desk_h,
                ok.rotation,
            )
            .map_err(|e| CaptureFailure::new(DownReason::Setup, e))?;
            if OutputCapture::geometry_drift(
                (self.shared.info.width, self.shared.info.height),
                (ok.desk_w, ok.desk_h),
            ) {
                self.shared.needs_rescan.store(true, Ordering::Release);
                AgentLog::info(&format!(
                    "output {}: desktop size changed {}x{} -> {}x{}; rescan requested",
                    self.shared.info.index,
                    self.shared.info.width,
                    self.shared.info.height,
                    ok.desk_w,
                    ok.desk_h
                ));
            }
            Ok((ok.dev, ok.dup))
        });

        match final_res {
            Ok((dev, dup)) => {
                self.dev = Some(dev.clone());
                *self
                    .shared
                    .dev_shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(dev.clone());
                self.shared.effective_luid.store(dev.luid, Ordering::Release);
                if dev.luid != self.shared.info.adapter_luid {
                    let prev = self
                        .shared
                        .adapter_memo
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(stable_id, dev.luid);
                    if prev != Some(dev.luid) {
                        let working_name = self
                            .candidates
                            .as_ref()
                            .and_then(|cs| cs.iter().find(|(c, _)| c.luid == dev.luid))
                            .map(|(c, _)| c.name.clone())
                            .unwrap_or_else(|| format!("0x{:016X}", dev.luid));
                        AgentLog::info(&format!(
                            "output {}: duplication works on {} (not {})",
                            self.shared.info.index, working_name, self.shared.info.adapter_name
                        ));
                    }
                }
                self.candidates = None;
                self.h1_exhausted = false;
                self.unsupported_streak = 0;
                self.backend = Some(Backend::Duplication(dup));
                self.gone_streak = 0;
                let was_down = self.shared.down_since.swap(0, Ordering::AcqRel);
                self.shared.backend.store(1, Ordering::Release);
                if was_down > 0 {
                    AgentLog::info(&format!(
                        "output {} up after {} s ({} failed tries, backend {})",
                        self.shared.info.index,
                        (tick_count64() - was_down).max(0) / 1000,
                        self.shared.fail_count.load(Ordering::Acquire),
                        OutputCapture::backend_label(1)
                    ));
                }
                self.keyframe_gate.invalidate();
                self.sample_gate.invalidate();
                self.set_state(if self.rotation_blocked {
                    "rotation unsupported"
                } else {
                    "running"
                });
                self.up_at = tick_count64();
                self.frames_at_up = self.shared.frame_count.load(Ordering::Acquire);
                let rot_note = if self.rotation != 0 {
                    format!(", rotated {}", self.rotation)
                } else {
                    String::new()
                };
                let lost_note = match self.lost_why.take() {
                    Some(w) => format!(", again after {w} #{}", self.resets),
                    None => String::new(),
                };
                AgentLog::info(&format!(
                    "duplication up on output {} ({}x{}{rot_note}, vendor 0x{:04X}{lost_note})",
                    self.shared.info.index, self.src_w, self.src_h, self.shared.info.vendor_id
                ));
                if self.rotation_blocked {
                    AgentLog::warn(&format!(
                        "output {} is rotated {} degrees and the GPU's video processor cannot rotate: it is recorded black and gets no keyframes",
                        self.shared.info.index, self.rotation
                    ));
                }
                true
            }
            Err(e) => {
                self.set_state("unavailable");
                self.shared.backend.store(0, Ordering::Release);
                self.note_down(&e);
                self.drop_device_if_removed();
                false
            }
        }
    }

    fn resolve_hmonitor(&self) -> HMONITOR {
        let cx = self.shared.info.left + self.shared.info.width / 2;
        let cy = self.shared.info.top + self.shared.info.height / 2;
        // SAFETY: MonitorFromPoint takes plain value arguments and returns a handle or null.
        let hmon = unsafe { MonitorFromPoint(POINT { x: cx, y: cy }, MONITOR_DEFAULTTONULL) };
        if !hmon.is_invalid() && !hmon.0.is_null() {
            hmon
        } else {
            HMONITOR(self.shared.info.monitor as *mut c_void)
        }
    }

    fn start_wgc(&mut self) -> bool {
        let Some(gate) = self.shared.borderless.clone() else {
            self.kind = BackendKind::Duplication;
            self.wgc_failed = true;
            self.shared.wgc_failed.store(true, Ordering::Release);
            self.note_down(&CaptureFailure::new(
                DownReason::BorderRequired,
                "no borderless gate",
            ));
            return false;
        };
        let target_luid = match self.shared.effective_luid.load(Ordering::Acquire) {
            0 => self.shared.info.adapter_luid,
            v => v,
        };
        let dev = if let Some(ref held) = self.dev
            && self.shared.devices.is_current(held)
        {
            held.clone()
        } else {
            match self.shared.devices.get(target_luid) {
                Ok(d) => d,
                Err(e) => {
                    self.set_state("unavailable");
                    self.shared.backend.store(0, Ordering::Release);
                    self.note_down(&CaptureFailure::new(DownReason::Device, e));
                    return false;
                }
            }
        };
        let hmon = self.resolve_hmonitor();
        let started = WgcCapture::start(&dev, hmon, 0, gate.as_state()).and_then(|wgc| {
            let (w, h) = (wgc.pool_size.Width, wgc.pool_size.Height);
            self.setup_frames(&dev, w, h, w, h, 0)
                .map_err(|e| CaptureFailure::new(DownReason::Setup, e))?;
            Ok(wgc)
        });
        match started {
            Ok(wgc) => {
                let dirty_note = if wgc.dirty_supported { "dirty-rects" } else { "full-frame" };
                self.dev = Some(dev.clone());
                *self
                    .shared
                    .dev_shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(dev.clone());
                self.shared.effective_luid.store(dev.luid, Ordering::Release);
                self.backend = Some(Backend::Wgc(wgc));
                self.gone_streak = 0;
                self.unsupported_streak = 0;
                self.wgc_failed = false;
                self.shared.wgc_failed.store(false, Ordering::Release);
                self.shared.wgc_blocked.store(0, Ordering::Release);
                let was_down = self.shared.down_since.swap(0, Ordering::AcqRel);
                self.shared.backend.store(2, Ordering::Release);
                if was_down > 0 {
                    AgentLog::info(&format!(
                        "output {} up after {} s ({} failed tries, backend {})",
                        self.shared.info.index,
                        (tick_count64() - was_down).max(0) / 1000,
                        self.shared.fail_count.load(Ordering::Acquire),
                        OutputCapture::backend_label(2)
                    ));
                }
                self.keyframe_gate.invalidate();
                self.sample_gate.invalidate();
                self.set_state("running");
                self.up_at = tick_count64();
                self.frames_at_up = self.shared.frame_count.load(Ordering::Acquire);
                AgentLog::info(&format!(
                    "wgc up on output {} ({}x{}, {dirty_note}, vendor 0x{:04X})",
                    self.shared.info.index, self.src_w, self.src_h, self.shared.info.vendor_id
                ));
                true
            }
            Err(f) => {
                self.set_state("unavailable");
                self.shared.backend.store(0, Ordering::Release);
                self.kind = BackendKind::Duplication;
                if f.reason == DownReason::BorderRequired {
                    let b = gate.evaluate();
                    let blocked = match b.as_blocked_u8() {
                        0 => Borderless::Unknown.as_blocked_u8(),
                        v => v,
                    };
                    self.shared.wgc_blocked.store(blocked, Ordering::Release);
                } else {
                    self.wgc_failed = true;
                    self.wgc_failed_at = tick_count64().max(1);
                    self.shared.wgc_failed.store(true, Ordering::Release);
                }
                self.note_down(&f);
                self.drop_device_if_removed();
                false
            }
        }
    }

    fn setup_frames(
        &mut self,
        dev: &Arc<GpuDevice>,
        tex_w: i32,
        tex_h: i32,
        desk_w: i32,
        desk_h: i32,
        rotation: i32,
    ) -> Result<(), String> {
        // LOCK: take `dev.gate` before `latest_shared` / `feed_dirty` / `dev_shared` whenever mutating shared GPU textures.
        let _gate = dev.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.shared.picture_current.store(false, Ordering::Release);
        if OutputCapture::same_frames(
            self.latest.is_some(),
            (self.tex_w, self.tex_h, self.src_w, self.src_h, self.rotation),
            (tex_w, tex_h, desk_w, desk_h, rotation),
        ) {
            *self
                .shared
                .feed_dirty
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Rect::new(0, 0, self.src_w, self.src_h);
            return Ok(());
        }
        self.dispose_frame_resources();
        self.tex_w = tex_w;
        self.tex_h = tex_h;
        self.src_w = desk_w;
        self.src_h = desk_h;
        self.rotation = rotation;
        self.rotation_blocked = false;
        self.shared.src_w.store(desk_w, Ordering::Release);
        self.shared.src_h.store(desk_h, Ordering::Release);
        self.shared.rotation.store(rotation, Ordering::Release);

        let desc = D3D11_TEXTURE2D_DESC {
            Width: desk_w as u32,
            Height: desk_h as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut latest = None;
        // SAFETY: `dev.device` is live, `desc` is a valid texture descriptor, and `latest` is a valid out-pointer.
        unsafe { dev.device.CreateTexture2D(&desc, None, Some(&mut latest)) }
            .map_err(|e| format!("CreateTexture2D latest: {e}"))?;
        let latest = latest.ok_or_else(|| "latest texture null".to_string())?;

        if rotation != 0 {
            match VideoScaler::new(
                dev.clone(),
                VideoScalerParams {
                    src_w: tex_w,
                    src_h: tex_h,
                    dst_w: desk_w,
                    dst_h: desk_h,
                    dst_format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    with_staging: false,
                    rotation_degrees: rotation,
                },
            ) {
                Ok(rotator) => {
                    let raw_desc = D3D11_TEXTURE2D_DESC {
                        Width: tex_w as u32,
                        Height: tex_h as u32,
                        ..desc
                    };
                    let mut raw = None;
                    // SAFETY: `dev.device` is live, `raw_desc` is a valid texture descriptor, and `raw` is a valid out-pointer.
                    unsafe { dev.device.CreateTexture2D(&raw_desc, None, Some(&mut raw)) }
                        .map_err(|e| format!("CreateTexture2D raw: {e}"))?;
                    self.rotator = Some(rotator);
                    self.raw = raw;
                }
                Err(VideoScalerError::RotationUnsupported) => {
                    self.rotation_blocked = true;
                    clear_texture_black(dev, &latest);
                }
                Err(VideoScalerError::Failed(e)) => return Err(e),
            }
        }
        self.latest = Some(latest.clone());
        *self
            .shared
            .latest_shared
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(latest);
        self.shared.feed_generation.fetch_add(1, Ordering::AcqRel);
        *self
            .shared
            .feed_dirty
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Rect::new(0, 0, self.src_w, self.src_h);
        Ok(())
    }

    fn dispose_frame_resources(&mut self) {
        self.pending_grab = None;
        self.kf_scaler = None;
        self.kf_scaler_dev = None;
        self.rotator = None;
        self.raw = None;
        self.latest = None;
        *self
            .shared
            .latest_shared
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn drop_device_if_removed(&mut self) {
        if let Some(ref d) = self.dev
            && self.shared.devices.invalidate_if_removed(d)
        {
            self.drop_device();
        }
    }

    fn drop_device(&mut self) {
        if let Some(d) = self.dev.take() {
            let _g = d.gate.lock().unwrap_or_else(|e| e.into_inner());
            self.dispose_frame_resources();
            *self
                .shared
                .dev_shared
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    fn reset_backend(&mut self, why: &str) {
        self.shared.picture_current.store(false, Ordering::Release);
        let Some(prev) = self.backend.take() else {
            return;
        };
        let label = match prev {
            Backend::Duplication(_) => "duplication",
            Backend::Wgc(_) => "wgc",
        };
        drop(prev);
        self.shared.backend.store(0, Ordering::Release);
        self.set_state(why);
        if why == "stop" || why == "switch to wgc" {
            return;
        }
        self.resets += 1;
        self.lost_why = Some(why.to_string());
        let now = tick_count64();
        let lived = now - self.up_at;
        let frames = self
            .shared
            .frame_count
            .load(Ordering::Acquire)
            .saturating_sub(self.frames_at_up) as i64;
        let delay = if OutputCapture::barren(frames, lived) {
            self.barren.failed(now)
        } else {
            self.barren.succeeded();
            0
        };
        self.shared
            .barren_streak
            .store(self.barren.failures(), Ordering::Release);
        if self.resets == 1 || now - self.reset_logged_at >= 60_000 || self.barren.failures() == 2 {
            self.reset_logged_at = now;
            let suffix = if self.barren.failures() > 1 {
                format!(
                    ", {} before a frame in a row, next try in {} s)",
                    self.barren.failures(),
                    delay / 1000
                )
            } else {
                ")".to_string()
            };
            AgentLog::info(&format!(
                "{label} on output {} lost: {why} after {lived} ms, {frames} frames ({} so far{suffix}",
                self.shared.info.index, self.resets
            ));
        }
    }

    fn ingest(
        &mut self,
        tex: &ID3D11Texture2D,
        extent: Option<(u32, u32)>,
        dirty: (Rect, f64),
    ) -> Result<(), String> {
        self.shared.frame_count.fetch_add(1, Ordering::Relaxed);
        if self.shared.barren_streak.swap(0, Ordering::AcqRel) != 0 {
            self.barren.succeeded();
            self.shared.wgc_blocked.store(0, Ordering::Release);
        }
        let Some(dev) = self.dev.clone() else {
            return Ok(());
        };
        let _g = dev.gate.lock().unwrap_or_else(|e| e.into_inner());
        if self.rotation_blocked {
            self.shared.picture_current.store(true, Ordering::Release);
            return Ok(());
        }
        let Some(latest) = self.latest.clone() else {
            return Ok(());
        };
        if let Some(ref mut rotator) = self.rotator {
            let mut td = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: `tex` is a live ID3D11Texture2D and `td` is a valid stack out-pointer.
            unsafe { tex.GetDesc(&mut td) };
            if td.Width != self.tex_w as u32 || td.Height != self.tex_h as u32 {
                self.rotation_blocked = true;
                clear_texture_black(&dev, &latest);
                self.shared.picture_current.store(true, Ordering::Release);
                AgentLog::warn(&format!(
                    "output {}: rotated frame is {}x{}, expected {}x{}; recorded black",
                    self.shared.info.index, td.Width, td.Height, self.tex_w, self.tex_h
                ));
                return Ok(());
            }
            if let Some(ref raw) = self.raw {
                let raw_res: ID3D11Resource = raw.cast().map_err(|e| e.to_string())?;
                let tex_res: ID3D11Resource = tex.cast().map_err(|e| e.to_string())?;
                // SAFETY: `raw_res` and `tex_res` are matching-size textures on `dev`, serialized by `dev.gate`.
                unsafe { dev.context.CopyResource(&raw_res, &tex_res) };
                rotator.run(raw, false)?;
                let latest_res: ID3D11Resource = latest.cast().map_err(|e| e.to_string())?;
                let out_res: ID3D11Resource =
                    rotator.output.cast().map_err(|e| e.to_string())?;
                // SAFETY: `latest_res` and `out_res` are matching-size textures on `dev`, serialized by `dev.gate`.
                unsafe { dev.context.CopyResource(&latest_res, &out_res) };
            }
        } else if let Some((w, h)) = extent {
            if w == 0 || h == 0 {
                return Ok(());
            }
            let latest_res: ID3D11Resource = latest.cast().map_err(|e| e.to_string())?;
            let tex_res: ID3D11Resource = tex.cast().map_err(|e| e.to_string())?;
            let bx = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: w,
                bottom: h,
                back: 1,
            };
            // SAFETY: `bx` is clamped to `tex` dimensions via `WgcCapture::copy_extent` and both resources live on `dev` under `dev.gate`.
            unsafe {
                dev.context
                    .CopySubresourceRegion(&latest_res, 0, 0, 0, 0, &tex_res, 0, Some(&bx));
            }
        } else {
            let latest_res: ID3D11Resource = latest.cast().map_err(|e| e.to_string())?;
            let tex_res: ID3D11Resource = tex.cast().map_err(|e| e.to_string())?;
            // SAFETY: `latest_res` and `tex_res` are matching-size BGRA textures on `dev`, serialized by `dev.gate`.
            unsafe { dev.context.CopyResource(&latest_res, &tex_res) };
        }

        self.shared.picture_current.store(true, Ordering::Release);
        let (dirty_rect, dirty_pct) = dirty;
        {
            let mut fd = self
                .shared
                .feed_dirty
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *fd = DirtyMapper::union(*fd, dirty_rect);
        }
        self.keyframe_gate.frame(dirty_pct);
        self.sample_gate.frame(dirty_pct);
        drop(_g);
        if !self.change_told && self.sample_gate.changed(self.sample_min_percent) {
            self.change_told = true;
            self.tell_change(None);
        }
        Ok(())
    }

    fn tell_change(&self, grabbed: Option<DateTime<Utc>>) {
        if let Some(cb) = self.shared.on_change.get() {
            cb(self.shared.info.index, grabbed);
        }
    }

    fn acquire(&mut self, timeout_ms: u32) -> Result<(), String> {
        let Some(backend) = self.backend.take() else {
            return Ok(());
        };
        match backend {
            Backend::Duplication(dup) => {
                self.shared.acquire_count.fetch_add(1, Ordering::Relaxed);
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource = None;
                // SAFETY: `dup` is a live IDXGIOutputDuplication and `info`/`resource` are valid stack out-pointers.
                let r = unsafe { dup.AcquireNextFrame(timeout_ms, &mut info, &mut resource) };
                if let Err(e) = r {
                    if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                        self.backend = Some(Backend::Duplication(dup));
                        return Ok(());
                    }
                    if e.code() == DXGI_ERROR_ACCESS_LOST {
                        self.shared.access_lost.fetch_add(1, Ordering::Relaxed);
                        self.backend = Some(Backend::Duplication(dup));
                        self.reset_backend("access lost");
                        return Ok(());
                    }
                    self.backend = Some(Backend::Duplication(dup));
                    return Err(format!("AcquireNextFrame: {e}"));
                }

                let process_res = (|| -> Result<(), String> {
                    if info.LastPresentTime == 0 || info.AccumulatedFrames == 0 {
                        return Ok(());
                    }
                    let res =
                        resource.ok_or_else(|| "AcquireNextFrame resource null".to_string())?;
                    let tex: ID3D11Texture2D = res
                        .cast()
                        .map_err(|e| format!("AcquireNextFrame texture cast: {e}"))?;
                    let dirty = self.process_changes(&dup, info.TotalMetadataBufferSize);
                    self.ingest(&tex, None, dirty)
                })();

                // SAFETY: matches the preceding successful `AcquireNextFrame` after `resource` and `tex` are dropped.
                let _ = unsafe { dup.ReleaseFrame() };
                self.backend = Some(Backend::Duplication(dup));
                process_res
            }
            Backend::Wgc(mut wgc) => {
                self.shared.acquire_count.fetch_add(1, Ordering::Relaxed);
                if wgc.is_closed() {
                    self.backend = Some(Backend::Wgc(wgc));
                    self.reset_backend("closed");
                    self.note_down(&CaptureFailure::new(
                        DownReason::OutputGone,
                        "WGC capture item closed",
                    ));
                    return Ok(());
                }
                match wgc.next_frame() {
                    Ok(None) => {
                        self.backend = Some(Backend::Wgc(wgc));
                        Ok(())
                    }
                    Ok(Some(frame)) => {
                        let content = frame.content;
                        let pool_sz = (wgc.pool_size.Width, wgc.pool_size.Height);
                        if WgcCapture::pool_needs_recreate(pool_sz, content) {
                            drop(frame);
                            let recreate_res = wgc.recreate(SizeInt32 {
                                Width: content.0,
                                Height: content.1,
                            });
                            let dev_opt = self.dev.clone();
                            self.backend = Some(Backend::Wgc(wgc));
                            recreate_res.map_err(|e| e.detail)?;
                            if let Some(dev) = dev_opt {
                                self.setup_frames(
                                    &dev,
                                    content.0,
                                    content.1,
                                    content.0,
                                    content.1,
                                    0,
                                )?;
                            }
                            return Ok(());
                        }
                        let mut td = D3D11_TEXTURE2D_DESC::default();
                        // SAFETY: `frame.tex` is a live ID3D11Texture2D and `td` is a valid stack out-pointer.
                        unsafe { frame.tex.GetDesc(&mut td) };
                        let extent = WgcCapture::copy_extent(content, (td.Width, td.Height));
                        let dirty = match frame.dirty.as_deref() {
                            Some(rects) => WgcCapture::dirty_summary(rects, self.src_w, self.src_h),
                            None => (Rect::new(0, 0, self.src_w, self.src_h), 100.0),
                        };
                        self.backend = Some(Backend::Wgc(wgc));
                        self.ingest(&frame.tex, Some(extent), dirty)
                    }
                    Err(f) => {
                        self.backend = Some(Backend::Wgc(wgc));
                        Err(f.detail)
                    }
                }
            }
        }
    }

    fn process_changes(&mut self, dup: &IDXGIOutputDuplication, metadata_size: u32) -> (Rect, f64) {
        if metadata_size == 0 {
            return (Rect::new(0, 0, self.src_w, self.src_h), 100.0);
        }
        let rect_sz = std::mem::size_of::<RECT>();
        let dirty_count = ((metadata_size as usize) / rect_sz).max(1);
        if self.dirty_buf.len() < dirty_count {
            let next = dirty_count.max(self.dirty_buf.len() * 2);
            self.dirty_buf.resize(next, RECT::default());
        }
        let mut dirty_req = 0u32;
        // SAFETY: `dup` holds an acquired frame and `self.dirty_buf` has capacity for `self.dirty_buf.len() * rect_sz` bytes.
        if unsafe {
            dup.GetFrameDirtyRects(
                (self.dirty_buf.len() * rect_sz) as u32,
                self.dirty_buf.as_mut_ptr(),
                &mut dirty_req,
            )
        }
        .is_err()
        {
            return (Rect::new(0, 0, self.src_w, self.src_h), 100.0);
        }

        let move_sz = std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
        let move_count = ((metadata_size as usize) / move_sz).max(1);
        if self.move_buf.len() < move_count {
            let next = move_count.max(self.move_buf.len() * 2);
            self.move_buf.resize(next, DXGI_OUTDUPL_MOVE_RECT::default());
        }
        let mut move_req = 0u32;
        // SAFETY: `dup` holds an acquired frame and `self.move_buf` has capacity for `self.move_buf.len() * move_sz` bytes.
        if unsafe {
            dup.GetFrameMoveRects(
                (self.move_buf.len() * move_sz) as u32,
                self.move_buf.as_mut_ptr(),
                &mut move_req,
            )
        }
        .is_err()
        {
            return (Rect::new(0, 0, self.src_w, self.src_h), 100.0);
        }

        let dirty_n = (dirty_req as usize) / rect_sz;
        let move_n = (move_req as usize) / move_sz;
        let mut rects = Vec::with_capacity(dirty_n + move_n);
        for dr in &self.dirty_buf[..dirty_n] {
            rects.push(Rect::from_win32(*dr));
        }
        for mr in &self.move_buf[..move_n] {
            rects.push(Rect::from_win32(mr.DestinationRect));
        }
        let (mut union_rect, dirty_pct) = WgcCapture::dirty_summary(&rects, self.tex_w, self.tex_h);
        if self.rotation != 0 && !DirtyMapper::is_empty(union_rect) {
            union_rect =
                OutputRotation::texture_to_desktop(union_rect, self.tex_w, self.tex_h, self.rotation);
        }
        (union_rect, dirty_pct)
    }

    fn grab(&mut self, queued: QueuedKeyframe, epoch: u64) -> Result<(), String> {
        let QueuedKeyframe { req, check } = queued;
        let Some(latest) = self.latest.clone() else {
            return Ok(());
        };
        let Some(dev) = self.dev.clone() else {
            return Ok(());
        };
        if self.rotation_blocked {
            self.shared
                .drop_rotation_blocked
                .fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        if self.pending_grab.is_some() {
            self.finish_grab();
        }
        let stamp = KeyframePipeline::next_stamp();
        if !req.bench && self.shared.retry_keyframe.swap(false, Ordering::AcqRel) {
            self.keyframe_gate.invalidate();
            self.sample_gate.invalidate();
        }
        if self.sample_owed && req.replay_sample && !req.mask_only {
            self.sample_gate.invalidate();
        }
        let changed = (req.keyframe && self.keyframe_gate.changed(req.dirty_min_percent))
            || (req.replay_sample && self.sample_gate.changed(req.dirty_min_percent));
        if !req.force && !changed {
            self.shared.skipped_no_change.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let t0 = qpc();
        let w = req.max_width.min(self.src_w) & !1;
        let h = ((((self.src_h as i64) * (w as i64) / (self.src_w as i64).max(1)) as i32) & !1)
            .max(2);
        {
            let _g = dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            let need_new = self.kf_scaler.is_none()
                || self.kf_scaler_width != w
                || self.kf_scaler.as_ref().is_some_and(|s| s.height != h)
                || self
                    .kf_scaler_dev
                    .as_ref()
                    .is_none_or(|d| !Arc::ptr_eq(d, &dev))
                || self.kf_scaler_src_w != self.src_w
                || self.kf_scaler_src_h != self.src_h;
            if need_new {
                self.kf_scaler = None;
                let scaler = VideoScaler::new(
                    dev.clone(),
                    VideoScalerParams {
                        src_w: self.src_w,
                        src_h: self.src_h,
                        dst_w: w,
                        dst_h: h,
                        dst_format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        with_staging: true,
                        rotation_degrees: 0,
                    },
                )
                .map_err(|e| e.to_string())?;
                self.kf_scaler = Some(scaler);
                self.kf_scaler_width = w;
                self.kf_scaler_dev = Some(dev.clone());
                self.kf_scaler_src_w = self.src_w;
                self.kf_scaler_src_h = self.src_h;
            }
            if let Some(ref mut scaler) = self.kf_scaler {
                scaler.run(&latest, true)?;
            }
        }
        if !req.bench && (req.keyframe || req.force) {
            self.keyframe_gate.reset();
        }
        if !req.bench && (req.replay_sample || req.force) {
            if req.replay_sample {
                self.sample_min_percent = req.dirty_min_percent;
                if self.change_told {
                    self.tell_change(Some(req.ts));
                }
            }
            self.change_told = false;
            self.sample_owed = req.mask_only || (self.sample_owed && !req.replay_sample);
            self.sample_gate.reset();
        }
        self.pending_grab = Some(PendingGrab {
            req,
            epoch,
            w,
            h,
            stamp,
        });
        self.pending_check = check;
        self.shared
            .grab_ticks
            .fetch_add((qpc() - t0).max(0) as u64, Ordering::Relaxed);
        Ok(())
    }

    fn finish_grab(&mut self) {
        let Some(pg) = self.pending_grab.take() else {
            return;
        };
        let check = self.pending_check.take();
        // PRIVACY: drop any staged frame grabbed before a panic bumped `panic_epoch`.
        if pg.epoch != self.shared.panic_epoch.load(Ordering::Acquire) {
            self.shared.drop_panic.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if check.is_some_and(|c| !c()) {
            self.shared.drop_guard.fetch_add(1, Ordering::Relaxed);
            self.keyframe_gate.invalidate();
            self.sample_gate.invalidate();
            return;
        }
        let Some(ref dev) = self.dev else {
            self.shared
                .drop_device_changed
                .fetch_add(1, Ordering::Relaxed);
            return;
        };
        if self
            .kf_scaler_dev
            .as_ref()
            .is_none_or(|d| !Arc::ptr_eq(d, dev))
        {
            self.shared
                .drop_device_changed
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        let Some(staging) = self.kf_scaler.as_ref().and_then(|s| s.staging.clone()) else {
            self.shared
                .drop_device_changed
                .fetch_add(1, Ordering::Relaxed);
            return;
        };
        let t0 = qpc();
        let mut grab = KeyframeGrab::alloc(self.shared.info.index, pg.req, pg.w, pg.h, pg.stamp);
        let mapped_ok = {
            let _g = dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            let Ok(st_res) = staging.cast::<ID3D11Resource>() else {
                self.shared.drop_map_failed.fetch_add(1, Ordering::Relaxed);
                return;
            };
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: `st_res` is a D3D11_USAGE_STAGING texture with CPU_ACCESS_READ on `dev`, serialized by `dev.gate`.
            if unsafe { dev.context.Map(&st_res, 0, D3D11_MAP_READ, 0, Some(&mut m)) }.is_err() {
                self.shared.drop_map_failed.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let src_ptr = m.pData as *const u8;
            let row_pitch = m.RowPitch as usize;
            let row_bytes = (pg.w as usize) * 4;
            let dst_stride = grab.stride as usize;
            let dst = grab.pixels_mut();
            for y in 0..(pg.h as usize) {
                // SAFETY: `m.pData` is mapped for `pg.h` rows of `row_pitch >= row_bytes`, `dst` owns `pg.h * dst_stride` bytes, and regions do not overlap.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        src_ptr.add(y * row_pitch),
                        dst.as_mut_ptr().add(y * dst_stride),
                        row_bytes,
                    );
                }
            }
            // SAFETY: matches the preceding successful `Map(&st_res, 0, ...)` under `dev.gate`.
            unsafe { dev.context.Unmap(&st_res, 0) };
            true
        };
        if !mapped_ok {
            return;
        }
        self.shared
            .grab_ticks
            .fetch_add((qpc() - t0).max(0) as u64, Ordering::Relaxed);
        self.shared.grab_count.fetch_add(1, Ordering::Relaxed);
        self.deliver(grab, pg.epoch);
    }

    fn deliver(&self, grab: KeyframeGrab, epoch: u64) {
        // PRIVACY: a panic or a stricter privacy setting while the picture was copied drops it too.
        if !grab.request.bench && epoch != self.shared.panic_epoch.load(Ordering::Acquire) {
            self.shared.drop_panic.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let deliver = self
            .shared
            .grab_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !grab.request.bench {
            (self.shared.on_grab)(grab);
        } else if let Some(cb) = deliver {
            cb(grab);
        } else {
            self.shared
                .drop_bench_orphan
                .fetch_add(1, Ordering::Relaxed);
            AgentLog::warn("capture: dropped orphaned bench keyframe grab");
        }
    }
}

struct ThreadDesktop {
    original: Option<HDESK>,
    attached: Option<HDESK>,
}

impl ThreadDesktop {
    fn new() -> Self {
        // SAFETY: GetThreadDesktop only reads the desktop of the calling thread; the handle it returns is not owned and never closed here.
        let original = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.ok();
        Self {
            original,
            attached: None,
        }
    }

    fn attach_input(&mut self) {
        const GENERIC_ALL: u32 = 0x1000_0000;
        // SAFETY: OpenInputDesktop returns an owned HDESK; Windows refuses to close a desktop a thread is on, so the previous one is closed only after the switch and the new one only if the switch failed.
        unsafe {
            let Ok(desk) = OpenInputDesktop(
                DESKTOP_CONTROL_FLAGS(0),
                false,
                DESKTOP_ACCESS_FLAGS(GENERIC_ALL),
            ) else {
                return;
            };
            let close = if SetThreadDesktop(desk).is_ok() {
                self.attached.replace(desk)
            } else {
                Some(desk)
            };
            if let Some(d) = close {
                let _ = CloseDesktop(d);
            }
        }
    }
}

impl Drop for ThreadDesktop {
    fn drop(&mut self) {
        if let Some(desk) = self.attached.take() {
            // SAFETY: desk is owned by this struct, which lives and drops on its capture thread; the thread leaves the desktop before the handle is closed.
            unsafe {
                if let Some(original) = self.original {
                    let _ = SetThreadDesktop(original);
                }
                let _ = CloseDesktop(desk);
            }
        }
    }
}

struct CaptureExitGuard {
    shared: Arc<SharedCapture>,
}

impl Drop for CaptureExitGuard {
    fn drop(&mut self) {
        let (lock, cv) = &self.shared.exited;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }
}

struct RoCaptureGuard(bool);

impl Drop for RoCaptureGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: paired with the successful `RoInitialize` on this capture thread after `CaptureWorker` drops all WinRT objects.
            unsafe { RoUninitialize() };
        }
    }
}

fn run_capture(shared: Arc<SharedCapture>) {
    let _guard = CaptureExitGuard {
        shared: shared.clone(),
    };
    let custom = shared
        .test_loop
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(f) = custom {
        f(shared.stop.clone());
        return;
    }
    // SAFETY: initializes WinRT MTA on this capture thread; `RoCaptureGuard` calls `RoUninitialize` on drop only if this succeeds.
    let _ro = RoCaptureGuard(unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok());
    let mut worker = CaptureWorker::new(shared);
    worker.run();
}

fn clear_texture_black(dev: &GpuDevice, tex: &ID3D11Texture2D) {
    if let Ok(res) = tex.cast::<ID3D11Resource>() {
        let mut rtv = None;
        // SAFETY: `res` is a render-target texture on `dev` and `rtv` is a valid out-pointer.
        if unsafe { dev.device.CreateRenderTargetView(&res, None, Some(&mut rtv)) }.is_ok()
            && let Some(rtv) = rtv
        {
            // SAFETY: `rtv` belongs to `dev` and callers hold `dev.gate`.
            unsafe {
                dev.context
                    .ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            }
        }
    }
}

#[cfg(test)]
pub(crate) struct FrameFeed(CaptureWorker);

#[cfg(test)]
impl FrameFeed {
    pub(crate) fn new(out: &OutputCapture, dev: &Arc<GpuDevice>) -> Self {
        let mut w = CaptureWorker::new(out.shared.clone());
        w.dev = Some(dev.clone());
        *out.shared.dev_shared.lock().unwrap() = Some(dev.clone());
        Self(w)
    }

    pub(crate) fn backend_up(&mut self) {
        let dev = self.0.dev.clone().unwrap();
        let (w, h) = (self.0.shared.info.width, self.0.shared.info.height);
        self.0.setup_frames(&dev, w, h, w, h, 0).unwrap();
        self.0.frames_at_up = self.0.shared.frame_count.load(Ordering::Acquire);
    }

    pub(crate) fn backend_lost(&mut self) {
        self.0.reset_backend("access lost");
    }

    pub(crate) fn frame(&mut self, tex: &ID3D11Texture2D) {
        let full = Rect::new(0, 0, self.0.src_w, self.0.src_h);
        self.0.ingest(tex, None, (full, 100.0)).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_output_info() -> OutputInfo {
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
        }
    }

    fn test_request() -> KeyframeRequest {
        KeyframeRequest {
            ts: Utc::now(),
            app: String::new(),
            exe_path: String::new(),
            title: String::new(),
            context: String::new(),
            force: false,
            max_width: 1280,
            dirty_min_percent: 0.5,
            site: String::new(),
            keyframe: true,
            replay_sample: false,
            trigger: false,
            secrets: None,
            bounds: Rect::new(0, 0, 1920, 1080),
            mask_only: false,
            bench: false,
            foreground: true,
        }
    }

    #[test]
    fn discard_pending_keyframe_counts_panic_drop() {
        let _why = br_testwhy::why!("PRIVACY / Bc2 (f88a64a, 3a0a9e3): panic could deliver a staged frame grabbed before panic; discard_pending_keyframe must bump panic_epoch and count drop");
        let delivered = Arc::new(AtomicU64::new(0));
        let delivered_cb = delivered.clone();
        let out = OutputCapture::new(
            test_output_info(),
            Arc::new(GpuDeviceCache::new()),
            Arc::new(move |_| {
                delivered_cb.fetch_add(1, Ordering::AcqRel);
            }),
        );
        let override_delivered = Arc::new(AtomicU64::new(0));
        let override_cb = override_delivered.clone();
        out.set_grab_override(Some(Arc::new(move |_| {
            override_cb.fetch_add(1, Ordering::AcqRel);
        })));

        let mut worker = CaptureWorker::new(out.shared.clone());
        let epoch = out.shared.panic_epoch.load(Ordering::Acquire);
        worker.pending_grab = Some(PendingGrab {
            req: test_request(),
            epoch,
            w: 64,
            h: 64,
            stamp: 1,
        });

        out.discard_pending_keyframe();
        worker.finish_grab();

        assert_eq!(1, out.drop_panic());
        assert_eq!(0, delivered.load(Ordering::Acquire));
        assert_eq!(0, override_delivered.load(Ordering::Acquire));
    }

    #[test]
    fn a_picture_copied_during_a_panic_is_not_delivered() {
        let _why = br_testwhy::why!("D-15 C2: a screenshot that was being copied when screenshots were dropped was still delivered, because the check ran only before the copy; it runs again right before delivery");
        let delivered = Arc::new(AtomicU64::new(0));
        let cb = delivered.clone();
        let out = OutputCapture::new(
            test_output_info(),
            Arc::new(GpuDeviceCache::new()),
            Arc::new(move |_| {
                cb.fetch_add(1, Ordering::AcqRel);
            }),
        );
        let worker = CaptureWorker::new(out.shared.clone());
        let epoch = out.shared.panic_epoch.load(Ordering::Acquire);
        worker.deliver(KeyframeGrab::alloc(0, test_request(), 64, 64, 1), epoch);
        assert_eq!(1, delivered.load(Ordering::Acquire));
        out.discard_pending_keyframe();
        worker.deliver(KeyframeGrab::alloc(0, test_request(), 64, 64, 2), epoch);
        assert_eq!((1, 1), (delivered.load(Ordering::Acquire), out.drop_panic()));
    }

    #[test]
    fn attaching_to_the_input_desktop_keeps_one_handle() {
        let _why = br_testwhy::why!("A2: every capture start closed the desktop handle while the thread was still on that desktop, which Windows refuses, so each start leaked one handle; ThreadDesktop closes the previous handle after the switch and the last one at thread end");
        let handles = || {
            let mut n = 0u32;
            // SAFETY: GetCurrentProcess returns a pseudo-handle and n is a valid out-pointer.
            unsafe {
                windows::Win32::System::Threading::GetProcessHandleCount(
                    windows::Win32::System::Threading::GetCurrentProcess(),
                    &mut n,
                )
            }
            .unwrap();
            i64::from(n)
        };
        let before = handles();
        thread::spawn(|| {
            let mut d = ThreadDesktop::new();
            for _ in 0..2000 {
                d.attach_input();
            }
        })
        .join()
        .unwrap();
        let grown = handles() - before;
        assert!(grown < 1000, "{grown} handles left");
    }

    #[test]
    fn a_queued_screenshot_is_checked_again_at_grab_and_delivery() {
        let _why = br_testwhy::why!("s20 A1: a queued screenshot was taken without asking the guard again, so an excluded window that came to front was stored under the old app; the check runs before the grab and before delivery, and bench requests have none");
        let out = OutputCapture::new(
            test_output_info(),
            Arc::new(GpuDeviceCache::new()),
            Arc::new(|_| {}),
        );
        let mut worker = CaptureWorker::new(out.shared.clone());
        out.set_guarded_keyframe(test_request(), Arc::new(|| false));
        assert!(worker.take_approved().is_none());
        assert!(out.pending_keyframe().is_none());
        assert_eq!(1, out.drop_guard());

        out.set_guarded_keyframe(test_request(), Arc::new(|| true));
        let q = worker.take_approved().expect("still allowed");
        worker.pending_grab = Some(PendingGrab {
            req: q.req,
            epoch: out.shared.panic_epoch.load(Ordering::Acquire),
            w: 64,
            h: 64,
            stamp: 1,
        });
        worker.pending_check = Some(Arc::new(|| false));
        worker.finish_grab();
        assert_eq!(2, out.drop_guard());

        out.set_pending_keyframe(Some(KeyframeRequest {
            bench: true,
            ..test_request()
        }));
        assert!(worker.take_approved().is_some_and(|q| q.req.bench));
        assert_eq!(2, out.drop_guard());
        assert!(!worker.has_new_frame(), "no grab before the first frame");
    }

    #[test]
    fn a_changed_screen_is_told_once_until_the_next_sample() {
        let _why = br_testwhy::why!("a528c62d on the Optiplex: nothing knew that a screen had changed after its last replay sample, so the search frame at 0:00 of a saved replay showed the picture from before the change; the change is told once, and the sample that takes it moves it to its own time");
        let devices = GpuDeviceCache::new();
        let Some(dev) = GpuDevices::adapters().into_iter().find_map(|a| devices.get(a.luid).ok()) else {
            eprintln!("no GPU: skipped");
            return;
        };
        let out = OutputCapture::new(test_output_info(), Arc::new(GpuDeviceCache::new()), Arc::new(|_| {}));
        type Told = (i32, Option<DateTime<Utc>>);
        let told: Arc<Mutex<Vec<Told>>> = Arc::new(Mutex::new(Vec::new()));
        let cb = told.clone();
        out.set_on_change(Arc::new(move |m, at| cb.lock().unwrap().push((m, at))));
        let mut feed = FrameFeed::new(&out, &dev);
        feed.backend_up();
        let tex = feed.0.latest.clone().unwrap();
        let mut picture = None;
        // SAFETY: the descriptor of a live texture creates a second one like it on the same device.
        unsafe {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut d);
            dev.device.CreateTexture2D(&d, None, Some(&mut picture)).unwrap();
        }
        let picture = picture.unwrap();
        let small = Rect::new(0, 0, 10, 10);
        let take = || std::mem::take(&mut *told.lock().unwrap());
        feed.frame(&picture);
        feed.frame(&picture);
        assert_eq!(vec![(0, None)], take());
        let req = KeyframeRequest { replay_sample: true, keyframe: false, ..test_request() };
        let at = req.ts;
        feed.0.grab(QueuedKeyframe { req, check: None }, 0).unwrap();
        assert_eq!(vec![(0, Some(at))], take());
        feed.0.ingest(&picture, None, (small, 0.2)).unwrap();
        assert!(take().is_empty(), "too small for a new sample");
        feed.0.ingest(&picture, None, (small, 0.4)).unwrap();
        assert_eq!(vec![(0, None)], take());
    }
}
