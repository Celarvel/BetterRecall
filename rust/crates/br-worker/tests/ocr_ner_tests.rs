#![allow(clippy::type_complexity, clippy::nonminimal_bool)] // test fixtures and readable assertions
#![allow(
    clippy::too_many_arguments,
    clippy::identity_op,
    clippy::cloned_ref_to_slice_refs,
    clippy::needless_range_loop
)]
// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use br_contracts::{OcrEntity, OcrLine, Settings, WorkerRequest};
use br_worker::engine::{IWorkerEngine, ImageInput, RealEngine, TextKind};
use br_worker::hosting::WorkerSettings;
use br_worker::inference::{
    DeviceInfo, HostTensor, IInferenceBackend, IInferenceSession, TensorType,
};
use br_worker::models::catalog::ModelCatalog;
use br_worker::models::image_pipeline::RgbImage;
use br_worker::models::manifest::{
    ModelManifest, NerSpec, OcrDetSpec, OcrRecSpec, OcrSpec,
};
use br_worker::models::ner::{BpeTokenizer, NerGate, PiiNer};
use br_worker::models::ocr::{CtcResult, OcrMath, PaddleOcr, WindowsOcr};
use br_worker::protocol::{RequestHandler, WorkerError};
use common::{
    FnSession, MockBackend, ScopedDir, dev_cpu, send_req, spec, test_settings, write_manifest,
    write_stub_file,
};

fn bgra_pixel_bytes(w: usize, h: usize) -> Vec<u8> {
    vec![255u8; w * h * 4]
}


fn install_mock_ocr(model_dir: &Path, mean: Vec<f32>, std: Vec<f32>) {
    let dir = ModelCatalog::dir(model_dir, ModelCatalog::OCR);
    let dict = "a\nb\nc\nd\ne\nf\nC\nJ\nh\ni\nj\nk\nl\nm\nn\no\np\nq\nr\ns\nt\nu\nS\nA";
    let files = vec![
        write_stub_file(&dir, "det.onnx", b"stub-det"),
        write_stub_file(&dir, "rec.onnx", b"stub-rec"),
        write_stub_file(&dir, "dict-main.txt", dict.as_bytes()),
    ];
    let m = ModelManifest {
        name: ModelCatalog::OCR.to_string(),
        id: "synthetic/ocr".to_string(),
        revision: "syn1".to_string(),
        ocr: Some(OcrSpec {
            det: OcrDetSpec {
                file: "det.onnx".to_string(),
                input: "x".to_string(),
                thresh: 0.2,
                box_thresh: 0.45,
                unclip: 1.0,
                mean,
                std,
                max_side: 320,
            },
            rec: vec![OcrRecSpec {
                name: "main".to_string(),
                file: "rec.onnx".to_string(),
                dict: "dict-main.txt".to_string(),
                input: "x".to_string(),
                height: 48,
                languages: vec!["en".to_string()],
                classes: 26,
                replaces_main: false,
                model: String::new(),
            }],
        }),
        files,
        ..ModelManifest::default()
    };
    write_manifest(&dir, &m);
}

fn sample_bpe_tokenizer_json() -> String {
    let pairs: &[(&str, i32)] = &[
        ("<pad>", 0),
        ("<eos>", 1),
        ("<bos>", 2),
        ("<unk>", 3),
        ("\u{2581}", 4),
        ("a", 5),
        ("b", 6),
        ("ab", 7),
        ("\u{2581}ab", 8),
        ("<0xF0>", 12),
        ("<0x9F>", 13),
        ("<0x98>", 14),
        ("<0x80>", 15),
        ("c", 20),
        ("l", 21),
        ("\u{2581}c", 22),
        ("\u{2581}ca", 23),
        ("\u{2581}cal", 24),
        ("\u{2581}call", 25),
        ("j", 26),
        ("o", 27),
        ("h", 28),
        ("n", 29),
        ("jo", 30),
        ("joh", 31),
        ("john", 32),
    ];
    let vocab: serde_json::Map<String, serde_json::Value> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), serde_json::Value::from(*v)))
        .collect();
    serde_json::json!({
        "model": {
            "type": "BPE",
            "vocab": vocab,
            "merges": [
                "a b",
                "\u{2581} ab",
                "\u{2581} c",
                "\u{2581}c a",
                "\u{2581}ca l",
                "\u{2581}cal l",
                "j o",
                "jo h",
                "joh n"
            ]
        },
        "added_tokens": [
            { "id": 100, "content": "<mask>" }
        ]
    })
    .to_string()
}

fn install_mock_ner(model_dir: &Path, tokenizer_json: Option<&str>) {
    let dir = ModelCatalog::dir(model_dir, ModelCatalog::NER);
    let tok_text = tokenizer_json
        .map(ToString::to_string)
        .unwrap_or_else(sample_bpe_tokenizer_json);
    let files = vec![
        write_stub_file(&dir, "model.onnx", b"stub-ner"),
        write_stub_file(&dir, "tokenizer.json", tok_text.as_bytes()),
    ];
    let mut entities = HashMap::new();
    entities.insert("GIVEN_NAME".to_string(), "person".to_string());
    entities.insert("SURNAME".to_string(), "person".to_string());
    entities.insert("STREET_ADDRESS".to_string(), "address".to_string());
    let m = ModelManifest {
        name: ModelCatalog::NER.to_string(),
        id: "synthetic/ner".to_string(),
        revision: "syn1".to_string(),
        ner: Some(NerSpec {
            file: "model.onnx".to_string(),
            cpu_file: String::new(),
            tokenizer: "tokenizer.json".to_string(),
            input_ids: "input_ids".to_string(),
            attention_mask: "attention_mask".to_string(),
            output: "logits".to_string(),
            max_tokens: 64,
            labels: vec![
                "O".to_string(),
                "B-GIVEN_NAME".to_string(),
                "I-GIVEN_NAME".to_string(),
                "B-SURNAME".to_string(),
                "B-STREET_ADDRESS".to_string(),
            ],
            entities,
        }),
        files,
        ..ModelManifest::default()
    };
    write_manifest(&dir, &m);
}

fn paint_box(prob: &mut [f32], pw: i32, x0: i32, y0: i32, x1: i32, y1: i32, v: f32) {
    for y in y0..y1 {
        for x in x0..x1 {
            prob[(y * pw + x) as usize] = v;
        }
    }
}

fn rec_logits_for_indices(indices: &[usize], classes: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; indices.len() * classes];
    for (s, &cls) in indices.iter().enumerate() {
        out[s * classes + cls] = 0.9;
    }
    out
}

/// Renders dark text on a white canvas using Win32 GDI so `WindowsOcrTests` has zero external font/image assets.
fn render_text_rgb(text: &str, width: i32, height: i32, x: i32, y: i32, size: i32) -> RgbImage {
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
                biHeight: -height, // top-down DIB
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
            -size,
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
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(0x0014_1414));
        let wide: Vec<u16> = text.encode_utf16().collect();
        let _ = TextOutW(hdc, x, y, &wide);
        let _ = GdiFlush();

        let n = (width * height) as usize;
        let bgra = std::slice::from_raw_parts(bits as *const u8, n * 4);
        let mut rgb = vec![0u8; n * 3];
        for i in 0..n {
            rgb[i * 3] = bgra[i * 4 + 2];
            rgb[i * 3 + 1] = bgra[i * 4 + 1];
            rgb[i * 3 + 2] = bgra[i * 4];
        }
        RgbImage { width, height, rgb }
    }
}


// ---- OcrTests: OcrMathTests ----

#[test]
fn det_size_rounds_to_32_and_caps_the_longer_side() {
    assert_eq!((1920, 1088), OcrMath::det_size(1920, 1080, 1920));
    assert_eq!((1920, 1088), OcrMath::det_size(3840, 2160, 1920));
    assert_eq!((128, 96), OcrMath::det_size(120, 80, 1920));
    assert_eq!((32, 32), OcrMath::det_size(20, 20, 1920));
}

#[test]
fn bgr_tensor_normalizes_in_bgr_order_and_rejects_short_params() {
    let img = RgbImage {
        width: 1,
        height: 1,
        rgb: vec![255, 128, 0], // R=255, G=128, B=0
    };
    let mean = [0.0, 0.5, 1.0];
    let std = [1.0, 0.5, 0.5];
    let t = OcrMath::bgr_tensor(&img, &mean, &std).unwrap();
    assert!((t[0] - 0.0).abs() < 1e-5); // B=0 -> (0-0)/1 = 0
    assert!((t[1] - ((128.0 / 255.0 - 0.5) / 0.5)).abs() < 1e-5); // G
    assert!((t[2] - 0.0).abs() < 1e-5); // R=255 -> (1-1)/0.5 = 0

    let err = OcrMath::bgr_tensor(&img, &[], &std).unwrap_err();
    assert!(matches!(err, WorkerError::Internal(_)));
}

#[test]
fn ctc_decode_collapses_repeats_and_splits_on_blanks() {
    let table = OcrMath::table(&["a".into(), "b".into()]);
    assert_eq!(vec!["", "a", "b", " "], table);
    let probs = rec_logits_for_indices(&[1, 1, 0, 1, 2, 3, 2], table.len());
    let ctc = OcrMath::ctc(&probs, 7, table.len(), &table);
    assert_eq!("aab b", ctc.text);
    assert!((ctc.confidence - 0.9).abs() < 1e-5);
    assert_eq!(vec![0, 3, 4, 5, 6], ctc.step_start);
    assert_eq!(vec![1, 3, 4, 5, 6], ctc.step_end);
}

#[test]
fn cuts_cover_text_monotonically_inside_the_crop() {
    let ctc = CtcResult {
        text: "abc".to_string(),
        confidence: 0.95,
        step_start: vec![1, 4, 8],
        step_end: vec![2, 5, 9],
    };
    let cuts = OcrMath::cuts(&ctc, 20, 256, 160, 100, 80);
    assert_eq!(4, cuts.len());
    assert_eq!(100, cuts[0]);
    assert_eq!(180, cuts[3]);
    assert!(cuts[1] > cuts[0] && cuts[2] >= cuts[1] && cuts[3] >= cuts[2]);
}

#[test]
fn ctc_and_cuts_handle_surrogate_pairs_monotonically() {
    let table = OcrMath::table(&["😀".into(), "x".into()]);
    let probs = rec_logits_for_indices(&[1, 1, 0, 2, 0, 0], table.len());
    let ctc = OcrMath::ctc(&probs, 6, table.len(), &table);
    assert_eq!("😀x", ctc.text);
    assert_eq!(3, ctc.text.encode_utf16().count());
    assert_eq!(vec![0, 0, 3], ctc.step_start);
    assert_eq!(vec![1, 1, 3], ctc.step_end);
    let cuts = OcrMath::cuts(&ctc, 6, 256, 160, 100, 80);
    assert_eq!(4, cuts.len());
    assert_eq!(100, cuts[0]);
    assert_eq!(180, cuts[3]);
    for w in cuts.windows(2) {
        assert!(w[1] >= w[0]);
    }

    // Malformed / short / zero inputs must never panic.
    let truncated = OcrMath::ctc(&probs[..12], 6, table.len(), &table);
    assert_eq!("😀", truncated.text);
    assert!(OcrMath::ctc(&probs, 6, 0, &table).text.is_empty());
    assert_eq!(vec![100, 126, 153, 180], OcrMath::cuts(&ctc, 0, 256, 160, 100, 80));
}

#[test]
fn pick_recognisers_always_keeps_main_and_picks_requested_scripts() {
    let rec = |name: &str, langs: &[&str]| OcrRecSpec {
        name: name.to_string(),
        languages: langs.iter().map(|s| (*s).to_string()).collect(),
        ..OcrRecSpec::default()
    };
    let all = vec![
        rec("main", &["en", "de"]),
        rec("latin", &["fr", "vi"]),
        rec("cyrillic", &["ru", "uk"]),
        rec("korean", &["ko"]),
    ];
    // 0.4.5 (D1/D2): every recogniser present takes part; profile languages come first.
    let p1 = OcrMath::pick_recognisers(&all, &["en-US".into(), "ru-RU".into()]);
    let n1: Vec<&str> = p1.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(vec!["main", "cyrillic", "latin", "korean"], n1);

    let p2 = OcrMath::pick_recognisers(&all, &["ja-JP".into()]);
    let n2: Vec<&str> = p2.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(vec!["main", "latin", "cyrillic", "korean"], n2);

    // A `replacesMain` recogniser reads first and main is left out.
    let mut with_vi = all.clone();
    with_vi.push(OcrRecSpec {
        replaces_main: true,
        ..rec("vietnamese", &["vi"])
    });
    let p3 = OcrMath::pick_recognisers(&with_vi, &["ko-KR".into()]);
    let n3: Vec<&str> = p3.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(vec!["vietnamese", "korean", "latin", "cyrillic"], n3);
    assert!(OcrMath::pick_recognisers(&[], &[]).is_empty());
}

/// 0.4.5: main kept only the punctuation of a Russian line at 0.89 confidence (main PC test).
#[test]
fn coverage_flags_boxes_with_too_few_characters() {
    // 300x24 box (ratio 12.5): 7.5 non-space characters needed; spaces do not count.
    assert!(!OcrMath::coverage_ok(", :  ", 300, 24));
    assert!(OcrMath::coverage_ok("Hello world", 300, 24));
    assert!(OcrMath::coverage_ok("abcdefgh", 300, 24));
    assert!(!OcrMath::coverage_ok("abcdefg", 300, 24));
    assert!(!OcrMath::coverage_ok("a b c d e f g", 300, 24));
    // Main on a Korean line: one Han character for a 97x28 box (route sim).
    assert!(!OcrMath::coverage_ok("\u{53ec}", 97, 28));
    // Short boxes are not judged; degenerate sizes pass.
    assert!(OcrMath::coverage_ok("a", 56, 24));
    assert!(OcrMath::coverage_ok("", 0, 0));
}

/// 0.4.5 route fix: a script recogniser's read counts only in its own script.
#[test]
fn own_script_reads_are_trusted_and_others_are_not() {
    assert!(OcrMath::in_own_script("\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442}, 14:30", "cyrillic"));
    assert!(!OcrMath::in_own_script("Tieng Viet co dau", "cyrillic"));
    assert!(!OcrMath::in_own_script("2026", "korean"));
    assert!(!OcrMath::in_own_script("\u{39f}\u{395}\u{3a9}", "korean"), "Greek is not Korean");
    assert!(OcrMath::in_own_script("anything", "main"));
    // Sweep: Latin and Han are neutral; one stray letter is not enough.
    assert!(OcrMath::in_own_script("\u{41d}\u{430}\u{441}\u{442}\u{440}\u{43e}\u{439}\u{43a}\u{438} Windows", "cyrillic"));
    assert!(OcrMath::in_own_script("\u{5927}\u{97d3}\u{6c11}\u{570b} \u{d55c}\u{ad6d}", "korean"));
    assert!(!OcrMath::in_own_script("Hello w\u{43e}rld", "cyrillic"));
    assert!(OcrMath::in_own_script("anything", "rec-vi"));
}

#[test]
fn latin_lookalikes_of_cyrillic_are_suspect_and_camel_case_is_not() {
    assert!(OcrMath::lookalike_suspect("Poccna, MockBa"));
    assert!(!OcrMath::lookalike_suspect("JavaScript, TypeScript"));
    // A false alarm: costs one retry, and main keeps it (the Cyrillic read is not better).
    assert!(OcrMath::lookalike_suspect("MacBook"));
    assert!(!OcrMath::lookalike_suspect("McDonald's"));
    assert!(!OcrMath::lookalike_suspect("Privacy settings and screen recording"));
    assert!(!OcrMath::lookalike_suspect("OK PDF"));
    // Sweep: the whole line must look like it.
    assert!(!OcrMath::lookalike_suspect("eBay sale today"));
    assert!(!OcrMath::lookalike_suspect("iPhone und MacBook"));
}

/// 0.4.5 route fix, measured on rendered lines (route sim): what the first recogniser reads
/// from other scripts.
#[test]
fn weakness_spots_other_scripts_from_the_first_read() {
    use br_worker::models::ocr::Weakness;
    // Russian: only punctuation, high confidence.
    assert_eq!(Weakness::Foreign, OcrMath::weakness(Some((", :  ", 0.9)), 300, 28));
    // Korean, Arabic: nothing read from a wide box.
    assert_eq!(Weakness::Foreign, OcrMath::weakness(Some(("", 0.0)), 125, 36));
    assert_eq!(Weakness::Foreign, OcrMath::weakness(None, 125, 36));
    // Greek: Greek letters in the read.
    assert_eq!(Weakness::Foreign, OcrMath::weakness(Some(("\u{3bb}\u{3bb}\u{3b7}\u{3bd}\u{3b9}", 0.86)), 200, 28));
    // Telugu read as Latin garbage at 0.67.
    assert_eq!(Weakness::Foreign, OcrMath::weakness(Some(("n5000 35630803", 0.67)), 230, 32));
    // Latin look-alikes of Cyrillic.
    assert_eq!(Weakness::Foreign, OcrMath::weakness(Some(("Poccna, MockBa", 0.95)), 170, 30));
    // Good English, dates, short icons.
    assert_eq!(Weakness::None, OcrMath::weakness(Some(("Privacy settings and screen recording", 1.0)), 330, 30));
    // Digits only with enough characters: left alone (sweep: recent script winners re-read
    // numbers as look-alike letters).
    assert_eq!(Weakness::None, OcrMath::weakness(Some(("2026-12-03 14:30", 0.98)), 160, 30));
    assert_eq!(Weakness::None, OcrMath::weakness(Some(("300", 0.99)), 40, 20));
    assert_eq!(Weakness::Weak, OcrMath::weakness(Some(("300", 0.6)), 40, 20));
    assert_eq!(Weakness::None, OcrMath::weakness(None, 30, 30));
    // Blurry English: only recent winners retry it.
    assert_eq!(Weakness::Weak, OcrMath::weakness(Some(("Settings", 0.8)), 80, 24));
}

