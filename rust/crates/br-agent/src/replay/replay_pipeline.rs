// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Per-canvas / per-monitor replay pipeline: dirty-rect compositing, masks, cursor overlay,
//! encoder submission, and watchdog.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
    D3D11_CPU_ACCESS_WRITE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_MAP_READ_WRITE,
    D3D11_MAPPED_SUBRESOURCE,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Resource,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::System::Performance::QueryPerformanceFrequency;
use windows::core::Interface;

use crate::capture::gpu_devices::{GpuDevice, GpuDeviceCache};
use crate::capture::output_capture::{DirtyMapper, FramePacer, OutputCapture};
use crate::capture::video_scaler::{VideoScaler, VideoScalerParams};
use crate::native::{Rect, qpc, tick_count64};
use crate::replay::canvas_blit::{CanvasBlit, Nv12Mut, Nv12Ref};
use crate::replay::cursor_overlay::{
    CursorDrawParams, CursorPainter, CursorProbe, CursorShape, CursorState,
};
use crate::replay::encoder_watchdog::EncoderWatchdog;
use crate::replay::gpu_composite::GpuComposite;
use crate::replay::replay_layout::{CanvasLayout, MonitorPlacement, dirty_to_dest};
use crate::replay::video_encoders::{
    EncoderCandidate, EncoderCreateParams, EncoderFactory, VideoEncoder,
};
use crate::replay::video_stream::VideoStream;

#[derive(Clone)]
pub struct PipelineSpec {
    pub key: String,
    pub sources: Vec<Arc<OutputCapture>>,
    pub candidate: EncoderCandidate,
    pub fps: i32,
    pub kbps: i32,
    pub resolution: String,
    pub scale_percent: i32,
}

struct Slot {
    source: Arc<OutputCapture>,
    dest: Rect,
    scaler: VideoScaler,
    stagings: [ID3D11Texture2D; 2],
    generation: i32,
    source_width: i32,
    source_height: i32,
    pending: i32,
    pending_rect: Rect,
    next_staging: usize,
    masks: Vec<Rect>,
    force_full: bool,
}

pub struct ReplayPipeline {
    pub spec: PipelineSpec,
    pub stream: Arc<VideoStream>,
    pub encoder: Box<dyn VideoEncoder>,
    pub layout: CanvasLayout,
    pub pacer: FramePacer,
    enc_dev: Arc<GpuDevice>,
    mirror: ID3D11Texture2D,
    pool: Option<[ID3D11Texture2D; 4]>,
    gpu: Option<GpuComposite>,
    slots: Vec<Slot>,
    pool_index: isize,
    black_sent: bool,
    canvas_changed: bool,
    last_submit_pts: i64,
    last_forced_pts: i64,
    painter: CursorPainter,
    cursor: CursorState,
    needs_rebuild: bool,
    pub masks_now: Option<MasksProvider>,
    encoder_failure: Option<String>,
    watchdog: EncoderWatchdog,
    pub synthetic_motion: AtomicBool,
    pub motion_ticks: AtomicI64,
    pub motion_ticks_at_warm: AtomicI64,
    motion_frame: i64,
    pub copy_ticks: i64,
    pub copy_count: i64,
    pub submit_count: i64,
    pub repeat_count: i64,
    pub busy_count: i64,
}

pub type MasksProvider = Arc<dyn Fn() -> Vec<Rect> + Send + Sync>;

// SAFETY: ReplayPipeline is owned and ticked exclusively by the single replay-engine thread, and all D3D11 context calls serialize on device gates.
unsafe impl Send for ReplayPipeline {}

