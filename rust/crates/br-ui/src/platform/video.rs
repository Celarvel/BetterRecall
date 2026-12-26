// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::cell::Cell;
use std::collections::VecDeque;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gpui::RenderImage;
use image::{Frame, ImageBuffer, Rgba};
use smallvec::smallvec;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, IMFSample, MF_BYTESTREAM_CONTENT_TYPE, IMFSourceReader, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE,
    MF_E_TOPO_CODEC_NOT_FOUND, MF_MT_SUBTYPE, MF_PD_DURATION, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION,
    MFAudioFormat_Float, MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType,
    MFCreateMFByteStreamOnStream, MFCreateSourceReaderFromByteStream, MFCreateSourceReaderFromURL, MFMediaType_Audio, MFMediaType_Video, MFShutdown, MFStartup,
    MFSTARTUP_NOSOCKET, MFVideoArea, MFVideoFormat_NV12, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Variant::{VT_I8, VT_UI8};
use windows::core::{GUID, Interface as _, PCWSTR, w};

use super::audio::WasapiPlayer;
use super::clip::{Clip, stream};

const MAX_QUEUED_FRAMES: usize = 3;

pub struct DecodedFrame {
    pub image: Arc<RenderImage>,
    pub pts_ms: i64,
}

#[derive(Debug, Clone, Default)]
pub struct PlayerSnapshot {
    pub position_ms: i64,
    pub duration_ms: i64,
    pub playing: bool,
    pub eof: bool,
    pub decoded_fps: f32,
    pub dropped_frames: u64,
    pub queue_len: usize,
    pub has_audio: bool,
    pub notice: Option<String>,
    pub error: Option<String>,
    pub idle: bool,
    pub handled: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodeCmd {
    Play,
    Pause,
    Seek(i64),
    Release,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayState {
    Playing,
    Paused,
    Eof,
    Released { eof: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayAction {
    None,
    Resume,
    Pause,
    Restart,
    SeekTo(i64),
    Release,
    Reopen { at_ms: i64, play: bool },
}

const KEPT_POSITION: i64 = -1;

fn on_cmd(state: PlayState, cmd: DecodeCmd) -> (PlayState, PlayAction) {
    use PlayState::{Eof, Paused, Playing, Released};
    match (state, cmd) {
        (_, DecodeCmd::Stop) => (state, PlayAction::None),
        (Playing, DecodeCmd::Play) => (Playing, PlayAction::None),
        (Paused, DecodeCmd::Play) => (Playing, PlayAction::Resume),
        (Eof, DecodeCmd::Play) => (Playing, PlayAction::Restart),
        (Released { eof }, DecodeCmd::Play) => (
            Playing,
            PlayAction::Reopen {
                at_ms: if eof { 0 } else { KEPT_POSITION },
                play: true,
            },
        ),
        (Playing, DecodeCmd::Pause) => (Paused, PlayAction::Pause),
        (Paused | Eof | Released { .. }, DecodeCmd::Pause) => (state, PlayAction::None),
        (Playing, DecodeCmd::Seek(t)) => (Playing, PlayAction::SeekTo(t)),
        (Paused | Eof, DecodeCmd::Seek(t)) => (Paused, PlayAction::SeekTo(t)),
        (Released { .. }, DecodeCmd::Seek(t)) => (Paused, PlayAction::Reopen { at_ms: t.max(0), play: false }),
        (Released { .. }, DecodeCmd::Release) => (state, PlayAction::None),
        (Eof, DecodeCmd::Release) => (Released { eof: true }, PlayAction::Release),
        (Playing | Paused, DecodeCmd::Release) => (Released { eof: false }, PlayAction::Release),
    }
}

const PAUSE_SETTLE: Duration = Duration::from_millis(60);

fn next_idle_cmd(cmd_rx: &mpsc::Receiver<DecodeCmd>, settled: &mut bool) -> Result<Option<DecodeCmd>, mpsc::RecvError> {
    if *settled {
        *settled = false;
        return cmd_rx.recv().map(Some);
    }
    match cmd_rx.recv_timeout(PAUSE_SETTLE) {
        Ok(cmd) => Ok(Some(cmd)),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            *settled = true;
            Ok(None)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(mpsc::RecvError),
    }
}

fn eof_release_due(queue_len: usize, since_eof: Duration) -> bool {
    queue_len == 0 || since_eof >= Duration::from_secs(1)
}

struct SharedState {
    frames: Mutex<VecDeque<DecodedFrame>>,
    snapshot: Mutex<PlayerSnapshot>,
    volume_bits: AtomicU32,
    muted: AtomicBool,
    stop: AtomicBool,
}

pub struct MediaPlayer {
    shared: Arc<SharedState>,
    cmd_tx: mpsc::Sender<DecodeCmd>,
    sent: Cell<u64>,
}

impl MediaPlayer {
    pub fn open(clip: Clip, start_offset_ms: u64) -> Self {
        let shared = Arc::new(SharedState {
            frames: Mutex::new(VecDeque::with_capacity(MAX_QUEUED_FRAMES)),
            snapshot: Mutex::new(PlayerSnapshot {
                position_ms: start_offset_ms as i64,
                playing: true,
                ..Default::default()
            }),
            volume_bits: AtomicU32::new(1.0_f32.to_bits()),
            muted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let bg_shared = Arc::clone(&shared);

        if let Err(e) = thread::Builder::new()
            .name("br-ui-mf-decode".into())
            .spawn(move || {
                run_decode_thread(clip, start_offset_ms as i64, bg_shared, cmd_rx);
            })
        {
            set_error(&shared, crate::i18n::trf("Failed to start decode thread: {0}", &[&e]));
        }

        Self { shared, cmd_tx, sent: Cell::new(0) }
    }

    fn send(&self, cmd: DecodeCmd) {
        self.sent.set(self.sent.get() + 1);
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn play(&self) {
        self.send(DecodeCmd::Play);
    }

    pub fn pause(&self) {
        self.send(DecodeCmd::Pause);
    }

    pub fn seek_ms(&self, ms: i64) {
        self.send(DecodeCmd::Seek(ms.max(0)));
    }

    pub fn release(&self) {
        self.send(DecodeCmd::Release);
    }

    pub fn is_idle(&self, seen: &PlayerSnapshot) -> bool {
        seen.error.is_some() || (seen.idle && seen.handled == self.sent.get())
    }

    pub fn set_volume(&self, volume: f32) {
        self.shared
            .volume_bits
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> PlayerSnapshot {
        self.shared
            .snapshot
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn take_due_frame(&self) -> Option<DecodedFrame> {
        // LOCK: read and release snapshot before locking frames, and release frames before updating snapshot; decode_loop nests frames -> snapshot, never snapshot -> frames.
        let (clock_ms, is_eof) = self
            .shared
            .snapshot
            .lock()
            .map(|s| (s.position_ms, s.eof))
            .unwrap_or((0, false));

        let mut q = self.shared.frames.lock().ok()?;
        let mut chosen: Option<DecodedFrame> = None;
        let mut dropped = 0u64;

        while let Some(front) = q.front() {
            if is_eof || front.pts_ms <= clock_ms + 8 {
                if chosen.is_some() {
                    dropped += 1;
                }
                chosen = q.pop_front();
            } else {
                break;
            }
        }

        let qlen = q.len();
        drop(q);

        if let Ok(mut snap) = self.shared.snapshot.lock() {
            snap.dropped_frames += dropped;
            snap.queue_len = qlen;
        }
        chosen
    }
}

impl Drop for MediaPlayer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.send(DecodeCmd::Stop);
    }
}

fn set_error(shared: &SharedState, msg: String) {
    if let Ok(mut s) = shared.snapshot.lock() {
        s.error = Some(msg);
        s.playing = false;
    }
}

fn run_decode_thread(
    clip: Clip,
    start_offset_ms: i64,
    shared: Arc<SharedState>,
    cmd_rx: mpsc::Receiver<DecodeCmd>,
) {
    if let Clip::File(path) = &clip
        && !path.exists()
    {
        set_error(&shared, crate::i18n::trf("Video file not found: {0}", &[&path.display()]));
        return;
    }

    // SAFETY: initializes COM in MTA mode on this dedicated decode thread, balanced by CoUninitialize below.
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    // SAFETY: initializes Media Foundation for this thread, balanced by MFShutdown below.
    if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) } {
        set_error(&shared, format!("MFStartup failed: {e}"));
        if com_ok {
            // SAFETY: com_ok is true only when CoInitializeEx succeeded above, balancing the refcount once.
            unsafe { CoUninitialize() };
        }
        return;
    }

    let result = decode_loop(&clip, start_offset_ms, &shared, &cmd_rx);
    let read_error = match &clip {
        Clip::Parts(parts) => {
            parts.forget();
            parts.take_error()
        }
        Clip::File(_) => None,
    };
    if let Err(e) = result {
        set_error(&shared, read_error.unwrap_or(e));
    }

    // SAFETY: all Media Foundation COM objects were dropped when decode_loop returned; balances MFStartup and CoInitializeEx.
    unsafe {
        let _ = MFShutdown();
        if com_ok {
            CoUninitialize();
        }
    }
}

fn create_source_reader(clip: &Clip, video_processing: bool) -> Result<IMFSourceReader, String> {
    let mut attrs = None;
    // SAFETY: MF is initialized on this thread and attrs is a valid out-pointer for IMFAttributes.
    unsafe { MFCreateAttributes(&mut attrs, 2) }
        .map_err(|e| format!("MFCreateAttributes: {e}"))?;
    let attrs = attrs.ok_or_else(|| "MFCreateAttributes returned None".to_string())?;
    // SAFETY: attrs is a valid IMFAttributes COM interface on this MF-initialized thread.
    unsafe {
        if video_processing {
            attrs
                .SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)
                .map_err(|e| format!("SetUINT32(ADVANCED_VIDEO_PROCESSING): {e}"))?;
        }
        attrs
            .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
            .map_err(|e| format!("SetUINT32(HARDWARE_TRANSFORMS): {e}"))?;
    }

    let path = match clip {
        Clip::File(path) => path,
        Clip::Parts(parts) => {
            // SAFETY: the stream, the byte stream and attrs are valid COM interfaces on this MF-initialized thread, and the reader keeps its own references.
            return unsafe {
                let bytes = MFCreateMFByteStreamOnStream(&stream(parts))
                    .map_err(|e| format!("MFCreateMFByteStreamOnStream: {e}"))?;
                if let Ok(a) = bytes.cast::<IMFAttributes>() {
                    let _ = a.SetString(&MF_BYTESTREAM_CONTENT_TYPE, w!("video/mp4"));
                }
                MFCreateSourceReaderFromByteStream(&bytes, &attrs)
                    .map_err(|e| format!("MFCreateSourceReaderFromByteStream: {e}"))
            };
        }
    };
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();

    // SAFETY: wide is NUL-terminated UTF-16 alive across the call and attrs is a valid IMFAttributes interface.
    unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attrs) }
        .map_err(|e| {
            if path.exists() {
                format!("MFCreateSourceReaderFromURL({}): {e}", path.display())
            } else {
                crate::i18n::trf("Video file not found: {0}", &[&path.display()])
            }
        })
}

#[derive(Debug, Clone, Copy)]
struct VideoFormat {
    width: u32,
    height: u32,
    stride: i32,
    nv12: bool,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
}

fn read_video_format(reader: &IMFSourceReader, nv12: bool) -> Result<VideoFormat, String> {
    // SAFETY: reader is a valid IMFSourceReader COM interface on this MF-initialized thread.
    let current = unsafe {
        reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
    }
    .map_err(|e| format!("GetCurrentMediaType(video): {e}"))?;

    // SAFETY: current is a valid IMFMediaType COM interface on this thread.
    let frame_size = unsafe { current.GetUINT64(&MF_MT_FRAME_SIZE) }
        .map_err(|e| format!("GetUINT64(MF_MT_FRAME_SIZE): {e}"))?;
    let width = (frame_size >> 32) as u32;
    let height = (frame_size & 0xFFFF_FFFF) as u32;
    if width == 0 || height == 0 {
        return Err(crate::i18n::tr("Video stream reported 0x0 frame size").into());
    }

    // SAFETY: current is a valid IMFMediaType COM interface on this thread.
    let stride = unsafe { current.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map(|v| v as i32)
        .unwrap_or(if nv12 { width as i32 } else { (width * 4) as i32 });

    let (mut crop_x, mut crop_y, mut crop_w, mut crop_h) = (0u32, 0u32, width, height);
    let mut area_bytes = [0u8; std::mem::size_of::<MFVideoArea>()];
    let mut blob_len = 0u32;
    // SAFETY: current is valid, area_bytes is a writable byte buffer sized for MFVideoArea, and blob_len is a valid out-pointer.
    if unsafe {
        current.GetBlob(
            &MF_MT_MINIMUM_DISPLAY_APERTURE,
            &mut area_bytes,
            Some(&mut blob_len),
        )
    }
    .is_ok()
        && blob_len as usize >= std::mem::size_of::<MFVideoArea>()
    {
        // SAFETY: MFVideoArea is plain data and GetBlob wrote at least sizeof(MFVideoArea) initialized bytes into area_bytes.
        let area: MFVideoArea =
            unsafe { std::ptr::read_unaligned(area_bytes.as_ptr().cast::<MFVideoArea>()) };
        let ox = area.OffsetX.value.max(0) as u32;
        let oy = area.OffsetY.value.max(0) as u32;
        let aw = area.Area.cx.max(0) as u32;
        let ah = area.Area.cy.max(0) as u32;
        if aw > 0 && ah > 0 && ox.saturating_add(aw) <= width && oy.saturating_add(ah) <= height {
            crop_x = ox;
            crop_y = oy;
            crop_w = aw;
            crop_h = ah;
        }
    }

    Ok(VideoFormat {
        width,
        height,
        stride,
        nv12,
        crop_x,
        crop_y,
        crop_w,
        crop_h,
    })
}

fn configure_video_stream(reader: &IMFSourceReader, nv12: bool) -> Result<VideoFormat, String> {
    // SAFETY: MF is initialized on this thread; MFCreateMediaType returns an owned IMFMediaType.
    let out_type: IMFMediaType =
        unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType(video): {e}"))?;
    let subtype = if nv12 { &MFVideoFormat_NV12 } else { &MFVideoFormat_RGB32 };
    // SAFETY: out_type and reader are valid COM interfaces on this MF-initialized thread.
    unsafe {
        out_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| format!("SetGUID(Video): {e}"))?;
        out_type
            .SetGUID(&MF_MT_SUBTYPE, subtype)
            .map_err(|e| format!("SetGUID(subtype): {e}"))?;
        reader
            .SetCurrentMediaType(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                None,
                &out_type,
            )
            .map_err(|e| {
                if e.code() == MF_E_TOPO_CODEC_NOT_FOUND {
                    return crate::i18n::tr("Windows has no decoder for this video. Install the HEVC or AV1 video extension from the Microsoft Store to watch it.").to_string();
                }
                format!(
                    "SetCurrentMediaType({}) failed (missing codec/decoder?): {e}",
                    if nv12 { "NV12" } else { "RGB32" }
                )
            })?;
    }

    read_video_format(reader, nv12)
}

fn open_video(clip: &Clip) -> Result<(IMFSourceReader, VideoFormat), String> {
    let reader = create_source_reader(clip, false)?;
    match configure_video_stream(&reader, true) {
        Ok(fmt) => Ok((reader, fmt)),
        Err(_) => {
            drop(reader);
            let reader = create_source_reader(clip, true)?;
            let fmt = configure_video_stream(&reader, false)?;
            Ok((reader, fmt))
        }
    }
}

type OpenedReader = (IMFSourceReader, VideoFormat, Option<WasapiPlayer>, i64);

fn open_reader(clip: &Clip, nv12: Option<bool>) -> Result<OpenedReader, String> {
    let (reader, fmt) = match nv12 {
        Some(false) => {
            let reader = create_source_reader(clip, true)?;
            let fmt = configure_video_stream(&reader, false)?;
            (reader, fmt)
        }
        _ => open_video(clip)?,
    };
    let duration_ms = read_duration_ms(&reader);
    let audio = configure_audio_stream(&reader);
    if audio.is_none() {
        deselect_audio_stream(&reader);
    }
    Ok((reader, fmt, audio, duration_ms))
}

fn log_release(reason: &str) {
    if br_core::Log::level() != br_core::LogLevel::Debug {
        return;
    }
    let u = br_contracts::usage::sample_process(std::process::id());
    br_core::Log::debug(&format!(
        "player released ({reason}) ws={} private={}",
        u.ws_mb, u.private_mb
    ));
}

fn deselect_audio_stream(reader: &IMFSourceReader) {
    // SAFETY: reader is a valid IMFSourceReader COM interface on this MF-initialized thread.
    unsafe {
        let _ = reader.SetStreamSelection(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, false);
    }
}

fn configure_audio_stream(reader: &IMFSourceReader) -> Option<WasapiPlayer> {
    let wasapi = WasapiPlayer::open().ok()?;
    let fmt = wasapi.format;

    // SAFETY: MF is initialized on this thread; MFCreateMediaType returns an owned IMFMediaType.
    let out_type: IMFMediaType = unsafe { MFCreateMediaType() }.ok()?;
    let subtype = if fmt.is_float {
        &MFAudioFormat_Float
    } else {
        &MFAudioFormat_PCM
    };
    let avg_bytes = fmt.sample_rate.saturating_mul(u32::from(fmt.block_align));

    // SAFETY: out_type and reader are valid COM interfaces on this MF-initialized thread.
    let ok = unsafe {
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).is_ok()
            && out_type.SetGUID(&MF_MT_SUBTYPE, subtype).is_ok()
            && out_type
                .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, fmt.sample_rate)
                .is_ok()
            && out_type
                .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(fmt.channels))
                .is_ok()
            && out_type
                .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, u32::from(fmt.bits_per_sample))
                .is_ok()
            && out_type
                .SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, u32::from(fmt.block_align))
                .is_ok()
            && out_type
                .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, avg_bytes)
                .is_ok()
            && reader
                .SetCurrentMediaType(
                    MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32,
                    None,
                    &out_type,
                )
                .is_ok()
    };

    if ok { Some(wasapi) } else { None }
}

