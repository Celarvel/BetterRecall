// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Per-output DXGI Desktop Duplication thread (`Capture\OutputCapture.cs`).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Resource,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutput5, IDXGIOutputDuplication,
};
use windows::Win32::System::Memory::{VirtualLock, VirtualUnlock};
use windows::Win32::System::Performance::QueryPerformanceFrequency;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};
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
use crate::native::{Rect, qpc, tick_count64};
use crate::util::{AgentLog, HighResTimer, RetryBackoff};

/// Keyframe request sent from [`crate::capture::CaptureService`] to one [`OutputCapture`].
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
    /// D4: true for benchmark probe grabs; never allowed to enter the real keyframe store path.
    pub bench: bool,
    /// 0.4.6 P4: the foreground window is on this monitor; its keyframe is read first.
    pub foreground: bool,
}

/// Grabbed, downscaled BGRA keyframe. Zeroes its pixel buffer on drop.
pub struct KeyframeGrab {
    pub monitor: i32,
    pub request: KeyframeRequest,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pixels: Vec<u8>,
    pub grab_ticks: i64,
    /// Optional live counter for tests that verify grabs are zeroed and freed promptly.
    live_counter: Option<Arc<AtomicI64>>,
    /// 0.4.6 P1 (P-Q2): pixels pinned in RAM via `VirtualLock` while held for OCR retry.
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

    /// 0.4.6 P1 (P-Q2): pins the pixel buffer in RAM so held unredacted frames are not paged.
    pub fn lock_pixels(&mut self) -> bool {
        if self.locked || self.pixels.is_empty() {
            return self.locked;
        }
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
        self.pixels.zeroize();
        if self.locked && len > 0 {
            unsafe {
                let _ = VirtualUnlock(ptr.cast::<c_void>(), len);
            }
        }
        if let Some(ref c) = self.live_counter {
            c.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Dirty rectangle helpers (`Replay.DirtyMapper`).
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

/// Drift-free frame pacer on QPC ticks (`Replay.FramePacer`).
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

type TestLoopFn = Box<dyn FnOnce(Arc<AtomicBool>) + Send>;

struct SharedCapture {
    info: OutputInfo,
    devices: Arc<GpuDeviceCache>,
    on_grab: GrabCallback,
    stop: Arc<AtomicBool>,
    exited: (Mutex<bool>, Condvar),
    test_loop: Mutex<Option<TestLoopFn>>,
    pending_keyframe: Mutex<Option<KeyframeRequest>>,
    retry_keyframe: AtomicBool,
    replay_poll_fps: AtomicI32,
    grab_override: Mutex<Option<GrabCallback>>,
    state: Mutex<String>,
    feed_dirty: Mutex<Rect>,
    dev_shared: Mutex<Option<Arc<GpuDevice>>>,
    latest_shared: Mutex<Option<ID3D11Texture2D>>,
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
    /// Sweep 12 Bc2: bumped by a panic; grabs staged under an older value are dropped.
    panic_epoch: AtomicU64,
    /// Duplications in a row lost before their first frame; 0 once a frame arrives (sweep 12 V14).
    barren_streak: AtomicI32,
    /// Sweep 13 N10: tick (ms) of the first failed duplication try in a row; 0 while up.
    down_since: AtomicI64,
    /// Set by [`OutputCapture::retry_duplication_now`]: skip the barren back-off once.
    retry_now: AtomicBool,
    /// 0.4.6 C1: HRESULT of the last failed try (0: none or not an HRESULT).
    last_hr: AtomicI32,
    /// 0.4.6 C1: [`DownReason`] of the last failed try, as `u8`.
    last_reason: AtomicU8,
    /// 0.4.6 C1: failed tries in the current (or last) down episode.
    fail_count: AtomicU64,
    /// 0.4.6 C1: 0 none, 1 Desktop Duplication, 2 Windows.Graphics.Capture.
    backend: AtomicU8,
    /// 0.4.6 C1: adapter the capture device is made on (starts at `info.adapter_luid`).
    effective_luid: AtomicI64,
    /// 0.4.6 C1: adapter that drives the monitor (`QueryDisplayConfig`); 0 unknown.
    display_luid: AtomicI64,
    /// 0.4.6 C4: output/adapter gone or geometry drift requests an async capture rebuild.
    needs_rescan: AtomicBool,
    /// 0.4.6 C2 (H1): session-wide working adapter LUID per monitor stable_id.
    adapter_memo: Arc<Mutex<HashMap<String, i64>>>,
    /// 0.4.6 C6: per-reason frame drops in `grab` / `finish_grab`.
    drop_panic: AtomicU64,
    drop_device_changed: AtomicU64,
    drop_map_failed: AtomicU64,
    drop_rotation_blocked: AtomicU64,
    drop_bench_orphan: AtomicU64,
}

/// 0.4.6 C1: why an output's capture is down.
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
}

impl DownReason {
    /// `DXGI_ERROR_UNSUPPORTED`: Desktop Duplication across adapters (hybrid laptops).
    pub const HR_UNSUPPORTED: i32 = 0x887A_0004_u32 as i32;
    /// `E_ACCESSDENIED`.
    pub const HR_ACCESS_DENIED: i32 = 0x8007_0005_u32 as i32;

    /// Maps a failing HRESULT to a reason. Pure.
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
            _ => Self::None,
        }
    }

