// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WASAPI shared-mode loopback and microphone capture (`Audio\Wasapi.cs`).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, E_NOINTERFACE, HANDLE, S_OK, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceCompletionHandler, IAudioCaptureClient,
    IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, WAVEFORMATEX, eCapture, eConsole,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, w};

use crate::capture::output_capture::OutputCapture;
use crate::native::{current_process_id, qpc, to_wide_z};
use crate::util::AgentLog;

const PACKET_WAIT_MS: u32 = 40;
pub const WAVE_FORMAT_PCM: u16 = 1;
pub const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

pub fn wave_format_pcm16(rate: u32, channels: u16) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM,
        nChannels: channels,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * channels as u32 * 2,
        nBlockAlign: channels * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

pub fn wave_format_float32(rate: u32, channels: u16) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: channels,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * channels as u32 * 4,
        nBlockAlign: channels * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PcmFormat {
    pub sample_rate: i32,
    pub channels: i32,
    pub is_float: bool,
    pub bits_per_sample: i32,
}

impl PcmFormat {
    pub const fn block_align(self) -> usize {
        (self.channels * self.bits_per_sample / 8) as usize
    }
}

pub type PcmHandler = Arc<dyn Fn(&[u8], usize, i64, bool) + Send + Sync>;

pub trait CaptureStream: Send + Sync {
    fn ended(&self) -> bool;
    fn stop(&self);
}

struct ReadyState {
    ready: bool,
    error: Option<String>,
}

struct WasapiShared {
    source: String,
    requested: WAVEFORMATEX,
    handler: PcmHandler,
    startup_for_test: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
    stop: AtomicBool,
    lost: AtomicBool,
    ended: AtomicBool,
    packets: AtomicI64,
    format: Mutex<PcmFormat>,
    ready: Mutex<ReadyState>,
    ready_cv: Condvar,
}

pub struct WasapiCapture {
    shared: Arc<WasapiShared>,
    thread: Mutex<Option<JoinHandle<()>>>,
    disposed: AtomicBool,
}

impl std::fmt::Debug for WasapiCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasapiCapture")
            .field("source", &self.shared.source)
            .field("lost", &self.lost())
            .finish()
    }
}

impl WasapiCapture {
    pub fn start(
        source: &str,
        requested: WAVEFORMATEX,
        handler: PcmHandler,
    ) -> Result<Self, String> {
        Self::start_core(source, requested, handler, None, Duration::from_secs(5))
    }

    pub fn start_for_test(
        source: &str,
        handler: PcmHandler,
        startup: Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
        ready_timeout: Duration,
    ) -> Result<Self, String> {
        Self::start_core(
            source,
            wave_format_pcm16(48_000, 2),
            handler,
            Some(startup),
            ready_timeout,
        )
    }

    fn start_core(
        source: &str,
        requested: WAVEFORMATEX,
        handler: PcmHandler,
        startup_for_test: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
        ready_timeout: Duration,
    ) -> Result<Self, String> {
        let shared = Arc::new(WasapiShared {
            source: source.to_string(),
            requested,
            handler,
            startup_for_test,
            stop: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            packets: AtomicI64::new(0),
            format: Mutex::new(PcmFormat::default()),
            ready: Mutex::new(ReadyState {
                ready: false,
                error: None,
            }),
            ready_cv: Condvar::new(),
        });

        let bg = shared.clone();
        let name = format!("wasapi-{source}");
        let handle = thread::Builder::new()
            .name(name)
            .spawn(move || run_wasapi(bg))
            .map_err(|e| format!("spawn wasapi thread: {e}"))?;

        let cap = Self {
            shared: shared.clone(),
            thread: Mutex::new(Some(handle)),
            disposed: AtomicBool::new(false),
        };

        let mut g = shared.ready.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = std::time::Instant::now() + ready_timeout;
        while !g.ready {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                // LOCK: drop `ready` before `cap.stop()` because the capture thread acquires `ready` in `signal_ready()`.
                drop(g);
                cap.stop();
                return Err("Audio start timed out.".to_string());
            }
            let (next, _) = shared
                .ready_cv
                .wait_timeout(g, rem)
                .unwrap_or_else(|e| e.into_inner());
            g = next;
        }
        if let Some(err) = g.error.clone() {
            // LOCK: drop `ready` before `cap.stop()` so joining the capture thread cannot deadlock on `ready`.
            drop(g);
            cap.stop();
            return Err(err);
        }
        drop(g);
        Ok(cap)
    }

    pub fn format(&self) -> PcmFormat {
        *self.shared.format.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn lost(&self) -> bool {
        self.shared.lost.load(Ordering::Acquire)
    }

    pub fn packets(&self) -> i64 {
        self.shared.packets.load(Ordering::Acquire)
    }

    pub fn source(&self) -> &str {
        &self.shared.source
    }
}

