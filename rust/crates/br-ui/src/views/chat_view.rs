// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `ChatView.xaml(.cs)` port — shared between `ChatPage` (Ask page) and
//! `LauncherWindow`'s Ask mode.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentInfoBar, InfoBarSeverity, render_fluent_text_box,
};
use crate::fluent::icons::{CHAT, HISTORY, SEND, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption};
use crate::mock::{
    AgentApi, AiUsage, ChatDetail, ChatMessage, ChatSource, app_name, format_int_commas,
    format_short_time,
};

pub type ChatOpenSettingsCb = Rc<dyn Fn(&mut Window, &mut App)>;
pub type ChatSourceCb = Rc<dyn Fn(ChatSource, &mut Window, &mut App)>;
pub type ChatTurnDoneCb = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct ChatView {
    agent: Arc<dyn AgentApi>,
    chat_id: Option<String>,
    title: String,
    messages: Vec<ChatMessage>,
    usage: Option<AiUsage>,
    local_endpoint: bool,
    ai_enabled: bool,
    warning: Option<String>,
    error: Option<(String, String)>,
    last_question: Option<String>,
    input: Entity<InputState>,
    on_open_settings: ChatOpenSettingsCb,
    on_source: Option<ChatSourceCb>,
    on_turn_done: Option<ChatTurnDoneCb>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl ChatView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        on_open_settings: ChatOpenSettingsCb,
        on_source: Option<ChatSourceCb>,
        on_turn_done: Option<ChatTurnDoneCb>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Ask about anything you saw or heard...")
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            match ev {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { secondary, .. } if !secondary => {
                    this.send_current(window, cx);
                }
                _ => {}
            }
        });

        let ai = agent.ai_status();
        let focus_handle = cx.focus_handle().tab_stop(true);
        Self {
            agent,
            chat_id: None,
            title: String::new(),
            messages: Vec::new(),
            usage: ai.usage,
            local_endpoint: ai.local,
            ai_enabled: ai.enabled,
            warning: None,
            error: None,
            last_question: None,
            input,
            on_open_settings,
            on_source,
            on_turn_done,
            focus_handle,
            _subscriptions: vec![sub],
        }
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |inp, cx| inp.focus(window, cx));
    }

    pub fn chat_id(&self) -> Option<&str> {
        self.chat_id.as_deref()
    }

    pub fn set_title(&mut self, title: String, cx: &mut Context<Self>) {
        self.title = title;
        cx.notify();
    }

    pub fn refresh_ai_status(&mut self, cx: &mut Context<Self>) {
        let ai = self.agent.ai_status();
        self.ai_enabled = ai.enabled;
        self.local_endpoint = ai.local;
        self.usage = ai.usage;
        cx.notify();
    }

    pub fn load_detail(&mut self, detail: ChatDetail, cx: &mut Context<Self>) {
        self.chat_id = Some(detail.chat.id);
        self.title = detail.chat.title;
        self.messages = detail.messages;
        self.warning = None;
        self.error = None;
        cx.notify();
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chat_id = None;
        self.title.clear();
        self.messages.clear();
        self.warning = None;
        self.error = None;
        self.last_question = None;
        self.input
            .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        self.refresh_ai_status(cx);
    }

    pub fn send_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_ai_status(cx);
        if !self.ai_enabled {
            return;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.last_question = Some(trimmed.to_string());
        self.error = None;
        self.input
            .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));

        match self.agent.chat_send(self.chat_id.as_deref(), trimmed) {
            Ok(detail) => {
                self.chat_id = Some(detail.chat.id);
                self.title = detail.chat.title;
                self.messages = detail.messages;
                let ai = self.agent.ai_status();
                self.usage = ai.usage;
                self.local_endpoint = ai.local;
                if let Some(cb) = &self.on_turn_done {
                    cb(window, cx);
                }
            }
            Err(err) => {
                self.error = Some(("Chat error".to_string(), err.message));
                self.input.update(cx, |inp, cx| {
                    if inp.value().is_empty() {
                        inp.set_value(trimmed.to_string(), window, cx);
                    }
                });
            }
        }
        cx.notify();
    }

    fn send_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        self.send_text(&text, window, cx);
    }
}

