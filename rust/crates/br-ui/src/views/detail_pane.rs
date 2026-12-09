// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `DetailPane` port (`src/BetterRecall.UI/Views/DetailPane.xaml(.cs)`):
//! Full keyframe preview (or audio icon), OCR text lines / title, app · site metadata,
//! timestamp, error bar, Replay & Cloud Describe action buttons, Describe result bar,
//! and audio transcript scroll viewer.

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, FluentInfoBar, FluentProgressRing, InfoBarSeverity};
use crate::fluent::icons::{MICROPHONE, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong};
use crate::i18n::{tr, trf};
use crate::mock::{CaptureItem, format_duration};
use crate::views::templates::CaptureImageSource;

#[derive(Debug, Clone)]
pub struct DescribeBanner {
    pub capture_id: String,
    pub severity: InfoBarSeverity,
    pub title: String,
    pub message: String,
}

#[derive(Default)]
pub struct DetailState {
    pub item: Option<CaptureItem>,
    pub detail_text: String,
    pub fg_app: String,
    pub error_message: Option<String>,
    pub is_busy: bool,
    pub describe_busy: bool,
    pub describe_banner: Option<DescribeBanner>,
}

impl DetailState {
    pub fn clear(&mut self) {
        self.item = None;
        self.detail_text.clear();
        self.fg_app.clear();
        self.error_message = None;
        self.is_busy = false;
        self.describe_busy = false;
        self.describe_banner = None;
    }

    pub fn set_item(
        &mut self,
        item: Option<CaptureItem>,
        detail_text: String,
        error_message: Option<String>,
    ) {
        let same_id = self
            .item
            .as_ref()
            .zip(item.as_ref())
            .is_some_and(|(a, b)| a.id == b.id);
        if !same_id {
            self.describe_banner = None;
            self.fg_app.clear();
        }
        self.item = item;
        self.detail_text = detail_text;
        self.error_message = error_message;
        self.is_busy = false;
    }
}

pub type OpenReplayFn = Rc<dyn Fn(String, i32, &mut Window, &mut App)>;
pub type DescribeFn = Rc<dyn Fn(String, &mut Window, &mut App)>;
pub type CloseDescribeFn = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub struct DetailCallbacks {
    pub on_open_replay: OpenReplayFn,
    pub on_describe: DescribeFn,
    pub on_close_describe: CloseDescribeFn,
}

