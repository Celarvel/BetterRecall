// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Media Foundation hardware video encoder MFT over D3D11 NV12.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFMediaType, IMFSample,
    IMFTransform, MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, METransformDrainComplete,
    METransformHaveOutput, METransformNeedInput, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MAX_KEYFRAME_SPACING, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_VERSION, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer,
    MFCreateMediaType, MFCreateSample, MFMediaType_Video, MFSTARTUP_NOSOCKET, MFShutdownObject,
    MFStartup, MFT_CATEGORY_VIDEO_DECODER, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_ENUM_HARDWARE_VENDOR_ID_Attribute, MFT_FRIENDLY_NAME_Attribute,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
    MF_TRANSFORM_ASYNC_UNLOCK, MFSampleExtension_CleanPoint,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

use crate::capture::gpu_devices::GpuDevice;
use crate::native::qpc;
use crate::replay::bitstream::VideoCodec;
use crate::replay::video_encoders::{
    CodecBits, EncoderCreateParams, LatencyStats, PacketSink, VideoEncoder, encoder_stat_getters,
};
use crate::util::AgentLog;

pub struct MediaFoundationRuntime;

impl MediaFoundationRuntime {
    pub fn ensure_started() -> Result<(), String> {
        static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
        STARTED
            .get_or_init(|| {
                // SAFETY: MFStartup initializes the process-wide Media Foundation runtime once via OnceLock with valid version and flags.
                unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
                    .map_err(|e| format!("MFStartup: {e}"))
            })
            .clone()
    }

    pub const fn fourcc(s: &[u8; 4]) -> GUID {
        let d1 = (s[0] as u32)
            | ((s[1] as u32) << 8)
            | ((s[2] as u32) << 16)
            | ((s[3] as u32) << 24);
        GUID::from_values(
            d1,
            0x0000,
            0x0010,
            [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
        )
    }

    pub const MF_VIDEO_FORMAT_NV12: GUID = Self::fourcc(b"NV12");
    pub const MF_VIDEO_FORMAT_H264: GUID = Self::fourcc(b"H264");
    pub const MF_VIDEO_FORMAT_HEVC: GUID = Self::fourcc(b"HEVC");
    pub const MF_VIDEO_FORMAT_AV1: GUID = Self::fourcc(b"AV01");
}

mod codec_api {
    use super::*;

    pub const IID_ICODEC_API: GUID = GUID::from_u128(0x901db4c7_31ce_41a2_85dc_8fa0bf41b8da);
    pub const RATE_CONTROL_MODE: GUID = GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
    pub const MEAN_BIT_RATE: GUID = GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
    pub const MAX_BIT_RATE: GUID = GUID::from_u128(0x9651eae4_39b9_4ebf_85ef_d7f444ec7465);
    pub const GOP_SIZE: GUID = GUID::from_u128(0x95f31b26_95a4_41aa_9303_246a7fc6eef1);
    pub const B_PICTURE_COUNT: GUID = GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
    pub const LOW_LATENCY: GUID = GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
    pub const FORCE_KEY_FRAME: GUID = GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);
    pub const QUALITY_VS_SPEED: GUID = GUID::from_u128(0x98332df8_03cd_476b_89fa_3f9e442dec9f);
    pub const RATE_PEAK_VBR: u32 = 1;

    pub(super) unsafe fn set_value(codec_api: *mut c_void, key: &GUID, value: &VARIANT) -> HRESULT {
        // SAFETY: Caller guarantees codec_api is a live ICodecAPI COM pointer whose vtable slot 9 is SetValue, and key/value are valid references.
        unsafe {
            let vtbl = *(codec_api as *const *const *const c_void);
            let fn_ptr: unsafe extern "system" fn(*mut c_void, *const GUID, *const VARIANT) -> HRESULT =
                std::mem::transmute(*vtbl.add(9));
            fn_ptr(codec_api, key, value)
        }
    }

