// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `ChatView.xaml(.cs)` port — shared between `ChatPage` (Ask page) and
//! `LauncherWindow`'s Ask mode.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render, ScrollHandle, SharedString,
    Styled as _, StyledImage as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{
    FluentButton, FluentCheckBox, FluentInfoBar, FluentProgressRing, FluentToggleSwitch, InfoBarSeverity,
    render_fluent_text_box,
};
use crate::fluent::icons::{CHAT, CHEVRON_DOWN, CHEVRON_RIGHT, HISTORY, MICROPHONE, PHOTO, SEARCH, SEND, STOP, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption};
use br_contracts::{ChatEvent, ChatStep, ChatWork};
use br_core::CancelSource;

use crate::mock::{
    AgentApi, AgentErrorKind, AiUsage, ChatDetail, ChatSource, format_date_time_g,
    format_int_commas, format_short_time, provider_display_name,
};
use crate::views::chat_model::{ChatModel, route, step_done, step_found, work_time, work_title};
use crate::views::presence::{PresenceCall, PresencePrompt};
use crate::i18n::{tr, trf};
use crate::views::templates::decode_wire_image;

pub type ChatOpenSettingsCb = Rc<dyn Fn(&mut Window, &mut App)>;
pub type ChatSourceCb = Rc<dyn Fn(ChatSource, &mut Window, &mut App)>;
pub type ChatTurnDoneCb = Rc<dyn Fn(&mut Window, &mut App)>;

fn draft_to_keep(draft: &str, question: &str) -> bool {
    !draft.trim().is_empty() && draft.trim() != question.trim()
}

const MIN_BARS_W: f32 = 120.0;

pub struct ChatView {
    agent: Arc<dyn AgentApi>,
    m: ChatModel,
    ai_enabled: bool,
    input: Entity<InputState>,
    on_open_settings: ChatOpenSettingsCb,
    on_source: Option<ChatSourceCb>,
    on_turn_done: Option<ChatTurnDoneCb>,
    stream_cancel: Option<CancelSource>,
    focus_handle: FocusHandle,
    last_hint: &'static str,
    bars_w: f32,
    msgs_scroll: ScrollHandle,
    steps_open: HashSet<usize>,
    bypass_switch: bool,
    bypass_ask: Option<BypassAsk>,
    presence: PresencePrompt,
    _subscriptions: Vec<Subscription>,
}

