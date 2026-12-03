// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `ChatView.xaml(.cs)` port — shared between `ChatPage` (Ask page) and
//! `LauncherWindow`'s Ask mode.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentCheckBox, FluentInfoBar, InfoBarSeverity, render_fluent_text_box,
};
use crate::fluent::icons::{CHAT, HISTORY, SEND, STOP, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption};
use br_contracts::ChatEvent;
use br_core::CancelSource;

use crate::mock::{
    AgentApi, AgentErrorKind, AiUsage, ChatDetail, ChatSource, app_name, format_date_time_g,
    format_int_commas, format_short_time, provider_display_name,
};
use crate::views::chat_model::{ChatModel, status_text};
use crate::i18n::{tr, trf};
use crate::views::templates::decode_wire_image;

pub type ChatOpenSettingsCb = Rc<dyn Fn(&mut Window, &mut App)>;
pub type ChatSourceCb = Rc<dyn Fn(ChatSource, &mut Window, &mut App)>;
pub type ChatTurnDoneCb = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct ChatView {
    agent: Arc<dyn AgentApi>,
    m: ChatModel,
    local_endpoint: bool,
    ai_enabled: bool,
    input: Entity<InputState>,
    on_open_settings: ChatOpenSettingsCb,
    on_source: Option<ChatSourceCb>,
    on_turn_done: Option<ChatTurnDoneCb>,
    /// Cancels the running stream (Stop, launcher hidden, page left).
    stream_cancel: Option<CancelSource>,
    focus_handle: FocusHandle,
    /// Language the input placeholder was set in; it is set again when it changes.
    last_lang: &'static str,
    _subscriptions: Vec<Subscription>,
}

