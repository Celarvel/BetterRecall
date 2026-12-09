// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Per-step worker memory breakdown with real models (ignored by default).
//!
//! Run with:
//! - `BR_MEM_MODELS`: existing models root directory (not copied)
//! - `BR_MEM_DEVICE`: optional `inference.device` (default `auto`)
//! - `BR_MEM_OCR_DEVICE`: optional `ocr.device` (default `auto`)
//! - `BR_MEM_OUT`: optional path to write all measured rows as JSON
//!
//! `text_length_latency` (0.4.6 M1) has its own variables, listed on the test.

mod common;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use br_contracts::Settings;
use br_worker::engine::{IWorkerEngine, ImageInput, RealEngine, TextKind};
use br_worker::hosting::WorkerSettings;
use br_worker::inference::onnx::OnnxBackend;
use br_worker::inference::openvino::OpenVinoBackend;
use br_worker::inference::{DeviceInfo, DeviceKind, HostTensor, IInferenceBackend, TensorType};
use br_worker::memory::{process_memory_mb, trim_working_set};
use br_worker::models::catalog::ModelCatalog;
use br_worker::models::embedder::{
    Embedder, OPENVINO_TEXT_LENGTHS, TextLayout, parse_text_lengths, set_text_lengths_for_test,
};
use br_worker::models::image_pipeline::ImagePipeline;
use br_worker::models::manifest::ModelManifest;
use br_worker::models::tokenizer::GemmaTokenizer;
use br_worker::vectors::VectorMath;
use common::ScopedDir;
use serde::Serialize;

