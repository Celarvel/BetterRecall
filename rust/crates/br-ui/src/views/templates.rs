// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Shared capture card / tile templates ported from `Views/Templates.xaml` (`CaptureTileTemplate`)
//! and `Views/LauncherWindow.xaml` (`ResultCardTemplate`), plus demo/fallback thumbnail resolution.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, FontWeight, HighlightStyle, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, ObjectFit, ParentElement as _, RenderImage, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, StyledText, Window, div, img,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};
use image::{Frame, RgbaImage};
use smallvec::smallvec;

use crate::fluent::controls::FluentButton;
use crate::fluent::icons::{MICROPHONE, MORE, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{FONT_TEXT, caption};
use crate::mock::{CaptureItem, demo_image_filename_for_title, render_fallback_bgra};

/// Resolved image source for a capture thumbnail or keyframe.
#[derive(Clone)]
pub enum CaptureImageSource {
    File(PathBuf),
    Fallback(Arc<RenderImage>),
}

impl CaptureImageSource {
    pub fn into_img_element(self, fit: ObjectFit) -> gpui::Img {
        match self {
            Self::File(path) => img(path).object_fit(fit),
            Self::Fallback(render_img) => img(render_img).object_fit(fit),
        }
    }
}

const LIVE_CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;

/// Cache of fallback `RenderImage` bitmaps (mock mode) and LRU-bounded decoded images (live pipe mode).
#[derive(Default)]
pub struct ThumbnailCache {
    fallbacks: HashMap<String, Arc<RenderImage>>,
    live_entries: HashMap<String, (Option<Arc<RenderImage>>, usize)>,
    live_order: VecDeque<String>,
    live_bytes: usize,
    live_pending: HashSet<String>,
    live_generation: u64,
}

impl ThumbnailCache {
    pub fn clear(&mut self) {
        self.fallbacks.clear();
        self.clear_live();
    }

    pub fn clear_live(&mut self) {
        self.live_entries.clear();
        self.live_order.clear();
        self.live_bytes = 0;
        self.live_pending.clear();
        self.live_generation = self.live_generation.wrapping_add(1);
    }

    pub fn live_generation(&self) -> u64 {
        self.live_generation
    }

    pub fn resolve(
        &mut self,
        assets_dir: Option<&Path>,
        id: &str,
        app: &str,
        title: &str,
    ) -> CaptureImageSource {
        if let Some(dir) = assets_dir
            && let Some(file) = demo_image_filename_for_title(title)
        {
            let path = dir.join(file);
            if path.is_file() {
                return CaptureImageSource::File(path);
            }
        }
        let img = self
            .fallbacks
            .entry(id.to_string())
            .or_insert_with(|| build_fallback_render_image(id, app, 320, 180))
            .clone();
        CaptureImageSource::Fallback(img)
    }

    /// Resolve an image for card/tile or detail view without blocking on the pipe.
    /// In mock mode (`!is_live`), delegates to `resolve()` for pixel-exact output.
    /// In live mode, returns `Some` only if already decoded in memory (use `claim_thumb`/`claim_keyframe`
    /// to schedule a background pipe fetch).
    pub fn resolve_thumb_nonblocking(
        &mut self,
        is_live: bool,
        assets_dir: Option<&Path>,
        id: &str,
        app: &str,
        title: &str,
    ) -> Option<CaptureImageSource> {
        if !is_live {
            return Some(self.resolve(assets_dir, id, app, title));
        }
        let key = format!("t:{id}");
        self.live_entries
            .get(&key)
            .and_then(|(img, _)| img.as_ref().map(|i| CaptureImageSource::Fallback(i.clone())))
    }

    pub fn resolve_keyframe_nonblocking(
        &mut self,
        is_live: bool,
        assets_dir: Option<&Path>,
        id: &str,
        app: &str,
        title: &str,
    ) -> Option<CaptureImageSource> {
        if !is_live {
            return Some(self.resolve(assets_dir, id, app, title));
        }
        let key = format!("k:{id}");
        if let Some((Some(img), _)) = self.live_entries.get(&key) {
            return Some(CaptureImageSource::Fallback(img.clone()));
        }
        // Fallback to thumb while full keyframe is in flight if already cached.
        let tkey = format!("t:{id}");
        self.live_entries
            .get(&tkey)
            .and_then(|(img, _)| img.as_ref().map(|i| CaptureImageSource::Fallback(i.clone())))
    }

    pub fn claim_thumb_fetch(&mut self, id: &str) -> bool {
        self.claim_key(format!("t:{id}"))
    }

    pub fn claim_keyframe_fetch(&mut self, id: &str) -> bool {
        self.claim_key(format!("k:{id}"))
    }

    fn claim_key(&mut self, key: String) -> bool {
        if self.live_entries.contains_key(&key) || self.live_pending.contains(&key) {
            return false;
        }
        self.live_pending.insert(key);
        true
    }

    pub fn finish_live_fetch(
        &mut self,
        key: String,
        generation: u64,
        decoded: Option<(Arc<RenderImage>, usize)>,
    ) {
        if generation != self.live_generation {
            return;
        }
        self.live_pending.remove(&key);
        let (img, cost) = match decoded {
            Some((img, cost)) => (Some(img), cost),
            None => (None, 0),
        };
        if let Some((_, old_cost)) = self.live_entries.remove(&key) {
            self.live_bytes = self.live_bytes.saturating_sub(old_cost);
            self.live_order.retain(|k| k != &key);
        }
        while !self.live_order.is_empty() && self.live_bytes + cost > LIVE_CACHE_MAX_BYTES {
            if let Some(evict) = self.live_order.pop_front()
                && let Some((_, c)) = self.live_entries.remove(&evict)
            {
                self.live_bytes = self.live_bytes.saturating_sub(c);
            }
        }
        self.live_bytes += cost;
        self.live_order.push_back(key.clone());
        self.live_entries.insert(key, (img, cost));
    }

    pub fn invalidate_capture(&mut self, id: &str) {
        for key in [format!("t:{id}"), format!("k:{id}")] {
            self.live_pending.remove(&key);
            if let Some((_, cost)) = self.live_entries.remove(&key) {
                self.live_bytes = self.live_bytes.saturating_sub(cost);
                self.live_order.retain(|k| k != &key);
            }
        }
    }
}

/// Decode encoded image bytes (WebP / PNG / JPEG) into a GPUI `RenderImage` (BGRA8) and byte size.
pub fn decode_wire_image(bytes: &[u8]) -> Option<(Arc<RenderImage>, usize)> {
    let mut rgba = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let raw: &mut [u8] = &mut rgba;
    for px in raw.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let byte_len = raw.len();
    let img = Arc::new(RenderImage::new(smallvec![Frame::new(rgba)]));
    let _ = (w, h);
    Some((img, byte_len))
}

/// Re-encode wire image bytes (WebP / PNG / JPEG) as uncompressed PNG bytes for clipboard/Save As.
pub fn wire_image_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut rgba = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let raw: &mut [u8] = &mut rgba;
    for px in raw.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(encode_bgra_as_png(rgba.as_raw(), w, h))
}

