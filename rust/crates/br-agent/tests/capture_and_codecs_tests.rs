// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Stage A5 tests: dHash, ChangeMap, CapturePolicy, DedupFilter, OutputRotation, GpuDeviceCache,
//! DuplicationBackoff, EncodeGovernor, ImageCodec, MonitorSelection, ChangeGate,
//! Thumbnailer / ByteLruCache, and Sweep3K.

mod common;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use br_agent::capture::{
    CapturePolicy, ChangeGate, ChangeMap, ChangeResult, DHash, DedupFilter, DesktopCells,
    EncodeGovernor, EncodeLevel, GpuDeviceCache, GpuDevices, ImageCodec, KeepReason,
    KeyframeEncoder, KeyframeRequest, MonitorPin, MonitorSelection, OutputCapture, OutputInfo,
    OutputRotation, VideoScaler, VideoScalerError, VideoScalerParams,
};
use br_agent::native::Rect;
use br_agent::privacy::{PixelBox, RedactionMasks};
use br_agent::thumbs::{AgentThumbnailer, ByteLruCache, KeyframeBlobStore};
use br_agent::util::RetryBackoff;
use br_contracts::{NewScreenCapture, Settings, ThumbData};
use br_core::{CancelToken, Thumbnailer};
use chrono::Utc;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_ROTATE90,
    DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_MODE_ROTATION_UNSPECIFIED,
    DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

use common::{
    FakeStore, TempDir, mean_abs_diff, screen_flat, screen_gradient, screen_rect, screen_text,
    screen_ui,
};

fn dhash_gradient(w: i32, h: i32, left_to_right: bool, noise_seed: u64) -> Vec<u8> {
    let mut px = vec![0u8; (w as usize) * (h as usize) * 4];
    let mut state = noise_seed.wrapping_add(1);
    for y in 0..h {
        for x in 0..w {
            let mut v = if left_to_right {
                x * 255 / (w - 1)
            } else {
                255 - x * 255 / (w - 1)
            };
            if noise_seed != 0 {
                state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let delta = ((state >> 32) % 7) as i32 - 3;
                v = (v + delta).clamp(0, 255);
            }
            let i = ((y * w + x) as usize) * 4;
            px[i] = v as u8;
            px[i + 1] = v as u8;
            px[i + 2] = v as u8;
            px[i + 3] = 255;
        }
    }
    px
}

#[test]
fn small_noise_stays_within_threshold_and_inverse_is_far() {
    let _why = br_testwhy::why!("documented: 64-bit dHash dedup keeps small visual noise within Hamming distance < 6 while inverted images score 64 (agents.md 3.2)");
    let a = dhash_gradient(320, 200, true, 0);
    let noisy = dhash_gradient(320, 200, true, 7);
    let inverse = dhash_gradient(320, 200, false, 0);
    let ha = DHash::compute(&a, 320, 200, 1280).unwrap();
    assert_eq!(ha, DHash::compute(&a, 320, 200, 1280).unwrap());
    let hn = DHash::compute(&noisy, 320, 200, 1280).unwrap();
    let hi = DHash::compute(&inverse, 320, 200, 1280).unwrap();
    assert!(DHash::distance(ha, hn) < 6);
    assert_eq!(64, DHash::distance(ha, hi));
}

#[test]
fn respects_stride_padding() {
    let _why = br_testwhy::why!("documented: DHash::compute must honor row stride padding on DXGI staging textures so padded rows do not corrupt dedup hashes (agents.md 3.2)");
    let a = dhash_gradient(100, 80, true, 0);
    let stride = 100 * 4 + 64;
    let mut padded = vec![0u8; (stride as usize) * 80];
    for y in 0..80 {
        padded[y * (stride as usize)..y * (stride as usize) + 400]
            .copy_from_slice(&a[y * 400..(y + 1) * 400]);
    }
    assert_eq!(
        DHash::compute(&a, 100, 80, 400).unwrap(),
        DHash::compute(&padded, 100, 80, stride).unwrap()
    );
}

#[test]
fn degrees_from_dxgi() {
    let _why = br_testwhy::why!("590519d: rotated monitors produced sideways keyframes and misplaced masks; DXGI_MODE_ROTATION must map to exact 0/90/180/270 degrees");
    assert_eq!(0, OutputRotation::degrees(DXGI_MODE_ROTATION_UNSPECIFIED));
    assert_eq!(0, OutputRotation::degrees(DXGI_MODE_ROTATION_IDENTITY));
    assert_eq!(90, OutputRotation::degrees(DXGI_MODE_ROTATION_ROTATE90));
    assert_eq!(180, OutputRotation::degrees(DXGI_MODE_ROTATION_ROTATE180));
    assert_eq!(270, OutputRotation::degrees(DXGI_MODE_ROTATION_ROTATE270));
}

#[test]
fn sizes_swap_for_quarter_turns() {
    let _why = br_testwhy::why!("590519d: portrait monitors produced sideways keyframes; 90 and 270 degree rotations must swap desktop width and height");
    assert_eq!((1080, 1920), OutputRotation::desktop_size(1920, 1080, 90));
    assert_eq!((1080, 1920), OutputRotation::desktop_size(1920, 1080, 270));
    assert_eq!((1920, 1080), OutputRotation::desktop_size(1920, 1080, 180));
    assert_eq!((1920, 1080), OutputRotation::texture_size(1080, 1920, 90));
    assert_eq!(
        (1920, 1080),
        OutputRotation::texture_size_for(1920, 1080, 1080, 1920, 90)
    );
    assert_eq!(
        (1920, 1080),
        OutputRotation::texture_size_for(1080, 1920, 1080, 1920, 90)
    );
    assert_eq!(
        (2560, 1440),
        OutputRotation::texture_size_for(2560, 1440, 2560, 1440, 0)
    );
}

#[test]
fn quarter_turn_corners_match_the_duplication_sample() {
    let _why = br_testwhy::why!("590519d: rotated monitor coordinates were misplaced; DXGI texture corners must map to exact desktop corners for 90, 180, and 270 degrees");
    let (w, h) = (1920, 1080);
    assert_eq!((h - 1, 0), OutputRotation::texture_pixel_to_desktop(0, 0, w, h, 90));
    assert_eq!(
        (h - 1, w - 1),
        OutputRotation::texture_pixel_to_desktop(w - 1, 0, w, h, 90)
    );
    assert_eq!(
        (0, 0),
        OutputRotation::texture_pixel_to_desktop(0, h - 1, w, h, 90)
    );
    assert_eq!(
        (0, w - 1),
        OutputRotation::texture_pixel_to_desktop(0, 0, w, h, 270)
    );
    assert_eq!(
        (w - 1, h - 1),
        OutputRotation::texture_pixel_to_desktop(0, 0, w, h, 180)
    );
}

#[test]
fn rect_mapping_agrees_with_pixels_and_inverts() {
    let _why = br_testwhy::why!("590519d: rotated monitor redaction boxes drifted from pixels; rect mapping must match pixel mapping and invert cleanly across all rotations");
    let (w, h) = (7, 4);
    for deg in [0, 90, 180, 270] {
        let (dw, dh) = OutputRotation::desktop_size(w, h, deg);
        for y in 0..h {
            for x in 0..w {
                let (px, py) = OutputRotation::texture_pixel_to_desktop(x, y, w, h, deg);
                assert!((0..dw).contains(&px));
                assert!((0..dh).contains(&py));
                let d = OutputRotation::texture_to_desktop(
                    Rect::new(x, y, x + 1, y + 1),
                    w,
                    h,
                    deg,
                );
                assert_eq!(Rect::new(px, py, px + 1, py + 1), d);
                assert_eq!(
                    Rect::new(x, y, x + 1, y + 1),
                    OutputRotation::desktop_to_texture(d, w, h, deg)
                );
            }
        }
        let r = Rect::new(1, 0, 6, 3);
        let m = OutputRotation::texture_to_desktop(r, w, h, deg);
        assert_eq!(r.width() * r.height(), m.width() * m.height());
        assert!(m.left >= 0 && m.top >= 0 && m.right <= dw && m.bottom <= dh);
        assert_eq!(r, OutputRotation::desktop_to_texture(m, w, h, deg));
        assert_eq!(
            Rect::new(0, 0, dw, dh),
            OutputRotation::texture_to_desktop(Rect::new(0, 0, w, h), w, h, deg)
        );
    }
}

#[test]
fn portrait_output_masks_map_to_the_upright_keyframe_and_back() {
    let _why = br_testwhy::why!("PRIVACY / 590519d: portrait monitor masks missed password fields; RedactionMasks must map portrait desktop rects to upright keyframes and back");
    let monitor = Rect::new(1920, -420, 1920 + 1080, -420 + 1920);
    let (kf_w, kf_h) = (540, 960);
    let field = Rect::new(1920 + 108, -420 + 192, 1920 + 108 + 216, -420 + 192 + 96);
    let boxes = RedactionMasks::to_keyframe(&[field], monitor, kf_w, kf_h);
    assert_eq!(1, boxes.len());
    assert_eq!(PixelBox::new(54, 96, 108, 48), boxes[0]);
    let back = RedactionMasks::to_desktop(&boxes, kf_w, kf_h, monitor);
    assert_eq!(vec![field], back);
    let wrong = RedactionMasks::to_keyframe(
        &[field],
        Rect::new(1920, -420, 1920 + 1920, -420 + 1080),
        kf_w,
        kf_h,
    );
    assert_eq!(1, wrong.len());
    assert_ne!(boxes[0], wrong[0]);
}

#[test]
fn video_processor_rotation_matches_the_mapping() {
    let _why = br_testwhy::why!("590519d: GPU VideoScaler rotation must agree with OutputRotation coordinate mapping so rotated keyframes align with redaction masks");
    let Some(adapter) = GpuDevices::adapters().into_iter().find(|a| !a.software) else {
        return;
    };
    let Ok(dev) = GpuDevices::create_device(adapter.luid) else {
        return;
    };
    let (w, h) = (64i32, 32i32);
    let mut px = vec![0u32; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            px[(y * w + x) as usize] = match (x < w / 2, y < h / 2) {
                (true, true) => 0xFFFF_0000,
                (false, true) => 0xFF00_FF00,
                (true, false) => 0xFF00_00FF,
                _ => 0xFFFF_FFFF,
            };
        }
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w as u32,
        Height: h as u32,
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
    let mut src = None;
    // SAFETY: `dev.device` is a live D3D11 device, `desc` is a valid texture descriptor, and `src` is a valid out-pointer.
    unsafe { dev.device.CreateTexture2D(&desc, None, Some(&mut src)) }.unwrap();
    let src = src.unwrap();
    let src_res: ID3D11Resource = src.cast().unwrap();
    // SAFETY: `px` owns `w * h` u32 BGRA pixels matching `src_res` dimensions and row pitch `w * 4`.
    unsafe {
        dev.context
            .UpdateSubresource(&src_res, 0, None, px.as_ptr().cast(), (w * 4) as u32, 0);
    }

    for deg in [90, 180, 270] {
        let (dw, dh) = OutputRotation::desktop_size(w, h, deg);
        let mut scaler = match VideoScaler::new(
            dev.clone(),
            VideoScalerParams {
                src_w: w,
                src_h: h,
                dst_w: dw,
                dst_h: dh,
                dst_format: DXGI_FORMAT_B8G8R8A8_UNORM,
                with_staging: true,
                rotation_degrees: deg,
            },
        ) {
            Ok(s) => s,
            Err(VideoScalerError::RotationUnsupported) => return,
            Err(e) => panic!("VideoScaler failed: {e}"),
        };
        scaler.run(&src, true).unwrap();
        let st_res: ID3D11Resource = scaler.staging.as_ref().unwrap().cast().unwrap();
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `st_res` is a CPU-readable staging texture on `dev` and `m` is a valid stack out-pointer.
        unsafe { dev.context.Map(&st_res, 0, D3D11_MAP_READ, 0, Some(&mut m)) }.unwrap();
        for (tx, ty) in [
            (w / 4, h / 4),
            (3 * w / 4, h / 4),
            (w / 4, 3 * h / 4),
            (3 * w / 4, 3 * h / 4),
        ] {
            let (dx, dy) = OutputRotation::texture_pixel_to_desktop(tx, ty, w, h, deg);
            // SAFETY: `m.pData` is mapped for `dh` rows of `m.RowPitch >= dw * 4` bytes and `(dx, dy)` lies inside `(dw, dh)`.
            let got = unsafe {
                *(m.pData
                    .cast::<u8>()
                    .add((dy as usize) * (m.RowPitch as usize) + (dx as usize) * 4)
                    .cast::<u32>())
            };
            let want = px[(ty * w + tx) as usize];
            for shift in [0, 8, 16] {
                let diff = (((got >> shift) & 0xFF) as i32 - ((want >> shift) & 0xFF) as i32).abs();
                assert!(diff <= 24, "deg={deg} diff={diff}");
            }
        }
        // SAFETY: matches the preceding successful `Map(&st_res, 0, ...)` call.
        unsafe { dev.context.Unmap(&st_res, 0) };
    }
}

#[test]
fn device_disposed_by_another_output_is_reported_gone_without_throwing() {
    let _why = br_testwhy::why!("590519d: agent crashed on GPU loss with 2 monitors on 1 GPU; invalidate_if_removed and is_current must report a disposed device without panicking");
    let Some(adapter) = GpuDevices::adapters().into_iter().find(|a| !a.software) else {
        return;
    };
    let cache = GpuDeviceCache::new();
    let Ok(shared) = cache.get(adapter.luid) else {
        return;
    };
    assert!(cache.is_current(&shared));
    assert!(!cache.invalidate_if_removed(&shared));
    cache.invalidate(adapter.luid);
    assert!(shared.is_disposed());
    assert!(!cache.is_current(&shared));
    assert!(cache.invalidate_if_removed(&shared));
    shared.mark_disposed();
    let fresh = cache.get(adapter.luid).unwrap();
    assert!(!Arc::ptr_eq(&shared, &fresh));
    assert!(cache.is_current(&fresh));
}

const T3_START: i64 = 10_000;

fn t3_ups(minutes: i64, lost_after_ms: i64, frames_before_loss: i64, backoff: bool) -> Vec<i64> {
    let barren = RetryBackoff::new(1000, OutputCapture::BARREN_MAX_MS);
    let mut now = T3_START;
    let mut last_try = 0i64;
    let mut ups = Vec::new();
    while now < T3_START + minutes * 60_000 {
        if OutputCapture::retry_due(now, last_try, if backoff { barren.next_at() } else { i64::MIN })
        {
            last_try = now;
            ups.push(now);
            now += lost_after_ms;
            if OutputCapture::barren(frames_before_loss, lost_after_ms) {
                barren.failed(now);
            } else {
                barren.succeeded();
            }
        } else {
            now += 500;
        }
    }
    ups
}

#[test]
fn lost_before_the_first_frame_is_barren_a_static_desktop_is_not() {
    let _why = br_testwhy::why!("586538b: vGPU duplication lost before 1st frame looped ~58/min; losing dup in < 5 s with 0 frames must count as barren while a static desktop does not");
    assert!(OutputCapture::barren(0, 5));
    assert!(OutputCapture::barren(0, 255));
    assert!(!OutputCapture::barren(1, 5));
    assert!(!OutputCapture::barren(0, OutputCapture::BARREN_MS));
    assert!(!OutputCapture::barren(1200, 3_600_000));
}