impl CaptureStream for WasapiCapture {
    fn ended(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire)
    }

    fn stop(&self) {
        if self.disposed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.shared.stop.store(true, Ordering::Release);
        if let Some(h) = self
            .thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && h.thread().id() != thread::current().id()
        {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !h.is_finished() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }
}

impl Drop for WasapiCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn signal_ready(shared: &WasapiShared, err: Option<String>) {
    let mut g = shared.ready.lock().unwrap_or_else(|e| e.into_inner());
    if g.ready {
        return;
    }
    g.ready = true;
    g.error = err;
    shared.ready_cv.notify_all();
}

fn run_wasapi(shared: Arc<WasapiShared>) {
    // SAFETY: GetCurrentThread() returns the valid pseudo-handle for this thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    if let Some(ref test_fn) = shared.startup_for_test {
        match test_fn() {
            Ok(()) => signal_ready(&shared, None),
            Err(e) => signal_ready(&shared, Some(e)),
        }
        shared.ended.store(true, Ordering::Release);
        return;
    }

    // SAFETY: COM is initialized as MTA on this dedicated WASAPI capture thread.
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();

    let start_res = (|| -> Result<(IAudioClient, IAudioCaptureClient, PcmFormat, PacketEvent), String> {
        let ready = PacketEvent::new()?;
        let client = if shared.source == "loopback" {
            activate_process_loopback()?
        } else {
            activate_default_mic()?
        };
        let fmt = shared.requested;
        let mut flags =
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
        if shared.source == "loopback" {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        // SAFETY: `client` is a live IAudioClient on this MTA thread and `fmt` is a valid stack WAVEFORMATEX.
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                2_000_000,
                0,
                &fmt,
                None,
            )
        }
        .map_err(|e| format!("IAudioClient.Initialize failed ({e})"))?;

        // SAFETY: `client` was initialized with EVENTCALLBACK, and `ready` is dropped only after the client is stopped and released.
        unsafe { client.SetEventHandle(ready.0) }
            .map_err(|e| format!("SetEventHandle failed ({e})"))?;

        let pcm_fmt = PcmFormat {
            sample_rate: fmt.nSamplesPerSec as i32,
            channels: fmt.nChannels as i32,
            is_float: fmt.wFormatTag == WAVE_FORMAT_IEEE_FLOAT,
            bits_per_sample: fmt.wBitsPerSample as i32,
        };
        // SAFETY: `client` is initialized and live on this MTA thread.
        let capture: IAudioCaptureClient = unsafe { client.GetService() }
            .map_err(|e| format!("GetService failed ({e})"))?;
        // SAFETY: `client` is initialized and ready to start streaming.
        unsafe { client.Start() }.map_err(|e| format!("Start failed ({e})"))?;
        Ok((client, capture, pcm_fmt, ready))
    })();

    let (client, capture, pcm_fmt, ready) = match start_res {
        Ok(v) => {
            *shared.format.lock().unwrap_or_else(|e| e.into_inner()) = v.2;
            signal_ready(&shared, None);
            v
        }
        Err(e) => {
            signal_ready(&shared, Some(e));
            shared.ended.store(true, Ordering::Release);
            if com_ok {
                // SAFETY: paired with CoInitializeEx on this thread; no COM objects survive this error path.
                unsafe { CoUninitialize() };
            }
            return;
        }
    };

    if !shared.stop.load(Ordering::Acquire) {
        AgentLog::info(&format!(
            "audio {} started {} Hz {} ch",
            shared.source, pcm_fmt.sample_rate, pcm_fmt.channels
        ));
    }

    let mut mm_task = 0u32;
    // SAFETY: the task name is a static wide string and `mm_task` is a valid out-pointer; reverted on this thread before it ends.
    let mm = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut mm_task) }.ok();

    let block = pcm_fmt.block_align();
    while !shared.stop.load(Ordering::Acquire) {
        ready.wait(PACKET_WAIT_MS);
        while !shared.stop.load(Ordering::Acquire) {
            // SAFETY: `capture` is a live IAudioCaptureClient owned by this MTA thread.
            let pending = match unsafe { capture.GetNextPacketSize() } {
                Ok(n) => n,
                Err(e) => {
                    AgentLog::warn(&format!(
                        "audio {} device lost 0x{:08X}",
                        shared.source,
                        e.code().0 as u32
                    ));
                    shared.lost.store(true, Ordering::Release);
                    shared.stop.store(true, Ordering::Release);
                    break;
                }
            };
            if pending == 0 {
                break;
            }
            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut bflags = 0u32;
            let mut dev_pos = 0u64;
            let mut qpc_pos = 0u64;
            // SAFETY: `capture` is live and all out-pointers reference valid stack variables.
            if let Err(e) = unsafe {
                capture.GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut bflags,
                    Some(&mut dev_pos),
                    Some(&mut qpc_pos),
                )
            } {
                AgentLog::warn(&format!(
                    "audio {} GetBuffer 0x{:08X}",
                    shared.source,
                    e.code().0 as u32
                ));
                shared.lost.store(true, Ordering::Release);
                shared.stop.store(true, Ordering::Release);
                break;
            }
            let now_100 = OutputCapture::qpc_100ns(qpc());
            let t = if qpc_pos != 0 {
                qpc_pos as i64
            } else {
                now_100 - (frames as i64) * 10_000_000 / pcm_fmt.sample_rate as i64
            };
            shared.packets.fetch_add(1, Ordering::Relaxed);
            let byte_len = (frames as usize) * block;
            let slice = if !data.is_null() && byte_len > 0 {
                // SAFETY: GetBuffer succeeded and keeps `data` readable for `frames * block` bytes until ReleaseBuffer.
                unsafe { std::slice::from_raw_parts(data, byte_len) }
            } else {
                &[]
            };
            let silent = (bflags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (shared.handler)(slice, frames as usize, t, silent);
            }));
            // SAFETY: releases the packet acquired by GetBuffer with the exact frame count it returned; `slice` is no longer used.
            let _ = unsafe { capture.ReleaseBuffer(frames) };
        }
    }

    shared.ended.store(true, Ordering::Release);
    // SAFETY: `client` is still live on this MTA thread.
    let _ = unsafe { client.Stop() };
    drop(capture);
    drop(client);
    drop(ready);
    if com_ok {
        // SAFETY: paired with CoInitializeEx on this thread after `capture` and `client` are dropped.
        unsafe { CoUninitialize() };
    }
    if let Some(mm) = mm {
        // SAFETY: `mm` came from AvSetMmThreadCharacteristicsW on this same thread and is reverted once.
        let _ = unsafe { AvRevertMmThreadCharacteristics(mm) };
    }
}

