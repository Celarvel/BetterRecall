// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `DetailPane` port (`src/BetterRecall.UI/Views/DetailPane.xaml(.cs)`):
//! Full keyframe preview (or audio icon), OCR text lines / title, app · site metadata,
//! timestamp, error bar, Replay & Cloud Describe action buttons, Describe result bar,

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use br_contracts::mcp_prompt::RedactionLevel;

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{FluentButton, FluentInfoBar, FluentProgressRing, InfoBarSeverity};
use crate::fluent::icons::{MICROPHONE, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong};
use crate::i18n::{tr, trf};
use crate::views::text_pick::TextPage;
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
    text: SharedString,
    paragraphs: Vec<SharedString>,
    page: Option<std::rc::Rc<TextPage>>,
    pub fg_app: String,
    pub error_message: Option<String>,
    pub is_busy: bool,
    pub describe_busy: bool,
    pub describe_banner: Option<DescribeBanner>,
    describing: Vec<String>,
    described: Vec<DescribeBanner>,
}

impl DetailState {
    pub fn text(&self) -> &SharedString {
        &self.text
    }

    pub fn set_text(&mut self, text: String) {
        self.paragraphs = ocr_paragraphs(&text).iter().map(|p| breakable(p).into()).collect();
        self.text = text.into();
        self.page = None;
    }

    pub fn set_places(&mut self, places: &[u8]) {
        self.page = TextPage::new(&self.text, places).map(std::rc::Rc::new);
    }

    pub fn page(&self) -> Option<&std::rc::Rc<TextPage>> {
        self.page.as_ref().filter(|_| !self.is_busy)
    }

    pub fn shown_paragraphs(&self, item: &CaptureItem) -> &[SharedString] {
        if item.is_audio() || self.text.trim() == item.display_title().trim() {
            &[]
        } else {
            &self.paragraphs
        }
    }

    pub fn clear(&mut self) {
        self.item = None;
        self.set_text(String::new());
        self.fg_app.clear();
        self.error_message = None;
        self.is_busy = false;
        self.describe_busy = false;
        self.describe_banner = None;
        self.describing.clear();
        self.described.clear();
    }

    fn shows(&self, id: &str) -> bool {
        self.item.as_ref().is_some_and(|i| i.id == id)
    }

    pub fn start_describe(&mut self, id: &str) -> bool {
        if self.describing.iter().any(|d| d == id) {
            return false;
        }
        self.describing.push(id.to_string());
        if self.shows(id) {
            self.describe_busy = true;
        }
        true
    }

    pub fn end_describe(&mut self, id: &str, banner: Option<DescribeBanner>) -> bool {
        let Some(pos) = self.describing.iter().position(|d| d == id) else {
            return false;
        };
        self.describing.remove(pos);
        let shown = self.shows(id);
        if shown {
            self.describe_busy = false;
        }
        if let Some(b) = banner {
            if shown {
                self.describe_banner = Some(b.clone());
            }
            self.described.retain(|d| d.capture_id != id);
            self.described.push(b);
        }
        true
    }

    pub fn close_describe(&mut self) {
        if let Some(b) = self.describe_banner.take() {
            self.described.retain(|d| d.capture_id != b.capture_id);
        }
    }

    // PRIVACY: descriptions of removed captures go away with them, also those still on their way.
    pub fn forget_removed(&mut self, e: &br_contracts::RemovedEvent) {
        let shown = self.item.as_ref().map(|i| i.id.clone());
        let gone = |id: &String| {
            e.ids.contains(id)
                || (crate::agent::removed_beyond_ids(e) && shown.as_ref() != Some(id))
        };
        self.describing.retain(|d| !gone(d));
        self.described.retain(|d| !gone(&d.capture_id));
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
            let id = item.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
            self.describe_banner = self.described.iter().find(|d| d.capture_id == id).cloned();
            self.describe_busy = self.describing.iter().any(|d| d == id);
            self.fg_app.clear();
        }
        self.item = item;
        self.set_text(detail_text);
        self.error_message = error_message;
        self.is_busy = false;
    }
}

pub fn describe_question(provider: &str, model: &str, ai: &crate::mock::AiSettings) -> (&'static str, String) {
    let here = provider == br_contracts::AiDefaults::LOCAL && !br_contracts::AiDefaults::leaves_pc(ai);
    let name = crate::mock::provider_display_name(provider);
    if here {
        (
            tr("Describe this capture with Local AI?"),
            trf(
                "Send this screenshot to {0} ({1})? The AI server on this PC is a separate program and can forward it to the internet.",
                &[&name, &model],
            ),
        )
    } else {
        (
            tr("Describe this capture with cloud AI?"),
            trf("Send this screenshot to {0} ({1})? It will leave this PC.", &[&name, &model]),
        )
    }
}