    /// Short name for logs and diagnostics.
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
        }
    }
}

/// 0.4.6 C1: one failed capture try.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureFailure {
    pub reason: DownReason,
    /// HRESULT; 0 if none.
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

    /// A failure from a Windows error: reason from its HRESULT.
    pub fn from_error(e: &windows::core::Error) -> Self {
        let hr = e.code().0;
        Self {
            reason: DownReason::from_hr(hr),
            hr,
            detail: format!("0x{:08X}", hr as u32),
        }
    }
}

/// 0.4.6 C1: what [`OutputCapture::down_log`] says to do with a failed try.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownLog {
    Error,
    Debug,
    Silent,
}

unsafe impl Send for SharedCapture {}
unsafe impl Sync for SharedCapture {}

/// Desktop Duplication of one output (`OutputCapture.cs`).
pub struct OutputCapture {
    shared: Arc<SharedCapture>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl OutputCapture {
    pub const BARREN_MS: i64 = 5000;
    pub const BARREN_MAX_MS: i64 = 15_000;
    /// 0.4.6 C5: max time `stop()` waits for a stuck capture thread before detaching it.
    pub const STOP_WAIT_MS: u64 = 3000;

    pub fn new(info: OutputInfo, devices: Arc<GpuDeviceCache>, on_grab: GrabCallback) -> Self {
        Self::with_test_loop(info, devices, on_grab, None, Arc::new(Mutex::new(HashMap::new())))
    }

    /// 0.4.6 C2 (H1): creates an output with a session-shared working-adapter memo map.
    pub fn with_adapter_memo(
        info: OutputInfo,
        devices: Arc<GpuDeviceCache>,
        on_grab: GrabCallback,
        adapter_memo: Arc<Mutex<HashMap<String, i64>>>,
    ) -> Self {
        Self::with_test_loop(info, devices, on_grab, None, adapter_memo)
    }

    /// 0.4.6 C5 test seam: runs `loop_fn` instead of the DXGI capture worker.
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
        )
    }

    fn with_test_loop(
        info: OutputInfo,
        devices: Arc<GpuDeviceCache>,
        on_grab: GrabCallback,
        test_loop: Option<TestLoopFn>,
        adapter_memo: Arc<Mutex<HashMap<String, i64>>>,
    ) -> Self {
        Self {
            shared: Arc::new(SharedCapture {
                devices,
                on_grab,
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
                info,
            }),
            thread: Mutex::new(None),
        }
    }

    pub fn info(&self) -> &OutputInfo {
        &self.shared.info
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
        let mut slot = self
            .shared
            .pending_keyframe
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = match (slot.take(), req) {
            (Some(mut prev), Some(mut next)) if !prev.bench && !next.bench => {
                if !prev.mask_only && next.mask_only {
                    prev.force |= next.force;
                    prev.keyframe |= next.keyframe;
                    prev.replay_sample |= next.replay_sample;
                    prev.trigger |= next.trigger;
                    Some(prev)
                } else {
                    next.force |= prev.force;
                    next.keyframe |= prev.keyframe;
                    next.replay_sample |= prev.replay_sample;
                    next.trigger |= prev.trigger;
                    next.mask_only &= prev.mask_only;
                    Some(next)
                }
            }
            // Sweep 13 N9: a benchmark request never replaces a pending real one (the real
            // keyframe would be lost); the bench sets its request again a moment later.
            (Some(prev), Some(next)) if !prev.bench && next.bench => Some(prev),
            (_, req) => req,
        };
    }

    /// Sweep 12 Bc2 (panic): drops the queued request and any grab already staged from it.
    pub fn discard_pending_keyframe(&self) {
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
            .clone()
    }

    /// D4: drops any pending request marked `bench` so an output without duplication cannot
    /// deliver it to the real keyframe pipeline after the benchmark ends.
    pub fn clear_pending_bench_keyframe(&self) {
        let mut slot = self
            .shared
            .pending_keyframe
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|r| r.bench) {
            *slot = None;
        }
    }

    /// TH1: next request grabs again even when no new desktop frame arrived.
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

    /// 0.4.6 C6: grabs dropped in `finish_grab` because the panic epoch advanced.
    pub fn drop_panic(&self) -> u64 {
        self.shared.drop_panic.load(Ordering::Acquire)
    }

    /// 0.4.6 C6: grabs dropped in `finish_grab` because the D3D device or scaler changed.
    pub fn drop_device_changed(&self) -> u64 {
        self.shared.drop_device_changed.load(Ordering::Acquire)
    }

    /// 0.4.6 C6: grabs dropped in `finish_grab` because staging `Map` failed.
    pub fn drop_map_failed(&self) -> u64 {
        self.shared.drop_map_failed.load(Ordering::Acquire)
    }

    /// 0.4.6 C6: grabs dropped in `grab` because output rotation exceeded GPU cap.
    pub fn drop_rotation_blocked(&self) -> u64 {
        self.shared.drop_rotation_blocked.load(Ordering::Acquire)
    }

    /// 0.4.6 C6: bench grabs dropped because the override cleared before `finish_grab`.
    pub fn drop_bench_orphan(&self) -> u64 {
        self.shared.drop_bench_orphan.load(Ordering::Acquire)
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

    /// 0.4.6 C5: signals stop and waits up to `limit` for the capture thread to exit.
    /// Returns `true` if the thread exited (or was not running), `false` if detached on timeout.
    pub fn stop_within(&self, limit: Duration) -> bool {
        self.shared.stop.store(true, Ordering::Release);
        let mut clean = true;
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

    /// True if frame textures made for `old` sizes and rotation serve `now`. Pure (T3).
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

    /// A duplication lost before delivering a frame and within `BARREN_MS` of coming up. Pure.
    pub const fn barren(frames_since_up: i64, lived_ms: i64) -> bool {
        frames_since_up == 0 && lived_ms < Self::BARREN_MS
    }

    /// A new duplication may be tried: 1 s after `last_try` and past `barren_next_at`. Pure.
    pub const fn retry_due(now: i64, last_try: i64, barren_next_at: i64) -> bool {
        now - last_try >= 1000 && now >= barren_next_at
    }

    /// Barren duplications in a row after which the output counts as stalled.
    pub const STALL_STREAK: i32 = 2;
    /// Every this many barren duplications in a row, the D3D device is made again too.
    pub const RENEW_DEVICE_EVERY: i32 = 3;

    /// The output delivers no frames: its last `streak` duplications died before a frame. Pure.
    pub const fn stalled_streak(streak: i32) -> bool {
        streak >= Self::STALL_STREAK
    }

    /// The next duplication also gets a new D3D device: a duplication on the same device kept
    /// losing access before its first frame (sweep 12 V14, after an agent restart). Pure.
    pub const fn renew_device_due(streak: i32) -> bool {
        streak > 0 && streak % Self::RENEW_DEVICE_EVERY == 0
    }

    /// Sweep 13 N10: a duplication that never comes up for this long counts as stalled.
    pub const DOWN_STALL_MS: i64 = 10_000;
    /// 0.4.6 C1: while down, one debug line at most this often.
    pub const DOWN_DEBUG_EVERY_MS: i64 = 60_000;
    /// 0.4.6 C1: a new down episode with the same reason logs an error again only after this
    /// long (caps a flapping output).
    pub const DOWN_ERROR_AGAIN_MS: i64 = 600_000;

    /// 0.4.6 C1: how a failed try is logged. `Error` for the first failure of an episode (at
    /// most once per [`Self::DOWN_ERROR_AGAIN_MS`]) or when the reason differs from the last
    /// error line's (at most once per [`Self::DOWN_DEBUG_EVERY_MS`]); else `Debug` at most
    /// once per [`Self::DOWN_DEBUG_EVERY_MS`]; else `Silent`. `last_*_at` 0: never. Pure.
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

    /// 0.4.6 C4: consecutive `OutputGone`/`AdapterGone` tries before requesting a rescan.
    pub const RESCAN_AFTER_TRIES: i32 = 3;

    /// 0.4.6 C4: true once `gone_streak` reaches [`Self::RESCAN_AFTER_TRIES`] on a gone error. Pure.
    pub const fn rescan_due(reason: DownReason, gone_streak: i32) -> bool {
        matches!(reason, DownReason::OutputGone | DownReason::AdapterGone)
            && gone_streak >= Self::RESCAN_AFTER_TRIES
    }

    /// 0.4.6 C4: true when the live desktop size of a duplication differs from stored `OutputInfo`. Pure.
    pub const fn geometry_drift(info: (i32, i32), desk: (i32, i32)) -> bool {
        info.0 != desk.0 || info.1 != desk.1
    }

    pub fn needs_rescan(&self) -> bool {
        self.shared.needs_rescan.load(Ordering::Acquire)
    }

    pub fn take_needs_rescan(&self) -> bool {
        self.shared.needs_rescan.swap(false, Ordering::AcqRel)
    }

    /// Test helper (0.4.6 C4): flags this output as needing a capture rescan.
    pub fn set_needs_rescan_for_test(&self, v: bool) {
        self.shared.needs_rescan.store(v, Ordering::Release);
    }

    /// 0.4.6 C1: why the output is down; [`DownReason::None`] while it is up.
    pub fn down_reason(&self) -> DownReason {
        if self.shared.down_since.load(Ordering::Acquire) == 0 {
            DownReason::None
        } else {
            self.last_reason()
        }
    }

    /// 0.4.6 C1: reason of the last failed try, kept after recovery (diagnostics).
    pub fn last_reason(&self) -> DownReason {
        DownReason::from_u8(self.shared.last_reason.load(Ordering::Acquire))
    }

    /// 0.4.6 C1: HRESULT of the last failed try (0: none).
    pub fn last_hr(&self) -> i32 {
        self.shared.last_hr.load(Ordering::Acquire)
    }

    /// 0.4.6 C1: failed tries in the current (or last) down episode.
    pub fn fail_count(&self) -> u64 {
        self.shared.fail_count.load(Ordering::Acquire)
    }

    /// 0.4.6 C1: capture backend name for diagnostics.
    pub fn backend_name(&self) -> &'static str {
        Self::backend_label(self.shared.backend.load(Ordering::Acquire))
    }

    /// Pure.
    pub const fn backend_label(backend: u8) -> &'static str {
        match backend {
            1 => "duplication",
            2 => "wgc",
            _ => "none",
        }
    }

    /// 0.4.6 C1: adapter the capture device is made on.
    pub fn effective_adapter_luid(&self) -> i64 {
        self.shared.effective_luid.load(Ordering::Acquire)
    }

    /// 0.4.6 C1: adapter that drives the monitor (0: unknown or not looked up yet).
    pub fn display_adapter_luid(&self) -> i64 {
        self.shared.display_luid.load(Ordering::Acquire)
    }

    /// Test helper: sets the down state as a failed try would (no thread needed).
    pub fn set_down_for_test(&self, reason: DownReason, hr: i32, display_luid: i64) {
        self.shared
            .down_since
            .store(if reason == DownReason::None { 0 } else { tick_count64().max(1) }, Ordering::Release);
        self.shared.last_reason.store(reason as u8, Ordering::Release);
        self.shared.last_hr.store(hr, Ordering::Release);
        self.shared.display_luid.store(display_luid, Ordering::Release);
    }

    /// The duplication has failed every try since `down_since` (0: it is up) for
    /// [`Self::DOWN_STALL_MS`] or more at `now`. Pure.
    pub const fn down_stalled(down_since: i64, now: i64) -> bool {
        down_since > 0 && now - down_since >= Self::DOWN_STALL_MS
    }

    /// True while this output delivers no frames: its duplications die before a frame
    /// (see [`Self::stalled_streak`]) or never come up (sweep 13 N10).
    pub fn stalled(&self) -> bool {
        Self::stalled_streak(self.shared.barren_streak.load(Ordering::Acquire))
            || Self::down_stalled(
                self.shared.down_since.load(Ordering::Acquire),
                tick_count64(),
            )
    }

    /// Tries a new duplication at once instead of waiting out the back-off (session unlock).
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