pub const NO_AUDIO_DEVICE: &str = "No audio device.";

const E_NOTFOUND_HR: HRESULT = HRESULT(0x8007_0490_u32 as i32);

pub fn map_endpoint_error(hr: HRESULT) -> String {
    if hr == E_NOTFOUND_HR {
        NO_AUDIO_DEVICE.to_string()
    } else {
        format!(
            "GetDefaultAudioEndpoint: {}",
            windows::core::Error::from_hresult(hr)
        )
    }
}

fn activate_default_mic() -> Result<IAudioClient, String> {
    // SAFETY: COM is initialized as MTA on this thread; MMDeviceEnumerator is a standard in-proc CLSID.
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("CoCreateInstance MMDeviceEnumerator: {e}"))?;
    // SAFETY: `enumerator` is a valid IMMDeviceEnumerator on this MTA thread.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
        .map_err(|e| map_endpoint_error(e.code()))?;
    // SAFETY: `device` is a valid IMMDevice activating IAudioClient on this MTA thread.
    unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }
        .map_err(|e| format!("IMMDevice.Activate: {e}"))
}

struct PacketEvent(HANDLE);

impl PacketEvent {
    fn new() -> Result<Self, String> {
        // SAFETY: CreateEventW with default security and an unnamed auto-reset event has no pointer preconditions.
        unsafe { CreateEventW(None, false, false, None) }
            .map(Self)
            .map_err(|e| format!("CreateEventW: {e}"))
    }

