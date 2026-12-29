// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The small window behind the notification about a program that asks often (`BetterRecall.UI.exe --program-ask <id>`).

use std::sync::Arc;
use std::time::Duration;

use br_contracts::bypass::ProgramAsk;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _,
    Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render,
Styled as _, Subscription, Window, div, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{FluentButton, begin_modal_frame, dialog_error};
use crate::fluent::title_bar::FluentTitleBar;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption, subtitle};
use crate::i18n::{self, tr, trf};
use crate::mock::{AgentApi, AgentError};
use crate::motion;
use crate::prompt_guard::{self, AllowDelay, Prompt, PromptWindow, answer};
use crate::views::bypass::kinds_text;
use crate::views::detail_pane::breakable;
use crate::views::presence::{PresenceCall, PresencePrompt};

pub const FLAG: &str = br_contracts::InstallLayout::UI_ASK_FLAG;

const WIDTH: f32 = 480.0;
const HEIGHT: f32 = 408.0;
const STACKED_HEIGHT: f32 = 488.0;
const OPEN_FOR: Duration = Duration::from_secs(10 * 60);
const CLOSE: &str = "close";

pub fn id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn heading(ask: &ProgramAsk) -> String {
    trf(
        "{0} asked {1} times in a minute. Block it, or allow only this program for {2} minutes?",
        &[&ask.name, &ask.count, &ask.minutes],
    )
}

fn allow_label(minutes: i64) -> String {
    trf("Allow for {0} minutes", &[&minutes])
}

fn stacked(ask: &Result<ProgramAsk, AgentError>) -> bool {
    ask.as_ref().is_ok_and(|a| {
        [allow_label(a.minutes).as_str(), tr("Block"), tr("Close")]
            .into_iter()
            .any(crate::approval_prompt::needs_own_row)
    })
}

struct AskView {
    stacked: bool,
    agent: Arc<dyn AgentApi>,
    ask: Result<ProgramAsk, String>,
    busy: bool,
    error: Option<String>,
    close_focus: FocusHandle,
    allow: AllowDelay,
    presence: PresencePrompt,
    _enter: Subscription,
}

impl AskView {
    fn new(
        agent: Arc<dyn AgentApi>,
        ask: Result<ProgramAsk, AgentError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let presence = PresencePrompt::new(window, cx);
        let enter = presence.subscribe_enter(|v: &mut Self| &mut v.presence, agent.clone(), Self::done, window, cx);
        Self {
            stacked: stacked(&ask),
            agent,
            ask: ask.map_err(|e| e.message),
            busy: false,
            error: None,
            close_focus: cx.focus_handle().tab_stop(true),
            allow: AllowDelay::default(),
            presence,
            _enter: enter,
        }
    }

    fn choose(&mut self, allow: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(ask) = self.ask.as_ref() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        if let Some(hwnd) = crate::platform::hwnd_from_window(window) {
            crate::platform::set_launcher_topmost(hwnd, false);
        }
        let id = ask.id.clone();
        let call: PresenceCall = Arc::new(move |agent| agent.program_ask_answer(&id, allow));
        PresencePrompt::call_with_presence(
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            call,
            Self::done,
            window,
            cx,
        );
        cx.notify();
    }