fn read_duration_ms(reader: &IMFSourceReader) -> i64 {
    // SAFETY: reader is a valid IMFSourceReader COM interface on this thread; returned PROPVARIANT is cleared below.
    let Ok(mut prop) = (unsafe {
        reader.GetPresentationAttribute(
            MF_SOURCE_READER_MEDIASOURCE.0 as u32,
            &MF_PD_DURATION,
        )
    }) else {
        return 0;
    };
    // SAFETY: inner.vt is checked before reading the matching uhVal or hVal union field, and PropVariantClear frees prop once.
    let val_100ns = unsafe {
        let inner = &prop.Anonymous.Anonymous;
        let v = if inner.vt == VT_UI8 {
            inner.Anonymous.uhVal
        } else if inner.vt == VT_I8 {
            inner.Anonymous.hVal.max(0) as u64
        } else {
            0
        };
        let _ = PropVariantClear(&mut prop);
        v
    };
    (val_100ns / 10_000) as i64
}

pub(crate) fn clamp_offset_ms(offset_ms: i64, duration_ms: i64) -> i64 {
    if duration_ms > 0 {
        offset_ms.clamp(0, duration_ms)
    } else {
        offset_ms.max(0)
    }
}

fn seek_start_ms(target_ms: i64, duration_ms: i64) -> i64 {
    if duration_ms > 0 { target_ms.min(duration_ms - 1_000).max(0) } else { target_ms.max(0) }
}