pub fn redaction_note(redacted: bool, level: RedactionLevel) -> &'static str {
    match level {
        RedactionLevel::Off => tr("Redaction is off: the picture is sent as it is."),
        RedactionLevel::Part if redacted => tr("Only the kinds of private details that are turned on in Settings are hidden in this picture."),
        RedactionLevel::All if redacted => tr("Redaction was applied to this copy."),
        _ => tr("Not checked for private text: text recognition is off or not installed, so the image is sent exactly as shown."),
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

    let inner_w = (pane_width - 33.0).max(120.0);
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
        .bg(t.passive_fill(t.subtle_fill_secondary))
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

    let title_block = div()
        .w_full()
        .max_h(px(38.0))
        .overflow_hidden()
        .child(
            body_strong(breakable(item.display_title()))
                .line_height(px(19.0))
                .line_clamp(2)
                .text_ellipsis()
                .text_color(t.text_primary),
        );

    let app_text = if item.is_audio() {
        crate::mock::types::audio_source_text(&item.app, &state.fg_app)
    } else if item.has_site() {
        format!("{}  ·  {}", br_contracts::app_names::label(&item.app), item.site)
    } else {
        br_contracts::app_names::label(&item.app).to_string()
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
                        .available_width(inner_w)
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
            let formatted = banner.severity == InfoBarSeverity::Informational;
            let message = if formatted { String::new() } else { banner.message.clone() };
            d.child(
                v_flex()
                    .mt(px(6.0))
                    .w_full()
                    .min_w_0()
                    .gap(px(8.0))
                    .child(
                        FluentInfoBar::new("detail-describe-bar", banner.severity, banner.title, message)
                            .available_width(inner_w)
                            .closable(true)
                            .on_close(move |ev, window, cx| close_cb(ev, window, cx)),
                    )
                    .when(formatted, |d| {
                        d.child(crate::views::ai_text::ai_text("detail-describe-text", &banner.message, t).px(px(4.0)))
                    }),
            )
        });

    let show_transcript = item.is_audio() && !state.text.is_empty();
    let ocr_text = state.shown_paragraphs(item);
    let show_ocr_text = !ocr_text.is_empty();

    div()
        .id("detail-pane-scroll")
        .size_full()
        .scroll_y().page_line()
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
                                ocr_text.iter().map(|para| {
                                    body(para.clone())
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
                                body(state.text.clone()).text_color(t.text_primary),
                            ),
                    )
                }),
        )
        .into_any_element()
}

fn is_junk_char(c: char) -> bool {
    c.is_control()
        || matches!(c as u32,
            0xE000..=0xF8FF
            | 0xFFFD | 0xFFFC
            | 0x2500..=0x25FF
            | 0x200B..=0x200F
            | 0xFE00..=0xFE0F)
}

const LONG_WORD: usize = 24;
const BREAK_EVERY: usize = 12;

pub fn breakable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_inclusive(char::is_whitespace) {
        if word.chars().count() <= LONG_WORD {
            out.push_str(word);
            continue;
        }
        let mut since = 0;
        let mut chars = word.chars().peekable();
        while let Some(c) = chars.next() {
            out.push(c);
            since += 1;
            let between = c.is_ascii_graphic() && chars.peek().is_some_and(char::is_ascii_graphic);
            let separator = matches!(c, '\\' | '/' | '_' | '-' | '.' | '&' | '=' | '?');
            if between && (separator || since >= BREAK_EVERY) {
                out.push('\u{200B}');
                since = 0;
            }
        }
    }
    out
}

fn ocr_paragraphs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for raw in text.lines() {
        if raw.is_empty() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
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
        let _why = br_testwhy::why!("78601f7: detail pane showed raw OCR one token per line with icon glyphs; ocr_paragraphs must strip junk symbols and flow words into paragraphs (agents.md 5)");
        let raw = "1\nBetterRecall\n\u{25A1}\nX\nRecycle Bin\n\u{E700}\nTimeline\n<\n12/1/2026\nHome\u{0007}";
        assert_eq!(
            vec!["BetterRecall Recycle Bin Timeline 12/1/2026 Home".to_string()],
            ocr_paragraphs(raw)
        );
    }

    #[test]
    fn a_sentence_ends_a_paragraph() {
        let _why = br_testwhy::why!("78601f7: readable on-screen OCR formatting must break paragraphs at sentence-ending punctuation instead of merging all text (agents.md 5)");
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
        let _why = br_testwhy::why!("78601f7: OCR containing only UI icon/glyph noise must produce no paragraphs instead of showing garbage lines (agents.md 5)");
        assert!(ocr_paragraphs("\u{25A1}\n<\n>\nX").is_empty());
    }
}

#[cfg(test)]
mod describe_tests {
    use super::*;

    #[test]
    fn describe_with_a_model_on_this_pc_is_not_called_cloud_l2() {
        let _why = br_testwhy::why!("L2: Describe with a Local AI model said cloud AI and that the picture leaves this PC; it says so only for a cloud provider or a model that runs elsewhere");
        let mut ai = crate::mock::AiSettings { provider: "local".into(), model: "gemma3:4b".into(), ..Default::default() };
        let (title, text) = describe_question("local", "gemma3:4b", &ai);
        assert!(!title.contains("cloud") && !text.contains("will leave"), "{title} {text}");
        ai.local_cloud_model = ai.model.clone();
        assert!(describe_question("local", "gemma3:4b", &ai).1.contains("will leave this PC"));
        assert!(describe_question("claude", "", &ai).0.contains("cloud"));
    }
    use crate::mock::{AgentApi as _, MockAgent, MockOptions};

