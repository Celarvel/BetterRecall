// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Per-step worker memory breakdown with real models (ignored by default).
//!
//! Run with:
//! - `BR_MEM_MODELS`: existing models root directory (not copied)
//! - `BR_MEM_DEVICE`: optional `inference.device` (default `auto`)
//! - `BR_MEM_OCR_DEVICE`: optional `ocr.device` (default `auto`)
//! - `BR_MEM_OUT`: optional path to write all measured rows as JSON

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use br_contracts::Settings;
use br_worker::engine::{IWorkerEngine, ImageInput, RealEngine, TextKind};
use br_worker::hosting::WorkerSettings;
use br_worker::memory::process_memory_mb;
use common::ScopedDir;
use serde::Serialize;

const PRELOAD_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Serialize)]
struct MemRow {
    step: String,
    private_mb: i64,
    ws_mb: i64,
    delta_private_mb: i64,
}

struct RenderedScreen {
    width: i32,
    height: i32,
    bgra: Vec<u8>,
}

impl RenderedScreen {
    fn as_input(&self) -> ImageInput<'_> {
        ImageInput {
            format: "bgra8",
            width: self.width,
            height: self.height,
            stride: self.width * 4,
            bytes: &self.bgra,
        }
    }
}

struct ScreenStyle {
    bg: [u8; 3],
    fg: [u8; 3],
    accent: Option<[u8; 3]>,
    grid: bool,
    font_size: i32,
}

