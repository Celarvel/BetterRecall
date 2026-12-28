// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! OCR rows of the device benchmark: timing, memory delta and the text image they read.

use std::cell::Cell;
use std::time::Instant;

use br_contracts::OcrBenchRow;
use br_contracts::model_pick::{MAX_CHAR_ERROR, char_error_rate};
use br_contracts::ocr_models::{OcrModel, OcrPrecision};

use crate::models::image_pipeline::RgbImage;

pub const OCR_BENCH_RUNS: usize = 3;
pub const OCR_SLOW_WARMUP_MS: f64 = 4_000.0;
pub const OCR_TOO_SLOW_FACTOR: f64 = 10.0;
pub const OCR_TOO_SLOW: &str = "too slow, runs skipped";
pub const OCR_BENCH_FONT_PX: i32 = 18;
pub const OCR_SMALL_FONT_PX: i32 = 12;
pub const OCR_SCREEN_FONT_PX: i32 = 16;
pub const OCR_SCREEN_ROWS: usize = 35;
pub const OCR_JPEG_QUALITY: u8 = 60;
pub const OCR_BENCH_DEVICES: [&str; 4] = ["cpu", "igpu", "gpu", "npu"];
pub const AMD_REFERENCE_MAX_CHAR_ERROR: f64 = 0.02;
pub const NO_CPU_REFERENCE: &str = "no CPU reference to check against";