#[test]
fn main_keeps_a_bonus_only_for_clean_reads() {
    let s = |t: &str, c: f32| OcrMath::main_score(Some((t, c)), 300, 28, 0.05);
    assert!((s("Hello world wide", 0.9) - 0.95).abs() < 1e-6);
    assert!((s(", :  ", 0.9) - 0.45).abs() < 1e-6, "no letters, too few characters: halved");
    assert!((s("Poccna, MockBa", 0.9) - 0.9).abs() < 1e-6, "look-alike: no bonus");
    assert_eq!(-1.0, OcrMath::main_score(None, 300, 28, 0.05));
    assert!((OcrMath::main_score(Some(("2026-12-03", 0.98)), 160, 30, 0.05) - 1.03).abs() < 1e-6, "digits keep their score");
    assert_eq!(None, OcrMath::alt_score("Hello world wide", 0.99, "cyrillic", 300, 28));
    assert_eq!(Some(0.99), OcrMath::alt_score("\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442} \u{43c}\u{438}\u{440}", 0.99, "cyrillic", 200, 28));
}

#[test]
fn script_hint_names_the_recogniser_for_the_first_foreign_letter() {
    assert_eq!(Some("cyrillic"), OcrMath::script_hint("abc Привет"));
    assert_eq!(Some("el"), OcrMath::script_hint("Eλληνι"));
    assert_eq!(Some("korean"), OcrMath::script_hint("한국어"));
    assert_eq!(Some("arabic"), OcrMath::script_hint("مرحبا"));
    assert_eq!(Some("devanagari"), OcrMath::script_hint("नमस्ते"));
    assert_eq!(Some("th"), OcrMath::script_hint("สวัสดี"));
    assert_eq!(Some("ta"), OcrMath::script_hint("வணக்கம்"));
    assert_eq!(Some("te"), OcrMath::script_hint("నమస్కారం"));
    assert_eq!(None, OcrMath::script_hint("plain, 中文 and Tiếng Việt"));
}

#[test]
fn retry_order_puts_hint_then_recent_winners_then_rotates_the_rest() {
    let names: Vec<String> = ["korean", "cyrillic", "arabic", "devanagari", "th"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(vec![1, 0, 2], OcrMath::retry_order(&names, Some("cyrillic"), &[], 0, 3));
    // The last slot always goes to the rotation (sweep): hint, one recent winner, rotation.
    assert_eq!(vec![1, 4, 0], OcrMath::retry_order(&names, Some("cyrillic"), &[4, 2], 0, 3));
    let eight: Vec<String> = (0..8).map(|i| format!("r{i}")).collect();
    assert_eq!(vec![0, 1, 5], OcrMath::retry_order(&eight, None, &[0, 1, 2], 5, 3));
    assert_eq!(vec![3, 4, 0], OcrMath::retry_order(&names, None, &[], 3, 3));
    assert_eq!(vec![2, 3, 4, 0, 1], OcrMath::retry_order(&names, Some("missing"), &[9], 2, 9));
    assert!(OcrMath::retry_order(&[], Some("el"), &[0], 0, 3).is_empty());
}

#[test]
fn windows_lacks_language_only_when_paddle_reads_it() {
    let codes: Vec<String> = vec!["vi-VN".into(), "en-US".into()];
    let paddle: Vec<String> = vec!["en".into(), "vi".into(), "ru".into()];
    let only_en = |c: &str| c.starts_with("en");
    assert_eq!(
        Some("vi-VN".to_string()),
        RealEngine::windows_lacks_language(&codes, &paddle, only_en)
    );
    // Windows reads every language: laptop mode may use it.
    assert_eq!(None, RealEngine::windows_lacks_language(&codes, &paddle, |_| true));
    // A language neither reads (no Paddle recogniser) does not keep Paddle.
    let xx: Vec<String> = vec!["xx-YY".into()];
    assert_eq!(None, RealEngine::windows_lacks_language(&xx, &paddle, only_en));
}


#[test]
fn boxes_extracts_separated_regions_above_thresh() {
    let pw = 64;
    let ph = 64;
    let mut prob = vec![0.0f32; (pw * ph) as usize];
    paint_box(&mut prob, pw, 8, 10, 24, 16, 0.9);
    paint_box(&mut prob, pw, 12, 34, 48, 42, 0.85);
    paint_box(&mut prob, pw, 4, 50, 12, 54, 0.35); // below box_thresh 0.45

    let exact = OcrMath::boxes(&prob, pw, ph, 128, 128, 0.2, 0.45, 0.0, 3000).unwrap();
    assert_eq!(2, exact.len());
    assert!(exact[0].y < exact[1].y);
    assert_eq!(16, exact[0].x);
    assert_eq!(20, exact[0].y);
    assert_eq!(32, exact[0].w);
    assert_eq!(12, exact[0].h);

    let unclipped = OcrMath::boxes(&prob, pw, ph, 128, 128, 0.2, 0.45, 1.0, 3000).unwrap();
    assert_eq!(2, unclipped.len());
    assert!(unclipped[0].x < 16 && unclipped[0].y < 20);
}

#[test]
fn rec_bucket_picks_smallest_fitting_width_up_to_3200() {
    assert_eq!(256, OcrMath::rec_bucket(10));
    assert_eq!(256, OcrMath::rec_bucket(256));
    assert_eq!(512, OcrMath::rec_bucket(257));
    assert_eq!(1536, OcrMath::rec_bucket(1500));
    assert_eq!(3200, OcrMath::rec_bucket(4000));
}

#[test]
fn det_canvas_landscape_1920x1080() {
    // 0.4.6 M5: same as det_size at 1920, so 1080p gets no padding.
    assert_eq!(((1920, 1088), (1920, 1088)), OcrMath::det_canvas(1920, 1080));
    assert_eq!((1920, 1088), OcrMath::det_size(1920, 1080, 1920));
}

#[test]
fn det_canvas_2560x1440() {
    // Scale 0.75: 1920x1080, rounded to 1920x1088.
    assert_eq!(((1920, 1088), (1920, 1088)), OcrMath::det_canvas(2560, 1440));
}

#[test]
fn det_canvas_portrait() {
    assert_eq!(((1088, 1920), (1088, 1920)), OcrMath::det_canvas(1080, 1920));
}

#[test]
fn det_canvas_small_screen_not_upscaled() {
    assert_eq!(((1920, 1088), (1376, 768)), OcrMath::det_canvas(1366, 768));
    // Tiny image: at least 32 per side.
    assert_eq!(((1920, 1088), (32, 32)), OcrMath::det_canvas(5, 5));
    // Ultra-wide: never wider than the canvas.
    let ((cw, ch), (dw, dh)) = OcrMath::det_canvas(5120, 1440);
    assert!(dw <= cw && dh <= ch && dw % 32 == 0 && dh % 32 == 0);
}

#[test]
fn crop_map_copies_top_left() {
    // 4x3 canvas, values = index; top-left 2x2.
    let prob: Vec<f32> = (0..12).map(|v| v as f32).collect();
    assert_eq!(vec![0.0, 1.0, 4.0, 5.0], OcrMath::crop_map(&prob, 4, 2, 2));
    assert_eq!(prob, OcrMath::crop_map(&prob, 4, 4, 3));
}

#[test]
fn bgr_tensor_padded_pads_with_zero() {
    let img = RgbImage {
        width: 2,
        height: 1,
        rgb: vec![10, 20, 30, 40, 50, 60],
    };
    let mean = [0.5f32, 0.5, 0.5];
    let std = [0.5f32, 0.5, 0.5];
    let t = OcrMath::bgr_tensor_padded(&img, 4, 2, &mean, &std).unwrap();
    assert_eq!(3 * 4 * 2, t.len());
    let plain = OcrMath::bgr_tensor(&img, &mean, &std).unwrap();
    for c in 0..3 {
        // Image row top-left, same values as the unpadded tensor.
        assert_eq!(plain[c * 2], t[c * 8]);
        assert_eq!(plain[c * 2 + 1], t[c * 8 + 1]);
        // Rest of row 0 and all of row 1 padded with 0.0.
        assert!(t[c * 8 + 2..c * 8 + 8].iter().all(|&v| v == 0.0), "channel {c}");
    }
    // Image larger than the canvas is refused.
    assert!(OcrMath::bgr_tensor_padded(&img, 1, 1, &mean, &std).is_err());
}

#[test]
fn gpu_detector_compiles_one_canvas_shape_for_two_screen_sizes() {
    // 0.4.6 M5: 1920x1080 and 2560x1440 on a fake GPU share the 1920x1088 detector shape.
    let dir = ScopedDir::new("m5-canvas");
    install_mock_ocr(dir.path(), vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
    let manifest = ModelCatalog::load(dir.path(), ModelCatalog::OCR).unwrap();
    let rec_spec = manifest.ocr.as_ref().unwrap().rec.clone();
    let gpu = common::dev_igpu();
    let det_loads = Arc::new(AtomicUsize::new(0));
    let det_shapes: Arc<std::sync::Mutex<Vec<Vec<i64>>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (loads, shapes) = (Arc::clone(&det_loads), Arc::clone(&det_shapes));
    let backend: Arc<dyn IInferenceBackend> = Arc::new(MockBackend {
        name: "Mock",
        is_ov: true,
        devices: vec![gpu.clone()],
        loader: Box::new(move |model_path, device, _| {
            let file_name = model_path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let d = device.clone();
            if file_name == "det.onnx" {
                loads.fetch_add(1, Ordering::SeqCst);
                let shapes = Arc::clone(&shapes);
                Ok(Box::new(FnSession {
                    device: d,
                    inputs: vec![spec("x", TensorType::Float32, &[1, 3, -1, -1])],
                    outputs: vec![spec("out", TensorType::Float32, &[1, 1, -1, -1])],
                    handler: Box::new(move |inputs| {
                        shapes.lock().unwrap().push(inputs[0].shape.clone());
                        let h = inputs[0].shape[2] as usize;
                        let w = inputs[0].shape[3] as usize;
                        let mut map = HashMap::new();
                        map.insert(
                            "out".into(),
                            HostTensor::f("out", vec![0.0f32; h * w], &[1, 1, h as i64, w as i64]),
                        );
                        Ok(map)
                    }),
                }))
            } else {
                Ok(Box::new(FnSession {
                    device: d,
                    inputs: vec![spec("x", TensorType::Float32, &[-1, 3, 48, -1])],
                    outputs: vec![spec("out", TensorType::Float32, &[-1, 2, 26])],
                    handler: Box::new(move |inputs| {
                        let n = inputs[0].shape[0] as usize;
                        let mut map = HashMap::new();
                        map.insert(
                            "out".into(),
                            HostTensor::f("out", vec![0.0f32; n * 2 * 26], &[n as i64, 2, 26]),
                        );
                        Ok(map)
                    }),
                }))
            }
        }),
    });
    let mut ocr = PaddleOcr::new(backend, gpu, &manifest, &rec_spec, None, None).unwrap();
    for (w, h) in [(1920, 1080), (2560, 1440)] {
        let lines = ocr
            .read(&RgbImage {
                width: w,
                height: h,
                rgb: vec![255; (w * h * 3) as usize],
            })
            .unwrap();
        assert!(lines.is_empty());
    }
    assert_eq!(1, det_loads.load(Ordering::SeqCst), "one detector shape compiled");
    let seen = det_shapes.lock().unwrap().clone();
    assert_eq!(vec![vec![1i64, 3, 1088, 1920], vec![1i64, 3, 1088, 1920]], seen);
}

#[test]
fn rec_bucket_in_accel() {
    // 0.4.6 M5b: 3 widths on GPU/NPU, equal to the 3 live recogniser shapes.
    assert_eq!(OcrMath::REC_BUCKETS_ACCEL.len(), 3);
    assert_eq!(512, OcrMath::rec_bucket_in(10, &OcrMath::REC_BUCKETS_ACCEL));
    assert_eq!(512, OcrMath::rec_bucket_in(512, &OcrMath::REC_BUCKETS_ACCEL));
    assert_eq!(1280, OcrMath::rec_bucket_in(600, &OcrMath::REC_BUCKETS_ACCEL));
    assert_eq!(3200, OcrMath::rec_bucket_in(3000, &OcrMath::REC_BUCKETS_ACCEL));
    assert_eq!(3200, OcrMath::rec_bucket_in(4000, &OcrMath::REC_BUCKETS_ACCEL));
}

// ---- OcrTests: BpeTokenizerTests ----

#[test]
fn bpe_tokenizer_encodes_metaspaces_added_tokens_and_byte_fallback_with_utf16_spans() {
    let dir = ScopedDir::new("bpe");
    let path = dir.path().join("tokenizer.json");
    fs::write(&path, sample_bpe_tokenizer_json()).unwrap();
    let tok = BpeTokenizer::load(&path).unwrap();

    let text = "ab 😀<mask>";
    let toks = tok.encode(text);
    // "ab" -> 8 ("\u{2581}ab", [0,2)), " " -> 4 ("\u{2581}", [2,3)), "😀" -> 4 byte tokens ([3,5)), "<mask>" -> 100 ([5,11))
    assert_eq!(7, toks.len());
    assert_eq!(8, toks[0].id);
    assert_eq!((0, 2), (toks[0].start, toks[0].end));
    assert_eq!(4, toks[1].id);
    assert_eq!((2, 3), (toks[1].start, toks[1].end));

    let emoji_ids: Vec<i32> = toks[2..6].iter().map(|t| t.id).collect();
    assert_eq!(vec![12, 13, 14, 15], emoji_ids);
    for t in &toks[2..6] {
        assert_eq!((3, 5), (t.start, t.end));
    }
    let last = *toks.last().unwrap();
    assert_eq!(100, last.id);
    assert_eq!((5, 11), (last.start, last.end));

    // Empty and whitespace-only inputs.
    assert!(tok.encode("").is_empty());
    let spaces = tok.encode("   ");
    assert_eq!(vec![4, 4, 4], spaces.iter().map(|t| t.id).collect::<Vec<_>>());
}

// ---- OcrTests: PiiNerLogicTests ----

#[test]
fn pii_ner_tags_maps_bio_prefixes_and_groups() {
    let mut entities = HashMap::new();
    entities.insert("GIVEN_NAME".into(), "person".into());
    entities.insert("CITY".into(), "address".into());
    let spec = NerSpec {
        labels: vec![
            "O".into(),
            "B-GIVEN_NAME".into(),
            "I-GIVEN_NAME".into(),
            "E-GIVEN_NAME".into(),
            "S-CITY".into(),
            "CITY".into(),
            "EMAIL".into(),
        ],
        entities,
        ..NerSpec::default()
    };
    let tags = PiiNer::tags(&spec);
    assert!(tags[0].is_none());
    let b = tags[1].as_ref().unwrap();
    assert_eq!(("person", "GIVEN_NAME", true), (b.entity.as_str(), b.base.as_str(), b.begin));
    let i = tags[2].as_ref().unwrap();
    assert!(!i.begin);
    let e = tags[3].as_ref().unwrap();
    assert!(!e.begin);
    let s = tags[4].as_ref().unwrap();
    assert_eq!(("address", true), (s.entity.as_str(), s.begin));
    assert!(tags[5].as_ref().unwrap().begin);
    assert!(tags[6].is_none());
}

#[test]
fn pii_ner_pick_picks_tag_at_or_above_threshold() {
    let mut entities = HashMap::new();
    entities.insert("GIVEN_NAME".into(), "person".into());
    let spec = NerSpec {
        labels: vec!["O".into(), "B-GIVEN_NAME".into()],
        entities,
        ..NerSpec::default()
    };
    let map = PiiNer::tags(&spec);
    assert_eq!((-1, 0.0), PiiNer::pick(&[2.0, 0.0], &map).unwrap());
    let (cls, p) = PiiNer::pick(&[0.0, 0.0], &map).unwrap();
    assert_eq!(1, cls);
    assert!((p - 0.5).abs() < 1e-5);
}

#[test]
fn pii_ner_spans_merges_i_tags_and_splits_on_b_tags() {
    use br_worker::models::ner::BpeToken;
    let mut entities = HashMap::new();
    entities.insert("GIVEN_NAME".into(), "person".into());
    entities.insert("SURNAME".into(), "person".into());
    let spec = NerSpec {
        labels: vec![
            "O".into(),
            "B-GIVEN_NAME".into(),
            "I-GIVEN_NAME".into(),
            "B-SURNAME".into(),
        ],
        entities,
        ..NerSpec::default()
    };
    let map = PiiNer::tags(&spec);
    let tokens = vec![
        BpeToken { id: 1, start: 0, end: 4 },
        BpeToken { id: 2, start: 4, end: 6 },
        BpeToken { id: 3, start: 7, end: 13 },
    ];
    let tags = vec![(1, 0.9), (2, 0.7), (3, 0.8)];
    let spans = PiiNer::spans(&tokens, 0, &tags, &map);
    assert_eq!(2, spans.len());
    assert_eq!((0, 6, "person".to_string()), (spans[0].0, spans[0].1, spans[0].2.clone()));
    assert!((spans[0].3 - 0.8).abs() < 1e-5);
    assert_eq!((7, 13, "person".to_string()), (spans[1].0, spans[1].1, spans[1].2.clone()));
}

#[test]
fn ner_gate_keeps_ocr_lines_on_model_missing_and_backs_off_on_failure() {
    let clock = Arc::new(AtomicI64::new(0));
    let clock_clone = Arc::clone(&clock);
    let mut gate = NerGate::with_clock(move || clock_clone.load(Ordering::Relaxed));

    let sample_lines = || {
        vec![OcrLine {
            text: "John Carter".into(),
            x: 10,
            y: 20,
            w: 80,
            h: 16,
            confidence: 0.9,
            cuts: (0..=11).map(|i| 10 + i * 7).collect(),
            entities: None,
        }]
    };

    // Empty lines never invoke NER.
    let mut calls = 0usize;
    let (empty_out, empty_miss) = gate.apply(Vec::new(), |_| {
        calls += 1;
        Ok(Vec::new())
    });
    assert!(empty_out.is_empty());
    assert!(!empty_miss);
    assert_eq!(0, calls);

    // ModelNotInstalled: keeps lines, sets entities_missing = true, does NOT back off.
    let (miss_out, miss_flag) = gate.apply(sample_lines(), |_| {
        calls += 1;
        Err(WorkerError::ModelNotInstalled("ner".into()))
    });
    assert_eq!(1, calls);
    assert!(miss_flag);
    assert_eq!(1, miss_out.len());
    assert!(miss_out[0].entities.is_none());

    // Failure: keeps lines, backs off for BACKOFF_MS.
    let (err_out, err_flag) = gate.apply(sample_lines(), |_| {
        calls += 1;
        Err(WorkerError::DeviceFailed("broken ner".into()))
    });
    assert_eq!(2, calls);
    assert!(err_flag);
    assert_eq!(1, err_out.len());
    assert_eq!(Some("DeviceFailedException"), gate.last_error.as_deref());

    // Inside backoff window: skipped without invoking closure.
    clock.store(1000, Ordering::Relaxed);
    let (_, still_miss) = gate.apply(sample_lines(), |_| {
        calls += 1;
        Ok(vec![None])
    });
    assert_eq!(2, calls);
    assert!(still_miss);

    // Past backoff window: retries and succeeds.
    clock.store(NerGate::BACKOFF_MS + 1, Ordering::Relaxed);
    let (ok_out, ok_miss) = gate.apply(sample_lines(), |_| {
        calls += 1;
        Ok(vec![Some(vec![OcrEntity {
            start: 0,
            length: 11,
            label: "person".into(),
            score: 0.95,
        }])])
    });
    assert_eq!(3, calls);
    assert!(!ok_miss);
    assert!(gate.last_error.is_none());
    assert_eq!(1, ok_out[0].entities.as_ref().unwrap().len());
}

// ---- OcrTests: WindowsOcrTests ----

#[test]
fn windows_ocr_reads_a_rendered_line() {
    let win = WindowsOcr::try_create(&["en-US".to_string()])
        .expect("Windows OCR en-US language pack must be installed");
    let img = render_text_rgb("Meeting notes for Thursday", 900, 120, 30, 40, 28);
    let lines = win.read(&img).expect("windows ocr read");
    let joined: String = lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join(" ");
    let squashed: String = joined.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        squashed.contains("Meetingnotes"),
        "unexpected Windows OCR text: {joined:?}"
    );
    for l in &lines {
        assert_eq!(l.text.encode_utf16().count() + 1, l.cuts.len());
    }
}

// ---- OcrTests: RealOcrTests / OcrDeviceTests (env-gated) ----

#[test]
#[ignore = "needs BR_OCR_MODELS"]
fn real_ocr_and_ner_when_models_installed() {
    let model_dir =
        PathBuf::from(std::env::var_os("BR_OCR_MODELS").expect("BR_OCR_MODELS must be set"));
    assert!(
        model_dir.is_dir(),
        "BR_OCR_MODELS is not a directory: {}",
        model_dir.display()
    );
    let dir = ScopedDir::new("real-ocr");
    let mut s = Settings::default();
    s.inference.model_dir = model_dir.to_string_lossy().into_owned();
    s.ocr.enabled = true;
    s.ocr.engine = "onnx".into();
    let ws = WorkerSettings::from(&s, dir.path());
    let engine = RealEngine::new(ws, dir.path().to_path_buf());
    let img = render_text_rgb("Please contact Anna Schmidt at 12 Main Street", 960, 160, 30, 40, 28);
    let mut bgra = vec![0u8; (img.width * img.height * 4) as usize];
    for i in 0..(img.width * img.height) as usize {
        bgra[i * 4] = img.rgb[i * 3 + 2];
        bgra[i * 4 + 1] = img.rgb[i * 3 + 1];
        bgra[i * 4 + 2] = img.rgb[i * 3];
        bgra[i * 4 + 3] = 255;
    }
    let input = ImageInput {
        format: "bgra8",
        bytes: &bgra,
        width: img.width,
        height: img.height,
        stride: img.width * 4,
    };
    let res = engine.ocr(&input, true).expect("real ocr");
    assert_eq!("onnx", res.engine);
    assert!(!res.lines.is_empty(), "expected non-empty OCR lines");
    assert!(
        res.lines.iter().any(|l| l.text.contains("Anna")),
        "expected an OCR line containing 'Anna', got: {:?}",
        res.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    assert!(
        res.lines.iter().any(|l| {
            l.entities
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .any(|e| e.label == "person")
        }),
        "expected at least one 'person' NER entity, got: {:?}",
        res.lines
    );
}

/// 0.4.5 sandbox check: reads every `<name>.bgra` in `BR_OCR_IMAGES` (raw BGRA, size in
/// `<name>.size` as "W H") with the installed models and writes `name<TAB>expected<TAB>got`
/// lines to `BR_OCR_REPORT` (expected from `<name>.txt`, lines joined by " | "). Languages from
/// `BR_OCR_LANGS` (default "en-US", a PC without the page's language in its profile).
#[test]
#[ignore = "needs BR_OCR_MODELS, BR_OCR_IMAGES and BR_OCR_REPORT"]
fn real_ocr_reads_image_files() {
    let var = |k: &str| PathBuf::from(std::env::var_os(k).unwrap_or_else(|| panic!("{k} must be set")));
    let model_dir = var("BR_OCR_MODELS");
    let images = var("BR_OCR_IMAGES");
    let report = var("BR_OCR_REPORT");
    let dir = ScopedDir::new("real-ocr-files");
    if let Some(logs) = std::env::var_os("BR_OCR_LOGS") {
        br_worker::hosting::Log::init(Some(PathBuf::from(logs)), "debug");
    }
    let mut s = Settings::default();
    s.inference.model_dir = model_dir.to_string_lossy().into_owned();
    s.inference.device = "cpu".into();
    s.ocr.enabled = true;
    s.ocr.engine = "onnx".into();
    s.ocr.languages = std::env::var("BR_OCR_LANGS").unwrap_or_else(|_| "en-US".into());
    let ws = WorkerSettings::from(&s, dir.path());
    let engine = RealEngine::new(ws, dir.path().to_path_buf());
    let mut names: Vec<PathBuf> = std::fs::read_dir(&images)
        .expect("BR_OCR_IMAGES")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "bgra"))
        .collect();
    names.sort();
    assert!(!names.is_empty(), "no .bgra files in {}", images.display());
    let mut out = String::new();
    for p in names {
        let size = std::fs::read_to_string(p.with_extension("size")).expect("size file");
        let mut it = size.split_whitespace().map(|v| v.parse::<i32>().expect("size"));
        let (w, h) = (it.next().expect("w"), it.next().expect("h"));
        let bgra = std::fs::read(&p).expect("bgra");
        let want = std::fs::read_to_string(p.with_extension("txt")).unwrap_or_default();
        let input = ImageInput {
            format: "bgra8",
            bytes: &bgra,
            width: w,
            height: h,
            stride: w * 4,
        };
        // First read (may load recognisers), then a second read of the same page (steady state).
        let t0 = Instant::now();
        let res = engine.ocr(&input, false).expect("real ocr");
        let first_ms = t0.elapsed().as_millis();
        let t1 = Instant::now();
        let again = engine.ocr(&input, false).expect("real ocr again");
        let second_ms = t1.elapsed().as_millis();
        let text = |r: &br_contracts::OcrResult| {
            let mut lines = r.lines.clone();
            lines.sort_by_key(|l| (l.y, l.x));
            lines.iter().map(|l| l.text.clone()).collect::<Vec<String>>().join(" | ")
        };
        let name = p.file_stem().and_then(|s| s.to_str()).unwrap_or("?").to_string();
        out.push_str(&format!(
            "{name}\t{}\t{}\t{first_ms} ms\t{second_ms} ms\t{}\n",
            want.trim().replace('\n', " | "),
            text(&res),
            if text(&again) == text(&res) { "same" } else { "second read differs" }
        ));
    }
    std::fs::write(&report, out).expect("write report");
}

