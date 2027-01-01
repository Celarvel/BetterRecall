// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Shared capture card / tile templates ported from `Views/Templates.xaml` (`CaptureTileTemplate`)
//! and `Views/LauncherWindow.xaml` (`ResultCardTemplate`), plus demo/fallback thumbnail resolution.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ObjectFit,
    ParentElement as _, RenderImage, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, StyledText, Window, div, img, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};
use image::{Frame, RgbaImage};
use smallvec::smallvec;

use crate::fluent::controls::FluentButton;
use crate::fluent::icons::{ACCEPT, MICROPHONE, MORE, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{FONT_TEXT, caption};
use crate::i18n::tr;
use crate::mock::{AgentApi, AgentErrorKind, CaptureItem, ResultGroupKind, demo_image_filename_for_title};

pub struct AtlasImage(Arc<RenderImage>);

pub type SharedImage = Arc<AtlasImage>;

static RETIRED_IMAGES: Mutex<Vec<Arc<RenderImage>>> = Mutex::new(Vec::new());

impl AtlasImage {
    pub fn new(image: Arc<RenderImage>) -> SharedImage {
        Arc::new(Self(image))
    }

    pub fn render_image(&self) -> Arc<RenderImage> {
        self.0.clone()
    }
}

impl std::fmt::Debug for AtlasImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("AtlasImage").field(&self.0.id).finish()
    }
}

impl Drop for AtlasImage {
    fn drop(&mut self) {
        retire_render_image(self.0.clone());
    }
}

pub fn retire_render_image(image: Arc<RenderImage>) {
    RETIRED_IMAGES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(image);
}

