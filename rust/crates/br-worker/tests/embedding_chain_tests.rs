// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! End-to-end real-model tests for BetterRecall Embedding 1.0 (ignored by default).

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0;
use br_contracts::{DataPaths, Settings};
use br_worker::engine::{IWorkerEngine, ImageInput, RealEngine, TextKind};
use br_worker::hosting::WorkerSettings;
use br_worker::inference::device_selection::DeviceCacheFile;
use br_worker::models::catalog::ModelCatalog;
use br_worker::models::embedder::Embedder;
use br_worker::protocol::WorkerError;
use br_worker::vectors::VectorMath;
use common::ScopedDir;

const EXPECTED_MODEL: &str = MODEL_ID_BETTERRECALL_1_0;
const EXPECTED_REV: &str = "1b1bd175ea6bde4a4140be6404cb4b4af9122aa3";
const EXPECTED_TEXT_REV: &str = "f9972ac22e696a105c482202646979e33e4b5a1e";
const EXPECTED_DIM: i32 = 768;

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

fn chain_dir(sub: &str) -> PathBuf {
    let root = PathBuf::from(
        std::env::var_os("BR_EMB_CHAIN").expect("BR_EMB_CHAIN must be set"),
    );
    let dir = root.join(sub);
    assert!(
        dir.is_dir(),
        "BR_EMB_CHAIN sub-folder is not a directory: {}",
        dir.display()
    );
    dir
}

fn new_engine(
    tag: &str,
    model_dir: &Path,
    device: &str,
    precision: &str,
) -> (ScopedDir, RealEngine) {
    let dir = ScopedDir::new(tag);
    let mut s = Settings::default();
    s.inference.model_dir = model_dir.to_string_lossy().into_owned();
    s.inference.device = device.to_string();
    s.inference.embedding_precision = precision.to_string();
    s.ocr.enabled = false;
    s.privacy.nsfw_filter = false;
    let ws = WorkerSettings::from(&s, dir.path());
    let engine = RealEngine::new(ws, dir.path().to_path_buf());
    (dir, engine)
}

fn cached_choice(home: &Path) -> (String, String) {
    let path = DataPaths::device_cache(home);
    let bytes = fs::read(&path).unwrap_or_else(|e| {
        panic!("expected device cache at {}: {e}", path.display());
    });
    let file: DeviceCacheFile = serde_json::from_slice(&bytes)
        .expect("device cache JSON must deserialize");
    let chosen = file
        .chosen
        .expect("device cache must contain a chosen entry");
    let device_label = format!("{} ({})", chosen.device, chosen.ep);
    let precision = chosen.precision.unwrap_or_else(|| "none".to_string());
    (device_label, precision)
}

fn assert_valid_vec(v: &[f32], context: &str) {
    assert_eq!(
        EXPECTED_DIM as usize,
        v.len(),
        "{context}: expected {EXPECTED_DIM}-dim vector, got {}",
        v.len()
    );
    assert!(
        !VectorMath::has_non_finite(v),
        "{context}: vector contains NaN or Inf"
    );
    let norm = v
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt();
    assert!(
        (norm - 1.0).abs() < 1e-3,
        "{context}: expected unit L2 norm, got {norm:.6}"
    );
}

fn cosine(a: &[f32], b: &[f32], context: &str) -> f64 {
    let c = VectorMath::cosine(a, b)
        .unwrap_or_else(|e| panic!("{context}: cosine failed: {e}"));
    assert!(c.is_finite(), "{context}: cosine is not finite ({c})");
    c
}

fn print_table_header() {
    eprintln!(
        "{:<24} {:<16} {:<10} {:>10} {:>10}",
        "case", "device", "precision", "image_ms", "text_ms"
    );
    eprintln!("{}", "-".repeat(74));
}