/// Render `DetailPane` (`DetailPane.xaml`).
/// `pane_width` is the outer width of the detail column (`380px` wide or `280px` narrow).
pub fn render_detail_pane(
    state: &DetailState,
    image: Option<CaptureImageSource>,
    ai_enabled: bool,
    pane_width: f32,
    t: &FluentTheme,
    callbacks: DetailCallbacks,
) -> AnyElement {
    let Some(item) = state.item.as_ref() else {
        return div()
            .id("detail-pane-empty")
            .size_full()
            .p(px(16.0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                body(tr("Select a result to see it here."))
                    .text_color(t.text_secondary)
                    .text_center(),
            )
            .into_any_element();
    };

    // Content width = pane_width - 1px left border - 32px horizontal padding (347px at 380px pane).
    let inner_w = (pane_width - 33.0).max(120.0);
    // 16:9 keyframe height matches UIA (347 × 195 at 380px pane), capped at MaxHeight="420".
    let image_h = (inner_w * 9.0 / 16.0).clamp(120.0, 420.0);

    let mut image_host = div()
        .relative()
        .w_full()
        .h(if item.is_audio() {
            px(120.0)
        } else {
            px(image_h)
        })
        .flex_shrink_0()
        .rounded(px(6.0))
        .bg(t.subtle_fill_secondary)
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center();

    if item.is_audio() {
        image_host = image_host.child(glyph_icon(MICROPHONE, 40.0).text_color(t.text_primary));
    } else if let Some(src) = image {
        image_host = image_host.child(
            src.into_img_element(ObjectFit::Contain)
                .w_full()
                .h(px(image_h)),
        );
    }

    if state.is_busy {
        image_host = image_host.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(FluentProgressRing::new("detail-busy-ring").size(28.0)),
        );
    }

    // S8-4: Title row always shows the capture title (max 2 lines, clipped cleanly) so long
    // on-screen OCR text never pushes the Replay / Describe buttons out of the pane.
    let title_block = div()
        .w_full()
        .max_h(px(38.0))
        .overflow_hidden()
        .child(
            body_strong(item.display_title().to_string())
                .line_height(px(19.0))
                .text_color(t.text_primary),
        );

    let app_text = if item.is_audio() {
        crate::mock::types::audio_source_text(&item.app, &state.fg_app)
    } else if item.has_site() {

        format!("{}  ·  {}", item.app, item.site)
    } else {
        item.app.clone()
    };

    let time_text = if item.is_audio()
        && let Some(d) = item.duration_s
    {
        format!("{} · {}", item.time_text(), format_duration(d * 1000))
    } else {
        item.time_text()
    };

    let show_replay = item.is_replay();
    let show_describe = ai_enabled && item.has_image();
    let show_actions = show_replay || show_describe;

    let replay_id = item.replay_id.clone().unwrap_or_default();
    let replay_offset = item.replay_offset_ms.unwrap_or(0);
    let capture_id = item.id.clone();

    let on_open_replay = callbacks.on_open_replay;
    let on_describe = callbacks.on_describe;
    let on_close_describe = callbacks.on_close_describe;

    let describe_banner = state
        .describe_banner
        .as_ref()
        .filter(|b| b.capture_id == item.id)
        .cloned();

    let meta = v_flex()
        .w_full()
        .gap(px(2.0))
        .child(title_block)
        .child(
            body(app_text)
                .line_height(px(19.0))
                .text_color(t.text_secondary),
        )
        .child(
            body(time_text)
                .line_height(px(19.0))
                .text_color(t.text_secondary),
        )
        .when_some(state.error_message.clone(), |d, err| {
            d.child(
                div().mt(px(4.0)).child(
                    FluentInfoBar::new("detail-error-bar", InfoBarSeverity::Warning, "", err)
                        .closable(false),
                ),
            )
        })
        .when(show_actions, |d| {
            d.child(
                h_flex()
                    .mt(px(6.0))
                    .gap(px(8.0))
                    .flex_wrap()
                    .items_center()
                    .when(show_replay, |row| {
                        let rid = replay_id.clone();
                        let cb = on_open_replay.clone();
                        row.child(
                            FluentButton::new("detail-replay-btn")
                                .label(trf(
                                    "Open replay at {0}",
                                    &[&format_duration(replay_offset)],
                                ))
                                .on_click(move |_, window, cx| cb(rid.clone(), replay_offset, window, cx)),
                        )
                    })
                    .when(show_describe, |row| {
                        let cid = capture_id.clone();
                        let cb = on_describe.clone();
                        row.child(
                            FluentButton::new("detail-describe-btn")
                                .label(tr("Describe"))
                                .disabled(state.describe_busy)
                                .on_click(move |_, window, cx| cb(cid.clone(), window, cx)),
                        )
                    })
                    .when(state.describe_busy, |row| {
                        row.child(FluentProgressRing::new("detail-describe-busy").size(20.0))
                    }),
            )
        })
        .when_some(describe_banner, |d, banner| {
            let close_cb = on_close_describe.clone();
            d.child(
                div().mt(px(6.0)).child(
                    FluentInfoBar::new(
                        "detail-describe-bar",
                        banner.severity,
                        banner.title,
                        banner.message,
                    )
                    .closable(true)
                    .on_close(move |ev, window, cx| close_cb(ev, window, cx)),
                ),
            )
        });

    let show_transcript = item.is_audio() && !state.detail_text.is_empty();
    let ocr_text = if item.is_audio() || state.detail_text.trim() == item.display_title().trim() {
        Vec::new()
    } else {
        ocr_paragraphs(&state.detail_text)
    };
    let show_ocr_text = !ocr_text.is_empty();

    div()
        .id("detail-pane-scroll")
        .size_full()
        .overflow_y_scroll()
        .child(
            v_flex()
                .w_full()
                .p(px(16.0))
                .gap(px(8.0))
                .child(image_host)
                .child(meta)
                .when(show_ocr_text, |d| {
                    d.child(
                        v_flex()
                            .w_full()
                            .mt(px(4.0))
                            .gap(px(4.0))
                            .child(body_strong(tr("On-screen text")).text_color(t.text_primary))
                            .child(v_flex().w_full().gap(px(8.0)).children(
                                ocr_text.into_iter().map(|para| {
                                    body(para)
                                        .w_full()
                                        .line_height(px(19.0))
                                        .text_color(t.text_primary)
                                }),
                            )),
                    )
                })
                .when(show_transcript, |d| {
                    d.child(
                        v_flex()
                            .w_full()
                            .gap(px(4.0))
                            .child(body_strong(tr("Transcript")).text_color(t.text_primary))
                            .child(
                                body(state.detail_text.clone()).text_color(t.text_primary),
                            ),
                    )
                }),
        )
        .into_any_element()
}

/// A character OCR read from an icon or a missing glyph rather than from text: controls,
/// private-use icon fonts, the replacement character, box drawing and geometric shapes (tofu).
fn is_junk_char(c: char) -> bool {
    c.is_control()
        || matches!(c as u32,
            0xE000..=0xF8FF        // private use (icon fonts)
            | 0xFFFD | 0xFFFC      // replacement / object
            | 0x2500..=0x25FF      // box drawing, block elements, geometric shapes
            | 0x200B..=0x200F      // zero-width and direction marks
            | 0xFE00..=0xFE0F) // variation selectors
}

/// OCR boxes (one per line from the agent) as readable paragraphs (sweep 12 V22, sweep 11 U25):
/// junk glyphs are dropped, boxes with fewer than two letters or digits (icons read as "X",
/// "<", "1") are skipped, and the rest flow together; a paragraph ends after a sentence.
pub fn ocr_paragraphs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for raw in text.lines() {
        let clean: String = raw.chars().filter(|c| !is_junk_char(*c)).collect();
        let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
        if clean.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
            continue;
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&clean);
        if clean.ends_with(['.', '!', '?', '\u{3002}']) {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod ocr_text_tests {
    use super::ocr_paragraphs;

    #[test]
    fn tokens_flow_into_paragraphs_without_junk() {
        let raw = "1\nBetterRecall\n\u{25A1}\nX\nRecycle Bin\n\u{E700}\nTimeline\n<\n12/1/2026\nHome\u{0007}";
        assert_eq!(
            vec!["BetterRecall Recycle Bin Timeline 12/1/2026 Home".to_string()],
            ocr_paragraphs(raw)
        );
    }

    #[test]
    fn a_sentence_ends_a_paragraph() {
        let raw = "Save the file.\nThen close\nthe window.\nDone";
        assert_eq!(
            vec![
                "Save the file.".to_string(),
                "Then close the window.".to_string(),
                "Done".to_string()
            ],
            ocr_paragraphs(raw)
        );
    }

    #[test]
    fn only_junk_gives_nothing() {
        assert!(ocr_paragraphs("\u{25A1}\n<\n>\nX").is_empty());
    }
}