#[test]
fn retry_waits_one_second_after_the_last_try_and_for_the_backoff() {
    let _why = br_testwhy::why!("586538b: duplication retry must wait at least 1 s after the last attempt and honor barren backoff");
    assert!(!OutputCapture::retry_due(T3_START + 999, T3_START, i64::MIN));
    assert!(OutputCapture::retry_due(T3_START + 1000, T3_START, i64::MIN));
    assert!(!OutputCapture::retry_due(
        T3_START + 1000,
        T3_START,
        T3_START + 4000
    ));
    assert!(OutputCapture::retry_due(
        T3_START + 4000,
        T3_START,
        T3_START + 4000
    ));
}

#[test]
fn barren_duplications_back_off_to_the_cap() {
    let _why = br_testwhy::why!("586538b: barren duplications spammed ~58/min on vGPU; backoff must grow monotonically up to the 15 s cap");
    let old = t3_ups(1, 5, 0, false);
    assert!((55..=61).contains(&old.len()));

    let ups = t3_ups(3, 5, 0, true);
    let first_min = ups.iter().filter(|&&t| t < T3_START + 60_000).count();
    assert!((6..=9).contains(&first_min));
    let gaps: Vec<i64> = ups.windows(2).map(|w| w[1] - w[0]).collect();
    for pair in gaps.windows(2) {
        assert!(pair[1] >= pair[0], "gap shrank: {} -> {}", pair[0], pair[1]);
    }
    for &g in gaps.iter().skip(5) {
        assert!((OutputCapture::BARREN_MAX_MS..=OutputCapture::BARREN_MAX_MS + 500).contains(&g));
    }
}

#[test]
fn a_duplication_that_delivered_frames_is_retried_after_one_second() {
    let _why = br_testwhy::why!("586538b: a duplication session that delivered real frames before loss must retry after 1 s without triggering barren backoff");
    let ups = t3_ups(1, 300, 10, true);
    let gaps: Vec<i64> = ups.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(!gaps.is_empty());
    for g in gaps {
        assert!((1000..=1500).contains(&g));
    }
}

#[test]
fn a_frame_resets_the_backoff() {
    let _why = br_testwhy::why!("586538b: barren backoff doubles 1, 2, 4, 8, 15 s and resets immediately once a duplication delivers frames");
    let barren = RetryBackoff::new(1000, OutputCapture::BARREN_MAX_MS);
    let mut now = T3_START;
    let mut delays = Vec::new();
    for _ in 0..6 {
        now += 5;
        if OutputCapture::barren(0, 5) {
            delays.push(barren.failed(now));
        }
        now = barren.next_at();
    }
    assert_eq!(
        vec![
            1000,
            2000,
            4000,
            8000,
            OutputCapture::BARREN_MAX_MS,
            OutputCapture::BARREN_MAX_MS
        ],
        delays
    );
    now += 20_000;
    if OutputCapture::barren(500, 20_000) {
        barren.failed(now);
    } else {
        barren.succeeded();
    }
    assert!(OutputCapture::retry_due(
        now + 1000,
        now - 20_000,
        barren.next_at()
    ));
}

struct GovItem {
    id: i32,
    disposes: Arc<AtomicUsize>,
}

impl GovItem {
    fn new(id: i32) -> (Self, Arc<AtomicUsize>) {
        let d = Arc::new(AtomicUsize::new(0));
        (Self { id, disposes: d.clone() }, d)
    }
}

impl Drop for GovItem {
    fn drop(&mut self) {
        self.disposes.fetch_add(1, Ordering::AcqRel);
    }
}

type EncodeRecord = (i64, EncodeLevel, f64, i32);

type TestEncodeFn<T> = Box<dyn FnMut(&mut T, EncodeLevel) -> f64 + Send>;

struct TestGov<T> {
    gov: EncodeGovernor<T>,
    enc: TestEncodeFn<T>,
}

impl<T> TestGov<T> {
    fn new(
        clock_ms: impl FnMut() -> i64 + Send + 'static,
        logical_processors: usize,
        encode: impl FnMut(&mut T, EncodeLevel) -> f64 + Send + 'static,
        on_drop: impl FnMut(&mut T, &str) + Send + 'static,
        initial_estimate_ms: [f64; 4],
    ) -> Self {
        Self {
            gov: EncodeGovernor::new(clock_ms, logical_processors, on_drop, initial_estimate_ms),
            enc: Box::new(encode),
        }
    }

    fn offer(&mut self, item: T) {
        let ticket = self.gov.enqueue(item);
        self.pump();
        self.gov.note_if_deferred(ticket);
    }

    fn pump(&mut self) {
        while let Some((mut item, level)) = self.gov.next_job() {
            let ms = (self.enc)(&mut item, level);
            drop(item);
            self.gov.finish(level, ms);
        }
    }
}

impl<T> std::ops::Deref for TestGov<T> {
    type Target = EncodeGovernor<T>;
    fn deref(&self) -> &EncodeGovernor<T> {
        &self.gov
    }
}

impl<T> std::ops::DerefMut for TestGov<T> {
    fn deref_mut(&mut self) -> &mut EncodeGovernor<T> {
        &mut self.gov
    }
}

struct GovHarness {
    clock: Arc<Mutex<i64>>,
    encodes: Arc<Mutex<Vec<EncodeRecord>>>,
    gov: TestGov<GovItem>,
}

impl GovHarness {
    fn new(costs: [f64; 4], initial: Option<[f64; 4]>, procs: usize) -> Self {
        let clock = Arc::new(Mutex::new(0i64));
        let encodes = Arc::new(Mutex::new(Vec::new()));
        let c1 = clock.clone();
        let c2 = clock.clone();
        let e1 = encodes.clone();
        let gov = TestGov::new(
            move || *c1.lock().unwrap(),
            procs,
            move |item: &mut GovItem, level| {
                let cost = costs[level.index()];
                let now = *c2.lock().unwrap();
                e1.lock().unwrap().push((now, level, cost, item.id));
                cost
            },
            |_item: &mut GovItem, _reason| {},
            initial.unwrap_or(costs),
        );
        Self {
            clock,
            encodes,
            gov,
        }
    }

    fn set_now(&self, t: i64) {
        *self.clock.lock().unwrap() = t;
    }

    fn now(&self) -> i64 {
        *self.clock.lock().unwrap()
    }
}

fn assert_within_budget(encodes: &[EncodeRecord], limit10: f64, limit60: f64) {
    for &(x, _, _, _) in encodes {
        let sum10: f64 = encodes
            .iter()
            .filter(|e| e.0 > x - 10_000 && e.0 <= x)
            .map(|e| e.2)
            .sum();
        let sum60: f64 = encodes
            .iter()
            .filter(|e| e.0 > x - 60_000 && e.0 <= x)
            .map(|e| e.2)
            .sum();
        assert!(sum10 <= limit10 + 1e-6, "10s budget exceeded at t={x}: {sum10} > {limit10}");
        assert!(sum60 <= limit60 + 1e-6, "60s budget exceeded at t={x}: {sum60} > {limit60}");
    }
}

#[test]
fn limits_calculate_correctly_from_processor_count() {
    let _why = br_testwhy::why!("documented: Normal EncodeGovernor CPU caps are 1.5% over 10 s and 1.0% over 60 s scaled by logical processor count (2e72289, agents.md 3.2)");
    let gov20 = TestGov::<GovItem>::new(|| 0, 20, |_, _| 0.0, |_, _| {}, [10.0; 4]);
    assert_eq!(3000.0, gov20.limit10_ms());
    assert_eq!(12000.0, gov20.limit60_ms());

    let gov8 = TestGov::<GovItem>::new(|| 0, 8, |_, _| 0.0, |_, _| {}, [10.0; 4]);
    assert_eq!(1200.0, gov8.limit10_ms());
    assert_eq!(4800.0, gov8.limit60_ms());
}

#[test]
fn light_load_stays_at_normal() {
    let _why = br_testwhy::why!("documented: under light keyframe load, EncodeGovernor stays at EncodeLevel::Normal with zero drops within CPU budget (agents.md 3.2)");
    let mut h = GovHarness::new([100.0, 60.0, 30.0, 20.0], None, 20);
    let mut offered = 0;
    let mut t = 2000;
    while t <= 600_000 {
        h.set_now(t);
        offered += 1;
        h.gov.offer(GovItem::new(offered).0);
        t += 2000;
    }
    let enc = h.encodes.lock().unwrap().clone();
    assert_eq!(300, enc.len());
    assert!(enc.iter().all(|e| e.1 == EncodeLevel::Normal));
    assert_eq!(0, h.gov.deferred);
    assert_eq!(0, h.gov.dropped);
    assert_eq!(0, h.gov.waiting());
    assert_within_budget(&enc, 3000.0, 12000.0);
}

#[test]
fn heavy_load_steps_down_and_holds_the_budget() {
    let _why = br_testwhy::why!("documented: under heavy load, EncodeGovernor steps down Normal -> Fast -> Reduced while holding < 1%/60 s and <= 1.5%/10 s CPU budget (agents.md 3.2)");
    let mut h = GovHarness::new([300.0, 150.0, 60.0, 30.0], None, 20);
    let mut offered = 0u64;
    let mut t = 2000;
    while t <= 600_000 {
        h.set_now(t);
        for _ in 0..3 {
            offered += 1;
            h.gov.offer(GovItem::new(offered as i32).0);
        }
        if t % 30_000 == 0 {
            for _ in 0..6 {
                offered += 1;
                h.gov.offer(GovItem::new(offered as i32).0);
            }
        }
        h.gov.pump();
        t += 2000;
    }
    let enc = h.encodes.lock().unwrap().clone();
    assert_within_budget(&enc, 3000.0, 12000.0);
    assert!(h.gov.downgraded > 0);
    assert!(enc.iter().any(|e| e.1 == EncodeLevel::Fast));
    assert!(enc.iter().any(|e| e.1 == EncodeLevel::Reduced));
    assert_eq!(offered, h.gov.encoded + h.gov.dropped + h.gov.waiting() as u64);
    let total_cost: f64 = enc.iter().map(|e| e.2).sum();
    assert!(total_cost / (600_000.0 * 20.0) < 0.01);
}

#[test]
fn newest_is_never_dropped() {
    let _why = br_testwhy::why!("documented: when EncodeGovernor drops queued frames under overload, it drops oldest frames first and never drops the newest frame (agents.md 3.2)");
    let clock = Arc::new(Mutex::new(0i64));
    let last_offered = Arc::new(Mutex::new(0i32));
    let violations = Arc::new(Mutex::new(Vec::<(i32, i32)>::new()));
    let drops = Arc::new(Mutex::new(0usize));
    let costs = [800.0, 600.0, 500.0, 400.0];
    let c1 = clock.clone();
    let lo1 = last_offered.clone();
    let v1 = violations.clone();
    let d1 = drops.clone();
    let mut gov = TestGov::new(
        move || *c1.lock().unwrap(),
        20,
        move |_: &mut GovItem, level| costs[level.index()],
        move |item: &mut GovItem, _| {
            let lo = *lo1.lock().unwrap();
            if item.id == lo {
                v1.lock().unwrap().push((item.id, lo));
            }
            *d1.lock().unwrap() += 1;
        },
        costs,
    );

    let mut offered = 0i32;
    let mut t = 2000;
    while t <= 600_000 {
        *clock.lock().unwrap() = t;
        for _ in 0..3 {
            offered += 1;
            *last_offered.lock().unwrap() = offered;
            gov.offer(GovItem::new(offered).0);
        }
        if t % 30_000 == 0 {
            for _ in 0..6 {
                offered += 1;
                *last_offered.lock().unwrap() = offered;
                gov.offer(GovItem::new(offered).0);
            }
        }
        gov.pump();
        t += 2000;
    }
    assert!(*drops.lock().unwrap() > 0);
    assert!(violations.lock().unwrap().is_empty());
}

#[test]
fn burst_then_catch_up() {
    let _why = br_testwhy::why!("documented: EncodeGovernor caps burst work at 80% of 10 s limit, defers excess, and drains waiting frames within budget (agents.md 3.2)");
    let mut h = GovHarness::new([200.0, 100.0, 50.0, 25.0], None, 20);
    h.set_now(0);
    for i in 1..=40 {
        h.gov.offer(GovItem::new(i).0);
    }
    let enc0 = h.encodes.lock().unwrap().clone();
    assert!(enc0.iter().any(|e| e.1 == EncodeLevel::Reduced));
    let sum_at_0: f64 = enc0.iter().filter(|e| e.0 == 0).map(|e| e.2).sum();
    assert!(sum_at_0 <= 0.8 * h.gov.limit10_ms());
    assert!(h.gov.waiting() > 0 || h.gov.webp_fallbacks > 0 || h.gov.dropped > 0);

    let mut t = 1000;
    while t <= 120_000 {
        h.set_now(t);
        h.gov.pump();
        t += 1000;
    }
    assert_eq!(0, h.gov.waiting());
    let enc = h.encodes.lock().unwrap().clone();
    assert_within_budget(&enc, 3000.0, 12000.0);
    assert_eq!(40, h.gov.encoded + h.gov.dropped);
}

#[test]
fn stale_frames_go_to_webp() {
    let _why = br_testwhy::why!("documented: queued keyframes waiting longer than MAX_WAIT_MS (30 s) fall back to WebP encode (agents.md 3.2)");
    let mut h = GovHarness::new([5000.0, 5000.0, 5000.0, 10.0], None, 20);
    h.set_now(0);
    h.gov.offer(GovItem::new(1).0);
    assert_eq!(1, h.gov.waiting());
    assert_eq!(0, h.gov.encoded);

    h.set_now(EncodeGovernor::<GovItem>::MAX_WAIT_MS + 1000);
    h.gov.pump();
    assert_eq!(0, h.gov.waiting());
    assert_eq!(1, h.gov.encoded);
    assert_eq!(1, h.gov.webp_fallbacks);
    let enc = h.encodes.lock().unwrap().clone();
    assert_eq!(1, enc.len());
    assert_eq!(EncodeLevel::WebP, enc[0].1);
}

#[test]
fn estimates_follow_measured_costs() {
    let _why = br_testwhy::why!("documented: EncodeGovernor adapts per-level cost estimates toward measured encode times so CPU budgets match real hardware (agents.md 3.2)");
    let mut h = GovHarness::new([100.0; 4], Some([1000.0; 4]), 20);
    h.set_now(0);
    for i in 1..=10 {
        h.set_now(h.now() + 15_000);
        h.gov.offer(GovItem::new(i).0);
    }
    assert_eq!(10, h.gov.encoded);
    assert!(h.gov.estimate(EncodeLevel::Normal) < 200.0);
}

#[test]
fn every_item_is_disposed_exactly_once() {
    let _why = br_testwhy::why!("PRIVACY: every pixel grab offered to EncodeGovernor must be dropped exactly once across encode, drop, and clear so raw buffers cannot leak (agents.md 3.2)");
    let mut h = GovHarness::new([300.0, 150.0, 60.0, 30.0], None, 20);
    let mut counters = Vec::new();
    let mut id = 0;
    let mut t = 2000;
    while t <= 600_000 {
        h.set_now(t);
        for _ in 0..3 {
            id += 1;
            let (item, d) = GovItem::new(id);
            counters.push(d);
            h.gov.offer(item);
        }
        if t % 30_000 == 0 {
            for _ in 0..6 {
                id += 1;
                let (item, d) = GovItem::new(id);
                counters.push(d);
                h.gov.offer(item);
            }
        }
        h.gov.pump();
        t += 2000;
    }
    h.gov.clear();
    assert!(!counters.is_empty());
    assert!(counters.iter().all(|c| c.load(Ordering::Acquire) == 1));
}