fn still_retry_ms(at_ms: i64, duration_ms: i64, has_picture: bool, retried: bool) -> Option<i64> {
    (!has_picture && !retried && at_ms > 0).then(|| (seek_start_ms(at_ms, duration_ms) - 5_000).max(0))
}

fn seek_reader(reader: &IMFSourceReader, target_ms: i64, duration_ms: i64) -> Result<(), String> {
    let pos_100ns = seek_start_ms(target_ms, duration_ms).saturating_mul(10_000);
    let prop = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_I8,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 { hVal: pos_100ns },
            }),
        },
    };
    // SAFETY: reader is a valid IMFSourceReader and prop is a plain VT_I8 PROPVARIANT requiring no heap cleanup.
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &prop) }
        .map_err(|e| format!("SetCurrentPosition({target_ms}ms): {e}"))
}

fn nv12_to_render_image(src: &[u8], fmt: VideoFormat) -> Option<Arc<RenderImage>> {
    let dst = nv12_to_bgra(src, fmt)?;
    let img_buf: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_raw(fmt.crop_w, fmt.crop_h, dst)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(img_buf)])))
}

fn nv12_to_bgra(src: &[u8], fmt: VideoFormat) -> Option<Vec<u8>> {
    let full_w = fmt.width as usize;
    let full_h = fmt.height as usize;
    let stride = fmt.stride.unsigned_abs() as usize;
    let uv_rows = full_h.div_ceil(2);
    if stride < full_w.next_multiple_of(2) || src.len() < stride * (full_h + uv_rows) {
        return None;
    }
    let (cx, cy, cw, ch) = (fmt.crop_x as usize, fmt.crop_y as usize, fmt.crop_w as usize, fmt.crop_h as usize);
    if cw == 0 || ch == 0 || cx + cw > full_w || cy + ch > full_h {
        return None;
    }
    let (y_plane, uv_plane) = src.split_at(stride * full_h);
    let mut dst = vec![0u8; cw * ch * 4];
    for row in 0..ch {
        let fy = cy + row;
        let yrow = &y_plane[fy * stride..fy * stride + full_w];
        let uvrow = &uv_plane[(fy / 2) * stride..(fy / 2 + 1) * stride];
        let out = &mut dst[row * cw * 4..(row + 1) * cw * 4];
        for col in 0..cw {
            let fx = cx + col;
            let c = i32::from(yrow[fx]) - 16;
            let d = i32::from(uvrow[fx & !1]) - 128;
            let e = i32::from(uvrow[(fx & !1) + 1]) - 128;
            let r = (298 * c + 459 * e + 128) >> 8;
            let g = (298 * c - 55 * d - 136 * e + 128) >> 8;
            let b = (298 * c + 541 * d + 128) >> 8;
            let o = &mut out[col * 4..col * 4 + 4];
            o[0] = b.clamp(0, 255) as u8;
            o[1] = g.clamp(0, 255) as u8;
            o[2] = r.clamp(0, 255) as u8;
            o[3] = 0xFF;
        }
    }
    Some(dst)
}