#[test]
#[ignore = "needs BR_OCR_MODELS and BR_OCR_DEVICES"]
fn ocr_on_requested_devices_when_available() {
    let model_dir =
        PathBuf::from(std::env::var_os("BR_OCR_MODELS").expect("BR_OCR_MODELS must be set"));
    let devices_raw = std::env::var("BR_OCR_DEVICES").expect("BR_OCR_DEVICES must be set");
    assert!(
        ModelCatalog::load(&model_dir, ModelCatalog::OCR).is_some(),
        "OCR model manifest not found under {}",
        model_dir.display()
    );
    for dev_setting in devices_raw.split(',').map(str::trim).filter(|d| !d.is_empty()) {
        let dir = ScopedDir::new("ocr-dev");
        let mut s = Settings::default();
        s.inference.model_dir = model_dir.to_string_lossy().into_owned();
        s.ocr.device = dev_setting.to_ascii_lowercase();
        let ws = WorkerSettings::from(&s, dir.path());
        let engine = RealEngine::new(ws, dir.path().to_path_buf());
        let img = render_text_rgb("Hello BetterRecall", 480, 120, 30, 40, 28);
        let mut bgra = vec![0u8; (img.width * img.height * 4) as usize];
        for i in 0..(img.width * img.height) as usize {
            bgra[i * 4] = img.rgb[i * 3 + 2];
            bgra[i * 4 + 1] = img.rgb[i * 3 + 1];
            bgra[i * 4 + 2] = img.rgb[i * 3];
            bgra[i * 4 + 3] = 255;
        }
        let input = ImageInput {
            format: "bgra8",
            bytes: &bgra,
            width: img.width,
            height: img.height,
            stride: img.width * 4,
        };
        let res = engine.ocr(&input, false).expect("device ocr");
        assert_eq!("onnx", res.engine);
        assert!(!res.lines.is_empty(), "expected non-empty OCR lines on {dev_setting}");
        let hello = engine.hello(768).expect("hello");
        let ocr_dev = hello
            .ocr_device
            .as_deref()
            .expect("hello().ocr_device must be populated");
        assert!(!ocr_dev.is_empty());
        if !dev_setting.eq_ignore_ascii_case("auto") {
            assert!(
                ocr_dev
                    .to_ascii_lowercase()
                    .contains(&dev_setting.to_ascii_lowercase()),
                "requested ocr device {dev_setting:?}, got {ocr_dev:?}"
            );
        }
    }
}

// ---- BatchHOcrTests ----