#[test]
fn identical_frames_score_zero_and_size_change_is_first() {
    let _why = br_testwhy::why!("documented: ChangeMap scores identical frames as 0.0 and marks size changes non-comparable so smart capture treats them as First (agents.md 3.2)");
    let (w, h) = (1280, 720);
    let mut a = screen_flat(w, h, 240);
    screen_text(&mut a, w, 64, 64, 600, 300, 1);
    let ma = ChangeMap::compute(&a, w, h, w * 4).unwrap();
    let r = ChangeMap::compare(Some(&ma), &ma);
    assert!(r.comparable);
    assert_eq!(0.0, r.score);
    assert_eq!(ChangeResult::FIRST, ChangeMap::compare(None, &ma));
    let small = screen_flat(640, 360, 240);
    let ms = ChangeMap::compute(&small, 640, 360, 640 * 4).unwrap();
    assert!(!ChangeMap::compare(Some(&ms), &ma).comparable);
}

#[test]
fn a_moving_wallpaper_is_no_change_and_a_window_over_it_is() {
    let _why = br_testwhy::why!("verified behavior (D-116): with a moving wallpaper every look counted as a change, up to 1,800 pictures per hour; movement of the bare desktop must not count, every change of a window must");
    let (w, h) = (1280, 720);
    let bounds = Rect::new(0, 0, 2560, 1440);
    let window = Rect::new(403, 205, 1610, 1003);
    let look = |seed: u64, open: bool, typed: bool| {
        let mut a = dhash_gradient(w, h, seed % 2 == 0, seed);
        screen_text(&mut a, w, 0, 0, w, h, seed);
        if open {
            screen_rect(&mut a, w, 202, 103, 603, 398, (240, 240, 240));
        }
        if typed {
            screen_text(&mut a, w, 260, 200, 320, 96, 3);
        }
        let windows: &[Rect] = if open { &[window] } else { &[] };
        let desktop = DesktopCells::new(w, h, bounds, windows);
        let hash = DHash::compute_without(&a, w, h, w * 4, desktop.as_ref()).unwrap();
        let all = ChangeMap::compute(&a, w, h, w * 4).unwrap();
        (all.clone().with_desktop(desktop), hash, all)
    };
    let (first, hash, all) = look(1, true, false);
    let (moved, moved_hash, moved_all) = look(2, true, false);
    assert!(ChangeMap::compare(Some(&all), &moved_all).score >= 15.0);
    assert_eq!(0.0, ChangeMap::compare(Some(&first), &moved).score);
    assert_eq!(hash, moved_hash);
    assert!(ChangeMap::compare(Some(&first), &look(3, true, true).0).score >= 15.0);
    assert!(ChangeMap::compare(Some(&first), &look(4, false, false).0).score >= 15.0);
    assert!(ChangeMap::compare(Some(&look(5, false, false).0), &first).score >= 15.0);
}

#[test]
fn movement_of_the_bare_desktop_alone_takes_no_picture() {
    let _why = br_testwhy::why!("verified behavior (D-116): a moving wallpaper must not start a picture, but a window that changes, opens or closes must, also when the desktop is not found");
    let bounds = Rect::new(0, 0, 1920, 1080);
    let window = Rect::new(400, 200, 1200, 800);
    let desktop = |windows: &[Rect]| DesktopCells::new(1920, 1080, bounds, windows);
    let mut g = ChangeGate::new();
    g.set_desktop(desktop(&[window]));
    g.reset();
    let wallpaper = [Rect::new(0, 0, 1920, 200), Rect::new(1200, 200, 1920, 1080)];
    for _ in 0..100 {
        g.frame_rects(Some(&wallpaper), 60.0);
    }
    g.set_desktop(desktop(&[window]));
    assert!(!g.changed(0.5));
    g.frame_rects(Some(&[Rect::new(500, 300, 700, 400)]), 1.0);
    assert!(g.changed(0.5));
    g.reset();
    g.set_desktop(desktop(&[window, Rect::new(1300, 300, 1500, 500)]));
    assert!(g.changed(0.5));
    g.reset();
    g.set_desktop(None);
    assert!(g.changed(0.5));
    g.reset();
    g.frame_rects(Some(&wallpaper), 60.0);
    assert!(g.changed(0.5));
}

#[test]
fn flat_area_change_scores_its_share_of_the_screen() {
    let _why = br_testwhy::why!("documented: smart capture ChangeMap scores non-text tile changes at 1x their screen area percentage (agents.md 3.2)");
    let (w, h) = (1280, 720);
    let a = screen_flat(w, h, 240);
    let mut b = a.clone();
    screen_rect(&mut b, w, 0, 0, 640, 288, (30, 90, 200));
    let ma = ChangeMap::compute(&a, w, h, w * 4).unwrap();
    let mb = ChangeMap::compute(&b, w, h, w * 4).unwrap();
    let r = ChangeMap::compare(Some(&ma), &mb);
    assert!((19.5..=20.5).contains(&r.changed_percent));
    assert_eq!(0.0, r.text_percent);
    assert!((19.5..=20.5).contains(&r.score));
}

#[test]
fn text_like_change_counts_five_times() {
    let _why = br_testwhy::why!("documented: smart capture ChangeMap weights text-like tile changes 5x so small text edits are captured (agents.md 3.2, System Capabilities.md)");
    let (w, h) = (1280, 720);
    let a = screen_flat(w, h, 240);
    let mut b = a.clone();
    screen_text(&mut b, w, 0, 0, 320, 96, 3);
    let ma = ChangeMap::compute(&a, w, h, w * 4).unwrap();
    let mb = ChangeMap::compute(&b, w, h, w * 4).unwrap();
    assert!(mb.text[0]);
    let r = ChangeMap::compare(Some(&ma), &mb);
    assert!((3.0..=3.5).contains(&r.text_percent));
    assert!((15.0..=17.5).contains(&r.score));
}

#[test]
fn flat_and_gradient_tiles_are_not_text() {
    let _why = br_testwhy::why!("documented: flat and smooth gradient tiles must not trigger the 5x text-tile edge classifier (edge 0.06-0.5, agents.md 3.2)");
    let (w, h) = (1280, 720);
    let mut a = screen_flat(w, h, 240);
    screen_gradient(&mut a, w, 0, 0, 640, 360);
    let m = ChangeMap::compute(&a, w, h, w * 4).unwrap();
    assert!(!m.text.contains(&true));
}

#[test]
fn clear_zeroes_the_map() {
    let _why = br_testwhy::why!("PRIVACY: ChangeMap::clear must zero cached screen luma tiles on panic/reset so prior screen structure does not remain in RAM (agents.md 3.2)");
    let a = screen_flat(1280, 720, 240);
    let mut m = ChangeMap::compute(&a, 1280, 720, 1280 * 4).unwrap();
    m.clear();
    assert!(m.means.iter().all(|&b| b == 0));
}

#[test]
fn policy_table() {
    let _why = br_testwhy::why!("documented: CapturePolicy::decide enforces force, first, context switch, trigger >= 0.5%, timer >= dirtyMinPercent, and dHash thresholds (agents.md 3.2)");
    let cases = [
        (true, false, false, true, 0.0, 0, 6, 15.0, KeepReason::Force),
        (false, false, false, false, 100.0, 64, 6, 15.0, KeepReason::First),
        (false, false, true, true, 0.0, 0, 6, 15.0, KeepReason::Switch),
        (false, false, false, true, 14.9, 2, 6, 15.0, KeepReason::Skip),
        (false, false, false, true, 15.0, 2, 6, 15.0, KeepReason::Change),
        (false, false, false, true, 3.0, 7, 6, 15.0, KeepReason::Hash),
        (false, false, false, true, 3.0, 7, 0, 15.0, KeepReason::Skip),
        (false, true, false, true, 0.6, 0, 6, 15.0, KeepReason::Trigger),
        (false, true, false, true, 0.2, 1, 6, 15.0, KeepReason::Skip),
        (false, false, false, true, 0.0, 0, 6, 0.0, KeepReason::Skip),
        (false, false, false, true, 0.1, 0, 6, 0.0, KeepReason::Change),
    ];
    for (force, trigger, ctx, comp, score, hash, thr, dirty_min, expected) in cases {
        let change = ChangeResult::new(score, 0.0, score, comp);
        assert_eq!(
            expected,
            CapturePolicy::decide(force, trigger, ctx, change, hash, thr, dirty_min)
        );
    }
}

#[test]
fn dedup_filter_compares_with_the_last_stored_keyframe() {
    let _why = br_testwhy::why!("documented: DedupFilter compares against the last stored keyframe so cumulative changes pass, keeps window switches, and resets on panic (agents.md 3.2)");
    let (w, h) = (1280, 720);
    let mut d = DedupFilter::new();
    let a = screen_flat(w, h, 240);
    let req = KeyframeRequest {
        ts: Utc::now(),
        app: "app".to_string(),
        exe_path: String::new(),
        title: "title".to_string(),
        context: "app\u{0001}title".to_string(),
        force: false,
        max_width: w,
        dirty_min_percent: 0.5,
        site: String::new(),
        keyframe: true,
        replay_sample: false,
        trigger: false,
        secrets: None,
        bounds: Rect::default(),
        mask_only: false,
        foreground: false,
        windows: None,
        titled: Arc::default(),
        hwnd: 0,
    };
    let ma = ChangeMap::compute(&a, w, h, w * 4).unwrap();
    let (r1, c1) = d.decide(&ma, 1, &req, 6, 15.0);
    assert_eq!(KeepReason::First, r1);
    assert!(!c1.comparable);
    d.accept(1, req.context.clone(), ma);

    let mut b = a.clone();
    screen_rect(&mut b, w, 0, 0, 1280, 64, (0, 0, 0));
    let mb1 = ChangeMap::compute(&b, w, h, w * 4).unwrap();
    assert_eq!(KeepReason::Skip, d.decide(&mb1, 1, &req, 6, 15.0).0);
    screen_rect(&mut b, w, 0, 64, 1280, 64, (0, 0, 0));
    let mb2 = ChangeMap::compute(&b, w, h, w * 4).unwrap();
    assert_eq!(KeepReason::Change, d.decide(&mb2, 1, &req, 6, 15.0).0);

    let mut req_other = req.clone();
    req_other.context = "other\u{0001}x".to_string();
    let ma2 = ChangeMap::compute(&a, w, h, w * 4).unwrap();
    assert_eq!(KeepReason::Switch, d.decide(&ma2, 1, &req_other, 6, 15.0).0);
    d.reset();
    assert!(d.last_hash().is_none());
    assert_eq!(KeepReason::First, d.decide(&ma2, 1, &req, 6, 15.0).0);
}

#[test]
fn round_trip_keeps_size_and_pixels_close() {
    let _why = br_testwhy::why!("documented: native codec bridge (avif.dll, jxl.dll, libSkiaSharp.dll) encodes and decodes AVIF, JXL, WebP, and JPEG within visual tolerance (agents.md 3.2)");
    let (w, h) = (640, 360);
    let px = screen_ui(w, h);
    for (format, mime) in [
        ("avif", "image/avif"),
        ("jxl", "image/jxl"),
        ("webp", "image/webp"),
        ("jpeg", "image/jpeg"),
    ] {
        assert_eq!(format, ImageCodec::resolve(format));
        // SAFETY: `px` is tightly packed BGRA of length `w * h * 4` matching stride `w * 4`.
        let enc = unsafe { ImageCodec::encode_bgra(px.as_ptr(), w, h, w * 4, format, 75) }.unwrap();
        assert_eq!(mime, ImageCodec::mime(format));
        let (dec, dw, dh) = ImageCodec::decode_bgra(&enc, mime).unwrap();
        assert_eq!((w, h), (dw, dh));
        let mad = mean_abs_diff(&px, &dec);
        assert!(mad < 12.0, "{format} mean abs diff {mad:.2}");
    }
}

#[test]
fn transcode_makes_avif_and_jxl_readable_and_resize_works() {
    let _why = br_testwhy::why!("documented: ImageCodec transcodes AVIF/JXL to WebP and resizes thumbnails for UI display, falling back unknown formats to webp (agents.md 2.2, 3.2)");
    let (w, h) = (640, 360);
    let px = screen_ui(w, h);
    for format in ["avif", "jxl"] {
        // SAFETY: `px` is tightly packed BGRA of length `w * h * 4` matching stride `w * 4`.
        let enc = unsafe { ImageCodec::encode_bgra(px.as_ptr(), w, h, w * 4, format, 75) }.unwrap();
        let (bytes, mime, tw, th) =
            ImageCodec::transcode(&enc, ImageCodec::mime(format), "webp", 90).unwrap();
        assert_eq!("image/webp", mime);
        assert_eq!((w, h), (tw, th));
        assert_eq!(b"RIFF", &bytes[..4]);
        let (thumb, rw, rh) =
            ImageCodec::resize_to_webp(&enc, ImageCodec::mime(format), 320, 70).unwrap();
        assert_eq!((320, 180), (rw, rh));
        let (_, dw, dh) = ImageCodec::decode_bgra(&thumb, "image/webp").unwrap();
        assert_eq!((320, 180), (dw, dh));
    }
    assert!(!ImageCodec::commonly_decodable("image/avif"));
    assert!(ImageCodec::commonly_decodable("image/webp"));
    assert_eq!("webp", ImageCodec::resolve("bogus"));
}

#[test]
fn thumbnailer_transcodes_avif_for_the_ui_and_jpeg_for_export() {
    let _why = br_testwhy::why!("documented: AgentThumbnailer::transcode converts AVIF keyframes to WebP for UI and to JPEG for ZIP export while passing WebP through (agents.md 2.2, 3.2)");
    let store = FakeStore::new();
    let (w, h) = (640, 360);
    let px = screen_ui(w, h);
    // SAFETY: `px` is tightly packed BGRA of length `w * h * 4` matching stride `w * 4`.
    let avif = unsafe { ImageCodec::encode_bgra(px.as_ptr(), w, h, w * 4, "avif", 75) }.unwrap();
    // SAFETY: `px` is tightly packed BGRA of length `w * h * 4` matching stride `w * 4`.
    let webp = unsafe { ImageCodec::encode_bgra(px.as_ptr(), w, h, w * 4, "webp", 75) }.unwrap();
    let s_for_t = store.clone();
    let thumbs = AgentThumbnailer::new(
        Arc::new(move || Some(s_for_t.clone() as Arc<dyn KeyframeBlobStore>)),
        Arc::new(Settings::default),
    );
    let a = ThumbData {
        id: "a".to_string(),
        mime: "image/avif".to_string(),
        width: w,
        height: h,
        bytes: avif,
    };
    let ui = thumbs.transcode(a, "ui");
    assert_eq!("image/jpeg", ui.mime);

    let plain = ThumbData {
        id: "b".to_string(),
        mime: "image/webp".to_string(),
        width: w,
        height: h,
        bytes: webp.clone(),
    };
    let ui_plain = thumbs.transcode(plain.clone(), "ui");
    assert_eq!(webp, ui_plain.bytes);
    let jpeg = thumbs.transcode(plain, "jpeg");
    assert_eq!("image/jpeg", jpeg.mime);
    assert_eq!(0xFF, jpeg.bytes[0]);
}