const PRELOAD_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Serialize)]
struct MemRow {
    step: String,
    private_mb: i64,
    ws_mb: i64,
    delta_private_mb: i64,
    gpu_dedicated_mb: i64,
    gpu_shared_mb: i64,
    npu_dedicated_mb: i64,
    npu_shared_mb: i64,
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
    let dev = br_contracts::usage::sample_gpu_memory(std::process::id());
    println!(
        "{step:<28} | {private_mb:>10} | {ws_mb:>10} | {delta_private_mb:>+13} | {}",
        dev.log_tail()
    );
    rows.push(MemRow {
        step: step.to_string(),
        private_mb,
        ws_mb,
        delta_private_mb,
        gpu_dedicated_mb: dev.gpu_dedicated_mb,
        gpu_shared_mb: dev.gpu_shared_mb,
        npu_dedicated_mb: dev.npu_dedicated_mb,
        npu_shared_mb: dev.npu_shared_mb,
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
        if let Err(e) = engine.embed_image(&screen.as_input(), None) {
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
    if nsfw_thresh.is_some() {
        if let Err(e) = engine.embed_image(&screens[0].as_input(), nsfw_thresh) {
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
            let _ = engine.embed_image(&sc.as_input(), None);
            let _ = engine.ocr(&sc.as_input(), true);
            if i % 50 == 0 {
                record_step(rows, last_private, &format!("{phase}/soak_{i}"));
            }
        }
    }

    // BR_MEM_IDLE_S=N (warm pass): stay idle N s so the worker's idle trim can run.
    let idle_s: u64 = std::env::var("BR_MEM_IDLE_S").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if phase == "warm" && idle_s > 0 {
        std::thread::sleep(Duration::from_secs(idle_s));
        record_step(rows, last_private, &format!("{phase}/idle_{idle_s}s"));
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

#[derive(Debug, Serialize)]
struct GraphRow {
    graph: String,
    backend: String,
    device: String,
    file_mb: f64,
    delta_private_load_mb: Option<i64>,
    delta_ws_load_mb: Option<i64>,
    delta_private_run_mb: Option<i64>,
    delta_ws_run_mb: Option<i64>,
    private_after_drop_mb: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

struct GraphEntry {
    component: String,
    label: String,
    file_name: String,
    path: PathBuf,
    file_mb: f64,
}

fn graph_disk_mb(path: &Path) -> f64 {
    let mut bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "xml" {
        let bin = path.with_extension("bin");
        if let Ok(m) = fs::metadata(&bin) {
            bytes += m.len();
        }
    } else if ext == "onnx" {
        let mut data_name = path.as_os_str().to_os_string();
        data_name.push(".data");
        if let Ok(m) = fs::metadata(PathBuf::from(data_name)) {
            bytes += m.len();
        }
        let onnx_data = path.with_extension("onnx_data");
        if let Ok(m) = fs::metadata(&onnx_data) {
            bytes += m.len();
        }
    }
    bytes as f64 / 1_048_576.0
}

fn discover_graphs(models_dir: &Path) -> Vec<GraphEntry> {
    let components = [
        ModelCatalog::EMBEDDING_GEMMA,
        ModelCatalog::EMBEDDING_GEMMA_LITE,
        ModelCatalog::SIGLIP,
        ModelCatalog::OCR,
        ModelCatalog::NER,
        ModelCatalog::NSFW_FILTER,
        ModelCatalog::VAD,
    ];
    let mut out = Vec::new();
    for comp in components {
        let dir = ModelCatalog::dir(models_dir, comp);
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| {
                            e.eq_ignore_ascii_case("onnx") || e.eq_ignore_ascii_case("xml")
                        })
            })
            .collect();
        files.sort();
        for path in files {
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let file_mb = graph_disk_mb(&path);
            out.push(GraphEntry {
                component: comp.to_string(),
                label: format!("{comp}/{file_name}"),
                file_name,
                path,
                file_mb,
            });
        }
    }
    out
}

fn representative_shapes(
    entry: &GraphEntry,
    manifest: Option<&ModelManifest>,
    needs_static: bool,
) -> Option<HashMap<String, Vec<i64>>> {
    if !needs_static {
        return None;
    }
    let fname = entry.file_name.to_ascii_lowercase();
    let mut shapes = HashMap::new();
    match entry.component.as_str() {
        ModelCatalog::OCR => {
            if fname.starts_with("det") {
                let input = manifest
                    .and_then(|m| m.ocr.as_ref())
                    .map(|o| o.det.input.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("x");
                shapes.insert(input.to_string(), vec![1, 3, 1088, 1920]);
            } else if fname.starts_with("rec") {
                let input = manifest
                    .and_then(|m| m.ocr.as_ref())
                    .and_then(|o| o.rec.first())
                    .map(|r| r.input.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("x");
                shapes.insert(input.to_string(), vec![8, 3, 48, 1024]);
            }
        }
        ModelCatalog::NER => {
            let (ids, mask, max_tok) = manifest
                .and_then(|m| m.ner.as_ref())
                .map(|n| {
                    let t = if n.max_tokens > 0 {
                        i64::from(n.max_tokens.min(256))
                    } else {
                        128
                    };
                    (n.input_ids.as_str(), n.attention_mask.as_str(), t)
                })
                .unwrap_or(("input_ids", "attention_mask", 128));
            if !ids.is_empty() {
                shapes.insert(ids.to_string(), vec![1, max_tok]);
            }
            if !mask.is_empty() {
                shapes.insert(mask.to_string(), vec![1, max_tok]);
            }
        }
        ModelCatalog::NSFW_FILTER => {
            if let Some(f) = manifest.and_then(|m| m.filter.as_ref())
                && !f.input.is_empty()
            {
                shapes.insert(
                    f.input.clone(),
                    vec![1, 3, i64::from(f.pad[1]), i64::from(f.pad[0])],
                );
            }
        }
        ModelCatalog::EMBEDDING_GEMMA
        | ModelCatalog::EMBEDDING_GEMMA_LITE
        | ModelCatalog::SIGLIP => {
            if fname.contains("text") {
                if let Some(m) = manifest
                    && let Some(t) = m
                        .text
                        .iter()
                        .find(|t| t.seq == 256)
                        .or_else(|| m.text.first())
                {
                    let seq = if t.seq > 0 { i64::from(t.seq) } else { 256 };
                    if let (Some(ie), Some(emb)) = (t.inputs_embeds.as_deref(), m.embeddings.as_ref())
                        && emb.dim > 0
                    {
                        shapes.insert(ie.to_string(), vec![1, seq, i64::from(emb.dim)]);
                    } else if !t.input_ids.is_empty() {
                        shapes.insert(t.input_ids.clone(), vec![1, seq]);
                    }
                    if let Some(am) = t.attention_mask.as_deref()
                        && !am.is_empty()
                    {
                        shapes.insert(am.to_string(), vec![1, seq]);
                    }
                } else {
                    shapes.insert("input_ids".to_string(), vec![1, 256]);
                    shapes.insert("attention_mask".to_string(), vec![1, 256]);
                }
            } else if fname.contains("vision")
                && let Some(v) = manifest.and_then(|m| m.vision.first())
                && v.max_patches == 0
                && !v.input.is_empty()
                && v.height > 0
                && v.width > 0
            {
                shapes.insert(
                    v.input.clone(),
                    vec![1, 3, i64::from(v.height), i64::from(v.width)],
                );
            }
        }
        _ => {}
    }
    if shapes.is_empty() {
        None
    } else {
        Some(shapes)
    }
}

fn zero_feed(
    entry: &GraphEntry,
    specs: &[br_worker::inference::TensorSpec],
    shapes: Option<&HashMap<String, Vec<i64>>>,
) -> Vec<HostTensor> {
    let fname = entry.file_name.to_ascii_lowercase();
    specs
        .iter()
        .map(|s| {
            let dims: Vec<i64> = if let Some(fixed) = shapes.and_then(|m| m.get(&s.name)) {
                fixed.clone()
            } else {
                s.shape
                    .iter()
                    .enumerate()
                    .map(|(idx, &d)| {
                        if d > 0 {
                            d
                        } else if s.shape.len() == 4 {
                            match idx {
                                0 => {
                                    if entry.component == ModelCatalog::OCR && fname.starts_with("rec")
                                    {
                                        8
                                    } else {
                                        1
                                    }
                                }
                                1 => 3,
                                2 => {
                                    if entry.component == ModelCatalog::OCR && fname.starts_with("det")
                                    {
                                        1088
                                    } else if entry.component == ModelCatalog::OCR
                                        && fname.starts_with("rec")
                                    {
                                        48
                                    } else {
                                        224
                                    }
                                }
                                _ => {
                                    if entry.component == ModelCatalog::OCR && fname.starts_with("det")
                                    {
                                        1920
                                    } else if entry.component == ModelCatalog::OCR
                                        && fname.starts_with("rec")
                                    {
                                        1024
                                    } else {
                                        224
                                    }
                                }
                            }
                        } else if idx == 0 {
                            1
                        } else if entry.component == ModelCatalog::VAD && s.name == "input" {
                            512
                        } else {
                            256
                        }
                    })
                    .collect()
            };
            let numel: usize = dims.iter().map(|&d| d.max(1) as usize).product();
            match s.ty {
                TensorType::Int64 | TensorType::Int32 => {
                    HostTensor::l(&s.name, vec![0i64; numel], &dims)
                }
                _ => HostTensor::f(&s.name, vec![0.0f32; numel], &dims),
            }
        })
        .collect()
}

fn measure_one_graph(
    entry: &GraphEntry,
    manifest: Option<&ModelManifest>,
    backend: &dyn IInferenceBackend,
    device: &DeviceInfo,
    cache_dir: Option<&Path>,
) -> GraphRow {
    let needs_static = device.kind != DeviceKind::Cpu;
    let shapes = representative_shapes(entry, manifest, needs_static);
    let (ws0, priv0) = process_memory_mb();
    let loaded = backend.load(&entry.path, device, cache_dir, shapes.as_ref());
    let (ws1, priv1) = process_memory_mb();
    let session = match loaded {
        Ok(s) => s,
        Err(e) => {
            trim_working_set(&format!("graph {}", entry.label));
            let (_, priv3) = process_memory_mb();
            return GraphRow {
                graph: entry.label.clone(),
                backend: backend.name().to_string(),
                device: device.id.clone(),
                file_mb: entry.file_mb,
                delta_private_load_mb: None,
                delta_ws_load_mb: None,
                delta_private_run_mb: None,
                delta_ws_run_mb: None,
                private_after_drop_mb: priv3,
                error: Some(format!("load: {e}")),
            };
        }
    };

    let feed = zero_feed(entry, session.inputs(), shapes.as_ref());
    let run_res = session.run(&feed);
    let (ws2, priv2) = process_memory_mb();
    drop(session);
    trim_working_set(&format!("graph {}", entry.label));
    let (_, priv3) = process_memory_mb();

    match run_res {
        Ok(_) => GraphRow {
            graph: entry.label.clone(),
            backend: backend.name().to_string(),
            device: device.id.clone(),
            file_mb: entry.file_mb,
            delta_private_load_mb: Some(priv1 - priv0),
            delta_ws_load_mb: Some(ws1 - ws0),
            delta_private_run_mb: Some(priv2 - priv1),
            delta_ws_run_mb: Some(ws2 - ws1),
            private_after_drop_mb: priv3,
            error: None,
        },
        Err(e) => GraphRow {
            graph: entry.label.clone(),
            backend: backend.name().to_string(),
            device: device.id.clone(),
            file_mb: entry.file_mb,
            delta_private_load_mb: Some(priv1 - priv0),
            delta_ws_load_mb: Some(ws1 - ws0),
            delta_private_run_mb: None,
            delta_ws_run_mb: None,
            private_after_drop_mb: priv3,
            error: Some(format!("run: {e}")),
        },
    }
}

fn print_graph_row(r: &GraphRow) {
    let fmt_opt = |v: Option<i64>| match v {
        Some(n) => format!("{n:+}"),
        None => "-".to_string(),
    };
    if let Some(ref err) = r.error {
        println!(
            "{:<36} | {:<12} | {:<6} | {:>7.1} | {:>13} | {:>8} | {:>12} | {:>7} | {:>18} | ERR: {err}",
            r.graph,
            r.backend,
            r.device,
            r.file_mb,
            fmt_opt(r.delta_private_load_mb),
            fmt_opt(r.delta_ws_load_mb),
            fmt_opt(r.delta_private_run_mb),
            fmt_opt(r.delta_ws_run_mb),
            r.private_after_drop_mb,
        );
    } else {
        println!(
            "{:<36} | {:<12} | {:<6} | {:>7.1} | {:>13} | {:>8} | {:>12} | {:>7} | {:>18}",
            r.graph,
            r.backend,
            r.device,
            r.file_mb,
            fmt_opt(r.delta_private_load_mb),
            fmt_opt(r.delta_ws_load_mb),
            fmt_opt(r.delta_private_run_mb),
            fmt_opt(r.delta_ws_run_mb),
            r.private_after_drop_mb,
        );
    }
}

#[test]
#[ignore = "needs BR_MEM_MODELS"]
fn per_graph_breakdown() {
    let models_dir = PathBuf::from(
        std::env::var_os("BR_MEM_MODELS")
            .expect("BR_MEM_MODELS must be set to an existing models root"),
    );
    assert!(
        models_dir.is_dir(),
        "BR_MEM_MODELS is not a directory: {}",
        models_dir.display()
    );
    let target = std::env::var("BR_MEM_GRAPH_DEVICE")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "cpu".to_string());

    let mut targets: Vec<(Box<dyn IInferenceBackend>, DeviceInfo)> = Vec::new();
    match target.as_str() {
        "cpu" => {
            if let Ok(ort) = OnnxBackend::new(true)
                && let Some(dev) = ort
                    .devices()
                    .iter()
                    .find(|d| d.kind == DeviceKind::Cpu)
                    .cloned()
            {
                targets.push((Box::new(ort), dev));
            }
            if let Some(ov) = OpenVinoBackend::try_create()
                && let Some(dev) = ov
                    .devices()
                    .iter()
                    .find(|d| d.kind == DeviceKind::Cpu)
                    .cloned()
            {
                targets.push((Box::new(ov), dev));
            }
        }
        "gpu" => {
            if let Some(ov) = OpenVinoBackend::try_create()
                && let Some(dev) = ov
                    .devices()
                    .iter()
                    .find(|d| d.kind == DeviceKind::Gpu)
                    .cloned()
            {
                targets.push((Box::new(ov), dev));
            }
        }
        "npu" => {
            if let Some(ov) = OpenVinoBackend::try_create()
                && let Some(dev) = ov
                    .devices()
                    .iter()
                    .find(|d| d.kind == DeviceKind::Npu)
                    .cloned()
            {
                targets.push((Box::new(ov), dev));
            }
        }
        other => panic!("unsupported BR_MEM_GRAPH_DEVICE={other:?} (expected cpu, gpu, or npu)"),
    }
    assert!(
        !targets.is_empty(),
        "no backend/device available for BR_MEM_GRAPH_DEVICE={target}"
    );

    let graphs = discover_graphs(&models_dir);
    assert!(
        !graphs.is_empty(),
        "no .onnx or .xml graph files found under {}",
        models_dir.display()
    );
    let manifests: HashMap<String, ModelManifest> = graphs
        .iter()
        .map(|g| g.component.as_str())
        .filter_map(|comp| ModelCatalog::load(&models_dir, comp).map(|m| (comp.to_string(), m)))
        .collect();

    println!(
        "{:<36} | {:<12} | {:<6} | {:>7} | {:>13} | {:>8} | {:>12} | {:>7} | {:>18}",
        "graph",
        "backend",
        "device",
        "file MB",
        "+private load",
        "+ws load",
        "+private run",
        "+ws run",
        "private after drop"
    );
    println!("{}", "-".repeat(138));

    let ov_import = std::env::var_os("BR_OV_IMPORT").is_some_and(|v| v == "1");
    let import_cache = if ov_import {
        Some(ScopedDir::new("ov-import-cache"))
    } else {
        None
    };

    let mut rows = Vec::new();
    for entry in &graphs {
        let is_xml = entry
            .path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("xml"));
        let manifest = manifests.get(&entry.component);
        for (backend, device) in &targets {
            if is_xml && backend.is_onnx_backend() {
                continue;
            }
            let cdir = import_cache
                .as_ref()
                .filter(|_| !backend.is_onnx_backend())
                .map(|d| d.path.as_path());
            let row = measure_one_graph(entry, manifest, backend.as_ref(), device, cdir);
            print_graph_row(&row);
            rows.push(row);
            if cdir.is_some() {
                let imported = measure_one_graph(entry, manifest, backend.as_ref(), device, cdir);
                print_graph_row(&imported);
                rows.push(imported);
            }
        }
    }

    if let Some(out_os) = std::env::var_os("BR_MEM_GRAPH_OUT")
        && !out_os.is_empty()
    {
        let out_path = PathBuf::from(out_os);
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).expect("create BR_MEM_GRAPH_OUT parent dir");
        }
        let json = serde_json::to_string_pretty(&rows).expect("serialize per-graph JSON");
        fs::write(&out_path, json).unwrap_or_else(|e| {
            panic!(
                "failed to write BR_MEM_GRAPH_OUT at {}: {e}",
                out_path.display()
            );
        });
    }
}

// ---- 0.4.6 M1: text length latency (one layout per process) ----

const LATENCY_WARMUP_RUNS: usize = 3;
const LATENCY_TIMED_RUNS: usize = 30;
/// Vectors of a layout must match layout A's this closely, or the index needs a re-embed.
const SAME_VECTOR_COSINE: f64 = 0.999;

#[derive(Debug, Serialize)]
struct LatencyRow {
    layout: String,
    path: String,
    tokens: usize,
    seq_used: i32,
    p50_ms: f64,
    p95_ms: f64,
    private_mb: i64,
    ws_mb: i64,
    /// Text rows: compile time of every kept text length together; image row: vision (and fusion
    /// when it needs its own length) compile time.
    compile_ms: f64,
}

#[derive(Debug, Serialize)]
struct LatencyOut {
    layout: String,
    lengths: Vec<i32>,
    device: String,
    budget: i32,
    private_before_mb: i64,
    private_after_load_mb: i64,
    ws_after_load_mb: i64,
    text_compile_ms: f64,
    vision_compile_ms: f64,
    rows: Vec<LatencyRow>,
    vectors: BTreeMap<String, Vec<f32>>,
}

/// `A`..`D` when `lengths` is one of the M1 layouts (order ignored), else `custom [..]`.
fn layout_name(lengths: &[i32]) -> String {
    let mut want = lengths.to_vec();
    want.sort_unstable();
    for l in [TextLayout::A, TextLayout::B, TextLayout::C, TextLayout::D] {
        let mut have = l.lengths().to_vec();
        have.sort_unstable();
        if have == want {
            return format!("{l:?}");
        }
    }
    format!("custom {want:?}")
}

fn percentile(sorted_ms: &[f64], p: f64) -> f64 {
    let idx = ((sorted_ms.len() as f64 - 1.0) * p).round() as usize;
    sorted_ms[idx.min(sorted_ms.len() - 1)]
}

/// Deterministic text whose prompt (`template` applied) encodes to at least `target` tokens.
/// Returns the text and the prompt's token count.
fn text_of_tokens(tok: &GemmaTokenizer, template: &str, target: usize) -> (String, usize) {
    const WORDS: &[&str] = &[
        "quarterly", "sales", "report", "for", "the", "widget", "alpha", "product", "line",
        "shows", "steady", "growth", "across", "every", "region", "and", "sales", "channel",
    ];
    let mut words: Vec<&str> = Vec::new();
    for i in 0..4096 {
        words.push(WORDS[i % WORDS.len()]);
        let text = words.join(" ");
        let n = tok.encode(&template.replace("{text}", &text), 4096).len();
        if n >= target {
            return (text, n);
        }
    }
    panic!("could not build a {target}-token text");
}

/// 0.4.6 M1 measurement: latency, memory and vectors of one text-length layout on OpenVINO.
///
/// - `BR_MEM_MODELS`: models root (the embedder folder is read, not copied)
/// - `BR_MEM_GRAPH_DEVICE`: `gpu` (default) | `npu` | `cpu`, an OpenVINO device
/// - `BR_TEXT_LENGTHS`: layout, `64,256,320,512` = A, `512` = B (default), `512,64` = C, `512,320` = D
/// - `BR_MEM_BUDGET`: image token budget (default 140)
/// - `BR_MEM_GRAPH_OUT`: optional JSON output (rows + every vector)
/// - `BR_TEXT_REF`: optional layout A JSON; every vector must have cosine >= 0.999 against it
///
/// Run one layout per process (the GPU plugin memory pool would carry over otherwise).
#[test]
#[ignore = "needs BR_MEM_MODELS"]
fn text_length_latency() {
    let models_dir = PathBuf::from(
        std::env::var_os("BR_MEM_MODELS")
            .expect("BR_MEM_MODELS must be set to an existing models root"),
    );
    assert!(
        models_dir.is_dir(),
        "BR_MEM_MODELS is not a directory: {}",
        models_dir.display()
    );
    let target = std::env::var("BR_MEM_GRAPH_DEVICE")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "gpu".to_string());
    let kind = match target.as_str() {
        "cpu" => DeviceKind::Cpu,
        "gpu" => DeviceKind::Gpu,
        "npu" => DeviceKind::Npu,
        other => panic!("unsupported BR_MEM_GRAPH_DEVICE={other:?} (expected cpu, gpu, or npu)"),
    };
    // The test reads BR_TEXT_LENGTHS itself and sets the seam, so release test builds (which ignore
    // the variable in the embedder) measure the same layout.
    let lengths = match std::env::var("BR_TEXT_LENGTHS") {
        Ok(s) => parse_text_lengths(&s)
            .unwrap_or_else(|| panic!("BR_TEXT_LENGTHS={s:?} is not a comma list of lengths")),
        Err(_) => OPENVINO_TEXT_LENGTHS.to_vec(),
    };
    set_text_lengths_for_test(Some(lengths.clone()));
    let layout = layout_name(&lengths);
    let budget = std::env::var("BR_MEM_BUDGET")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(140);