fn rgb32_to_render_image(src: &[u8], fmt: VideoFormat) -> Option<Arc<RenderImage>> {
    let full_w = fmt.width as usize;
    let full_h = fmt.height as usize;
    let full_row_bytes = full_w * 4;
    let abs_stride = fmt.stride.unsigned_abs() as usize;
    if abs_stride < full_row_bytes || src.len() < abs_stride * full_h {
        return None;
    }

    let cx = fmt.crop_x as usize;
    let cy = fmt.crop_y as usize;
    let cw = fmt.crop_w as usize;
    let ch = fmt.crop_h as usize;
    if cw == 0 || ch == 0 || cx + cw > full_w || cy + ch > full_h {
        return None;
    }

    let out_row_bytes = cw * 4;
    let mut dst = vec![0u8; out_row_bytes * ch];
    let bottom_up = fmt.stride < 0;

    for y in 0..ch {
        let frame_y = cy + y;
        let src_y = if bottom_up { full_h - 1 - frame_y } else { frame_y };
        let src_offset = src_y * abs_stride + cx * 4;
        let srow = &src[src_offset..src_offset + out_row_bytes];
        let drow = &mut dst[y * out_row_bytes..(y + 1) * out_row_bytes];
        drow.copy_from_slice(srow);
        for px in drow.as_chunks_mut::<4>().0 {
            px[3] = 0xFF;
        }
    }

    let img_buf: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_raw(fmt.crop_w, fmt.crop_h, dst)?;
    let frame = Frame::new(img_buf);
    Some(Arc::new(RenderImage::new(smallvec![frame])))
}

struct AudioTimeline {
    rate: u64,
    align: usize,
    base_ms: i64,
    frames: i64,
    silence: usize,
    held: Vec<u8>,
    eof: bool,
}

impl AudioTimeline {
    fn new(sample_rate: u32, block_align: u16, base_ms: i64) -> Self {
        Self {
            rate: u64::from(sample_rate.max(1)),
            align: usize::from(block_align.max(1)),
            base_ms,
            frames: 0,
            silence: 0,
            held: Vec::new(),
            eof: false,
        }
    }

    fn restart(&mut self, base_ms: i64) {
        self.base_ms = base_ms;
        self.frames = 0;
        self.silence = 0;
        self.held.clear();
        self.eof = false;
    }

    fn accept(&mut self, ts_100ns: i64, bytes: &[u8]) {
        let rel_100ns = i128::from(ts_100ns) - i128::from(self.base_ms) * 10_000;
        let start = (rel_100ns * i128::from(self.rate) / 10_000_000) as i64;
        let gap = start - self.frames;
        let tolerance = (self.rate / 50) as i64;
        let mut skip = 0usize;
        if gap > tolerance {
            self.silence = gap as usize;
            self.frames += gap;
        } else if gap < -tolerance {
            skip = (gap.unsigned_abs() as usize).saturating_mul(self.align).min(bytes.len());
        }
        self.held.extend_from_slice(&bytes[skip..]);
        self.frames += ((bytes.len() - skip) / self.align) as i64;
    }

    fn next_chunk(&mut self) -> Option<Vec<u8>> {
        let max_frames = (self.rate / 4) as usize;
        if self.silence > 0 {
            let n = self.silence.min(max_frames);
            self.silence -= n;
            return Some(vec![0u8; n * self.align]);
        }
        if !self.held.is_empty() {
            return Some(std::mem::take(&mut self.held));
        }
        if self.eof {
            self.frames += max_frames as i64;
            return Some(vec![0u8; max_frames * self.align]);
        }
        None
    }
}

fn audio_timeline(audio: Option<&WasapiPlayer>, base_ms: i64) -> Option<AudioTimeline> {
    audio.map(|a| AudioTimeline::new(a.format.sample_rate, a.format.block_align, base_ms))
}

fn convert_sample(sample: &IMFSample, fmt: VideoFormat) -> Option<Arc<RenderImage>> {
    // SAFETY: sample is a valid IMFSample COM interface returned by ReadSample.
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.ok()?;
    let mut ptr = std::ptr::null_mut();
    let mut cur_len = 0u32;
    // SAFETY: buffer is a valid IMFMediaBuffer; Lock pins ptr for cur_len readable bytes until Unlock below.
    unsafe { buffer.Lock(&mut ptr, None, Some(&mut cur_len)) }.ok()?;
    // SAFETY: buffer.Lock succeeded, guaranteeing ptr is readable for cur_len bytes until buffer.Unlock is called.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) };
    let rendered = if fmt.nv12 {
        nv12_to_render_image(bytes, fmt)
    } else {
        rgb32_to_render_image(bytes, fmt)
    };
    // SAFETY: pairs with buffer.Lock above; bytes is no longer used after conversion finishes.
    unsafe {
        let _ = buffer.Unlock();
    }
    rendered
}

fn show_still(shared: &SharedState, image: Arc<RenderImage>, at_ms: i64) {
    // LOCK: lock order is frames before snapshot (never take frames while holding snapshot).
    if let Ok(mut q) = shared.frames.lock() {
        q.clear();
        q.push_back(DecodedFrame { image, pts_ms: at_ms });
        if let Ok(mut snap) = shared.snapshot.lock() {
            snap.queue_len = 1;
        }
    }
}

