// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Stage A5 tests: dHash, ChangeMap, CapturePolicy, DedupFilter, OutputRotation, GpuDeviceCache,
//! DuplicationBackoff, EncodeGovernor, ImageCodec, AvifWriter, MonitorSelection, ChangeGate,
//! Thumbnailer / ByteLruCache, and Sweep3K.

mod common;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use br_agent::capture::{
    Av1, AvifWriter, CapturePolicy, ChangeGate, ChangeMap, ChangeResult, DHash, DedupFilter,
    EncodeGovernor, EncodeLevel, GpuDeviceCache, GpuDevices, ImageCodec, KeepReason,
    KeyframeEncoder, KeyframeRequest, MonitorPin, MonitorSelection, OutputCapture, OutputInfo,
    OutputRotation, VideoScaler, VideoScalerError, VideoScalerParams,
};
use br_agent::codecs::Avif;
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

// ---------------- CaptureLogicTests: DHashTests ----------------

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

// ---------------- CaptureRecoveryTests: OutputRotationTests + GpuDeviceRecoveryTests ----------------

#[test]
fn degrees_from_dxgi() {
    assert_eq!(0, OutputRotation::degrees(DXGI_MODE_ROTATION_UNSPECIFIED));
    assert_eq!(0, OutputRotation::degrees(DXGI_MODE_ROTATION_IDENTITY));
    assert_eq!(90, OutputRotation::degrees(DXGI_MODE_ROTATION_ROTATE90));
    assert_eq!(180, OutputRotation::degrees(DXGI_MODE_ROTATION_ROTATE180));
    assert_eq!(270, OutputRotation::degrees(DXGI_MODE_ROTATION_ROTATE270));
}

#[test]
fn sizes_swap_for_quarter_turns() {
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
    unsafe { dev.device.CreateTexture2D(&desc, None, Some(&mut src)) }.unwrap();
    let src = src.unwrap();
    let src_res: ID3D11Resource = src.cast().unwrap();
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
        unsafe { dev.context.Map(&st_res, 0, D3D11_MAP_READ, 0, Some(&mut m)) }.unwrap();
        for (tx, ty) in [
            (w / 4, h / 4),
            (3 * w / 4, h / 4),
            (w / 4, 3 * h / 4),
            (3 * w / 4, 3 * h / 4),
        ] {
            let (dx, dy) = OutputRotation::texture_pixel_to_desktop(tx, ty, w, h, deg);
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
        unsafe { dev.context.Unmap(&st_res, 0) };
    }
}

#[test]
fn device_disposed_by_another_output_is_reported_gone_without_throwing() {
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

// ---------------- DuplicationBackoffT3Tests ----------------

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
    assert!(OutputCapture::barren(0, 5));
    assert!(OutputCapture::barren(0, 255));
    assert!(!OutputCapture::barren(1, 5));
    assert!(!OutputCapture::barren(0, OutputCapture::BARREN_MS));
    assert!(!OutputCapture::barren(1200, 3_600_000));
}

#[test]
fn retry_waits_one_second_after_the_last_try_and_for_the_backoff() {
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
    let ups = t3_ups(1, 300, 10, true);
    let gaps: Vec<i64> = ups.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(!gaps.is_empty());
    for g in gaps {
        assert!((1000..=1500).contains(&g));
    }
}