    let ov = OpenVinoBackend::try_create().expect("OpenVINO available");
    let device = ov
        .devices()
        .iter()
        .find(|d| d.kind == kind)
        .cloned()
        .unwrap_or_else(|| panic!("no OpenVINO {target} device"));
    let ov: Arc<dyn IInferenceBackend> = Arc::new(ov);

    let manifest = ModelCatalog::load_embedder(&models_dir).expect("embedder manifest under BR_MEM_MODELS");
    let precision = manifest.has_precisions().then(|| "fp16".to_string());
    let tok_spec = manifest.tokenizer.clone().expect("embedder tokenizer");
    let tok = GemmaTokenizer::from_file(&manifest.path_of(&tok_spec.file), tok_spec)
        .expect("load tokenizer");
    let pad_to_max = manifest.tokenizer.as_ref().is_some_and(|t| t.pad_to_max);
    let prompts = manifest.prompts.clone().unwrap_or_default();

    trim_working_set("text_length_latency start");
    let (_, private_before) = process_memory_mb();
    let mut e = Embedder::with_precision(
        Arc::clone(&ov),
        device.clone(),
        manifest,
        budget,
        None,
        None,
        precision,
    )
    .expect("embedder");
    let t0 = Instant::now();
    e.load_all(true, false).expect("compile text lengths");
    let text_compile_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let t1 = Instant::now();
    if e.has_vision() {
        e.load_all(false, true).expect("compile vision");
    }
    let vision_compile_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let (ws_after_load, private_after_load) = process_memory_mb();
    let kept = e.text_lengths();
    println!(
        "layout {layout}: kept lengths {kept:?} on {} (budget {budget}); text compile {text_compile_ms:.0} ms, vision compile {vision_compile_ms:.0} ms; private {private_before} -> {private_after_load} MB",
        device.id
    );