struct BypassAsk {
    generation: u64,
    on: bool,
    id: Arc<Mutex<Option<String>>>,
}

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
        let hint = crate::views::edition::ask_hint(&agent.settings());
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(hint)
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

        let presence = PresencePrompt::new(window, cx);
        let enter = presence.subscribe_enter(|v: &mut Self| &mut v.presence, agent.clone(), Self::bypass_done, window, cx);

        let ai = agent.ai_status();
        let ask_ok = ask_block_reason(&agent.settings().ai, &ai).is_none();
        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut m = ChatModel::default();
        m.usage = ai.usage;
        Self {
            agent,
            m,
            ai_enabled: ask_ok,
            input,
            on_open_settings,
            on_source,
            on_turn_done,
            stream_cancel: None,
            focus_handle,
            last_hint: hint,
            bars_w: 0.0,
            msgs_scroll: ScrollHandle::new(),
            steps_open: HashSet::new(),
            bypass_switch: false,
            bypass_ask: None,
            presence,
            _subscriptions: vec![sub, enter],
        }
    }

    pub fn with_bypass_switch(mut self) -> Self {
        self.bypass_switch = true;
        self
    }

    pub fn drop_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.presence.is_waiting() {
            PresencePrompt::cancel(|v: &mut Self| &mut v.presence, Self::bypass_done, window, cx, self);
        }
        self.bypass_ask = None;
    }

    pub fn render_dialogs(&self, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.presence.render(
            "chat-bypass-presence-dlg",
            "chat-bypass-presence-box",
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            Self::bypass_done,
            t,
            window,
            cx,
        )
    }

    fn set_bypass(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.bypass_ask.is_some() {
            return;
        }
        let id = Arc::new(Mutex::new(None));
        self.bypass_ask = Some(BypassAsk { generation: self.m.generation, on, id: id.clone() });
        let chat = self.m.chat_id.clone();
        let call: PresenceCall = Arc::new(move |agent| {
            let named = agent.chat_bypass(chat.as_deref(), on)?;
            *id.lock().unwrap_or_else(|e| e.into_inner()) = Some(named);
            Ok(())
        });
        PresencePrompt::call_with_presence(|v: &mut Self| &mut v.presence, self.agent.clone(), call, Self::bypass_done, window, cx);
        cx.notify();
    }

    // PRIVACY: an answer that arrives after another chat was opened does not touch that chat.
    fn bypass_done(&mut self, res: Result<(), String>, _: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let Some(ask) = self.bypass_ask.take().filter(|a| a.generation == self.m.generation) else {
            return;
        };
        if let Err(e) = res {
            self.m.warning = Some(e);
            return;
        }
        let id = ask.id.lock().unwrap_or_else(|e| e.into_inner()).take();
        if self.m.chat_id.is_none() || self.m.chat_id == id {
            self.m.chat_id = id;
            self.m.bypass = ask.on;
        }
    }

    pub fn recheck_bypass(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.m.chat_id.clone().filter(|_| self.m.bypass) else {
            return;
        };
        let (agent, generation) = (self.agent.clone(), self.m.generation);
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.chat_detail(&id) }).await;
            let _ = weak.update(cx, |this, cx| {
                if let Ok(d) = res
                    && this.m.generation == generation
                {
                    this.m.bypass = d.bypass;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn run_timer(&self, cx: &mut Context<Self>) {
        let generation = self.m.generation;
        cx.spawn(async move |weak, cx| {
            loop {
                let Ok(Some(wait)) = weak.update(cx, |this, cx| {
                    cx.notify();
                    (this.m.busy && this.m.generation == generation).then(|| 1000 - u64::from(this.m.elapsed().subsec_millis()))
                }) else {
                    return;
                };
                cx.background_executor().timer(Duration::from_millis(wait + 5)).await;
            }
        })
        .detach();
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |inp, cx| inp.focus(window, cx));
    }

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
        self.ai_enabled = ask_block_reason(&self.agent.settings().ai, &ai).is_none();
        if ai.usage.is_some() {
            self.m.usage = ai.usage;
        }
        cx.notify();
    }

    pub fn begin_open(&mut self) -> u64 {
        self.m.begin_open()
    }

    pub fn is_current_open(&self, ticket: u64) -> bool {
        self.m.is_current_open(ticket)
    }

    pub fn load_detail_if_current(&mut self, ticket: u64, detail: ChatDetail, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.m.is_current_open(ticket) {
            return false;
        }
        self.stop();
        self.end_bypass_ask(window, cx);
        let loaded = self.m.load_if_current(ticket, detail);
        self.steps_open.clear();
        self.m.bind_route(route(&self.agent.settings().ai));
        self.msgs_scroll.scroll_to_bottom();
        cx.notify();
        loaded
    }

    // PRIVACY: a question about the bypass belongs to the chat it was asked in.
    fn end_bypass_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bypass_ask = None;
        self.drop_prompts(window, cx);
    }

    pub fn load_detail(&mut self, detail: ChatDetail, window: &mut Window, cx: &mut Context<Self>) {
        self.stop();
        self.end_bypass_ask(window, cx);
        self.m.load(detail);
        self.steps_open.clear();
        self.m.bind_route(route(&self.agent.settings().ai));
        self.msgs_scroll.scroll_to_bottom();
        cx.notify();
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop();
        self.m.reset();
        self.steps_open.clear();
        self.drop_prompts(window, cx);
        self.input
            .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        self.refresh_ai_status(cx);
    }

    pub fn stop(&mut self) {
        if let Some(c) = self.stream_cancel.take() {
            c.cancel();
        }
    }

    pub fn apply_removed(&mut self, e: &br_contracts::RemovedEvent, cx: &mut Context<Self>) -> bool {
        let changed = self.m.apply_removed(e);
        if changed {
            self.stop();
            cx.notify();
        }
        changed
    }

    pub fn send_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.refresh_ai_status(cx);
        if !self.ai_enabled {
            return false;
        }
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() || !self.m.can_send() {
            return false;
        }
        self.input
            .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        self.msgs_scroll.scroll_to_bottom();

        if !self.agent.is_live() {
            self.m.last_question = Some(trimmed.clone());
            self.m.clear_error();
            match self.agent.chat_send(self.m.chat_id.as_deref(), &trimmed) {
                Ok(detail) => {
                    self.m.load(detail);
                    let ai = self.agent.ai_status();
                    self.m.usage = ai.usage;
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
            return true;
        }

        self.m.begin_send(&trimmed);
        let chat_id = self.m.chat_id.clone();
        self.run_stream(StreamRequest::Send { chat_id, text: trimmed }, window, cx);
        true
    }

    fn allow_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(token) = self.m.approval_token.clone().filter(|t| !t.is_empty()) else {
            return;
        };
        let remove = self.m.removed_ids();
        self.m.answer_approval();
        self.run_stream(StreamRequest::Approve { token, remove }, window, cx);
    }

    fn dont_share(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(token) = self.m.approval_token.clone().filter(|t| !t.is_empty()) else {
            return;
        };
        self.m.answer_approval();
        self.run_stream(StreamRequest::Deny { token }, window, cx);
    }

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
        self.run_timer(cx);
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

    fn cited(&self, num: i32) -> Option<(ChatSourceCb, ChatSource)> {
        let source = self.m.messages.iter().flat_map(|m| &m.sources).find(|s| s.num == Some(num))?;
        Some((self.on_source.clone()?, source.clone()))
    }

    fn on_event(&mut self, generation: u64, e: &ChatEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.m.handle_at(generation, e) {
            return;
        }
        if e.event_type == "start" {
            self.m.bind_route(route(&self.agent.settings().ai));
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

    fn refetch_shared(&mut self, ai: &crate::mock::AiSettings, cx: &mut Context<Self>) {
        let now = route(ai);
        let Some(id) = self.m.route_to_refetch(now.clone()) else {
            return;
        };
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let fetch_id = id.clone();
            let res = cx.background_spawn(async move { agent.chat_detail(&fetch_id) }).await;
            let _ = weak.update(cx, |this, cx| {
                if let Ok(d) = res {
                    this.m.refetched(&id, &now, d.shared, d.bypass);
                    cx.notify();
                }
            });
        })
        .detach();
    }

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
        br_contracts::app_names::label(app).to_string()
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