#[test]
fn c12_non_finite_detector_or_recogniser_output_fails_device() {
    assert!(PaddleOcr::all_finite(&[0.0, 1.0, -3.5]));
    let mut big = vec![0.0f32; 1_000_000];
    big[999_999] = f32::NAN;
    assert!(!PaddleOcr::all_finite(&big));
    big[999_999] = f32::INFINITY;
    assert!(!PaddleOcr::all_finite(&big));
    big[999_999] = f32::NEG_INFINITY;
    assert!(!PaddleOcr::all_finite(&big));

    let dir = ScopedDir::new("c12-nan");
    install_mock_ocr(dir.path(), vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
    let manifest = ModelCatalog::load(dir.path(), ModelCatalog::OCR).unwrap();
    let rec_spec = manifest.ocr.as_ref().unwrap().rec.clone();

    for (case, nan_in_det) in [("det", true), ("rec", false)] {
        let cpu = dev_cpu();
        let backend: Arc<dyn IInferenceBackend> = Arc::new(MockBackend {
            name: "Mock",
            is_ov: false,
            devices: vec![cpu.clone()],
            loader: Box::new(move |model_path, device, _| {
                let file_name = model_path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                let d = device.clone();
                if file_name == "det.onnx" {
                    Ok(Box::new(FnSession {
                        device: d,
                        inputs: vec![spec("x", TensorType::Float32, &[1, 3, -1, -1])],
                        outputs: vec![spec("out", TensorType::Float32, &[1, 1, -1, -1])],
                        handler: Box::new(move |inputs| {
                            let h = inputs[0].shape[2] as usize;
                            let w = inputs[0].shape[3] as usize;
                            let mut prob = vec![0.0f32; h * w];
                            if nan_in_det {
                                prob[h * w - 1] = f32::NAN;
                            } else {
                                paint_box(&mut prob, w as i32, 4, 4, 28, 28, 0.9);
                            }
                            let mut map = HashMap::new();
                            map.insert(
                                "out".into(),
                                HostTensor::f("out", prob, &[1, 1, h as i64, w as i64]),
                            );
                            Ok(map)
                        }),
                    }))
                } else {
                    let steps = if nan_in_det { 4usize } else { 2usize };
                    Ok(Box::new(FnSession {
                        device: d,
                        inputs: vec![spec("x", TensorType::Float32, &[-1, 3, 48, -1])],
                        outputs: vec![spec("out", TensorType::Float32, &[-1, steps as i64, 26])],
                        handler: Box::new(move |inputs| {
                            let n = inputs[0].shape[0] as usize;
                            let mut probs = vec![0.0f32; n * steps * 26];
                            if !nan_in_det {
                                probs[1] = 0.9; // step 0: 'a'
                                probs[26] = f32::NAN; // step 1: NaN would otherwise pick blank (index 0)
                            }
                            let mut map = HashMap::new();
                            map.insert(
                                "out".into(),
                                HostTensor::f("out", probs, &[n as i64, steps as i64, 26]),
                            );
                            Ok(map)
                        }),
                    }))
                }
            }),
        });

        let mut ocr = PaddleOcr::new(backend, cpu, &manifest, &rec_spec, None, Some(false)).unwrap();
        let err = ocr
            .read(&RgbImage {
                width: 32,
                height: 32,
                rgb: vec![255; 32 * 32 * 3],
            })
            .unwrap_err();
        assert!(matches!(err, WorkerError::DeviceFailed(_)), "case={case}: {err:?}");
        assert!(
            err.wire_message().contains("not finite"),
            "case={case}: {}",
            err.wire_message()
        );
    }
}

// ---- Sweep2FTests ----

#[test]
fn outer_cuts_pin_to_crop_edges_and_cover_first_glyph() {
    // 1. Single char spans the whole box.
    let single = CtcResult {
        text: "A".into(),
        confidence: 0.9,
        step_start: vec![3],
        step_end: vec![4],
    };
    assert_eq!(vec![20, 60], OcrMath::cuts(&single, 10, 256, 48, 20, 40));

    // 2. Drifting steps still pin outer cuts to crop edges monotonically.
    let drift = CtcResult {
        text: "abc".into(),
        confidence: 0.9,
        step_start: vec![0, 5, 19],
        step_end: vec![2, 8, 19],
    };
    let cuts = OcrMath::cuts(&drift, 20, 256, 64, 50, 120);
    assert_eq!(50, cuts[0]);
    assert_eq!(170, cuts[3]);
    assert!(cuts[1] <= cuts[2] && cuts[2] <= cuts[3]);

    // 3. Entity starting at index 0 ("Anna") starts right at line.x (100) so the first glyph is covered.
    let line = CtcResult {
        text: "Anna Schmidt".into(),
        confidence: 0.95,
        step_start: vec![2, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25],
        step_end: vec![3, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26],
    };
    let cuts = OcrMath::cuts(&line, 30, 256, 180, 100, 120);
    let x0 = cuts[0];
    let x1 = cuts[4];
    assert_eq!(100, x0);
    assert!(x1 > x0 && x1 <= 220);
}

fn ocr_ner_mock_backend(
    emit_det_box: bool,
    ner_fails: Arc<AtomicBool>,
    ner_loads: Arc<AtomicUsize>,
    warmup_only_empty_boxes: bool,
) -> Arc<dyn IInferenceBackend> {
    let cpu = dev_cpu();
    Arc::new(MockBackend {
        name: "Mock",
        is_ov: false,
        devices: vec![cpu],
        loader: Box::new(move |model_path, device, _| {
            let folder = model_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("");
            let file = model_path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if folder == "ner" {
                ner_loads.fetch_add(1, Ordering::Relaxed);
                if ner_fails.load(Ordering::Relaxed) {
                    return Err(WorkerError::DeviceFailed("broken ner model".into()));
                }
                let d = device.clone();
                return Ok(Box::new(FnSession {
                    device: d,
                    inputs: vec![
                        spec("input_ids", TensorType::Int64, &[1, -1]),
                        spec("attention_mask", TensorType::Int64, &[1, -1]),
                    ],
                    outputs: vec![spec("logits", TensorType::Float32, &[1, -1, 5])],
                    handler: Box::new(|inputs| {
                        let seq = inputs[0].shape[1] as usize;
                        let mut logits = vec![0.0f32; seq * 5];
                        for t in 0..seq {
                            logits[t * 5] = 5.0; // O
                        }
                        if seq >= 5 {
                            // [<bos>, "\u{2581}call"(1), "\u{2581}"(2), "john"(3), <eos>(4)] -> tag token index 3 ("john")
                            logits[3 * 5 + 1] = 10.0; // B-GIVEN_NAME
                            logits[3 * 5] = 0.0;
                        }
                        let mut map = HashMap::new();
                        map.insert(
                            "logits".into(),
                            HostTensor::f("logits", logits, &[1, seq as i64, 5]),
                        );
                        Ok(map)
                    }),
                }));
            }
            if file == "det.onnx" {
                let d = device.clone();
                return Ok(Box::new(FnSession {
                    device: d,
                    inputs: vec![spec("x", TensorType::Float32, &[1, 3, -1, -1])],
                    outputs: vec![spec("out", TensorType::Float32, &[1, 1, -1, -1])],
                    handler: Box::new(move |inputs| {
                        let h = inputs[0].shape[2] as i32;
                        let w = inputs[0].shape[3] as i32;
                        let mut prob = vec![0.0f32; (w * h) as usize];
                        // warm_up uses 320x96; real tests use smaller 64x64 frame unless warmup_only_empty_boxes
                        let is_warmup = w == 320 && h == 96;
                        if emit_det_box && !(warmup_only_empty_boxes && !is_warmup) {
                            paint_box(&mut prob, w, 4, 4, (w - 4).max(8), (h - 4).max(8), 0.9);
                        }
                        let mut map = HashMap::new();
                        map.insert(
                            "out".into(),
                            HostTensor::f("out", prob, &[1, 1, h as i64, w as i64]),
                        );
                        Ok(map)
                    }),
                }));
            }
            // rec.onnx: spell "call john" (1-based dict indices: c=3 a=1 l=13 blank=0 l=13 space=25 j=11 o=16 h=9 n=15)
            let d = device.clone();
            Ok(Box::new(FnSession {
                device: d,
                inputs: vec![spec("x", TensorType::Float32, &[-1, 3, 48, -1])],
                outputs: vec![spec("out", TensorType::Float32, &[-1, 10, 26])],
                handler: Box::new(|inputs| {
                    let n = inputs[0].shape[0] as usize;
                    let seq = rec_logits_for_indices(&[3, 1, 13, 0, 13, 25, 11, 16, 9, 15], 26);
                    let mut all = Vec::with_capacity(n * seq.len());
                    for _ in 0..n {
                        all.extend_from_slice(&seq);
                    }
                    let mut map = HashMap::new();
                    map.insert(
                        "out".into(),
                        HostTensor::f("out", all, &[n as i64, 10, 26]),
                    );
                    Ok(map)
                }),
            }))
        }),
    })
}

fn ocr_request(w: i32, h: i32, entities: bool) -> WorkerRequest {
    WorkerRequest {
        id: 1,
        op: "ocr".into(),
        format: Some("bgra8".into()),
        width: Some(w),
        height: Some(h),
        stride: Some(w * 4),
        entities: Some(entities),
        ..Default::default()
    }
}

#[test]
fn ner_success_attaches_entities() {
    let dir = ScopedDir::new("s2f-ok");
    let models = dir.path().join("models");
    install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
    install_mock_ner(&models, None);
    let s = test_settings(dir.path(), |x| x.inference.device = "cpu".into());
    let b = ocr_ner_mock_backend(
        true,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
        false,
    );
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());

    let resp = send_req(&h, &ocr_request(64, 64, true), &bgra_pixel_bytes(64, 64));
    assert!(resp.ok, "{:?}", resp.error);
    let ocr = resp.ocr.unwrap();
    assert!(!ocr.entities_missing);
    assert_eq!(1, ocr.lines.len());
    assert_eq!("call john", ocr.lines[0].text);
    let ents = ocr.lines[0].entities.as_ref().unwrap();
    assert_eq!(1, ents.len());
    assert_eq!("person", ents[0].label);
    assert_eq!(5, ents[0].start);
    assert_eq!(4, ents[0].length);
}

#[test]
fn missing_ner_model_returns_ocr_lines_with_entities_missing() {
    let dir = ScopedDir::new("s2f-miss");
    let models = dir.path().join("models");
    install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
    let s = test_settings(dir.path(), |x| x.inference.device = "cpu".into());
    let b = ocr_ner_mock_backend(
        true,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
        false,
    );
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());

    let resp = send_req(&h, &ocr_request(64, 64, true), &bgra_pixel_bytes(64, 64));
    assert!(resp.ok, "{:?}", resp.error);
    let ocr = resp.ocr.unwrap();
    assert!(ocr.entities_missing);
    assert_eq!(1, ocr.lines.len());
    assert!(ocr.lines[0].entities.is_none());
}

#[test]
fn broken_ner_model_backs_off_and_still_returns_ocr_lines() {
    let dir = ScopedDir::new("s2f-broken");
    let models = dir.path().join("models");
    install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
    install_mock_ner(&models, None);
    let s = test_settings(dir.path(), |x| x.inference.device = "cpu".into());
    let ner_loads = Arc::new(AtomicUsize::new(0));
    let b = ocr_ner_mock_backend(
        true,
        Arc::new(AtomicBool::new(true)),
        Arc::clone(&ner_loads),
        false,
    );
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());

    let r1 = send_req(&h, &ocr_request(64, 64, true), &bgra_pixel_bytes(64, 64));
    assert!(r1.ok);
    let o1 = r1.ocr.unwrap();
    assert!(o1.entities_missing);
    assert_eq!(1, o1.lines.len());
    let loads_after_first = ner_loads.load(Ordering::Relaxed);
    assert!(loads_after_first >= 1);

    let r2 = send_req(&h, &ocr_request(64, 64, true), &bgra_pixel_bytes(64, 64));
    assert!(r2.ok);
    let o2 = r2.ocr.unwrap();
    assert!(o2.entities_missing);
    assert_eq!(1, o2.lines.len());
    assert_eq!(loads_after_first, ner_loads.load(Ordering::Relaxed));
}

#[test]
fn no_lines_skip_the_ner() {
    let dir = ScopedDir::new("s2f-nolines");
    let models = dir.path().join("models");
    install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
    install_mock_ner(&models, None);
    let s = test_settings(dir.path(), |x| x.inference.device = "cpu".into());
    let ner_loads = Arc::new(AtomicUsize::new(0));
    let b = ocr_ner_mock_backend(
        true,
        Arc::new(AtomicBool::new(true)),
        Arc::clone(&ner_loads),
        true,
    );
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());

    let resp = send_req(&h, &ocr_request(64, 64, true), &bgra_pixel_bytes(64, 64));
    assert!(resp.ok, "{:?}", resp.error);
    let ocr = resp.ocr.unwrap();
    assert!(ocr.lines.is_empty());
    assert!(!ocr.entities_missing);
    assert_eq!(0, ner_loads.load(Ordering::Relaxed));
}

// ---- Sweep3ITests (C17 box cap) ----

fn c17_blobs(pw: i32, ph: i32, count: usize) -> Vec<f32> {
    // Separate 4x4 blobs on a grid with 2-pixel gaps (mirrors Sweep3ITests.Blobs).
    let mut prob = vec![0.0f32; (pw * ph) as usize];
    let per_row = (pw / 6) as usize;
    for n in 0..count {
        let x0 = ((n % per_row) * 6) as i32;
        let y0 = ((n / per_row) * 6) as i32;
        paint_box(&mut prob, pw, x0, y0, x0 + 4, y0 + 4, 0.9);
    }
    prob
}

#[test]
fn c17_box_cap_fails_the_read_instead_of_stopping_part_way() {
    let pw = 60;
    let ph = 60;
    assert_eq!(
        5,
        OcrMath::boxes(&c17_blobs(pw, ph, 5), pw, ph, pw, ph, 0.2, 0.45, 1.4, 5)
            .unwrap()
            .len()
    );
    let err = OcrMath::boxes(&c17_blobs(pw, ph, 6), pw, ph, pw, ph, 0.2, 0.45, 1.4, 5)
        .unwrap_err();
    assert!(matches!(err, WorkerError::OcrOverflow(_)));
    assert!(err.wire_message().starts_with("Device failed: "));

    // Default 3000 cap (360x360 fits 60x60 = 3600 4x4 blobs with 2-px gaps).
    let err_default = OcrMath::boxes(
        &c17_blobs(360, 360, 3001),
        360,
        360,
        360,
        360,
        0.2,
        0.45,
        1.4,
        OcrMath::DEFAULT_MAX_BOXES,
    )
    .unwrap_err();
    assert!(matches!(err_default, WorkerError::OcrOverflow(_)));
}

// ---- Sweep3JWorkerTests ----

fn build_c6_ner_session(inject_non_finite: Option<f32>) -> PiiNer {
    let dir = ScopedDir::new("s3j-c6");
    let models = dir.path().join("models");
    install_mock_ner(&models, None);
    let manifest = ModelCatalog::load(&models, ModelCatalog::NER).unwrap();
    let cpu = dev_cpu();
    let backend = MockBackend {
        name: "Mock",
        is_ov: false,
        devices: vec![cpu.clone()],
        loader: Box::new(move |_, device, _| {
            let d = device.clone();
            Ok(Box::new(FnSession {
                device: d,
                inputs: vec![
                    spec("input_ids", TensorType::Int64, &[1, -1]),
                    spec("attention_mask", TensorType::Int64, &[1, -1]),
                ],
                outputs: vec![spec("logits", TensorType::Float32, &[1, -1, 5])],
                handler: Box::new(move |inputs| {
                    let seq = inputs[0].shape[1] as usize;
                    let mut logits = vec![0.0f32; seq * 5];
                    for t in 0..seq {
                        logits[t * 5] = 5.0;
                    }
                    if seq >= 3 {
                        logits[1 * 5 + 1] = 10.0; // B-GIVEN_NAME
                        logits[1 * 5] = 0.0;
                    }
                    if let Some(bad) = inject_non_finite {
                        logits[seq * 5 - 1] = bad;
                    }
                    let mut map = HashMap::new();
                    map.insert(
                        "logits".into(),
                        HostTensor::f("logits", logits, &[1, seq as i64, 5]),
                    );
                    Ok(map)
                }),
            }))
        }),
    };
    PiiNer::new(&backend, &cpu, &manifest, None).unwrap()
}

#[test]
fn c6_non_finite_logit_anywhere_fails_the_device() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let ner = build_c6_ner_session(Some(bad));
        let err = ner.find(&["call john".into()]).unwrap_err();
        assert!(matches!(err, WorkerError::DeviceFailed(_)));
        assert!(err.wire_message().contains("not finite"));

        let pick_err = PiiNer::pick(&[0.0, bad], &[]).unwrap_err();
        assert!(matches!(pick_err, WorkerError::DeviceFailed(_)));
    }
}

#[test]
fn c6_finite_logits_still_tag() {
    let ner = build_c6_ner_session(None);
    let found = ner.find(&["call john".into()]).unwrap();
    assert_eq!(1, found.len());
    let ents = found[0].as_ref().unwrap();
    assert_eq!(1, ents.len());
    assert_eq!("person", ents[0].label);
}

// ---- Sweep3KTests ----

fn reference_rescan_bpe(
    mut symbols: Vec<(i32, usize, usize)>,
    merges: &HashMap<(i32, i32), (i32, i32)>,
) -> Vec<(i32, usize, usize)> {
    loop {
        let mut best_idx = None;
        let mut best_rank = i32::MAX;
        let mut best_id = 0;
        for i in 0..symbols.len().saturating_sub(1) {
            if let Some(&(rank, id)) = merges.get(&(symbols[i].0, symbols[i + 1].0))
                && rank < best_rank
            {
                best_rank = rank;
                best_id = id;
                best_idx = Some(i);
            }
        }
        let Some(i) = best_idx else {
            break;
        };
        let merged = (best_id, symbols[i].1, symbols[i + 1].2);
        symbols[i] = merged;
        symbols.remove(i + 1);
    }
    symbols
}

#[test]
fn bpe_merge_matches_the_rescanning_algorithm() {
    let dir = ScopedDir::new("s3k-bpe-cmp");
    let vocab_obj: serde_json::Map<String, serde_json::Value> = [
        ("<pad>", 0),
        ("<eos>", 1),
        ("<bos>", 2),
        ("<unk>", 3),
        ("\u{2581}", 4),
        ("a", 5),
        ("b", 6),
        ("c", 7),
        ("d", 8),
        ("aa", 9),
        ("ab", 10),
        ("aaab", 11),
        ("ba", 12),
        ("cd", 13),
        ("\u{2581}aaab", 14),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), serde_json::Value::from(v)))
    .collect();
    let tok_json = serde_json::json!({
        "model": {
            "type": "BPE",
            "vocab": vocab_obj,
            "merges": [
                "a a",
                "a b",
                "aa ab",
                "\u{2581} aaab",
                "b a",
                "c d"
            ]
        }
    });
    let tok_path = dir.path().join("tokenizer.json");
    fs::write(&tok_path, serde_json::to_vec(&tok_json).unwrap()).unwrap();
    let tok = BpeTokenizer::load(&tok_path).unwrap();

    let mut merges_map = HashMap::new();
    merges_map.insert((5, 5), (0, 9));
    merges_map.insert((5, 6), (1, 10));
    merges_map.insert((9, 10), (2, 11));
    merges_map.insert((4, 11), (3, 14));
    merges_map.insert((6, 5), (4, 12));
    merges_map.insert((7, 8), (5, 13));

    for text in ["aaab", "aaabaaab", "aaabcdbaaa", "abaaab", "baaabacd"] {
        let actual = tok.encode(text);
        let mut syms = vec![(4, 0, 0)];
        let mut u16_pos = 0usize;
        for ch in text.chars() {
            let id = vocab_obj[&ch.to_string()].as_i64().unwrap() as i32;
            let len = ch.len_utf16();
            syms.push((id, u16_pos, u16_pos + len));
            u16_pos += len;
        }
        let expected = reference_rescan_bpe(syms, &merges_map);
        let actual_tuples: Vec<(i32, usize, usize)> =
            actual.iter().map(|t| (t.id, t.start, t.end)).collect();
        assert_eq!(expected, actual_tuples, "text={text}");
    }
}

#[test]
fn bpe_long_word_is_not_quadratic() {
    let dir = ScopedDir::new("s3k-bpe-long");
    let tok_json = serde_json::json!({
        "model": {
            "type": "BPE",
            "vocab": {
                "<pad>": 0, "<eos>": 1, "<bos>": 2, "<unk>": 3, "\u{2581}": 4,
                "a": 5, "aa": 6, "aaaa": 7, "aaaaaaaa": 8
            },
            "merges": ["a a", "aa aa", "aaaa aaaa"]
        }
    });
    let tok_path = dir.path().join("tokenizer.json");
    fs::write(&tok_path, serde_json::to_vec(&tok_json).unwrap()).unwrap();
    let tok = BpeTokenizer::load(&tok_path).unwrap();

    let word = "a".repeat(32_768);
    let started = Instant::now();
    let toks = tok.encode(&word);
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_secs_f64() < 5.0,
        "BPE took {:.2}s on 32K word",
        elapsed.as_secs_f64()
    );
    // 1 meta token + 4096 "aaaaaaaa" tokens
    assert_eq!(4097, toks.len());
}


#[test]
fn hello_survives_an_ocr_preload_that_throws_anything() {
    let dir = ScopedDir::new("s3k-c14");
    let models = dir.path().join("models");
    // Empty det.mean causes OcrMath::bgr_tensor inside warm_up to return Internal error.
    install_mock_ocr(&models, Vec::new(), Vec::new());
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.privacy.nsfw_filter = false;
    });
    let b = ocr_ner_mock_backend(
        true,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
        false,
    );
    let engine = RealEngine::with_backends(s, dir.path().to_path_buf(), Arc::clone(&b), b);
    let hello = engine.hello(768).expect("hello must survive OCR preload throw");
    assert!(hello.ocr_device.is_none());
}