struct CaptureWorker {
    shared: Arc<SharedCapture>,
    timer: HighResTimer,
    dev: Option<Arc<GpuDevice>>,
    dup: Option<IDXGIOutputDuplication>,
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
    poll_pacer: Option<FramePacer>,
    last_poll_fps: i32,
    pending_grab: Option<PendingGrab>,
    resets: i64,
    reset_logged_at: i64,
    up_at: i64,
    frames_at_up: u64,
    lost_why: Option<String>,
    barren: RetryBackoff,
    /// 0.4.6 C1: when a failed try was last logged at error / debug (0: never).
    down_error_at: i64,
    down_debug_at: i64,
    /// 0.4.6 C1: reason of the last error line.
    down_error_reason: DownReason,
    /// 0.4.6 C1: failed tries since the last log line.
    down_tries_since_log: u64,
    /// 0.4.6 C1: the driving adapter was looked up for this output.
    display_checked: bool,
    /// 0.4.6 C4: consecutive `OutputGone` / `AdapterGone` tries.
    gone_streak: i32,
    /// 0.4.6 C2 (H1): gathered candidate adapters for the current down episode.
    candidates: Option<Vec<(AdapterCandidate, Option<IDXGIOutput>)>>,
    /// 0.4.6 C2 (H1): true once H1 tried every candidate adapter and all failed.
    h1_exhausted: bool,
}