impl ReplayPipeline {
    pub fn create(
        spec: PipelineSpec,
        stream: Arc<VideoStream>,
        devices: &GpuDeviceCache,
    ) -> Result<Self, String> {
        for s in &spec.sources {
            if s.source_width() <= 0 || s.device().is_none() {
                return Err("source not ready".to_string());
            }
        }
        let placements: Vec<MonitorPlacement> = spec
            .sources
            .iter()
            .map(|o| MonitorPlacement {
                index: o.info().index,
                left: o.info().left,
                top: o.info().top,
                width: o.source_width(),
                height: o.source_height(),
            })
            .collect();

        let enc_dev = devices.get(spec.candidate.adapter.luid)?;
        let mut chosen: Option<(Box<dyn VideoEncoder>, CanvasLayout)> = None;
        let mut prev_w = -1;
        let mut prev_h = -1;
        let mut last_err = "encoder creation failed".to_string();

        for &(max_w, max_h) in EncoderFactory::SIZE_LIMITS {
            let candidate_layout = CanvasLayout::compute(
                &placements,
                Some(&spec.resolution),
                spec.scale_percent,
                max_w,
                max_h,
            )?;
            if candidate_layout.width == prev_w && candidate_layout.height == prev_h {
                continue;
            }
            prev_w = candidate_layout.width;
            prev_h = candidate_layout.height;

            let session = stream.begin_session(
                spec.candidate.codec,
                candidate_layout.width,
                candidate_layout.height,
                spec.fps,
            );
            let stream_cb = stream.clone();
            match EncoderFactory::create(
                &spec.candidate,
                enc_dev.clone(),
                EncoderCreateParams {
                    width: candidate_layout.width,
                    height: candidate_layout.height,
                    fps: spec.fps,
                    kbps: spec.kbps,
                },
                Arc::new(move |d, p, k| stream_cb.on_packet(session, d, p, k)),
            ) {
                Ok(enc) => {
                    chosen = Some((enc, candidate_layout));
                    break;
                }
                Err(e) => last_err = e,
            }
        }

        let Some((encoder, layout)) = chosen else {
            return Err(last_err);
        };

        let surf_w = encoder.surface_width();
        let surf_h = encoder.surface_height();

        let (mirror, pool) = {
            let _g = enc_dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            let mirror_desc = D3D11_TEXTURE2D_DESC {
                Width: surf_w as u32,
                Height: surf_h as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: (D3D11_CPU_ACCESS_READ.0 | D3D11_CPU_ACCESS_WRITE.0) as u32,
                MiscFlags: 0,
            };
            let mut mirror = None;
            // SAFETY: enc_dev.gate is held, mirror_desc is a valid NV12 staging texture descriptor, and mirror is a valid out-pointer.
            unsafe {
                enc_dev
                    .device
                    .CreateTexture2D(&mirror_desc, None, Some(&mut mirror))
            }
            .map_err(|e| format!("CreateTexture2D mirror: {e}"))?;
            let mirror = mirror.ok_or_else(|| "mirror null".to_string())?;
            let mirror_res: ID3D11Resource = mirror.cast().map_err(|e| e.to_string())?;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: enc_dev.gate is held, mirror_res is a CPU read-write STAGING texture on enc_dev, and mapped is a valid out-pointer.
            unsafe {
                enc_dev
                    .context
                    .Map(&mirror_res, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut mapped))
            }
            .map_err(|e| format!("Map mirror: {e}"))?;
            // SAFETY: mirror_res is mapped read-write as an NV12 surf_w x surf_h buffer with RowPitch pitch and is unmapped before releasing enc_dev.gate.
            unsafe {
                CanvasBlit::clear(
                    Nv12Mut {
                        ptr: mapped.pData.cast::<u8>(),
                        pitch: mapped.RowPitch as usize,
                        plane_height: surf_h as usize,
                    },
                    surf_w as usize,
                );
                enc_dev.context.Unmap(&mirror_res, 0);
            }

            let pool = if !encoder.copies_input() {
                let pool_desc = D3D11_TEXTURE2D_DESC {
                    Width: surf_w as u32,
                    Height: surf_h as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut arr = Vec::with_capacity(4);
                for _ in 0..4 {
                    let mut tex = None;
                    // SAFETY: enc_dev.gate is held, pool_desc is a valid NV12 default-usage texture descriptor, and tex is a valid out-pointer.
                    unsafe {
                        enc_dev
                            .device
                            .CreateTexture2D(&pool_desc, None, Some(&mut tex))
                    }
                    .map_err(|e| format!("CreateTexture2D pool: {e}"))?;
                    arr.push(tex.ok_or_else(|| "pool tex null".to_string())?);
                }
                Some(arr.try_into().map_err(|_| "pool len".to_string())?)
            } else {
                None
            };
            (mirror, pool)
        };

        let mut slots = Vec::with_capacity(spec.sources.len());
        for src in &spec.sources {
            let dest_dest = layout
                .for_monitor(src.info().index)
                .ok_or_else(|| format!("No destination for monitor {}", src.info().index))?;
            let dest_rect = dest_dest.rect;
            let dest_w = dest_rect.width();
            let dest_h = dest_rect.height();
            let src_dev = src
                .device()
                .ok_or_else(|| "source device missing".to_string())?;
            let (scaler, stagings) = {
                let _g = src_dev.gate.lock().unwrap_or_else(|e| e.into_inner());
                let scaler = VideoScaler::new(
                    src_dev.clone(),
                    VideoScalerParams {
                        src_w: src.source_width(),
                        src_h: src.source_height(),
                        dst_w: dest_w,
                        dst_h: dest_h,
                        dst_format: DXGI_FORMAT_NV12,
                        with_staging: false,
                        rotation_degrees: 0,
                    },
                )
                .map_err(|e| e.to_string())?;
                let st_desc = D3D11_TEXTURE2D_DESC {
                    Width: dest_w as u32,
                    Height: dest_h as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut st0 = None;
                let mut st1 = None;
                // SAFETY: src_dev.gate is held, st_desc is a valid NV12 staging texture descriptor, and st0 is a valid out-pointer.
                unsafe {
                    src_dev
                        .device
                        .CreateTexture2D(&st_desc, None, Some(&mut st0))
                }
                .map_err(|e| format!("CreateTexture2D staging0: {e}"))?;
                // SAFETY: src_dev.gate is held, st_desc is a valid NV12 staging texture descriptor, and st1 is a valid out-pointer.
                unsafe {
                    src_dev
                        .device
                        .CreateTexture2D(&st_desc, None, Some(&mut st1))
                }
                .map_err(|e| format!("CreateTexture2D staging1: {e}"))?;
                (
                    scaler,
                    [
                        st0.ok_or_else(|| "st0 null".to_string())?,
                        st1.ok_or_else(|| "st1 null".to_string())?,
                    ],
                )
            };
            slots.push(Slot {
                source: src.clone(),
                dest: dest_rect,
                scaler,
                stagings,
                generation: src.feed_generation(),
                source_width: src.source_width(),
                source_height: src.source_height(),
                pending: -1,
                pending_rect: Rect::default(),
                next_staging: 0,
                masks: Vec::new(),
                force_full: true,
            });
        }

        let gpu = if Self::gpu_path_possible(
            !encoder.copies_input() && pool.is_some(),
            &enc_dev,
            spec.sources.iter().filter_map(|s| s.device()),
        ) {
            let _g = enc_dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            match GpuComposite::new(enc_dev.clone(), surf_w, surf_h) {
                Ok(g) => Some(g),
                Err(e) => {
                    crate::util::AgentLog::warn_err("replay GPU compositing unavailable", &e);
                    None
                }
            }
        } else {
            None
        };

        let mut freq = 0i64;
        // SAFETY: freq is a valid writable stack i64 out-pointer.
        unsafe {
            let _ = QueryPerformanceFrequency(&mut freq);
        }
        let pacer = FramePacer::new(spec.fps, freq.max(1));

        Ok(Self {
            spec,
            stream,
            encoder,
            layout,
            pacer,
            enc_dev,
            mirror,
            pool,
            gpu,
            slots,
            pool_index: -1,
            black_sent: false,
            canvas_changed: true,
            last_submit_pts: i64::MIN / 2,
            last_forced_pts: i64::MIN / 2,
            painter: CursorPainter::new(),
            cursor: CursorState::HIDDEN,
            needs_rebuild: false,
            masks_now: None,
            encoder_failure: None,
            watchdog: EncoderWatchdog::new(tick_count64(), EncoderWatchdog::DEFAULT_STALL_MS),
            synthetic_motion: AtomicBool::new(false),
            motion_ticks: AtomicI64::new(0),
            motion_ticks_at_warm: AtomicI64::new(0),
            motion_frame: 0,
            copy_ticks: 0,
            copy_count: 0,
            submit_count: 0,
            repeat_count: 0,
            busy_count: 0,
        })
    }

    pub fn needs_rebuild(&self) -> bool {
        self.needs_rebuild
    }

    pub fn encoder_failure(&self) -> Option<&str> {
        self.encoder_failure.as_deref()
    }

    pub fn encoder_device(&self) -> &Arc<GpuDevice> {
        &self.enc_dev
    }

    pub fn gpu_compositing(&self) -> bool {
        self.gpu.is_some()
    }

    pub fn gpu_path_possible(
        encoder_takes_texture: bool,
        enc_dev: &Arc<GpuDevice>,
        mut source_devices: impl Iterator<Item = Arc<GpuDevice>>,
    ) -> bool {
        encoder_takes_texture && source_devices.all(|d| Arc::ptr_eq(&d, enc_dev))
    }

    // PRIVACY: nothing is copied from the picture before an outage, so a mask that is gone stays black until a new frame arrives.
    fn take_dirty(slot: &mut Slot, force_all: bool) -> Rect {
        if !slot.source.picture_current() {
            slot.force_full = true;
            return Rect::default();
        }
        let dirty = slot.source.take_feed_dirty();
        if std::mem::take(&mut slot.force_full) || force_all {
            return Rect::new(0, 0, slot.source_width, slot.source_height);
        }
        dirty
    }

    fn slot_masks(slot: &Slot, desktop_masks: &[Rect]) -> Vec<Rect> {
        let src_left = slot.source.info().left;
        let src_top = slot.source.info().top;
        let src_w = slot.source_width;
        let src_h = slot.source_height;
        let dest_w = slot.dest.width();
        let dest_h = slot.dest.height();
        let mut out = Vec::new();
        for m in desktop_masks {
            let l = m.left.max(src_left);
            let t = m.top.max(src_top);
            let r = m.right.min(src_left + src_w);
            let b = m.bottom.min(src_top + src_h);
            if r > l && b > t {
                let src_local = Rect::new(l - src_left, t - src_top, r - src_left, b - src_top);
                let d = dirty_to_dest(src_local, src_w, src_h, dest_w, dest_h, 0);
                out.push(Rect::new(
                    d.left + slot.dest.left,
                    d.top + slot.dest.top,
                    d.right + slot.dest.left,
                    d.bottom + slot.dest.top,
                ));
            }
        }
        out
    }

    fn tick_gpu(&mut self, pts_100ns: i64, desktop_masks: &[Rect], force_all: bool) {
        let t0 = qpc();
        let cursor = CursorProbe::current();
        let cursor_changes_picture = CursorState::changes_picture(self.cursor, cursor);
        self.cursor = cursor;
        let mut copied_anything = false;
        let mut canvas_changed = false;
        if let Some(gpu) = self.gpu.as_ref() {
            let _g = self.enc_dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            for slot in self.slots.iter_mut() {
                let new_masks = Self::slot_masks(slot, desktop_masks);
                let mask_changed = slot.masks != new_masks;
                if mask_changed {
                    slot.masks = new_masks;
                    slot.force_full = true;
                    canvas_changed = true;
                }
                let src_w = slot.source_width;
                let src_h = slot.source_height;
                let dirty = Self::take_dirty(slot, force_all);
                let mut wrote = false;
                if !DirtyMapper::is_empty(dirty)
                    && let Some(latest) = slot.source.latest()
                {
                    let rect =
                        dirty_to_dest(dirty, src_w, src_h, slot.dest.width(), slot.dest.height(), 2);
                    if slot.scaler.run(&latest, false).is_ok()
                        && gpu.copy_in(
                            &slot.scaler.output,
                            rect,
                            slot.dest.left + rect.left,
                            slot.dest.top + rect.top,
                        )
                    {
                        wrote = true;
                        copied_anything = true;
                        canvas_changed = true;
                    }
                }
                if (wrote || mask_changed) && !slot.masks.is_empty() {
                    // PRIVACY: Black out masked private or excluded window regions on the GPU replay canvas before encoding.
                    for &m in &slot.masks {
                        gpu.fill_black(m);
                    }
                }
            }
        }
        // PRIVACY: the picture can be newer than the masks of this tick (a window that opened in between), so it also gets the masks of now before it is encoded; the next tick draws it afresh.
        // LOCK: the masks are asked for without the device gate.
        if copied_anything && let (Some(gpu), Some(now)) = (self.gpu.as_ref(), self.masks_now.as_ref()) {
            let now = now();
            let _g = self.enc_dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            for slot in self.slots.iter_mut() {
                for m in Self::slot_masks(slot, &now) {
                    if !slot.masks.contains(&m) {
                        gpu.fill_black(m);
                        slot.force_full = true;
                    }
                }
            }
        }
        if copied_anything {
            self.copy_ticks += qpc() - t0;
            self.copy_count += 1;
        }
        self.canvas_changed |= canvas_changed || cursor_changes_picture;

        let half_frame = 5_000_000 / self.spec.fps.max(1) as i64;
        let new_picture = self.canvas_changed || force_all;
        if !new_picture && pts_100ns - self.last_submit_pts < 10_000_000 - half_frame {
            self.repeat_count += 1;
            return;
        }
        self.watchdog.attempt(tick_count64());
        if !self.encoder.ready_for_input() {
            self.busy_count += 1;
            return;
        }
        let force_key = self.submit_count == 0
            || pts_100ns - self.stream.last_key_pts().max(self.last_forced_pts)
                >= 10_000_000 - half_frame;
        let next_pool = ((self.pool_index + 1) % 4) as usize;
        let Some(tex) = self.pool.as_ref().map(|p| p[next_pool].clone()) else {
            return;
        };
        if let Some(gpu) = self.gpu.as_ref() {
            let _g = self.enc_dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            gpu.copy_out(&tex);
        }
        if cursor.visible
            && let Some((shape, params)) = find_cursor_slot(&self.slots, cursor)
            && let Some(gpu) = self.gpu.as_mut()
        {
            gpu.draw_cursor(&tex, &shape, params);
        }
        self.pool_index = next_pool as isize;
        if self.encoder.try_submit(&tex, pts_100ns, force_key) {
            self.canvas_changed = false;
            self.last_submit_pts = pts_100ns;
            if force_key {
                self.last_forced_pts = pts_100ns;
            }
            self.submit_count += 1;
        }
    }

    pub fn tick(&mut self, pts_100ns: i64, desktop_masks: &[Rect], force_all: bool) {
        for slot in &self.slots {
            if slot.source.disposed()
                || slot.source.feed_generation() != slot.generation
                || slot.source.source_width() != slot.source_width
                || slot.source.source_height() != slot.source_height
            {
                self.needs_rebuild = true;
                return;
            }
        }

        let now_ms = tick_count64();
        let enc_err = self.encoder.error();
        if let Some(failure) =
            self.watchdog
                .check(now_ms, self.encoder.packets_out(), enc_err.as_deref())
        {
            self.encoder_failure = Some(failure);
            self.needs_rebuild = true;
            return;
        }

        if !self.black_sent {
            self.submit_black(pts_100ns);
            return;
        }

        if self.gpu.is_some() && !self.synthetic_motion.load(Ordering::Acquire) {
            self.tick_gpu(pts_100ns, desktop_masks, force_all);
            return;
        }

        let t0 = qpc();
        let mut copied_anything = false;
        let mut canvas_changed = false;

        let mut mirror_ptr: *mut u8 = std::ptr::null_mut();
        let mut mirror_pitch = 0usize;
        let mut mirror_mapped = false;
        let surf_h = self.encoder.surface_height() as usize;

        let mirror_res: Option<ID3D11Resource> = self.mirror.cast().ok();
        let ensure_mirror_mapped = |mapped_flag: &mut bool,
                                    ptr: &mut *mut u8,
                                    pitch: &mut usize| {
            if !*mapped_flag
                && let Some(ref res) = mirror_res
            {
                let _g = self.enc_dev.gate.lock().unwrap_or_else(|e| e.into_inner());
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                // SAFETY: enc_dev.gate is held, res is self.mirror (CPU read-write STAGING texture), and m is a valid out-pointer.
                if unsafe {
                    self.enc_dev
                        .context
                        .Map(res, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut m))
                }
                .is_ok()
                {
                    *ptr = m.pData.cast::<u8>();
                    *pitch = m.RowPitch as usize;
                    *mapped_flag = true;
                }
            }
        };

        let cursor = CursorProbe::current();
        let cursor_moved = cursor != self.cursor;
        self.cursor = cursor;
        for slot in &mut self.slots {
            if slot.pending >= 0 && !slot.source.picture_current() {
                slot.pending = -1;
                slot.force_full = true;
            }
        }
        let any_pending = self.slots.iter().any(|s| s.pending >= 0);
        let mut restored = false;
        if self.painter.has_patch() && (cursor_moved || any_pending) {
            ensure_mirror_mapped(&mut mirror_mapped, &mut mirror_ptr, &mut mirror_pitch);
            if mirror_mapped {
                // SAFETY: self.mirror is mapped read-write as an NV12 surface of height surf_h with pitch mirror_pitch and stays mapped until tick ends.
                unsafe {
                    self.painter.restore(Nv12Mut {
                        ptr: mirror_ptr,
                        pitch: mirror_pitch,
                        plane_height: surf_h,
                    });
                }
                restored = true;
                canvas_changed = true;
            }
        }

        let mut slot_written = vec![false; self.slots.len()];
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.pending >= 0
                && let Some(src_dev) = slot.source.device()
            {
                let dest_h = slot.dest.height() as usize;
                ensure_mirror_mapped(&mut mirror_mapped, &mut mirror_ptr, &mut mirror_pitch);
                let _g = src_dev.gate.lock().unwrap_or_else(|e| e.into_inner());
                let staging = &slot.stagings[slot.pending as usize];
                if let Ok(st_res) = staging.cast::<ID3D11Resource>() {
                    let mut sm = D3D11_MAPPED_SUBRESOURCE::default();
                    // SAFETY: src_dev.gate is held, st_res is a CPU-readable STAGING texture on src_dev, and sm is a valid out-pointer.
                    let map = unsafe {
                        src_dev.context.Map(
                            &st_res,
                            0,
                            D3D11_MAP_READ,
                            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                            Some(&mut sm),
                        )
                    };
                    if let Err(ref e) = map
                        && e.code() == DXGI_ERROR_WAS_STILL_DRAWING
                    {
                        continue;
                    }
                    if map.is_ok() {
                        if mirror_mapped {
                            // SAFETY: st_res and self.mirror are distinct mapped NV12 buffers; pending_rect lies within dest and maps inside mirror at slot.dest.
                            unsafe {
                                CanvasBlit::copy_rect(
                                    Nv12Ref {
                                        ptr: sm.pData.cast::<u8>(),
                                        pitch: sm.RowPitch as usize,
                                        plane_height: dest_h,
                                    },
                                    Nv12Mut {
                                        ptr: mirror_ptr,
                                        pitch: mirror_pitch,
                                        plane_height: surf_h,
                                    },
                                    slot.pending_rect,
                                    slot.dest.left,
                                    slot.dest.top,
                                );
                            }
                        }
                        // SAFETY: src_dev.gate is held and st_res was mapped above in this scope.
                        unsafe {
                            src_dev.context.Unmap(&st_res, 0);
                        }
                    }
                }
                slot.pending = -1;
                slot_written[i] = true;
                canvas_changed = true;
                copied_anything = true;
            }
        }