pub enum OcrBenchLoad {
    Absent,
    Failed(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct OcrBenchId {
    pub model: Option<String>,
    pub precision: Option<String>,
    pub device: String,
}

pub trait OcrBenchTarget {
    fn load(&mut self) -> Result<OcrBenchId, OcrBenchLoad>;
    fn read(&mut self, img: &RgbImage) -> Result<String, String>;
    fn cpu_reference(&self) -> Option<Option<String>> {
        None
    }
    fn first_read(&mut self, _text: &str) {}
}

pub fn reference_check(reference: Option<&str>, got: &str) -> Result<(), String> {
    let Some(reference) = reference else {
        return Err(NO_CPU_REFERENCE.to_string());
    };
    let cer = char_error_rate(reference, got);
    if cer > AMD_REFERENCE_MAX_CHAR_ERROR {
        return Err(format!("CPU reference check failed: {:.0} % character error", cer * 100.0));
    }
    Ok(())
}

pub struct OcrBenchInput<'a> {
    pub samples: &'a [RgbImage],
    pub expected: Option<&'a str>,
    pub private_mb: &'a dyn Fn() -> i64,
    pub headroom_ok: &'a dyn Fn() -> bool,
    pub best_ms: &'a Cell<Option<f64>>,
}

pub fn languages_covered(codes: &[String], supports: impl Fn(&str) -> bool) -> bool {
    !codes.is_empty() && codes.iter().all(|c| supports(c))
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub fn measure(
    engine: &str,
    languages_covered: bool,
    target: &mut dyn OcrBenchTarget,
    input: &OcrBenchInput<'_>,
) -> Option<OcrBenchRow> {
    let private_mb = input.private_mb;
    let (first, rest) = input.samples.split_first()?;
    let failed = |id: OcrBenchId, e: String| OcrBenchRow {
        engine: engine.to_string(),
        model: id.model,
        precision: id.precision,
        device: id.device,
        ms: 0.0,
        mem_mb: None,
        ok: false,
        error: Some(e),
        languages_covered,
        meets_target: false,
        picked: false,
        advised: false,
    };
    let before = crate::memory::bench_before(private_mb());
    let id = match target.load() {
        Ok(v) => v,
        Err(OcrBenchLoad::Absent) => return None,
        Err(OcrBenchLoad::Failed(e)) => return Some(failed(OcrBenchId::default(), e)),
    };
    let mem_since_load = || {
        let after = private_mb();
        (before > 0 && after > 0).then(|| (after - before).max(0) as f64)
    };
    if !(input.headroom_ok)() {
        return Some(failed(id, "not enough free memory".to_string()));
    }
    let warm = Instant::now();
    let text = match target.read(first) {
        Ok(t) => t,
        Err(e) => return Some(failed(id, e)),
    };
    let first_ms = warm.elapsed().as_secs_f64() * 1000.0;
    if let Some(want) = input.expected {
        let cer = char_error_rate(want, &text);
        if cer > MAX_CHAR_ERROR {
            return Some(failed(id, format!("text check failed: {:.0} % character error", cer * 100.0)));
        }
    }
    if let Some(reference) = target.cpu_reference()
        && let Err(e) = reference_check(reference.as_deref(), &text)
    {
        return Some(failed(id, e));
    }
    target.first_read(&text);
    if input.best_ms.get().is_some_and(|best| first_ms > best * OCR_TOO_SLOW_FACTOR) {
        return Some(row_too_slow(engine, &id, first_ms, mem_since_load(), languages_covered));
    }
    let mut warm_ms = first_ms;
    for (k, img) in rest.iter().enumerate() {
        let t = Instant::now();
        if let Err(e) = target.read(img) {
            return Some(failed(id, e));
        }
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        warm_ms = if k == 0 { ms } else { warm_ms.max(ms) };
    }
    let row = |ms: f64, error: Option<String>| OcrBenchRow {
        engine: engine.to_string(),
        model: id.model.clone(),
        precision: id.precision.clone(),
        device: id.device.clone(),
        ms: round1(ms),
        mem_mb: mem_since_load(),
        ok: true,
        error,
        languages_covered,
        meets_target: false,
        picked: false,
        advised: false,
    };
    if input.best_ms.get().is_some_and(|best| warm_ms > best * OCR_TOO_SLOW_FACTOR) {
        return Some(row(warm_ms, Some(OCR_TOO_SLOW.to_string())));
    }
    let runs = if warm_ms > OCR_SLOW_WARMUP_MS { 1 } else { OCR_BENCH_RUNS };
    let mut times: Vec<Vec<f64>> = vec![Vec::with_capacity(runs); input.samples.len()];
    for _ in 0..runs {
        for (k, img) in input.samples.iter().enumerate() {
            let t = Instant::now();
            if let Err(e) = target.read(img) {
                return Some(failed(id, e));
            }
            times[k].push(t.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let ms = times.into_iter().map(median).fold(0.0, f64::max);
    if input.best_ms.get().is_none_or(|best| ms < best) {
        input.best_ms.set(Some(ms));
    }
    Some(row(ms, None))
}

fn row_too_slow(engine: &str, id: &OcrBenchId, first_ms: f64, mem_mb: Option<f64>, languages_covered: bool) -> OcrBenchRow {
    OcrBenchRow {
        engine: engine.to_string(),
        model: id.model.clone(),
        precision: id.precision.clone(),
        device: id.device.clone(),
        ms: round1(first_ms),
        mem_mb,
        ok: true,
        error: Some(OCR_TOO_SLOW.to_string()),
        languages_covered,
        meets_target: false,
        picked: false,
        advised: false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrCandidate {
    pub device: &'static str,
    pub model: OcrModel,
    pub precision: OcrPrecision,
}

pub fn candidates(installed: impl Fn(&str) -> bool) -> Vec<OcrCandidate> {
    let mut out = Vec::new();
    for device in OCR_BENCH_DEVICES {
        for model in [OcrModel::Lite, OcrModel::Medium] {
            for &precision in model.precisions().iter().rev() {
                let cpu = device == "cpu";
                if (!cpu && precision.cpu_only()) || (cpu && precision == OcrPrecision::Fp16) {
                    continue;
                }
                if installed(model.file(precision)) {
                    out.push(OcrCandidate {
                        device,
                        model,
                        precision,
                    });
                }
            }
        }
    }
    out
}

pub fn expected_text() -> String {
    let mut parts: Vec<&str> = Vec::new();
    for (row, line) in BENCH_LINES.iter().enumerate() {
        parts.push(line);
        if row % 2 == 0 {
            parts.push(&line[..line.char_indices().nth(40).map_or(line.len(), |(i, _)| i)]);
        }
    }
    parts.join(" ")
}

const BENCH_LINES: [&str; 12] = [
    "Quarterly report - Revenue by region and product line",
    "North America      1,284,500      12.4%      Q3 2026",
    "Europe and Middle East      948,210      8.1%      Q3 2026",
    "Meeting notes: review the invoice for order #48213 before Friday",
    "From: Anna Nguyen <anna@example.com>   Subject: Draft contract v3",
    "Settings > Privacy & Security > Explicit images > Filter level",
    "Open the shared folder and copy the April photos to the backup drive",
    "The quick brown fox jumps over the lazy dog 0123456789",
    "Search results for \"budget spreadsheet\" in Documents and Downloads",
    "Tuesday, 9 December 2026   10:42   Battery 81%   Wi-Fi connected",
    "Ship the 0.4.6 build after the Optiplex run and the sandbox sweep",
    "Total due: 2,450.00 USD   Payment terms: 30 days   Account 7781",
];

pub fn ocr_bench_samples() -> Option<Vec<RgbImage>> {
    let main = ocr_bench_image_px(OCR_BENCH_FONT_PX)?;
    let mut out = vec![main];
    out.extend(ocr_bench_image_px(OCR_SMALL_FONT_PX));
    out.extend(jpeg_roundtrip(&out[0], OCR_JPEG_QUALITY));
    out.extend(ocr_bench_screen());
    Some(out)
}

pub fn jpeg_roundtrip(img: &RgbImage, quality: u8) -> Option<RgbImage> {
    let w = u32::try_from(img.width).ok()?;
    let h = u32::try_from(img.height).ok()?;
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality)
        .encode(&img.rgb, w, h, image::ExtendedColorType::Rgb8)
        .ok()?;
    let decoded = image::load_from_memory_with_format(&buf, image::ImageFormat::Jpeg)
        .ok()?
        .to_rgb8();
    Some(RgbImage {
        width: img.width,
        height: img.height,
        rgb: decoded.into_raw(),
    })
}

pub fn ocr_bench_image() -> Option<RgbImage> {
    ocr_bench_image_px(OCR_BENCH_FONT_PX)
}

pub fn ocr_bench_image_px(font_px: i32) -> Option<RgbImage> {
    let mut items = Vec::new();
    for (row, line) in BENCH_LINES.iter().enumerate() {
        let y = 24 + row as i32 * 56;
        items.push((32, y, line.to_string()));
        if row % 2 == 0 {
            items.push((700, y + 24, line.chars().take(40).collect()));
        }
    }
    render_text(1280, 720, font_px, &items)
}

pub fn ocr_bench_screen() -> Option<RgbImage> {
    let n = BENCH_LINES.len();
    let mut items = Vec::new();
    for row in 0..OCR_SCREEN_ROWS {
        let y = 16 + row as i32 * 30;
        let a = BENCH_LINES[row % n];
        let b = BENCH_LINES[(row * 5 + 3) % n];
        if row % 3 == 0 {
            items.push((24, y, format!("{a}   {b}")));
        } else {
            items.push((24, y, a.to_string()));
            items.push((1180, y, b.chars().take(44).collect()));
        }
    }
    render_text(1920, 1080, OCR_SCREEN_FONT_PX, &items)
}

fn render_text(w: i32, h: i32, font_px: i32, items: &[(i32, i32, String)]) -> Option<RgbImage> {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::{
        ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, FF_SWISS, FW_NORMAL, GdiFlush, HBITMAP, HDC,
        HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, PatBlt, SelectObject, SetBkMode, SetTextColor,
        TRANSPARENT, TextOutW, WHITENESS,
    };
    use windows::core::w;

    struct Gdi {
        hdc: HDC,
        old_bmp: HGDIOBJ,
        hbmp: HBITMAP,
        old_font: HGDIOBJ,
        hfont: HFONT,
    }

    impl Drop for Gdi {
        fn drop(&mut self) {
            // SAFETY: Gdi exclusively owns hdc, hbmp, and hfont and restores previous selections before deleting them on the same thread.
            unsafe {
                if !self.old_font.is_invalid() {
                    SelectObject(self.hdc, self.old_font);
                }
                if !self.hfont.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.hfont.0));
                }
                if !self.old_bmp.is_invalid() {
                    SelectObject(self.hdc, self.old_bmp);
                }
                if !self.hbmp.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
                }
                if !self.hdc.is_invalid() {
                    let _ = DeleteDC(self.hdc);
                }
            }
        }
    }

    // SAFETY: GDI DC, 32-bpp DIB section (w * h * 4 bytes), and font are created on this thread, guarded by _gdi, and flushed before reading bits.
    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(hdc);
            return None;
        };
        let old_bmp = SelectObject(hdc, HGDIOBJ(hbmp.0));
        let hfont = CreateFontW(
            -font_px,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Segoe UI"),
        );
        let old_font = SelectObject(hdc, HGDIOBJ(hfont.0));
        let _gdi = Gdi {
            hdc,
            old_bmp,
            hbmp,
            old_font,
            hfont,
        };
        if bits.is_null() {
            return None;
        }
        let _ = PatBlt(hdc, 0, 0, w, h, WHITENESS);
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(0x0020_2020));
        for (x, y, line) in items {
            let wide: Vec<u16> = line.encode_utf16().collect();
            let _ = TextOutW(hdc, *x, *y, &wide);
        }
        let _ = GdiFlush();
        let n = (w * h) as usize;
        let px = std::slice::from_raw_parts(bits.cast::<u8>(), n * 4);
        let mut rgb = vec![0u8; n * 3];
        for i in 0..n {
            rgb[i * 3] = px[i * 4 + 2];
            rgb[i * 3 + 1] = px[i * 4 + 1];
            rgb[i * 3 + 2] = px[i * 4];
        }
        Some(RgbImage {
            width: w,
            height: h,
            rgb,
        })
    }
}