// ---- 0.4.4: hello answers at once, models load in the background ----

/// Holds every load of graphs in a folder until `open()`; counts the loads that reached it.
struct Gate {
    open: std::sync::Mutex<bool>,
    cv: std::sync::Condvar,
    reached: AtomicUsize,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            open: std::sync::Mutex::new(false),
            cv: std::sync::Condvar::new(),
            reached: AtomicUsize::new(0),
        })
    }

    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }

    fn wait_reached(&self, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        while self.reached.load(Ordering::Acquire) == 0 {
            if Instant::now() > until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

struct GatedBackend {
    inner: Arc<dyn IInferenceBackend>,
    folder: &'static str,
    gate: Arc<Gate>,
}

impl IInferenceBackend for GatedBackend {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn version(&self) -> &str {
        self.inner.version()
    }
    fn npu_driver_version(&self) -> &str {
        self.inner.npu_driver_version()
    }
    fn devices(&self) -> &[DeviceInfo] {
        self.inner.devices()
    }
    fn is_openvino_backend(&self) -> bool {
        self.inner.is_openvino_backend()
    }
    fn is_onnx_backend(&self) -> bool {
        self.inner.is_onnx_backend()
    }
    fn load(
        &self,
        model_path: &Path,
        device: &DeviceInfo,
        cache_dir: Option<&Path>,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
        let folder = model_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if folder == self.folder {
            self.gate.reached.fetch_add(1, Ordering::AcqRel);
            let mut open = self.gate.open.lock().unwrap();
            while !*open {
                open = self.gate.cv.wait(open).unwrap();
            }
        }
        self.inner.load(model_path, device, cache_dir, static_shapes)
    }
}

fn ocr_input(bytes: &[u8], w: i32, h: i32) -> ImageInput<'_> {
    ImageInput {
        format: "bgra8",
        width: w,
        height: h,
        stride: w * 4,
        bytes,
    }
}

#[test]
fn ocr_route_uses_windows_ocr_only_while_paddle_loads() {
    use br_worker::engine::real::OcrRoute;
    let route = RealEngine::ocr_route;
    assert_eq!(OcrRoute::Windows, route("windows", false, true, None));
    assert_eq!(OcrRoute::Windows, route("windows", true, false, Some(false)));
    assert_eq!(OcrRoute::Paddle, route("onnx", true, false, None));
    assert_eq!(OcrRoute::Paddle, route("onnx", true, true, Some(true)));
    // Not preloaded (or its preload failed): PaddleOCR loads on the request, as before 0.4.4.
    assert_eq!(OcrRoute::Paddle, route("onnx", false, false, Some(true)));
    assert_eq!(OcrRoute::WindowsStandIn, route("onnx", false, true, None));
    assert_eq!(OcrRoute::WindowsStandIn, route("onnx", false, true, Some(true)));
    // No Windows OCR language pack: wait for PaddleOCR.
    assert_eq!(OcrRoute::WaitForPaddle, route("onnx", false, true, Some(false)));
}

#[test]
fn hello_answers_before_the_embedder_loads_and_ocr_is_served_meanwhile() {
    let dir = ScopedDir::new("preload-emb");
    let models = dir.path().join("models");
    install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
    common::install_embedding_gemma(&models, None);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.privacy.nsfw_filter = false;
    });
    let gate = Gate::new();
    let onnx: Arc<dyn IInferenceBackend> =
        Arc::new(br_worker::inference::onnx::OnnxBackend::new(true).unwrap());
    let main: Arc<dyn IInferenceBackend> = Arc::new(GatedBackend {
        inner: onnx,
        folder: ModelCatalog::EMBEDDING_GEMMA,
        gate: Arc::clone(&gate),
    });
    let ocr_backend = ocr_ner_mock_backend(
        true,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
        false,
    );
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), main, ocr_backend)
        .with_background_preload();
    let h = RequestHandler::new(&engine, || s.clone());

    let started = Instant::now();
    let hello = send_req(
        &h,
        &WorkerRequest {
            id: 1,
            op: "hello".into(),
            ..Default::default()
        },
        &[],
    )
    .hello
    .expect("hello");
    assert!(started.elapsed() < Duration::from_secs(10));
    // Nothing is claimed for the device while it loads; the only installed embedder is certain.
    assert_eq!("none", hello.device);
    assert_eq!("synthetic/embeddinggemma-2", hello.model);
    assert_eq!("syn1", hello.revision);
    assert!(hello.nsfw_device.is_none());

    // PaddleOCR loads first; the embedder is held at the gate after it.
    assert!(gate.wait_reached(Duration::from_secs(30)), "embedder load never started");
    assert!(engine.loading());
    assert!(engine.preload().embedder);
    assert!(!engine.preload().ocr);
    let ocr = send_req(&h, &ocr_request(64, 64, false), &bgra_pixel_bytes(64, 64));
    assert!(ocr.ok, "{:?}", ocr.error);
    let ocr = ocr.ocr.unwrap();
    assert_eq!("onnx", ocr.engine);
    assert_eq!("call john", ocr.lines[0].text);

    let embed = send_req(
        &h,
        &WorkerRequest {
            id: 3,
            op: "embed_text".into(),
            text: Some("x".into()),
            kind: Some("query".into()),
            ..Default::default()
        },
        &[],
    );
    assert!(!embed.ok);
    assert_eq!(Some("Model loading: embedder."), embed.error.as_deref());
    assert!(embed.model.is_none());

    gate.open();
    assert!(engine.wait_preloaded(Duration::from_secs(60)));
    assert!(!engine.loading());
    assert!(!engine.embed_text("x", TextKind::Query).unwrap().is_empty());
    let again = engine.hello(768).unwrap();
    assert_eq!("CPU", again.device);
    assert_eq!("syn1", again.revision);
}

#[test]
fn windows_ocr_stands_in_while_paddle_ocr_loads() {
    let dir = ScopedDir::new("preload-ocr");
    let models = dir.path().join("models");
    install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.privacy.nsfw_filter = false;
    });
    let gate = Gate::new();
    let mock = ocr_ner_mock_backend(
        true,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
        false,
    );
    let gated: Arc<dyn IInferenceBackend> = Arc::new(GatedBackend {
        inner: mock,
        folder: ModelCatalog::OCR,
        gate: Arc::clone(&gate),
    });
    let engine =
        RealEngine::with_backends(s, dir.path().to_path_buf(), Arc::clone(&gated), gated)
            .with_background_preload();
    let hello = engine.hello(768).unwrap();
    assert!(hello.ocr_device.is_none(), "PaddleOCR is still loading");
    assert!(gate.wait_reached(Duration::from_secs(30)), "PaddleOCR load never started");
    assert!(engine.preload().ocr);

    let windows_here = WindowsOcr::try_create(&[]).is_some();
    if !windows_here {
        // No language pack on this PC: the request waits for PaddleOCR.
        let g = Arc::clone(&gate);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            g.open();
        });
    }
    let bytes = bgra_pixel_bytes(64, 64);
    let first = engine.ocr(&ocr_input(&bytes, 64, 64), false).expect("ocr while loading");
    if windows_here {
        assert_eq!("windows", first.engine, "Windows OCR stands in");
        assert!(engine.preload().ocr, "the stand-in did not wait for PaddleOCR");
    } else {
        assert_eq!("onnx", first.engine);
    }

    gate.open();
    assert!(engine.wait_preloaded(Duration::from_secs(30)));
    let after = engine.ocr(&ocr_input(&bytes, 64, 64), false).expect("ocr after load");
    assert_eq!("onnx", after.engine);
    assert_eq!("call john", after.lines[0].text);
    assert!(engine.hello(768).unwrap().ocr_device.is_some());
}

// ---- 0.4.4: power-limited laptop mode and OCR ----

#[test]
fn ocr_route_for_power_prefers_windows_ocr_when_it_can_read() {
    use br_worker::engine::real::OcrRoute;
    let route = RealEngine::ocr_route_for_power;
    assert_eq!(OcrRoute::WindowsForPower, route("onnx", true, true, false, None));
    assert_eq!(OcrRoute::WindowsForPower, route("onnx", true, false, true, Some(true)));
    // No Windows OCR language pack: PaddleOCR keeps reading.
    assert_eq!(OcrRoute::Paddle, route("onnx", true, true, false, Some(false)));
    assert_eq!(OcrRoute::WaitForPaddle, route("onnx", true, false, true, Some(false)));
    // `ocr.engine` windows and no power preference behave as before.
    assert_eq!(OcrRoute::Windows, route("windows", true, false, false, None));
    assert_eq!(OcrRoute::Paddle, route("onnx", false, true, false, Some(true)));
}

#[test]
fn laptop_on_battery_reads_with_windows_ocr_and_paddle_returns_on_ac() {
    use br_contracts::LaptopMode;
    use br_worker::hosting::PowerWatch;
    if WindowsOcr::try_create(&[]).is_none() {
        eprintln!("no Windows OCR language pack on this PC: skipped");
        return;
    }
    let dir = ScopedDir::new("laptop-ocr");
    let models = dir.path().join("models");
    install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.privacy.nsfw_filter = false;
    });
    let gate = Gate::new();
    let mock = ocr_ner_mock_backend(
        true,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
        false,
    );
    let gated: Arc<dyn IInferenceBackend> = Arc::new(GatedBackend {
        inner: mock,
        folder: ModelCatalog::OCR,
        gate: Arc::clone(&gate),
    });
    let battery = Arc::new(AtomicBool::new(true));
    let b = Arc::clone(&battery);
    let watch = PowerWatch::with_source(
        LaptopMode::NpuElseCpu,
        true,
        Box::new(move || b.load(Ordering::Acquire)),
    )
    .recheck_every(Duration::ZERO);
    let engine = RealEngine::with_backends(s, dir.path().to_path_buf(), Arc::clone(&gated), gated)
        .with_background_preload()
        .with_power_watch(watch);
    let hello = engine.hello(768).unwrap();
    assert!(
        hello.ocr_device.as_deref().is_some_and(|d| d.starts_with("windows ")),
        "{:?}",
        hello.ocr_device
    );
    assert!(!engine.preload().ocr, "no PaddleOCR load on battery");
    let bytes = bgra_pixel_bytes(64, 64);
    let on_battery = engine.ocr(&ocr_input(&bytes, 64, 64), false).unwrap();
    assert_eq!("windows", on_battery.engine);
    assert_eq!(0, gate.reached.load(Ordering::Acquire));

    // Back on AC: PaddleOCR loads in the background, Windows OCR stands in meanwhile.
    battery.store(false, Ordering::Release);
    let switching = engine.ocr(&ocr_input(&bytes, 64, 64), false).unwrap();
    assert_eq!("windows", switching.engine);
    assert!(gate.wait_reached(Duration::from_secs(30)), "PaddleOCR load never started");
    gate.open();
    assert!(engine.wait_preloaded(Duration::from_secs(30)));
    let on_ac = engine.ocr(&ocr_input(&bytes, 64, 64), false).unwrap();
    assert_eq!("onnx", on_ac.engine);

    // On battery again: Windows OCR reads, PaddleOCR stays loaded for AC.
    battery.store(true, Ordering::Release);
    assert_eq!("windows", engine.ocr(&ocr_input(&bytes, 64, 64), false).unwrap().engine);
}

#[test]
fn an_explicit_ocr_device_keeps_paddle_ocr_on_battery() {
    let dir = ScopedDir::new("laptop-ocr-explicit");
    let models = dir.path().join("models");
    install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.ocr.device = "cpu".into();
        x.privacy.nsfw_filter = false;
    });
    let mock = ocr_ner_mock_backend(
        true,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
        false,
    );
    let engine = RealEngine::with_backends(s, dir.path().to_path_buf(), Arc::clone(&mock), mock)
        .with_power(br_contracts::PowerState {
            power_limited: true,
            on_battery: true,
        });
    let hello = engine.hello(768).unwrap();
    assert!(hello.ocr_device.as_deref().is_some_and(|d| d.starts_with("onnx ")));
    let bytes = bgra_pixel_bytes(64, 64);
    assert_eq!("onnx", engine.ocr(&ocr_input(&bytes, 64, 64), false).unwrap().engine);
}

/// The OCR mock as an OpenVINO backend with an integrated GPU.
struct IgpuBackend {
    inner: Arc<dyn IInferenceBackend>,
    devices: Vec<DeviceInfo>,
}

impl IInferenceBackend for IgpuBackend {
    fn name(&self) -> &str {
        "OpenVINO"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn npu_driver_version(&self) -> &str {
        ""
    }
    fn devices(&self) -> &[DeviceInfo] {
        &self.devices
    }
    fn is_openvino_backend(&self) -> bool {
        true
    }
    fn load(
        &self,
        model_path: &Path,
        device: &DeviceInfo,
        cache_dir: Option<&Path>,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
        self.inner.load(model_path, device, cache_dir, static_shapes)
    }
}

#[test]
fn laptop_mode_keeps_paddle_ocr_off_the_igpu_unless_allowed() {
    use br_contracts::PowerState;
    for (mode, power, want) in [
        ("npuElseCpu", PowerState { power_limited: true, on_battery: false }, "onnx CPU"),
        ("igpuOnAcOnly", PowerState { power_limited: true, on_battery: false }, "onnx iGPU"),
        ("npuElseCpu", PowerState::default(), "onnx iGPU"),
    ] {
        let dir = ScopedDir::new(&format!("laptop-ocr-igpu-{mode}-{}", power.power_limited));
        let models = dir.path().join("models");
        install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
        let s = test_settings(dir.path(), |x| {
            x.inference.device = "cpu".into();
            x.inference.laptop_mode = mode.into();
            x.ocr.enabled = true;
            x.ocr.engine = "onnx".into();
            x.privacy.nsfw_filter = false;
        });
        let mock = ocr_ner_mock_backend(
            true,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicUsize::new(0)),
            false,
        );
        let main: Arc<dyn IInferenceBackend> = Arc::new(IgpuBackend {
            inner: Arc::clone(&mock),
            devices: vec![common::dev_igpu(), common::dev_cpu()],
        });
        let engine = RealEngine::with_backends(s, dir.path().to_path_buf(), main, mock)
            .with_power(power);
        let hello = engine.hello(768).unwrap();
        assert_eq!(Some(want), hello.ocr_device.as_deref(), "{mode} {power:?}");
    }
}

/// An OpenVINO backend with an NPU on which every load fails.
struct BrokenNpuBackend {
    inner: Arc<dyn IInferenceBackend>,
    devices: Vec<DeviceInfo>,
}

impl IInferenceBackend for BrokenNpuBackend {
    fn name(&self) -> &str {
        "OpenVINO"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn npu_driver_version(&self) -> &str {
        "1"
    }
    fn devices(&self) -> &[DeviceInfo] {
        &self.devices
    }
    fn is_openvino_backend(&self) -> bool {
        true
    }
    fn load(
        &self,
        model_path: &Path,
        device: &DeviceInfo,
        cache_dir: Option<&Path>,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
        if device.kind == br_worker::inference::DeviceKind::Npu {
            return Err(WorkerError::DeviceFailed("NPU compile failed".into()));
        }
        self.inner.load(model_path, device, cache_dir, static_shapes)
    }
}

#[test]
fn npu_only_paddle_ocr_that_fails_on_the_npu_leaves_windows_ocr_reading() {
    if WindowsOcr::try_create(&[]).is_none() {
        eprintln!("no Windows OCR language pack on this PC: skipped");
        return;
    }
    let dir = ScopedDir::new("laptop-ocr-npu-broken");
    let models = dir.path().join("models");
    install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.inference.laptop_mode = "npuElseWindowsOcr".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.privacy.nsfw_filter = false;
    });
    let mock = ocr_ner_mock_backend(
        true,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
        false,
    );
    let main: Arc<dyn IInferenceBackend> = Arc::new(BrokenNpuBackend {
        inner: Arc::clone(&mock),
        devices: vec![common::dev_npu(), common::dev_cpu()],
    });
    let engine = RealEngine::with_backends(s, dir.path().to_path_buf(), main, mock).with_power(
        br_contracts::PowerState {
            power_limited: true,
            on_battery: false,
        },
    );
    // On AC with an NPU, PaddleOCR is tried there (and only there) at hello; it fails.
    let hello = engine.hello(768).unwrap();
    assert!(hello.ocr_device.is_none(), "{:?}", hello.ocr_device);
    assert_eq!(None, hello.image_embedding, "an NPU is present");
    let bytes = bgra_pixel_bytes(64, 64);
    assert_eq!("windows", engine.ocr(&ocr_input(&bytes, 64, 64), false).unwrap().engine);
}