        for (i, slot) in self.slots.iter_mut().enumerate() {
            let src_left = slot.source.info().left;
            let src_top = slot.source.info().top;
            let src_w = slot.source_width;
            let src_h = slot.source_height;
            let dest_w = slot.dest.width();
            let dest_h = slot.dest.height();

            let mut new_masks = Vec::new();
            for m in desktop_masks {
                let l = m.left.max(src_left);
                let t = m.top.max(src_top);
                let r = m.right.min(src_left + src_w);
                let b = m.bottom.min(src_top + src_h);
                if r > l && b > t {
                    let src_local = Rect::new(l - src_left, t - src_top, r - src_left, b - src_top);
                    let dest_local = dirty_to_dest(src_local, src_w, src_h, dest_w, dest_h, 0);
                    new_masks.push(Rect::new(
                        dest_local.left + slot.dest.left,
                        dest_local.top + slot.dest.top,
                        dest_local.right + slot.dest.left,
                        dest_local.bottom + slot.dest.top,
                    ));
                }
            }
            let mask_changed = slot.masks != new_masks;
            if mask_changed {
                slot.masks = new_masks;
                slot.force_full = true;
            }
            if (slot_written[i] || mask_changed || restored) && !slot.masks.is_empty() {
                ensure_mirror_mapped(&mut mirror_mapped, &mut mirror_ptr, &mut mirror_pitch);
                if mirror_mapped {
                    // PRIVACY: Black out masked private or excluded window regions on the CPU replay canvas before encoding.
                    for &mr in &slot.masks {
                        // SAFETY: self.mirror is mapped read-write as an NV12 surface of height surf_h and mr is clipped within slot.dest.
                        unsafe {
                            CanvasBlit::fill_black(
                                Nv12Mut {
                                    ptr: mirror_ptr,
                                    pitch: mirror_pitch,
                                    plane_height: surf_h,
                                },
                                mr,
                            );
                        }
                    }
                    canvas_changed = true;
                }
            }
        }