    let seq_for = |n: usize| -> i32 {
        if pad_to_max {
            *kept.last().expect("kept lengths")
        } else {
            kept.iter()
                .copied()
                .find(|&s| s as usize >= n)
                .unwrap_or_else(|| *kept.last().expect("kept lengths"))
        }
    };

    // (path, kind, text, prompt tokens); the query is a fixed 12-token string.
    let mut texts: Vec<(String, TextKind, String, usize)> = Vec::new();
    let (query, _) = text_of_tokens(&tok, "{text}", 12);
    let query_tokens = tok.encode(&prompts.query.replace("{text}", &query), 4096).len();
    texts.push(("query".to_string(), TextKind::Query, query, query_tokens));
    for target in [50usize, 200, 450] {
        let (doc, n) = text_of_tokens(&tok, &prompts.document, target);
        assert!(
            (target..=target + 8).contains(&n),
            "document text for {target} tokens encodes to {n}"
        );
        texts.push((format!("doc{target}"), TextKind::Document, doc, n));
    }

    let mut rows = Vec::new();
    let mut vectors: BTreeMap<String, Vec<f32>> = BTreeMap::new();
    let mut time_path = |path: &str,
                         tokens: usize,
                         seq_used: i32,
                         compile_ms: f64,
                         run: &mut dyn FnMut() -> Vec<f32>| {
        for _ in 0..LATENCY_WARMUP_RUNS {
            run();
        }
        let mut ms = Vec::with_capacity(LATENCY_TIMED_RUNS);
        let mut last = Vec::new();
        for _ in 0..LATENCY_TIMED_RUNS {
            let t = Instant::now();
            last = run();
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        ms.sort_by(f64::total_cmp);
        let (ws, private) = process_memory_mb();
        let row = LatencyRow {
            layout: layout.clone(),
            path: path.to_string(),
            tokens,
            seq_used,
            p50_ms: percentile(&ms, 0.50),
            p95_ms: percentile(&ms, 0.95),
            private_mb: private,
            ws_mb: ws,
            compile_ms,
        };
        println!(
            "{:<6} | {:<6} | {:>6} | {:>8} | {:>9.1} | {:>9.1} | {:>10} | {:>6} | {:>10.0}",
            row.layout,
            row.path,
            row.tokens,
            row.seq_used,
            row.p50_ms,
            row.p95_ms,
            row.private_mb,
            row.ws_mb,
            row.compile_ms
        );
        vectors.insert(path.to_string(), last);
        rows.push(row);
    };

    println!(
        "{:<6} | {:<6} | {:>6} | {:>8} | {:>9} | {:>9} | {:>10} | {:>6} | {:>10}",
        "layout", "path", "tokens", "seq_used", "p50_ms", "p95_ms", "private_mb", "ws_mb", "compile_ms"
    );
    for (path, kind, text, n) in &texts {
        let seq = seq_for(*n);
        time_path(path, *n, seq, text_compile_ms, &mut || {
            e.embed_text(text, *kind).expect("embed text")
        });
    }
    if e.has_vision() {
        let screens = build_screens();
        let rgb = ImagePipeline::decode(&screens[0].as_input()).expect("decode rendered screen");
        let seq = e.fusion_text_seq().unwrap_or(0);
        let tokens = e.image_tokens() as usize;
        time_path("image", tokens, seq, vision_compile_ms, &mut || {
            e.embed_image(&rgb, None).expect("embed image")
        });
    }
    set_text_lengths_for_test(None);

    let out = LatencyOut {
        layout: layout.clone(),
        lengths: kept.clone(),
        device: device.id.clone(),
        budget,
        private_before_mb: private_before,
        private_after_load_mb: private_after_load,
        ws_after_load_mb: ws_after_load,
        text_compile_ms,
        vision_compile_ms,
        rows,
        vectors,
    };
    if let Some(out_os) = std::env::var_os("BR_MEM_GRAPH_OUT")
        && !out_os.is_empty()
    {
        let out_path = PathBuf::from(out_os);
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).expect("create BR_MEM_GRAPH_OUT parent dir");
        }
        let json = serde_json::to_string_pretty(&out).expect("serialize latency JSON");
        fs::write(&out_path, json).unwrap_or_else(|e| {
            panic!(
                "failed to write BR_MEM_GRAPH_OUT at {}: {e}",
                out_path.display()
            );
        });
    }

    if let Some(ref_os) = std::env::var_os("BR_TEXT_REF")
        && !ref_os.is_empty()
    {
        let ref_path = PathBuf::from(ref_os);
        let raw = fs::read_to_string(&ref_path)
            .unwrap_or_else(|e| panic!("read BR_TEXT_REF {}: {e}", ref_path.display()));
        let reference: serde_json::Value = serde_json::from_str(&raw).expect("parse BR_TEXT_REF");
        let ref_vectors = reference
            .get("vectors")
            .and_then(|v| v.as_object())
            .expect("BR_TEXT_REF has a vectors object");
        let mut bad = Vec::new();
        for (path, v) in &out.vectors {
            let Some(r) = ref_vectors.get(path).and_then(|x| x.as_array()) else {
                continue;
            };
            let r: Vec<f32> = r.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
            let cos = VectorMath::cosine(v, &r).expect("same vector length");
            println!("{layout} {path}: cosine vs reference {cos:.6}");
            if cos < SAME_VECTOR_COSINE {
                bad.push(format!("{path} {cos:.6}"));
            }
        }
        assert!(
            bad.is_empty(),
            "layout {layout} vectors differ from the reference (cosine < {SAME_VECTOR_COSINE}): {}; re-embed needed",
            bad.join(", ")
        );
    }
}