fn print_table_row(
    case: &str,
    device: &str,
    precision: &str,
    image_ms: Option<f64>,
    text_ms: f64,
) {
    let img_str = match image_ms {
        Some(ms) => format!("{ms:.1}"),
        None => "-".to_string(),
    };
    eprintln!(
        "{case:<24} {device:<16} {precision:<10} {img_str:>10} {text_ms:>10.1}"
    );
}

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
            // SAFETY: GdiCleanup exclusively owns hdc, hbmp, and hfont and restores prior selections before deleting them on this thread.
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

    // SAFETY: GDI DC, 32-bpp DIB section, and font are created on this thread, guarded by GdiCleanup, and flushed before reading bits.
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

fn spreadsheet_screen() -> RenderedScreen {
    let style = ScreenStyle {
        bg: [250, 252, 250],
        fg: [20, 24, 20],
        accent: Some([33, 115, 70]),
        grid: true,
        font_size: 24,
    };
    render_screen(
        960,
        540,
        &style,
        &[
            "Product          | Q1 Sales   | Q2 Sales   | Q3 Sales   | Total Revenue",
            "Widget Alpha     | $12,450    | $14,820    | $16,310    | $43,580",
            "Widget Beta      | $9,120     | $11,340    | $13,890    | $34,350",
            "Cloud Plan Pro   | $28,500    | $31,200    | $35,900    | $95,600",
            "Enterprise Seat  | $42,000    | $46,750    | $51,400    | $140,150",
            "TOTAL            | $92,070    | $104,110   | $117,500   | $313,680",
        ],
    )
}

fn chat_screen() -> RenderedScreen {
    let style = ScreenStyle {
        bg: [28, 30, 38],
        fg: [232, 236, 245],
        accent: Some([88, 101, 242]),
        grid: false,
        font_size: 24,
    };
    render_screen(
        960,
        540,
        &style,
        &[
            "#general - Team Chat",
            "Alice (11:42): Hey everyone, are we still on for lunch today?",
            "Bob (11:43): Sure, let us meet at the noodle shop around noon.",
            "Carol (11:44): Sounds great! I will bring the coffee beans too.",
            "Alice (11:45): Awesome, see you all by the front lobby in 15 mins.",
            "Bob (11:46): On my way down now, grab a table by the window!",
        ],
    )
}