    fn wait(&self, ms: u32) {
        // SAFETY: the event handle is owned by `self` and open.
        let _ = unsafe { WaitForSingleObject(self.0, ms) };
    }
}

impl Drop for PacketEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` is owned by this value and closed exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn activate_process_loopback() -> Result<IAudioClient, String> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: current_process_id(),
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let mut pv = std::mem::ManuallyDrop::new(PROPVARIANT::default());
    // SAFETY: `pv` is a 24-byte 64-bit PROPVARIANT wrapped in ManuallyDrop (so PropVariantClear is never called on `&mut params`);
    //  offsets 0, 8, and 16 match vt, blob.cbSize, and blob.pBlobData, and `params` stays live until after activation completes.
    unsafe {
        let raw = (&raw mut *pv).cast::<u8>();
        std::ptr::write_unaligned(raw.cast::<u16>(), VT_BLOB.0);
        std::ptr::write_unaligned(
            raw.add(8).cast::<u32>(),
            std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
        );
        std::ptr::write_unaligned(
            raw.add(16).cast::<*mut c_void>(),
            (&raw mut params).cast::<c_void>(),
        );
    }

    let handler_raw = completion_handler::create()?;
    // SAFETY: `handler_raw` is a freshly heap-allocated COM object with ref_count = 1 and a valid IActivateAudioInterfaceCompletionHandler vtable.
    let handler_iface: IActivateAudioInterfaceCompletionHandler =
        unsafe { IActivateAudioInterfaceCompletionHandler::from_raw(handler_raw.cast()) };
    let path_w = to_wide_z("VAD\\Process_Loopback");

    // SAFETY: `path_w` is NUL-terminated UTF-16, `pv` points to a valid VT_BLOB referencing live `params`, and `handler_iface` is a valid COM object.
    let op = unsafe {
        ActivateAudioInterfaceAsync(
            PCWSTR(path_w.as_ptr()),
            &IAudioClient::IID,
            Some(&*pv),
            &handler_iface,
        )
    }
    .map_err(|e| format!("ActivateAudioInterfaceAsync: {e}"))?;

    if !completion_handler::wait(handler_raw, 5000) {
        return Err("Process loopback activation timed out.".to_string());
    }
    let mut activate_hr = S_OK;
    let mut unk: Option<IUnknown> = None;
    // SAFETY: `op` completed activation and `activate_hr`/`unk` are valid out-pointers.
    unsafe { op.GetActivateResult(&mut activate_hr, &mut unk) }
        .map_err(|e| format!("GetActivateResult: {e}"))?;
    activate_hr
        .ok()
        .map_err(|e| format!("Process loopback activation: {e}"))?;
    let unk = unk.ok_or_else(|| "No IAudioClient.".to_string())?;
    unk.cast::<IAudioClient>()
        .map_err(|e| format!("QueryInterface IAudioClient: {e}"))
}

mod completion_handler {
    use super::*;

    const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
    const IID_HANDLER: GUID = GUID::from_u128(0x41d949ab_9862_444a_80f6_c261334da5eb);
    const IID_IAGILE_OBJECT: GUID = GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);

    #[repr(C)]
    struct Vtbl {
        qi: unsafe extern "system" fn(*mut Obj, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut Obj) -> u32,
        release: unsafe extern "system" fn(*mut Obj) -> u32,
        activate_completed: unsafe extern "system" fn(*mut Obj, *mut c_void) -> HRESULT,
    }

    #[repr(C)]
    pub struct Obj {
        vtbl: *const Vtbl,
        ref_count: AtomicU32,
        event: HANDLE,
    }

    static VTBL: Vtbl = Vtbl {
        qi: query_interface,
        add_ref,
        release,
        activate_completed,
    };

    pub fn create() -> Result<*mut Obj, String> {
        // SAFETY: CreateEventW with default security and unnamed manual-reset event has no pointer preconditions.
        let ev = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|e| format!("CreateEventW: {e}"))?;
        let obj = Box::new(Obj {
            vtbl: &VTBL,
            ref_count: AtomicU32::new(1),
            event: ev,
        });
        Ok(Box::into_raw(obj))
    }

    pub fn wait(obj: *mut Obj, ms: u32) -> bool {
        // SAFETY: caller holds `handler_iface` owning a reference to `obj`, so `obj` and its `event` handle remain alive.
        let ev = unsafe { (*obj).event };
        // SAFETY: `ev` is an open Win32 event handle kept alive by `handler_iface` for the duration of this wait.
        unsafe { WaitForSingleObject(ev, ms) == WAIT_OBJECT_0 }
    }

    unsafe extern "system" fn query_interface(
        self_ptr: *mut Obj,
        iid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        // SAFETY: COM passes a valid readable `iid` pointer to QueryInterface.
        let g = unsafe { *iid };
        if g == IID_IUNKNOWN || g == IID_HANDLER || g == IID_IAGILE_OBJECT {
            // SAFETY: COM passes a live `self_ptr` and valid writable `ppv`; incrementing `ref_count` accounts for the returned interface.
            unsafe {
                (*self_ptr).ref_count.fetch_add(1, Ordering::Relaxed);
                *ppv = self_ptr.cast();
            }
            S_OK
        } else {
            // SAFETY: COM requires QueryInterface to null out `*ppv` on E_NOINTERFACE and passes a valid writable `ppv`.
            unsafe {
                *ppv = std::ptr::null_mut();
            }
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn add_ref(self_ptr: *mut Obj) -> u32 {
        // SAFETY: COM passes a live `self_ptr` allocated by `create()`.
        unsafe { (*self_ptr).ref_count.fetch_add(1, Ordering::Relaxed) + 1 }
    }

    unsafe extern "system" fn release(self_ptr: *mut Obj) -> u32 {
        // SAFETY: COM passes a live `self_ptr`; AcqRel synchronizes all prior accesses before freeing at ref_count 0.
        let prev = unsafe { (*self_ptr).ref_count.fetch_sub(1, Ordering::AcqRel) };
        let next = prev.saturating_sub(1);
        if next == 0 {
            // SAFETY: `self_ptr` came from `Box::into_raw` in `create()` and the last COM reference was just released.
            let obj = unsafe { Box::from_raw(self_ptr) };
            // SAFETY: `obj.event` is an owned event handle and no further callers can wait on or signal `obj`.
            unsafe {
                let _ = CloseHandle(obj.event);
            }
        }
        next
    }

    unsafe extern "system" fn activate_completed(self_ptr: *mut Obj, _op: *mut c_void) -> HRESULT {
        // SAFETY: COM holds a live reference to `self_ptr`, keeping `(*self_ptr).event` valid for SetEvent.
        unsafe {
            let _ = SetEvent((*self_ptr).event);
        }
        S_OK
    }
}