impl CaptureWorker {
    fn new(shared: Arc<SharedCapture>) -> Self {
        Self {
            shared,
            timer: HighResTimer::new(),
            dev: None,
            dup: None,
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
            poll_pacer: None,
            last_poll_fps: 0,
            pending_grab: None,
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
        }
    }

    /// A duplication try failed (sweep 13 N10, 0.4.6 C1). The first failure of a down episode
    /// is logged at error with reason, HRESULT and adapters, then a debug line at most once a
    /// minute (see [`OutputCapture::down_log`]).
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

    /// 0.4.6 C1: the error line for a failed try.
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

    fn run(&mut self) {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        }
        let freq = qpc_frequency();
        while !self.shared.stop.load(Ordering::Acquire) {
            if self.dup.is_none() && !self.try_create_duplication() {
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
                let mut deadline = if has_pending { now } else { now + freq / 4 };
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

            let epoch = self.shared.panic_epoch.load(Ordering::Acquire);
            let req = self
                .shared
                .pending_keyframe
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(req) = req
                && let Err(e) = self.grab(req, epoch)
            {
                self.handle_error(&e);
            }
        }
        self.reset_duplication("stop");
        self.dispose_frame_resources();
    }

    fn handle_error(&mut self, msg: &str) {
        AgentLog::warn(&format!("capture {}: {msg}", self.shared.info.index));
        self.reset_duplication("error");
        self.drop_device_if_removed();
        thread::sleep(Duration::from_millis(500));
    }

