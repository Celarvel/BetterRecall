// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

#![allow(clippy::too_many_arguments, clippy::identity_op, clippy::cloned_ref_to_slice_refs)]

mod common;

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use br_worker::engine::ImageInput;
use br_worker::models::image_pipeline::{ImagePipeline, RgbImage};
use br_worker::models::manifest::{ImagePreprocessSpec, TokenizerSpec, VisionGraph};
use br_worker::models::tokenizer::GemmaTokenizer;
use br_worker::protocol::WorkerError;
use common::data_path;
use image::{ImageFormat, Rgb, RgbImage as ImgRgb};
use serde::Deserialize;

#[test]
fn tokenizer_matches_python_sentencepiece() {
    let _why = br_testwhy::why!("documented: Gemma SentencePiece tokenizer output must match reference Python SentencePiece token IDs (agents.md 3.3)");
    #[derive(Deserialize)]
    struct SpCase {
        text: String,
        ids: Vec<i64>,
    }

    let spec = TokenizerSpec {
        add_bos: false,
        add_eos: false,
        ..TokenizerSpec::default()
    };
    let tok = GemmaTokenizer::from_file(&data_path("sp.model"), spec).expect("load sp.model");
    let cases: Vec<SpCase> =
        serde_json::from_str(&fs::read_to_string(data_path("sp_expected.json")).unwrap())
            .expect("parse sp_expected.json");
    for c in cases {
        assert_eq!(c.ids, tok.encode(&c.text, 1000), "text={:?}", c.text);
    }
}

#[test]
#[ignore = "needs BR_GEMMA_TOKENIZER and BR_GEMMA_EXPECTED"]
fn real_gemma_tokenizer_matches_sentencepiece_when_available() {
    let _why = br_testwhy::why!("documented: real Gemma SentencePiece tokenizer must match reference SentencePiece IDs across test corpus (agents.md 3.3)");
    #[derive(Deserialize)]
    struct SpCase {
        text: String,
        ids: Vec<i64>,
    }
    let model = PathBuf::from(
        std::env::var_os("BR_GEMMA_TOKENIZER").expect("BR_GEMMA_TOKENIZER must be set"),
    );
    let expected = PathBuf::from(
        std::env::var_os("BR_GEMMA_EXPECTED").expect("BR_GEMMA_EXPECTED must be set"),
    );
    assert!(model.is_file(), "BR_GEMMA_TOKENIZER not found: {}", model.display());
    assert!(expected.is_file(), "BR_GEMMA_EXPECTED not found: {}", expected.display());
    let tok = GemmaTokenizer::from_file(
        &model,
        TokenizerSpec {
            add_bos: false,
            add_eos: false,
            ..TokenizerSpec::default()
        },
    )
    .expect("load real tokenizer");
    let cases: Vec<SpCase> =
        serde_json::from_str(&fs::read_to_string(expected).unwrap()).unwrap();
    for c in cases {
        assert_eq!(c.ids, tok.encode(&c.text, 100_000));
    }
}

#[test]
fn tokenizer_adds_bos_eos_and_truncates() {
    let _why = br_testwhy::why!("documented: Gemma tokenizer adds BOS/EOS tokens and truncates to max sequence length preserving EOS (agents.md 3.3)");
    let tok = GemmaTokenizer::from_file(
        &data_path("sp.model"),
        TokenizerSpec {
            add_bos: true,
            add_eos: true,
            bos_id: 2,
            eos_id: 1,
            ..TokenizerSpec::default()
        },
    )
    .expect("load sp.model");
    let ids = tok.encode(
        "title: none | text: a spreadsheet with quarterly sales figures and much more text",
        8,
    );
    assert_eq!(8, ids.len());
    assert_eq!(2, ids[0]);
    assert_eq!(1, *ids.last().unwrap());
}