#[test]
fn sample_grab_does_not_reset_the_keyframe_gate() {
    let _why = br_testwhy::why!("documented: keyframe and replay sample capture use separate pre-grab change gates so a sample grab does not clear pending keyframe change (agents.md 3.2)");
    let mut kf = ChangeGate::new();
    let mut sample = ChangeGate::new();
    kf.reset();
    sample.reset();
    kf.frame(20.0);
    sample.frame(20.0);
    assert!(sample.changed(0.5));
    sample.reset();
    assert!(kf.changed(0.5));
    assert!(!sample.changed(0.5));
    kf.reset();
    assert!(!kf.changed(0.5));
    kf.invalidate();
    assert!(kf.changed(100.0));
}

fn out_info(index: i32, name: &str) -> OutputInfo {
    OutputInfo {
        index,
        device_name: name.to_string(),
        adapter_luid: 1,
        vendor_id: 0x8086,
        adapter_name: "gpu".to_string(),
        left: index * 1920,
        top: 0,
        width: 1920,
        height: 1080,
        monitor: 0,
        refresh_hz: 60,
    }
}

#[test]
fn monitor_selection_follows_monitor_ids_across_a_hot_plug() {
    let _why = br_testwhy::why!("a6a1160: hot-plugging monitors switched which display was captured when index-based; MonitorSelection must follow stable monitor device IDs");
    let before = [out_info(0, "A"), out_info(1, "B"), out_info(2, "C")];
    let (sel, pin) = MonitorSelection::resolve(&[0, 1], &before, |o| o.device_name.clone(), None);
    let names: Vec<&str> = sel.iter().map(|o| o.device_name.as_str()).collect();
    assert_eq!(vec!["A", "B"], names);
    let pin = pin.expect("pin");
    assert_eq!(vec!["A", "B"], pin.ids);

    let after = [out_info(0, "B"), out_info(1, "C")];
    let (sel2, pin2) =
        MonitorSelection::resolve(&[0, 1], &after, |o| o.device_name.clone(), Some(&pin));
    assert_eq!(
        vec!["B"],
        sel2.iter().map(|o| o.device_name.as_str()).collect::<Vec<_>>()
    );
    assert!(pin2.is_none());

    let (sel3, pin3) =
        MonitorSelection::resolve(&[1], &after, |o| o.device_name.clone(), Some(&pin));
    assert_eq!(
        vec!["C"],
        sel3.iter().map(|o| o.device_name.as_str()).collect::<Vec<_>>()
    );
    assert_eq!(vec!["C"], pin3.unwrap().ids);
}

#[test]
fn a_monitor_missing_at_the_first_pin_is_added_when_it_comes_back() {
    let _why = br_testwhy::why!("A11: a chosen monitor that was unplugged when the choice was first pinned was never captured after it came back; an incomplete pin is completed once all its pinned monitors and a new one match the chosen numbers");
    let id = |o: &OutputInfo| o.device_name.clone();
    let names = |v: &[OutputInfo]| v.iter().map(|o| o.device_name.clone()).collect::<Vec<_>>();
    let (sel, pin) = MonitorSelection::resolve(&[0, 1], &[out_info(0, "A")], id, None);
    assert_eq!(vec!["A"], names(&sel));
    let pin = pin.unwrap();

    let (sel, none) = MonitorSelection::resolve(&[0, 1], &[out_info(0, "B")], id, Some(&pin));
    assert!(sel.is_empty() && none.is_none(), "B alone may be a monitor nobody chose");

    let both = [out_info(0, "A"), out_info(1, "B"), out_info(2, "C")];
    let (sel, full) = MonitorSelection::resolve(&[0, 1], &both, id, Some(&pin));
    assert_eq!(vec!["A", "B"], names(&sel));
    let full = full.expect("completed pin");
    assert_eq!(vec!["A", "B"], full.ids);

    let renumbered = [out_info(0, "C"), out_info(1, "A"), out_info(2, "B")];
    let (sel, none) = MonitorSelection::resolve(&[0, 1], &renumbered, id, Some(&full));
    assert_eq!(vec!["A", "B"], names(&sel));
    assert!(none.is_none());

    let (_, empty) = MonitorSelection::resolve(&[0], &[], id, None);
    let (sel, _) = MonitorSelection::resolve(&[0], &both, id, empty.as_ref());
    assert_eq!(vec!["A"], names(&sel), "a pin made while no monitor was on heals");
}

#[test]
fn monitor_selection_empty_means_all_and_old_values_read_as_indices() {
    let _why = br_testwhy::why!("documented: empty capture.monitors selects all displays and legacy index-only selections resolve by index before pinning (a6a1160, agents.md 3.2)");
    let outs = [out_info(0, "A"), out_info(1, "B")];
    let existing = MonitorPin {
        indices: vec![0],
        ids: vec!["A".to_string()],
    };
    let (all, pin) =
        MonitorSelection::resolve(&[], &outs, |o| o.device_name.clone(), Some(&existing));
    assert_eq!(2, all.len());
    assert!(pin.is_none());

    let (sel, pin2) = MonitorSelection::resolve(&[1], &outs, |o| o.device_name.clone(), None);
    assert_eq!(
        vec!["B"],
        sel.iter().map(|o| o.device_name.as_str()).collect::<Vec<_>>()
    );
    assert_eq!(vec![1], pin2.unwrap().indices);
}

#[test]
fn monitor_pin_round_trips_through_its_file() {
    let _why = br_testwhy::why!("documented: capture-monitors.txt file format round-trips pinned monitor indices and stable device IDs across restarts (a6a1160, agents.md 3.1)");
    let dir = TempDir::new("monpin");
    let path = dir.path().join(MonitorSelection::FILE_NAME);
    assert!(MonitorSelection::load(Some(&path)).is_none());
    let pin = MonitorPin {
        indices: vec![0, 2],
        ids: vec![
            r"\\?\DISPLAY#DEL41A8#5&1&0&UID4352#{e6f07b5f}".to_string(),
            r"\\.\DISPLAY3".to_string(),
        ],
    };
    MonitorSelection::save(Some(&path), &pin);
    let back = MonitorSelection::load(Some(&path)).expect("loaded pin");
    assert_eq!(vec![0, 2], back.indices);
    assert_eq!(r"\\.\DISPLAY3", back.ids[1]);
}

#[test]
fn an_unchecked_monitor_stays_known_while_it_is_away_sweep26_h8() {
    let _why = br_testwhy::why!("sweep 26 H8: an unchecked monitor that was unplugged was forgotten, so checking the boxes left over meant all monitors and turned it back on; its identity is kept in the pin file");
    let dir = TempDir::new("monexcl");
    let path = dir.path().join(MonitorSelection::FILE_NAME);
    let ids = |l: &[&str]| l.iter().map(ToString::to_string).collect::<Vec<String>>();
    let id_of = |o: &OutputInfo| o.device_name.clone();
    let setting = [0, 2];

    let all = [out_info(0, "A"), out_info(1, "B"), out_info(2, "C")];
    let (on, pin) = MonitorSelection::resolve(&setting, &all, id_of, None);
    assert_eq!(2, on.len());
    let left_out = MonitorSelection::excluded(&[], &ids(&["A", "B", "C"]), &ids(&["A", "C"]));
    assert_eq!(ids(&["B"]), left_out);
    assert!(!MonitorSelection::excluded_away(true, &left_out, &ids(&["A", "B", "C"])));
    MonitorSelection::save_with_excluded(Some(&path), &pin.unwrap(), &left_out, true);

    let pin = MonitorSelection::load(Some(&path)).unwrap();
    assert_eq!(ids(&["A", "C"]), pin.ids, "an unchecked monitor must not be read as a chosen one");
    let known = MonitorSelection::load_excluded(Some(&path));
    let without_b = [out_info(0, "A"), out_info(1, "C")];
    let (on, _) = MonitorSelection::resolve(&setting, &without_b, id_of, Some(&pin));
    assert_eq!(vec![0, 1], on.iter().map(|o| o.index).collect::<Vec<_>>(), "C has a new number and is still captured");
    let left_out = MonitorSelection::excluded(&known, &ids(&["A", "C"]), &ids(&["A", "C"]));
    assert_eq!(ids(&["B"]), left_out);
    assert!(MonitorSelection::excluded_away(true, &left_out, &ids(&["A", "C"])));
    assert!(MonitorSelection::all_known(Some(&path)));
    assert!(MonitorSelection::excluded_away(false, &ids(&["C"]), &ids(&["A", "C"])), "sweep 26 review: a file of an older version does not name the unplugged one either");
    assert!(MonitorSelection::excluded_away(true, &[], &ids(&["A", "C"])), "a file of an older version names none, so one may be away");

    let renumbered = [out_info(0, "b"), out_info(1, "A"), out_info(2, "C")];
    let (on, _) = MonitorSelection::resolve(&setting, &renumbered, id_of, Some(&pin));
    assert_eq!(vec![1, 2], on.iter().map(|o| o.index).collect::<Vec<_>>(), "B is back under the number of a chosen one and stays out");

    MonitorSelection::forget(Some(&path));
    assert!(MonitorSelection::load(Some(&path)).is_none() && MonitorSelection::load_excluded(Some(&path)).is_empty());
}

#[test]
fn sample_encodes_are_deferred_when_the_budget_is_spent() {
    let _why = br_testwhy::why!("d2ac660 / a6a1160: uncounted replay sample encodes exceeded keyframe CPU budget; samples must ask EncodeGovernor and defer when budget is spent");
    let clock = Arc::new(Mutex::new(0i64));
    let c1 = clock.clone();
    let mut g = TestGov::<()>::new(
        move || *c1.lock().unwrap(),
        4,
        |_, _| 10.0,
        |_, _| {},
        [100.0, 60.0, 30.0, 200.0],
    );
    assert!(g.try_admit_sample());
    g.charge_sample(200.0);
    *clock.lock().unwrap() += 100;
    assert!(g.try_admit_sample());
    g.charge_sample(200.0);
    *clock.lock().unwrap() += 100;
    assert!(!g.try_admit_sample());
    assert_eq!(1, g.samples_deferred);
    *clock.lock().unwrap() += 10_000;
    assert!(g.try_admit_sample());
}

#[test]
fn sample_waits_while_a_keyframe_waits_for_budget() {
    let _why = br_testwhy::why!("d2ac660 / a6a1160: replay sample encodes must defer whenever a keyframe is already queued waiting for EncodeGovernor CPU budget");
    let mut g = TestGov::<()>::new(|| 0, 4, |_, _| 10.0, |_, _| {}, [500.0, 500.0, 500.0, 5.0]);
    g.offer(());
    assert_eq!(1, g.waiting());
    assert!(!g.try_admit_sample());
}

#[test]
fn next_job_hands_out_work_without_encoding_and_finish_charges_it() {
    let _why = br_testwhy::why!("A-7 (5924ce5): holding the governor lock across AVIF encode blocked callers; next_job must pop work without encoding and finish must charge cost");
    let runs = Arc::new(AtomicUsize::new(0));
    let r = runs.clone();
    let mut g = TestGov::<u32>::new(
        || 0,
        4,
        move |_, _| {
            r.fetch_add(1, Ordering::AcqRel);
            10.0
        },
        |_, _| {},
        [10.0; 4],
    );
    let t = g.enqueue(7);
    let (item, level) = g.next_job().expect("job");
    assert_eq!(7, item);
    assert_eq!(0, g.waiting());
    assert!(g.next_job().is_none());
    g.note_if_deferred(t);
    assert_eq!(0, g.deferred);
    g.finish(level, 25.0);
    assert_eq!(1, g.encoded);
    assert_eq!(0, runs.load(Ordering::Acquire));
    assert_eq!((25.0, 25.0), g.used());
}

#[test]
fn flushed_items_are_discarded_without_counting_as_budget_work() {
    let _why = br_testwhy::why!("S18-1-06: drain_governor popped flushed keyframes and bumped dropped/webp/overdraft stats and logs; discard_where removes them before next_job");
    let drops = Arc::new(AtomicUsize::new(0));
    let d = drops.clone();
    let mut g = TestGov::<u32>::new(
        || 0,
        4,
        |_, _| 10.0,
        move |_, _| {
            d.fetch_add(1, Ordering::AcqRel);
        },
        [500.0; 4],
    );
    for i in 0..(EncodeGovernor::<u32>::QUEUE_CAPACITY as u32 + 2) {
        g.enqueue(i);
    }
    g.discard_where(|_| true);
    assert_eq!(0, g.waiting());
    assert!(g.next_job().is_none());
    assert_eq!((0, 0, 0), (g.dropped, g.webp_fallbacks, g.overdrafts));
    assert_eq!(0, drops.load(Ordering::Acquire));
}

fn thumb_of(id: &str, size: usize) -> ThumbData {
    ThumbData {
        id: id.to_string(),
        mime: "image/webp".to_string(),
        width: 1,
        height: 1,
        bytes: vec![1u8; size],
    }
}

#[test]
fn lru_is_bounded_by_bytes_and_evicts_least_recent() {
    let _why = br_testwhy::why!("documented: thumbnail ByteLruCache stays within keyframes.thumbCacheMb, evicts least-recently-used entries, skips oversized thumbs, and shrinks on resize (agents.md 3.2)");
    let c = ByteLruCache::<String>::new(1000);
    c.put("a".to_string(), thumb_of("a", 400));
    c.put("b".to_string(), thumb_of("b", 400));
    assert!(c.try_get(&"a".to_string()).is_some());
    c.put("c".to_string(), thumb_of("c", 400));
    assert!(c.try_get(&"b".to_string()).is_none());
    assert!(c.try_get(&"a".to_string()).is_some());
    assert!(c.try_get(&"c".to_string()).is_some());
    assert!(c.bytes() <= 1000);
    c.put("huge".to_string(), thumb_of("huge", 5000));
    assert!(c.try_get(&"huge".to_string()).is_none());
    c.resize(500);
    assert_eq!(1, c.count());
    assert!(c.bytes() <= 500);
}

#[test]
fn cache_clears_after_idle() {
    let _why = br_testwhy::why!("documented: thumbnail RAM LRU cache clears and zeroes after 10 minutes idle (THUMB_IDLE_CLEAR, f603000 N7, agents.md 3.2)");
    use std::time::{Duration, Instant};
    let idle = br_agent::thumbs::THUMB_IDLE_CLEAR;
    let c = ByteLruCache::<String>::new(1000);
    assert!(!c.clear_if_idle(Instant::now() + idle * 2, idle));
    c.put("a".to_string(), thumb_of("a", 400));
    assert!(!c.clear_if_idle(Instant::now(), idle));
    assert!(!c.clear_if_idle(Instant::now() + idle - Duration::from_secs(5), idle));
    assert_eq!(1, c.count());
    assert!(c.clear_if_idle(Instant::now() + idle + Duration::from_secs(1), idle));
    assert_eq!(0, c.count());
    assert_eq!(0, c.bytes());
}

