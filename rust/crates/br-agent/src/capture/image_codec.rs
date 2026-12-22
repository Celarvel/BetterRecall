// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Keyframe image codecs: WebP/JPEG via `libSkiaSharp.dll`, AVIF via `avif.dll`, JPEG XL via `jxl.dll`.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use zeroize::Zeroize;

use crate::codecs::avif::AvifEncodeParams;
use crate::codecs::{Avif, Jxl, Skia};
use crate::seams::ImageDecoder;
use crate::util::AgentLog;

static AVIF_SPEED: AtomicI32 = AtomicI32::new(7);
static AVIF_THREADS: AtomicI32 = AtomicI32::new(1);
static JXL_EFFORT: AtomicI32 = AtomicI32::new(3);
static WARNED_AVIF: AtomicBool = AtomicBool::new(false);
static WARNED_JXL: AtomicBool = AtomicBool::new(false);

pub struct ImageCodec;

impl ImageCodec {
    pub const AVIF_QUALITY_OFFSET: i32 = 25;
    pub const JPEG_FULL_CHROMA: &str = "jpeg-444";

    pub fn avif_speed() -> i32 {
        AVIF_SPEED.load(Ordering::Relaxed)
    }

    pub fn set_avif_speed(speed: i32) {
        AVIF_SPEED.store(speed, Ordering::Relaxed);
    }

    pub fn avif_threads() -> i32 {
        AVIF_THREADS.load(Ordering::Relaxed)
    }

    pub fn set_avif_threads(threads: i32) {
        AVIF_THREADS.store(threads.max(1), Ordering::Relaxed);
    }

    pub fn jxl_effort() -> i32 {
        JXL_EFFORT.load(Ordering::Relaxed)
    }

    pub fn set_jxl_effort(effort: i32) {
        JXL_EFFORT.store(effort, Ordering::Relaxed);
    }