#[test]
#[ignore = "needs BR_MEM_MODELS and OpenVINO"]
fn ov_import_roundtrip() {
    let models_dir = PathBuf::from(
        std::env::var_os("BR_MEM_MODELS")
            .expect("BR_MEM_MODELS must be set to an existing models root"),
    );
    let target = std::env::var("BR_MEM_GRAPH_DEVICE")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "cpu".to_string());
    let ov = OpenVinoBackend::try_create().expect("OpenVINO must be available");
    let dev = ov
        .devices()
        .iter()
        .find(|d| match target.as_str() {
            "npu" => d.kind == DeviceKind::Npu,
            "gpu" => d.kind == DeviceKind::Gpu,
            _ => d.kind == DeviceKind::Cpu,
        })
        .cloned()
        .expect("target OpenVINO device not found");
    let graphs = discover_graphs(&models_dir);
    let entry = graphs.first().expect("at least one graph in BR_MEM_MODELS");
    let manifest = ModelCatalog::load(&models_dir, &entry.component);
    let shapes = representative_shapes(entry, manifest.as_ref(), dev.kind != DeviceKind::Cpu);
    let cache = ScopedDir::new("ov-import-roundtrip");

    let s_compile = ov
        .load(&entry.path, &dev, Some(&cache.path), shapes.as_ref())
        .expect("compile + export");
    let feed = zero_feed(entry, s_compile.inputs(), shapes.as_ref());
    let out1 = s_compile.run(&feed).expect("run compiled");
    drop(s_compile);
    trim_working_set("ov_import_roundtrip after compile drop");
    let (_, priv_before_import) = process_memory_mb();

    let s_import = ov
        .load(&entry.path, &dev, Some(&cache.path), shapes.as_ref())
        .expect("import blob");
    let (_, priv_after_import) = process_memory_mb();
    let out2 = s_import.run(&feed).expect("run imported");
    println!("ov_import_roundtrip {} priv before={} MB after={} MB", entry.label, priv_before_import, priv_after_import);

    let (k, t1) = out1.iter().next().expect("at least one output");
    let t2 = out2.get(k).expect("matching output name");
    let v1 = t1.floats.as_deref().expect("float output");
    let v2 = t2.floats.as_deref().expect("float output");
    let cos = VectorMath::cosine(v1, v2).expect("cosine");
    assert!(cos >= 0.9999, "cosine {cos} < 0.9999");
}