#[test]
fn put_after_a_clear_is_refused_s1_4() {
    let _why = br_testwhy::why!("PRIVACY / S1-4 (4550d73): a thumbnail read concurrently with purge/panic re-entered RAM cache; put_if_generation must reject stale generations under lock");
    let c = ByteLruCache::<String>::new(1000);
    let generation = c.generation();
    c.clear();
    assert!(!c.put_if_generation("a".to_string(), thumb_of("a", 10), generation));
    assert!(c.try_get(&"a".to_string()).is_none());
    assert!(c.put_if_generation("b".to_string(), thumb_of("b", 10), c.generation()));
    assert!(c.try_get(&"b".to_string()).is_some());
}

#[test]
fn clear_zeroes_cached_bytes() {
    let _why = br_testwhy::why!("PRIVACY / S1-18 (b3b066b, 4550d73): cleared thumbnails retained decrypted image bytes in RAM; clear must zeroize cached buffers");
    let c = ByteLruCache::<String>::new(1000);
    c.put(
        "a".to_string(),
        ThumbData {
            id: "a".to_string(),
            mime: "image/webp".to_string(),
            width: 1,
            height: 1,
            bytes: vec![1, 2, 3],
        },
    );
    let cleared = c.clear_for_test();
    assert_eq!(1, cleared.len());
    let (buf, orig_len) = &cleared[0];
    assert_eq!(3, *orig_len);
    assert!(buf.is_empty());
    assert!(buf.capacity() >= *orig_len);
    // SAFETY: `buf` has capacity >= `*orig_len` and `clear_for_test()` zeroed all `*orig_len` bytes before `clear()`.
    unsafe {
        assert_eq!(
            &[0u8, 0u8, 0u8],
            std::slice::from_raw_parts(buf.as_ptr(), *orig_len)
        );
    }
    assert_eq!(0, c.count());
    assert_eq!(0, c.bytes());
}

#[test]
fn thumbnailer_resizes_to_webp_and_caches_in_ram() {
    let _why = br_testwhy::why!("documented: AgentThumbnailer resizes stored keyframes to WebP, caches them in RAM LRU only, and drops them on clear_cache (agents.md 3.2)");
    let store = FakeStore::new();
    let mut settings = Settings::default();
    settings.keyframes.thumb_cache_mb = 8;
    let mut px = vec![0u8; 640 * 360 * 4];
    for (idx, chunk) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        chunk[0] = ((idx * 4) % 251) as u8;
        chunk[1] = 80;
        chunk[2] = 160;
        chunk[3] = 255;
    }
    // SAFETY: `px` holds `640 * 360 * 4` tightly packed BGRA bytes matching stride `640 * 4`.
    let webp =
        unsafe { ImageCodec::encode_bgra(px.as_ptr(), 640, 360, 640 * 4, "webp", 75) }.unwrap();
    let id = store.add_screen(NewScreenCapture {
        ts: Utc::now(),
        app: "app".to_string(),
        exe_path: String::new(),
        title: "t".to_string(),
        monitor: 0,
        width: 640,
        height: 360,
        d_hash: 0,
        image: webp,
        image_mime: "image/webp".to_string(),
        keep_keyframe: true,
        site: String::new(),
        change: None,
        switch: false,
        text: None,
        places: None,
        ocr_rev: None,
    });
    let s_for_t = store.clone();
    let thumbs = AgentThumbnailer::new(
        Arc::new(move || Some(s_for_t.clone() as Arc<dyn KeyframeBlobStore>)),
        Arc::new(move || settings.clone()),
    );
    let t = thumbs.get_thumb(&id, 320, &CancelToken::none()).expect("thumb");
    assert_eq!(320, t.width);
    assert_eq!(180, t.height);
    assert_eq!(b"RIFF", &t.bytes[..4]);
    let t2 = thumbs.get_thumb(&id, 320, &CancelToken::none()).expect("cached");
    assert_eq!(t.bytes, t2.bytes);
    assert_eq!(1, thumbs.cache().count());
    assert!(thumbs.get_thumb("missing", 320, &CancelToken::none()).is_none());
    thumbs.clear_cache();
    assert_eq!(0, thumbs.cache().count());
}

#[test]
fn one_slow_encode_does_not_disable_a_level_for_good() {
    let _why = br_testwhy::why!("documented: EncodeGovernor drift-back relaxation recovers Normal level after a one-off slow encode instead of disabling it permanently (agents.md 3.2)");
    let clock = Arc::new(Mutex::new(0i64));
    let c1 = clock.clone();
    let costs = Arc::new(Mutex::new(VecDeque::from([1500.0])));
    let cs = costs.clone();
    let mut g = TestGov::<()>::new(
        move || *c1.lock().unwrap(),
        4,
        move |_, _| cs.lock().unwrap().pop_front().unwrap_or(130.0),
        |_, _| {},
        KeyframeEncoder::INITIAL_ESTIMATE_MS,
    );
    g.offer(());
    assert!(g.estimate(EncodeLevel::Normal) > 0.8 * g.limit10_ms());
    let mut levels = Vec::new();
    for _ in 0..5 {
        *clock.lock().unwrap() += 120_000;
        g.offer(());
        levels.push(g.level());
    }
    assert!(levels.contains(&EncodeLevel::Normal));
    assert_eq!(Some(&EncodeLevel::Normal), levels.last());
}

#[test]
fn relax_only_lowers_estimates_of_unused_levels_toward_their_initial_value() {
    let _why = br_testwhy::why!("documented: EncodeGovernor relaxation only halves excess above initial cost and must not inflate a faster measured estimate (agents.md 3.2)");
    let clock = Arc::new(Mutex::new(0i64));
    let c1 = clock.clone();
    let mut g = TestGov::<()>::new(
        move || *c1.lock().unwrap(),
        20,
        |_, _| 50.0,
        |_, _| {},
        [130.0, 65.0, 15.0, 35.0],
    );
    g.offer(());
    let learned = g.estimate(EncodeLevel::Normal);
    assert!(learned < 130.0);
    *clock.lock().unwrap() += 10 * EncodeGovernor::<()>::RELAX_AFTER_MS;
    let _ = g.choose();
    assert_eq!(learned, g.estimate(EncodeLevel::Normal));
}

#[test]
fn a_level_that_keeps_costing_far_more_than_estimated_is_retried_less_often() {
    let _why = br_testwhy::why!("O53-07 (29ea0a0): costly Normal retries blew the 60 s CPU budget; relax backoff must double from 1 to 16 min when cost > 1.5x estimate and reset once fast");
    let clock = Arc::new(Mutex::new(0i64));
    let c1 = clock.clone();
    let normal = Arc::new(Mutex::new(1500.0));
    let n1 = normal.clone();
    let mut g = TestGov::<()>::new(
        move || *c1.lock().unwrap(),
        4,
        move |_, level| if level == EncodeLevel::Normal { *n1.lock().unwrap() } else { 15.0 },
        |_, _| {},
        KeyframeEncoder::INITIAL_ESTIMATE_MS,
    );
    let base = EncodeGovernor::<()>::RELAX_AFTER_MS;
    g.offer(());
    assert_eq!(EncodeLevel::Normal, g.level());
    assert_eq!(2 * base, g.relax_after_ms(EncodeLevel::Normal));
    let mut normal_runs = Vec::new();
    for step in 1..=60 {
        *clock.lock().unwrap() = step * 30_000;
        g.offer(());
        if g.level() == EncodeLevel::Normal {
            normal_runs.push(step * 30_000);
        }
    }
    assert!(normal_runs.len() <= 4, "{normal_runs:?}");
    assert_eq!(
        EncodeGovernor::<()>::RELAX_AFTER_MAX_MS,
        g.relax_after_ms(EncodeLevel::Normal),
        "{normal_runs:?}"
    );
    *normal.lock().unwrap() = 100.0;
    *clock.lock().unwrap() += EncodeGovernor::<()>::RELAX_AFTER_MAX_MS * 4;
    for _ in 0..4 {
        *clock.lock().unwrap() += 20_000;
        g.offer(());
    }
    assert_eq!(base, g.relax_after_ms(EncodeLevel::Normal));
}

#[test]
fn stale_frames_wait_for_the_next_over_budget_window_instead_of_dropping() {
    let _why = br_testwhy::why!("O53-07 (29ea0a0) + 0.6.0 Optiplex log (17 drops in 3.1 days, in bursts after an over-budget encode): a stale frame is encoded over budget once per 30 s, and other stale frames wait for the next window instead of being dropped; only a full queue drops");
    let drops = Arc::new(Mutex::new(Vec::<String>::new()));
    let d1 = drops.clone();
    let clock = Arc::new(Mutex::new(0i64));
    let c1 = clock.clone();
    let mut g = TestGov::<u32>::new(
        move || *c1.lock().unwrap(),
        4,
        |_, level| if level.index() >= EncodeLevel::Reduced.index() { 40.0 } else { 5000.0 },
        move |_, why| d1.lock().unwrap().push(why.to_string()),
        [5000.0, 5000.0, 40.0, 40.0],
    );
    let l60 = g.limit60_ms();
    g.charge(l60);
    g.offer(1);
    g.offer(2);
    assert_eq!(2, g.waiting());
    *clock.lock().unwrap() = EncodeGovernor::<u32>::MAX_WAIT_MS + 1;
    let l60 = g.limit60_ms();
    g.charge(l60);
    g.pump();
    assert_eq!(1, g.overdrafts);
    assert_eq!(1, g.encoded);
    assert_eq!(0, g.dropped);
    assert_eq!(1, g.waiting(), "the second stale frame waits for the next window");
    assert!(drops.lock().unwrap().is_empty());
    assert_eq!(EncodeLevel::Reduced, g.level());
    g.offer(3);
    *clock.lock().unwrap() = 2 * EncodeGovernor::<u32>::MAX_WAIT_MS + 2;
    let l60 = g.limit60_ms();
    g.charge(l60);
    g.pump();
    assert_eq!(2, g.overdrafts, "the next window allows another one");
    assert_eq!(2, g.encoded);
    assert_eq!(0, g.dropped);
    assert_eq!(1, g.waiting());
}

#[test]
fn same_sizes_and_rotation_reuse_the_frames() {
    let _why = br_testwhy::why!("586538b: unchanged duplication outputs reuse GPU frame textures only when size and rotation match to avoid realloc churn (agents.md 5)");
    assert!(OutputCapture::same_frames(
        true,
        (1520, 823, 1520, 823, 0),
        (1520, 823, 1520, 823, 0)
    ));
    assert!(!OutputCapture::same_frames(
        false,
        (1520, 823, 1520, 823, 0),
        (1520, 823, 1520, 823, 0)
    ));
    assert!(!OutputCapture::same_frames(
        true,
        (1520, 823, 1520, 823, 0),
        (1920, 1080, 1920, 1080, 0)
    ));
    assert!(!OutputCapture::same_frames(
        true,
        (1080, 1920, 1920, 1080, 90),
        (1080, 1920, 1920, 1080, 0)
    ));
}

#[test]
fn stall_streak_and_device_renewal() {
    let _why = br_testwhy::why!("V14 (7206a67): stalled outputs were reported as capturing and retried on the same stale D3D11 device; 2 barren dups mark stalled and every 3rd renews device");
    assert!(!OutputCapture::stalled_streak(0));
    assert!(!OutputCapture::stalled_streak(1));
    assert!(OutputCapture::stalled_streak(2));
    assert!(OutputCapture::stalled_streak(9));
    let renew: Vec<i32> = (0..10)
        .filter(|n| OutputCapture::renew_device_due(*n))
        .collect();
    assert_eq!(vec![3, 6, 9], renew);

    use br_agent::capture::CaptureService;
    assert!(!CaptureService::all_stalled(&[]));
    assert!(!CaptureService::all_stalled(&[true, false]));
    assert!(CaptureService::all_stalled(&[true]));
    assert!(CaptureService::all_stalled(&[true, true]));
}

#[test]
fn output_that_never_comes_up_is_stalled_not_text_unchecked() {
    let _why = br_testwhy::why!("N10 (73a96e7): a never-up output stayed silent and raised false replay-text warnings; 10 s down marks stalled and excludes it from text warning");
    assert!(!OutputCapture::down_stalled(0, 50_000));
    assert!(!OutputCapture::down_stalled(1_000, 10_999));
    assert!(OutputCapture::down_stalled(1_000, 11_000));

    use br_agent::capture::CaptureService;
    assert!(CaptureService::some_stalled(&[false, true]));
    assert!(!CaptureService::some_stalled(&[true, true]));
    assert!(!CaptureService::some_stalled(&[false, false]));
    assert!(!CaptureService::some_stalled(&[]));

    assert!(!CaptureService::text_warning_applies(&[1], &[1]));
    assert!(CaptureService::text_warning_applies(&[0, 1], &[1]));
    assert!(CaptureService::text_warning_applies(&[], &[1]));
}

#[test]
fn an_excluded_window_that_stops_storing_is_reported() {
    let _why = br_testwhy::why!("Optiplex 2026-12-23: with a window of an excluded app visible nothing was stored and Home said Capturing; exclusion_holds_all tells the status when no screen is stored");
    use br_agent::capture::CaptureService;
    use br_agent::guardrails::GuardReason as G;
    let holds = CaptureService::exclusion_holds_all;
    assert!(holds(true, G::None, &[(0, Some(true))]));
    assert!(holds(false, G::DenyProcess, &[(0, Some(false))]));
    assert!(!holds(true, G::None, &[(0, Some(true)), (1, Some(false))]), "the other screen is still stored");
    assert!(!holds(true, G::None, &[(0, Some(false))]));
    assert!(!holds(true, G::None, &[(0, None)]));
    assert!(!holds(false, G::NoForeground, &[(0, Some(false))]));
    assert!(!holds(true, G::None, &[]));
}

#[test]
fn guard_held_monitors_follow_the_denied_window() {
    let _why = br_testwhy::why!("d41afa8: CredentialUIBroker on the deny list triggered false replay-text warnings during Unlock; privacy-held monitors must be excluded from text warning");
    use br_agent::capture::CaptureService;
    let mons = [(0, Some(true)), (1, Some(false)), (2, None)];
    assert_eq!(vec![0, 2], CaptureService::guard_held_monitors(false, true, &mons));
    assert_eq!(vec![0, 1, 2], CaptureService::guard_held_monitors(false, false, &mons));
    assert_eq!(vec![0, 2], CaptureService::guard_held_monitors(true, false, &mons));
    let free = [(0, Some(false)), (1, Some(false))];
    assert!(CaptureService::guard_held_monitors(true, false, &free).is_empty());
    assert!(!CaptureService::text_warning_applies(&[0], &[0]));
}

#[test]
fn unchecked_still_screen_sample_is_forced_item2() {
    let _why = br_testwhy::why!("0.4.4 item 2 (cc7929c, 327821c): still screens skipped every sample leaving replay-text-unchecked stuck; unchecked outputs must force a sample");
    use br_agent::capture::CaptureService;
    assert!(CaptureService::sample_forced(false, true, true));
    assert!(!CaptureService::sample_forced(false, true, false));
    assert!(!CaptureService::sample_forced(false, false, true));
    assert!(CaptureService::sample_forced(true, false, false));
}

#[test]
fn replay_text_behind_waits_60s() {
    let _why = br_testwhy::why!("documented: ReplayTextReason::Behind warning triggers only after 60 s unchecked while OCR reads still succeed (efefc81 P9, agents.md 3.2)");
    use br_agent::capture::CaptureService;
    use br_agent::capture::capture_service::{ReplayTextInput, ReplayTextLatch};
    use br_contracts::ReplayTextReason;

    let mut i = ReplayTextInput {
        unchecked_ms: 59_999,
        applies: true,
        starting: false,
        reads_working: true,
        ocr_failing: false,
    };
    let l1 = CaptureService::replay_text_step(ReplayTextLatch::default(), i, 100_000);
    assert_eq!(None, l1.shown);
    i.unchecked_ms = CaptureService::WARN_AFTER_BEHIND_MS;
    let l2 = CaptureService::replay_text_step(l1, i, 100_001);
    assert_eq!(Some(ReplayTextReason::Behind), l2.shown);
}