fn decode_loop(
    clip: &Clip,
    start_offset_ms: i64,
    shared: &Arc<SharedState>,
    cmd_rx: &mpsc::Receiver<DecodeCmd>,
) -> Result<(), String> {
    let (first_reader, mut video_fmt, mut audio, mut duration_ms) = open_reader(clip, None)?;
    let mut reader = Some(first_reader);

    let mut playing = true;
    let mut eof = false;
    let mut video_done = false;
    let mut eof_at = Instant::now();
    let mut released: Option<bool> = None;
    let mut mono_base_ms = clamp_offset_ms(start_offset_ms, duration_ms);
    let mut sound = audio_timeline(audio.as_ref(), mono_base_ms);
    let mut still_at: Option<i64> = None;
    let mut still_last: Option<IMFSample> = None;
    let mut still_retried = false;
    let mut needs_frame = true;
    let mut mono_start = Instant::now();

    if mono_base_ms > 0
        && let Some(ref r) = reader
    {
        let _ = seek_reader(r, mono_base_ms, duration_ms);
    }
    if let Some(ref a) = audio {
        a.flush(mono_base_ms);
        a.set_playing(true);
    }

    if let Ok(mut snap) = shared.snapshot.lock() {
        snap.duration_ms = duration_ms;
        snap.position_ms = mono_base_ms;
        snap.playing = true;
        snap.eof = false;
        snap.has_audio = audio.is_some();
        snap.notice = None;
        snap.error = None;
    }

    let mut fps_window_start = Instant::now();
    let mut fps_decoded_count: u32 = 0;
    let mut consecutive_convert_errors: u32 = 0;
    let mut handled: u64 = 0;
    let mut settled = false;

    while !shared.stop.load(Ordering::Relaxed) {
        let mut cmds: Vec<DecodeCmd> = Vec::new();
        if released.is_some() || (!playing && !eof && still_at.is_none()) {
            match next_idle_cmd(cmd_rx, &mut settled) {
                Ok(Some(cmd)) => {
                    handled += 1;
                    cmds.push(cmd);
                }
                Ok(None) => {}
                Err(_) => break,
            }
        } else if eof {
            let qlen = shared.frames.lock().map(|q| q.len()).unwrap_or(0);
            if eof_release_due(qlen, eof_at.elapsed()) {
                cmds.push(DecodeCmd::Release);
            }
        }
        while let Ok(cmd) = cmd_rx.try_recv() {
            handled += 1;
            settled = false;
            cmds.push(cmd);
        }
        for cmd in cmds {
            if cmd == DecodeCmd::Stop {
                shared.stop.store(true, Ordering::Relaxed);
                continue;
            }
            let state = match released {
                Some(e) => PlayState::Released { eof: e },
                None if eof => PlayState::Eof,
                None if playing => PlayState::Playing,
                None => PlayState::Paused,
            };
            let (next, action) = on_cmd(state, cmd);
            match action {
                PlayAction::None => {}
                PlayAction::Resume => {
                    mono_start = Instant::now();
                    if let Some(ref a) = audio {
                        a.set_playing(true);
                    }
                }
                PlayAction::Pause => {
                    mono_base_ms = current_clock_ms(audio.as_ref(), mono_base_ms, mono_start, true);
                    if let Some(ref a) = audio {
                        a.set_playing(false);
                    }
                    if needs_frame {
                        still_at = Some(mono_base_ms);
                        still_retried = false;
                    }
                }
                PlayAction::Restart => {
                    video_done = false;
                    needs_frame = true;
                    if let Some(ref mut s) = sound {
                        s.restart(0);
                    }
                    mono_base_ms = 0;
                    mono_start = Instant::now();
                    if let Some(ref r) = reader {
                        let _ = seek_reader(r, 0, duration_ms);
                    }
                    if let Some(ref a) = audio {
                        a.set_playing(true);
                        a.flush(0);
                    }
                    if let Ok(mut snap) = shared.snapshot.lock() {
                        snap.eof = false;
                    }
                }
                PlayAction::SeekTo(target) => {
                    video_done = false;
                    let clamped = clamp_offset_ms(target, duration_ms);
                    if let Ok(mut q) = shared.frames.lock() {
                        q.clear();
                    }
                    if let Some(ref r) = reader {
                        let _ = seek_reader(r, clamped, duration_ms);
                    }
                    if let Some(ref mut s) = sound {
                        s.restart(clamped);
                    }
                    needs_frame = true;
                    still_at = Some(clamped);
                    still_retried = false;
                    still_last = None;
                    mono_base_ms = clamped;
                    mono_start = Instant::now();
                    if let Some(ref a) = audio {
                        a.flush(clamped);
                    }
                    if let Ok(mut snap) = shared.snapshot.lock() {
                        snap.position_ms = clamped;
                        snap.eof = false;
                        snap.queue_len = 0;
                    }
                }
                PlayAction::Release => {
                    let kept = current_clock_ms(audio.as_ref(), mono_base_ms, mono_start, state == PlayState::Playing);
                    mono_base_ms = if duration_ms > 0 { kept.min(duration_ms) } else { kept };
                    if let Ok(mut q) = shared.frames.lock() {
                        q.clear();
                    }
                    audio = None;
                    sound = None;
                    reader = None;
                    if let Clip::Parts(parts) = clip {
                        parts.forget();
                    }
                    if let Ok(mut snap) = shared.snapshot.lock() {
                        snap.playing = false;
                        snap.queue_len = 0;
                        snap.decoded_fps = 0.0;
                    }
                    log_release(if state == PlayState::Eof { "eof" } else { "leave" });
                }
                PlayAction::Reopen { at_ms, play } => {
                    video_done = false;
                    let (r, fmt, a, dur) = open_reader(clip, Some(video_fmt.nv12))?;
                    video_fmt = fmt;
                    if dur > 0 {
                        duration_ms = dur;
                    }
                    let target = clamp_offset_ms(
                        if at_ms == KEPT_POSITION { mono_base_ms } else { at_ms },
                        duration_ms,
                    );
                    if target > 0 {
                        let _ = seek_reader(&r, target, duration_ms);
                    }
                    if let Some(ref a) = a {
                        a.flush(target);
                        a.set_playing(play);
                    }
                    sound = audio_timeline(a.as_ref(), target);
                    needs_frame = true;
                    still_at = Some(target);
                    still_retried = false;
                    still_last = None;
                    audio = a;
                    reader = Some(r);
                    mono_base_ms = target;
                    mono_start = Instant::now();
                    if let Ok(mut snap) = shared.snapshot.lock() {
                        snap.eof = false;
                        snap.position_ms = target;
                        snap.duration_ms = duration_ms;
                        snap.has_audio = audio.is_some();
                        snap.queue_len = 0;
                    }
                }
            }
            playing = next == PlayState::Playing;
            eof = next == PlayState::Eof;
            released = match next {
                PlayState::Released { eof: e } => Some(e),
                _ => None,
            };
            if next != PlayState::Paused {
                still_at = None;
                still_last = None;
            }
        }
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }

        if let Some(ref a) = audio {
            a.set_volume(f32::from_bits(shared.volume_bits.load(Ordering::Relaxed)));
            a.set_muted(shared.muted.load(Ordering::Relaxed));
        }

        if audio.as_ref().is_some_and(WasapiPlayer::failed) {
            if let Some(ref a) = audio {
                mono_base_ms = a.clock_ms();
            }
            mono_start = Instant::now();
            audio = None;
            sound = None;
            if let Some(ref r) = reader {
                deselect_audio_stream(r);
            }
            if let Ok(mut snap) = shared.snapshot.lock() {
                snap.has_audio = false;
                snap.notice = Some(crate::i18n::tr("Audio device lost; playing without sound").into());
            }
        }

        let clock_ms = current_clock_ms(audio.as_ref(), mono_base_ms, mono_start, playing);
        if let Ok(mut snap) = shared.snapshot.lock() {
            snap.position_ms = if duration_ms > 0 {
                clock_ms.min(duration_ms)
            } else {
                clock_ms
            };
            snap.playing = playing;
            snap.eof = eof || released == Some(true);
            snap.idle = settled;
            snap.handled = handled;
        }

        if released.is_some() {
            continue;
        }
        if eof {
            thread::sleep(Duration::from_millis(12));
            continue;
        }
        if !playing && still_at.is_none() {
            continue;
        }
        let Some(ref rd) = reader else {
            thread::sleep(Duration::from_millis(12));
            continue;
        };

        if video_done && still_at.is_none() && clock_ms >= duration_ms {
            mono_base_ms = if duration_ms > 0 { duration_ms } else { clock_ms };
            eof = true;
            eof_at = Instant::now();
            playing = false;
            if let Some(ref a) = audio {
                a.set_playing(false);
            }
            if let Ok(mut snap) = shared.snapshot.lock() {
                snap.eof = true;
                snap.playing = false;
                snap.position_ms = mono_base_ms;
            }
            continue;
        }

        let vq_len = shared.frames.lock().map(|q| q.len()).unwrap_or(0);
        let audio_low = still_at.is_none()
            && audio.as_ref().is_some_and(|a| {
                let target = a.format.sample_rate as usize * a.format.block_align as usize / 4;
                a.queued_bytes() < target
            });
        if audio_low
            && let (Some(a), Some(s)) = (&audio, &mut sound)
            && let Some(chunk) = s.next_chunk()
        {
            a.push_bytes(&chunk);
            continue;
        }
        let is_video = if audio_low {
            false
        } else if vq_len < MAX_QUEUED_FRAMES && !(video_done && still_at.is_none()) {
            true
        } else {
            thread::sleep(Duration::from_millis(4));
            continue;
        };
        let stream = if is_video {
            MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32
        } else {
            MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32
        };

        let mut flags = 0u32;
        let mut ts_100ns = 0i64;
        let mut sample = None;

        // SAFETY: rd is a valid IMFSourceReader on this MF-initialized thread and all out-pointers are valid stack locals.
        let read_res = unsafe {
            rd.ReadSample(
                stream,
                0,
                None,
                Some(&mut flags),
                Some(&mut ts_100ns),
                Some(&mut sample),
            )
        };
        if let Err(e) = read_res {
            return Err(format!("IMFSourceReader::ReadSample: {e}"));
        }

        if is_video && (flags & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32)) != 0 {
            video_fmt = read_video_format(rd, video_fmt.nv12)?;
        }

        if (flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32)) != 0 {
            if !is_video {
                if let Some(ref mut s) = sound {
                    s.eof = true;
                }
                continue;
            }
            if let Some(at) = still_at.take() {
                if let Some(earlier) = still_retry_ms(at, duration_ms, still_last.is_some(), still_retried)
                    && seek_reader(rd, earlier, duration_ms).is_ok()
                {
                    still_retried = true;
                    still_at = Some(at);
                    continue;
                }
                if let Some(image) = still_last.take().and_then(|s| convert_sample(&s, video_fmt)) {
                    show_still(shared, image, at);
                    needs_frame = false;
                }
                continue;
            }
            video_done = true;
            continue;
        }

        let Some(sample) = sample else {
            continue;
        };

        if is_video {
            let pts_ms = ts_100ns / 10_000;
            if let Some(at) = still_at {
                if pts_ms < at {
                    still_last = Some(sample);
                } else {
                    still_at = None;
                    still_last = None;
                    if let Some(image) = convert_sample(&sample, video_fmt) {
                        show_still(shared, image, at);
                        needs_frame = false;
                    }
                }
                continue;
            }
            fps_decoded_count += 1;
            let elapsed = fps_window_start.elapsed().as_secs_f32();
            if elapsed >= 0.5 {
                let dfps = fps_decoded_count as f32 / elapsed;
                if let Ok(mut snap) = shared.snapshot.lock() {
                    snap.decoded_fps = dfps;
                }
                fps_decoded_count = 0;
                fps_window_start = Instant::now();
            }

            let now_ms = current_clock_ms(audio.as_ref(), mono_base_ms, mono_start, playing);
            if pts_ms + 50 < now_ms {
                if let Ok(mut snap) = shared.snapshot.lock() {
                    snap.dropped_frames += 1;
                }
                continue;
            }

            if let Some(image) = convert_sample(&sample, video_fmt) {
                consecutive_convert_errors = 0;
                // LOCK: lock order is frames before snapshot (never take frames while holding snapshot).
                if let Ok(mut q) = shared.frames.lock() {
                    while q.len() >= MAX_QUEUED_FRAMES {
                        q.pop_front();
                        if let Ok(mut snap) = shared.snapshot.lock() {
                            snap.dropped_frames += 1;
                        }
                    }
                    q.push_back(DecodedFrame { image, pts_ms });
                    needs_frame = false;
                    let qlen = q.len();
                    if let Ok(mut snap) = shared.snapshot.lock() {
                        snap.queue_len = qlen;
                    }
                }
            } else {
                consecutive_convert_errors += 1;
                if consecutive_convert_errors >= 30 {
                    return Err(crate::i18n::trf(
                        "Video frame conversion failed {0} times in a row",
                        &[&consecutive_convert_errors],
                    ));
                }
            }
        } else {
            // SAFETY: sample is a valid IMFSample COM interface returned by ReadSample above.
            let Ok(buffer) = (unsafe { sample.ConvertToContiguousBuffer() }) else {
                continue;
            };
            let mut ptr = std::ptr::null_mut();
            let mut cur_len = 0u32;
            // SAFETY: buffer is a valid IMFMediaBuffer; Lock pins ptr for cur_len readable bytes until Unlock below.
            if unsafe { buffer.Lock(&mut ptr, None, Some(&mut cur_len)) }.is_err() {
                continue;
            }
            // SAFETY: buffer.Lock succeeded, guaranteeing ptr is readable for cur_len bytes until buffer.Unlock is called.
            let bytes = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) };
            if let Some(ref mut s) = sound {
                s.accept(ts_100ns, bytes);
            }
            // SAFETY: pairs with buffer.Lock above; bytes is no longer used after accept copies it.
            unsafe {
                let _ = buffer.Unlock();
            }
        }
    }

    Ok(())
}