/// Renders a synthetic multi-line screenshot into a top-down BGRA buffer using Win32 GDI.
fn render_screen(
    width: i32,
    height: i32,
    style: &ScreenStyle,
    lines: &[&str],
) -> RenderedScreen {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::{
        ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, FF_SWISS, FW_NORMAL, GdiFlush, HGDIOBJ,
        OUT_DEFAULT_PRECIS, PatBlt, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
        WHITENESS,
    };
    use windows::core::w;

    struct GdiCleanup {
        hdc: windows::Win32::Graphics::Gdi::HDC,
        old_bmp: HGDIOBJ,
        hbmp: windows::Win32::Graphics::Gdi::HBITMAP,
        old_font: HGDIOBJ,
        hfont: windows::Win32::Graphics::Gdi::HFONT,
    }

    impl Drop for GdiCleanup {
        fn drop(&mut self) {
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

    unsafe {
        let hdc = CreateCompatibleDC(None);
        assert!(!hdc.is_invalid(), "CreateCompatibleDC failed");
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .expect("CreateDIBSection failed");
        let old_bmp = SelectObject(hdc, HGDIOBJ(hbmp.0));
        let hfont = CreateFontW(
            -style.font_size,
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
        let _guard = GdiCleanup {
            hdc,
            old_bmp,
            hbmp,
            old_font,
            hfont,
        };

        let _ = PatBlt(hdc, 0, 0, width, height, WHITENESS);
        let _ = GdiFlush();

        let n = (width * height) as usize;
        let pixels = std::slice::from_raw_parts_mut(bits.cast::<u8>(), n * 4);
        for px in pixels.as_chunks_mut::<4>().0 {
            px[0] = style.bg[2];
            px[1] = style.bg[1];
            px[2] = style.bg[0];
            px[3] = 255;
        }

        if let Some(accent) = style.accent {
            let bar_h = 56.min(height) as usize;
            let row_bytes = (width as usize) * 4;
            for px in pixels[..bar_h * row_bytes].as_chunks_mut::<4>().0 {
                px[0] = accent[2];
                px[1] = accent[1];
                px[2] = accent[0];
                px[3] = 255;
            }
        }

        if style.grid {
            let w_usize = width as usize;
            let h_usize = height as usize;
            for y in 56..h_usize {
                let h_line = (y - 56) % 44 == 0;
                for x in 0..w_usize {
                    let v_line = x > 0 && x % 180 == 0;
                    if h_line || v_line {
                        let off = (y * w_usize + x) * 4;
                        pixels[off] = 195;
                        pixels[off + 1] = 195;
                        pixels[off + 2] = 195;
                        pixels[off + 3] = 255;
                    }
                }
            }
        }

        SetBkMode(hdc, TRANSPARENT);
        let color = u32::from(style.fg[0])
            | (u32::from(style.fg[1]) << 8)
            | (u32::from(style.fg[2]) << 16);
        SetTextColor(hdc, COLORREF(color));
        let step = (style.font_size + 18).max(32);
        for (idx, line) in lines.iter().enumerate() {
            let wide: Vec<u16> = line.encode_utf16().collect();
            let y = 68 + (idx as i32) * step;
            if y < height - 10 {
                let _ = TextOutW(hdc, 24, y, &wide);
            }
        }
        let _ = GdiFlush();

        let mut out = pixels.to_vec();
        for px in out.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        RenderedScreen {
            width,
            height,
            bgra: out,
        }
    }
}

fn build_screens() -> Vec<RenderedScreen> {
    let light = ScreenStyle {
        bg: [250, 252, 250],
        fg: [20, 24, 20],
        accent: Some([33, 115, 70]),
        grid: true,
        font_size: 28,
    };
    let dark = ScreenStyle {
        bg: [28, 30, 38],
        fg: [232, 236, 245],
        accent: Some([88, 101, 242]),
        grid: false,
        font_size: 28,
    };
    vec![
        render_screen(
            1920,
            1080,
            &light,
            &[
                "Quarterly Sales Summary - Q3 Forecast",
                "Product          | Q1 Sales   | Q2 Sales   | Q3 Sales   | Total",
                "Widget Alpha     | $12,450    | $14,820    | $16,310    | $43,580",
                "Cloud Plan Pro   | $28,500    | $31,200    | $35,900    | $95,600",
                "Enterprise Seat  | $42,000    | $46,750    | $51,400    | $140,150",
            ],
        ),
        render_screen(
            1920,
            1080,
            &dark,
            &[
                "#engineering - Release Checklist",
                "Alice (10:12): Verified OpenVINO cache warm start on test machine.",
                "Bob (10:15): Memory snapshot script is ready for the i5-7500 run.",
                "Carol (10:18): Let us compare private bytes before and after OCR.",
            ],
        ),
        render_screen(
            1920,
            1080,
            &light,
            &[
                "Architecture Notes: Local Indexing Pipeline",
                "1. Capture keyframe as BGRA surface",
                "2. Run OCR and optional PII redaction",
                "3. Compute 768-d multimodal embedding",
                "4. Store encrypted vectors in SQLite",
            ],
        ),
        render_screen(
            1920,
            1080,
            &dark,
            &[
                "Terminal - cargo test -p br-worker",
                "running 12 tests",
                "test engine_tests::real_engine_on_cpu ... ok",
                "test ocr_ner_tests::paddle_ocr_basic ... ok",
                "test result: ok. 12 passed; 0 failed",
            ],
        ),
        render_screen(
            1920,
            1080,
            &light,
            &[
                "Project Roadmap - Memory Reduction",
                "Target: keep worker private memory below 4.0 GB on 16 GB PCs.",
                "Track per-model footprint across embedder, OCR, NER and NSFW.",
                "Compare cold start with device benchmark against warm restart.",
            ],
        ),
    ]
}

fn build_ner_screens() -> Vec<RenderedScreen> {
    let style = ScreenStyle {
        bg: [255, 255, 255],
        fg: [20, 20, 20],
        accent: None,
        grid: false,
        font_size: 32,
    };
    vec![
        render_screen(
            1280,
            320,
            &style,
            &["Contact Alice Bennett at 742 Evergreen Terrace, Springfield, IL 62704."],
        ),
        render_screen(
            1280,
            320,
            &style,
            &["Ship order to Marcus Vance, 1600 Amphitheatre Parkway, Mountain View, CA 94043."],
        ),
        render_screen(
            1280,
            320,
            &style,
            &["Primary contact is Priya Nair at 221B Baker Street, London NW1 6XE."],
        ),
    ]
}

fn build_settings(models_dir: &Path, device: &str, ocr_device: &str) -> Settings {
    let mut s = Settings::default();
    s.inference.model_dir = models_dir.to_string_lossy().into_owned();
    s.inference.device = device.to_string();
    s.inference.fake = false;
    s.developer.mode = false;
    s.ocr.device = ocr_device.to_string();
    s
}

fn record_step(rows: &mut Vec<MemRow>, last_private: &mut Option<i64>, step: &str) {
    let (ws_mb, private_mb) = process_memory_mb();
    let delta_private_mb = last_private.map_or(0, |prev| private_mb - prev);
    *last_private = Some(private_mb);
    println!("{step:<28} | {private_mb:>10} | {ws_mb:>10} | {delta_private_mb:>+13}");
    rows.push(MemRow {
        step: step.to_string(),
        private_mb,
        ws_mb,
        delta_private_mb,
    });
}

fn run_pass(
    phase: &str,
    home: &Path,
    s: &Settings,
    screens: &[RenderedScreen],
    ner_screens: &[RenderedScreen],
    rows: &mut Vec<MemRow>,
    last_private: &mut Option<i64>,
) {
    record_step(rows, last_private, &format!("{phase}/baseline"));

    let ws = WorkerSettings::from(s, home);
    let dim = ws.dim;
    let engine = RealEngine::new(ws, home.to_path_buf());

    let _hello = engine
        .hello(dim)
        .unwrap_or_else(|e| panic!("{phase}/hello failed: {e}"));
    assert!(
        engine.wait_preloaded(PRELOAD_TIMEOUT),
        "{phase}/wait_preloaded timed out after {} s",
        PRELOAD_TIMEOUT.as_secs()
    );
    record_step(rows, last_private, &format!("{phase}/hello+preload"));

    for (idx, screen) in screens.iter().enumerate() {
        if let Err(e) = engine.embed_image(&screen.as_input(), None, 1, None) {
            eprintln!("  [note] {phase}/embed_image[{idx}]: {e}");
        }
    }
    record_step(rows, last_private, &format!("{phase}/embed_5_images"));

    let queries = [
        "quarterly sales spreadsheet Q3 forecast",
        "OpenVINO cache warm start checklist",
        "local indexing pipeline encrypted vectors",
        "cargo test br-worker ocr ner",
        "memory reduction target private bytes",
    ];
    for (idx, q) in queries.iter().enumerate() {
        if let Err(e) = engine.embed_text(q, TextKind::Query) {
            eprintln!("  [note] {phase}/embed_text[{idx}]: {e}");
        }
    }
    record_step(rows, last_private, &format!("{phase}/embed_5_queries"));

    for (idx, screen) in screens.iter().take(3).enumerate() {
        if let Err(e) = engine.ocr(&screen.as_input(), false) {
            eprintln!("  [note] {phase}/ocr[{idx}]: {e}");
        }
    }
    record_step(rows, last_private, &format!("{phase}/ocr_3_images"));

    for (idx, screen) in ner_screens.iter().enumerate() {
        if let Err(e) = engine.ocr(&screen.as_input(), true) {
            eprintln!("  [note] {phase}/ner[{idx}]: {e}");
        }
    }
    record_step(rows, last_private, &format!("{phase}/ner_3_texts"));

    let nsfw_thresh = s.privacy.nsfw_filter.then_some(s.privacy.nsfw_threshold);
    let nsfw_det = (s.privacy.nsfw_filter && s.privacy.nsfw_detector)
        .then_some(s.privacy.nsfw_detector_threshold);
    if nsfw_thresh.is_some() || nsfw_det.is_some() {
        if let Err(e) = engine.embed_image(
            &screens[0].as_input(),
            nsfw_thresh,
            s.privacy.nsfw_grid,
            nsfw_det,
        ) {
            eprintln!("  [note] {phase}/nsfw: {e}");
        }
        record_step(rows, last_private, &format!("{phase}/nsfw"));
    }

    // BR_MEM_SOAK=N (warm pass only): N rounds of image embed + OCR + NER, a row every 50.
    let soak: usize = std::env::var("BR_MEM_SOAK").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if phase == "warm" && soak > 0 {
        // Varied sizes and text, as real captures are (OCR shapes differ per size/line width).
        let sizes = [(1280, 720), (1366, 768), (1600, 900), (1920, 1080), (2560, 1440), (1024, 768), (800, 600), (1440, 900), (3840, 2160), (1920, 1200), (1280, 1024), (2880, 1800)];
        let style = ScreenStyle { bg: [250, 250, 250], fg: [20, 20, 20], accent: Some([40, 90, 160]), grid: false, font_size: 26 };
        let long = "The quarterly review meeting moved to Thursday at 3 pm in room 4B with the finance team";
        let soak_screens: Vec<RenderedScreen> = sizes
            .iter()
            .enumerate()
            .map(|(k, &(w, h))| {
                let lines: Vec<String> = (0..(4 + k * 3)).map(|j| long[..20 + (j * 7 + k * 5) % 60].to_string()).collect();
                let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
                render_screen(w, h, &style, &refs)
            })
            .collect();
        for i in 1..=soak {
            let sc = &soak_screens[i % soak_screens.len()];
            let _ = engine.embed_image(&sc.as_input(), None, 1, None);
            let _ = engine.ocr(&sc.as_input(), true);
            if i % 50 == 0 {
                record_step(rows, last_private, &format!("{phase}/soak_{i}"));
            }
        }
    }

    drop(engine);
    record_step(rows, last_private, &format!("{phase}/after_drop"));
}

#[test]
#[ignore = "needs BR_MEM_MODELS"]
fn breakdown_cold_then_warm() {
    let models_dir = PathBuf::from(
        std::env::var_os("BR_MEM_MODELS").expect("BR_MEM_MODELS must be set to an existing models root"),
    );
    assert!(
        models_dir.is_dir(),
        "BR_MEM_MODELS is not a directory: {}",
        models_dir.display()
    );
    let device = std::env::var("BR_MEM_DEVICE")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "auto".to_string());
    let ocr_device = std::env::var("BR_MEM_OCR_DEVICE")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "auto".to_string());

    let home = ScopedDir::new("mem-breakdown");
    // Worker log at Debug: "mem after <step>" and per-run usage lines land in BR_MEM_LOGS (or <home>/logs).
    let logs = std::env::var_os("BR_MEM_LOGS").map(PathBuf::from).unwrap_or_else(|| home.path().join("logs"));
    br_worker::hosting::Log::init(Some(logs), "debug");
    let s = build_settings(&models_dir, &device, &ocr_device);
    let screens = build_screens();
    let ner_screens = build_ner_screens();

    println!(
        "{:<28} | {:>10} | {:>10} | {:>13}",
        "step", "private MB", "ws MB", "delta private"
    );
    println!("{}", "-".repeat(70));

    let mut rows = Vec::new();
    let mut last_private = None;

    // Cold start: no device cache yet, so device selection benchmarks and writes device.json.
    run_pass("cold", home.path(), &s, &screens, &ner_screens, &mut rows, &mut last_private);

    // Warm start: second engine on the same scratch home (device cache now present).
    run_pass("warm", home.path(), &s, &screens, &ner_screens, &mut rows, &mut last_private);

    if let Some(out_os) = std::env::var_os("BR_MEM_OUT")
        && !out_os.is_empty()
    {
        let out_path = PathBuf::from(out_os);
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).expect("create BR_MEM_OUT parent dir");
        }
        let json = serde_json::to_string_pretty(&rows).expect("serialize memory breakdown JSON");
        fs::write(&out_path, json).unwrap_or_else(|e| {
            panic!("failed to write BR_MEM_OUT at {}: {e}", out_path.display());
        });
    }
}