#[test]
fn replay_text_failing_after_5s() {
    let _why = br_testwhy::why!("documented: ReplayTextReason::Failing warning triggers after 5 s unchecked when OCR reads are not succeeding (efefc81 P9, agents.md 3.2)");
    use br_agent::capture::CaptureService;
    use br_agent::capture::capture_service::{ReplayTextInput, ReplayTextLatch};
    use br_contracts::ReplayTextReason;

    let mut i = ReplayTextInput {
        unchecked_ms: 4_999,
        applies: true,
        starting: false,
        reads_working: false,
        ocr_failing: false,
    };
    let l1 = CaptureService::replay_text_step(ReplayTextLatch::default(), i, 10_000);
    assert_eq!(None, l1.shown);
    i.unchecked_ms = CaptureService::WARN_AFTER_MS;
    let l2 = CaptureService::replay_text_step(l1, i, 10_001);
    assert_eq!(Some(ReplayTextReason::Failing), l2.shown);
}

#[test]
fn replay_text_starting_after_90s() {
    let _why = br_testwhy::why!("documented: ReplayTextReason::Starting warning waits 90 s while the worker is still starting up (6b0c3c7, efefc81 P9, agents.md 3.2)");
    use br_agent::capture::CaptureService;
    use br_agent::capture::capture_service::{ReplayTextInput, ReplayTextLatch};
    use br_contracts::ReplayTextReason;

    let mut i = ReplayTextInput {
        unchecked_ms: 89_999,
        applies: true,
        starting: true,
        reads_working: false,
        ocr_failing: false,
    };
    let l1 = CaptureService::replay_text_step(ReplayTextLatch::default(), i, 10_000);
    assert_eq!(None, l1.shown);
    i.unchecked_ms = CaptureService::WARN_AFTER_STARTING_MS;
    let l2 = CaptureService::replay_text_step(l1, i, 10_001);
    assert_eq!(Some(ReplayTextReason::Starting), l2.shown);
}

#[test]
fn replay_text_behind_escalates_to_failing_when_reads_stop() {
    let _why = br_testwhy::why!("documented: ReplayTextStatus escalates from Behind to Failing when OCR reads stop succeeding (efefc81 P9, agents.md 3.2)");
    use br_agent::capture::CaptureService;
    use br_agent::capture::capture_service::{ReplayTextInput, ReplayTextLatch};
    use br_contracts::ReplayTextReason;

    let behind = CaptureService::replay_text_step(
        ReplayTextLatch::default(),
        ReplayTextInput {
            unchecked_ms: CaptureService::WARN_AFTER_BEHIND_MS,
            applies: true,
            starting: false,
            reads_working: true,
            ocr_failing: false,
        },
        10_000,
    );
    assert_eq!(Some(ReplayTextReason::Behind), behind.shown);

    let escalated = CaptureService::replay_text_step(
        behind,
        ReplayTextInput {
            unchecked_ms: CaptureService::WARN_AFTER_MS,
            applies: true,
            starting: false,
            reads_working: false,
            ocr_failing: true,
        },
        20_000,
    );
    assert_eq!(Some(ReplayTextReason::Failing), escalated.shown);
}

#[test]
fn replay_text_failing_turns_behind_when_reads_resume_while_unchecked() {
    let _why = br_testwhy::why!("documented: ReplayTextStatus downgrades from Failing to Behind when OCR reads resume while screens remain unchecked (efefc81 P9, agents.md 3.2)");
    use br_agent::capture::CaptureService;
    use br_agent::capture::capture_service::{ReplayTextInput, ReplayTextLatch};
    use br_contracts::ReplayTextReason;

    let failing = ReplayTextLatch {
        shown: Some(ReplayTextReason::Failing),
        ok_since_ms: None,
    };
    let next = CaptureService::replay_text_step(
        failing,
        ReplayTextInput {
            unchecked_ms: 10_000,
            applies: true,
            starting: false,
            reads_working: true,
            ocr_failing: false,
        },
        20_000,
    );
    assert_eq!(Some(ReplayTextReason::Behind), next.shown);
}

#[test]
fn replay_text_behind_clears_after_10s_ok() {
    let _why = br_testwhy::why!("documented: ReplayTextReason::Behind clears only after 10 s continuously clean to prevent banner flapping (efefc81 P9, agents.md 3.2)");
    use br_agent::capture::CaptureService;
    use br_agent::capture::capture_service::{ReplayTextInput, ReplayTextLatch};
    use br_contracts::ReplayTextReason;

    let behind = ReplayTextLatch {
        shown: Some(ReplayTextReason::Behind),
        ok_since_ms: None,
    };
    let ok = ReplayTextInput {
        unchecked_ms: 0,
        applies: true,
        starting: false,
        reads_working: true,
        ocr_failing: false,
    };
    let t0 = 50_000;
    let l1 = CaptureService::replay_text_step(behind, ok, t0);
    assert_eq!(Some(ReplayTextReason::Behind), l1.shown);
    let l2 = CaptureService::replay_text_step(l1, ok, t0 + CaptureService::CLEAR_AFTER_OK_MS - 1);
    assert_eq!(Some(ReplayTextReason::Behind), l2.shown);
    let l3 = CaptureService::replay_text_step(l2, ok, t0 + CaptureService::CLEAR_AFTER_OK_MS);
    assert_eq!(None, l3.shown);
}

#[test]
fn replay_text_failing_clears_at_first_ok() {
    let _why = br_testwhy::why!("documented: ReplayTextReason::Failing clears immediately on the first clean check once OCR recovers (efefc81 P9, agents.md 3.2)");
    use br_agent::capture::CaptureService;
    use br_agent::capture::capture_service::{ReplayTextInput, ReplayTextLatch};
    use br_contracts::ReplayTextReason;

    let failing = ReplayTextLatch {
        shown: Some(ReplayTextReason::Failing),
        ok_since_ms: None,
    };
    let ok = ReplayTextInput {
        unchecked_ms: 0,
        applies: true,
        starting: false,
        reads_working: true,
        ocr_failing: false,
    };
    let cleared = CaptureService::replay_text_step(failing, ok, 50_000);
    assert_eq!(None, cleared.shown);
}

#[test]
fn replay_text_not_applicable_is_none() {
    let _why = br_testwhy::why!("documented: ReplayTextStatus returns None when text-redaction warnings do not apply (efefc81 P9, agents.md 3.2)");
    use br_agent::capture::CaptureService;
    use br_agent::capture::capture_service::{ReplayTextInput, ReplayTextLatch};

    let l = CaptureService::replay_text_step(
        ReplayTextLatch::default(),
        ReplayTextInput {
            unchecked_ms: 120_000,
            applies: false,
            starting: false,
            reads_working: false,
            ocr_failing: true,
        },
        10_000,
    );
    assert_eq!(None, l.shown);
}

#[test]
fn down_log_errors_once_per_episode_then_debug_per_minute() {
    let _why = br_testwhy::why!("0.4.6 C1 (943c8fb): capture failures spammed per-try logs; down_log must log Error once per episode and Debug at most once per minute");
    use br_agent::capture::DownLog;
    let t0 = 1_000_000;
    assert_eq!(OutputCapture::down_log(true, true, 0, 0, t0), DownLog::Error);
    assert_eq!(OutputCapture::down_log(false, false, t0, t0, t0 + 1000), DownLog::Silent);
    assert_eq!(OutputCapture::down_log(false, false, t0, t0, t0 + 59_999), DownLog::Silent);
    assert_eq!(OutputCapture::down_log(false, false, t0, t0, t0 + 60_000), DownLog::Debug);
    let d = t0 + 60_000;
    assert_eq!(OutputCapture::down_log(false, false, t0, d, d + 30_000), DownLog::Silent);
    assert_eq!(OutputCapture::down_log(false, false, t0, d, d + 60_000), DownLog::Debug);
    assert_eq!(
        OutputCapture::down_log(false, false, t0, d, t0 + 3_600_000),
        DownLog::Debug
    );
}

#[test]
fn down_log_errors_again_on_reason_change() {
    let _why = br_testwhy::why!("0.4.6 C1 (943c8fb): changing capture DownReason logs Error again after the rate window so new failure causes are visible");
    use br_agent::capture::DownLog;
    let t0 = 1_000_000;
    assert_eq!(OutputCapture::down_log(false, true, t0, t0, t0 + 60_000), DownLog::Error);
    assert_eq!(OutputCapture::down_log(false, true, t0, t0, t0 + 1_000), DownLog::Silent);
}

#[test]
fn down_log_caps_flapping_errors_at_ten_minutes() {
    let _why = br_testwhy::why!("0.4.6 C1 (943c8fb): flapping capture outputs spammed Error logs; repeated Error logs must be capped to once every 10 minutes");
    use br_agent::capture::DownLog;
    let t0 = 1_000_000;
    assert_eq!(OutputCapture::down_log(true, false, t0, t0, t0 + 5_000), DownLog::Silent);
    assert_eq!(OutputCapture::down_log(true, false, t0, t0, t0 + 120_000), DownLog::Debug);
    assert_eq!(
        OutputCapture::down_log(true, false, t0, t0 + 120_000, t0 + 599_999),
        DownLog::Debug
    );
    assert_eq!(
        OutputCapture::down_log(true, false, t0, t0 + 590_000, t0 + OutputCapture::DOWN_ERROR_AGAIN_MS),
        DownLog::Error
    );
}

#[test]
fn down_reason_maps_dxgi_unsupported_and_access_denied() {
    let _why = br_testwhy::why!("0.4.6 C1 (943c8fb): untyped capture errors hid DXGI failure causes; HRESULTs 0x887A0004 and E_ACCESSDENIED must map to typed DownReason values (agents.md 3.2)");
    use br_agent::capture::DownReason;
    assert_eq!(DownReason::from_hr(0x887A_0004_u32 as i32), DownReason::Unsupported);
    assert_eq!(DownReason::from_hr(0x8007_0005_u32 as i32), DownReason::AccessDenied);
    assert_eq!(DownReason::from_hr(0x887A_0022_u32 as i32), DownReason::Hr);
    for r in [
        DownReason::None,
        DownReason::AdapterGone,
        DownReason::OutputGone,
        DownReason::Unsupported,
        DownReason::AccessDenied,
        DownReason::Device,
        DownReason::Hr,
        DownReason::Setup,
        DownReason::WgcFailed,
        DownReason::NoOutputs,
        DownReason::BorderRequired,
    ] {
        assert_eq!(DownReason::from_u8(r as u8), r);
    }
    assert_eq!(OutputCapture::backend_label(1), "duplication");
    assert_eq!(OutputCapture::backend_label(0), "none");
}

#[test]
fn stall_code_hybrid_only_when_display_adapter_differs() {
    let _why = br_testwhy::why!("0.4.6 C1 (943c8fb): capture-stalled-hybrid warning must fire only on Unsupported when the display adapter differs or multiple hardware adapters exist (agents.md 3.2)");
    use br_agent::capture::{CaptureService, DownReason};
    let unsupported = [DownReason::Unsupported];
    assert!(CaptureService::hybrid(0x11, 0x22, 1));
    assert!(!CaptureService::hybrid(0x22, 0x22, 1));
    assert!(!CaptureService::hybrid(0, 0x22, 1), "unknown display adapter alone is not hybrid");
    assert!(CaptureService::hybrid(0, 0x22, 2), "two hardware adapters");
    assert_eq!(
        CaptureService::stall_code(&unsupported, CaptureService::hybrid(0x11, 0x22, 1), true),
        "capture-stalled-hybrid"
    );
    assert_eq!(
        CaptureService::stall_code(&unsupported, CaptureService::hybrid(0x22, 0x22, 1), false),
        "capture-stalled"
    );
    assert_eq!(
        CaptureService::stall_code(&[DownReason::AccessDenied], true, false),
        "capture-stalled"
    );
    assert_eq!(
        CaptureService::stall_code(&[DownReason::Unsupported, DownReason::OutputGone], true, true),
        "capture-stalled-hybrid"
    );
}

#[test]
fn stall_code_gone_when_every_output_is_gone() {
    let _why = br_testwhy::why!("0.4.6 C1 (943c8fb): capture-stalled-gone warning fires when all outputs are OutputGone/AdapterGone/NoOutputs and not for barren outputs (agents.md 3.2)");
    use br_agent::capture::{CaptureService, DownReason};
    assert_eq!(
        CaptureService::stall_code(&[DownReason::OutputGone, DownReason::AdapterGone], false, false),
        "capture-stalled-gone"
    );
    assert_eq!(
        CaptureService::stall_code(&[DownReason::NoOutputs], true, false),
        "capture-stalled-gone"
    );
    assert_eq!(
        CaptureService::stall_code(&[DownReason::OutputGone, DownReason::None], false, false),
        "capture-stalled",
        "a barren output (no failed try) is not gone"
    );
    assert_eq!(CaptureService::stall_code(&[], false, false), "capture-stalled");
}

#[test]
#[ignore = "hardware harness: prints adapters per output"]
fn display_adapter_luid_matches_dxgi_output_adapter() {
    let _why = br_testwhy::why!("0.4.6 C1 (943c8fb): QueryDisplayConfig must resolve a display adapter LUID for every enumerated DXGI output so hybrid-GPU stalls are classified");
    let adapters = GpuDevices::adapters();
    let name = |l: i64| {
        adapters
            .iter()
            .find(|a| a.luid == l)
            .map_or_else(|| "?".to_string(), |a| a.name.clone())
    };
    for o in GpuDevices::outputs() {
        let shown = GpuDevices::display_adapter_luid(&o.device_name);
        println!(
            "output {} {}: dxgi 0x{:016X} '{}', display config {:?} '{}'",
            o.index,
            o.device_name,
            o.adapter_luid,
            o.adapter_name,
            shown.map(|l| format!("0x{l:016X}")),
            shown.map_or_else(|| "unknown".to_string(), name)
        );
        assert!(shown.is_some(), "output {} not in the display config", o.index);
    }
}

#[test]
fn stop_returns_within_limit_when_capture_loop_never_returns() {
    let _why = br_testwhy::why!("0.4.6 C5 (6d08834): a stuck DXGI capture loop hung shutdown indefinitely; stop_within must return false within its time limit");
    let devices = Arc::new(GpuDeviceCache::new());
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_bg = done.clone();
    let info = OutputInfo {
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
    };
    let cap = OutputCapture::new_with_loop_for_test(
        info,
        devices,
        Arc::new(|_| {}),
        Box::new(move |_stop| {
            while !done_bg.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }),
    );
    cap.start();
    let t0 = std::time::Instant::now();
    let clean = cap.stop_within(std::time::Duration::from_millis(300));
    let elapsed = t0.elapsed();
    done.store(true, Ordering::Release);
    assert!(!clean);
    assert!(elapsed < std::time::Duration::from_secs(1), "took {elapsed:?}");
}