    fn find_dxgi_output(&self, luid: i64) -> Option<IDXGIOutput> {
        let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok()?;
        let adapter = GpuDevices::find_adapter(&factory, luid)?;
        let mut i = 0u32;
        while let Ok(o) = unsafe { adapter.EnumOutputs(i) } {
            i += 1;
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
                let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }
                    .map_err(|e| CaptureFailure::from_error(&e))?;
                let adapter = GpuDevices::find_adapter(&factory, luid)
                    .ok_or_else(|| CaptureFailure::new(DownReason::AdapterGone, "adapter gone"))?;
                let mut found: Option<IDXGIOutput> = None;
                let mut i = 0u32;
                while let Ok(o) = unsafe { adapter.EnumOutputs(i) } {
                    i += 1;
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
            unsafe { o5.DuplicateOutput1(&dev.device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) }
        } else {
            let o1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| CaptureFailure::from_error(&e))?;
            unsafe { o1.DuplicateOutput(&dev.device) }
        }
        .map_err(|e| CaptureFailure::from_error(&e))?;

        let desc = unsafe { dup.GetDesc() };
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

    fn try_create_duplication(&mut self) -> bool {
        let now = tick_count64();
        if self.shared.retry_now.swap(false, Ordering::AcqRel) {
            self.barren.succeeded();
            self.last_retry = 0;
        }
        if !OutputCapture::retry_due(now, self.last_retry, self.barren.next_at()) {
            return false;
        }
        self.last_retry = now;
        // DXGI duplicates the desktop the thread is attached to: follow the input desktop, as the
        // Desktop Duplication sample does before each DuplicateOutput.
        attach_input_desktop();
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
                self.dup = Some(dup);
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

    fn setup_frames(
        &mut self,
        dev: &Arc<GpuDevice>,
        tex_w: i32,
        tex_h: i32,
        desk_w: i32,
        desk_h: i32,
        rotation: i32,
    ) -> Result<(), String> {
        let _gate = dev.gate.lock().unwrap_or_else(|e| e.into_inner());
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

    fn reset_duplication(&mut self, why: &str) {
        if self.dup.take().is_none() {
            return;
        }
        self.set_state(why);
        if why == "stop" {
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
                "duplication on output {} lost: {why} after {lived} ms, {frames} frames ({} so far{suffix}",
                self.shared.info.index, self.resets
            ));
        }
    }