    fn items() -> Vec<CaptureItem> {
        let agent = MockAgent::new(MockOptions::default());
        let now = agent.now();
        let metas = agent.timeline(now - chrono::Duration::days(7), now, 2).unwrap();
        metas.iter().map(|m| CaptureItem::from_meta(m, now)).collect()
    }

    fn answer(id: &str) -> DescribeBanner {
        DescribeBanner {
            capture_id: id.to_string(),
            severity: InfoBarSeverity::Informational,
            title: String::new(),
            message: format!("about {id}"),
        }
    }

    fn removed(ids: &[&str], truncated: bool) -> br_contracts::RemovedEvent {
        br_contracts::RemovedEvent {
            event: "removed".into(),
            reason: "purge".into(),
            ids: ids.iter().map(|i| i.to_string()).collect(),
            from: None,
            to: None,
            truncated,
        }
    }

    #[test]
    fn description_waits_for_the_capture_it_belongs_to_s21_g9() {
        let _why = br_testwhy::why!("s21 G8 G9: moving to another capture lost a paid description and left the busy ring there, and a second click asked twice; DetailState keeps busy and answer per capture id");
        let it = items();
        let (a, b) = (it[0].id.clone(), it[1].id.clone());
        let mut d = DetailState::default();
        d.set_item(Some(it[0].clone()), String::new(), None);
        assert!(d.start_describe(&a));
        assert!(!d.start_describe(&a), "a second click must not ask again");
        assert!(d.describe_busy);
        d.set_item(Some(it[1].clone()), String::new(), None);
        assert!(!d.describe_busy, "the ring belongs to the first capture");
        assert!(d.end_describe(&a, Some(answer(&a))));
        assert!(d.describe_banner.is_none());
        d.set_item(Some(it[0].clone()), String::new(), None);
        assert_eq!(Some(&a), d.describe_banner.as_ref().map(|x| &x.capture_id));
        d.close_describe();
        d.set_item(Some(it[1].clone()), String::new(), None);
        d.set_item(Some(it[0].clone()), String::new(), None);
        assert!(d.describe_banner.is_none(), "a closed answer stays closed");
        assert!(!d.end_describe(&b, Some(answer(&b))), "nothing was asked for the second capture");
    }

    #[test]
    fn description_of_a_removed_capture_is_dropped_s21_g7() {
        let _why = br_testwhy::why!("s21 G7: the Describe question and answer outlived a purge of the capture; forget_removed drops them, also when the answer comes later, and removal_may_hold closes the question");
        let it = items();
        let (a, b) = (it[0].id.clone(), it[1].id.clone());
        let mut d = DetailState::default();
        d.set_item(Some(it[1].clone()), String::new(), None);
        assert!(d.start_describe(&a) && d.start_describe(&b));
        d.forget_removed(&removed(&[&a], false));
        assert!(!d.end_describe(&a, Some(answer(&a))));
        assert!(d.end_describe(&b, Some(answer(&b))));
        assert!(d.start_describe(&a));
        d.forget_removed(&removed(&[], true));
        assert!(!d.end_describe(&a, None));
        assert!(d.start_describe(&a));
        d.clear();
        assert!(!d.end_describe(&a, Some(answer(&a))), "nothing may come back after lock or hide");
        assert!(crate::agent::removal_may_hold(&removed(&[&a], false), &a));
        assert!(!crate::agent::removal_may_hold(&removed(&[&b], false), &a));
        assert!(crate::agent::removal_may_hold(&removed(&[], true), &a));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_question_claims_no_more_redaction_than_is_on() {
        let _why = br_testwhy::why!("M1 (0.8.0): with all redaction switches off Describe said 'Redaction was applied to this copy.'; it says that redaction is off, and with some switches off that only those kinds are hidden");
        assert!(redaction_note(true, RedactionLevel::Off).contains("sent as it is"));
        assert!(redaction_note(true, RedactionLevel::Part).contains("only the kinds"));
        assert!(redaction_note(false, RedactionLevel::Part).contains("not checked"));
    }

    #[test]
    fn describe_question_says_whether_private_text_was_checked_s21_g10() {
        let _why = br_testwhy::why!("s21 G10: Describe from Timeline and Ask did not say that the image was not checked for private text; all three questions show redaction_note");
        assert_eq!(tr("Redaction was applied to this copy."), redaction_note(true, RedactionLevel::All));
        assert!(redaction_note(false, RedactionLevel::All).starts_with(tr("Not checked for private text: text recognition is off or not installed, so the image is sent exactly as shown.")));
        for (name, src) in [
            ("timeline", include_str!("timeline.rs")),
            ("chat", include_str!("chat.rs")),
            ("launcher", include_str!("launcher.rs")),
        ] {
            assert!(src.contains("redaction_note(preview.redacted, preview.redaction)"), "{name} describe question has no redaction note");
        }
    }
}