    pub(super) unsafe fn query(unk: *mut c_void) -> *mut c_void {
        // SAFETY: Caller guarantees unk is a valid live COM interface pointer whose vtable slot 0 is IUnknown::QueryInterface.
        unsafe {
            let vtbl = *(unk as *const *const *const c_void);
            let qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(*vtbl.add(0));
            let mut out = std::ptr::null_mut();
            let hr = qi(unk, &IID_ICODEC_API, &mut out);
            if hr.is_ok() { out } else { std::ptr::null_mut() }
        }
    }

    pub(super) unsafe fn release(ptr: *mut c_void) {
        if ptr.is_null() {
            return;
        }
        // SAFETY: Caller guarantees ptr is an owned non-null COM interface pointer released once here via IUnknown::Release (vtable slot 2).
        unsafe {
            let vtbl = *(ptr as *const *const *const c_void);
            let rel: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*vtbl.add(2));
            rel(ptr);
        }
    }
}

struct MfShared {
    activate: IMFActivate,
    mft: IMFTransform,
    events: IMFMediaEventGenerator,
    _dev_manager: IMFDXGIDeviceManager,
    codec_api: usize,
    codec: VideoCodec,
    name: String,
    width: i32,
    height: i32,
    frame_duration: i64,
    sink: PacketSink,
    submit_ticks: Mutex<HashMap<i64, i64>>,
    need_input: AtomicI32,
    stopping: AtomicBool,
    frames_in: AtomicI64,
    packets_out: AtomicI64,
    frames_dropped: AtomicI64,
    forced_keyframes: AtomicI64,
    error: Mutex<Option<String>>,
    latency: LatencyStats,
}

// SAFETY: Async MF hardware encoder COM interfaces operate across MTA threads; event_loop stops and joins before dispose releases codec_api and activate.
unsafe impl Send for MfShared {}
// SAFETY: Async MF encoder calls are thread-safe per the MF async MFT contract and shared mutable fields use atomics or mutexes.
unsafe impl Sync for MfShared {}

pub struct MfVideoEncoder {
    shared: Arc<MfShared>,
    thread: Mutex<Option<JoinHandle<()>>>,
    disposed: AtomicBool,
}

impl MfVideoEncoder {
    pub const fn subtype(c: VideoCodec) -> GUID {
        match c {
            VideoCodec::Av1 => MediaFoundationRuntime::MF_VIDEO_FORMAT_AV1,
            VideoCodec::Hevc => MediaFoundationRuntime::MF_VIDEO_FORMAT_HEVC,
            VideoCodec::H264 => MediaFoundationRuntime::MF_VIDEO_FORMAT_H264,
        }
    }

    pub fn find(luid: i64, vendor_id: u32, codec: VideoCodec) -> Option<String> {
        let (act, name) = find_activate(luid, vendor_id, codec)?;
        // SAFETY: act is a valid IMFActivate returned by MFTEnumEx and Media Foundation is started.
        let res = unsafe { act.ActivateObject::<IMFTransform>() };
        match res {
            Ok(mft) => {
                if let Ok(unk) = mft.cast::<IUnknown>() {
                    // SAFETY: unk is the live IUnknown of the activated MFT being torn down after probe.
                    let _ = unsafe { MFShutdownObject(&unk) };
                }
                // SAFETY: act is a valid IMFActivate whose activated object is being shut down.
                let _ = unsafe { act.ShutdownObject() };
                Some(name)
            }
            Err(e) => {
                let first_line = e.to_string();
                let first_line = first_line.lines().next().unwrap_or("").trim();
                AgentLog::info(&format!(
                    "encoder MFT '{name}' enumerates but does not activate: {first_line}"
                ));
                // SAFETY: act is a valid IMFActivate being cleaned up after activation failure.
                let _ = unsafe { act.ShutdownObject() };
                None
            }
        }
    }