#[test]
#[ignore = "requires GPU + BR_MEM_MODELS; run manually to check OpenVINO GPU pool release"]
fn gpu_pool_release() {
    let models_dir = PathBuf::from(
        std::env::var("BR_MEM_MODELS")
            .expect("set BR_MEM_MODELS to a directory containing models (e.g. embeddinggemma/siglip2)"),
    );
    let target = std::env::var("BR_MEM_DEVICE").unwrap_or_else(|_| "gpu".to_string());
    let ov = OpenVinoBackend::try_create().expect("OpenVINO must be available");
    let dev = ov
        .devices()
        .iter()
        .find(|d| match target.as_str() {
            "npu" => d.kind == DeviceKind::Npu,
            "gpu" => d.kind == DeviceKind::Gpu,
            _ => d.kind == DeviceKind::Cpu,
        })
        .cloned()
        .expect("target OpenVINO device not found");
    let graphs = discover_graphs(&models_dir);
    let entry = graphs.first().expect("at least one graph in BR_MEM_MODELS");
    let manifest = ModelCatalog::load(&models_dir, &entry.component);
    let shapes = representative_shapes(entry, manifest.as_ref(), dev.kind != DeviceKind::Cpu);
    let cache = ScopedDir::new("m6-gpu-pool-release");

    let (ws_base, priv_base) = process_memory_mb();
    let gpu_base = br_contracts::usage::sample_gpu_memory(std::process::id());
    println!(
        "gpu_pool_release base ({}): ws={}MB priv={}MB{}",
        entry.label,
        ws_base,
        priv_base,
        gpu_base.log_tail()
    );

    let s1 = ov
        .load(&entry.path, &dev, Some(&cache.path), shapes.as_ref())
        .expect("load session 1");
    let feed = zero_feed(entry, s1.inputs(), shapes.as_ref());
    let _out1 = s1.run(&feed).expect("run session 1");
    let (ws_loaded, priv_loaded) = process_memory_mb();
    let gpu_loaded = br_contracts::usage::sample_gpu_memory(std::process::id());
    println!(
        "gpu_pool_release loaded: ws={}MB priv={}MB{}",
        ws_loaded,
        priv_loaded,
        gpu_loaded.log_tail()
    );

    drop(s1);
    trim_working_set("gpu_pool_release after drop 1");
    let (ws_dropped, priv_dropped) = process_memory_mb();
    let gpu_dropped = br_contracts::usage::sample_gpu_memory(std::process::id());
    println!(
        "gpu_pool_release after drop+trim: ws={}MB priv={}MB{}",
        ws_dropped,
        priv_dropped,
        gpu_dropped.log_tail()
    );
    assert!(
        gpu_dropped.gpu_dedicated_mb <= gpu_loaded.gpu_dedicated_mb,
        "dedicated GPU memory did not decrease or hold after drop: dropped={} > loaded={}",
        gpu_dropped.gpu_dedicated_mb,
        gpu_loaded.gpu_dedicated_mb
    );

    let s2 = ov
        .load(&entry.path, &dev, Some(&cache.path), shapes.as_ref())
        .expect("reload session 2");
    let out2 = s2.run(&feed).expect("run reloaded session 2");
    assert!(!out2.is_empty());
    drop(s2);
    trim_working_set("gpu_pool_release after drop 2");
    let (ws_final, priv_final) = process_memory_mb();
    let gpu_final = br_contracts::usage::sample_gpu_memory(std::process::id());
    println!(
        "gpu_pool_release after reload+drop+trim: ws={}MB priv={}MB{}",
        ws_final,
        priv_final,
        gpu_final.log_tail()
    );
}