pub fn source_header(app: &str, site: &str) -> String {
    if !site.is_empty() {
        site.to_string()
    } else {
        app_name(app).to_string()
    }
}

pub fn format_usage(u: &AiUsage) -> String {
    let req = format_int_commas(i64::from(u.requests));
    let req_lim = if u.request_limit > 0 {
        format_int_commas(i64::from(u.request_limit))
    } else {
        "no limit".to_string()
    };
    let tok = format_int_commas(u.tokens);
    let tok_lim = if u.token_limit > 0 {
        format_int_commas(u.token_limit)
    } else {
        "no limit".to_string()
    };
    format!("Today: {req} of {req_lim} requests, {tok} of {tok_lim} tokens")
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        // Live check so toggling ai.enabled anywhere updates ChatView immediately (S8-5).
        let ai_status = self.agent.ai_status();
        let ai_on = ai_status.enabled;
        self.ai_enabled = ai_on;
        self.local_endpoint = ai_status.local;
        if let Some(u) = ai_status.usage {
            self.usage = Some(u);
        }

        let input_text = self.input.read(cx).value().to_string();
        let can_send = ai_on && !input_text.trim().is_empty();
        let usage_text = if ai_on {
            self.usage.as_ref().map(format_usage).unwrap_or_default()
        } else {
            String::new()
        };

        let mut top_bars: Vec<AnyElement> = Vec::new();
        if ai_on && self.local_endpoint {
            top_bars.push(
                FluentInfoBar::new(
                    "chat-local-bar",
                    InfoBarSeverity::Informational,
                    "",
                    "The AI endpoint is on this PC: questions and captures stay on this PC.",
                )
                .closable(false)
                .into_any_element(),
            );
        }
        if let Some(warn) = self.warning.clone() {
            top_bars.push(
                FluentInfoBar::new("chat-warn-bar", InfoBarSeverity::Warning, "", warn)
                    .closable(true)
                    .on_close(cx.listener(|this, _, _, cx| {
                        this.warning = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        if let Some((err_title, err_msg)) = self.error.clone() {
            let mut bar = FluentInfoBar::new(
                "chat-err-bar",
                InfoBarSeverity::Error,
                err_title,
                err_msg,
            )
            .closable(true)
            .on_close(cx.listener(|this, _, _, cx| {
                this.error = None;
                cx.notify();
            }));
            if let Some(q) = self.last_question.clone() {
                bar = bar.action(
                    "Try again",
                    cx.listener(move |this, _, window, cx| {
                        this.send_text(&q, window, cx);
                    }),
                );
            }
            top_bars.push(bar.into_any_element());
        }

        let middle: AnyElement = if !ai_on {
            let open_settings = self.on_open_settings.clone();
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .child(
                    v_flex()
                        .max_w(px(440.0))
                        .gap(px(12.0))
                        .items_center()
                        .child(glyph_icon(CHAT, 40.0).text_color(t.text_secondary))
                        .child(
                            body(
                                "Cloud chat is off. Turning it on ends BetterRecall's no-network guarantee.",
                            )
                            .text_color(t.text_primary)
                            .text_center(),
                        )
                        .child(
                            FluentButton::new("chat-open-ai-settings")
                                .accent()
                                .label("Open AI settings")
                                .on_click(move |_, window, cx| {
                                    open_settings(window, cx);
                                }),
                        ),
                )
                .into_any_element()
        } else if self.messages.is_empty() {
            div()
                .id("chat-scroll-empty")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .pt(px(61.0))
                        .items_center()
                        .child(
                            body("Ask anything about your past activity.")
                                .text_color(t.text_tertiary),
                        ),
                )
                .into_any_element()
        } else {
            let bubbles: Vec<AnyElement> = self
                .messages
                .iter()
                .enumerate()
                .map(|(idx, msg)| {
                    if msg.role == "user" {
                        h_flex()
                            .w_full()
                            .justify_end()
                            .py(px(4.0))
                            .child(
                                div()
                                    .max_w(px(620.0))
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .rounded_tl(px(12.0))
                                    .rounded_tr(px(12.0))
                                    .rounded_bl(px(12.0))
                                    .rounded_br(px(2.0))
                                    .bg(t.accent_fill_default)
                                    .child(
                                        body(msg.text.clone())
                                            .text_color(t.text_on_accent_primary),
                                    ),
                            )
                            .into_any_element()
                    } else {
                        let source_chips: Vec<AnyElement> = msg
                            .sources
                            .iter()
                            .enumerate()
                            .map(|(sidx, src)| {
                                let header = source_header(&src.app, &src.site);
                                let short_t = format_short_time(src.ts);
                                let on_src = self.on_source.clone();
                                let src_clone = src.clone();
                                let chip_content = h_flex()
                                    .gap(px(6.0))
                                    .items_center()
                                    .max_w(px(220.0))
                                    .overflow_hidden()
                                    .child(glyph_icon(HISTORY, 12.0).text_color(t.text_primary))
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(caption(header).text_color(t.text_primary))
                                            .child(
                                                caption(" · ")
                                                    .text_color(t.text_tertiary),
                                            )
                                            .child(
                                                caption(short_t).text_color(t.text_secondary),
                                            ),
                                    );
                                let mut btn = FluentButton::new((
                                    "chat-src",
                                    (idx as u64) * 64 + sidx as u64,
                                ))
                                .padding(px(4.0), px(8.0), px(4.0), px(8.0))
                                .content(chip_content);
                                if let Some(cb) = on_src {
                                    btn = btn.on_click(move |_, window, cx| {
                                        cb(src_clone.clone(), window, cx);
                                    });
                                }
                                btn.into_any_element()
                            })
                            .collect();

                        h_flex()
                            .w_full()
                            .justify_start()
                            .py(px(4.0))
                            .child(
                                v_flex()
                                    .max_w(px(720.0))
                                    .px(px(12.0))
                                    .py(px(10.0))
                                    .gap(px(6.0))
                                    .rounded_tl(px(12.0))
                                    .rounded_tr(px(12.0))
                                    .rounded_br(px(12.0))
                                    .rounded_bl(px(2.0))
                                    .bg(t.card_bg_default)
                                    .border_1()
                                    .border_color(t.card_stroke_default)
                                    .child(body(msg.text.clone()).text_color(t.text_primary))
                                    .when(!source_chips.is_empty(), |col| {
                                        col.child(
                                            h_flex()
                                                .flex_wrap()
                                                .gap(px(6.0))
                                                .children(source_chips),
                                        )
                                    }),
                            )
                            .into_any_element()
                    }
                })
                .collect();

            div()
                .id("chat-scroll-msgs")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .py(px(4.0))
                        .pr(px(8.0))
                        .gap(px(10.0))
                        .children(bubbles),
                )
                .into_any_element()
        };

        // Bottom input row: TextBox + Send button (36px tall) + Usage caption
        let input_row = h_flex()
            .w_full()
            .gap(px(8.0))
            .items_end()
            .child(
                div().flex_1().min_w_0().child(
                    render_fluent_text_box(
                        "chat-input-box",
                        &self.input,
                        !ai_on,
                        false,
                        None,
                        window,
                        cx,
                    )
                    .h(px(36.0)),
                ),
            )
            .child(
                FluentButton::new("chat-send-btn")
                    .accent()
                    .disabled(!can_send)
                    .size(px(38.0), px(36.0))
                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                    .content(glyph_icon(SEND, 14.0).text_color(if can_send {
                        t.text_on_accent_primary
                    } else {
                        t.text_on_accent_disabled
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.send_current(window, cx);
                    })),
            );

        v_flex()
            .id("chat-view-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .min_w_0()
            .min_h_0()
            .p(px(12.0))
            .gap(px(8.0))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.as_str() == "enter" && !ev.keystroke.modifiers.shift {
                    this.send_current(window, cx);
                }
            }))
            .when(!top_bars.is_empty(), |col| {
                col.child(v_flex().w_full().gap(px(4.0)).children(top_bars))
            })
            .child(middle)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(4.0))
                    .flex_shrink_0()
                    .child(input_row)
                    .when(!usage_text.is_empty(), |col| {
                        col.child(
                            caption(SharedString::from(usage_text))
                                .text_color(t.text_secondary)
                                .ml(px(4.0))
                                .mt(px(2.0)),
                        )
                    }),
            )
    }
}