    pub fn create(
        dev: Arc<GpuDevice>,
        codec: VideoCodec,
        params: EncoderCreateParams,
        sink: PacketSink,
    ) -> Result<Self, String> {
        let EncoderCreateParams {
            width: w,
            height: h,
            fps,
            kbps,
        } = params;
        let Some((activate, name)) = find_activate(dev.luid, dev.vendor_id, codec) else {
            return Err(format!(
                "no {codec} MFT on adapter vendor 0x{:04X}",
                dev.vendor_id
            ));
        };

        let init_res = (|| -> Result<Self, String> {
            // SAFETY: activate is a valid IMFActivate from find_activate and Media Foundation is started.
            let mft: IMFTransform = unsafe { activate.ActivateObject() }
                .map_err(|e| format!("{codec} mf init (activate, '{name}'): {e}"))?;

            // SAFETY: mft is a live activated IMFTransform COM object.
            let attrs = unsafe { mft.GetAttributes() }
                .map_err(|e| format!("{codec} mf init (attributes, '{name}'): {e}"))?;
            // SAFETY: attrs is a valid IMFAttributes returned by mft.GetAttributes().
            unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) }
                .map_err(|e| format!("{codec} mf init (attributes, '{name}'): {e}"))?;
            // SAFETY: attrs is a valid IMFAttributes and MF_LOW_LATENCY is a standard boolean UINT32 attribute.
            let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };

            let mut reset_token = 0u32;
            let mut dev_manager: Option<IMFDXGIDeviceManager> = None;
            // SAFETY: Media Foundation is started and reset_token and dev_manager are valid writable out-pointers.
            unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut dev_manager) }
                .map_err(|e| format!("{codec} mf init (d3d manager, '{name}'): {e}"))?;
            let dev_manager = dev_manager
                .ok_or_else(|| format!("{codec} mf init (d3d manager, '{name}'): null manager"))?;
            let dev_unk: IUnknown = dev
                .device
                .cast()
                .map_err(|e| format!("{codec} mf init (d3d manager, '{name}'): {e}"))?;
            // SAFETY: dev_manager is live, dev_unk is a valid ID3D11Device IUnknown, and reset_token came from MFCreateDXGIDeviceManager.
            unsafe { dev_manager.ResetDevice(&dev_unk, reset_token) }
                .map_err(|e| format!("{codec} mf init (d3d manager, '{name}'): {e}"))?;
            // SAFETY: mft is live, dev_manager is kept alive in MfShared, and MFT_MESSAGE_SET_D3D_MANAGER takes its raw COM pointer.
            unsafe {
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, dev_manager.as_raw() as usize)
            }
            .map_err(|e| format!("{codec} mf init (d3d manager, '{name}'): {e}"))?;

            let events: IMFMediaEventGenerator = mft
                .cast()
                .map_err(|e| format!("{codec} mf init (configure, '{name}'): {e}"))?;

            let codec_api = configure_mft(&mft, codec, w, h, fps, kbps)
                .map_err(|e| format!("{codec} mf init (configure, '{name}'): {e}"))?;

            let shared = Arc::new(MfShared {
                activate: activate.clone(),
                mft: mft.clone(),
                events,
                _dev_manager: dev_manager,
                codec_api: codec_api as usize,
                codec,
                name: name.clone(),
                width: w,
                height: h,
                frame_duration: 10_000_000 / fps.max(1) as i64,
                sink,
                submit_ticks: Mutex::new(HashMap::new()),
                need_input: AtomicI32::new(0),
                stopping: AtomicBool::new(false),
                frames_in: AtomicI64::new(0),
                packets_out: AtomicI64::new(0),
                frames_dropped: AtomicI64::new(0),
                forced_keyframes: AtomicI64::new(0),
                error: Mutex::new(None),
                latency: LatencyStats::new(),
            });

            let bg = shared.clone();
            let handle = thread::Builder::new()
                .name(format!("enc-mf-{codec}"))
                .spawn(move || event_loop(bg))
                .map_err(|e| format!("{codec} mf init (start, '{name}'): {e}"))?;

            let enc = Self {
                shared,
                thread: Mutex::new(Some(handle)),
                disposed: AtomicBool::new(false),
            };
            // SAFETY: mft is configured with input/output types and event_loop is running to handle async MFT events.
            unsafe {
                mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                    .and_then(|()| mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0))
                    .map_err(|e| format!("{codec} mf init (start, '{name}'): {e}"))?;
            }

            AgentLog::info(&format!(
                "encoder {codec} (mf '{name}') ready ({w}x{h}@{fps}, {kbps} kbps)"
            ));

            Ok(enc)
        })();

        if init_res.is_err() {
            // SAFETY: activate is a valid IMFActivate being cleaned up on initialization failure.
            let _ = unsafe { activate.ShutdownObject() };
        }
        init_res
    }
}