#[test]
fn capture_service_stops_stuck_outputs_in_parallel() {
    let _why = br_testwhy::why!("0.4.6 C5 (6d08834): stopping multiple stuck outputs sequentially multiplied shutdown waits; CaptureService::stop must stop outputs in parallel");
    use br_agent::capture::CaptureService;
    use br_agent::guardrails::GuardrailService;

    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let devices = Arc::new(GpuDeviceCache::new());
    let mut outs = Vec::new();
    for idx in 0..2 {
        let rel_bg = release.clone();
        let o = Arc::new(OutputCapture::new_with_loop_for_test(
            OutputInfo {
                index: idx,
                device_name: format!(r"\\.\DISPLAY{}", idx + 1),
                adapter_luid: 1,
                vendor_id: 0x8086,
                adapter_name: "gpu".to_string(),
                left: idx * 1920,
                top: 0,
                width: 1920,
                height: 1080,
                monitor: 0,
                refresh_hz: 60,
            },
            devices.clone(),
            Arc::new(|_| {}),
            Box::new(move |_stop| {
                while !rel_bg.load(Ordering::Acquire) {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }),
        ));
        o.start();
        outs.push(o);
    }
    let guard = GuardrailService::new(
        Settings::default,
        || false,
        Vec::new,
        std::path::Path::new(r"C:\nowhere\"),
    );
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        None,
        None,
        false,
    );
    cs.set_outputs_for_test(outs, false);

    let t0 = std::time::Instant::now();
    cs.stop();
    let elapsed = t0.elapsed();
    release.store(true, Ordering::Release);
    assert!(
        elapsed < std::time::Duration::from_millis(OutputCapture::STOP_WAIT_MS + 1000),
        "sequential stop would exceed 6s; took {elapsed:?}"
    );
}

#[test]
fn rescan_due_after_three_gone_tries() {
    let _why = br_testwhy::why!("0.4.6 C4 (467248f): capture stayed stuck after an output disappeared; 3 OutputGone or AdapterGone tries must trigger a display rescan");
    use br_agent::capture::DownReason;
    assert!(!OutputCapture::rescan_due(DownReason::OutputGone, 2));
    assert!(OutputCapture::rescan_due(DownReason::OutputGone, 3));
    assert!(!OutputCapture::rescan_due(DownReason::AdapterGone, 2));
    assert!(OutputCapture::rescan_due(DownReason::AdapterGone, 3));
}

#[test]
fn rescan_not_due_for_unsupported_or_hr() {
    let _why = br_testwhy::why!("0.4.6 C4 (467248f): Unsupported, Hr, and AccessDenied capture failures must not trigger useless display rescans");
    use br_agent::capture::DownReason;
    assert!(!OutputCapture::rescan_due(DownReason::Unsupported, 10));
    assert!(!OutputCapture::rescan_due(DownReason::Hr, 10));
    assert!(!OutputCapture::rescan_due(DownReason::AccessDenied, 10));
}

#[test]
fn geometry_drift_detects_new_desktop_size() {
    let _why = br_testwhy::why!("0.4.6 C4 (467248f): display resolution changes left capture on stale geometry; geometry_drift must detect desktop dimension changes for rebuild");
    assert!(OutputCapture::geometry_drift((1920, 1080), (1280, 1024)));
    assert!(OutputCapture::geometry_drift((1920, 1080), (1920, 1200)));
}

#[test]
fn geometry_drift_ignores_rotation_equal_sizes() {
    let _why = br_testwhy::why!("0.4.6 C4 (467248f): matching portrait or landscape desktop sizes must not spuriously trigger geometry-drift capture rebuilds");
    assert!(!OutputCapture::geometry_drift((1080, 1920), (1080, 1920)));
    assert!(!OutputCapture::geometry_drift((1920, 1080), (1920, 1080)));
}

#[test]
fn nothing_to_capture_after_stall_ms_with_zero_outputs() {
    let _why = br_testwhy::why!("0.4.6 C4 (467248f): zero available outputs must report stalled only after DOWN_STALL_MS while capture is started");
    use br_agent::capture::CaptureService;
    assert!(!CaptureService::nothing_to_capture(0, false, 10_000, 30_000));
    assert!(!CaptureService::nothing_to_capture(1, true, 10_000, 30_000));
    assert!(!CaptureService::nothing_to_capture(
        0,
        true,
        10_000,
        10_000 + OutputCapture::DOWN_STALL_MS - 1
    ));
    assert!(CaptureService::nothing_to_capture(
        0,
        true,
        10_000,
        10_000 + OutputCapture::DOWN_STALL_MS
    ));
}

#[test]
fn rescan_backoff_limits_rebuilds_and_resets_when_outputs_are_up() {
    let _why = br_testwhy::why!("0.4.6 C4 (467248f): repeated gone rescans must back off to avoid rebuild loops and reset once outputs recover");
    use br_agent::capture::CaptureService;
    use br_agent::guardrails::GuardrailService;

    let devices = Arc::new(GpuDeviceCache::new());
    let out = Arc::new(OutputCapture::new(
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
        devices,
        Arc::new(|_| {}),
    ));
    let guard = GuardrailService::new(
        Settings::default,
        || false,
        Vec::new,
        std::path::Path::new(r"C:\nowhere\"),
    );
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        None,
        None,
        false,
    );
    let rebuilds = Arc::new(AtomicUsize::new(0));
    let rebuilds_cb = rebuilds.clone();
    cs.set_rebuild_hook_for_test(Some(Arc::new(move || {
        rebuilds_cb.fetch_add(1, Ordering::AcqRel);
    })));
    cs.set_outputs_for_test(vec![out.clone()], false);

    out.set_needs_rescan_for_test(true);
    cs.tick_rescan_at(10_000);
    assert!(common::until(
        || rebuilds.load(Ordering::Acquire) == 1,
        std::time::Duration::from_secs(5)
    ));

    out.set_needs_rescan_for_test(true);
    cs.tick_rescan_at(14_999);
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert_eq!(1, rebuilds.load(Ordering::Acquire));

    cs.tick_rescan_at(15_000);
    assert!(common::until(
        || rebuilds.load(Ordering::Acquire) == 2,
        std::time::Duration::from_secs(5)
    ));

    cs.tick_rescan_at(15_100);
    out.set_needs_rescan_for_test(true);
    cs.tick_rescan_at(15_200);
    assert!(common::until(
        || rebuilds.load(Ordering::Acquire) == 3,
        std::time::Duration::from_secs(5)
    ));
    cs.stop();
}

fn make_c6_test_capture_service() -> (
    std::sync::Arc<br_agent::capture::CaptureService>,
    std::sync::Arc<OutputCapture>,
) {
    use br_agent::capture::CaptureService;
    use br_agent::guardrails::GuardrailService;

    let devices = Arc::new(GpuDeviceCache::new());
    let out = Arc::new(OutputCapture::new(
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
        devices,
        Arc::new(|_| {}),
    ));
    let guard = GuardrailService::new(
        Settings::default,
        || false,
        Vec::new,
        std::path::Path::new(r"C:\nowhere\"),
    );
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        None,
        None,
        false,
    );
    cs.set_outputs_for_test(vec![out.clone()], false);
    (cs, out)
}

#[test]
fn request_keyframes_counts_guard_skips_by_reason() {
    let _why = br_testwhy::why!("documented: CaptureService tracks per-reason guardrail skips (DenyProcess, no-monitor-entry, denied-visible) for diagnostics (3a0a9e3 C6, agents.md 3.2)");
    use br_agent::guardrails::{GuardDecision, GuardReason, GuardSnapshot, MonitorTop};
    use std::collections::HashMap;

    let (cs, _) = make_c6_test_capture_service();

    cs.request_keyframes_with_snap(
        GuardSnapshot {
            decision: GuardDecision::deny(GuardReason::DenyProcess),
            ..GuardSnapshot::closed()
        },
        false,
        true,
        false,
        false,
    );
    cs.request_keyframes_with_snap(
        GuardSnapshot {
            decision: GuardDecision::deny(GuardReason::DenyProcess),
            ..GuardSnapshot::closed()
        },
        false,
        true,
        false,
        false,
    );
    cs.request_keyframes_with_snap(
        GuardSnapshot {
            decision: GuardDecision::ALLOWED,
            is_closed_sentinel: false,
            ..GuardSnapshot::closed()
        },
        false,
        true,
        false,
        false,
    );
    let mut per_monitor = HashMap::new();
    per_monitor.insert(
        0,
        MonitorTop {
            monitor: 0,
            window: None,
            denied_visible: true,
        },
    );
    cs.request_keyframes_with_snap(
        GuardSnapshot {
            decision: GuardDecision::ALLOWED,
            per_monitor,
            is_closed_sentinel: false,
            ..GuardSnapshot::closed()
        },
        false,
        true,
        false,
        false,
    );

    assert_eq!(2, cs.guard_skip_count(GuardReason::DenyProcess));
    assert_eq!(0, cs.guard_skip_count(GuardReason::SessionLocked));
    assert_eq!(1, cs.skip_no_monitor_entry());
    assert_eq!(1, cs.skip_denied_visible());
    assert_eq!(4, cs.skipped_by_guard());
    cs.stop();
}

#[test]
fn skipped_by_guard_equals_sum_of_reasons() {
    let _why = br_testwhy::why!("documented: total skipped_by_guard must equal the sum of all per-reason skip counters plus monitor skips (3a0a9e3 C6, agents.md 3.2)");
    use br_agent::guardrails::{GuardDecision, GuardReason, GuardSnapshot, MonitorTop};
    use std::collections::HashMap;

    let (cs, _) = make_c6_test_capture_service();
    for reason in [
        GuardReason::SessionLocked,
        GuardReason::KeyLocked,
        GuardReason::DenyTitle,
        GuardReason::ForegroundChanged,
    ] {
        cs.request_keyframes_with_snap(
            GuardSnapshot {
                decision: GuardDecision::deny(reason),
                ..GuardSnapshot::closed()
            },
            false,
            true,
            false,
            false,
        );
    }
    let mut per_monitor = HashMap::new();
    per_monitor.insert(
        0,
        MonitorTop {
            monitor: 0,
            window: None,
            denied_visible: true,
        },
    );
    cs.request_keyframes_with_snap(
        GuardSnapshot {
            decision: GuardDecision::ALLOWED,
            per_monitor,
            is_closed_sentinel: false,
            ..GuardSnapshot::closed()
        },
        false,
        true,
        false,
        false,
    );

    let reason_sum: u64 = GuardReason::ALL
        .iter()
        .map(|r| cs.guard_skip_count(*r))
        .sum::<u64>()
        + cs.skip_no_monitor_entry()
        + cs.skip_denied_visible();
    assert_eq!(cs.skipped_by_guard() as u64, reason_sum);
    cs.stop();
}

#[test]
fn diagnostics_lists_only_nonzero_reasons() {
    let _why = br_testwhy::why!("documented: CaptureService diagnostics format omits zero-count guard skip reasons and includes per-reason drop counters (3a0a9e3 C6, agents.md 3.2)");
    use br_agent::guardrails::{GuardDecision, GuardReason, GuardSnapshot};
    use br_agent::seams::CaptureSubsystem;

    let (cs, _) = make_c6_test_capture_service();
    let empty_diag = cs.diagnostics().expect("diagnostics");
    assert!(empty_diag.contains("skipped_by_guard 0"));
    assert!(!empty_diag.contains("deny-process"));
    assert!(!empty_diag.contains("session-locked"));

    cs.request_keyframes_with_snap(
        GuardSnapshot {
            decision: GuardDecision::deny(GuardReason::DenyProcess),
            ..GuardSnapshot::closed()
        },
        false,
        true,
        false,
        false,
    );
    let diag = cs.diagnostics().expect("diagnostics");
    assert!(diag.contains("skipped_by_guard 1 (deny-process 1)"));
    assert!(!diag.contains("session-locked"));
    assert!(!diag.contains("no-monitor-entry"));
    assert!(!diag.contains("denied-visible"));
    assert!(diag.contains("dropped: panic 0, device-changed 0, map-failed 0, rotation 0"));
    cs.stop();
}

fn c3_switch_input() -> br_agent::capture::SwitchInput {
    use br_agent::capture::{BackendKind, Borderless, SwitchInput};
    SwitchInput {
        kind: BackendKind::Duplication,
        unsupported_streak: 0,
        h1_exhausted: false,
        dup_up: false,
        up_ms: 0,
        frames_since_up: 0,
        barren_streak: 0,
        wgc_supported: true,
        wgc_failed: false,
        borderless: Borderless::Allowed,
    }
}

#[test]
fn next_backend_switches_after_three_unsupported_with_h1_exhausted() {
    let _why = br_testwhy::why!("documented: WGC fallback activates after 3 Unsupported DXGI failures once adapter candidates are exhausted (a95d513 C3, agents.md 3.2)");
    use br_agent::capture::{BackendKind, WGC_AFTER_UNSUPPORTED, next_backend};
    let mut i = c3_switch_input();
    i.h1_exhausted = true;
    i.unsupported_streak = WGC_AFTER_UNSUPPORTED - 1;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
    i.unsupported_streak = WGC_AFTER_UNSUPPORTED;
    assert_eq!(BackendKind::Wgc, next_backend(&i));
}

#[test]
fn next_backend_stays_on_duplication_while_h1_has_candidates() {
    let _why = br_testwhy::why!("documented: capture stays on DXGI Duplication while alternate GPU adapter candidates remain untested (a95d513 C3, agents.md 3.2)");
    use br_agent::capture::{BackendKind, WGC_AFTER_UNSUPPORTED, next_backend};
    let mut i = c3_switch_input();
    i.unsupported_streak = WGC_AFTER_UNSUPPORTED + 5;
    i.h1_exhausted = false;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
}

#[test]
fn next_backend_switches_when_up_ten_seconds_without_first_frame() {
    let _why = br_testwhy::why!("documented: WGC fallback activates if DXGI Duplication stays up 10 s without delivering a first frame (a95d513 C3, agents.md 3.2)");
    use br_agent::capture::{BackendKind, WGC_AFTER_NO_FIRST_FRAME_MS, next_backend};
    let mut i = c3_switch_input();
    i.dup_up = true;
    i.frames_since_up = 0;
    i.up_ms = WGC_AFTER_NO_FIRST_FRAME_MS - 1;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
    i.up_ms = WGC_AFTER_NO_FIRST_FRAME_MS;
    assert_eq!(BackendKind::Wgc, next_backend(&i));
}

#[test]
fn next_backend_ignores_still_screen_after_first_frame() {
    let _why = br_testwhy::why!("documented: once DXGI Duplication delivers a frame, a still screen must never trigger fallback to WGC (a95d513 C3, agents.md 3.2)");
    use br_agent::capture::{BackendKind, WGC_AFTER_NO_FIRST_FRAME_MS, next_backend};
    let mut i = c3_switch_input();
    i.dup_up = true;
    i.frames_since_up = 1;
    i.up_ms = WGC_AFTER_NO_FIRST_FRAME_MS * 10;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
}

#[test]
fn next_backend_switches_after_ten_duplications_lost_before_a_frame() {
    let _why = br_testwhy::why!("F9 duplication lost before a frame again and again never switched to Windows.Graphics.Capture; ten in a row switch, only when capture without a border is allowed");
    use br_agent::capture::{BackendKind, Borderless, WGC_AFTER_BARREN, next_backend};
    let mut i = c3_switch_input();
    i.barren_streak = WGC_AFTER_BARREN - 1;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
    i.barren_streak = WGC_AFTER_BARREN;
    assert_eq!(BackendKind::Wgc, next_backend(&i));
    for b in [Borderless::Unknown, Borderless::NoApi] {
        i.borderless = b;
        assert_eq!(BackendKind::Duplication, next_backend(&i));
    }
    i.borderless = Borderless::Allowed;
    i.wgc_failed = true;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
}

#[test]
fn a_switch_that_came_from_the_count_tries_duplication_again() {
    let _why = br_testwhy::why!("F9 A4 after ten duplications lost before a frame a screen stayed on Windows.Graphics.Capture for good; duplication is tried again after a wait or when it is asked for, three losses end the trial and the wait doubles");
    use br_agent::capture::{
        WGC_AFTER_BARREN, WGC_TRIAL_FIRST_MS, counted_losses, duplication_trial_due, next_trial_wait,
    };
    assert!(!duplication_trial_due(5, 4 + WGC_TRIAL_FIRST_MS, WGC_TRIAL_FIRST_MS, false));
    assert!(duplication_trial_due(5, 5 + WGC_TRIAL_FIRST_MS, WGC_TRIAL_FIRST_MS, false));
    assert!(duplication_trial_due(5, 6, WGC_TRIAL_FIRST_MS, true));
    assert!(!duplication_trial_due(0, i64::MAX, WGC_TRIAL_FIRST_MS, true));
    assert_eq!([2, WGC_AFTER_BARREN], [counted_losses(2, true), counted_losses(3, true)]);
    assert_eq!(9, counted_losses(9, false));
    let waits: Vec<i64> = std::iter::successors(Some(WGC_TRIAL_FIRST_MS), |w| Some(next_trial_wait(*w)))
        .take(6)
        .map(|w| w / 60_000)
        .collect();
    assert_eq!(vec![10, 20, 40, 80, 160, 160], waits);
}

#[test]
fn next_backend_never_on_output_gone() {
    let _why = br_testwhy::why!("documented: OutputGone must not trigger WGC fallback without Unsupported failures (a95d513 C3, agents.md 3.2)");
    use br_agent::capture::{BackendKind, next_backend};
    let mut i = c3_switch_input();
    i.h1_exhausted = true;
    i.unsupported_streak = 0;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
}

#[test]
fn next_backend_stays_duplication_when_wgc_failed_or_unsupported() {
    let _why = br_testwhy::why!("documented: capture stays on Duplication when WGC is unsupported or latched failed (a95d513 C3, agents.md 3.2)");
    use br_agent::capture::{BackendKind, WGC_AFTER_UNSUPPORTED, next_backend};
    let mut i = c3_switch_input();
    i.h1_exhausted = true;
    i.unsupported_streak = WGC_AFTER_UNSUPPORTED;
    i.wgc_failed = true;
    assert_eq!(BackendKind::Duplication, next_backend(&i));

    i.wgc_failed = false;
    i.wgc_supported = false;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
}

#[test]
fn wgc_stays_until_new_output_capture() {
    let _why = br_testwhy::why!("documented: once switched to WGC, an output stays on WGC until rebuilt as a new OutputCapture (a95d513 C3, agents.md 3.2)");
    use br_agent::capture::{BackendKind, next_backend};
    let mut i = c3_switch_input();
    i.kind = BackendKind::Wgc;
    i.unsupported_streak = 0;
    i.dup_up = false;
    assert_eq!(BackendKind::Wgc, next_backend(&i));
}

#[test]
fn next_backend_needs_borderless_allowed() {
    let _why = br_testwhy::why!("documented: WGC fallback is refused for every non-Allowed Borderless state so a yellow capture border is never shown (a95d513 Y2, agents.md 3.2)");
    use br_agent::capture::{BackendKind, Borderless, WGC_AFTER_UNSUPPORTED, next_backend};
    for b in [
        Borderless::OffDevice,
        Borderless::OffUser,
        Borderless::OffDesktopApps,
        Borderless::OffPolicy,
        Borderless::NoApi,
        Borderless::Unknown,
    ] {
        let mut i = c3_switch_input();
        i.h1_exhausted = true;
        i.unsupported_streak = WGC_AFTER_UNSUPPORTED;
        i.borderless = b;
        assert_eq!(BackendKind::Duplication, next_backend(&i), "borderless={b:?}");
    }
}

#[test]
fn next_backend_marks_blocked_reason_when_wgc_wanted_but_border_off() {
    let _why = br_testwhy::why!("documented: wanting WGC with borderless consent off records the blocked reason, evaluates the gate, and starts watching registry changes (a95d513 Y2, agents.md 3.2)");
    use br_agent::capture::{
        BackendKind, Borderless, BorderlessGateOps, BorderlessState, WGC_AFTER_UNSUPPORTED,
        apply_switch_decision,
    };

    struct StubGate {
        state: Borderless,
        evals: AtomicUsize,
        watches: AtomicUsize,
    }
    impl BorderlessState for StubGate {
        fn state(&self) -> Borderless {
            self.state
        }
    }
    impl BorderlessGateOps for StubGate {
        fn as_state(&self) -> &dyn BorderlessState {
            self
        }
        fn evaluate(&self) -> Borderless {
            self.evals.fetch_add(1, Ordering::AcqRel);
            self.state
        }
        fn ensure_watching(&self) {
            self.watches.fetch_add(1, Ordering::AcqRel);
        }
    }

    let gate = StubGate {
        state: Borderless::OffUser,
        evals: AtomicUsize::new(0),
        watches: AtomicUsize::new(0),
    };
    let mut i = c3_switch_input();
    i.h1_exhausted = true;
    i.unsupported_streak = WGC_AFTER_UNSUPPORTED;
    let mut requested = false;
    let (next, blocked) = apply_switch_decision(&mut i, Some(&gate), &mut requested);
    assert_eq!(BackendKind::Duplication, next);
    assert_eq!(Borderless::OffUser.as_blocked_u8(), blocked);
    assert_eq!(Some("capture-border-off:apps"), Borderless::from_blocked_u8(blocked).and_then(Borderless::warning_code));
    assert!(requested);
    assert_eq!(1, gate.evals.load(Ordering::Acquire));
    assert_eq!(1, gate.watches.load(Ordering::Acquire));
}

#[test]
fn wgc_must_stop_when_borderless_revoked() {
    let _why = br_testwhy::why!("documented: live WGC capture must stop immediately if borderless consent is revoked so a yellow border never appears (a95d513 Y2, agents.md 3.2)");
    use br_agent::capture::{BackendKind, Borderless, wgc_must_stop};
    assert!(!wgc_must_stop(BackendKind::Wgc, Borderless::Allowed));
    assert!(wgc_must_stop(BackendKind::Wgc, Borderless::OffUser));
    assert!(wgc_must_stop(BackendKind::Wgc, Borderless::OffDevice));
    assert!(wgc_must_stop(BackendKind::Wgc, Borderless::OffDesktopApps));
    assert!(wgc_must_stop(BackendKind::Wgc, Borderless::OffPolicy));
    assert!(wgc_must_stop(BackendKind::Wgc, Borderless::Unknown));
    assert!(!wgc_must_stop(BackendKind::Duplication, Borderless::OffUser));
}

#[test]
fn no_request_on_pc_where_duplication_works() {
    let _why = br_testwhy::why!("documented: when DXGI Duplication works, BorderlessGate must never be evaluated or prompt Windows consent (a95d513 Y2, agents.md 3.2)");
    use br_agent::capture::{
        BackendKind, Borderless, BorderlessGateOps, BorderlessState, apply_switch_decision,
    };

    struct CountingGate {
        evals: AtomicUsize,
    }
    impl BorderlessState for CountingGate {
        fn state(&self) -> Borderless {
            Borderless::Allowed
        }
    }
    impl BorderlessGateOps for CountingGate {
        fn as_state(&self) -> &dyn BorderlessState {
            self
        }
        fn evaluate(&self) -> Borderless {
            self.evals.fetch_add(1, Ordering::AcqRel);
            Borderless::Allowed
        }
        fn ensure_watching(&self) {}
    }

    let gate = CountingGate {
        evals: AtomicUsize::new(0),
    };
    let mut requested = false;
    let mut i = c3_switch_input();
    i.dup_up = true;
    i.frames_since_up = 1;
    i.up_ms = 60_000;
    let (next, blocked) = apply_switch_decision(&mut i, Some(&gate), &mut requested);
    assert_eq!(BackendKind::Duplication, next);
    assert_eq!(0, blocked);
    assert!(!requested);
    assert_eq!(0, gate.evals.load(Ordering::Acquire));
}

#[test]
fn next_backend_never_wgc_without_api() {
    let _why = br_testwhy::why!("documented: Borderless::NoApi refuses WGC and leaves wgc_blocked=0 so capture-stalled-hybrid still shows on older Windows builds (a95d513 Y2, agents.md 3.2)");
    use br_agent::capture::{
        BackendKind, Borderless, WGC_AFTER_UNSUPPORTED, apply_switch_decision, next_backend,
    };
    use br_agent::capture::{BorderlessGateOps, BorderlessState};

    struct NoApiGate;
    impl BorderlessState for NoApiGate {
        fn state(&self) -> Borderless {
            Borderless::NoApi
        }
    }
    impl BorderlessGateOps for NoApiGate {
        fn as_state(&self) -> &dyn BorderlessState {
            self
        }
        fn evaluate(&self) -> Borderless {
            Borderless::NoApi
        }
        fn ensure_watching(&self) {}
    }

    let mut i = c3_switch_input();
    i.h1_exhausted = true;
    i.unsupported_streak = WGC_AFTER_UNSUPPORTED;
    i.borderless = Borderless::NoApi;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
    let mut requested = false;
    let (next, blocked) = apply_switch_decision(&mut i, Some(&NoApiGate), &mut requested);
    assert_eq!(BackendKind::Duplication, next);
    assert_eq!(0, blocked, "NoApi must keep wgc_blocked=0 so capture-stalled-hybrid shows");
}

#[test]
#[ignore = "hardware harness: requires GPU and Windows screenshot borders consent"]
fn wgc_captures_each_monitor() {
    let _why = br_testwhy::why!("documented: borderless WGC fallback delivers frames matching each monitor's dimensions when Borderless::Allowed is granted (a95d513 C3, agents.md 3.2)");
    use br_agent::capture::{Borderless, BorderlessGate, WgcCapture};
    use windows::Win32::Graphics::Gdi::HMONITOR;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

    // SAFETY: initializes WinRT MTA on this test thread; paired with RoUninitialize below when `ro` is true.
    let ro = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
    let gate = BorderlessGate::new(Arc::new(|| {}));
    let state = gate.evaluate();
    println!("borderless gate evaluated: {state:?}");
    if state == Borderless::Allowed {
        let devices = GpuDeviceCache::new();
        for out in GpuDevices::outputs() {
            let dev = devices.get(out.adapter_luid).expect("gpu device");
            let mut wgc = WgcCapture::start(
                &dev,
                HMONITOR(out.monitor as *mut std::ffi::c_void),
                0,
                gate.as_ref(),
            )
            .expect("WgcCapture::start");
            println!(
                "output {} ({}x{}) dirty_supported={}",
                out.index, out.width, out.height, wgc.dirty_supported
            );
            let mut frames = 0;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while frames < 5 && std::time::Instant::now() < deadline {
                if let Some(f) = wgc.next_frame().expect("next_frame") {
                    assert_eq!((out.width, out.height), f.content);
                    frames += 1;
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            assert!(frames >= 1, "expected frames on output {}", out.index);
        }
    }
    gate.stop();
    if ro {
        // SAFETY: paired with the successful RoInitialize call in `wgc_captures_each_monitor`.
        unsafe { RoUninitialize() };
    }
}

#[test]
fn governor_set_limits_changes_budget() {
    let _why = br_testwhy::why!("documented: EncodeGovernor::set_limits updates 10 s and 60 s CPU caps when performance mode changes (0eacca9 F2, agents.md 3.2)");
    let clock = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
    let clk = clock.clone();
    let mut gov = TestGov::new(
        move || clk.load(std::sync::atomic::Ordering::Acquire),
        4,
        |_x: &mut i32, _| 100.0,
        |_, _| {},
        [100.0, 50.0, 20.0, 20.0],
    );
    let init60 = gov.limit60_ms();
    gov.set_limits(Some(2.0), Some(3.0), 4);
    assert!((gov.limit60_ms() - init60 * 2.0).abs() < 1e-6);
    assert!((gov.limit10_ms() - (3.0 / 100.0 * 4.0 * 10_000.0)).abs() < 1e-6);
}

#[test]
fn governor_no_cap_never_drops_for_budget() {
    let _why = br_testwhy::why!("documented: Full Steam uncapped limits (None) keep EncodeGovernor at Normal with zero budget drops or WebP fallbacks (0eacca9 F2, agents.md 3.2)");
    let clock = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
    let clk = clock.clone();
    let encoded = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let enc_c = encoded.clone();
    let mut gov = TestGov::new(
        move || clk.load(std::sync::atomic::Ordering::Acquire),
        4,
        move |_x: &mut i32, lvl| {
            assert_eq!(EncodeLevel::Normal, lvl);
            enc_c.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            5_000.0
        },
        |_, _| panic!("must not drop under no cap"),
        [5_000.0, 2_500.0, 500.0, 500.0],
    );
    gov.set_limits(None, None, 4);
    for i in 0..20 {
        gov.offer(i);
    }
    assert_eq!(20, encoded.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(0, gov.dropped);
    assert_eq!(0, gov.webp_fallbacks);
}

#[test]
fn wgc_failure_latch_retries_after_a_minute_a5() {
    let _why = br_testwhy::why!("A-5 (3a092b8): a transient non-border WGC start failure latched permanently on hybrid PCs; wgc_retry_due must retry after 60 s (WGC_RETRY_MS)");
    assert!(!OutputCapture::wgc_retry_due(10_000, 0));
    assert!(!OutputCapture::wgc_retry_due(69_999, 10_000));
    assert!(OutputCapture::wgc_retry_due(70_000, 10_000));
}

#[test]
fn near_duplicates_are_dropped_only_while_indexing_is_behind() {
    let _why = br_testwhy::why!("documented: CapturePolicy::drop_while_behind sheds low-change Change/Hash captures only when indexing lags, always keeping switches, triggers, and big changes (de2aed1, System Capabilities.md)");
    use br_agent::capture::change_map::{CapturePolicy, ChangeResult, KeepReason};
    let small = ChangeResult {
        changed_percent: 3.0,
        text_percent: 1.0,
        score: 8.0,
        comparable: true,
    };
    let big = ChangeResult { score: 40.0, ..small };
    assert!(CapturePolicy::drop_while_behind(KeepReason::Change, small, true));
    assert!(CapturePolicy::drop_while_behind(KeepReason::Hash, small, true));
    assert!(!CapturePolicy::drop_while_behind(KeepReason::Change, small, false), "kept when indexing keeps up");
    assert!(!CapturePolicy::drop_while_behind(KeepReason::Change, big, true), "a big change is kept");
    for r in [KeepReason::Switch, KeepReason::First, KeepReason::Force, KeepReason::Trigger] {
        assert!(!CapturePolicy::drop_while_behind(r, small, true), "{r:?} is always kept");
    }
    let first = ChangeResult { comparable: false, ..small };
    assert!(!CapturePolicy::drop_while_behind(KeepReason::Change, first, true));
}