fn local_server_bar(ai: &crate::mock::AiStatus, saved: &crate::mock::AiSettings) -> Option<(InfoBarSeverity, &'static str)> {
    if !ai.local {
        return None;
    }
    Some(if br_contracts::AiDefaults::leaves_pc(saved) {
        (
            InfoBarSeverity::Warning,
            tr("Leaves this PC: your local server forwards what you send to it over the internet."),
        )
    } else {
        (
            InfoBarSeverity::Informational,
            tr("Questions and captures go to the AI server on this PC. That server is a separate program and can forward them to the internet."),
        )
    })
}

fn scrolled_to_end(offset_y: Pixels, max_y: Pixels) -> bool {
    max_y + offset_y <= px(0.01)
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hint = crate::views::edition::ask_hint(&self.agent.settings());
        if self.last_hint != hint {
            self.last_hint = hint;
            self.input.update(cx, |inp, cx| {
                inp.set_placeholder(hint, window, cx)
            });
        }
        let t = FluentTheme::of(cx);
        let ai_status = self.agent.ai_status();
        let block = ask_block_reason(&self.agent.settings().ai, &ai_status);
        let ai_on = block.is_none();
        self.ai_enabled = ai_on;
        let local_bar = if ai_on { local_server_bar(&ai_status, &self.agent.settings().ai) } else { None };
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

        let bars_w = self.bars_w.max(MIN_BARS_W);
        let mut top_bars: Vec<AnyElement> = Vec::new();
        if let Some((severity, text)) = local_bar {
            top_bars.push(
                FluentInfoBar::new("chat-local-bar", severity, "", text)
                    .available_width(bars_w)
                    .closable(false)
                    .into_any_element(),
            );
        }
        let settings_now = self.agent.settings();
        self.refetch_shared(&settings_now.ai, cx);
        if ai_on && self.m.sends_more_than_shared_now(&settings_now) {
            top_bars.push(
                FluentInfoBar::new(
                    "chat-shared-more-bar",
                    InfoBarSeverity::Informational,
                    "",
                    tr("Earlier content in this chat was shared with more details than you share now. It is still sent with each question. Start a new chat to leave it out."),
                )
                .available_width(bars_w)
                .closable(false)
                .into_any_element(),
            );
        }
        if let Some(warn) = self.m.warning.clone().filter(|w| !w.is_empty()) {
            top_bars.push(
                FluentInfoBar::new("chat-warn-bar", InfoBarSeverity::Warning, "", warn)
                    .available_width(bars_w)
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
            .available_width(bars_w)
            .closable(true)
            .on_close(cx.listener(|this, _, _, cx| {
                this.m.clear_error();
                cx.notify();
            }));
            if let Some(q) = self.m.last_question.clone() {
                bar = bar.action(
                    tr("Try again"),
                    cx.listener(move |this, _, window, cx| {
                        let draft = this.input.read(cx).value().to_string();
                        this.send_text(&q, window, cx);
                        if draft_to_keep(&draft, &q) {
                            this.input.update(cx, |inp, cx| inp.set_value(draft, window, cx));
                        } else {
                            this.input
                                .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
                        }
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
                            body(block.clone().unwrap_or_default())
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
                .scroll_y().page_line()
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
            let source_nums: Vec<i32> = if self.on_source.is_some() {
                self.m.messages.iter().flat_map(|m| &m.sources).filter_map(|s| s.num).collect()
            } else {
                Vec::new()
            };
            let live = self.m.activity().map(|a| (a, work_time(self.m.elapsed())));
            let heads: Vec<Option<AnyElement>> = self
                .m
                .messages
                .iter()
                .enumerate()
                .map(|(idx, msg)| {
                    let live = live.as_ref().filter(|_| idx == last_idx);
                    (msg.role != "user").then(|| self.render_work(idx, &msg.work, live, &t, window, cx)).flatten()
                })
                .collect();
            let bubbles: Vec<AnyElement> = self
                .m
                .messages
                .iter()
                .enumerate()
                .zip(heads)
                .map(|((idx, msg), head)| {
                    if msg.role == "user" {
                        crate::motion::enter(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .py(px(4.0))
                                .child(
                                    div()
                                        .min_w_0()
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
                                ),
                            ("chat-msg-enter", idx),
                            crate::motion::LIST_ITEM_DY,
                            crate::motion::FAST,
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
                                            .when_some(src.num, |row, n| {
                                                row.child(
                                                    caption(format!("[S{n}] "))
                                                        .text_color(t.text_secondary),
                                                )
                                            })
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

                        crate::motion::enter(
                            h_flex()
                                .w_full()
                                .justify_start()
                                .py(px(4.0))
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .max_w(px(720.0))
                                        .px(px(12.0))
                                        .gap(px(6.0))
                                        .children(head)
                                        .when(!msg.text.is_empty(), |col| col.child(crate::views::ai_text::ai_text_with_sources(
                                            ("chat-answer", idx),
                                            &msg.text,
                                            &source_nums,
                                            {
                                                let view = cx.entity().downgrade();
                                                move |num, window, cx| {
                                                    if let Ok(Some((open, source))) = view.read_with(cx, |this, _| this.cited(num)) {
                                                        open(source, window, cx);
                                                    }
                                                }
                                            },
                                            &t,
                                        )))
                                        .when(!source_chips.is_empty(), |col| {
                                            col.child(
                                                h_flex()
                                                    .flex_wrap()
                                                    .gap(px(6.0))
                                                    .children(source_chips),
                                            )
                                        }),
                                ),
                            ("chat-msg-enter", idx),
                            crate::motion::LIST_ITEM_DY,
                            crate::motion::FAST,
                        )
                        .into_any_element()
                    }
                })
                .collect();

            if scrolled_to_end(self.msgs_scroll.offset().y, self.msgs_scroll.max_offset().y) {
                self.msgs_scroll.scroll_to_bottom();
            }
            div()
                .id("chat-scroll-msgs")
                .flex_1()
                .min_h_0()
                .w_full()
                .scroll_y().page_line()
                .track_scroll(&self.msgs_scroll)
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
                        .content(glyph_icon(STOP, 14.0))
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
                let weak = cx.entity().downgrade();
                col.child(
                    v_flex()
                        .relative()
                        .w_full()
                        .flex_shrink_0()
                        .gap(px(4.0))
                        .child(
                            gpui::canvas(
                                move |bounds, window, _| {
                                    let w = f32::from(bounds.size.width);
                                    if (w - bars_w).abs() > 0.5 && w >= MIN_BARS_W {
                                        window.on_next_frame(move |_, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                this.bars_w = w;
                                                cx.notify();
                                            });
                                        });
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                        .children(top_bars),
                )
            })
            .child(middle)
            .when_some(approval_panel, |col, panel| col.child(panel))
            .when(ai_on, |col| {
                col.child(
                    v_flex()
                        .w_full()
                        .gap(px(4.0))
                        .flex_shrink_0()
                        .child(input_row)
                        .child(
                            h_flex()
                                .w_full()
                                .flex_wrap()
                                .justify_between()
                                .gap_x(px(12.0))
                                .child(caption(SharedString::from(usage_text)).text_color(t.text_secondary).ml(px(4.0)))
                                .when(self.bypass_switch, |row| {
                                    let on = self.m.bypass;
                                    row.child(
                                        h_flex()
                                            .gap(px(8.0))
                                            .child(
                                                caption(tr("Bypass permissions in this chat"))
                                                    .text_color(if on { t.system_caution } else { t.text_secondary }),
                                            )
                                            .child(
                                                FluentToggleSwitch::new("chat-bypass", on)
                                                    .accessible_name(tr("Bypass permissions in this chat"))
                                                    .on_off_content("", "")
                                                    .disabled(self.bypass_ask.is_some())
                                                    .on_toggle({
                                                        let view = cx.entity().downgrade();
                                                        move |on, window, cx| {
                                                            let _ = view.update(cx, |this, cx| this.set_bypass(on, window, cx));
                                                        }
                                                    }),
                                            ),
                                    )
                                }),
                        ),
                )
            })
    }
}

impl ChatView {
    fn render_work(
        &self,
        idx: usize,
        work: &ChatWork,
        live: Option<&(String, String)>,
        t: &FluentTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if live.is_none() && work.steps.is_empty() && work.ms <= 0 {
            return None;
        }
        let (title, time) = match live {
            Some((now, time)) => (now.clone(), Some(time.clone())),
            None => (
                work_title(work).to_string(),
                (work.ms > 0).then(|| work_time(Duration::from_millis(work.ms.unsigned_abs()))),
            ),
        };
        let open = self.steps_open.contains(&idx);
        let line = h_flex()
            .min_w_0()
            .gap(px(8.0))
            .when(live.is_some(), |row| row.child(FluentProgressRing::new(("chat-working", idx)).size(14.0)))
            .child(div().min_w_0().truncate().child(body(title.clone()).text_color(t.text_secondary)))
            .children(time.map(|s| caption(s).flex_shrink_0().text_color(t.text_tertiary)));
        let head = if work.steps.is_empty() {
            line.py(px(4.0)).into_any_element()
        } else {
            let arrow = if open { CHEVRON_DOWN } else { CHEVRON_RIGHT };
            h_flex()
                .min_w_0()
                .ml(px(-8.0))
                .child(
                    FluentButton::new(("chat-steps", idx))
                        .subtle()
                        .accessible_name(title)
                        .padding(px(4.0), px(8.0), px(4.0), px(8.0))
                        .content(line.child(glyph_icon(arrow, 10.0).text_color(t.text_tertiary)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.steps_open.remove(&idx) {
                                this.steps_open.insert(idx);
                            }
                            cx.notify();
                        })),
                )
                .into_any_element()
        };
        let reveal = crate::motion::Reveal::track(("chat-steps-reveal", idx), open, window, cx);
        let steps = reveal.is_visible().then(|| {
            let rows = work.steps.iter().map(|s| {
                let icon = match s.kind.as_str() {
                    ChatStep::TIMELINE => HISTORY,
                    ChatStep::TRANSCRIPT => MICROPHONE,
                    ChatStep::IMAGES => PHOTO,
                    _ => SEARCH,
                };
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(8.0))
                    .child(div().pt(px(2.0)).child(glyph_icon(icon, 12.0).text_color(t.text_tertiary)))
                    .child(div().min_w_0().child(caption(step_done(s)).text_color(t.text_secondary)))
                    .children(step_found(s).map(|f| caption(f).flex_shrink_0().text_color(t.text_tertiary)))
            });
            reveal.wrap(
                v_flex()
                    .w_full()
                    .ml(px(6.0))
                    .pl(px(12.0))
                    .py(px(2.0))
                    .gap(px(6.0))
                    .border_l_1()
                    .border_color(t.divider_stroke_default)
                    .children(rows),
            )
        });
        Some(v_flex().w_full().min_w_0().child(head).children(steps).into_any_element())
    }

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
                    .bg(t.passive_fill(t.subtle_fill_secondary))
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
                .min_h_0()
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
                        .min_h_0()
                        .max_h(px(220.0))
                        .scroll_y()
                        .child(v_flex().w_full().children(rows)),
                )
                .child(
                    h_flex()
                        .w_full()
                        .flex_shrink_0()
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

pub fn ask_block_reason(ai: &crate::mock::AiSettings, status: &crate::mock::AiStatus) -> Option<String> {
    let local = ai.provider == br_contracts::AiDefaults::LOCAL;
    if !ai.enabled {
        return Some(if local {
            tr("AI Features is off. Turn it on in Settings > AI Features to use AI Ask.").to_string()
        } else {
            tr("AI Features is off. With a cloud provider, turning it on ends BetterRecall's no-network guarantee.").to_string()
        });
    }
    if !ai.ask_enabled {
        return Some(tr("AI Ask is turned off in Settings > AI Features.").to_string());
    }
    if !br_contracts::AiDefaults::key_optional(&ai.provider) && !status.key_set {
        return Some(trf(
            "No AI provider is set up: save an API key for {0} in Settings > AI Features.",
            &[&crate::mock::provider_display_name(&ai.provider)],
        ));
    }
    if local && ai.model.trim().is_empty() {
        return Some(tr("No local model is picked. Pick one under Local AI server in Settings > AI Features.").to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{AiStatus, MockAgent, MockOptions};

    #[test]
    fn answer_is_followed_only_from_the_end() {
        let _why = br_testwhy::why!("H31: a new answer was not scrolled into view; scrolled_to_end follows it while the user is at the end and leaves the position alone after scrolling up");
        assert!(scrolled_to_end(px(0.0), px(0.0)));
        assert!(scrolled_to_end(px(-500.0), px(500.0)));
        assert!(!scrolled_to_end(px(-400.0), px(500.0)));
        assert!(!scrolled_to_end(px(-499.5), px(500.0)), "a small touchpad step up from the end must not snap back");
        assert!(!scrolled_to_end(px(0.0), px(10.0)), "the top of a chat a little taller than the pane must stay reachable");
    }

    #[test]
    fn local_server_bar_never_promises_data_stays_s20_f8() {
        let _why = br_testwhy::why!("s20 F8: AI Ask said captures stay on this PC for a cloud model behind a local server; a known cloud model gets the warning and no text promises more than BetterRecall can see");
        let base = MockAgent::new(MockOptions::default()).ai_status();
        let ai = |local, model: &str| AiStatus { local, model: model.to_string(), ..base.clone() };
        let bar = |st: AiStatus, listed: &str| {
            let saved = crate::mock::AiSettings {
                provider: "local".to_string(),
                model: st.model.clone(),
                local_cloud_model: listed.to_string(),
                ..Default::default()
            };
            local_server_bar(&st, &saved)
        };
        assert!(bar(ai(false, "gemini-x"), "").is_none());
        assert_eq!(InfoBarSeverity::Warning, bar(ai(true, "my-alias"), "my-alias").unwrap().0, "H2: the server listed it as remote");
        let (sev, text) = bar(ai(true, "gpt-oss:120b-cloud"), "").unwrap();
        assert_eq!(sev, InfoBarSeverity::Warning);
        assert!(text.contains("This leaves your PC"), "{text}");
        let (sev, text) = bar(ai(true, "qwen3:8b"), "my-alias").unwrap();
        assert_eq!(sev, InfoBarSeverity::Informational);
        assert!(!text.contains("stay on this PC"), "{text}");
    }
}

#[cfg(test)]
mod draft_tests {
    use super::draft_to_keep;

    #[test]
    fn try_again_keeps_text_typed_after_the_failure_s21_g19() {
        let _why = br_testwhy::why!("s21 G19: Try again emptied the question box, also when new text was typed after the failure; draft_to_keep keeps it unless it is the failed question");
        assert!(draft_to_keep("a new question", "the old one"));
        assert!(!draft_to_keep(" the old one ", "the old one"));
        assert!(!draft_to_keep("  ", "the old one"));
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use crate::mock::{CaptureKind, ChatMessage, ChatSource, MockAgent, MockOptions};
    use crate::views::chat_model::ApprovalRow;
    use gpui::HeadlessAppContext;
    use std::time::Duration;

    struct Host(Entity<ChatView>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let t = FluentTheme::of(cx);
            div().size_full().font(crate::i18n::ui_font()).bg(t.solid_bg_base).text_color(t.text_primary).child(self.0.clone())
        }
    }

    struct Stage {
        view: Entity<ChatView>,
        win: gpui::AnyWindowHandle,
        cx: HeadlessAppContext,
    }

    impl Stage {
        fn new() -> Self {
            let text = gpui_ce_windows::headless::text_system().expect("text system");
            let mut cx = HeadlessAppContext::with_platform(text, Arc::new(()), gpui_ce_windows::headless::renderer);
            cx.allow_parking();
            cx.update(|cx| {
                gpui_component::init(cx);
                crate::theme::apply_theme_setting("light", "mauve", cx);
            });
            let mut view = None;
            let win = cx
                .open_window(gpui::size(px(556.0), px(420.0)), |window, cx| {
                    let agent: Arc<dyn AgentApi> = Arc::new(MockAgent::new(MockOptions::default()));
                    let v = cx.new(|cx| ChatView::new(agent, Rc::new(|_, _| {}), Some(Rc::new(|_, _, _| {})), None, window, cx));
                    view = Some(v.clone());
                    let host = cx.new(|_| Host(v));
                    cx.new(|cx| gpui_component::Root::new(host, window, cx))
                })
                .expect("window");
            Self { view: view.expect("view"), win: win.into(), cx }
        }

        fn put(&mut self, f: impl Fn(&mut ChatModel)) {
            let view = self.view.clone();
            self.cx
                .update_window(self.win, |_, _, cx| {
                    view.update(cx, |v, cx| {
                        f(&mut v.m);
                        cx.notify();
                    })
                })
                .expect("change");
            for _ in 0..8 {
                let _ = self.cx.update_window(self.win, |_, w, _| w.refresh());
                self.cx.run_until_parked();
                self.cx.advance_clock(Duration::from_millis(16));
                std::thread::sleep(Duration::from_millis(4));
            }
            self.cx.run_until_parked();
        }

        fn overflow(&mut self) -> f32 {
            let view = self.view.clone();
            let max = self.cx.update_window(self.win, |_, _, cx| view.read(cx).msgs_scroll.max_offset()).expect("window");
            f32::from(max.y)
        }
    }

    fn msg(role: &str, text: &str, sources: i32) -> ChatMessage {
        let source = |i: i32| ChatSource {
            id: i.to_string(),
            ts: chrono::Utc::now(),
            kind: CaptureKind::Screen,
            app: "Notes".into(),
            title: String::new(),
            site: String::new(),
            replay_id: None,
            replay_offset_ms: None,
            num: Some(i),
        };
        ChatMessage { seq: 0, ts: chrono::Utc::now(), role: role.into(), text: text.into(), sources: (1..=sources).map(source).collect(), work: ChatWork::default() }
    }

    fn row(i: usize) -> ApprovalRow {
        let item = serde_json::json!({"id": i.to_string(), "ts": "2026-12-26T10:00:00.000Z", "kind": "screen", "app": "Notes", "title": "", "site": "", "text": "one\ntwo\nthree"});
        ApprovalRow { item: serde_json::from_value(item).expect("item"), include: true, thumb: None }
    }

    #[test]
    fn an_answer_that_arrives_at_once_gets_its_full_height() {
        let _why = br_testwhy::why!("D-105 (Optiplex r3-80-ask-200): after the share question a new answer had its source buttons drawn over its text and could not be scrolled, because the text was drawn late in a frame and the parts around it kept the old height; gpui-ce patch 10 lays them out again");
        if gpui_ce_windows::headless::renderer().is_err() {
            println!("skipped, no graphics device");
            return;
        }
        let answer = "**Short answer:** several screens [S1].\n\n## What was seen\n\n- One [S1]\n- Two [S2]\n- Three [S3]\n\n## Order\n\n1. First\n2. Second\n3. Third\n\nThe end.";
        let mut s = Stage::new();
        s.put(|m| m.messages = vec![msg("user", "What was open?", 0), msg("assistant", "", 0)]);
        s.put(|m| m.approval = (0..5).map(row).collect());
        if let Ok(dir) = std::env::var("BR_PROMPT_SHOTS") {
            let _ = s.cx.capture_screenshot(s.win).expect("picture").save(format!("{dir}/ask-share.png"));
        }
        s.put(|m| {
            m.approval.clear();
            m.messages = vec![msg("user", "What was open?", 0), msg("assistant", answer, 8)];
        });
        let live = s.overflow();
        let mut again = Stage::new();
        again.put(|m| m.messages = vec![msg("user", "What was open?", 0), msg("assistant", answer, 8)]);
        let reopened = again.overflow();
        assert!(reopened > 50.0, "the answer is taller than the pane: {reopened}");
        assert!((live - reopened).abs() < 1.0, "live {live}, reopened {reopened}");
    }
}