impl VideoEncoder for MfVideoEncoder {
    fn codec(&self) -> VideoCodec {
        self.shared.codec
    }

    fn api(&self) -> &str {
        "mf"
    }

    fn name(&self) -> &str {
        &self.shared.name
    }

    fn width(&self) -> i32 {
        self.shared.width
    }

    fn height(&self) -> i32 {
        self.shared.height
    }

    fn surface_width(&self) -> i32 {
        self.shared.width
    }

    fn surface_height(&self) -> i32 {
        self.shared.height
    }

    fn copies_input(&self) -> bool {
        false
    }

    fn ready_for_input(&self) -> bool {
        self.shared.need_input.load(Ordering::Acquire) > 0
            && !self.shared.stopping.load(Ordering::Acquire)
    }

    fn try_submit(&self, nv12: &ID3D11Texture2D, pts_100ns: i64, force_key: bool) -> bool {
        if self.shared.stopping.load(Ordering::Acquire) {
            return false;
        }
        if self.shared.need_input.load(Ordering::Acquire) <= 0 {
            self.shared.frames_dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if force_key && self.shared.codec_api != 0 {
            let v = VARIANT::from(1u32);
            // SAFETY: codec_api is a live ICodecAPI pointer kept alive until dispose() joins and releases it, and v is a valid VARIANT.
            let hr = unsafe {
                codec_api::set_value(
                    self.shared.codec_api as *mut c_void,
                    &codec_api::FORCE_KEY_FRAME,
                    &v,
                )
            };
            if hr.is_ok() {
                self.shared.forced_keyframes.fetch_add(1, Ordering::Relaxed);
            }
        }
        let Ok(unk) = nv12.cast::<IUnknown>() else {
            self.shared.frames_dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        // SAFETY: unk is a valid ID3D11Texture2D IUnknown matching ID3D11Texture2D::IID and subresource 0 exists.
        let Ok(buffer) =
            (unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &unk, 0, false) })
        else {
            self.shared.frames_dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        // SAFETY: Media Foundation is started; MFCreateSample allocates a new owned IMFSample.
        let Ok(sample) = (unsafe { MFCreateSample() }) else {
            self.shared.frames_dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        // SAFETY: sample and buffer are live owned MF COM objects created above, valid for AddBuffer, SetSampleTime, and SetSampleDuration.
        if unsafe { sample.AddBuffer(&buffer) }.is_err()
            // SAFETY: same live objects and thread as the call above.
            || unsafe { sample.SetSampleTime(pts_100ns) }.is_err()
            // SAFETY: same live objects and thread as the call above.
            || unsafe { sample.SetSampleDuration(self.shared.frame_duration) }.is_err()
        {
            self.shared.frames_dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        {
            self.shared
                .submit_ticks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(pts_100ns, qpc());
        }
        // SAFETY: mft is a live started IMFTransform and sample holds a valid D3D11 NV12 surface buffer.
        match unsafe { self.shared.mft.ProcessInput(0, &sample, 0) } {
            Ok(()) => {
                self.shared.need_input.fetch_sub(1, Ordering::AcqRel);
                self.shared.frames_in.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(e) => {
                self.shared
                    .submit_ticks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&pts_100ns);
                self.shared.frames_dropped.fetch_add(1, Ordering::Relaxed);
                AgentLog::debug(&format!("encoder ProcessInput 0x{:08X}", e.code().0 as u32));
                false
            }
        }
    }

    encoder_stat_getters!();

    fn dispose(&self) {
        if self.disposed.swap(true, Ordering::AcqRel) {
            return;
        }
        let sw = Instant::now();
        // SAFETY: mft is live and disposed atomic swap guarantees shutdown messages are sent at most once.
        unsafe {
            let _ = self
                .shared
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.shared.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }
        thread::sleep(std::time::Duration::from_millis(50));
        self.shared.stopping.store(true, Ordering::Release);
        if let Ok(unk) = self.shared.mft.cast::<IUnknown>() {
            // SAFETY: unk is the live IUnknown of the MFT being shut down once in dispose().
            let _ = unsafe { MFShutdownObject(&unk) };
        }
        if let Some(h) = self
            .thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
        if self.shared.codec_api != 0 {
            // SAFETY: event_loop has joined and disposed swap ensures codec_api is released at most once.
            unsafe { codec_api::release(self.shared.codec_api as *mut c_void) };
        }
        // SAFETY: activate is owned by MfShared and shut down once here after event_loop joins.
        let _ = unsafe { self.shared.activate.ShutdownObject() };
        AgentLog::debug(&format!(
            "encoder {} (mf) disposed in {} ms",
            self.shared.codec,
            sw.elapsed().as_millis()
        ));
    }
}

impl Drop for MfVideoEncoder {
    fn drop(&mut self) {
        self.dispose();
    }
}

pub fn can_play(codec: VideoCodec) -> bool {
    if MediaFoundationRuntime::ensure_started().is_err() {
        return true;
    }
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MfVideoEncoder::subtype(codec),
    };
    let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_LOCALMFT;
    let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: Media Foundation is started, input is a valid type info, and ptr/count are valid out-pointers freed via CoTaskMemFree below.
    let asked = unsafe {
        MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, flags, Some(&input), None, &mut ptr, &mut count)
    };
    if !ptr.is_null() {
        // SAFETY: MFTEnumEx returned a COM-allocated array of count entries at ptr; every entry is taken out and dropped before ptr is freed once.
        unsafe {
            for slot in std::slice::from_raw_parts_mut(ptr, count as usize) {
                drop(slot.take());
            }
            CoTaskMemFree(Some(ptr.cast()));
        }
    }
    asked.is_err() || count > 0
}

fn find_activate(luid: i64, vendor_id: u32, codec: VideoCodec) -> Option<(IMFActivate, String)> {
    MediaFoundationRuntime::ensure_started().ok()?;
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MediaFoundationRuntime::MF_VIDEO_FORMAT_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MfVideoEncoder::subtype(codec),
    };
    let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: Media Foundation is started, input/output are valid type infos, and ptr/count are valid out-pointers freed via CoTaskMemFree below.
    if unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&input),
            Some(&output),
            &mut ptr,
            &mut count,
        )
    }
    .is_err()
        || ptr.is_null()
        || count == 0
    {
        if !ptr.is_null() {
            // SAFETY: ptr was allocated by MFTEnumEx via COM task memory and is freed once here.
            unsafe { CoTaskMemFree(Some(ptr.cast())) };
        }
        return None;
    }

    let vendor_hex = format!("{vendor_id:04X}");
    let mut by_luid: Option<(IMFActivate, String)> = None;
    let mut by_vendor: Option<(IMFActivate, String)> = None;

    // SAFETY: MFTEnumEx succeeded and returned a COM-allocated array of count Option<IMFActivate> entries at ptr.
    let slice = unsafe { std::slice::from_raw_parts_mut(ptr, count as usize) };
    for slot in slice.iter_mut() {
        let Some(act) = slot.take() else {
            continue;
        };
        let fn_name = get_mf_string(&act, &MFT_FRIENDLY_NAME_Attribute).unwrap_or_default();
        // SAFETY: act is a live IMFActivate returned by MFTEnumEx.
        if let Ok(l) = unsafe { act.GetUINT64(&MFT_ENUM_ADAPTER_LUID) } {
            if l as i64 == luid && by_luid.is_none() {
                by_luid = Some((act, fn_name));
            }
            continue;
        }
        let vendor =
            get_mf_string(&act, &MFT_ENUM_HARDWARE_VENDOR_ID_Attribute).unwrap_or_default();
        if by_vendor.is_none()
            && vendor
                .to_ascii_uppercase()
                .contains(vendor_hex.as_str())
        {
            by_vendor = Some((act, fn_name));
        }
    }
    // SAFETY: All IMFActivate elements have been taken out of slice and ptr is freed once via CoTaskMemFree.
    unsafe { CoTaskMemFree(Some(ptr.cast())) };
    by_luid.or(by_vendor)
}