#[test]
fn a_cut_encoding_is_the_start_of_the_full_one() {
    let _why = br_testwhy::why!("C17 the tokenizer encoded whole texts before cutting them to max_len; it stops early and must still give the first ids of the full encoding");
    let spec = TokenizerSpec {
        add_bos: false,
        add_eos: false,
        ..TokenizerSpec::default()
    };
    let tok = GemmaTokenizer::from_file(&data_path("sp.model"), spec).expect("load sp.model");
    let text = "  title: none |  text: 12 quarterly   figures\n\nxin ch\u{e0}o \u{4e2d}\u{6587} \u{1f600} caf\u{e9}\u{2581}\u{2581}end ";
    let full = tok.encode(text, 10_000);
    assert!(full.len() > 20, "{}", full.len());
    for n in 0..=full.len() + 1 {
        assert_eq!(full[..n.min(full.len())], tok.encode(text, n), "max_len {n}");
    }
}

#[test]
fn resize_matches_pillow_within_one_level() {
    let _why = br_testwhy::why!("documented: image pipeline resize matches Pillow reference within 1 pixel level so vision embeddings stay aligned (agents.md 3.3)");
    #[derive(Deserialize)]
    struct ResizeRefEntry {
        mode: String,
        w: i32,
        h: i32,
        rgb: Vec<u8>,
    }
    #[derive(Deserialize)]
    struct ResizeRefRoot {
        w: i32,
        h: i32,
        rgb: Vec<u8>,
        refs: Vec<ResizeRefEntry>,
    }

    let root: ResizeRefRoot =
        serde_json::from_str(&fs::read_to_string(data_path("resize_ref.json")).unwrap()).unwrap();
    let src = RgbImage {
        width: root.w,
        height: root.h,
        rgb: root.rgb,
    };
    for r in root.refs {
        let got = ImagePipeline::resize(&src, r.w, r.h, &r.mode);
        let max_diff = r
            .rgb
            .iter()
            .zip(got.rgb.iter())
            .map(|(&a, &b)| (a as i32 - b as i32).abs())
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 1,
            "{} {}x{}: max diff {max_diff}",
            r.mode,
            r.w,
            r.h
        );
    }
}

#[test]
fn decode_png_and_webp_through_image() {
    let _why = br_testwhy::why!("documented: ImagePipeline::decode supports PNG, WebP, and JPEG and rejects corrupt or mismatched format bytes as BadRequest (agents.md 2.3, 3.3)");
    let img_buf = ImgRgb::from_pixel(16, 8, Rgb([200, 100, 50]));
    let dyn_img = image::DynamicImage::ImageRgb8(img_buf);
    for (fmt_str, enc_fmt) in [
        ("png", ImageFormat::Png),
        ("webp", ImageFormat::WebP),
        ("jpeg", ImageFormat::Jpeg),
    ] {
        let mut encoded = Vec::new();
        dyn_img
            .write_to(&mut Cursor::new(&mut encoded), enc_fmt)
            .expect("encode image");
        let decoded = ImagePipeline::decode(&ImageInput {
            format: fmt_str,
            width: 0,
            height: 0,
            stride: 0,
            bytes: &encoded,
        })
        .expect("decode image");
        assert_eq!(16, decoded.width);
        assert!((195..=205).contains(&decoded.rgb[0]));
        assert!((95..=105).contains(&decoded.rgb[1]));
    }
    assert!(matches!(
        ImagePipeline::decode(&ImageInput {
            format: "png",
            width: 0,
            height: 0,
            stride: 0,
            bytes: &[1, 2, 3],
        }),
        Err(WorkerError::BadRequest(_))
    ));
    let mut png = Vec::new();
    dyn_img
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    assert!(matches!(
        ImagePipeline::decode(&ImageInput {
            format: "webp",
            width: 0,
            height: 0,
            stride: 0,
            bytes: &png,
        }),
        Err(WorkerError::BadRequest(_))
    ));
}