/// Manifest with `main` (rec.onnx) and `cyrillic` (rec-cyr.onnx), both with 24-entry dicts; the
/// Cyrillic dict has Cyrillic letters where main has a, c, h, j, l, n, o, so the indices that
/// main reads as "call john" read as "\u{441}\u{430}\u{43b}\u{43b} \u{434}\u{43e}\u{436}\u{43d}" there.
fn install_two_rec_ocr(model_dir: &Path) {
    let dir = ModelCatalog::dir(model_dir, ModelCatalog::OCR);
    let dict = "a\nb\nc\nd\ne\nf\nC\nJ\nh\ni\nj\nk\nl\nm\nn\no\np\nq\nr\ns\nt\nu\nS\nA";
    let cyr = "\u{430}\nb\n\u{441}\nd\ne\nf\nC\nJ\n\u{436}\ni\n\u{434}\nk\n\u{43b}\nm\n\u{43d}\n\u{43e}\np\nq\nr\ns\nt\nu\nS\nA";
    let files = vec![
        write_stub_file(&dir, "det.onnx", b"stub-det"),
        write_stub_file(&dir, "rec.onnx", b"stub-rec"),
        write_stub_file(&dir, "rec-cyr.onnx", b"stub-rec-cyr"),
        write_stub_file(&dir, "dict-main.txt", dict.as_bytes()),
        write_stub_file(&dir, "dict-cyr.txt", cyr.as_bytes()),
    ];
    let rec = |name: &str, file: &str, dict: &str, lang: &str| OcrRecSpec {
        name: name.to_string(),
        file: file.to_string(),
        dict: dict.to_string(),
        input: "x".to_string(),
        height: 48,
        languages: vec![lang.to_string()],
        classes: 26,
        replaces_main: false,
        model: String::new(),
    };
    let m = ModelManifest {
        name: ModelCatalog::OCR.to_string(),
        id: "synthetic/ocr".to_string(),
        revision: "syn2".to_string(),
        ocr: Some(OcrSpec {
            det: OcrDetSpec {
                file: "det.onnx".to_string(),
                input: "x".to_string(),
                thresh: 0.2,
                box_thresh: 0.45,
                unclip: 1.0,
                mean: vec![0.5, 0.5, 0.5],
                std: vec![0.5, 0.5, 0.5],
                max_side: 320,
            },
            rec: vec![
                rec("main", "rec.onnx", "dict-main.txt", "en"),
                rec("cyrillic", "rec-cyr.onnx", "dict-cyr.txt", "ru"),
            ],
        }),
        files,
        ..ModelManifest::default()
    };
    write_manifest(&dir, &m);
}

/// Det: one box over the whole frame. `rec.onnx` reads `main_text` indices, `rec-cyr.onnx`
/// reads "call john"; `cyr_loads` counts loads of the second recogniser.
fn two_rec_backend(main_indices: Vec<usize>, cyr_loads: Arc<AtomicUsize>) -> Arc<dyn IInferenceBackend> {
    let cpu = dev_cpu();
    Arc::new(MockBackend {
        name: "Mock",
        is_ov: false,
        devices: vec![cpu],
        loader: Box::new(move |model_path, device, _| {
            let file = model_path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
            let d = device.clone();
            if file == "det.onnx" {
                return Ok(Box::new(FnSession {
                    device: d,
                    inputs: vec![spec("x", TensorType::Float32, &[1, 3, -1, -1])],
                    outputs: vec![spec("out", TensorType::Float32, &[1, 1, -1, -1])],
                    handler: Box::new(move |inputs| {
                        let h = inputs[0].shape[2] as i32;
                        let w = inputs[0].shape[3] as i32;
                        let mut prob = vec![0.0f32; (w * h) as usize];
                        paint_box(&mut prob, w, 4, 4, (w - 4).max(8), (h - 4).max(8), 0.9);
                        let mut map = HashMap::new();
                        map.insert("out".into(), HostTensor::f("out", prob, &[1, 1, h as i64, w as i64]));
                        Ok(map)
                    }),
                }));
            }
            let idx: Vec<usize> = if file == "rec-cyr.onnx" {
                cyr_loads.fetch_add(1, Ordering::Relaxed);
                vec![3, 1, 13, 0, 13, 25, 11, 16, 9, 15]
            } else {
                main_indices.clone()
            };
            Ok(Box::new(FnSession {
                device: d,
                inputs: vec![spec("x", TensorType::Float32, &[-1, 3, 48, -1])],
                outputs: vec![spec("out", TensorType::Float32, &[-1, 10, 26])],
                handler: Box::new(move |inputs| {
                    let n = inputs[0].shape[0] as usize;
                    let seq = rec_logits_for_indices(&idx, 26);
                    let mut all = Vec::with_capacity(n * seq.len());
                    for _ in 0..n {
                        all.extend_from_slice(&seq);
                    }
                    let mut map = HashMap::new();
                    map.insert("out".into(), HostTensor::f("out", all, &[n as i64, 10, 26]));
                    Ok(map)
                }),
            }))
        }),
    })
}

/// 0.4.5 (D2): a wide box the first recogniser reads confidently but with too few characters
/// (main on Russian) is read by another recogniser, which loads only then.
#[test]
fn wide_box_with_too_few_characters_is_read_by_another_recogniser() {
    let dir = ScopedDir::new("ocr-coverage");
    let models = dir.path().join("models");
    install_two_rec_ocr(&models);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.ocr.languages = "en-US".into();
        x.privacy.nsfw_filter = false;
    });
    let loads = Arc::new(AtomicUsize::new(0));
    // Main reads only "a" (one character) at full confidence.
    let b = two_rec_backend(vec![1, 0, 0, 0, 0, 0, 0, 0, 0, 0], Arc::clone(&loads));
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());
    let resp = send_req(&h, &ocr_request(256, 24, false), &bgra_pixel_bytes(256, 24));
    assert!(resp.ok, "{:?}", resp.error);
    let ocr = resp.ocr.unwrap();
    assert_eq!(1, ocr.lines.len());
    assert_eq!(CYR_READ, ocr.lines[0].text);
    assert_eq!(1, loads.load(Ordering::Relaxed), "second recogniser loaded once, on first use");
    // Next read: still loaded, no reload.
    let resp = send_req(&h, &ocr_request(256, 24, false), &bgra_pixel_bytes(256, 24));
    assert_eq!(CYR_READ, resp.ocr.unwrap().lines[0].text);
    assert_eq!(1, loads.load(Ordering::Relaxed));
}

const CYR_READ: &str = "\u{441}\u{430}\u{43b}\u{43b} \u{434}\u{43e}\u{436}\u{43d}";

/// 0.4.5 route fix: when the other recogniser reads a foreign-looking box outside its own
/// script, the first read stays, and the box is not explored again on the next reads.
#[test]
fn foreign_box_without_an_own_script_read_keeps_main_and_is_not_explored_again() {
    let dir = ScopedDir::new("ocr-explore-memory");
    let models = dir.path().join("models");
    install_two_rec_ocr(&models);
    // Second recogniser with the main (Latin) dict: its reads are not Cyrillic.
    let d = ModelCatalog::dir(&models, ModelCatalog::OCR);
    let main_dict = std::fs::read(d.join("dict-main.txt")).unwrap();
    std::fs::write(d.join("dict-cyr.txt"), main_dict).unwrap();
    let mut m: ModelManifest = serde_json::from_slice(&std::fs::read(d.join("manifest.json")).unwrap()).unwrap();
    for f in &mut m.files {
        if f.file == "dict-cyr.txt" {
            f.size = std::fs::metadata(d.join("dict-cyr.txt")).unwrap().len() as i64;
        }
    }
    write_manifest(&d, &m);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.ocr.languages = "en-US".into();
        x.privacy.nsfw_filter = false;
    });
    let runs = Arc::new(AtomicUsize::new(0));
    let inner = two_rec_backend(vec![1, 0, 0, 0, 0, 0, 0, 0, 0, 0], Arc::new(AtomicUsize::new(0)));
    let cpu = dev_cpu();
    let runs2 = Arc::clone(&runs);
    let b: Arc<dyn IInferenceBackend> = Arc::new(MockBackend {
        name: "Mock",
        is_ov: false,
        devices: vec![cpu],
        loader: Box::new(move |model_path, device, shapes| {
            let sess = inner.load(model_path, device, None, shapes)?;
            if model_path.file_name().and_then(|s| s.to_str()) != Some("rec-cyr.onnx") {
                return Ok(sess);
            }
            let runs3 = Arc::clone(&runs2);
            let shared: Arc<std::sync::Mutex<Box<dyn IInferenceSession>>> = Arc::new(std::sync::Mutex::new(sess));
            Ok(Box::new(FnSession {
                device: dev_cpu(),
                inputs: vec![spec("x", TensorType::Float32, &[-1, 3, 48, -1])],
                outputs: vec![spec("out", TensorType::Float32, &[-1, 10, 26])],
                handler: Box::new(move |inputs| {
                    runs3.fetch_add(1, Ordering::Relaxed);
                    shared.lock().unwrap().run(inputs)
                }),
            }))
        }),
    });
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());
    for _ in 0..3 {
        let resp = send_req(&h, &ocr_request(256, 24, false), &bgra_pixel_bytes(256, 24));
        assert!(resp.ok, "{:?}", resp.error);
        assert_eq!("a", resp.ocr.unwrap().lines[0].text);
    }
    assert_eq!(1, runs.load(Ordering::Relaxed), "explored once, then remembered");
}

/// 0.4.5: a box the first recogniser reads well never loads the others.
#[test]
fn good_reads_leave_the_other_recognisers_unloaded() {
    let dir = ScopedDir::new("ocr-lazy");
    let models = dir.path().join("models");
    install_two_rec_ocr(&models);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.ocr.languages = "en-US".into();
        x.privacy.nsfw_filter = false;
    });
    let loads = Arc::new(AtomicUsize::new(0));
    let b = two_rec_backend(vec![3, 1, 13, 0, 13, 25, 11, 16, 9, 15], Arc::clone(&loads));
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());
    for _ in 0..3 {
        let resp = send_req(&h, &ocr_request(256, 24, false), &bgra_pixel_bytes(256, 24));
        assert!(resp.ok, "{:?}", resp.error);
        assert_eq!("call john", resp.ocr.unwrap().lines[0].text);
    }
    assert_eq!(0, loads.load(Ordering::Relaxed));
}

/// 0.4.5 sweep: a script recogniser that fails is skipped; the read keeps main's lines.
#[test]
fn failing_script_recogniser_is_skipped_and_main_lines_stay() {
    let dir = ScopedDir::new("ocr-broken-script");
    let models = dir.path().join("models");
    install_two_rec_ocr(&models);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.ocr.languages = "en-US".into();
        x.privacy.nsfw_filter = false;
    });
    let inner = two_rec_backend(vec![1, 0, 0, 0, 0, 0, 0, 0, 0, 0], Arc::new(AtomicUsize::new(0)));
    let cpu = dev_cpu();
    let b: Arc<dyn IInferenceBackend> = Arc::new(MockBackend {
        name: "Mock",
        is_ov: false,
        devices: vec![cpu],
        loader: Box::new(move |model_path, device, shapes| {
            if model_path.file_name().and_then(|s| s.to_str()) == Some("rec-cyr.onnx") {
                return Err(WorkerError::DeviceFailed("broken script graph".into()));
            }
            inner.load(model_path, device, None, shapes)
        }),
    });
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());
    for _ in 0..2 {
        let resp = send_req(&h, &ocr_request(256, 24, false), &bgra_pixel_bytes(256, 24));
        assert!(resp.ok, "{:?}", resp.error);
        assert_eq!("a", resp.ocr.unwrap().lines[0].text);
    }
}

/// 0.4.5-beta.part2: `main` (rec.onnx) plus BetterRecall OCR Medium (`model: medium`) with only
/// the files in `br_files` on disk, all with the same 24-entry dictionary.
fn install_br_ocr(model_dir: &Path, br_files: &[&str]) {
    let dir = ModelCatalog::dir(model_dir, ModelCatalog::OCR);
    let dict = "a\nb\nc\nd\ne\nf\nC\nJ\nh\ni\nj\nk\nl\nm\nn\no\np\nq\nr\ns\nt\nu\nS\nA";
    let mut files = vec![
        write_stub_file(&dir, "det.onnx", b"stub-det"),
        write_stub_file(&dir, "rec.onnx", b"stub-rec"),
        write_stub_file(&dir, "dict-main.txt", dict.as_bytes()),
        write_stub_file(&dir, "dict-vi.txt", dict.as_bytes()),
    ];
    for f in ["rec-br.onnx", "rec-br.fp16.onnx", "rec-br.int8.onnx"] {
        let mf = write_stub_file(&dir, f, f.as_bytes());
        if !br_files.contains(&f) {
            std::fs::remove_file(dir.join(f)).unwrap();
        }
        files.push(mf);
    }
    let rec = |name: &str, file: &str, dict: &str, model: &str| OcrRecSpec {
        name: name.to_string(),
        file: file.to_string(),
        dict: dict.to_string(),
        input: "x".to_string(),
        height: 48,
        languages: vec!["en".to_string()],
        classes: 26,
        replaces_main: !model.is_empty(),
        model: model.to_string(),
    };
    let m = ModelManifest {
        name: ModelCatalog::OCR.to_string(),
        id: "synthetic/ocr".to_string(),
        revision: "syn-br".to_string(),
        ocr: Some(OcrSpec {
            det: OcrDetSpec {
                file: "det.onnx".to_string(),
                input: "x".to_string(),
                thresh: 0.2,
                box_thresh: 0.45,
                unclip: 1.0,
                mean: vec![0.5, 0.5, 0.5],
                std: vec![0.5, 0.5, 0.5],
                max_side: 320,
            },
            rec: vec![
                rec("main", "rec.onnx", "dict-main.txt", ""),
                rec("br", "rec-br.onnx", "dict-vi.txt", "medium"),
            ],
        }),
        files,
        ..ModelManifest::default()
    };
    write_manifest(&dir, &m);
}

/// Mock CPU backend that records which recogniser files load and reads "a" from each.
fn recording_backend(loaded: Arc<std::sync::Mutex<Vec<String>>>) -> Arc<dyn IInferenceBackend> {
    let cpu = dev_cpu();
    Arc::new(MockBackend {
        name: "Mock",
        is_ov: false,
        devices: vec![cpu],
        loader: Box::new(move |model_path, device, _| {
            let file = model_path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
            let d = device.clone();
            if file == "det.onnx" {
                return Ok(Box::new(FnSession {
                    device: d,
                    inputs: vec![spec("x", TensorType::Float32, &[1, 3, -1, -1])],
                    outputs: vec![spec("out", TensorType::Float32, &[1, 1, -1, -1])],
                    handler: Box::new(move |inputs| {
                        let h = inputs[0].shape[2] as i32;
                        let w = inputs[0].shape[3] as i32;
                        let mut prob = vec![0.0f32; (w * h) as usize];
                        paint_box(&mut prob, w, 4, 4, (w - 4).max(8), (h - 4).max(8), 0.9);
                        let mut map = HashMap::new();
                        map.insert("out".into(), HostTensor::f("out", prob, &[1, 1, h as i64, w as i64]));
                        Ok(map)
                    }),
                }));
            }
            loaded.lock().unwrap().push(file);
            Ok(Box::new(FnSession {
                device: d,
                inputs: vec![spec("x", TensorType::Float32, &[-1, 3, 48, -1])],
                outputs: vec![spec("out", TensorType::Float32, &[-1, 10, 26])],
                handler: Box::new(move |inputs| {
                    let n = inputs[0].shape[0] as usize;
                    let seq = rec_logits_for_indices(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0], 26);
                    let mut all = Vec::with_capacity(n * seq.len());
                    for _ in 0..n {
                        all.extend_from_slice(&seq);
                    }
                    let mut map = HashMap::new();
                    map.insert("out".into(), HostTensor::f("out", all, &[n as i64, 10, 26]));
                    Ok(map)
                }),
            }))
        }),
    })
}

/// Reads once with `ocr.model`/`ocr.precision`; returns the recogniser files loaded and the OCR
/// files the worker asked to download.
fn br_ocr_case(name: &str, on_disk: &[&str], model: &str, precision: &str) -> (Vec<String>, Vec<String>) {
    let dir = ScopedDir::new(name);
    let models = dir.path().join("models");
    install_br_ocr(&models, on_disk);
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.ocr.languages = "en-US".into();
        x.ocr.model = model.into();
        x.ocr.precision = precision.into();
        x.privacy.nsfw_filter = false;
    });
    let loaded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let b = recording_backend(Arc::clone(&loaded));
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());
    let resp = send_req(&h, &ocr_request(256, 24, false), &bgra_pixel_bytes(256, 24));
    assert!(resp.ok, "{name}: {:?}", resp.error);
    let needed = br_contracts::ModelFileList::load(&br_contracts::DataPaths::models_needed(dir.path()));
    let mut need: Vec<String> = needed
        .components
        .get(ModelCatalog::OCR)
        .map(|s| s.iter().cloned().collect())
        .unwrap_or_default();
    need.sort();
    let got = loaded.lock().unwrap().clone();
    (got, need)
}