        if cursor.visible
            && !self.painter.has_patch()
            && (cursor_moved || restored)
            && let Some((shape, params)) = find_cursor_slot(&self.slots, cursor)
        {
            ensure_mirror_mapped(&mut mirror_mapped, &mut mirror_ptr, &mut mirror_pitch);
            if mirror_mapped {
                // SAFETY: self.mirror is mapped read-write as an NV12 surface of height surf_h and params.clip equals slot.dest within mirror.
                unsafe {
                    self.painter.draw(
                        Nv12Mut {
                            ptr: mirror_ptr,
                            pitch: mirror_pitch,
                            plane_height: surf_h,
                        },
                        &shape,
                        params,
                    );
                }
                canvas_changed = true;
            }
        }

        if self.synthetic_motion.load(Ordering::Acquire) {
            let m0 = qpc();
            ensure_mirror_mapped(&mut mirror_mapped, &mut mirror_ptr, &mut mirror_pitch);
            if mirror_mapped {
                self.motion_frame += 1;
                // SAFETY: self.mirror is mapped read-write as an NV12 surface at least layout.width x layout.height in size.
                unsafe {
                    CanvasBlit::paint_motion(
                        Nv12Mut {
                            ptr: mirror_ptr,
                            pitch: mirror_pitch,
                            plane_height: surf_h,
                        },
                        self.layout.width as usize,
                        self.layout.height as usize,
                        self.motion_frame,
                    );
                }
            }
            self.motion_ticks.fetch_add(qpc() - m0, Ordering::Relaxed);
            canvas_changed = true;
        }