#[test]
#[ignore = "needs BR_EMB_CHAIN"]
fn both_hello_and_embed_all_precisions_and_devices() {
    let _why = br_testwhy::why!("3130939: Embedding 1.0 chain fixes; verifies real model hello identity, textRevision, fp16/int8 caching, and 768-dim unit vectors");
    let model_dir = chain_dir("both");
    let screen_a = spreadsheet_screen();
    let screen_b = chat_screen();
    print_table_header();

    for device in ["cpu", "auto"] {
        for precision in ["auto", "fp16", "int8"] {
            let tag = format!("emb-both-{device}-{precision}");
            let (home, engine) = new_engine(&tag, &model_dir, device, precision);

            let bench = engine
                .bench()
                .unwrap_or_else(|e| panic!("bench failed ({device}/{precision}): {e}"));
            assert_ne!(
                "none", bench.chosen,
                "bench must choose a device ({device}/{precision})"
            );

            let hello = engine
                .hello(EXPECTED_DIM)
                .unwrap_or_else(|e| panic!("hello failed ({device}/{precision}): {e}"));
            assert_eq!(EXPECTED_MODEL, hello.model, "{device}/{precision}");
            assert_eq!(EXPECTED_REV, hello.revision, "{device}/{precision}");
            assert_eq!(
                Some(EXPECTED_TEXT_REV),
                hello.text_revision.as_deref(),
                "{device}/{precision}"
            );
            assert_eq!(EXPECTED_DIM, hello.dim, "{device}/{precision}");
            assert!(
                !hello
                    .missing
                    .iter()
                    .any(|m| m == ModelCatalog::EMBEDDING_GEMMA),
                "{device}/{precision}: embedder reported missing: {:?}",
                hello.missing
            );

            let ident = engine
                .embedder()
                .unwrap_or_else(|| panic!("embedder() missing after bench ({device}/{precision})"));
            assert_eq!(EXPECTED_MODEL, ident.model, "{device}/{precision}");
            assert_eq!(EXPECTED_REV, ident.revision, "{device}/{precision}");
            assert!(!ident.device.is_empty(), "{device}/{precision}");

            let (chosen_dev, chosen_prec) = cached_choice(home.path());
            assert!(
                matches!(chosen_prec.as_str(), "fp16" | "int8"),
                "{device}/{precision}: unexpected chosen precision {chosen_prec:?}"
            );
            if device == "cpu" && precision != "auto" {
                assert_eq!(
                    precision, chosen_prec,
                    "forced precision on CPU must be honoured"
                );
            }

            let t0 = Instant::now();
            let emb_a = engine
                .embed_image(&screen_a.as_input(), None)
                .unwrap_or_else(|e| panic!("embed_image A failed ({device}/{precision}): {e}"));
            let img_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let vec_a = emb_a
                .vector
                .expect("embed_image A must return a vector");
            assert!(emb_a.dropped.is_none());
            assert_valid_vec(&vec_a, &format!("both/{device}/{precision}/imgA"));

            let emb_b = engine
                .embed_image(&screen_b.as_input(), None)
                .unwrap_or_else(|e| panic!("embed_image B failed ({device}/{precision}): {e}"));
            let vec_b = emb_b
                .vector
                .expect("embed_image B must return a vector");
            assert!(emb_b.dropped.is_none());
            assert_valid_vec(&vec_b, &format!("both/{device}/{precision}/imgB"));

            let img_cos = cosine(&vec_a, &vec_b, &format!("both/{device}/{precision}/imgAB"));
            assert!(
                img_cos < 0.999,
                "{device}/{precision}: distinct screens produced near-identical vectors (cos={img_cos:.6})"
            );

            let t1 = Instant::now();
            let vec_q = engine
                .embed_text("quarterly sales spreadsheet", TextKind::Query)
                .unwrap_or_else(|e| panic!("embed_text query failed ({device}/{precision}): {e}"));
            let txt_ms = t1.elapsed().as_secs_f64() * 1000.0;
            assert_valid_vec(&vec_q, &format!("both/{device}/{precision}/query"));

            let vec_d = engine
                .embed_text("Q3 total revenue reached $313,680 across four products.", TextKind::Document)
                .unwrap_or_else(|e| panic!("embed_text doc failed ({device}/{precision}): {e}"));
            assert_valid_vec(&vec_d, &format!("both/{device}/{precision}/doc"));

            print_table_row(
                &format!("both/{device}/{precision}"),
                &chosen_dev,
                &chosen_prec,
                Some(img_ms),
                txt_ms,
            );
        }
    }
}