    fn acquire(&mut self, timeout_ms: u32) -> Result<(), String> {
        let Some(dup) = self.dup.clone() else {
            return Ok(());
        };
        self.shared.acquire_count.fetch_add(1, Ordering::Relaxed);
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let r = unsafe { dup.AcquireNextFrame(timeout_ms, &mut info, &mut resource) };
        if let Err(e) = r {
            if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(());
            }
            if e.code() == DXGI_ERROR_ACCESS_LOST {
                self.shared.access_lost.fetch_add(1, Ordering::Relaxed);
                self.reset_duplication("access lost");
                return Ok(());
            }
            return Err(format!("AcquireNextFrame: {e}"));
        }

        let process_res = (|| -> Result<(), String> {
            if info.LastPresentTime == 0 || info.AccumulatedFrames == 0 {
                return Ok(()); // pointer-only update
            }
            self.shared.frame_count.fetch_add(1, Ordering::Relaxed);
            if self.shared.barren_streak.swap(0, Ordering::AcqRel) != 0 {
                self.barren.succeeded();
            }
            let res = resource.ok_or_else(|| "AcquireNextFrame resource null".to_string())?;
            let tex: ID3D11Texture2D = res
                .cast()
                .map_err(|e| format!("AcquireNextFrame texture cast: {e}"))?;
            let Some(dev) = self.dev.clone() else {
                return Ok(());
            };
            let _g = dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            if self.rotation_blocked {
                return Ok(());
            }
            let Some(latest) = self.latest.clone() else {
                return Ok(());
            };
            if let Some(ref mut rotator) = self.rotator {
                let mut td = D3D11_TEXTURE2D_DESC::default();
                unsafe { tex.GetDesc(&mut td) };
                if td.Width != self.tex_w as u32 || td.Height != self.tex_h as u32 {
                    self.rotation_blocked = true;
                    clear_texture_black(&dev, &latest);
                    AgentLog::warn(&format!(
                        "output {}: rotated frame is {}x{}, expected {}x{}; recorded black",
                        self.shared.info.index, td.Width, td.Height, self.tex_w, self.tex_h
                    ));
                    return Ok(());
                }
                if let Some(ref raw) = self.raw {
                    let raw_res: ID3D11Resource = raw.cast().map_err(|e| e.to_string())?;
                    let tex_res: ID3D11Resource = tex.cast().map_err(|e| e.to_string())?;
                    unsafe { dev.context.CopyResource(&raw_res, &tex_res) };
                    rotator.run(raw, false)?;
                    let latest_res: ID3D11Resource = latest.cast().map_err(|e| e.to_string())?;
                    let out_res: ID3D11Resource =
                        rotator.output.cast().map_err(|e| e.to_string())?;
                    unsafe { dev.context.CopyResource(&latest_res, &out_res) };
                }
            } else {
                let latest_res: ID3D11Resource = latest.cast().map_err(|e| e.to_string())?;
                let tex_res: ID3D11Resource = tex.cast().map_err(|e| e.to_string())?;
                unsafe { dev.context.CopyResource(&latest_res, &tex_res) };
            }

            let (dirty_rect, dirty_pct) = self.process_changes(&dup, info.TotalMetadataBufferSize);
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
            Ok(())
        })();