fn take_retired_images() -> Vec<Arc<RenderImage>> {
    std::mem::take(&mut *RETIRED_IMAGES.lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn flush_retired_images(mut window: Option<&mut Window>, cx: &mut App) {
    for image in take_retired_images() {
        cx.drop_image(image, window.as_deref_mut());
    }
}

pub fn flush_retired_images_later(cx: &mut App) {
    cx.defer(|cx| flush_retired_images(None, cx));
}

#[derive(Clone)]
pub enum CaptureImageSource {
    File(PathBuf),
    Fallback(SharedImage),
}

impl CaptureImageSource {
    pub fn into_img_element(self, fit: ObjectFit) -> gpui::Img {
        match self {
            Self::File(path) => img(path).object_fit(fit),
            Self::Fallback(image) => img(image.render_image()).object_fit(fit),
        }
    }
}

const LIVE_CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;

#[derive(Default)]
pub struct ThumbnailCache {
    fallbacks: HashMap<String, SharedImage>,
    live_entries: HashMap<String, (Option<SharedImage>, usize)>,
    live_order: VecDeque<String>,
    live_bytes: usize,
    live_pending: HashSet<String>,
    live_generation: u64,
    pinned: HashSet<String>,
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
        self.pinned.clear();
        self.live_generation = self.live_generation.wrapping_add(1);
    }

    pub fn set_pinned(&mut self, keys: HashSet<String>) {
        self.pinned = keys;
    }

    pub fn unpin_keyframes_outside(&mut self, keep: &HashSet<String>) {
        self.pinned.retain(|k| !k.starts_with("k:") || keep.contains(k));
    }

    pub fn thumb_key(id: &str) -> String {
        format!("t:{id}")
    }

    pub fn keyframe_key(id: &str) -> String {
        format!("k:{id}")
    }

    #[cfg(test)]
    fn live_bytes(&self) -> usize {
        self.live_bytes
    }

    pub fn keyframe_failed(&self, id: &str) -> bool {
        self.failed(Self::keyframe_key(id))
    }

    pub fn thumb_failed(&self, id: &str) -> bool {
        self.failed(Self::thumb_key(id))
    }

    fn failed(&self, key: String) -> bool {
        !self.live_pending.contains(&key)
            && matches!(self.live_entries.get(&key), Some((None, _)))
    }

    #[cfg(test)]
    fn has_live(&self, key: &str) -> bool {
        self.live_entries.contains_key(key)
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
        let tkey = format!("t:{id}");
        self.live_entries
            .get(&tkey)
            .and_then(|(img, _)| img.as_ref().map(|i| CaptureImageSource::Fallback(i.clone())))
    }

    pub fn pending_count(&self) -> usize {
        self.live_pending.len()
    }

    pub fn release_thumbs_outside(&mut self, keep: &HashSet<String>) -> bool {
        self.release_outside("t:", keep)
    }

    pub fn release_keyframes_outside(&mut self, keep: &HashSet<String>) -> bool {
        self.release_outside("k:", keep)
    }

    fn release_outside(&mut self, prefix: &str, keep: &HashSet<String>) -> bool {
        let drop: Vec<String> = self
            .live_entries
            .keys()
            .filter(|k| k.starts_with(prefix) && !keep.contains(*k) && !self.pinned.contains(*k))
            .cloned()
            .collect();
        if drop.is_empty() {
            return false;
        }
        for k in &drop {
            if let Some((_, cost)) = self.live_entries.remove(k) {
                self.live_bytes = self.live_bytes.saturating_sub(cost);
            }
        }
        let entries = &self.live_entries;
        self.live_order.retain(|k| entries.contains_key(k));
        true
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
        decoded: Option<(SharedImage, usize)>,
    ) {
        self.finish_live_fetch_bounded(key, generation, decoded, LIVE_CACHE_MAX_BYTES);
    }

    fn finish_live_fetch_bounded(
        &mut self,
        key: String,
        generation: u64,
        decoded: Option<(SharedImage, usize)>,
        max_bytes: usize,
    ) {
        if generation != self.live_generation {
            return;
        }
        if !self.live_pending.remove(&key) {
            return;
        }
        let (img, cost) = match decoded {
            Some((img, cost)) => (Some(img), cost),
            None => (None, 0),
        };
        if let Some((_, old_cost)) = self.live_entries.remove(&key) {
            self.live_bytes = self.live_bytes.saturating_sub(old_cost);
            self.live_order.retain(|k| k != &key);
        }
        while self.live_bytes + cost > max_bytes {
            let Some(pos) = self.live_order.iter().position(|k| !self.pinned.contains(k)) else {
                break;
            };
            if let Some(evict) = self.live_order.remove(pos)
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

pub fn decode_wire_image(bytes: &[u8]) -> Option<(SharedImage, usize)> {
    let mut rgba = image::load_from_memory(bytes).ok()?.into_rgba8();
    let raw: &mut [u8] = &mut rgba;
    for px in raw.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let byte_len = raw.len();
    let img = AtlasImage::new(Arc::new(RenderImage::new(smallvec![Frame::new(rgba)])));
    Some((img, byte_len))
}

pub fn wire_image_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    encode_png(&image::load_from_memory(bytes).ok()?.into_rgb8())
}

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

pub(crate) fn stable_hash(s: &str) -> u32 {
    let mut h: u32 = 2_166_136_261;
    for b in s.bytes() {
        h = (h ^ u32::from(b)).wrapping_mul(16_777_619);
    }
    h & 0x7FFF_FFFF
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (u8, u8, u8) {
    let i = ((h * 6.0) as i32) % 6;
    let f = h * 6.0 - (h * 6.0).floor();
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    let (r, g, b) = match i {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    ((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

fn render_fallback_bgra(id: &str, app: &str, w: u32, h: u32) -> Vec<u8> {
    let hash = stable_hash(app);
    let hue = f64::from(hash & 0xFFFF) / 65535.0;
    let (br, bg, bb) = hsv_to_rgb(hue, 0.35, 0.92);
    let (tr, tg, tb) = hsv_to_rgb(hue, 0.55, 0.55);
    let seed = stable_hash(id);
    let bar = (h / 12).max(4) as i32;
    let margin = (w / 24).max(3) as i32;
    let line_h = (h / 28).max(2) as i32;
    let w_i = w as i32;
    let h_i = h as i32;

    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h_i {
        for x in 0..w_i {
            let (r, g, b) = if y < bar {
                (tr, tg, tb)
            } else if x < margin || x > w_i - margin {
                (br, bg, bb)
            } else {
                let rel_y = y - bar - margin;
                let stride = line_h * 2;
                let row = rel_y / stride;
                if row < 0 || (rel_y % stride) >= line_h {
                    (250, 250, 250)
                } else {
                    let row_u = row as u64;
                    let mix = ((u64::from(seed) >> (row_u % 24)) ^ row_u.wrapping_mul(2_654_435_761)) & 0xFF;
                    let len = (f64::from(w_i) * (0.35 + 0.55 * (mix as f64) / 255.0)) as i32;
                    if x - margin < len {
                        (br / 2, bg / 2, bb / 2)
                    } else {
                        (250, 250, 250)
                    }
                }
            };
            let idx = ((y as u32 * w + x as u32) * 4) as usize;
            out[idx] = b;
            out[idx + 1] = g;
            out[idx + 2] = r;
            out[idx + 3] = 255;
        }
    }
    out
}

fn build_fallback_render_image(id: &str, app: &str, w: u32, h: u32) -> SharedImage {
    let bgra = render_fallback_bgra(id, app, w, h);
    let buf = RgbaImage::from_raw(w, h, bgra).expect("fallback BGRA buffer size");
    AtlasImage::new(Arc::new(RenderImage::new(smallvec![Frame::new(buf)])))
}

fn encode_bgra_as_png(bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    let rgb = image::RgbImage::from_fn(width, height, |x, y| {
        let i = (y as usize * width as usize + x as usize) * 4;
        image::Rgb([bgra[i + 2], bgra[i + 1], bgra[i]])
    });
    encode_png(&rgb).unwrap_or_default()
}

fn encode_png(rgb: &image::RgbImage) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let mut png = Vec::new();
    rgb.write_with_encoder(PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive))
        .ok()?;
    Some(png)
}

#[allow(clippy::too_many_arguments)]
pub fn render_result_card(
    flat_idx: usize,
    item: &CaptureItem,
    thumb: Option<CaptureImageSource>,
    selected: bool,
    image_search: bool,
    t: &FluentTheme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_more: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_context: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let passive_hover = t.passive_fill(t.control_fill_secondary);

    let (prefix, sep) = match item.group() {
        ResultGroupKind::Visual => {
            let text = if image_search { tr("Looks like {0}") } else { tr("Similar to {0}") };
            let (before, after) = text.split_once("{0}").unwrap_or((text, ""));
            (before, format!("{}{}", after, "  ·  "))
        }
        _ => (tr("Found "), "  ·  ".to_string()),
    };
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
                .accessible_name(tr("More options"))
                .subtle()
                .size(px(32.0), px(30.0))
                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                .content(glyph_icon(MORE, 14.0))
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
        .bg(t.passive_fill(t.subtle_fill_secondary))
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
                .child(caption(tr("Weak match")).text_color(t.system_caution)),
        );
    }

    thumb_box = thumb_box.child(badge_chip);

    v_flex()
        .id(("result-card", flat_idx))
        .role(gpui::Role::ListBoxOption)
        .aria_label(item.name_lines().replace('\n', ", "))
        .aria_selected(selected)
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
        .transitions(crate::motion::brushes)
        .hover(move |s| s.bg(passive_hover))
        .on_click(on_click)
        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
            on_context(ev, window, cx);
            cx.stop_propagation();
        })
        .child(header_row)
        .child(thumb_box)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_capture_tile(
    idx: usize,
    item: &CaptureItem,
    thumb: Option<CaptureImageSource>,
    selected: bool,
    one_day: bool,
    (tile_w, tile_h): (f32, f32),
    t: &FluentTheme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_context: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let passive_hover = t.passive_fill(t.control_fill_secondary);

    let mut media = div()
        .relative()
        .w_full()
        .flex_1()
        .min_h_0()
        .bg(t.passive_fill(t.subtle_fill_secondary))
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
                .child(caption(tr("Weak match")).text_color(t.system_caution)),
        );
    }

    if selected {
        media = media.child(
            div()
                .absolute()
                .top(px(4.0))
                .left(px(4.0))
                .size(px(22.0))
                .rounded(px(11.0))
                .flex()
                .items_center()
                .justify_center()
                .bg(t.accent_fill_default)
                .border_2()
                .border_color(t.solid_bg_base)
                .child(glyph_icon(ACCEPT, 11.0).text_color(t.text_on_accent_primary)),
        );
    }

    v_flex()
        .id(("capture-tile", idx))
        .role(gpui::Role::ListBoxOption)
        .aria_label(item.name_lines().replace('\n', ", "))
        .aria_selected(selected)
        .w(px(tile_w))
        .h(px(tile_h))
        .flex_shrink_0()
        .rounded(px(6.0))
        .bg(t.card_bg_default)
        .when(selected, |d| d.border_2().border_color(t.accent_fill_default))
        .when(!selected, |d| {
            d.border_1().border_color(t.card_stroke_default).p(px(1.0))
        })
        .overflow_hidden()
        .cursor_pointer()
        .transitions(crate::motion::brushes)
        .hover(move |s| s.bg(passive_hover))
        .on_click(on_click)
        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
            on_context(ev, window, cx);
            cx.stop_propagation();
        })
        .child(media)
        .child(
            v_flex()
                .flex_shrink_0()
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
                    caption(item.subtitle(one_day))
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

#[derive(Clone, Copy)]
pub enum LiveImage {
    Thumb,
    Keyframe,
}

const FETCH_RETRY_DELAYS_MS: [u64; 4] = [500, 1000, 2000, 4000];

fn fetch_retry_delay(kind: AgentErrorKind, tries: usize) -> Option<std::time::Duration> {
    if !matches!(kind, AgentErrorKind::Busy | AgentErrorKind::NotRunning) {
        return None;
    }
    FETCH_RETRY_DELAYS_MS.get(tries).map(|ms| std::time::Duration::from_millis(*ms))
}

pub fn spawn_live_image_fetch<V: 'static>(
    agent: &Arc<dyn AgentApi>,
    thumbs: &mut ThumbnailCache,
    kind: LiveImage,
    id: String,
    cx: &mut Context<V>,
    cache: fn(&mut V) -> &mut ThumbnailCache,
) {
    if !agent.is_live() {
        return;
    }
    let claimed = match kind {
        LiveImage::Thumb => thumbs.claim_thumb_fetch(&id),
        LiveImage::Keyframe => thumbs.claim_keyframe_fetch(&id),
    };
    if !claimed {
        return;
    }
    let generation = thumbs.live_generation();
    let agent = agent.clone();
    let key = match kind {
        LiveImage::Thumb => format!("t:{id}"),
        LiveImage::Keyframe => format!("k:{id}"),
    };
    cx.spawn(async move |weak, cx| {
        let mut tries = 0usize;
        let decoded = loop {
            let (agent, id) = (agent.clone(), id.clone());
            let res = cx
                .background_spawn(async move {
                    let bytes = match kind {
                        LiveImage::Thumb => agent.thumb(&id, 320),
                        LiveImage::Keyframe => agent.keyframe(&id),
                    };
                    bytes
                        .map(|b| b.and_then(|b| decode_wire_image(&b)))
                        .map_err(|e| e.kind)
                })
                .await;
            let delay = match res {
                Ok(decoded) => break decoded,
                Err(kind) => fetch_retry_delay(kind, tries),
            };
            let Some(delay) = delay else {
                break None;
            };
            tries += 1;
            cx.background_executor().timer(delay).await;
            if !weak
                .update(cx, |this, _| cache(this).live_generation() == generation)
                .unwrap_or(false)
            {
                return;
            }
        };
        let _ = weak.update(cx, |this, cx| {
            cache(this).finish_live_fetch(key, generation, decoded);
            flush_retired_images_later(cx);
            cx.notify();
        });
    })
    .detach();
}