fn get_mf_string(act: &IMFActivate, key: &GUID) -> Option<String> {
    // SAFETY: act is a live IMFActivate and key is a valid attribute GUID.
    let len = unsafe { act.GetStringLength(key) }.ok()?;
    let mut buf = vec![0u16; len as usize + 1];
    let mut written = 0u32;
    // SAFETY: buf has len + 1 UTF-16 code units (including NUL) and written is a valid out-pointer.
    unsafe { act.GetString(key, &mut buf, Some(&mut written)) }.ok()?;
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

fn configure_mft(
    mft: &IMFTransform,
    codec: VideoCodec,
    width: i32,
    height: i32,
    fps: i32,
    kbps: i32,
) -> Result<*mut c_void, String> {
    let frame_size = ((width as u64) << 32) | (height as u32 as u64);
    let frame_rate = ((fps as u64) << 32) | 1u64;
    let par = (1u64 << 32) | 1u64;

    let out_type: IMFMediaType =
        // SAFETY: Media Foundation is started; MFCreateMediaType returns a new owned IMFMediaType.
        unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType: {e}"))?;
    // SAFETY: out_type and mft are live MF COM objects and all attribute keys match their value types.
    unsafe {
        out_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        out_type
            .SetGUID(&MF_MT_SUBTYPE, &MfVideoEncoder::subtype(codec))
            .map_err(|e| e.to_string())?;
        out_type
            .SetUINT32(&MF_MT_AVG_BITRATE, (kbps * 1000) as u32)
            .map_err(|e| e.to_string())?;
        out_type
            .SetUINT64(&MF_MT_FRAME_SIZE, frame_size)
            .map_err(|e| e.to_string())?;
        out_type
            .SetUINT64(&MF_MT_FRAME_RATE, frame_rate)
            .map_err(|e| e.to_string())?;
        out_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, par)
            .map_err(|e| e.to_string())?;
        out_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, 2)
            .map_err(|e| e.to_string())?;
        out_type
            .SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, fps as u32)
            .map_err(|e| e.to_string())?;
        if codec == VideoCodec::H264 {
            out_type
                .SetUINT32(&MF_MT_MPEG2_PROFILE, 100)
                .map_err(|e| e.to_string())?;
        } else if codec == VideoCodec::Hevc {
            out_type
                .SetUINT32(&MF_MT_MPEG2_PROFILE, 1)
                .map_err(|e| e.to_string())?;
        }
        mft.SetOutputType(0, &out_type, 0)
            .map_err(|e| format!("SetOutputType: {e}"))?;
    }

    let mut in_type: Option<IMFMediaType> = None;
    let mut i = 0u32;
    // SAFETY: mft is a live IMFTransform whose output type is configured; index i enumerates input types until error.
    while let Ok(t) = unsafe { mft.GetInputAvailableType(0, i) } {
        i += 1;
        // SAFETY: t is a live IMFMediaType returned by GetInputAvailableType.
        if let Ok(sub) = unsafe { t.GetGUID(&MF_MT_SUBTYPE) }
            && sub == MediaFoundationRuntime::MF_VIDEO_FORMAT_NV12
        {
            in_type = Some(t);
            break;
        }
    }
    let in_type = match in_type {
        Some(t) => t,
        // SAFETY: Media Foundation is started; MFCreateMediaType returns a new owned IMFMediaType.
        None => unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType: {e}"))?,
    };
    // SAFETY: in_type and mft are live MF COM objects and all attribute keys match their value types.
    unsafe {
        in_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        in_type
            .SetGUID(&MF_MT_SUBTYPE, &MediaFoundationRuntime::MF_VIDEO_FORMAT_NV12)
            .map_err(|e| e.to_string())?;
        in_type
            .SetUINT64(&MF_MT_FRAME_SIZE, frame_size)
            .map_err(|e| e.to_string())?;
        in_type
            .SetUINT64(&MF_MT_FRAME_RATE, frame_rate)
            .map_err(|e| e.to_string())?;
        in_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, par)
            .map_err(|e| e.to_string())?;
        in_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, 2)
            .map_err(|e| e.to_string())?;
        mft.SetInputType(0, &in_type, 0)
            .map_err(|e| format!("SetInputType: {e}"))?;
    }

    // SAFETY: mft.as_raw() is a live COM interface pointer implementing IUnknown.
    let api_ptr = unsafe { codec_api::query(mft.as_raw()) };
    if !api_ptr.is_null() {
        let bps = (kbps * 1000) as u32;
        let try_set = |key: &GUID, v: VARIANT| {
            // SAFETY: api_ptr is a non-null live ICodecAPI pointer returned by codec_api::query above.
            let hr = unsafe { codec_api::set_value(api_ptr, key, &v) };
            if hr.is_err() {
                AgentLog::debug(&format!("ICodecAPI {:?} -> 0x{:08X}", key, hr.0 as u32));
            }
        };
        try_set(&codec_api::RATE_CONTROL_MODE, VARIANT::from(codec_api::RATE_PEAK_VBR));
        try_set(&codec_api::MEAN_BIT_RATE, VARIANT::from(bps * 3 / 4));
        try_set(&codec_api::MAX_BIT_RATE, VARIANT::from(bps));
        try_set(&codec_api::GOP_SIZE, VARIANT::from(fps as u32));
        try_set(&codec_api::B_PICTURE_COUNT, VARIANT::from(0u32));
        try_set(&codec_api::LOW_LATENCY, VARIANT::from(true));
        try_set(&codec_api::QUALITY_VS_SPEED, VARIANT::from(33u32));
    }
    Ok(api_ptr)
}