        for slot in &mut self.slots {
            let Some(src_dev) = slot.source.device() else {
                continue;
            };
            let dest_w = slot.dest.width();
            let dest_h = slot.dest.height();
            let src_w = slot.source_width;
            let src_h = slot.source_height;
            let _g = src_dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            let dirty = Self::take_dirty(slot, force_all);
            if !DirtyMapper::is_empty(dirty)
                && let Some(latest) = slot.source.latest()
            {
                let rect = dirty_to_dest(dirty, src_w, src_h, dest_w, dest_h, 2);
                if slot.scaler.run(&latest, false).is_ok() {
                    slot.next_staging ^= 1;
                    let k = slot.next_staging;
                    if let (Ok(st_res), Ok(out_res)) = (
                        slot.stagings[k].cast::<ID3D11Resource>(),
                        slot.scaler.output.cast::<ID3D11Resource>(),
                    ) {
                        // SAFETY: src_dev.gate is held and st_res and out_res are matching dest_w x dest_h NV12 textures on src_dev.
                        unsafe {
                            src_dev.context.CopyResource(&st_res, &out_res);
                        }
                        slot.pending_rect = if slot.pending >= 0 {
                            Rect::new(
                                slot.pending_rect.left.min(rect.left),
                                slot.pending_rect.top.min(rect.top),
                                slot.pending_rect.right.max(rect.right),
                                slot.pending_rect.bottom.max(rect.bottom),
                            )
                        } else {
                            rect
                        };
                        slot.pending = k as i32;
                        copied_anything = true;
                    }
                }
            }
        }