    fn done(&mut self, res: Result<(), String>, _window: &mut Window, cx: &mut Context<Self>) {
        self.busy = false;
        match res {
            Ok(()) => answer(CLOSE, cx),
            Err(e) => {
                self.error = Some(e);
                let agent = self.agent.clone();
                let id = self.ask.as_ref().map(|a| a.id.clone()).unwrap_or_default();
                cx.spawn(async move |weak, cx| {
                    let again = cx.background_spawn(async move { agent.program_ask(&id) }).await;
                    let _ = weak.update(cx, |this, cx| {
                        if let Err(e) = again {
                            this.ask = Err(e.message);
                            this.error = None;
                        }
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
            }
        }
    }
}

impl PromptWindow for AskView {
    fn allow_delay(&mut self) -> &mut AllowDelay {
        &mut self.allow
    }

    fn refuse_focus(&self) -> FocusHandle {
        self.close_focus.clone()
    }
}

impl Render for AskView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        begin_modal_frame(window);
        let t = FluentTheme::of(cx);
        let ready = self.allow.over() && !self.busy;
        let password = self.presence.render(
            "program-ask-presence-dlg",
            "program-ask-presence-box",
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            Self::done,
            &t,
            window,
            cx,
        );
        let mut text = v_flex()
            .id("program-ask-content")
            .flex_1()
            .min_h_0()
            .scroll_y()
            .bg(t.solid_bg_tertiary)
            .px(px(24.0))
            .pb(px(24.0))
            .gap(px(12.0));
        let slot = || if self.stacked { div().w_full() } else { div().flex_1().min_w_0() };
        let mut buttons = if self.stacked { v_flex() } else { h_flex() }.w_full().gap(px(8.0));
        let (question, mut details);
        let mut close_line = None;
        match &self.ask {
            Ok(ask) => {
                let asked = trf("It asked to: {0}.", &[&kinds_text(&ask.kinds, &ask.what)]);
                let block_note = if ask.rule {
                    tr("Block turns the rule off. You can turn it on again in Recall Gate.")
                } else {
                    tr("Block refuses it from now on without asking. You can unblock it in Settings > Privacy & Security > IPC and MCP.")
                };
                let allow_note = if ask.can_allow {
                    tr("Allowing needs Windows Hello or your password. It covers only what this program asked for.")
                } else {
                    tr("Allowing needs Windows Hello or an unlock password. This PC has neither.")
                };
                let close_note = tr("Close: nothing changes. BetterRecall asks again.");
                question = heading(ask).to_string();
                details = vec![
                    ask.display.clone(),
                    asked.to_string(),
                    block_note.to_string(),
                    allow_note.to_string(),
                    close_note.to_string(),
                ];
                text = text
                    .child(subtitle(heading(ask)).text_color(t.text_primary))
                    .when(!ask.display.is_empty(), |d| d.child(caption(breakable(&ask.display)).text_color(t.text_secondary)))
                    .child(body(asked).text_color(t.text_primary))
                    .child(caption(block_note).text_color(t.text_secondary))
                    .child(caption(allow_note).text_color(t.text_secondary));
                close_line = Some(caption(close_note).text_color(t.text_secondary));
                let can_allow = ask.can_allow;
                buttons = buttons
                    .child(
                        slot().child(
                            FluentButton::new("program-ask-block")
                                .label(tr("Block"))
                                .disabled(!ready)
                                .on_click(cx.listener(|this, _, window, cx| this.choose(false, window, cx))),
                        ),
                    )
                    .child(
                        slot().child(
                            FluentButton::new("program-ask-allow")
                                .label(allow_label(ask.minutes))
                                .disabled(!ready || !can_allow)
                                .on_click(cx.listener(|this, _, window, cx| this.choose(true, window, cx))),
                        ),
                    );
            }
            Err(why) => {
                let note = tr("Nothing changed. BetterRecall asks again when the program asks again.");
                question = why.to_string();
                details = vec![note.to_string()];
                text = text
                    .child(subtitle(why.clone()).text_color(t.text_primary))
                    .child(body(note).text_color(t.text_primary));
            }
        }
        buttons = buttons.child(
            slot().child(
                FluentButton::new("program-ask-close")
                    .label(tr("Close"))
                    .accent()
                    .focus_handle(self.close_focus.clone())
                    .on_click(|_, _, cx| answer(CLOSE, cx)),
            ),
        );
        details.extend(self.error.iter().map(|e| e.to_string()));
        let text = text.when_some(self.error.clone(), |d, e| d.child(dialog_error(e, &t)));
        v_flex()
            .id("program-ask-root")
            .relative()
            .size_full()
            .font(i18n::ui_font())
            .when_some(t.root_bg(), |d, c| d.bg(c))
            .text_color(t.text_primary)
            .on_key_down(|ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key.as_str() == "escape" {
                    answer(CLOSE, cx);
                }
            })
            .child(FluentTitleBar::new("BetterRecall"))
            .child(motion::rise_in(
                prompt_guard::spoken(v_flex().id("program-ask-body"), question, &details).flex_1().min_h_0().w_full().child(text).child(
                    h_flex()
                        .w_full()
                        .bg(t.solid_bg_base)
                        .border_t_1()
                        .border_color(t.card_stroke_default)
                        .p(px(24.0))
                        .child(v_flex().w_full().gap(px(8.0)).child(buttons).children(close_line)),
                ),
                "program-ask-enter",
                motion::DIALOG_ENTER_DY,
                motion::NORMAL,
                motion::PAGE_ENTER_FROM_OPACITY,
            ))
            .children(password)
    }
}

pub fn run_live(id: &str) -> ! {
    if !id_ok(id) {
        eprintln!("br-ui: program ask: bad id");
        std::process::exit(2);
    }
    let (events, _rx) = async_channel::unbounded();
    let agent: Arc<dyn AgentApi> = crate::agent::PipeAgent::new(crate::platform::current_exe_dir(), events);
    let _ = agent.refresh_settings();
    agent.refresh_status();
    agent.refresh_password_status();
    run(agent, id, false)
}

pub fn run(agent: Arc<dyn AgentApi>, id: &str, capturable: bool) -> ! {
    let ui = agent.settings().ui;
    i18n::set_current(i18n::resolve(&ui.language));
    let ask = agent.program_ask(id);
    let prompt = Prompt {
        name: "program ask",
        refuse: CLOSE,
        width: WIDTH,
        height: if stacked(&ask) { STACKED_HEIGHT } else { HEIGHT },
        timeout: OPEN_FOR,
        theme: ui.theme.clone(),
        accent: ui.catppuccin_accent.clone(),
        capturable,
    };
    prompt_guard::run(prompt, move |window, cx| AskView::new(agent, ask, window, cx))
}