fn event_loop(shared: Arc<MfShared>) {
    // SAFETY: GetCurrentThread returns the current-thread pseudo-handle and THREAD_PRIORITY_ABOVE_NORMAL is a valid priority constant.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
    while !shared.stopping.load(Ordering::Acquire) {
        let ev =
            // SAFETY: shared.events is a live IMFMediaEventGenerator owned by MfShared for the lifetime of event_loop.
            match unsafe { shared.events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) } {
            Ok(ev) => ev,
            Err(e) => {
                if !shared.stopping.load(Ordering::Acquire) {
                    let msg = format!("GetEvent 0x{:08X}", e.code().0 as u32);
                    AgentLog::warn(&format!("encoder event loop ended: {msg}"));
                    *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                }
                break;
            }
        };
        // SAFETY: ev is a valid IMFMediaEvent returned by GetEvent above.
        let ev_type = unsafe { ev.GetType() }.unwrap_or(0) as i32;
        if ev_type == METransformNeedInput.0 {
            shared.need_input.fetch_add(1, Ordering::AcqRel);
        } else if ev_type == METransformHaveOutput.0 {
            drain_output(&shared);
        } else if ev_type == METransformDrainComplete.0 {
            break;
        } else {
            // SAFETY: ev is a valid IMFMediaEvent returned by GetEvent above.
            let st = unsafe { ev.GetStatus() }.unwrap_or(E_FAIL);
            if st.is_err() {
                let msg = format!("0x{:08X}", st.0 as u32);
                AgentLog::warn(&format!("encoder event {ev_type} status {msg}"));
                *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
            }
        }
    }
}