#[test]
fn ocr_model_and_precision_pick_the_recogniser_file_045_part2() {
    let all = ["rec-br.onnx", "rec-br.fp16.onnx", "rec-br.int8.onnx"];
    // Auto on the CPU: Medium int8; the original does not load.
    let (got, need) = br_ocr_case("ocr-br-auto", &all, "auto", "auto");
    assert_eq!(vec!["rec-br.int8.onnx".to_string()], got);
    assert!(need.is_empty(), "{need:?}");
    // fp32 chosen.
    let (got, _) = br_ocr_case("ocr-br-fp32", &all, "medium", "fp32");
    assert_eq!(vec!["rec-br.onnx".to_string()], got);
    // fp16 on the CPU reads the fp32 file.
    let (got, _) = br_ocr_case("ocr-br-fp16cpu", &all, "medium", "fp16");
    assert_eq!(vec!["rec-br.onnx".to_string()], got);
    // fp32 wanted, only int8 on disk: int8 stands in and fp32 is offered for download.
    let (got, need) = br_ocr_case("ocr-br-fallback", &["rec-br.int8.onnx"], "medium", "fp32");
    assert_eq!(vec!["rec-br.int8.onnx".to_string()], got);
    assert_eq!(vec!["rec-br.onnx".to_string()], need);
    // No Medium file yet: the original reads and Medium int8 (auto on the CPU) is offered.
    let (got, need) = br_ocr_case("ocr-br-none", &[], "auto", "auto");
    assert_eq!(vec!["rec.onnx".to_string()], got);
    assert_eq!(vec!["rec-br.int8.onnx".to_string()], need);
    // The original by choice: BetterRecall files are not loaded or asked for.
    let (got, need) = br_ocr_case("ocr-br-original", &all, "original", "auto");
    assert_eq!(vec!["rec.onnx".to_string()], got);
    assert!(need.is_empty(), "{need:?}");
}

#[test]
fn load_dict_drops_trailing_empty_lines_and_keeps_inner_and_space() {
    let dir = ScopedDir::new("load-dict-trailing");
    let cases: &[(&str, &str, &[&str])] = &[
        ("trailing_lf.txt", "a\nb\n", &["a", "b"]),
        ("inner_empty.txt", "a\n\nb", &["a", "", "b"]),
        ("two_trailing_lf.txt", "a\nb\n\n", &["a", "b"]),
        ("bom_crlf.txt", "\u{FEFF}a\r\nb\r\n", &["a", "b"]),
        ("space_middle.txt", "a\n \nb\n", &["a", " ", "b"]),
        ("space_last.txt", "a\n \n", &["a", " "]),
        ("only_newlines.txt", "\n\n", &[]),
    ];
    for (file, content, expected) in cases {
        let p = dir.path().join(file);
        fs::write(&p, content.as_bytes()).unwrap();
        let got = PaddleOcr::load_dict(&p).unwrap();
        let exp: Vec<String> = expected.iter().map(|s| (*s).to_string()).collect();
        assert_eq!(exp, got, "case {file}");
    }
}

#[test]
fn dict_with_trailing_newline_matches_manifest_classes() {
    let dir = ScopedDir::new("dict-trailing-classes");
    let models = dir.path().join("models");
    let ocr_dir = ModelCatalog::dir(&models, ModelCatalog::OCR);
    let dict_body = "a\nb\nc\nd\ne\nf\nC\nJ\nh\ni\nj\nk\nl\nm\nn\no\np\nq\nr\ns\nt\nu\nS\nA\n";
    let files = vec![
        write_stub_file(&ocr_dir, "det.onnx", b"stub-det"),
        write_stub_file(&ocr_dir, "rec.onnx", b"stub-rec"),
        write_stub_file(&ocr_dir, "dict-vi.txt", dict_body.as_bytes()),
    ];
    let dict = PaddleOcr::load_dict(&ocr_dir.join("dict-vi.txt")).unwrap();
    assert_eq!(24, dict.len());
    let table = OcrMath::table(&dict);
    assert_eq!(26, table.len());

    let rec = OcrRecSpec {
        name: "br".to_string(),
        file: "rec.onnx".to_string(),
        dict: "dict-vi.txt".to_string(),
        input: "x".to_string(),
        height: 48,
        languages: vec!["en".to_string()],
        classes: 26,
        replaces_main: true,
        model: "medium".to_string(),
    };
    let manifest = ModelManifest {
        name: ModelCatalog::OCR.to_string(),
        id: "synthetic/ocr".to_string(),
        revision: "syn-nl".to_string(),
        ocr: Some(OcrSpec {
            det: OcrDetSpec {
                file: "det.onnx".to_string(),
                input: "x".to_string(),
                thresh: 0.2,
                box_thresh: 0.45,
                unclip: 1.0,
                mean: vec![0.5, 0.5, 0.5],
                std: vec![0.5, 0.5, 0.5],
                max_side: 320,
            },
            rec: vec![rec.clone()],
        }),
        files,
        dir: ocr_dir,
        ..ModelManifest::default()
    };
    let loaded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let backend = recording_backend(loaded);
    let ocr = PaddleOcr::new(backend, dev_cpu(), &manifest, &[rec], None, Some(false));
    assert!(ocr.is_ok(), "trailing newline dict must match classes = entries + 2");
}

#[test]
fn replaces_main_class_mismatch_falls_back_to_main() {
    let setup = |name: &str, include_main: bool| {
        let dir = ScopedDir::new(name);
        let models = dir.path().join("models");
        let ocr_dir = ModelCatalog::dir(&models, ModelCatalog::OCR);
        let dict = "a\nb\nc\nd\ne\nf\nC\nJ\nh\ni\nj\nk\nl\nm\nn\no\np\nq\nr\ns\nt\nu\nS\nA";
        let rec_main_mf = write_stub_file(&ocr_dir, "rec.onnx", b"stub-rec");
        if !include_main {
            fs::remove_file(ocr_dir.join("rec.onnx")).unwrap();
        }
        let files = vec![
            write_stub_file(&ocr_dir, "det.onnx", b"stub-det"),
            rec_main_mf,
            write_stub_file(&ocr_dir, "dict-main.txt", dict.as_bytes()),
            write_stub_file(&ocr_dir, "rec-br.onnx", b"stub-br-fp32"),
            write_stub_file(&ocr_dir, "rec-br.int8.onnx", b"stub-br-int8"),
            write_stub_file(&ocr_dir, "dict-vi.txt", dict.as_bytes()),
        ];
        let m = ModelManifest {
            name: ModelCatalog::OCR.to_string(),
            id: "synthetic/ocr".to_string(),
            revision: "syn-br-bad".to_string(),
            ocr: Some(OcrSpec {
                det: OcrDetSpec {
                    file: "det.onnx".to_string(),
                    input: "x".to_string(),
                    thresh: 0.2,
                    box_thresh: 0.45,
                    unclip: 1.0,
                    mean: vec![0.5, 0.5, 0.5],
                    std: vec![0.5, 0.5, 0.5],
                    max_side: 320,
                },
                rec: vec![
                    OcrRecSpec {
                        name: "main".to_string(),
                        file: "rec.onnx".to_string(),
                        dict: "dict-main.txt".to_string(),
                        input: "x".to_string(),
                        height: 48,
                        languages: vec!["en".to_string()],
                        classes: 26,
                        replaces_main: false,
                        model: String::new(),
                    },
                    OcrRecSpec {
                        name: "br".to_string(),
                        file: "rec-br.onnx".to_string(),
                        dict: "dict-vi.txt".to_string(),
                        input: "x".to_string(),
                        height: 48,
                        languages: vec!["en".to_string()],
                        classes: 999,
                        replaces_main: true,
                        model: "medium".to_string(),
                    },
                ],
            }),
            files,
            ..ModelManifest::default()
        };
        write_manifest(&ocr_dir, &m);
        let s = test_settings(dir.path(), |x| {
            x.inference.device = "cpu".into();
            x.ocr.enabled = true;
            x.ocr.engine = "onnx".into();
            x.ocr.languages = "en-US".into();
            x.ocr.model = "auto".into();
            x.ocr.precision = "auto".into();
            x.privacy.nsfw_filter = false;
        });
        (dir, s)
    };

    // With `main` present, `br` class mismatch falls back to `main` and stays cached.
    let (dir, s) = setup("ocr-br-bad-fallback", true);
    let loaded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let b = recording_backend(Arc::clone(&loaded));
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());

    let resp1 = send_req(&h, &ocr_request(256, 24, false), &bgra_pixel_bytes(256, 24));
    assert!(resp1.ok, "expected fallback to main: {:?}", resp1.error);
    assert_eq!(vec!["rec.onnx".to_string()], *loaded.lock().unwrap());

    let resp2 = send_req(&h, &ocr_request(256, 24, false), &bgra_pixel_bytes(256, 24));
    assert!(resp2.ok, "second frame should reuse cached main: {:?}", resp2.error);
    assert_eq!(vec!["rec.onnx".to_string()], *loaded.lock().unwrap());

    let hello = engine.hello(768).unwrap();
    assert!(
        hello
            .ocr_model
            .as_deref()
            .is_some_and(|id| id.starts_with("rec.onnx@")),
        "hello should report main after fallback, got {:?}",
        hello.ocr_model
    );

    // Without `main` on disk, no usable recogniser is left and the error stays as today.
    let (dir_no_main, s_no_main) = setup("ocr-br-bad-no-main", false);
    let loaded2 = Arc::new(std::sync::Mutex::new(Vec::new()));
    let b2 = recording_backend(Arc::clone(&loaded2));
    let engine2 = RealEngine::with_backends(
        s_no_main.clone(),
        dir_no_main.path().to_path_buf(),
        Arc::clone(&b2),
        b2,
    );
    let h2 = RequestHandler::new(&engine2, || s_no_main.clone());
    let resp_err = send_req(&h2, &ocr_request(256, 24, false), &bgra_pixel_bytes(256, 24));
    assert!(!resp_err.ok, "expected error when neither replacesMain nor main is usable");
    // C4: when replacesMain fails to load and main is absent, main is marked needed for fallback.
    let needed_err =
        br_contracts::ModelFileList::load(&br_contracts::DataPaths::models_needed(dir_no_main.path()));
    let need_err: Vec<String> = needed_err
        .components
        .get(ModelCatalog::OCR)
        .map(|s| s.iter().cloned().collect())
        .unwrap_or_default();
    assert!(
        need_err.iter().any(|f| f == "rec.onnx"),
        "expected rec.onnx in needed after replacesMain load failure, got {need_err:?}"
    );
}

#[test]
fn replaces_main_omits_main_from_needed_when_present() {
    let dir = ScopedDir::new("ocr-br-no-main-needed");
    let models = dir.path().join("models");
    install_br_ocr(&models, &["rec-br.int8.onnx"]);
    let ocr_dir = ModelCatalog::dir(&models, ModelCatalog::OCR);
    // Simulate default install where main's files were not downloaded / were pruned.
    fs::remove_file(ocr_dir.join("rec.onnx")).unwrap();
    fs::remove_file(ocr_dir.join("dict-main.txt")).unwrap();
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.ocr.languages = "en-US".into();
        x.ocr.model = "auto".into();
        x.ocr.precision = "auto".into();
        x.privacy.nsfw_filter = false;
    });
    let loaded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let b = recording_backend(Arc::clone(&loaded));
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());
    let resp = send_req(&h, &ocr_request(256, 24, false), &bgra_pixel_bytes(256, 24));
    assert!(resp.ok, "{:?}", resp.error);
    assert_eq!(vec!["rec-br.int8.onnx".to_string()], *loaded.lock().unwrap());
    let needed = br_contracts::ModelFileList::load(&br_contracts::DataPaths::models_needed(dir.path()));
    let need: Vec<String> = needed
        .components
        .get(ModelCatalog::OCR)
        .map(|s| s.iter().cloned().collect())
        .unwrap_or_default();
    assert!(need.is_empty(), "main files must not be needed while replacesMain works: {need:?}");
}

#[test]
fn npu_else_windows_ocr_with_only_int8_falls_back_to_windows_ocr() {
    if WindowsOcr::try_create(&[]).is_none() {
        eprintln!("no Windows OCR language pack on this PC: skipped");
        return;
    }
    let dir = ScopedDir::new("laptop-ocr-npu-int8-only");
    let models = dir.path().join("models");
    install_br_ocr(&models, &["rec-br.int8.onnx"]);
    let ocr_dir = ModelCatalog::dir(&models, ModelCatalog::OCR);
    fs::remove_file(ocr_dir.join("rec.onnx")).unwrap();
    fs::remove_file(ocr_dir.join("dict-main.txt")).unwrap();
    let s = test_settings(dir.path(), |x| {
        x.inference.device = "cpu".into();
        x.inference.laptop_mode = "npuElseWindowsOcr".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.ocr.languages = "en-US".into();
        x.ocr.model = "auto".into();
        x.ocr.precision = "int8".into();
        x.privacy.nsfw_filter = false;
    });
    let loaded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let cpu_b = recording_backend(Arc::clone(&loaded));
    let main: Arc<dyn IInferenceBackend> = Arc::new(IgpuBackend {
        inner: Arc::clone(&cpu_b),
        devices: vec![common::dev_npu(), common::dev_cpu()],
    });
    let engine = RealEngine::with_backends(s, dir.path().to_path_buf(), main, cpu_b).with_power(
        br_contracts::PowerState {
            power_limited: true,
            on_battery: false,
        },
    );
    let hello = engine.hello(768).unwrap();
    assert!(hello.ocr_device.is_none(), "{:?}", hello.ocr_device);
    let bytes = bgra_pixel_bytes(64, 64);
    assert_eq!(
        "windows",
        engine.ocr(&ocr_input(&bytes, 64, 64), false).unwrap().engine
    );
}

#[test]
fn ner_stays_on_cpu_by_default_and_during_gpu_yield() {
    assert_eq!("cpu", RealEngine::ner_device_setting("auto", "auto"));
    assert_eq!("cpu", RealEngine::ner_device_setting("npu", "npu"));
    assert_eq!("cpu", RealEngine::ner_device_setting("igpu", "npu"));
    assert_eq!("cpu", RealEngine::ner_device_setting("gpu", "cpu"));
    assert_eq!("igpu", RealEngine::ner_device_setting("igpu", "auto"));
    assert_eq!("gpu", RealEngine::ner_device_setting("gpu", "auto"));

    // Even with an OpenVINO iGPU present, NER loads on CPU by default and when yielding.
    for (label, ocr_dev, inf_dev) in [("default", "auto", "auto"), ("yielding", "npu", "npu")] {
        let dir = ScopedDir::new(&format!("ner-device-{label}"));
        let models = dir.path().join("models");
        install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
        install_mock_ner(&models, None);
        let s = test_settings(dir.path(), |x| {
            x.inference.device = inf_dev.into();
            x.ocr.enabled = true;
            x.ocr.engine = "onnx".into();
            x.ocr.device = ocr_dev.into();
            x.privacy.nsfw_filter = false;
        });
        let ner_devices = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let ner_devices_c = Arc::clone(&ner_devices);
        let inner = ocr_ner_mock_backend(
            true,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicUsize::new(0)),
            false,
        );
        struct RecordingNerDevice {
            inner: Arc<dyn IInferenceBackend>,
            devices: Vec<DeviceInfo>,
            is_ov: bool,
            ner_devices: Arc<std::sync::Mutex<Vec<String>>>,
        }
        impl IInferenceBackend for RecordingNerDevice {
            fn name(&self) -> &str {
                if self.is_ov { "OpenVINO" } else { "CPU" }
            }
            fn version(&self) -> &str {
                "1"
            }
            fn npu_driver_version(&self) -> &str {
                "1"
            }
            fn devices(&self) -> &[DeviceInfo] {
                &self.devices
            }
            fn is_openvino_backend(&self) -> bool {
                self.is_ov
            }
            fn load(
                &self,
                model_path: &Path,
                device: &DeviceInfo,
                cache_dir: Option<&Path>,
                static_shapes: Option<&HashMap<String, Vec<i64>>>,
            ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
                if model_path.file_name().and_then(|s| s.to_str()) == Some("model.onnx") {
                    self.ner_devices.lock().unwrap().push(device.id.clone());
                }
                self.inner.load(model_path, device, cache_dir, static_shapes)
            }
        }
        let main: Arc<dyn IInferenceBackend> = Arc::new(RecordingNerDevice {
            inner: Arc::clone(&inner),
            devices: vec![common::dev_igpu(), common::dev_cpu()],
            is_ov: true,
            ner_devices: Arc::clone(&ner_devices_c),
        });
        let cpu: Arc<dyn IInferenceBackend> = Arc::new(RecordingNerDevice {
            inner,
            devices: vec![common::dev_cpu()],
            is_ov: false,
            ner_devices: Arc::clone(&ner_devices_c),
        });
        let engine = RealEngine::with_backends(s, dir.path().to_path_buf(), main, cpu);
        let bytes = bgra_pixel_bytes(64, 64);
        let res = engine.ocr(&ocr_input(&bytes, 64, 64), true).unwrap();
        assert!(!res.lines.is_empty());
        assert_eq!(vec!["CPU".to_string()], *ner_devices.lock().unwrap(), "{label}");
    }
}