        if copied_anything {
            self.copy_ticks += qpc() - t0;
            self.copy_count += 1;
        }

        if mirror_mapped
            && let Some(ref res) = mirror_res
        {
            let _g = self.enc_dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: enc_dev.gate is held and mirror_res was mapped earlier in this tick.
            unsafe {
                self.enc_dev.context.Unmap(res, 0);
            }
        }

        self.canvas_changed |= canvas_changed;

        let half_frame = 5_000_000 / self.spec.fps.max(1) as i64;
        let new_picture = self.canvas_changed || force_all;
        if !new_picture && pts_100ns - self.last_submit_pts < 10_000_000 - half_frame {
            self.repeat_count += 1;
            return;
        }

        self.watchdog.attempt(now_ms);
        if !self.encoder.ready_for_input() {
            self.busy_count += 1;
            return;
        }

        let force_key = self.submit_count == 0
            || pts_100ns - self.stream.last_key_pts().max(self.last_forced_pts)
                >= 10_000_000 - half_frame;

        if self.submit_mirror(pts_100ns, force_key) {
            self.canvas_changed = false;
            self.last_submit_pts = pts_100ns;
            if force_key {
                self.last_forced_pts = pts_100ns;
            }
            self.submit_count += 1;
        }
    }

    fn submit_mirror(&mut self, pts_100ns: i64, force_key: bool) -> bool {
        if self.encoder.copies_input() {
            return self.encoder.try_submit(&self.mirror, pts_100ns, force_key);
        }
        let next_pool = ((self.pool_index + 1) % 4) as usize;
        let tex = &self.pool.as_ref().unwrap()[next_pool];
        {
            let _g = self.enc_dev.gate.lock().unwrap_or_else(|e| e.into_inner());
            if let (Ok(dst_res), Ok(src_res)) =
                (tex.cast::<ID3D11Resource>(), self.mirror.cast::<ID3D11Resource>())
            {
                // SAFETY: enc_dev.gate is held and dst_res and src_res are matching surf_w x surf_h NV12 textures on enc_dev.
                unsafe {
                    self.enc_dev.context.CopyResource(&dst_res, &src_res);
                }
            }
        }
        self.pool_index = next_pool as isize;
        self.encoder.try_submit(tex, pts_100ns, force_key)
    }

    // PRIVACY: the first picture of every encoder is the still empty mirror; the stream keeps it to black out older video later and never plays it.
    fn submit_black(&mut self, pts_100ns: i64) {
        self.watchdog.attempt(tick_count64());
        if !self.encoder.ready_for_input() {
            self.busy_count += 1;
            return;
        }
        self.stream.expect_black(pts_100ns);
        self.black_sent = self.submit_mirror(pts_100ns, true);
    }
}

impl Drop for ReplayPipeline {
    fn drop(&mut self) {
        self.encoder.dispose();
    }
}