#[test]
#[ignore = "needs BR_EMB_CHAIN"]
fn cross_precision_agreement_on_cpu() {
    let _why = br_testwhy::why!("3130939: INT8 dynamic quantization gave wrong outputs under OpenVINO (cos 0.83); CPU ORT fp16 vs int8 must agree >= 0.95 image and >= 0.97 text");
    let model_dir = chain_dir("both");
    let screen = spreadsheet_screen();
    let query = "quarterly sales revenue report";
    let doc = "Product Widget Alpha had $43,580 in total sales across Q1 to Q3.";
    print_table_header();

    let (home_fp16, eng_fp16) = new_engine("emb-agree-fp16", &model_dir, "cpu", "fp16");
    let _ = eng_fp16.bench().expect("bench cpu/fp16");
    let (dev_fp16, prec_fp16) = cached_choice(home_fp16.path());
    assert_eq!("fp16", prec_fp16);

    let t0 = Instant::now();
    let img_fp16 = eng_fp16
        .embed_image(&screen.as_input(), None)
        .expect("embed_image fp16")
        .vector
        .expect("fp16 image vector");
    let img_fp16_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let q_fp16 = eng_fp16
        .embed_text(query, TextKind::Query)
        .expect("embed_text query fp16");
    let txt_fp16_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let d_fp16 = eng_fp16
        .embed_text(doc, TextKind::Document)
        .expect("embed_text doc fp16");

    assert_valid_vec(&img_fp16, "agree/fp16/img");
    assert_valid_vec(&q_fp16, "agree/fp16/query");
    assert_valid_vec(&d_fp16, "agree/fp16/doc");
    print_table_row("agree/cpu/fp16", &dev_fp16, &prec_fp16, Some(img_fp16_ms), txt_fp16_ms);

    let (home_int8, eng_int8) = new_engine("emb-agree-int8", &model_dir, "cpu", "int8");
    let _ = eng_int8.bench().expect("bench cpu/int8");
    let (dev_int8, prec_int8) = cached_choice(home_int8.path());
    assert_eq!("int8", prec_int8);

    let t2 = Instant::now();
    let img_int8 = eng_int8
        .embed_image(&screen.as_input(), None)
        .expect("embed_image int8")
        .vector
        .expect("int8 image vector");
    let img_int8_ms = t2.elapsed().as_secs_f64() * 1000.0;

    let t3 = Instant::now();
    let q_int8 = eng_int8
        .embed_text(query, TextKind::Query)
        .expect("embed_text query int8");
    let txt_int8_ms = t3.elapsed().as_secs_f64() * 1000.0;
    let d_int8 = eng_int8
        .embed_text(doc, TextKind::Document)
        .expect("embed_text doc int8");

    assert_valid_vec(&img_int8, "agree/int8/img");
    assert_valid_vec(&q_int8, "agree/int8/query");
    assert_valid_vec(&d_int8, "agree/int8/doc");
    print_table_row("agree/cpu/int8", &dev_int8, &prec_int8, Some(img_int8_ms), txt_int8_ms);

    let img_cos = cosine(&img_fp16, &img_int8, "fp16 vs int8 image");
    let q_cos = cosine(&q_fp16, &q_int8, "fp16 vs int8 query");
    let d_cos = cosine(&d_fp16, &d_int8, "fp16 vs int8 doc");
    eprintln!("cross-precision cosines (CPU fp16 vs int8): image={img_cos:.6} query={q_cos:.6} doc={d_cos:.6}");

    assert!(
        img_cos >= 0.95,
        "fp16 vs int8 image cosine {img_cos:.6} < 0.95"
    );
    assert!(
        q_cos >= 0.97,
        "fp16 vs int8 query cosine {q_cos:.6} < 0.97"
    );
    assert!(
        d_cos >= 0.97,
        "fp16 vs int8 document cosine {d_cos:.6} < 0.97"
    );
}

#[test]
#[ignore = "needs BR_EMB_CHAIN"]
fn pruned_precision_folders_load_and_fallback() {
    let _why = br_testwhy::why!("3130939: pruned precision folders failed when requested precision absent; manifest must resolve and fall back to installed fp16 or int8 build");
    let screen = spreadsheet_screen();
    print_table_header();

    let cases = [
        ("int8only", "auto", "int8"),
        ("int8only", "fp16", "int8"),
        ("fp16only", "auto", "fp16"),
        ("fp16only", "int8", "fp16"),
    ];

    for device in ["cpu", "auto"] {
        for (folder, requested_prec, expected_prec) in cases {
            let model_dir = chain_dir(folder);
            let tag = format!("emb-{folder}-{device}-{requested_prec}");
            let (home, engine) = new_engine(&tag, &model_dir, device, requested_prec);

            let bench = engine
                .bench()
                .unwrap_or_else(|e| panic!("bench failed ({folder}/{device}/{requested_prec}): {e}"));
            assert_ne!("none", bench.chosen);

            let (chosen_dev, chosen_prec) = cached_choice(home.path());
            assert_eq!(
                expected_prec, chosen_prec,
                "{folder}/{device}/{requested_prec}: expected fallback/choice {expected_prec}, got {chosen_prec}"
            );

            let t0 = Instant::now();
            let emb_img = engine
                .embed_image(&screen.as_input(), None)
                .unwrap_or_else(|e| panic!("embed_image failed ({folder}/{device}/{requested_prec}): {e}"));
            let img_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let vec_img = emb_img.vector.expect("pruned embed_image must return vector");
            assert_valid_vec(&vec_img, &format!("{folder}/{device}/{requested_prec}/img"));

            let t1 = Instant::now();
            let vec_txt = engine
                .embed_text("budget summary table", TextKind::Query)
                .unwrap_or_else(|e| panic!("embed_text failed ({folder}/{device}/{requested_prec}): {e}"));
            let txt_ms = t1.elapsed().as_secs_f64() * 1000.0;
            assert_valid_vec(&vec_txt, &format!("{folder}/{device}/{requested_prec}/txt"));

            print_table_row(
                &format!("{folder}/{device}/{requested_prec}"),
                &chosen_dev,
                &chosen_prec,
                Some(img_ms),
                txt_ms,
            );
        }
    }
}