fn current_clock_ms(
    audio: Option<&WasapiPlayer>,
    mono_base_ms: i64,
    mono_start: Instant,
    playing: bool,
) -> i64 {
    if let Some(a) = audio {
        a.clock_ms()
    } else if playing {
        mono_base_ms + mono_start.elapsed().as_millis() as i64
    } else {
        mono_base_ms
    }
}

#[cfg(test)]
mod tests {
    use super::{clamp_offset_ms, still_retry_ms};

    #[test]
    fn clamp_offset_respects_known_duration() {
        let _why = br_testwhy::why!("03873f1: player seek offsets must clamp into [0, duration] when clip duration is known (agents.md 3.12, 5)");
        assert_eq!(clamp_offset_ms(-500, 10_000), 0);
        assert_eq!(clamp_offset_ms(0, 10_000), 0);
        assert_eq!(clamp_offset_ms(4_200, 10_000), 4_200);
        assert_eq!(clamp_offset_ms(10_000, 10_000), 10_000);
        assert_eq!(clamp_offset_ms(25_000, 10_000), 10_000);
    }

    #[test]
    fn a_still_past_the_last_picture_looks_once_more_earlier() {
        let _why = br_testwhy::why!("V5 (B15): when the pictures end more than a second before the clip, a still at the end found none and stayed black; it seeks once more a few seconds earlier and never loops");
        assert_eq!(Some(3_000), still_retry_ms(9_000, 9_000, false, false));
        assert_eq!(Some(0), still_retry_ms(2_000, 2_000, false, false));
        assert_eq!(None, still_retry_ms(9_000, 9_000, false, true));
        assert_eq!(None, still_retry_ms(9_000, 9_000, true, false));
        assert_eq!(None, still_retry_ms(0, 9_000, false, false));
    }