fn find_cursor_slot(
    slots: &[Slot],
    cursor: CursorState,
) -> Option<(Arc<CursorShape>, CursorDrawParams)> {
    for slot in slots {
        let info = slot.source.info();
        let lx = cursor.x - info.left;
        let ly = cursor.y - info.top;
        if lx < 0 || ly < 0 || lx >= slot.source_width || ly >= slot.source_height {
            continue;
        }
        let shape = CursorProbe::shape(cursor.handle)?;
        let sx = slot.dest.width() as f64 / slot.source_width as f64;
        let sy = slot.dest.height() as f64 / slot.source_height as f64;
        return Some((
            shape,
            CursorDrawParams {
                cx: slot.dest.left as f64 + lx as f64 * sx,
                cy: slot.dest.top as f64 + ly as f64 * sy,
                sx,
                sy,
                clip: slot.dest,
            },
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::gpu_devices::{GpuDevices, OutputInfo};
    use crate::capture::output_capture::FrameFeed;
    use crate::replay::video_encoders::LatencyStats;
    use std::sync::Mutex;
    use std::time::Duration;
    use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

    const W: i32 = 640;
    const H: i32 = 480;
    const LEFT: i32 = -20_000;

    struct FakeEncoder {
        copies: bool,
        last: Arc<Mutex<Option<ID3D11Texture2D>>>,
        keys: Arc<Mutex<Vec<(i64, bool)>>>,
        latency: LatencyStats,
    }

    impl VideoEncoder for FakeEncoder {
        fn codec(&self) -> crate::replay::bitstream::VideoCodec {
            crate::replay::bitstream::VideoCodec::H264
        }
        fn api(&self) -> &str {
            "fake"
        }
        fn name(&self) -> &str {
            "fake"
        }
        fn width(&self) -> i32 {
            W
        }
        fn height(&self) -> i32 {
            H
        }
        fn surface_width(&self) -> i32 {
            W
        }
        fn surface_height(&self) -> i32 {
            H
        }
        fn copies_input(&self) -> bool {
            self.copies
        }
        fn ready_for_input(&self) -> bool {
            true
        }
        fn try_submit(&self, nv12: &ID3D11Texture2D, pts: i64, key: bool) -> bool {
            self.keys.lock().unwrap().push((pts, key));
            *self.last.lock().unwrap() = Some(nv12.clone());
            true
        }
        fn frames_in(&self) -> i64 {
            0
        }
        fn packets_out(&self) -> i64 {
            0
        }
        fn frames_dropped(&self) -> i64 {
            0
        }
        fn forced_keyframes(&self) -> i64 {
            0
        }
        fn error(&self) -> Option<String> {
            None
        }
        fn latency(&self) -> &LatencyStats {
            &self.latency
        }
        fn dispose(&self) {}
    }

    fn solid(dev: &GpuDevice, v: u8) -> ID3D11Texture2D {
        let px = vec![v; (W * H * 4) as usize];
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: px.as_ptr().cast(),
            SysMemPitch: (W * 4) as u32,
            SysMemSlicePitch: 0,
        };
        let desc = desc(DXGI_FORMAT_B8G8R8A8_UNORM, false);
        let mut t = None;
        let _g = dev.gate.lock().unwrap();
        // SAFETY: desc is valid and px outlives the call with W * H * 4 bytes.
        unsafe { dev.device.CreateTexture2D(&desc, Some(&init), Some(&mut t)) }.unwrap();
        t.unwrap()
    }

    fn desc(
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        staging: bool,
    ) -> D3D11_TEXTURE2D_DESC {
        D3D11_TEXTURE2D_DESC {
            Width: W as u32,
            Height: H as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: if staging { D3D11_USAGE_STAGING } else { D3D11_USAGE_DEFAULT },
            BindFlags: 0,
            CPUAccessFlags: if staging { D3D11_CPU_ACCESS_READ.0 as u32 } else { 0 },
            MiscFlags: 0,
        }
    }

    fn luma(dev: &GpuDevice, tex: &ID3D11Texture2D, x: usize, y: usize) -> u8 {
        let _g = dev.gate.lock().unwrap();
        let mut st = None;
        // SAFETY: the staging texture matches the NV12 surface and is unmapped before release.
        unsafe {
            dev.device
                .CreateTexture2D(&desc(DXGI_FORMAT_NV12, true), None, Some(&mut st))
                .unwrap();
            let st: ID3D11Resource = st.unwrap().cast().unwrap();
            dev.context.CopyResource(&st, &tex.cast::<ID3D11Resource>().unwrap());
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            dev.context.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
            let v = *m.pData.cast::<u8>().add(y * m.RowPitch as usize + x);
            dev.context.Unmap(&st, 0);
            v
        }
    }

    struct Rig {
        dev: Arc<GpuDevice>,
        feed: FrameFeed,
        pipe: ReplayPipeline,
        last: Arc<Mutex<Option<ID3D11Texture2D>>>,
        keys: Arc<Mutex<Vec<(i64, bool)>>>,
        pts: i64,
    }

    impl Rig {
        fn run(&mut self, masks: &[Rect]) -> u8 {
            for _ in 0..4 {
                self.pts += 10_000_000;
                self.pipe.tick(self.pts, masks, false);
                std::thread::sleep(Duration::from_millis(30));
            }
            let t = self.last.lock().unwrap().clone().unwrap();
            luma(&self.dev, &t, 300, 200)
        }
    }

    fn rig(gpu_path: bool) -> Option<Rig> {
        let devices = GpuDeviceCache::new();
        let (adapter, dev) = GpuDevices::adapters()
            .into_iter()
            .find_map(|a| devices.get(a.luid).ok().map(|d| (a, d)))?;
        let source = Arc::new(OutputCapture::new(
            OutputInfo {
                index: 0,
                device_name: r"\\.\DISPLAY1".to_string(),
                adapter_luid: dev.luid,
                vendor_id: dev.vendor_id,
                adapter_name: "gpu".to_string(),
                left: LEFT,
                top: 0,
                width: W,
                height: H,
                monitor: 0,
                refresh_hz: 60,
            },
            Arc::new(GpuDeviceCache::new()),
            Arc::new(|_| {}),
        ));
        let mut feed = FrameFeed::new(&source, &dev);
        feed.backend_up();
        let last = Arc::new(Mutex::new(None));
        let keys = Arc::new(Mutex::new(Vec::new()));
        let encoder = Box::new(FakeEncoder {
            copies: !gpu_path,
            last: last.clone(),
            keys: keys.clone(),
            latency: LatencyStats::new(),
        });
        let layout = CanvasLayout::compute(
            &[MonitorPlacement { index: 0, left: LEFT, top: 0, width: W, height: H }],
            Some("native"),
            100,
            4096,
            4096,
        )
        .unwrap();
        let mk = |format, usage, bind: i32, cpu: i32| {
            let d = D3D11_TEXTURE2D_DESC {
                Usage: usage,
                BindFlags: bind as u32,
                CPUAccessFlags: cpu as u32,
                ..desc(format, false)
            };
            let mut t = None;
            // SAFETY: d is a valid texture descriptor and t a valid out-pointer.
            unsafe { dev.device.CreateTexture2D(&d, None, Some(&mut t)) }.unwrap();
            t.unwrap()
        };
        let staging = || mk(DXGI_FORMAT_NV12, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0);
        let mirror = mk(
            DXGI_FORMAT_NV12,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 | D3D11_CPU_ACCESS_WRITE.0,
        );
        let pool = gpu_path.then(|| {
            std::array::from_fn(|_| {
                mk(
                    DXGI_FORMAT_NV12,
                    D3D11_USAGE_DEFAULT,
                    D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0,
                    0,
                )
            })
        });
        let scaler = VideoScaler::new(
            dev.clone(),
            VideoScalerParams {
                src_w: W,
                src_h: H,
                dst_w: W,
                dst_h: H,
                dst_format: DXGI_FORMAT_NV12,
                with_staging: false,
                rotation_degrees: 0,
            },
        )
        .ok()?;
        let slot = Slot {
            source: source.clone(),
            dest: Rect::new(0, 0, W, H),
            scaler,
            stagings: [staging(), staging()],
            generation: source.feed_generation(),
            source_width: W,
            source_height: H,
            pending: -1,
            pending_rect: Rect::default(),
            next_staging: 0,
            masks: Vec::new(),
            force_full: true,
        };
        let gpu = gpu_path.then(|| GpuComposite::new(dev.clone(), W, H).unwrap());
        let pipe = ReplayPipeline {
            spec: PipelineSpec {
                key: "canvas".to_string(),
                sources: vec![source],
                candidate: EncoderCandidate {
                    adapter,
                    codec: crate::replay::bitstream::VideoCodec::H264,
                    api: "fake".to_string(),
                },
                fps: 30,
                kbps: 1000,
                resolution: "native".to_string(),
                scale_percent: 100,
            },
            stream: Arc::new(
                VideoStream::new("canvas", 1 << 20, Duration::from_secs(5), false).unwrap(),
            ),
            encoder,
            layout,
            pacer: FramePacer::new(30, 10_000_000),
            enc_dev: dev.clone(),
            mirror,
            pool,
            gpu,
            slots: vec![slot],
            pool_index: -1,
            black_sent: false,
            canvas_changed: true,
            last_submit_pts: i64::MIN / 2,
            last_forced_pts: i64::MIN / 2,
            painter: CursorPainter::new(),
            cursor: CursorState::HIDDEN,
            needs_rebuild: false,
            masks_now: None,
            encoder_failure: None,
            watchdog: EncoderWatchdog::new(tick_count64(), i64::MAX / 4),
            synthetic_motion: AtomicBool::new(false),
            motion_ticks: AtomicI64::new(0),
            motion_ticks_at_warm: AtomicI64::new(0),
            motion_frame: 0,
            copy_ticks: 0,
            copy_count: 0,
            submit_count: 0,
            repeat_count: 0,
            busy_count: 0,
        };
        Some(Rig { dev, feed, pipe, last, keys, pts: 0 })
    }

    fn closed_window_stays_black(gpu_path: bool, restarted: bool) {
        let Some(mut r) = rig(gpu_path) else {
            eprintln!("no GPU with a video processor: skipped");
            return;
        };
        assert_eq!(gpu_path, r.pipe.gpu_compositing());
        let window = [Rect::new(LEFT + 200, 100, LEFT + 400, 300)];
        let white = solid(&r.dev, 255);
        r.feed.frame(&white);
        assert!(r.run(&[]) > 200, "control: without a mask the picture is visible");
        assert!(r.run(&window) < 30, "control: the mask blacks the window out");
        r.feed.backend_lost();
        if restarted {
            r.feed.backend_up();
        }
        let stale = r.run(&[]);
        assert!(
            stale < 30,
            "the window closed during the outage shows from the old picture: luma {stale}"
        );
        if !restarted {
            r.feed.backend_up();
        }
        let grey = solid(&r.dev, 128);
        r.feed.frame(&grey);
        let fresh = r.run(&[]);
        assert!((100..180).contains(&fresh), "the first new picture is shown: luma {fresh}");
    }

    #[test]
    fn the_first_picture_of_an_encoder_is_black() {
        let _why = br_testwhy::why!("D-15 (P4): the stream needs a black picture of every encoder to black out older video; the first one submitted is black at the time the stream was told, and the first real one after it is a key picture");
        for gpu_path in [true, false] {
            let Some(mut r) = rig(gpu_path) else {
                eprintln!("no GPU with a video processor: skipped");
                return;
            };
            // SAFETY: the mirror is a read-write staging texture of the rig and is unmapped before release.
            unsafe {
                let _g = r.dev.gate.lock().unwrap();
                let res: ID3D11Resource = r.pipe.mirror.cast().unwrap();
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                r.dev.context.Map(&res, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut m)).unwrap();
                CanvasBlit::clear(
                    Nv12Mut {
                        ptr: m.pData.cast::<u8>(),
                        pitch: m.RowPitch as usize,
                        plane_height: H as usize,
                    },
                    W as usize,
                );
                r.dev.context.Unmap(&res, 0);
            }
            let white = solid(&r.dev, 255);
            r.feed.frame(&white);
            r.pipe.tick(10_000_000, &[], false);
            let t = r.last.lock().unwrap().clone().unwrap();
            assert_eq!(16, luma(&r.dev, &t, 300, 200));
            r.pts = 10_000_000;
            assert!(r.run(&[]) > 200);
            let keys = r.keys.lock().unwrap().clone();
            assert_eq!((10_000_000, true), keys[0]);
            assert_eq!((20_000_000, true), keys[1]);
        }
    }

    #[test]
    fn gpu_canvas_keeps_a_mask_until_a_new_picture_arrives() {
        let _why = br_testwhy::why!("S21-A1: a hidden window closed while screen capture was down showed up in the replay from the old picture (GPU canvas); masks are only removed with a new picture");
        closed_window_stays_black(true, false);
        closed_window_stays_black(true, true);
    }

    #[test]
    fn cpu_canvas_keeps_a_mask_until_a_new_picture_arrives() {
        let _why = br_testwhy::why!("S21-A1: a hidden window closed while screen capture was down showed up in the replay from the old picture (CPU canvas); masks are only removed with a new picture");
        closed_window_stays_black(false, false);
        closed_window_stays_black(false, true);
    }

    #[test]
    fn a_picture_newer_than_the_masks_gets_the_masks_of_now() {
        let _why = br_testwhy::why!("D-15 C5: the replay read its masks before it took the picture, so a window that opened in between was in one frame without its mask; the masks are asked for again after the picture is copied");
        let Some(mut r) = rig(true) else {
            eprintln!("no GPU with a video processor: skipped");
            return;
        };
        let white = solid(&r.dev, 255);
        r.feed.frame(&white);
        assert!(r.run(&[]) > 200, "control: without a mask the picture is visible");
        r.pipe.masks_now = Some(Arc::new(|| vec![Rect::new(LEFT + 200, 100, LEFT + 400, 300)]));
        r.feed.frame(&white);
        let luma = r.run(&[]);
        assert!(luma < 30, "the new window shows: luma {luma}");
        r.pipe.masks_now = None;
        assert!(r.run(&[]) > 200, "the next tick draws the picture afresh");
    }
}