#[test]
#[ignore = "needs BR_EMB_CHAIN"]
fn lite_embedder_text_only_and_parity_with_full() {
    let _why = br_testwhy::why!("3130939: Lite text-only embedder must refuse embed_image with ModelNotInstalled and match Full text vectors >= 0.999 cosine");
    let lite_dir = chain_dir("lite");
    let full_dir = chain_dir("both");
    let screen = spreadsheet_screen();
    let sample_query = "meeting notes from Thursday afternoon";
    let sample_doc = "Action items: finalize Q4 budget and review deployment checklist.";
    let expected_err = Embedder::no_image_model().wire_message();
    print_table_header();

    for device in ["cpu", "auto"] {
        for precision in ["auto", "fp16", "int8"] {
            let tag = format!("emb-lite-{device}-{precision}");
            let (home, engine) = new_engine(&tag, &lite_dir, device, precision);

            let bench = engine
                .bench()
                .unwrap_or_else(|e| panic!("lite bench failed ({device}/{precision}): {e}"));
            assert_ne!("none", bench.chosen);

            let hello = engine
                .hello(EXPECTED_DIM)
                .unwrap_or_else(|e| panic!("lite hello failed ({device}/{precision}): {e}"));
            assert_eq!(EXPECTED_MODEL, hello.model, "lite/{device}/{precision}");
            assert_eq!(
                Some(EXPECTED_TEXT_REV),
                hello.text_revision.as_deref(),
                "lite/{device}/{precision}"
            );
            assert_eq!(EXPECTED_DIM, hello.dim, "lite/{device}/{precision}");
            assert!(
                !hello
                    .missing
                    .iter()
                    .any(|m| m == ModelCatalog::EMBEDDING_GEMMA_LITE),
                "lite/{device}/{precision}: lite embedder reported missing: {:?}",
                hello.missing
            );

            let ident = engine
                .embedder()
                .unwrap_or_else(|| panic!("lite embedder() missing ({device}/{precision})"));
            assert_eq!(EXPECTED_MODEL, ident.model);

            let (chosen_dev, chosen_prec) = cached_choice(home.path());
            assert!(
                matches!(chosen_prec.as_str(), "fp16" | "int8"),
                "lite/{device}/{precision}: unexpected precision {chosen_prec:?}"
            );

            let t0 = Instant::now();
            let vq = engine
                .embed_text(sample_query, TextKind::Query)
                .unwrap_or_else(|e| panic!("lite embed_text query failed ({device}/{precision}): {e}"));
            let txt_ms = t0.elapsed().as_secs_f64() * 1000.0;
            assert_valid_vec(&vq, &format!("lite/{device}/{precision}/query"));

            let vd = engine
                .embed_text(sample_doc, TextKind::Document)
                .unwrap_or_else(|e| panic!("lite embed_text doc failed ({device}/{precision}): {e}"));
            assert_valid_vec(&vd, &format!("lite/{device}/{precision}/doc"));

            let err = engine
                .embed_image(&screen.as_input(), None)
                .expect_err("lite embed_image must fail with text-only error");
            assert!(
                matches!(err, WorkerError::ModelNotInstalled(_)),
                "lite/{device}/{precision}: expected ModelNotInstalled, got {err:?}"
            );
            assert_eq!(
                expected_err,
                err.wire_message(),
                "lite/{device}/{precision}: unexpected wire error"
            );

            print_table_row(
                &format!("lite/{device}/{precision}"),
                &chosen_dev,
                &chosen_prec,
                None,
                txt_ms,
            );
        }
    }

    for precision in ["fp16", "int8"] {
        let (home_lite, eng_lite) =
            new_engine(&format!("emb-parity-lite-{precision}"), &lite_dir, "cpu", precision);
        let _ = eng_lite.bench().expect("parity lite bench");
        let (_, p_lite) = cached_choice(home_lite.path());
        assert_eq!(precision, p_lite);

        let (home_full, eng_full) =
            new_engine(&format!("emb-parity-full-{precision}"), &full_dir, "cpu", precision);
        let _ = eng_full.bench().expect("parity full bench");
        let (_, p_full) = cached_choice(home_full.path());
        assert_eq!(precision, p_full);

        let lq = eng_lite
            .embed_text(sample_query, TextKind::Query)
            .expect("parity lite query");
        let fq = eng_full
            .embed_text(sample_query, TextKind::Query)
            .expect("parity full query");
        let cos_q = cosine(&lq, &fq, &format!("lite vs full query ({precision})"));

        let ld = eng_lite
            .embed_text(sample_doc, TextKind::Document)
            .expect("parity lite doc");
        let fd = eng_full
            .embed_text(sample_doc, TextKind::Document)
            .expect("parity full doc");
        let cos_d = cosine(&ld, &fd, &format!("lite vs full doc ({precision})"));

        eprintln!(
            "lite vs full parity ({precision}): query_cos={cos_q:.6} doc_cos={cos_d:.6}"
        );
        assert!(
            cos_q >= 0.999,
            "lite vs full query ({precision}) cosine {cos_q:.6} < 0.999"
        );
        assert!(
            cos_d >= 0.999,
            "lite vs full doc ({precision}) cosine {cos_d:.6} < 0.999"
        );
    }
}

