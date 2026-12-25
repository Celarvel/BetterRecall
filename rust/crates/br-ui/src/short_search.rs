// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! From which text on the searches in Settings and in the guide start, and the gray hint behind a text that is too short. The hint is
//! English only, because the limit is.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gpui::{
    AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TextAlign, TextRun, Window, canvas, div, point, px,
};
use gpui_component::input::{InputEvent, InputState};
use unicode_normalization::UnicodeNormalization as _;

use crate::fluent::tokens::FluentTheme;
use crate::views::settings_schema::{self, SearchHit};
use crate::wiki::{self, Found};

const MIN_LETTERS: usize = 3;
const HINT_AFTER: Duration = Duration::from_secs(5);
const HINTS: [&str; 5] = ["Any more ideas?", "Hmm...", "How about a bit more?", "And then?", "Go on..."];
const TEXT_SIZE: f32 = 14.0;
const TEXT_LEFT: f32 = 10.0;
const GAP: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    Nothing,
    WholeWords,
    Everything,
}

pub struct Typed {
    text: String,
    reach: Reach,
}

pub fn typed(value: &str) -> Typed {
    typed_in(value, crate::i18n::current() == "en")
}

fn typed_in(value: &str, english: bool) -> Typed {
    let text: String = value.trim().nfc().collect();
    let letters = text.chars().filter(|c| !c.is_whitespace()).count();
    let reach = if letters == 0 {
        Reach::Nothing
    } else if !english || !text.is_ascii() || letters >= MIN_LETTERS {
        Reach::Everything
    } else if text.chars().all(char::is_alphanumeric) {
        Reach::WholeWords
    } else {
        Reach::Nothing
    };
    Typed { text, reach }
}

impl Typed {
    pub fn settings(&self) -> Option<Vec<SearchHit>> {
        match self.reach {
            Reach::Nothing => None,
            Reach::WholeWords => Some(settings_schema::search_whole_word(&self.text)).filter(|hits| !hits.is_empty()),
            Reach::Everything => Some(settings_schema::search_settings(&self.text, crate::meaning::MAX_WORD_HITS)),
        }
    }

    pub fn guide(&self) -> Option<Found> {
        match self.reach {
            Reach::Nothing => None,
            Reach::WholeWords => Some(wiki::search_whole_word(&self.text)).filter(|found| !found.hits.is_empty()),
            Reach::Everything => Some(wiki::search(&self.text)),
        }
    }

    pub fn for_meaning(&self) -> &str {
        if self.reach == Reach::Everything { &self.text } else { "" }
    }
}

fn next_hint() -> &'static str {
    static LAST: AtomicUsize = AtomicUsize::new(usize::MAX);
    let chance = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_micros() as usize);
    let last = LAST.load(Ordering::Relaxed);
    let next = if last < HINTS.len() { (last + 1 + chance % (HINTS.len() - 1)) % HINTS.len() } else { chance % HINTS.len() };
    LAST.store(next, Ordering::Relaxed);
    HINTS[next]
}

struct Hint {
    behind: SharedString,
    line: &'static str,
}

pub struct ShortHint {
    input: Entity<InputState>,
    too_short: fn(&str) -> bool,
    hint: Option<Hint>,
    wait: Option<Task<()>>,
    _typing: Subscription,
}