fn drain_output(shared: &MfShared) {
    let mut stream_changes = 0u32;
    loop {
        let mut odb = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(None),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        // SAFETY: shared.mft is live, odb is a valid 1-element output buffer array, and status is a valid out-pointer.
        let res = unsafe { shared.mft.ProcessOutput(0, &mut odb, &mut status) };
        // SAFETY: pSample is taken once here and odb is dropped immediately after this loop iteration.
        let sample = unsafe { std::mem::ManuallyDrop::take(&mut odb[0].pSample) };
        // SAFETY: pEvents is taken once here to ensure any COM interface returned by ProcessOutput is properly dropped.
        let _events = unsafe { std::mem::ManuallyDrop::take(&mut odb[0].pEvents) };
        if let Err(e) = res {
            if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                return;
            }
            if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                stream_changes += 1;
                if stream_changes > 4 {
                    AgentLog::warn("encoder keeps reporting a stream change; output dropped");
                    return;
                }
                // SAFETY: shared.mft is live and requested a stream-change output renegotiation on stream 0.
                if let Ok(t) = unsafe { shared.mft.GetOutputAvailableType(0, 0) } {
                    // SAFETY: shared.mft and t are live MF COM objects for output stream 0.
                    let _ = unsafe { shared.mft.SetOutputType(0, &t, 0) };
                }
                continue;
            }
            AgentLog::debug(&format!("encoder ProcessOutput 0x{:08X}", e.code().0 as u32));
            return;
        }
        let Some(sample) = sample else {
            return;
        };
        write_packet(shared, &sample);
        return;
    }
}