/// Pick a deterministic demo PNG from `assets\demo` by index (used for mock replay preview).
pub fn demo_image_path_for_index(assets_dir: &Path, idx: usize) -> Option<PathBuf> {
    const DEMO_FILES: [&str; 6] = [
        "code-agentclient.png",
        "mail-invoice.png",
        "pr-replay-export.png",
        "docs-planning.png",
        "chat-standup.png",
        "term-dotnet-build.png",
    ];
    let candidate = assets_dir.join(DEMO_FILES[idx % DEMO_FILES.len()]);
    candidate.is_file().then_some(candidate)
}

/// Read PNG bytes for a capture (demo PNG if present, otherwise encoded fallback PNG).
pub fn capture_png_bytes(
    assets_dir: Option<&Path>,
    id: &str,
    app: &str,
    title: &str,
) -> Vec<u8> {
    if let Some(dir) = assets_dir
        && let Some(file) = demo_image_filename_for_title(title)
    {
        let path = dir.join(file);
        if let Ok(bytes) = std::fs::read(&path) {
            return bytes;
        }
    }
    let bgra = render_fallback_bgra(id, app, 960, 540);
    encode_bgra_as_png(&bgra, 960, 540)
}

fn build_fallback_render_image(id: &str, app: &str, w: u32, h: u32) -> Arc<RenderImage> {
    let bgra = render_fallback_bgra(id, app, w, h);
    let buf = RgbaImage::from_raw(w, h, bgra).expect("fallback BGRA buffer size");
    Arc::new(RenderImage::new(smallvec![Frame::new(buf)]))
}