#[test]
fn aspect_size_matches_transformers() {
    let _why = br_testwhy::why!("documented: aspect-preserving vision resize matches Transformers Gemma4 patch/pooling grid dimensions for 70/140/280 token budgets (agents.md 3.3)");
    for (h, w, budget, eh, ew) in [
        (720, 1280, 70, 288, 528),
        (720, 1280, 280, 576, 1056),
        (768, 1024, 140, 480, 624),
        (768, 1024, 280, 672, 912),
        (1080, 2560, 280, 480, 1200),
        (1920, 1080, 140, 720, 384),
        (10, 4000, 70, 48, 3360),
        (4000, 10, 280, 13440, 48),
        (48, 48, 70, 384, 384),
    ] {
        assert_eq!(
            (eh, ew),
            ImagePipeline::aspect_size(h, w, 16, budget * 9, 3).unwrap()
        );
    }
}

#[test]
fn patches_follow_the_gemma4_processor_layout() {
    let _why = br_testwhy::why!("documented: vision patch packing, position IDs, padding sentinel -1, and 3x3 pool weights follow Gemma4 processor layout (agents.md 3.3)");
    let v = VisionGraph {
        tokens: 70,
        positions_input: Some("position_ids".to_string()),
        pool_input: Some("pool_weights".to_string()),
        preprocess: ImagePreprocessSpec {
            mean: vec![0.0, 0.0, 0.0],
            std: vec![1.0, 1.0, 1.0],
            ..ImagePreprocessSpec::default()
        },
        ..VisionGraph::default()
    };
    const H: i32 = 288;
    const W: i32 = 528;
    assert_eq!(
        (H, W),
        ImagePipeline::aspect_size(H, W, 16, v.patch_budget(), 3).unwrap()
    );
    let mut rgb = vec![0u8; (W * H * 3) as usize];
    for y in 0..H {
        for x in 0..W {
            for c in 0..3 {
                rgb[((y * W + x) * 3 + c) as usize] = ((x + 2 * y + 50 * c) % 256) as u8;
            }
        }
    }
    let out = ImagePipeline::to_patches(
        &RgbImage {
            width: W,
            height: H,
            rgb,
        },
        &v,
    )
    .unwrap();
    assert_eq!((H, W), (out.height, out.width));
    let nh = (H / 16) as usize;
    let nw = (W / 16) as usize;
    assert_eq!((nh * nw / 9) as i32, out.soft_tokens);
    assert_eq!(630 * 768, out.patches.len());

    let idx = nw + 2;
    assert_eq!(2, out.positions[idx * 2]);
    assert_eq!(1, out.positions[idx * 2 + 1]);
    let want_elem = ((37 + 2 * 19 + 50) % 256) as f32 / 255.0;
    assert!((out.patches[idx * 768 + (3 * 16 + 5) * 3 + 1] - want_elem).abs() < 1e-6);
    assert_eq!(-1, out.positions[(nh * nw) * 2]);
    assert_eq!(-1, *out.positions.last().unwrap());
    assert_eq!(0.0f32, *out.patches.last().unwrap());

    let pool = out.pool_weights.expect("pool weights");
    assert_eq!(70 * 630, pool.len());
    assert!((pool[idx] - 1.0 / 9.0).abs() < 1e-6);
    let idx34 = 3 * nw + 4;
    let slot34 = 4 / 3 + (nw / 3) * (3 / 3);
    assert!((pool[slot34 * 630 + idx34] - 1.0 / 9.0).abs() < 1e-6);
    assert_eq!(0.0f32, pool[idx34]);

    for p_idx in 0..(nh * nw) {
        let col_sum: f32 = (0..70).map(|s| pool[s * 630 + p_idx]).sum();
        assert!((col_sum - 1.0 / 9.0).abs() < 1e-6);
    }
    let pad_idx = nh * nw;
    let pad_col_sum: f32 = (0..70).map(|s| pool[s * 630 + pad_idx]).sum();
    assert_eq!(0.0f32, pad_col_sum);

    let nonzero_slots: usize = (0..70)
        .filter(|&s| (0..630).any(|p_idx| pool[s * 630 + p_idx] != 0.0))
        .count();
    assert_eq!(out.soft_tokens as usize, nonzero_slots);
}