/// Which chat request a stream runs (`ChatView.RunAsync` lines).
enum StreamRequest {
    Send { chat_id: Option<String>, text: String },
    Approve { token: String, remove: Vec<String> },
    Deny { token: String },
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
            InputState::new(window, cx).placeholder(tr("Ask about anything you saw or heard..."))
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
        let mut m = ChatModel::default();
        m.usage = ai.usage;
        Self {
            agent,
            m,
            local_endpoint: ai.local,
            ai_enabled: ai.enabled,
            input,
            on_open_settings,
            on_source,
            on_turn_done,
            stream_cancel: None,
            focus_handle,
            last_lang: crate::i18n::current(),
            _subscriptions: vec![sub],
        }
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |inp, cx| inp.focus(window, cx));
    }

    /// Puts `text` in the Ask box (sweep 11 U26: the search query moves here instead of
    /// staying in the search box above).
    pub fn prefill_input(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_string();
        self.input
            .update(cx, |inp, cx| inp.set_value(text, window, cx));
        cx.notify();
    }

    pub fn chat_id(&self) -> Option<&str> {
        self.m.chat_id.as_deref()
    }

    pub fn set_title(&mut self, title: String, cx: &mut Context<Self>) {
        self.m.title = title;
        cx.notify();
    }

    pub fn refresh_ai_status(&mut self, cx: &mut Context<Self>) {
        let ai = self.agent.ai_status();
        self.ai_enabled = ai.enabled;
        self.local_endpoint = ai.local;
        if ai.usage.is_some() {
            self.m.usage = ai.usage;
        }
        cx.notify();
    }

    /// Ticket for opening a saved chat; see `ChatModel::begin_open`.
    pub fn begin_open(&mut self) -> u64 {
        self.m.begin_open()
    }

    pub fn load_detail_if_current(&mut self, ticket: u64, detail: ChatDetail, cx: &mut Context<Self>) -> bool {
        self.stop();
        let loaded = self.m.load_if_current(ticket, detail);
        cx.notify();
        loaded
    }

    pub fn load_detail(&mut self, detail: ChatDetail, cx: &mut Context<Self>) {
        self.stop();
        self.m.load(detail);
        cx.notify();
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop();
        self.m.reset();
        self.input
            .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        self.refresh_ai_status(cx);
    }

    /// Stops showing the running answer (Stop button, launcher hidden, Ask turned off).
    pub fn stop(&mut self) {
        if let Some(c) = self.stream_cancel.take() {
            c.cancel();
        }
    }

    /// A `removed` stream event; true when the shown chat changed (WinUI `ChatViewModel.ApplyRemoved`).
    pub fn apply_removed(&mut self, e: &br_contracts::RemovedEvent, cx: &mut Context<Self>) -> bool {
        let changed = self.m.apply_removed(e);
        if changed {
            self.stop();
            cx.notify();
        }
        changed
    }

    pub fn send_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_ai_status(cx);
        if !self.ai_enabled {
            return;
        }
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() || !self.m.can_send() {
            return;
        }
        self.input
            .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));

        if !self.agent.is_live() {
            // Mock: one synchronous reply, so screenshots stay deterministic.
            self.m.last_question = Some(trimmed.clone());
            self.m.clear_error();
            match self.agent.chat_send(self.m.chat_id.as_deref(), &trimmed) {
                Ok(detail) => {
                    self.m.load(detail);
                    let ai = self.agent.ai_status();
                    self.m.usage = ai.usage;
                    self.local_endpoint = ai.local;
                    self.turn_done(window, cx);
                }
                Err(err) => {
                    self.m.error_text = Some(err.message);
                    self.m.error_code = Some("generic".to_string());
                    self.input.update(cx, |inp, cx| {
                        if inp.value().is_empty() {
                            inp.set_value(trimmed.clone(), window, cx);
                        }
                    });
                }
            }
            cx.notify();
            return;
        }

        self.m.begin_send(&trimmed);
        let chat_id = self.m.chat_id.clone();
        self.run_stream(StreamRequest::Send { chat_id, text: trimmed }, window, cx);
    }

    fn allow_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(token) = self.m.approval_token.clone().filter(|t| !t.is_empty()) else {
            return;
        };
        let remove = self.m.removed_ids();
        self.m.clear_approval();
        self.m.busy = true;
        self.run_stream(StreamRequest::Approve { token, remove }, window, cx);
    }

    fn dont_share(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(token) = self.m.approval_token.clone().filter(|t| !t.is_empty()) else {
            return;
        };
        self.m.clear_approval();
        self.m.busy = true;
        self.run_stream(StreamRequest::Deny { token }, window, cx);
    }

    /// Streams one chat request on its own connection (`ChatView.RunAsync`). Stop cancels it; the agent then
    /// finishes or drops the turn on its side.
    fn run_stream(&mut self, req: StreamRequest, window: &mut Window, cx: &mut Context<Self>) {
        self.stop();
        let source = CancelSource::new();
        let ct = source.token();
        self.stream_cancel = Some(source);
        let generation = self.m.generation;
        let agent = self.agent.clone();
        let (tx, rx) = async_channel::unbounded::<ChatEvent>();
        let ct_bg = ct.clone();
        let work = cx.background_spawn(async move {
            let on_event = move |e: ChatEvent| {
                let _ = tx.send_blocking(e);
            };
            match req {
                StreamRequest::Send { chat_id, text } => {
                    agent.chat_send_stream(chat_id.as_deref(), &text, &on_event, &ct_bg)
                }
                StreamRequest::Approve { token, remove } => {
                    agent.chat_approve_stream(&token, &remove, &on_event, &ct_bg)
                }
                StreamRequest::Deny { token } => agent.chat_deny_stream(&token, &on_event, &ct_bg),
            }
        });
        cx.notify();
        cx.spawn_in(window, async move |weak, cx| {
            let mut saw_error = false;
            while let Ok(e) = rx.recv().await {
                saw_error |= e.event_type == "error";
                let alive = weak.update_in(cx, |this, window, cx| {
                    this.on_event(generation, &e, window, cx);
                });
                if alive.is_err() {
                    return;
                }
            }
            let res = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if generation != this.m.generation {
                    cx.notify();
                    return;
                }
                if ct.is_cancelled() {
                    this.m.stopped();
                } else if let Err(err) = res {
                    // The stream's own error event already explains a failed turn.
                    if !saw_error {
                        let code = match err.kind {
                            AgentErrorKind::Locked => "locked",
                            AgentErrorKind::NotRunning => "offline",
                            _ => "generic",
                        };
                        let e: ChatEvent = serde_json::from_value(serde_json::json!({
                            "type": "error",
                            "code": code,
                            "text": err.message,
                        }))
                        .expect("chat error event");
                        this.on_event(generation, &e, window, cx);
                    }
                } else {
                    this.refresh_ai_status(cx);
                }
                this.stream_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn on_event(&mut self, generation: u64, e: &ChatEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.m.handle_at(generation, e) {
            return;
        }
        if e.event_type == "error"
            && let Some(q) = self.m.last_question.clone()
        {
            self.input.update(cx, |inp, cx| {
                if inp.value().is_empty() {
                    inp.set_value(q, window, cx);
                }
            });
        }
        if e.event_type == "approval" {
            self.decode_approval_thumbs(cx);
        }
        cx.notify();
        if matches!(e.event_type.as_str(), "done" | "approval") {
            self.turn_done(window, cx);
        }
    }

    /// Runs `on_turn_done` once this view's update has ended: the Ask page's callback reads this
    /// view (`chat_id`), which panics while it is still being updated (sweep 13 GIF run: Ask
    /// aborted on send).
    fn turn_done(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cb) = self.on_turn_done.clone() {
            window.defer(cx, move |window, cx| cb(window, cx));
        }
    }

    fn decode_approval_thumbs(&mut self, cx: &mut Context<Self>) {
        let generation = self.m.generation;
        for (i, row) in self.m.approval.iter().enumerate() {
            let Some(bytes) = row.item.image.clone().filter(|b| !b.is_empty()) else {
                continue;
            };
            let id = row.item.id.clone();
            cx.spawn(async move |weak, cx| {
                let decoded = cx.background_spawn(async move { decode_wire_image(&bytes) }).await;
                let _ = weak.update(cx, |this, cx| {
                    if this.m.generation == generation
                        && let Some(r) = this.m.approval.get_mut(i)
                        && r.item.id == id
                    {
                        r.thumb = decoded.map(|(img, _)| img);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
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
        tr("no limit").to_string()
    };
    let tok = format_int_commas(u.tokens);
    let tok_lim = if u.token_limit > 0 {
        format_int_commas(u.token_limit)
    } else {
        tr("no limit").to_string()
    };
    trf("Today: {0} of {1} requests, {2} of {3} tokens", &[&req, &req_lim, &tok, &tok_lim])
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = crate::i18n::current();
        if self.last_lang != lang {
            self.last_lang = lang;
            self.input.update(cx, |inp, cx| {
                inp.set_placeholder(tr("Ask about anything you saw or heard..."), window, cx)
            });
        }
        let t = FluentTheme::of(cx);
        // Live check so toggling ai.enabled anywhere updates ChatView immediately (S8-5).
        let ai_status = self.agent.ai_status();
        let ai_on = ai_status.enabled;
        self.ai_enabled = ai_on;
        self.local_endpoint = ai_status.local;
        if let Some(u) = ai_status.usage {
            self.m.usage = Some(u);
        }

        let input_text = self.input.read(cx).value().to_string();
        let can_send = ai_on && self.m.can_send() && !input_text.trim().is_empty();
        let busy = self.m.busy;
        let usage_text = if ai_on {
            self.m.usage.as_ref().map(format_usage).unwrap_or_default()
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
                    tr("The AI endpoint is on this PC: questions and captures stay on this PC."),
                )
                .closable(false)
                .into_any_element(),
            );
        }
        if let Some(warn) = self.m.warning.clone().filter(|w| !w.is_empty()) {
            top_bars.push(
                FluentInfoBar::new("chat-warn-bar", InfoBarSeverity::Warning, "", warn)
                    .closable(true)
                    .on_close(cx.listener(|this, _, _, cx| {
                        this.m.warning = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        if let Some((err_title, err_msg)) = self.m.error_display() {
            let mut bar = FluentInfoBar::new(
                "chat-err-bar",
                InfoBarSeverity::Error,
                err_title,
                err_msg,
            )
            .closable(true)
            .on_close(cx.listener(|this, _, _, cx| {
                this.m.clear_error();
                cx.notify();
            }));
            if let Some(q) = self.m.last_question.clone() {
                bar = bar.action(
                    tr("Try again"),
                    cx.listener(move |this, _, window, cx| {
                        this.input
                            .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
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
                                tr("Cloud chat is off. Turning it on ends BetterRecall's no-network guarantee."),
                            )
                            .text_color(t.text_primary)
                            .text_center(),
                        )
                        .child(
                            FluentButton::new("chat-open-ai-settings")
                                .accent()
                                .label(tr("Open AI settings"))
                                .on_click(move |_, window, cx| {
                                    open_settings(window, cx);
                                }),
                        ),
                )
                .into_any_element()
        } else if self.m.messages.is_empty() {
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
                            body(tr("Ask anything about your past activity."))
                                .text_color(t.text_tertiary),
                        ),
                )
                .into_any_element()
        } else {
            let last_idx = self.m.messages.len().saturating_sub(1);
            let status_line = status_text(&self.m.status);
            let bubbles: Vec<AnyElement> = self
                .m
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
                                    .when(idx == last_idx && !status_line.is_empty(), |col| {
                                        col.child(
                                            body(status_line.clone())
                                                .italic()
                                                .text_color(t.text_secondary),
                                        )
                                    })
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
                .accessible_name(tr("Send"))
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
            )
            .when(busy, |row| {
                row.child(
                    FluentButton::new("chat-stop-btn")
                .accessible_name(tr("Stop"))
                        .size(px(38.0), px(36.0))
                        .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                        .content(glyph_icon(STOP, 14.0).text_color(t.text_primary))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.stop();
                            cx.notify();
                        })),
                )
            });

        let approval_panel = self.render_approval(&t, cx);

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
            .when_some(approval_panel, |col, panel| col.child(panel))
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

impl ChatView {
    /// Approval card (`ChatView.xaml` ApprovalPanel): the captures the agent wants to send, each with a check box.
    fn render_approval(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.m.has_approval() {
            return None;
        }
        let provider = self.agent.settings().ai.provider.clone();
        let provider_name = provider_display_name(&provider).to_string();
        let view = cx.entity().downgrade();
        let mut body_text =
            tr("Only what is listed below is sent, for this chat only. Untick anything you do not want to share.")
                .to_string();
        if let Some(n) = self.m.approval_notice.as_deref().filter(|n| !n.is_empty()) {
            body_text.push_str("\n\n");
            body_text.push_str(n);
        }
        let rows: Vec<AnyElement> = self
            .m
            .approval
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let header = source_header(&r.item.app, &r.item.site);
                let when = format_date_time_g(r.item.ts);
                h_flex()
                    .w_full()
                    .px(px(6.0))
                    .py(px(4.0))
                    .my(px(2.0))
                    .gap(px(10.0))
                    .items_center()
                    .rounded(px(6.0))
                    .bg(t.subtle_fill_secondary)
                    .child({
                        let view = view.clone();
                        FluentCheckBox::new(("chat-approval-check", i), r.include).on_toggle(
                            move |on, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    if let Some(row) = this.m.approval.get_mut(i) {
                                        row.include = on;
                                    }
                                    cx.notify();
                                });
                            },
                        )
                    })
                    .when_some(r.thumb.clone(), |row, img| {
                        row.child(
                            gpui::img(img.render_image())
                                .w(px(100.0))
                                .h(px(60.0))
                                .object_fit(gpui::ObjectFit::Cover),
                        )
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                h_flex()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(caption(header).font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.text_primary))
                                    .child(caption(" · ").text_color(t.text_tertiary))
                                    .child(caption(when).text_color(t.text_secondary)),
                            )
                            .child(
                                div()
                                    .font_family("Consolas")
                                    .text_size(px(11.0))
                                    .line_clamp(3)
                                    .text_color(t.text_secondary)
                                    .child(r.item.text.clone()),
                            ),
                    )
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .w_full()
                .my(px(4.0))
                .p(px(12.0))
                .gap(px(8.0))
                .rounded(px(8.0))
                .bg(t.layer_fill_default)
                .border_1()
                .border_color(t.card_stroke_default)
                .child(body_strong(trf("Share these captures with {0}?", &[&provider_name])).text_color(t.text_primary))
                .child(body(body_text).text_color(t.text_secondary))
                .child(
                    div()
                        .id("chat-approval-list")
                        .max_h(px(220.0))
                        .overflow_y_scroll()
                        .child(v_flex().w_full().children(rows)),
                )
                .child(
                    h_flex()
                        .w_full()
                        .mt(px(4.0))
                        .gap(px(8.0))
                        .flex_wrap()
                        .justify_end()
                        .child(
                            FluentButton::new("chat-allow")
                                .accent()
                                .label(tr("Allow for this chat"))
                                .on_click(cx.listener(|this, _, window, cx| this.allow_chat(window, cx))),
                        )
                        .child(
                            FluentButton::new("chat-deny")
                                .label(tr("Don't share"))
                                .on_click(cx.listener(|this, _, window, cx| this.dont_share(window, cx))),
                        ),
                )
                .into_any_element(),
        )
    }
}