    pub fn mime(format: &str) -> &'static str {
        match format {
            "jpeg" | Self::JPEG_FULL_CHROMA => "image/jpeg",
            "avif" => "image/avif",
            "jxl" => "image/jxl",
            "png" => "image/png",
            _ => "image/webp",
        }
    }

    pub fn commonly_decodable(mime: &str) -> bool {
        matches!(mime, "image/webp" | "image/jpeg" | "image/png")
    }

    pub fn preload() {
        if !Avif::try_load() {
            AgentLog::warn(&format!(
                "AVIF codec not loaded: {}",
                Avif::load_error().unwrap_or_default()
            ));
        }
        if !Jxl::try_load() {
            AgentLog::warn(&format!(
                "JPEG XL codec not loaded: {}",
                Jxl::load_error().unwrap_or_default()
            ));
        }
        if !Skia::try_load() {
            AgentLog::warn(&format!(
                "SkiaSharp not loaded: {}",
                Skia::load_error().unwrap_or_default()
            ));
        }
    }

    pub fn resolve(format: &str) -> &'static str {
        match format {
            "jpeg" => "jpeg",
            "avif" => {
                if Avif::try_load() {
                    "avif"
                } else {
                    if !WARNED_AVIF.swap(true, Ordering::AcqRel) {
                        AgentLog::warn(&format!(
                            "AVIF unavailable ({}); keyframes are WebP",
                            Avif::load_error().unwrap_or_default()
                        ));
                    }
                    "webp"
                }
            }
            "jxl" => {
                if Jxl::try_load() {
                    "jxl"
                } else {
                    if !WARNED_JXL.swap(true, Ordering::AcqRel) {
                        AgentLog::warn(&format!(
                            "JPEG XL unavailable ({}); keyframes are WebP",
                            Jxl::load_error().unwrap_or_default()
                        ));
                    }
                    "webp"
                }
            }
            _ => "webp",
        }
    }

    pub unsafe fn encode_bgra(
        bgra: *const u8,
        width: i32,
        height: i32,
        stride: i32,
        format: &str,
        quality: i32,
    ) -> Result<Vec<u8>, String> {
        match format {
            // SAFETY: caller upholds `bgra` is valid for `height * stride` readable bytes.
            "avif" => unsafe {
                Avif::encode(
                    bgra,
                    AvifEncodeParams {
                        width,
                        height,
                        stride,
                        quality: (quality - Self::AVIF_QUALITY_OFFSET).clamp(0, 100),
                        speed: Self::avif_speed(),
                        threads: 0,
                        tune_content: None,
                    },
                )
            },
            // SAFETY: caller upholds `bgra` is valid for `height * stride` readable bytes.
            "jxl" => unsafe {
                Jxl::encode(bgra, width, height, stride, quality, Self::jxl_effort())
            },
            // SAFETY: caller upholds `bgra` is valid for `height * stride` readable bytes.
            "jpeg" => unsafe { Skia::encode_jpeg(bgra, width, height, stride, quality, false) },
            // SAFETY: caller upholds `bgra` is valid for `height * stride` readable bytes.
            Self::JPEG_FULL_CHROMA => unsafe {
                Skia::encode_jpeg(bgra, width, height, stride, quality, true)
            },
            // SAFETY: caller upholds `bgra` is valid for `height * stride` readable bytes.
            "png" => unsafe { encode_png_bgra(bgra, width, height, stride) },
            // SAFETY: caller upholds `bgra` is valid for `height * stride` readable bytes.
            _ => unsafe { Skia::encode_webp(bgra, width, height, stride, quality) },
        }
    }

    pub fn decode_bgra(encoded: &[u8], mime: &str) -> Result<(Vec<u8>, i32, i32), String> {
        match mime {
            "image/avif" => Avif::decode(encoded),
            "image/jxl" => Jxl::decode(encoded),
            _ => Skia::decode_bgra(encoded),
        }
    }

    pub fn resize_to_webp(
        encoded: &[u8],
        mime: &str,
        width: i32,
        quality: i32,
    ) -> Result<(Vec<u8>, i32, i32), String> {
        let (mut px, w0, h0) = Self::decode_bgra(encoded, mime)?;
        let w = width.min(w0);
        let h = ((h0 as f64) * (w as f64) / (w0 as f64)).round().max(1.0) as i32;
        
        if w != w0 {
            // SAFETY: `px` was decoded to `w0 * h0 * 4` tightly packed BGRA bytes.
            let mut scaled = unsafe { Skia::scale_bgra(px.as_ptr(), w0, h0, w0 * 4, w, h, true) };
            // PRIVACY: zeroize decoded screen pixels as soon as scaling finishes.
            px.zeroize();
            match scaled {
                Ok(ref mut s_px) => {
                    // SAFETY: `s_px` was produced by `scale_bgra` with `w * h * 4` tightly packed BGRA bytes.
                    let enc = unsafe { Skia::encode_webp(s_px.as_ptr(), w, h, w * 4, quality) };
                    // PRIVACY: zeroize scaled screen pixels before returning.
                    s_px.zeroize();
                    enc.map(|b| (b, w, h))
                }
                Err(e) => Err(e),
            }
        } else {
            // SAFETY: `px` was decoded to `w0 * h0 * 4` tightly packed BGRA bytes.
            let enc = unsafe { Skia::encode_webp(px.as_ptr(), w0, h0, w0 * 4, quality) };
            // PRIVACY: zeroize decoded screen pixels before returning.
            px.zeroize();
            enc.map(|b| (b, w0, h0))
        }
    }

    pub fn transcode(
        encoded: &[u8],
        mime: &str,
        to_format: &str,
        quality: i32,
    ) -> Result<(Vec<u8>, &'static str, i32, i32), String> {
        let (mut px, w, h) = Self::decode_bgra(encoded, mime)?;
        // SAFETY: `px` was decoded to `w * h * 4` tightly packed BGRA bytes.
        let enc = unsafe { Self::encode_bgra(px.as_ptr(), w, h, w * 4, to_format, quality) };
        // PRIVACY: zeroize decoded screen pixels after transcoding.
        px.zeroize();
        enc.map(|bytes| (bytes, Self::mime(to_format), w, h))
    }

    pub fn scale_and_encode(
        encoded: &[u8],
        mime: &str,
        to_format: &str,
        max_px: i32,
        quality: i32,
    ) -> Result<(Vec<u8>, &'static str, i32, i32), String> {
        let (mut px, w0, h0) = Self::decode_bgra(encoded, mime)?;
        let longest = w0.max(h0);
        let (w, h, mut out_px) = if max_px > 0 && longest > max_px {
            let scale = max_px as f64 / longest as f64;
            let nw = ((w0 as f64) * scale).round().max(1.0) as i32;
            let nh = ((h0 as f64) * scale).round().max(1.0) as i32;
            // SAFETY: `px` was decoded to `w0 * h0 * 4` tightly packed BGRA bytes.
            let scaled = unsafe { Skia::scale_bgra(px.as_ptr(), w0, h0, w0 * 4, nw, nh, true) };
            // PRIVACY: zeroize decoded screen pixels as soon as scaling finishes.
            px.zeroize();
            (nw, nh, scaled?)
        } else {
            (w0, h0, px)
        };
        // SAFETY: `out_px` holds `w * h * 4` tightly packed BGRA bytes.
        let enc = unsafe { Self::encode_bgra(out_px.as_ptr(), w, h, w * 4, to_format, quality) };
        // PRIVACY: zeroize scaled screen pixels before returning.
        out_px.zeroize();
        enc.map(|bytes| (bytes, Self::mime(to_format), w, h))
    }
}

unsafe fn encode_png_bgra(
    bgra: *const u8,
    width: i32,
    height: i32,
    stride: i32,
) -> Result<Vec<u8>, String> {
    if bgra.is_null() || width <= 0 || height <= 0 || stride < width * 4 {
        return Err("Invalid PNG input dimensions.".to_string());
    }
    let w = width as usize;
    let h = height as usize;
    let s = stride as usize;
    let mut rgba = Vec::with_capacity(w * h * 4);
    // SAFETY: caller upholds `bgra` is valid for `height * stride` readable bytes.
    let src = unsafe { std::slice::from_raw_parts(bgra, h * s) };
    for y in 0..h {
        let row = &src[y * s..y * s + w * 4];
        for px in row.as_chunks::<4>().0 {
            rgba.push(px[2]);
            rgba.push(px[1]);
            rgba.push(px[0]);
            rgba.push(255);
        }
    }
    let mut out = Vec::new();
    let res = (|| {
        let mut enc = png::Encoder::new(&mut out, width as u32, height as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| format!("PNG header failed: {e}"))?;
        writer.write_image_data(&rgba).map_err(|e| format!("PNG encode failed: {e}"))?;
        Ok(())
    })();
    // PRIVACY: zeroize temporary RGBA pixel buffer immediately after encoding.
    rgba.zeroize();
    res.map(|()| out)
}

pub struct ImageCodecDecoder;

impl ImageDecoder for ImageCodecDecoder {
    fn decode_bgra(&self, bytes: &[u8], mime: &str) -> Result<(Vec<u8>, i32, i32), String> {
        ImageCodec::decode_bgra(bytes, mime)
    }
}