#[test]
#[ignore = "needs BR_EMB_CHAIN"]
fn retrieval_sanity_spreadsheet_ranks_above_chat_on_cpu() {
    let _why = br_testwhy::why!("3130939: Embedding 1.0 chain end-to-end retrieval gate verifies spreadsheet query ranks spreadsheet screen above chat in both fp16 and int8");
    let model_dir = chain_dir("both");
    let sheet = spreadsheet_screen();
    let chat = chat_screen();
    let query = "screenshot of a spreadsheet with sales numbers";
    print_table_header();

    for precision in ["fp16", "int8"] {
        let (home, engine) =
            new_engine(&format!("emb-ret-cpu-{precision}"), &model_dir, "cpu", precision);
        let _ = engine.bench().expect("retrieval bench");
        let (chosen_dev, chosen_prec) = cached_choice(home.path());
        assert_eq!(precision, chosen_prec);

        let t0 = Instant::now();
        let v_sheet = engine
            .embed_image(&sheet.as_input(), None)
            .expect("embed spreadsheet")
            .vector
            .expect("spreadsheet vector");
        let img_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_valid_vec(&v_sheet, &format!("retrieval/{precision}/sheet"));

        let v_chat = engine
            .embed_image(&chat.as_input(), None)
            .expect("embed chat")
            .vector
            .expect("chat vector");
        assert_valid_vec(&v_chat, &format!("retrieval/{precision}/chat"));

        let t1 = Instant::now();
        let v_query = engine
            .embed_text(query, TextKind::Query)
            .expect("embed retrieval query");
        let txt_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_valid_vec(&v_query, &format!("retrieval/{precision}/query"));

        let cos_sheet = cosine(&v_query, &v_sheet, &format!("retrieval/{precision}/sheet"));
        let cos_chat = cosine(&v_query, &v_chat, &format!("retrieval/{precision}/chat"));
        print_table_row(
            &format!("retrieval/cpu/{precision}"),
            &chosen_dev,
            &chosen_prec,
            Some(img_ms),
            txt_ms,
        );
        eprintln!(
            "retrieval ({precision}): spreadsheet={cos_sheet:.6} chat={cos_chat:.6} margin={:.6}",
            cos_sheet - cos_chat
        );
        assert!(
            cos_sheet > cos_chat,
            "retrieval ({precision}): expected spreadsheet ({cos_sheet:.6}) > chat ({cos_chat:.6})"
        );
    }
}