fn install_mock_ner_variants(
    model_dir: &Path,
    cpu_file: &str,
    keep_full: bool,
    keep_cpu: bool,
) {
    let dir = ModelCatalog::dir(model_dir, ModelCatalog::NER);
    let tok_text = sample_bpe_tokenizer_json();
    let mut files = vec![
        write_stub_file(&dir, "model.onnx", b"stub-ner-full"),
        write_stub_file(&dir, "tokenizer.json", tok_text.as_bytes()),
    ];
    if !cpu_file.is_empty() {
        files.push(write_stub_file(&dir, cpu_file, b"stub-ner-int8"));
    }
    if !keep_full {
        let _ = fs::remove_file(dir.join("model.onnx"));
    }
    if !cpu_file.is_empty() && !keep_cpu {
        let _ = fs::remove_file(dir.join(cpu_file));
    }
    let mut entities = HashMap::new();
    entities.insert("GIVEN_NAME".to_string(), "person".to_string());
    entities.insert("SURNAME".to_string(), "person".to_string());
    entities.insert("STREET_ADDRESS".to_string(), "address".to_string());
    let m = ModelManifest {
        name: ModelCatalog::NER.to_string(),
        id: "synthetic/ner".to_string(),
        revision: "syn1".to_string(),
        ner: Some(NerSpec {
            file: "model.onnx".to_string(),
            cpu_file: cpu_file.to_string(),
            tokenizer: "tokenizer.json".to_string(),
            input_ids: "input_ids".to_string(),
            attention_mask: "attention_mask".to_string(),
            output: "logits".to_string(),
            max_tokens: 64,
            labels: vec![
                "O".to_string(),
                "B-GIVEN_NAME".to_string(),
                "I-GIVEN_NAME".to_string(),
                "B-SURNAME".to_string(),
                "B-STREET_ADDRESS".to_string(),
            ],
            entities,
        }),
        files,
        ..ModelManifest::default()
    };
    write_manifest(&dir, &m);
}

#[test]
fn ner_cpu_file_selection_fallback_and_missing() {
    struct RecordingNerLoad {
        inner: Arc<dyn IInferenceBackend>,
        devices: Vec<DeviceInfo>,
        is_ov: bool,
        loads: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    }
    impl IInferenceBackend for RecordingNerLoad {
        fn name(&self) -> &str {
            if self.is_ov { "OpenVINO" } else { "CPU" }
        }
        fn version(&self) -> &str {
            "1"
        }
        fn npu_driver_version(&self) -> &str {
            "1"
        }
        fn devices(&self) -> &[DeviceInfo] {
            &self.devices
        }
        fn is_openvino_backend(&self) -> bool {
            self.is_ov
        }
        fn load(
            &self,
            model_path: &Path,
            device: &DeviceInfo,
            cache_dir: Option<&Path>,
            static_shapes: Option<&HashMap<String, Vec<i64>>>,
        ) -> Result<Box<dyn IInferenceSession>, WorkerError> {
            let folder = model_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if folder == "ner" {
                let name = model_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                self.loads
                    .lock()
                    .unwrap()
                    .push((device.id.clone(), name));
            }
            self.inner.load(model_path, device, cache_dir, static_shapes)
        }
    }

    let run = |tag: &str, ocr_dev: &str, cpu_file: &str, keep_full: bool, keep_cpu: bool| {
        let dir = ScopedDir::new(&format!("ner-variant-{tag}"));
        let models = dir.path().join("models");
        install_mock_ocr(&models, vec![0.5, 0.5, 0.5], vec![0.5, 0.5, 0.5]);
        install_mock_ner_variants(&models, cpu_file, keep_full, keep_cpu);
        let s = test_settings(dir.path(), |x| {
            x.inference.device = "auto".into();
            x.ocr.enabled = true;
            x.ocr.engine = "onnx".into();
            x.ocr.device = ocr_dev.into();
            x.privacy.nsfw_filter = false;
        });
        let loads = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let inner = ocr_ner_mock_backend(
            true,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicUsize::new(0)),
            false,
        );
        let main: Arc<dyn IInferenceBackend> = Arc::new(RecordingNerLoad {
            inner: Arc::clone(&inner),
            devices: vec![common::dev_igpu(), common::dev_cpu()],
            is_ov: true,
            loads: Arc::clone(&loads),
        });
        let cpu: Arc<dyn IInferenceBackend> = Arc::new(RecordingNerLoad {
            inner,
            devices: vec![common::dev_cpu()],
            is_ov: false,
            loads: Arc::clone(&loads),
        });
        let engine = RealEngine::with_backends(s, dir.path().to_path_buf(), main, cpu);
        let bytes = bgra_pixel_bytes(64, 64);
        let res = engine.ocr(&ocr_input(&bytes, 64, 64), true).unwrap();
        let needed = br_contracts::ModelFileList::load(&br_contracts::DataPaths::models_needed(
            dir.path(),
        ));
        let used = br_contracts::ModelFileList::load(&br_contracts::DataPaths::models_used(
            dir.path(),
        ));
        let loaded = loads.lock().unwrap().clone();
        (res, loaded, needed, used)
    };

    // 1. CPU loads cpuFile when present, records it as used, needs nothing.
    let (res, loaded, needed, used) = run("cpu-int8", "auto", "model.int8.onnx", true, true);
    assert!(!res.entities_missing);
    assert_eq!(vec![("CPU".to_string(), "model.int8.onnx".to_string())], loaded);
    assert!(!needed.components.contains_key("ner"));
    assert!(
        used.components
            .get("ner")
            .is_some_and(|s| s.contains("model.int8.onnx"))
    );

    // 2. CPU falls back to file when cpuFile is absent, and reports cpuFile as needed.
    let (res, loaded, needed, used) = run("cpu-fallback", "auto", "model.int8.onnx", true, false);
    assert!(!res.entities_missing);
    assert_eq!(vec![("CPU".to_string(), "model.onnx".to_string())], loaded);
    assert!(
        needed
            .components
            .get("ner")
            .is_some_and(|s| s.contains("model.int8.onnx"))
    );
    assert!(
        used.components
            .get("ner")
            .is_some_and(|s| s.contains("model.onnx"))
    );

    // 3. iGPU skips when model.onnx is absent (reports it needed), falls back to CPU cpuFile.
    let (res, loaded, needed, used) = run("igpu-skip", "igpu", "model.int8.onnx", false, true);
    assert!(!res.entities_missing);
    assert_eq!(vec![("CPU".to_string(), "model.int8.onnx".to_string())], loaded);
    assert!(
        needed
            .components
            .get("ner")
            .is_some_and(|s| s.contains("model.onnx"))
    );
    assert!(
        used.components
            .get("ner")
            .is_some_and(|s| s.contains("model.int8.onnx"))
    );

    // 4. Manifest without cpuFile behaves as a single-file model.
    let (res, loaded, needed, used) = run("single-file", "auto", "", true, false);
    assert!(!res.entities_missing);
    assert_eq!(vec![("CPU".to_string(), "model.onnx".to_string())], loaded);
    assert!(!needed.components.contains_key("ner"));
    assert!(
        used.components
            .get("ner")
            .is_some_and(|s| s.contains("model.onnx"))
    );

    // 5. Neither file on disk: no candidate loads and NER reports entities_missing.
    let (res, loaded, needed, _used) = run("none-on-disk", "auto", "model.int8.onnx", false, false);
    assert!(res.entities_missing);
    assert!(loaded.is_empty());
    assert!(
        needed
            .components
            .get("ner")
            .is_some_and(|s| s.contains("model.int8.onnx"))
    );
}

#[test]
fn ocr_falls_back_to_other_br_model_when_chosen_absent() {
    let dir = ScopedDir::new("ocr-br-fallback-other");
    let models = dir.path().join("models");
    let ocr_dir = ModelCatalog::dir(&models, ModelCatalog::OCR);
    let dict = "a\nb\nc\nd\ne\nf\nC\nJ\nh\ni\nj\nk\nl\nm\nn\no\np\nq\nr\ns\nt\nu\nS\nA";
    let medium_mf = write_stub_file(&ocr_dir, "rec-br.onnx", b"stub-medium");
    let medium_sha = medium_mf.sha256.clone();
    let lite_mf = write_stub_file(&ocr_dir, "rec-br-lite.int8.onnx", b"stub-lite");
    fs::remove_file(ocr_dir.join("rec-br-lite.int8.onnx")).unwrap();
    let main_mf = write_stub_file(&ocr_dir, "rec.onnx", b"stub-main");
    fs::remove_file(ocr_dir.join("rec.onnx")).unwrap();
    let files = vec![
        write_stub_file(&ocr_dir, "det.onnx", b"stub-det"),
        main_mf,
        write_stub_file(&ocr_dir, "dict-main.txt", dict.as_bytes()),
        write_stub_file(&ocr_dir, "dict-vi.txt", dict.as_bytes()),
        medium_mf,
        lite_mf,
    ];
    let rec = |name: &str, file: &str, dict_name: &str, model: &str| OcrRecSpec {
        name: name.to_string(),
        file: file.to_string(),
        dict: dict_name.to_string(),
        input: "x".to_string(),
        height: 48,
        languages: vec!["en".to_string()],
        classes: 26,
        replaces_main: !model.is_empty(),
        model: model.to_string(),
    };
    let m = ModelManifest {
        name: ModelCatalog::OCR.to_string(),
        id: "synthetic/ocr".to_string(),
        revision: "syn-br-fb".to_string(),
        ocr: Some(OcrSpec {
            det: OcrDetSpec {
                file: "det.onnx".to_string(),
                input: "x".to_string(),
                thresh: 0.2,
                box_thresh: 0.45,
                unclip: 1.0,
                mean: vec![0.5, 0.5, 0.5],
                std: vec![0.5, 0.5, 0.5],
                max_side: 320,
            },
            rec: vec![
                rec("main", "rec.onnx", "dict-main.txt", ""),
                rec("br", "rec-br.onnx", "dict-vi.txt", "medium"),
                rec("br-lite", "rec-br-lite.onnx", "dict-vi.txt", "lite"),
            ],
        }),
        files,
        ..ModelManifest::default()
    };
    write_manifest(&ocr_dir, &m);
    let s = test_settings(dir.path(), |x| {
        x.inference.edition = "lite".into();
        x.inference.device = "cpu".into();
        x.ocr.enabled = true;
        x.ocr.engine = "onnx".into();
        x.ocr.languages = "en-US".into();
        x.ocr.model = "auto".into();
        x.ocr.precision = "auto".into();
        x.privacy.nsfw_filter = false;
    });
    let loaded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let b = recording_backend(Arc::clone(&loaded));
    let engine = RealEngine::with_backends(s.clone(), dir.path().to_path_buf(), Arc::clone(&b), b);
    let h = RequestHandler::new(&engine, || s.clone());
    let hello = send_req(
        &h,
        &WorkerRequest {
            op: "hello".into(),
            ..Default::default()
        },
        &[],
    )
    .hello
    .expect("hello");
    assert_eq!(
        Some(format!("rec-br.onnx@{}", &medium_sha[..12])),
        hello.ocr_model
    );
    let resp = send_req(&h, &ocr_request(256, 24, false), &bgra_pixel_bytes(256, 24));
    assert!(resp.ok, "{:?}", resp.error);
    assert_eq!(vec!["rec-br.onnx".to_string()], *loaded.lock().unwrap());
    let needed =
        br_contracts::ModelFileList::load(&br_contracts::DataPaths::models_needed(dir.path()));
    let need: Vec<String> = needed
        .components
        .get(ModelCatalog::OCR)
        .map(|set| set.iter().cloned().collect())
        .unwrap_or_default();
    assert!(need.contains(&"rec-br-lite.int8.onnx".to_string()), "got {need:?}");
}

#[test]
fn ocr_request_limits_override_consts() {
    let dir = ScopedDir::new("ocr-req-limits");
    let ocr_dir = ModelCatalog::dir(&dir.path().join("models"), ModelCatalog::OCR);
    let dict_en = "a\nb\nc\nd\ne\nf\n";
    let dict_ar = "\u{0627}\n\u{0628}\n\u{062A}\n";
    let files = vec![
        write_stub_file(&ocr_dir, "det.onnx", b"stub-det"),
        write_stub_file(&ocr_dir, "rec-main.onnx", b"stub-main"),
        write_stub_file(&ocr_dir, "dict-main.txt", dict_en.as_bytes()),
        write_stub_file(&ocr_dir, "rec-ar.onnx", b"stub-ar"),
        write_stub_file(&ocr_dir, "dict-ar.txt", dict_ar.as_bytes()),
    ];
    let manifest = ModelManifest {
        name: ModelCatalog::OCR.to_string(),
        id: "synthetic/ocr".to_string(),
        revision: "syn-limits".to_string(),
        ocr: Some(OcrSpec {
            det: OcrDetSpec {
                file: "det.onnx".to_string(),
                input: "x".to_string(),
                thresh: 0.2,
                box_thresh: 0.45,
                unclip: 1.0,
                mean: vec![0.5, 0.5, 0.5],
                std: vec![0.5, 0.5, 0.5],
                max_side: 320,
            },
            rec: vec![
                OcrRecSpec {
                    name: "main".to_string(),
                    file: "rec-main.onnx".to_string(),
                    dict: "dict-main.txt".to_string(),
                    input: "x".to_string(),
                    height: 48,
                    languages: vec!["en".to_string()],
                    classes: 8,
                    replaces_main: false,
                    model: String::new(),
                },
                OcrRecSpec {
                    name: "ar".to_string(),
                    file: "rec-ar.onnx".to_string(),
                    dict: "dict-ar.txt".to_string(),
                    input: "x".to_string(),
                    height: 48,
                    languages: vec!["ar".to_string()],
                    classes: 5,
                    replaces_main: false,
                    model: String::new(),
                },
            ],
        }),
        files,
        ..ModelManifest::default()
    };
    let ar_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ar_c = Arc::clone(&ar_calls);
    let backend: Arc<dyn IInferenceBackend> = Arc::new(MockBackend {
        name: "Mock",
        is_ov: false,
        devices: vec![dev_cpu()],
        loader: Box::new(move |model_path, device, _| {
            let file = model_path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
            let d = device.clone();
            if file == "det.onnx" {
                return Ok(Box::new(FnSession {
                    device: d,
                    inputs: vec![spec("x", TensorType::Float32, &[1, 3, -1, -1])],
                    outputs: vec![spec("out", TensorType::Float32, &[1, 1, -1, -1])],
                    handler: Box::new(|inputs| {
                        let h = inputs[0].shape[2] as i32;
                        let w = inputs[0].shape[3] as i32;
                        let mut prob = vec![0.0f32; (w * h) as usize];
                        for bx in 0..4 {
                            let x0 = 4 + bx * 50;
                            paint_box(&mut prob, w, x0, 4, x0 + 40, (h - 4).max(8), 0.9);
                        }
                        let mut map = HashMap::new();
                        map.insert("out".into(), HostTensor::f("out", prob, &[1, 1, h as i64, w as i64]));
                        Ok(map)
                    }),
                }));
            }
            if file == "rec-ar.onnx" {
                let ar_c = Arc::clone(&ar_c);
                return Ok(Box::new(FnSession {
                    device: d,
                    inputs: vec![spec("x", TensorType::Float32, &[1, 3, 48, -1])],
                    outputs: vec![spec("out", TensorType::Float32, &[1, -1, 5])],
                    handler: Box::new(move |inputs| {
                        ar_c.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                        let n = inputs[0].shape[0];
                        let t = 8i64;
                        let mut logits = vec![-10.0f32; (n * t * 5) as usize];
                        for bi in 0..n {
                            for ti in 0..t {
                                let cls = if ti % 2 == 0 { 1 } else { 0 };
                                logits[((bi * t + ti) * 5 + cls as i64) as usize] = 10.0;
                            }
                        }
                        let mut map = HashMap::new();
                        map.insert("out".into(), HostTensor::f("out", logits, &[n, t, 5]));
                        Ok(map)
                    }),
                }));
            }
            Ok(Box::new(FnSession {
                device: d,
                inputs: vec![spec("x", TensorType::Float32, &[1, 3, 48, -1])],
                outputs: vec![spec("out", TensorType::Float32, &[1, -1, 8])],
                handler: Box::new(|inputs| {
                    let n = inputs[0].shape[0];
                    let t = 8i64;
                    let mut logits = vec![-10.0f32; (n * t * 8) as usize];
                    for bi in 0..n {
                        for ti in 0..t {
                            let cls = if ti == 0 { 1 } else { 0 };
                            logits[((bi * t + ti) * 8 + cls as i64) as usize] = 10.0;
                        }
                    }
                    let mut map = HashMap::new();
                    map.insert("out".into(), HostTensor::f("out", logits, &[n, t, 8]));
                    Ok(map)
                }),
            }))
        }),
    });
    let mut ocr = PaddleOcr::new(backend, dev_cpu(), &manifest, manifest.ocr.as_ref().unwrap().rec.as_slice(), None, Some(false)).unwrap();
    let img = RgbImage {
        width: 240,
        height: 48,
        rgb: vec![200u8; 240 * 48 * 3],
    };
    let _ = ocr.read_with_limits(&img, Some(0), Some(0), Some(0)).unwrap();
    assert_eq!(0, ar_calls.load(std::sync::atomic::Ordering::Acquire));
}