#[test]
fn a_frame_resets_the_backoff() {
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

// ---------------- EncodeGovernorTests ----------------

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

struct GovHarness {
    clock: Arc<Mutex<i64>>,
    encodes: Arc<Mutex<Vec<EncodeRecord>>>,
    gov: EncodeGovernor<GovItem>,
}

impl GovHarness {
    fn new(costs: [f64; 4], initial: Option<[f64; 4]>, procs: usize) -> Self {
        let clock = Arc::new(Mutex::new(0i64));
        let encodes = Arc::new(Mutex::new(Vec::new()));
        let c1 = clock.clone();
        let c2 = clock.clone();
        let e1 = encodes.clone();
        let gov = EncodeGovernor::new(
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
    let gov20 = EncodeGovernor::<GovItem>::new(|| 0, 20, |_, _| 0.0, |_, _| {}, [10.0; 4]);
    assert_eq!(3000.0, gov20.limit10_ms());
    assert_eq!(12000.0, gov20.limit60_ms());

    let gov8 = EncodeGovernor::<GovItem>::new(|| 0, 8, |_, _| 0.0, |_, _| {}, [10.0; 4]);
    assert_eq!(1200.0, gov8.limit10_ms());
    assert_eq!(4800.0, gov8.limit60_ms());
}

#[test]
fn light_load_stays_at_normal() {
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
    let clock = Arc::new(Mutex::new(0i64));
    let last_offered = Arc::new(Mutex::new(0i32));
    let violations = Arc::new(Mutex::new(Vec::<(i32, i32)>::new()));
    let drops = Arc::new(Mutex::new(0usize));
    let costs = [800.0, 600.0, 500.0, 400.0];
    let c1 = clock.clone();
    let lo1 = last_offered.clone();
    let v1 = violations.clone();
    let d1 = drops.clone();
    let mut gov = EncodeGovernor::new(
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

// ---------------- SmartCaptureTests: ChangeMapTests + ImageCodecTests ----------------

#[test]
fn identical_frames_score_zero_and_size_change_is_first() {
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
fn flat_area_change_scores_its_share_of_the_screen() {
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
    let (w, h) = (1280, 720);
    let mut a = screen_flat(w, h, 240);
    screen_gradient(&mut a, w, 0, 0, 640, 360);
    let m = ChangeMap::compute(&a, w, h, w * 4).unwrap();
    assert!(!m.text.contains(&true));
}

#[test]
fn clear_zeroes_the_map() {
    let a = screen_flat(1280, 720, 240);
    let mut m = ChangeMap::compute(&a, 1280, 720, 1280 * 4).unwrap();
    m.clear();
    assert!(m.means.iter().all(|&b| b == 0));
}

#[test]
fn policy_table() {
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
        bench: false,
        foreground: false,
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
    let (w, h) = (640, 360);
    let px = screen_ui(w, h);
    for (format, mime) in [
        ("avif", "image/avif"),
        ("jxl", "image/jxl"),
        ("webp", "image/webp"),
        ("jpeg", "image/jpeg"),
    ] {
        assert_eq!(format, ImageCodec::resolve(format));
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
    let (w, h) = (640, 360);
    let px = screen_ui(w, h);
    for format in ["avif", "jxl"] {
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
    let store = FakeStore::new();
    let (w, h) = (640, 360);
    let px = screen_ui(w, h);
    let avif = unsafe { ImageCodec::encode_bgra(px.as_ptr(), w, h, w * 4, "avif", 75) }.unwrap();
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
    assert_eq!("image/webp", ui.mime);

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

// ---------------- AvifWriterTests ----------------

fn mdat_payload(file: &[u8]) -> &[u8] {
    let mut pos = 0usize;
    while pos + 8 <= file.len() {
        let len = u32::from_be_bytes(file[pos..pos + 4].try_into().unwrap()) as usize;
        if &file[pos + 4..pos + 8] == b"mdat" {
            return &file[pos + 8..pos + len];
        }
        pos += len;
    }
    panic!("no mdat");
}

fn has_box(file: &[u8], tag: &[u8]) -> bool {
    file.windows(tag.len()).any(|w| w == tag)
}

#[test]
fn writer_wraps_av1_obus_into_a_decodable_avif() {
    if !Avif::try_load() {
        return;
    }
    let (w, h) = (640, 360);
    let px = screen_ui(w, h);
    let reference =
        unsafe { ImageCodec::encode_bgra(px.as_ptr(), w, h, w * 4, "avif", 75) }.unwrap();
    let mut tu = Vec::new();
    tu.extend_from_slice(&[0x12, 0x00]); // temporal delimiter
    tu.extend_from_slice(mdat_payload(&reference));
    tu.extend_from_slice(&[0x7A, 0x02, 0xAA, 0xBB]); // padding

    let avif = AvifWriter::write(&tu, w, h).expect("AvifWriter::write");
    assert_eq!(b"ftyp", &avif[4..8]);
    for tag in [
        b"avif".as_slice(),
        b"hdlr",
        b"pict",
        b"pitm",
        b"iloc",
        b"iinf",
        b"infe",
        b"av01",
        b"ispe",
        b"av1C",
        b"pixi",
        b"colr",
        b"nclx",
        b"ipma",
        b"mdat",
    ] {
        assert!(has_box(&avif, tag), "missing box {}", String::from_utf8_lossy(tag));
    }
    assert!(!has_box(&avif, b"clap"));
    let mut expected = vec![0u8; tu.len()];
    let n = Av1::strip_for_mp4(&tu, &mut expected).unwrap();
    assert_eq!(&expected[..n], mdat_payload(&avif));
    assert!(
        !Av1::split(mdat_payload(&avif))
            .unwrap()
            .iter()
            .any(|o| matches!(o.obu_type, 2 | 15))
    );

    let (dec, dw, dh) = ImageCodec::decode_bgra(&avif, "image/avif").unwrap();
    assert_eq!((w, h), (dw, dh));
    let mad = mean_abs_diff(&px, &dec);
    assert!(mad < 12.0, "mad {mad:.2}");
}

#[test]
fn writer_rejects_units_without_a_sequence_header_or_larger_pictures() {
    assert!(AvifWriter::write(&[0x12, 0x00], 64, 64).is_none());
    if !Avif::try_load() {
        return;
    }
    let px = screen_ui(128, 128);
    let reference =
        unsafe { ImageCodec::encode_bgra(px.as_ptr(), 128, 128, 512, "avif", 75) }.unwrap();
    assert!(AvifWriter::write(mdat_payload(&reference), 130, 128).is_none());
    let cropped = AvifWriter::write(mdat_payload(&reference), 126, 120).expect("cropped");
    assert!(has_box(&cropped, b"clap"));
}

// ---------------- ReliabilitySweep2Tests (A8, A12, A19) ----------------

#[test]
fn sample_grab_does_not_reset_the_keyframe_gate() {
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
fn monitor_selection_empty_means_all_and_old_values_read_as_indices() {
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
fn sample_encodes_are_deferred_when_the_budget_is_spent() {
    let clock = Arc::new(Mutex::new(0i64));
    let c1 = clock.clone();
    let mut g = EncodeGovernor::<()>::new(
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
    let mut g = EncodeGovernor::<()>::new(|| 0, 4, |_, _| 10.0, |_, _| {}, [500.0, 500.0, 500.0, 5.0]);
    g.offer(());
    assert_eq!(1, g.waiting());
    assert!(!g.try_admit_sample());
}

// ---------------- ServiceTests: ThumbnailCacheTests ----------------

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

// ---------------- Sweep3KTests ----------------

#[test]
fn one_slow_encode_does_not_disable_a_level_for_good() {
    let clock = Arc::new(Mutex::new(0i64));
    let c1 = clock.clone();
    let costs = Arc::new(Mutex::new(VecDeque::from([1500.0])));
    let cs = costs.clone();
    let mut g = EncodeGovernor::<()>::new(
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
    let clock = Arc::new(Mutex::new(0i64));
    let c1 = clock.clone();
    let mut g = EncodeGovernor::<()>::new(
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
fn same_sizes_and_rotation_reuse_the_frames() {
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

// Sweep 12 V14: duplications that keep losing access before a frame make the output stalled;
// a frame clears it. Every third barren duplication in a row also gets a new GPU device.
#[test]
fn stall_streak_and_device_renewal() {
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

// Sweep 13 N10: an output whose duplication never comes up counts as stalled after 10 s, gets
// its own warning when the other outputs run, and does not raise the replay-text warning alone.
#[test]
fn output_that_never_comes_up_is_stalled_not_text_unchecked() {
    assert!(!OutputCapture::down_stalled(0, 50_000));
    assert!(!OutputCapture::down_stalled(1_000, 10_999));
    assert!(OutputCapture::down_stalled(1_000, 11_000));

    use br_agent::capture::CaptureService;
    assert!(CaptureService::some_stalled(&[false, true]));
    assert!(!CaptureService::some_stalled(&[true, true]));
    assert!(!CaptureService::some_stalled(&[false, false]));
    assert!(!CaptureService::some_stalled(&[]));

    // Only the stalled output is unchecked: no text warning (it has its own).
    assert!(!CaptureService::text_warning_applies(&[1], &[1]));
    // A running output is unchecked too: the text warning stays.
    assert!(CaptureService::text_warning_applies(&[0, 1], &[1]));
    // Nothing tracked yet keeps the warning (masks stay closed).
    assert!(CaptureService::text_warning_applies(&[], &[1]));
}

/// 0.4.4 hotfix3 (main PC): the Windows Hello prompt is a denied process. Capture skipped the
/// screen it was on, which then had no text read, and the replay-text warning came on 36 s after
/// Unlock although every read worked.
#[test]
fn guard_held_monitors_follow_the_denied_window() {
    use br_agent::capture::CaptureService;
    let mons = [(0, Some(true)), (1, Some(false)), (2, None)];
    // Hello prompt on screen 0 (denial with mask refresh): screen 0 and the one with no guard
    // entry are held; screen 1 still gets its masks refreshed.
    assert_eq!(vec![0, 2], CaptureService::guard_held_monitors(false, true, &mons));
    // Any other denial (display affinity, session locked): every screen is held.
    assert_eq!(vec![0, 1, 2], CaptureService::guard_held_monitors(false, false, &mons));
    // Allowed: only a screen showing a denied window (or with no entry) is held.
    assert_eq!(vec![0, 2], CaptureService::guard_held_monitors(true, false, &mons));
    let free = [(0, Some(false)), (1, Some(false))];
    assert!(CaptureService::guard_held_monitors(true, false, &free).is_empty());
    // The warning skips held screens like stalled ones.
    assert!(!CaptureService::text_warning_applies(&[0], &[0]));
}

/// 0.4.4 item 2 (main PC, three screens): a still screen with unchecked text masks gets a forced
/// sample, so "nothing changed" cannot keep the replay text warning on for good.
#[test]
fn unchecked_still_screen_sample_is_forced_item2() {
    use br_agent::capture::CaptureService;
    // Replay sample tick, screen unchecked: forced past the change gate.
    assert!(CaptureService::sample_forced(false, true, true));
    // Checked screen: the change gate decides as before.
    assert!(!CaptureService::sample_forced(false, true, false));
    // A keyframe-only tick is not forced for text masks.
    assert!(!CaptureService::sample_forced(false, false, true));
    // An explicit force stays forced.
    assert!(CaptureService::sample_forced(true, false, false));
}

/// Real user report (one screen, 0.4.3-beta): the replay text warning showed while OCR worked,
/// because the idle-stopped OCR worker's restart counted toward the 5 s warning delay.
#[test]
fn starting_ocr_worker_gets_a_grace_period_before_the_text_warning() {
    use br_agent::capture::CaptureService;
    assert!(CaptureService::text_warning_due(5_000, false, false), "reads failing: 5 s as before");
    assert!(!CaptureService::text_warning_due(4_999, false, false));
    assert!(!CaptureService::text_warning_due(30_000, true, false), "model still loading");
    assert!(CaptureService::text_warning_due(90_000, true, false), "a start that hangs still warns");
    // 0.4.4 hotfix2: reads succeed but one waits behind Whisper: slow, not broken.
    assert!(!CaptureService::text_warning_due(29_999, false, true));
    assert!(CaptureService::text_warning_due(30_000, false, true), "a screen never read still warns");
}

// ---------------- 0.4.6 P9: replay_text_step hysteresis and reason transitions ----------------

#[test]
fn replay_text_behind_waits_60s() {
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

// 0.4.6 C1: capture failures log one error per down episode, then debug at most once a minute.
#[test]
fn down_log_errors_once_per_episode_then_debug_per_minute() {
    use br_agent::capture::DownLog;
    let t0 = 1_000_000;
    assert_eq!(OutputCapture::down_log(true, true, 0, 0, t0), DownLog::Error);
    // Next tries in the same episode: silent until a minute passed since the error line.
    assert_eq!(OutputCapture::down_log(false, false, t0, t0, t0 + 1000), DownLog::Silent);
    assert_eq!(OutputCapture::down_log(false, false, t0, t0, t0 + 59_999), DownLog::Silent);
    assert_eq!(OutputCapture::down_log(false, false, t0, t0, t0 + 60_000), DownLog::Debug);
    let d = t0 + 60_000;
    assert_eq!(OutputCapture::down_log(false, false, t0, d, d + 30_000), DownLog::Silent);
    assert_eq!(OutputCapture::down_log(false, false, t0, d, d + 60_000), DownLog::Debug);
    // Never an error again in a long episode with one reason.
    assert_eq!(
        OutputCapture::down_log(false, false, t0, d, t0 + 3_600_000),
        DownLog::Debug
    );
}

#[test]
fn down_log_errors_again_on_reason_change() {
    use br_agent::capture::DownLog;
    let t0 = 1_000_000;
    assert_eq!(OutputCapture::down_log(false, true, t0, t0, t0 + 60_000), DownLog::Error);
    // A reason change right after an error line is held to the one-minute pace.
    assert_eq!(OutputCapture::down_log(false, true, t0, t0, t0 + 1_000), DownLog::Silent);
}

#[test]
fn down_log_caps_flapping_errors_at_ten_minutes() {
    use br_agent::capture::DownLog;
    let t0 = 1_000_000;
    // Up, then down again with the same reason: no second error within 10 minutes.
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
    ] {
        assert_eq!(DownReason::from_u8(r as u8), r);
    }
    assert_eq!(OutputCapture::backend_label(1), "duplication");
    assert_eq!(OutputCapture::backend_label(0), "none");
}

#[test]
fn stall_code_hybrid_only_when_display_adapter_differs() {
    use br_agent::capture::{CaptureService, DownReason};
    let unsupported = [DownReason::Unsupported];
    // The monitor is driven by the iGPU, BetterRecall's device is on the dGPU.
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

// 0.4.6 C1 harness (main PC, 3 GPUs): DXGI-listed adapter vs the adapter that drives the monitor.
#[test]
#[ignore = "hardware harness: prints adapters per output"]
fn display_adapter_luid_matches_dxgi_output_adapter() {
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

// ---------------- 0.4.6 C5: bounded capture stop ----------------

#[test]
fn stop_returns_within_limit_when_capture_loop_never_returns() {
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

// ---------------- 0.4.6 C4: RDP rescan, geometry drift, zero outputs ----------------

#[test]
fn rescan_due_after_three_gone_tries() {
    use br_agent::capture::DownReason;
    assert!(!OutputCapture::rescan_due(DownReason::OutputGone, 2));
    assert!(OutputCapture::rescan_due(DownReason::OutputGone, 3));
    assert!(!OutputCapture::rescan_due(DownReason::AdapterGone, 2));
    assert!(OutputCapture::rescan_due(DownReason::AdapterGone, 3));
}

#[test]
fn rescan_not_due_for_unsupported_or_hr() {
    use br_agent::capture::DownReason;
    assert!(!OutputCapture::rescan_due(DownReason::Unsupported, 10));
    assert!(!OutputCapture::rescan_due(DownReason::Hr, 10));
    assert!(!OutputCapture::rescan_due(DownReason::AccessDenied, 10));
}

#[test]
fn geometry_drift_detects_new_desktop_size() {
    assert!(OutputCapture::geometry_drift((1920, 1080), (1280, 1024)));
    assert!(OutputCapture::geometry_drift((1920, 1080), (1920, 1200)));
}

#[test]
fn geometry_drift_ignores_rotation_equal_sizes() {
    assert!(!OutputCapture::geometry_drift((1080, 1920), (1080, 1920)));
    assert!(!OutputCapture::geometry_drift((1920, 1080), (1920, 1080)));
}

#[test]
fn nothing_to_capture_after_stall_ms_with_zero_outputs() {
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

    // Inside the 5 s backoff window, another rescan flag does not rebuild yet.
    out.set_needs_rescan_for_test(true);
    cs.tick_rescan_at(14_999);
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert_eq!(1, rebuilds.load(Ordering::Acquire));

    // At 5 s elapsed, the pending rescan fires.
    cs.tick_rescan_at(15_000);
    assert!(common::until(
        || rebuilds.load(Ordering::Acquire) == 2,
        std::time::Duration::from_secs(5)
    ));

    // Backoff resets once outputs are up (down_reason == None && !stalled); next rescan runs immediately.
    cs.tick_rescan_at(15_100);
    out.set_needs_rescan_for_test(true);
    cs.tick_rescan_at(15_200);
    assert!(common::until(
        || rebuilds.load(Ordering::Acquire) == 3,
        std::time::Duration::from_secs(5)
    ));
    cs.stop();
}

// 0.4.6 C2 (H1) hardware harness: lists adapters/outputs and tries DuplicateOutput on each pair.
#[test]
#[ignore = "hardware harness: tests DuplicateOutput on all (adapter, output) pairs"]
fn h1_duplicate_all_adapter_output_pairs() {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput1, IDXGIOutput5,
    };
    use windows::core::Interface;

    let devices = GpuDeviceCache::new();
    let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.expect("CreateDXGIFactory1");
    for out in GpuDevices::outputs() {
        println!(
            "output {} {} (listed 0x{:016X} '{}')",
            out.index, out.device_name, out.adapter_luid, out.adapter_name
        );
        let cands = GpuDevices::adapter_candidates(&out);
        for (cand, dx_out) in cands {
            if cand.software {
                continue;
            }
            let dev = devices.get(cand.luid);
            let res_str = match (dev, dx_out) {
                (Ok(d), Some(o)) => {
                    let r = if let Ok(o5) = o.cast::<IDXGIOutput5>() {
                        unsafe {
                            o5.DuplicateOutput1(&d.device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM])
                        }
                    } else {
                        o.cast::<IDXGIOutput1>()
                            .and_then(|o1| unsafe { o1.DuplicateOutput(&d.device) })
                    };
                    match r {
                        Ok(_) => "Ok".to_string(),
                        Err(e) => format!("Err(0x{:08X})", e.code().0 as u32),
                    }
                }
                (Err(e), _) => format!("DeviceErr({e})"),
                (_, None) => {
                    // Also test finding adapter's output handle directly via find_adapter
                    let _ = factory.clone();
                    "NoOutputOnAdapter".to_string()
                }
            };
            println!(
                "  candidate 0x{:016X} '{}' lists={} drives={} -> {}",
                cand.luid, cand.name, cand.lists_output, cand.drives_output, res_str
            );
        }
    }
}

// ---------------- 0.4.6 C6: per-reason guard skip counters in diagnostics ----------------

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
    // Allowed globally, missing per_monitor entry -> no-monitor-entry.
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
    // Allowed globally, denied window visible on monitor 0 -> denied-visible.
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
    use br_agent::guardrails::{GuardDecision, GuardReason, GuardSnapshot};
    use br_agent::seams::CaptureSubsystem;

    let (cs, _) = make_c6_test_capture_service();
    let empty_diag = cs.diagnostics().expect("diagnostics");
    assert!(empty_diag.contains("skipped_by_guard 0, bench-held 0"));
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
    assert!(diag.contains("skipped_by_guard 1 (deny-process 1), bench-held 0"));
    assert!(!diag.contains("session-locked"));
    assert!(!diag.contains("no-monitor-entry"));
    assert!(!diag.contains("denied-visible"));
    assert!(diag.contains("dropped: panic 0, device-changed 0, map-failed 0, rotation 0, bench-orphan 0"));
    cs.stop();
}

// ---------------- 0.4.6 C3 + Y2 (C3.B1-B8): WGC backend & borderless switch ----------------

fn c3_switch_input() -> br_agent::capture::SwitchInput {
    use br_agent::capture::{BackendKind, Borderless, SwitchInput};
    SwitchInput {
        kind: BackendKind::Duplication,
        unsupported_streak: 0,
        h1_exhausted: false,
        dup_up: false,
        up_ms: 0,
        frames_since_up: 0,
        wgc_supported: true,
        wgc_failed: false,
        borderless: Borderless::Allowed,
    }
}

#[test]
fn next_backend_switches_after_three_unsupported_with_h1_exhausted() {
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
    use br_agent::capture::{BackendKind, WGC_AFTER_UNSUPPORTED, next_backend};
    let mut i = c3_switch_input();
    i.unsupported_streak = WGC_AFTER_UNSUPPORTED + 5;
    i.h1_exhausted = false;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
}

#[test]
fn next_backend_switches_when_up_ten_seconds_without_first_frame() {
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
    use br_agent::capture::{BackendKind, WGC_AFTER_NO_FIRST_FRAME_MS, next_backend};
    let mut i = c3_switch_input();
    i.dup_up = true;
    i.frames_since_up = 1;
    i.up_ms = WGC_AFTER_NO_FIRST_FRAME_MS * 10;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
}

#[test]
fn next_backend_never_on_output_gone() {
    use br_agent::capture::{BackendKind, next_backend};
    // `OutputGone` resets `unsupported_streak` to 0 and keeps `dup_up = false`.
    let mut i = c3_switch_input();
    i.h1_exhausted = true;
    i.unsupported_streak = 0;
    assert_eq!(BackendKind::Duplication, next_backend(&i));
}

#[test]
fn next_backend_stays_duplication_when_wgc_failed_or_unsupported() {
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
    use br_agent::capture::{BackendKind, next_backend};
    let mut i = c3_switch_input();
    i.kind = BackendKind::Wgc;
    i.unsupported_streak = 0;
    i.dup_up = false;
    assert_eq!(BackendKind::Wgc, next_backend(&i));
}

#[test]
fn next_backend_needs_borderless_allowed() {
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

// 0.4.6 C3 hardware harness: tests borderless WGC capture on every monitor.
#[test]
#[ignore = "hardware harness: requires GPU and Windows screenshot borders consent"]
fn wgc_captures_each_monitor() {
    use br_agent::capture::{Borderless, BorderlessGate, WgcCapture};
    use windows::Win32::Graphics::Gdi::HMONITOR;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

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
        unsafe { RoUninitialize() };
    }
}

// 0.4.6 C3.B8 hardware harness: verifies unpackaged borderless behavior and consent signals.
#[test]
#[ignore = "hardware harness: interactive unpackaged borderless toggle verification"]
fn wgc_borderless_unpackaged() {
    use br_agent::capture::wgc_borderless::{api_present, read_consent_regs};
    use br_agent::capture::{Borderless, BorderlessGate, WgcCapture};
    use windows::Security::Authorization::AppCapabilityAccess::AppCapability;
    use windows::Win32::Graphics::Gdi::HMONITOR;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::core::HSTRING;

    let ro = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
    println!("api_present={}", api_present());
    println!("regs={:?}", read_consent_regs());
    if let Ok(cap) = AppCapability::Create(&HSTRING::from("graphicsCaptureWithoutBorder")) {
        println!("AppCapability::CheckAccess={:?}", cap.CheckAccess());
    }
    let gate = BorderlessGate::new(Arc::new(|| println!("gate wake fired")));
    let b = gate.evaluate();
    println!("BorderlessGate::evaluate={b:?}");
    if b == Borderless::Allowed
        && let Some(out) = GpuDevices::outputs().into_iter().next()
    {
        let devices = GpuDeviceCache::new();
        let dev = devices.get(out.adapter_luid).expect("gpu device");
        let _wgc = WgcCapture::start(
            &dev,
            HMONITOR(out.monitor as *mut std::ffi::c_void),
            0,
            gate.as_ref(),
        )
        .expect("WgcCapture::start");
        println!("started borderless session for 5 s; confirm no yellow border");
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
    gate.stop();
    if ro {
        unsafe { RoUninitialize() };
    }
}

#[test]
fn governor_set_limits_changes_budget() {
    let clock = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
    let clk = clock.clone();
    let mut gov = EncodeGovernor::new(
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
    let clock = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
    let clk = clock.clone();
    let encoded = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let enc_c = encoded.clone();
    let mut gov = EncodeGovernor::new(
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