fn write_packet(shared: &MfShared, sample: &IMFSample) {
    // SAFETY: sample is a live IMFSample returned by ProcessOutput.
    let pts = unsafe { sample.GetSampleTime() }.unwrap_or(0);
    // SAFETY: sample is a live IMFSample and MFSampleExtension_CleanPoint is a UINT32 attribute.
    let mut key = unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) }
        .is_ok_and(|cp| cp != 0);
    let now = qpc();
    {
        let mut map = shared
            .submit_ticks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(t0) = map.remove(&pts) {
            shared.latency.add(CodecBits::ticks_to_ms(now - t0));
        }
        if map.len() > 256 {
            map.clear();
        }
    }
    // SAFETY: sample is a live IMFSample returned by ProcessOutput.
    let Ok(buf) = (unsafe { sample.ConvertToContiguousBuffer() }) else {
        return;
    };
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut cur_len = 0u32;
    // SAFETY: buf is a live IMFMediaBuffer and ptr/cur_len are valid writable out-pointers; Unlock is called below.
    if unsafe { buf.Lock(&mut ptr, None, Some(&mut cur_len)) }.is_err() {
        return;
    }
    if !ptr.is_null() && cur_len > 0 {
        // SAFETY: buf.Lock succeeded with non-null ptr and cur_len initialized bytes, kept locked until buf.Unlock() below.
        let data = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) };
        if !key {
            key = CodecBits::detect_key(shared.codec, data);
        }
        (shared.sink)(data, pts, key);
        shared.packets_out.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: buf was successfully locked above in this function and data slice is no longer referenced.
    let _ = unsafe { buf.Unlock() };
}