#[derive(Default)]
pub struct TransferRate {
    last: Option<(u64, std::time::Instant)>,
}

impl TransferRate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sample(&mut self, now: std::time::Instant, done_bytes: u64, bps: &mut f64) {
        let Some((last_bytes, last_at)) = self.last.filter(|(b, _)| done_bytes >= *b) else {
            self.last = Some((done_bytes, now));
            *bps = 0.0;
            return;
        };
        let dt = now.duration_since(last_at).as_secs_f64();
        if dt >= 0.1 {
            let instant = (done_bytes - last_bytes) as f64 / dt;
            *bps = if *bps <= 0.0 {
                instant
            } else {
                *bps * 0.6 + instant * 0.4
            };
            self.last = Some((done_bytes, now));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bytes_of_an_earlier_download_are_no_speed_ui_1() {
        let _why = br_testwhy::why!("UI-1 (4bd6e7ab): the first poll of a download the agent started counted everything downloaded so far as one second (3000 MB/s); the first sample, and one with fewer bytes, only store the start");
        let t0 = std::time::Instant::now();
        let at = |s: u64| t0 + std::time::Duration::from_secs(s);
        let (mut rate, mut bps) = (TransferRate::new(), 5.0);
        rate.sample(at(1), 3_000_000_000, &mut bps);
        assert_eq!(0.0, bps);
        rate.sample(at(2), 3_001_000_000, &mut bps);
        assert_eq!(1_000_000.0, bps);
        rate.sample(at(3), 500_000, &mut bps);
        assert_eq!(0.0, bps, "a new download starts again");
        rate.sample(at(4), 2_500_000, &mut bps);
        assert_eq!(2_000_000.0, bps);
    }

    #[test]
    fn fallback_png_encoder_produces_valid_png_header() {
        let _why = br_testwhy::why!("documented: fallback thumbnail encoder must emit a valid PNG header, IHDR dimensions and IEND chunk");
        let bgra = render_fallback_bgra("f_000001", "chrome.exe", 64, 36);
        assert_eq!(bgra.len(), 64 * 36 * 4);
        let png = encode_bgra_as_png(&bgra, 64, 36);
        assert_eq!(&png[0..8], &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 64);
        assert_eq!(u32::from_be_bytes([png[20], png[21], png[22], png[23]]), 36);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn saved_png_is_compressed_and_keeps_every_pixel_d8() {
        let _why = br_testwhy::why!("D8: Save as and Copy image wrote the pixels uncompressed (10 MB for a 1440p screen); the png crate compresses them without a change");
        let rgb = image::RgbImage::from_fn(320, 200, |x, y| image::Rgb([(x / 8) as u8, (y / 8) as u8, 40]));
        let png = wire_image_to_png(&encode_png(&rgb).unwrap()).unwrap();
        assert_eq!(rgb, image::load_from_memory(&png).unwrap().into_rgb8());
        assert!(png.len() < 320 * 200 * 3 / 4, "{} bytes", png.len());
    }

    fn tiny_image() -> SharedImage {
        let buf = RgbaImage::from_raw(1, 1, vec![0, 0, 0, 255]).unwrap();
        AtlasImage::new(Arc::new(RenderImage::new(smallvec![Frame::new(buf)])))
    }

    fn fetch(cache: &mut ThumbnailCache, id: &str, cost: usize, max: usize) {
        assert!(cache.claim_thumb_fetch(id), "{id} should be fetchable");
        let g = cache.live_generation();
        cache.finish_live_fetch_bounded(
            ThumbnailCache::thumb_key(id),
            g,
            Some((tiny_image(), cost)),
            max,
        );
    }

    #[test]
    fn image_of_a_removed_capture_is_not_cached_when_it_arrives_late_s21_g5() {
        let _why = br_testwhy::why!("s21 G5: a thumbnail still loading while its capture was removed entered the cache afterwards; finish_live_fetch drops a result whose key is no longer pending");
        let mut cache = ThumbnailCache::default();
        assert!(cache.claim_thumb_fetch("x"));
        let g = cache.live_generation();
        cache.invalidate_capture("x");
        cache.finish_live_fetch(ThumbnailCache::thumb_key("x"), g, Some((tiny_image(), 1)));
        assert!(!cache.has_live(&ThumbnailCache::thumb_key("x")));
        assert_eq!(0, cache.live_bytes());
        fetch(&mut cache, "x", 1, 10);
        assert!(cache.has_live(&ThumbnailCache::thumb_key("x")));
    }

    #[test]
    fn pinned_entries_are_never_evicted_and_not_refetched() {
        let _why = br_testwhy::why!("A2 (8d46ade): Timeline refetched thumbnails forever past ~200 images; pinned visible tiles must never be evicted or refetched");
        let mut cache = ThumbnailCache::default();
        let shown: Vec<String> = (0..4).map(|i| format!("s{i}")).collect();
        cache.set_pinned(shown.iter().map(|id| ThumbnailCache::thumb_key(id)).collect());
        for id in &shown {
            fetch(&mut cache, id, 10, 40);
        }
        for i in 0..20 {
            fetch(&mut cache, &format!("o{i}"), 10, 40);
        }
        for id in &shown {
            assert!(cache.has_live(&ThumbnailCache::thumb_key(id)));
            assert!(!cache.claim_thumb_fetch(id), "shown tile {id} must not be fetched again");
        }
        assert!(cache.live_bytes() <= 50);
    }

    #[test]
    fn pinned_set_over_bound_grows_instead_of_evicting() {
        let _why = br_testwhy::why!("A2 (8d46ade): cache byte bound evicted visible tiles when pinned set exceeded cap; cache must grow while pinned and trim after unpinning");
        let mut cache = ThumbnailCache::default();
        let shown: Vec<String> = (0..6).map(|i| format!("s{i}")).collect();
        cache.set_pinned(shown.iter().map(|id| ThumbnailCache::thumb_key(id)).collect());
        for id in &shown {
            fetch(&mut cache, id, 10, 30);
        }
        assert_eq!(cache.live_bytes(), 60);
        for id in &shown {
            assert!(!cache.claim_thumb_fetch(id));
        }
        cache.set_pinned(HashSet::new());
        fetch(&mut cache, "late", 10, 30);
        assert!(cache.live_bytes() <= 30);
    }

    #[test]
    fn evicted_and_cleared_images_are_retired_for_atlas_release() {
        let _why = br_testwhy::why!("A1 (8d46ade): decrypted images leaked forever in the GPUI GPU atlas; evicted and cleared AtlasImages must retire for atlas release");
        let _ = take_retired_images();
        let mut cache = ThumbnailCache::default();
        fetch(&mut cache, "a", 10, 10);
        fetch(&mut cache, "b", 10, 10);
        let shown = cache.resolve_thumb_nonblocking(true, None, "b", "", "");
        cache.clear_live();
        let retired_before = take_retired_images().len();
        assert!(retired_before >= 1);
        drop(shown);
        assert!(!take_retired_images().is_empty());
    }

    #[test]
    fn release_thumbs_outside_keeps_kept_and_pinned_tiles() {
        let _why = br_testwhy::why!("89b7b9c: unwindowed Timeline held all day thumbnails in GPU memory; release_thumbs_outside must drop unpinned out-of-window thumbs while leaving keyframes");
        let mut cache = ThumbnailCache::default();
        for id in ["a", "b", "c"] {
            fetch(&mut cache, id, 100, 1 << 30);
        }
        let generation = cache.live_generation();
        assert!(cache.claim_keyframe_fetch("a"));
        cache.finish_live_fetch_bounded(
            ThumbnailCache::keyframe_key("a"),
            generation,
            Some((tiny_image(), 100)),
            1 << 30,
        );
        cache.set_pinned(HashSet::from([ThumbnailCache::thumb_key("b")]));
        let keep = HashSet::from([ThumbnailCache::thumb_key("a")]);
        assert!(cache.release_thumbs_outside(&keep));
        assert!(cache.has_live("t:a"));
        assert!(cache.has_live("t:b"));
        assert!(!cache.has_live("t:c"));
        assert!(cache.has_live("k:a"));
        assert_eq!(cache.live_bytes(), 300);
        assert!(!cache.release_thumbs_outside(&keep));
    }

    fn fetch_keyframe(cache: &mut ThumbnailCache, id: &str, cost: usize) {
        assert!(cache.claim_keyframe_fetch(id), "{id} should be fetchable");
        let g = cache.live_generation();
        cache.finish_live_fetch_bounded(
            ThumbnailCache::keyframe_key(id),
            g,
            Some((tiny_image(), cost)),
            1 << 30,
        );
    }

    #[test]
    fn release_keyframes_outside_keeps_pinned_and_listed() {
        let _why = br_testwhy::why!("documented: capture viewer keyframe release drops off-window keyframes while retaining pinned and active entries (agents.md 3.12)");
        let mut cache = ThumbnailCache::default();
        for id in ["a", "b", "c", "d"] {
            fetch_keyframe(&mut cache, id, 100);
        }
        cache.set_pinned(HashSet::from([ThumbnailCache::keyframe_key("b")]));
        let keep = HashSet::from([
            ThumbnailCache::keyframe_key("a"),
            ThumbnailCache::keyframe_key("c"),
        ]);
        assert!(cache.release_keyframes_outside(&keep));
        assert!(cache.has_live("k:a") && cache.has_live("k:b") && cache.has_live("k:c"));
        assert!(!cache.has_live("k:d"));
        assert_eq!(cache.live_bytes(), 300);
        assert!(!cache.release_keyframes_outside(&keep));
    }

    #[test]
    fn unpinning_before_release_drops_the_previous_viewer_keyframe() {
        let _why = br_testwhy::why!("01faf27: capture viewer leaked previous keyframe pins in GPU memory; unpin_keyframes_outside before release must drop old keyframes while keeping thumbs");
        let mut cache = ThumbnailCache::default();
        for id in ["a", "b"] {
            fetch_keyframe(&mut cache, id, 100);
        }
        cache.set_pinned(HashSet::from([
            ThumbnailCache::keyframe_key("a"),
            ThumbnailCache::keyframe_key("b"),
            ThumbnailCache::thumb_key("a"),
        ]));
        let keep = HashSet::from([ThumbnailCache::keyframe_key("a")]);
        cache.unpin_keyframes_outside(&keep);
        assert!(cache.release_keyframes_outside(&keep));
        assert!(cache.has_live("k:a") && !cache.has_live("k:b"));
        assert!(cache.pinned.contains("t:a"));
    }

    #[test]
    fn release_keyframes_outside_leaves_thumbs() {
        let _why = br_testwhy::why!("documented: release_keyframes_outside must evict only keyframe entries and leave cached thumbnails intact (agents.md 3.12)");
        let mut cache = ThumbnailCache::default();
        fetch(&mut cache, "a", 10, 1 << 30);
        fetch_keyframe(&mut cache, "a", 100);
        assert!(cache.release_keyframes_outside(&HashSet::new()));
        assert!(cache.has_live("t:a"));
        assert!(!cache.has_live("k:a"));
        assert_eq!(cache.live_bytes(), 10);
    }

    #[test]
    fn only_a_busy_or_missing_agent_is_asked_again_for_a_picture() {
        let _why = br_testwhy::why!("H15: one busy reply left a picture unavailable and failed tiles blocked the fetch slots; fetch_retry_delay retries only busy and connection errors, thumb_failed lets the grid skip the rest");
        assert!(fetch_retry_delay(AgentErrorKind::Busy, 0).is_some());
        assert!(fetch_retry_delay(AgentErrorKind::NotRunning, 3).is_some());
        assert!(fetch_retry_delay(AgentErrorKind::Busy, 4).is_none());
        assert!(fetch_retry_delay(AgentErrorKind::Server, 0).is_none());
        assert!(fetch_retry_delay(AgentErrorKind::Locked, 0).is_none());
        let mut cache = ThumbnailCache::default();
        assert!(cache.claim_thumb_fetch("a"));
        assert!(!cache.thumb_failed("a"));
        let g = cache.live_generation();
        cache.finish_live_fetch_bounded(ThumbnailCache::thumb_key("a"), g, None, 1 << 30);
        assert!(cache.thumb_failed("a"));
    }

    #[test]
    fn failed_keyframe_is_reported_once_fetch_ends() {
        let _why = br_testwhy::why!("S19-B-05: viewer spun forever when the keyframe fetch failed and was cached as None; keyframe_failed lets the viewer show Image unavailable instead");
        let mut cache = ThumbnailCache::default();
        assert!(!cache.keyframe_failed("a"));
        assert!(cache.claim_keyframe_fetch("a"));
        assert!(!cache.keyframe_failed("a"), "still pending is not failed");
        let g = cache.live_generation();
        cache.finish_live_fetch_bounded(ThumbnailCache::keyframe_key("a"), g, None, 1 << 30);
        assert!(cache.keyframe_failed("a"));
        fetch_keyframe(&mut cache, "b", 10);
        assert!(!cache.keyframe_failed("b"));
    }

}