    #[test]
    fn a_clip_of_a_still_screen_plays_to_its_end() {
        let _why = br_testwhy::why!("0.7.1 Optiplex: a 36.5 s clip of a still screen stopped at 0:34, because playback ended when the last picture was read, not when its time was over");
        let dir = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
        let path = dir.join(format!("br-ui-still-{}.mp4", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, include_bytes!("testdata/still.mp4")).unwrap();
        let started = std::time::Instant::now();
        let player = super::MediaPlayer::open(super::Clip::File(path.clone()), 2_500);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let end = loop {
            let _ = player.take_due_frame();
            let s = player.snapshot();
            if s.eof || s.error.is_some() || std::time::Instant::now() > until {
                break s;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        drop(player);
        let _ = std::fs::remove_file(&path);
        if let Some(e) = end.error {
            eprintln!("skipped, this PC cannot decode H.264: {e}");
            return;
        }
        assert!(end.eof);
        assert_eq!((4_000, 4_000), (end.position_ms, end.duration_ms));
        assert!(started.elapsed() >= std::time::Duration::from_millis(1_400), "the rest is played, not skipped");
    }

    fn from_memory(data: Vec<u8>, locked: std::sync::Arc<std::sync::atomic::AtomicBool>) -> super::Clip {
        super::Clip::parts(move |at| {
            if locked.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("locked".to_string());
            }
            let end = data.len().min(at as usize + br_contracts::REPLAY_PART_BYTES);
            Ok(br_contracts::ReplayPart { total: data.len() as u64, bytes: data[at as usize..end].to_vec() })
        })
    }

    fn wait(player: &super::MediaPlayer, done: impl Fn(&super::PlayerSnapshot, i64) -> bool) -> super::PlayerSnapshot {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut shown = -1;
        loop {
            if let Some(frame) = player.take_due_frame() {
                shown = frame.pts_ms;
            }
            let s = player.snapshot();
            if done(&s, shown) || s.error.is_some() || std::time::Instant::now() > until {
                return s;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn a_replay_plays_from_memory_and_stops_when_it_locks() {
        let _why = br_testwhy::why!("D-102: Play wrote an unencrypted copy to the drive first; a replay now plays from pieces in memory, jumps both ways, and shows nothing more once the pieces are refused");
        let locked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let player = super::MediaPlayer::open(from_memory(include_bytes!("testdata/still.mp4").to_vec(), locked.clone()), 0);
        player.set_muted(true);
        let s = wait(&player, |s, shown| s.duration_ms > 0 && shown >= 0);
        if let Some(e) = s.error {
            eprintln!("skipped, this PC cannot decode H.264: {e}");
            return;
        }
        assert_eq!(4_000, s.duration_ms);
        for target in [2_500, 500] {
            player.seek_ms(target);
            let s = wait(&player, |s, _| (target..target + 1_500).contains(&s.position_ms));
            assert!(s.error.is_none() && (target..target + 1_500).contains(&s.position_ms), "{target}: {s:?}");
        }
        player.release();
        wait(&player, |s, _| s.idle && !s.playing);
        locked.store(true, std::sync::atomic::Ordering::SeqCst);
        player.play();
        let s = wait(&player, |s, _| s.error.is_some());
        assert_eq!((Some("locked"), false), (s.error.as_deref(), s.playing));
        assert!(player.take_due_frame().is_none());
    }

    #[test]
    fn a_missing_video_extension_is_named() {
        let _why = br_testwhy::why!("D-102: a replay whose format Windows cannot decode must say which extension is missing, not stay a black box");
        let mut data = include_bytes!("testdata/still.mp4").to_vec();
        for i in 0..data.len() - 4 {
            if &data[i..i + 4] == b"avc1" {
                data[i..i + 4].copy_from_slice(b"zzc1");
            }
        }
        let player = super::MediaPlayer::open(from_memory(data, std::sync::Arc::default()), 0);
        let s = wait(&player, |s, _| s.error.is_some());
        assert!(s.error.as_deref().is_some_and(|e| e.contains("HEVC") && e.contains("AV1")), "{s:?}");
    }

    #[test]
    fn clamp_offset_allows_non_negative_when_duration_unknown() {
        let _why = br_testwhy::why!("03873f1: player seek offsets clamp negative values to 0 while allowing positive offsets when duration is unknown (agents.md 3.12, 5)");
        assert_eq!(clamp_offset_ms(-100, 0), 0);
        assert_eq!(clamp_offset_ms(7_500, 0), 7_500);
        assert_eq!(clamp_offset_ms(7_500, -1), 7_500);
    }
}

#[cfg(test)]
mod audio_timeline_tests {
    use super::*;

    fn drain(t: &mut AudioTimeline) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(c) = t.next_chunk() {
            out.extend(c);
        }
        out
    }

    #[test]
    fn sound_plays_at_its_sample_time() {
        let _why = br_testwhy::why!("D22: replay sound was played one sample after another, so a late start or a gap moved it to the wrong time; AudioTimeline fills gaps with silence and cuts sound from before the seek target");
        let mut t = AudioTimeline::new(1000, 2, 5_000);
        t.accept(55_000_000, &[7; 200]);
        let out = drain(&mut t);
        assert_eq!(out.len(), (500 + 100) * 2);
        assert!(out[..1000].iter().all(|b| *b == 0) && out[1000..].iter().all(|b| *b == 7));
        t.accept(56_000_000, &[8; 200]);
        assert_eq!(drain(&mut t), vec![8; 200]);

        t.restart(5_000);
        t.accept(49_500_000, &[7; 200]);
        assert_eq!(drain(&mut t).len(), 100);
        t.accept(50_500_000, &[8; 200]);
        assert_eq!(drain(&mut t), vec![8; 200]);
    }

    #[test]
    fn silence_follows_the_end_of_the_sound() {
        let _why = br_testwhy::why!("D22: the audio clock stopped where the sound ended and the picture froze; AudioTimeline gives silence after the audio stream ended");
        let mut t = AudioTimeline::new(1000, 2, 0);
        t.accept(0, &[7; 200]);
        assert_eq!(t.next_chunk().unwrap(), vec![7; 200]);
        assert!(t.next_chunk().is_none());
        t.eof = true;
        assert_eq!(t.next_chunk().unwrap(), vec![0; 500]);
        assert_eq!(t.next_chunk().unwrap(), vec![0; 500]);
    }
}

#[cfg(test)]
mod release_tests {
    use super::*;

    #[test]
    fn eof_releases_reader() {
        let _why = br_testwhy::why!("N4 (7da479a): player kept MF reader, decoder, audio, and frames allocated after EOS; EOS must transition to Released (agents.md 3.12, 5)");
        assert_eq!(
            on_cmd(PlayState::Eof, DecodeCmd::Release),
            (PlayState::Released { eof: true }, PlayAction::Release)
        );
        assert!(eof_release_due(0, Duration::ZERO));
        assert!(!eof_release_due(2, Duration::from_millis(100)));
        assert!(eof_release_due(2, Duration::from_secs(1)));
    }

    #[test]
    fn play_after_eof_reopens_at_zero() {
        let _why = br_testwhy::why!("N4 (7da479a): pressing Play after EOS reader release must reopen the replay at 0 ms (agents.md 3.12, 5)");
        assert_eq!(
            on_cmd(PlayState::Released { eof: true }, DecodeCmd::Play),
            (PlayState::Playing, PlayAction::Reopen { at_ms: 0, play: true })
        );
        assert_eq!(on_cmd(PlayState::Eof, DecodeCmd::Play), (PlayState::Playing, PlayAction::Restart));
    }

    #[test]
    fn seek_after_release_reopens_at_target() {
        let _why = br_testwhy::why!("N4 (7da479a): seeking after reader release must reopen the replay paused at the target offset (agents.md 3.12, 5)");
        for eof in [false, true] {
            assert_eq!(
                on_cmd(PlayState::Released { eof }, DecodeCmd::Seek(4_200)),
                (PlayState::Paused, PlayAction::Reopen { at_ms: 4_200, play: false })
            );
        }
    }

    #[test]
    fn release_keeps_position() {
        let _why = br_testwhy::why!("N4 (7da479a): leaving the player page releases the reader and keeps KEPT_POSITION so Play resumes where the user left off (agents.md 3.12, 5)");
        for state in [PlayState::Playing, PlayState::Paused] {
            assert_eq!(
                on_cmd(state, DecodeCmd::Release),
                (PlayState::Released { eof: false }, PlayAction::Release)
            );
        }
        assert_eq!(
            on_cmd(PlayState::Released { eof: false }, DecodeCmd::Play),
            (PlayState::Playing, PlayAction::Reopen { at_ms: KEPT_POSITION, play: true })
        );
        let r = PlayState::Released { eof: false };
        assert_eq!(on_cmd(r, DecodeCmd::Pause), (r, PlayAction::None));
        assert_eq!(on_cmd(r, DecodeCmd::Release), (r, PlayAction::None));
    }

    #[test]
    fn plain_transitions_match_the_old_loop() {
        let _why = br_testwhy::why!("N4 (7da479a): non-released Play, Pause, and Seek state transitions must stay intact alongside reader release (agents.md 5)");
        assert_eq!(on_cmd(PlayState::Paused, DecodeCmd::Play), (PlayState::Playing, PlayAction::Resume));
        assert_eq!(on_cmd(PlayState::Playing, DecodeCmd::Pause), (PlayState::Paused, PlayAction::Pause));
        assert_eq!(
            on_cmd(PlayState::Eof, DecodeCmd::Seek(10)),
            (PlayState::Paused, PlayAction::SeekTo(10))
        );
        assert_eq!(
            on_cmd(PlayState::Playing, DecodeCmd::Seek(10)),
            (PlayState::Playing, PlayAction::SeekTo(10))
        );
    }
}

#[cfg(test)]
mod nv12_tests {
    use super::*;

    fn fmt(w: u32, h: u32, stride: i32) -> VideoFormat {
        VideoFormat { width: w, height: h, stride, nv12: true, crop_x: 0, crop_y: 0, crop_w: w, crop_h: h }
    }

    #[test]
    fn nv12_converts_black_white_and_grey_with_bt709_limited_range() {
        let _why = br_testwhy::why!("documented: NV12-to-BGRA replay decode uses BT.709 limited range matching agent H.264/HEVC/AV1 encoders (f33fd6a, agents.md 3.12)");
        let mut src = vec![16u8, 235, 126, 126, 16, 235, 126, 126];
        src.extend_from_slice(&[128, 128, 128, 128]);
        let out = nv12_to_bgra(&src, fmt(4, 2, 4)).unwrap();
        assert_eq!(&out[0..4], &[0, 0, 0, 255]);
        assert_eq!(&out[4..8], &[255, 255, 255, 255]);
        let grey = out[8];
        assert!((127..=129).contains(&grey), "{grey}");
        assert_eq!(out[8], out[9]);
        assert_eq!(out[9], out[10]);
    }

    #[test]
    fn nv12_red_has_red_dominant() {
        let _why = br_testwhy::why!("documented: NV12-to-BGRA BT.709 conversion must map chroma planes into BGRA byte order without swapping red and blue (f33fd6a, agents.md 3.12)");
        let src = vec![63u8, 63, 63, 63, 102, 240];
        let out = nv12_to_bgra(&src, fmt(2, 2, 2)).unwrap();
        assert!(out[2] > 240 && out[1] < 20 && out[0] < 20, "{:?}", &out[0..4]);
    }

    #[test]
    fn nv12_rejects_a_short_buffer_and_a_bad_crop() {
        let _why = br_testwhy::why!("documented: NV12-to-BGRA decoder must reject truncated buffers and out-of-bounds crops instead of reading past memory (f33fd6a, agents.md 3.12)");
        assert!(nv12_to_bgra(&[0u8; 5], fmt(2, 2, 2)).is_none());
        let mut f = fmt(2, 2, 2);
        f.crop_w = 4;
        assert!(nv12_to_bgra(&[0u8; 6], f).is_none());
    }

    #[test]
    fn a_paused_clip_blocks_on_its_commands_h33() {
        let _why = br_testwhy::why!("H33: a paused clip polled its commands every 12 ms; after one settle wait the decode thread blocks until a command arrives");
        let (tx, rx) = std::sync::mpsc::channel();
        let mut settled = false;
        assert_eq!(Ok(None), super::next_idle_cmd(&rx, &mut settled));
        assert!(settled);
        let sender = std::thread::spawn(move || {
            std::thread::sleep(super::PAUSE_SETTLE * 3);
            tx.send(DecodeCmd::Play).unwrap();
            tx
        });
        assert_eq!(Ok(Some(DecodeCmd::Play)), super::next_idle_cmd(&rx, &mut settled));
        assert!(!settled);
        drop(sender.join().unwrap());
        assert!(super::next_idle_cmd(&rx, &mut settled).is_err());
    }
}