/// Minimal dependency-free RGB PNG encoder (uncompressed zlib stored blocks) for fallback
/// clipboard copy and Save As when `assets\demo` is not present.
pub fn encode_bgra_as_png(bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = 1 + w * 3;
    let mut raw = Vec::with_capacity(row_bytes * h);
    for y in 0..h {
        raw.push(0); // filter: None
        for x in 0..w {
            let i = (y * w + x) * 4;
            let b = bgra.get(i).copied().unwrap_or(0);
            let g = bgra.get(i + 1).copied().unwrap_or(0);
            let r = bgra.get(i + 2).copied().unwrap_or(0);
            raw.push(r);
            raw.push(g);
            raw.push(b);
        }
    }

    // Wrap raw scanlines in valid zlib stored blocks (no external deflate crate required).
    let mut zlib = Vec::with_capacity(raw.len() + (raw.len() / 65_535 + 1) * 5 + 6);
    zlib.push(0x78); // CMF: deflate, 32K window
    zlib.push(0x01); // FLG: no dict, check bits valid
    let mut offset = 0usize;
    while offset < raw.len() {
        let end = (offset + 65_535).min(raw.len());
        let is_last = end == raw.len();
        let len = (end - offset) as u16;
        zlib.push(u8::from(is_last));
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..end]);
        offset = end;
    }
    let adler = adler32(&raw);
    zlib.extend_from_slice(&adler.to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // 8-bit
    ihdr[9] = 2; // RGB
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &zlib);
    write_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in data {
        s1 = (s1 + u32::from(b)) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for part in parts {
        for &b in *part {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    0xEDB8_8320 ^ (crc >> 1)
                } else {
                    crc >> 1
                };
            }
        }
    }
    !crc
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&[kind, data]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Render a launcher `ResultCardTemplate` (`LauncherWindow.xaml` lines 13-58):
/// `264×178`, `CornerRadius=8`, `"Found <query>  ·  <ago>"` header + `"..."` button,
/// `142px` thumbnail row (`Margin="6,0,6,6"`, `CornerRadius=6`) with audio snippet or image,
/// optional `"Weak match"` badge, and bottom-left source chip pill.
#[allow(clippy::too_many_arguments)]
pub fn render_result_card(
    flat_idx: usize,
    item: &CaptureItem,
    thumb: Option<CaptureImageSource>,
    selected: bool,
    t: &FluentTheme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_more: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_context: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let hover_bg = t.control_fill_secondary;

    // Single StyledText run preserves exact spaces ("Found <query>  ·  <ago>") matching WinUI <Run> elements.
    let prefix = "Found ";
    let sep = "  ·  ";
    let header_str = format!("{prefix}{}{sep}{}", item.query, item.ago);
    let q_start = prefix.len();
    let q_end = q_start + item.query.len();
    let sep_end = q_end + sep.len();
    let mut highlights = Vec::with_capacity(3);
    if q_end > q_start {
        highlights.push((
            q_start..q_end,
            HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            },
        ));
    }
    highlights.push((
        q_end..sep_end,
        HighlightStyle {
            color: Some(t.text_tertiary),
            ..Default::default()
        },
    ));
    if header_str.len() > sep_end {
        highlights.push((
            sep_end..header_str.len(),
            HighlightStyle {
                color: Some(t.text_secondary),
                ..Default::default()
            },
        ));
    }

    let header_row = h_flex()
        .w_full()
        .h(px(34.0))
        .pl(px(10.0))
        .pt(px(2.0))
        .pr(px(2.0))
        .pb(px(2.0))
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_family(SharedString::new_static(FONT_TEXT))
                .text_size(px(13.0))
                .line_height(px(18.0))
                .text_color(t.text_primary)
                .child(StyledText::new(header_str).with_highlights(highlights)),
        )
        .child(
            FluentButton::new(("card-more", flat_idx))
                .accessible_name("More options")
                .subtle()
                .size(px(32.0), px(30.0))
                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                .content(glyph_icon(MORE, 14.0).text_color(t.text_primary))
                .on_click(move |ev, window, cx| {
                    on_more(ev, window, cx);
                    cx.stop_propagation();
                }),
        );

    let badge_chip = div()
        .absolute()
        .left(px(8.0))
        .bottom(px(8.0))
        .pl(px(3.0))
        .pt(px(3.0))
        .pr(px(10.0))
        .pb(px(3.0))
        .rounded(px(13.0))
        .bg(t.acrylic_in_app_fill_default)
        .border_1()
        .border_color(t.card_stroke_default)
        .child(
            h_flex()
                .gap(px(6.0))
                .items_center()
                .child(
                    div()
                        .w(px(20.0))
                        .h(px(20.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(t.accent_fill_default)
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_family(SharedString::new_static(FONT_TEXT))
                        .text_size(px(11.0))
                        .line_height(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_on_accent_primary)
                        .child(item.badge_initial()),
                )
                .child(
                    div()
                        .font_family(SharedString::new_static(FONT_TEXT))
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .max_w(px(190.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(t.text_primary)
                        .child(item.badge_text().to_string()),
                ),
        );

    let mut thumb_box = div()
        .relative()
        .flex_1()
        .min_h_0()
        .ml(px(6.0))
        .mr(px(6.0))
        .mb(px(6.0))
        .rounded(px(6.0))
        .bg(t.subtle_fill_secondary)
        .overflow_hidden();

    if item.is_audio() {
        thumb_box = thumb_box.child(
            v_flex()
                .size_full()
                .pl(px(12.0))
                .pt(px(10.0))
                .pr(px(12.0))
                .pb(px(34.0))
                .gap(px(6.0))
                .child(glyph_icon(MICROPHONE, 20.0).text_color(t.accent_text_primary))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .font_family(SharedString::new_static(FONT_TEXT))
                        .text_size(px(13.0))
                        .line_height(px(18.0))
                        .text_color(t.text_primary)
                        .child(item.tile_text().to_string()),
                ),
        );
    } else if let Some(src) = thumb {
        thumb_box = thumb_box.child(src.into_img_element(ObjectFit::Cover).size_full());
    }

    if item.is_weak {
        thumb_box = thumb_box.child(
            div()
                .absolute()
                .top(px(6.0))
                .right(px(6.0))
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(t.system_caution_bg)
                .child(caption("Weak match").text_color(t.system_caution)),
        );
    }

    thumb_box = thumb_box.child(badge_chip);

    // Crisp 2px accent border when selected, 1px card stroke + 1px inner pad when unselected:
    // zero layout shift and no shadow bleed through the translucent card background.
    v_flex()
        .id(("result-card", flat_idx))
        .w(px(264.0))
        .h(px(178.0))
        .flex_shrink_0()
        .rounded(px(8.0))
        .bg(t.card_bg_default)
        .when(selected, |d| d.border_2().border_color(t.accent_fill_default))
        .when(!selected, |d| {
            d.border_1().border_color(t.card_stroke_default).p(px(1.0))
        })
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click)
        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
            on_context(ev, window, cx);
            cx.stop_propagation();
        })
        .child(header_row)
        .child(thumb_box)
        .into_any_element()
}