impl ShortHint {
    pub fn new(input: &Entity<InputState>, too_short: fn(&str) -> bool, window: &mut Window, cx: &mut gpui::App) -> Entity<Self> {
        cx.new(|cx| Self {
            input: input.clone(),
            too_short,
            hint: None,
            wait: None,
            _typing: cx.subscribe_in(input, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change | InputEvent::Focus => this.start(window, cx),
                InputEvent::Blur => this.stop(cx),
                InputEvent::PressEnter { .. } => {}
            }),
        })
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.wait = None;
        if self.hint.take().is_some() {
            cx.notify();
        }
    }

    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop(cx);
        let behind = self.input.read(cx).value();
        if behind.trim().is_empty() || !(self.too_short)(&behind) {
            return;
        }
        self.wait = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(HINT_AFTER).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                let there = window.is_window_active() && this.input.focus_handle(cx).is_focused(window);
                if there && this.input.read(cx).value() == behind {
                    this.hint = Some(Hint { behind, line: next_hint() });
                    cx.notify();
                }
            });
        }));
    }

    pub fn render(&self, right: f32, window: &Window, cx: &gpui::App) -> Option<impl IntoElement + use<>> {
        let Hint { behind, line } = self.hint.as_ref()?;
        let input = self.input.read(cx);
        if input.value() != *behind || !input.focus_handle(cx).is_focused(window) {
            return None;
        }
        let color = FluentTheme::of(cx).text_secondary;
        let shape = move |text: SharedString, window: &Window| {
            let run = TextRun {
                len: text.len(),
                font: crate::i18n::ui_font(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
                letter_spacing: None,
            };
            window.text_system().shape_line(text, px(TEXT_SIZE), &[run])
        };
        let start = shape(behind.clone(), window).width + px(GAP);
        let hint = shape(SharedString::new_static(line), window);
        let paint = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                if start + hint.width <= bounds.size.width {
                    let _ = hint.paint(point(bounds.left() + start, bounds.top()), bounds.size.height, TextAlign::Left, None, window, cx);
                }
            },
        );
        Some(
            div()
                .absolute()
                .left(px(TEXT_LEFT))
                .right(px(right))
                .top_0()
                .h(px(30.0))
                .child(paint.size_full())
                .child(
                    div()
                        .id("short-search-hint")
                        .role(gpui::Role::Status)
                        .aria_live(gpui::accesskit::Live::Polite)
                        .aria_label(SharedString::from(format!("Type at least {MIN_LETTERS} characters")))
                        .absolute()
                        .size(px(0.0)),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_short_english_text_waits_d83() {
        let _why = br_testwhy::why!("D-81 to D-83: \"e\" opened a list of 200 settings, but whole short words must stay findable: \"AI\" in English, and one character in the languages that have such words");
        let hits = |text: &str| typed_in(text, true).settings();
        for text in ["", "e", " d ", "di", "a b", "?"] {
            assert!(hits(text).is_none(), "{text}");
            assert!(typed_in(text, true).guide().is_none() && typed_in(text, true).for_meaning().is_empty(), "{text}");
        }
        for text in ["AI", "pc"] {
            let word = text.to_lowercase();
            assert!(hits(text).is_some_and(|h| !h.is_empty() && h.len() < settings_schema::search_settings(&word, usize::MAX).len()), "{text}: whole words only");
            assert!(typed_in(text, true).guide().is_some_and(|f| !f.hits.is_empty() && f.loose.is_empty()), "{text}");
            assert!(typed_in(text, true).for_meaning().is_empty(), "{text}");
        }
        assert!(hits("dis").is_some_and(|h| !h.is_empty()));
        for text in ["ổ", "o\u{302}\u{309}", "锁"] {
            assert!(hits(text).is_some() && typed_in(text, true).guide().is_some(), "{text}: searched in English too");
        }
        let vi = include_str!("../locales/vi.json");
        let (zh, ja) = (include_str!("../locales/zh-CN.json"), include_str!("../locales/ja.json"));
        for (json, text) in [(vi, "ổ"), (vi, "o\u{302}\u{309}"), (vi, "mở"), (vi, "ẩn"), (vi, "ổ đĩa"), (vi, "e"), (zh, "锁"), (ja, "音")] {
            let typed = typed_in(text, false);
            assert_eq!(Reach::Everything, typed.reach, "{text}");
            let names = crate::i18n::parse_catalog(json).unwrap();
            let found = settings_schema::search_settings_in(&typed.text, usize::MAX, &|en| names.get(en).copied().unwrap_or(en));
            assert!(!found.is_empty(), "{text} finds nothing in its language");
        }
        assert_eq!(typed_in("ổ", false).text, typed_in("o\u{302}\u{309}", false).text);
    }
}