        let _ = unsafe { dup.ReleaseFrame() };
        process_res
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

        let mut union_rect = Rect::default();
        let mut dirty_area = 0i64;
        for dr in &self.dirty_buf[..dirty_n] {
            dirty_area += (dr.right - dr.left) as i64 * (dr.bottom - dr.top) as i64;
            union_rect = DirtyMapper::union(union_rect, Rect::from_win32(*dr));
        }
        for mr in &self.move_buf[..move_n] {
            // Sweep 8 S1-13 (recheck): moved content (scroll, drag) changes the screen too;
            // its destination counts toward the change, or a scroll-only frame read as 0 %.
            let d = mr.DestinationRect;
            dirty_area += (d.right - d.left) as i64 * (d.bottom - d.top) as i64;
            union_rect = DirtyMapper::union(union_rect, Rect::from_win32(d));
        }
        let pct = 100.0 * dirty_area as f64 / ((self.src_w as i64) * (self.src_h as i64)).max(1) as f64;
        let dirty_pct = if dirty_n == 0 && move_n == 0 { 1.0 } else { pct };
        if self.rotation != 0 && !DirtyMapper::is_empty(union_rect) {
            union_rect =
                OutputRotation::texture_to_desktop(union_rect, self.tex_w, self.tex_h, self.rotation);
        }
        (union_rect, dirty_pct)
    }

    fn grab(&mut self, req: KeyframeRequest, epoch: u64) -> Result<(), String> {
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
        // Sweep 13 N9: a benchmark grab leaves the change gates (and a pending retry) alone, so
        // a still screen is not left without its next real keyframe or text read.
        if !req.bench && self.shared.retry_keyframe.swap(false, Ordering::AcqRel) {
            self.keyframe_gate.invalidate();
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
            self.sample_gate.reset();
        }
        self.pending_grab = Some(PendingGrab {
            req,
            epoch,
            w,
            h,
            stamp,
        });
        self.shared
            .grab_ticks
            .fetch_add((qpc() - t0).max(0) as u64, Ordering::Relaxed);
        Ok(())
    }

    fn finish_grab(&mut self) {
        let Some(pg) = self.pending_grab.take() else {
            return;
        };
        if pg.epoch != self.shared.panic_epoch.load(Ordering::Acquire) {
            self.shared.drop_panic.fetch_add(1, Ordering::Relaxed);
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
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        src_ptr.add(y * row_pitch),
                        dst.as_mut_ptr().add(y * dst_stride),
                        row_bytes,
                    );
                }
            }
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
        let deliver = self
            .shared
            .grab_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // Sweep 13 N9: the bench override takes only bench grabs; real ones still reach the
        // keyframe pipeline while a benchmark runs.
        if !grab.request.bench {
            (self.shared.on_grab)(grab);
        } else if let Some(cb) = deliver {
            cb(grab);
        } else {
            // D4: bench requests bypass guardrails/secrets; never deliver to the real store path.
            self.shared
                .drop_bench_orphan
                .fetch_add(1, Ordering::Relaxed);
            AgentLog::warn("capture: dropped orphaned bench keyframe grab");
        }
    }
}

/// Attaches the calling thread to the current input desktop; ignored when that fails (the
/// secure desktop, or a thread that already owns windows).
fn attach_input_desktop() {
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, OpenInputDesktop,
        SetThreadDesktop,
    };
    const GENERIC_ALL: u32 = 0x1000_0000;
    unsafe {
        if let Ok(desk) = OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(GENERIC_ALL),
        ) {
            let _ = SetThreadDesktop(desk);
            let _ = CloseDesktop(desk);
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
    let mut worker = CaptureWorker::new(shared);
    worker.run();
}

fn clear_texture_black(dev: &GpuDevice, tex: &ID3D11Texture2D) {
    if let Ok(res) = tex.cast::<ID3D11Resource>() {
        let mut rtv = None;
        if unsafe { dev.device.CreateRenderTargetView(&res, None, Some(&mut rtv)) }.is_ok()
            && let Some(rtv) = rtv
        {
            unsafe {
                dev.context
                    .ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            }
        }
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
}