/// Shared `CaptureTileTemplate` from `Views/Templates.xaml` (`232×178` min, `CornerRadius=6`)
/// used by Timeline and other capture grids.
pub fn render_capture_tile(
    idx: usize,
    item: &CaptureItem,
    thumb: Option<CaptureImageSource>,
    selected: bool,
    t: &FluentTheme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_context: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let hover_bg = t.control_fill_secondary;

    let mut media = div()
        .relative()
        .w_full()
        .h(px(132.0))
        .bg(t.subtle_fill_secondary)
        .overflow_hidden();

    if item.is_audio() {
        media = media.child(
            v_flex()
                .size_full()
                .p(px(12.0))
                .gap(px(6.0))
                .justify_center()
                .child(glyph_icon(MICROPHONE, 22.0).text_color(t.text_primary))
                .child(
                    caption(item.tile_text().to_string())
                        .text_color(t.text_primary)
                        .overflow_hidden(),
                ),
        );
    } else if let Some(src) = thumb {
        media = media.child(src.into_img_element(ObjectFit::Cover).size_full());
    }

    if item.is_weak {
        media = media.child(
            div()
                .absolute()
                .top(px(6.0))
                .right(px(6.0))
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(t.system_caution_bg)
                .child(caption("Weak match").text_color(t.system_caution)),
        );
    }

    v_flex()
        .id(("capture-tile", idx))
        .w(px(232.0))
        .h(px(180.0))
        .flex_shrink_0()
        .rounded(px(6.0))
        .bg(t.card_bg_default)
        .when(selected, |d| d.border_2().border_color(t.accent_fill_default))
        .when(!selected, |d| {
            d.border_1().border_color(t.card_stroke_default).p(px(1.0))
        })
        .overflow_hidden()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click)
        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
            on_context(ev, window, cx);
            cx.stop_propagation();
        })
        .child(media)
        .child(
            v_flex()
                .px(px(10.0))
                .pt(px(7.0))
                .pb(px(5.0))
                .gap(px(2.0))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .font_family(SharedString::new_static(FONT_TEXT))
                        .text_size(px(13.0))
                        .line_height(px(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_primary)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(item.display_title().to_string()),
                )
                .child(
                    caption(item.subtitle())
                        .w_full()
                        .min_w_0()
                        .text_color(t.text_secondary)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis(),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_png_encoder_produces_valid_png_header() {
        let bgra = render_fallback_bgra("f_000001", "chrome.exe", 64, 36);
        assert_eq!(bgra.len(), 64 * 36 * 4);
        let png = encode_bgra_as_png(&bgra, 64, 36);
        assert_eq!(&png[0..8], &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 64);
        assert_eq!(u32::from_be_bytes([png[20], png[21], png[22], png[23]]), 36);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }
}
