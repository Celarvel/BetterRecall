// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Settings > IPC and MCP: programs that may read the history, that wait for an answer, or that are blocked.

use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _,
    AnyElement, Context, Div, IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, dialog_error, fluent_card};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption};
use crate::i18n::{tr, trf, trn};
use crate::mock::{AgentApi, AgentError, AgentErrorKind, ReadAccessChange, ReadAccessRow, ReadAccessState, friendly_error_text};
use crate::views::bypass::row;
use crate::views::detail_pane::breakable;
use crate::views::presence::{PresenceCall, PresencePrompt};

const RELOAD_EVERY: Duration = Duration::from_secs(10);

pub struct ProgramAccessView {
    agent: Arc<dyn AgentApi>,
    state: ReadAccessState,
    loading: bool,
    again: bool,
    load_error: Option<String>,
    busy: bool,
    drawn: bool,
    polling: bool,
    error: Option<String>,
    presence: PresencePrompt,
    _enter: Subscription,
}

impl ProgramAccessView {
    pub fn new(agent: Arc<dyn AgentApi>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let presence = PresencePrompt::new(window, cx);
        let enter = presence.subscribe_enter(|v: &mut Self| &mut v.presence, agent.clone(), Self::done, window, cx);
        Self {
            agent,
            state: ReadAccessState::default(),
            loading: false,
            again: false,
            load_error: None,
            busy: false,
            drawn: false,
            polling: false,
            error: None,
            presence,
            _enter: enter,
        }
    }

    pub fn arrive(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.reload(cx);
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            self.again = true;
            return;
        }
        self.loading = true;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.read_access() }).await;
            let _ = weak.update(cx, |this, cx| {
                this.loading = false;
                this.loaded(res);
                if std::mem::take(&mut this.again) {
                    this.reload(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn loaded(&mut self, res: Result<ReadAccessState, AgentError>) {
        self.load_error = None;
        match res {
            Ok(state) => self.state = state,
            // PRIVACY: a locked store answers nothing, so the names of the programs leave the page too.
            Err(e) if e.kind == AgentErrorKind::Locked || self.agent.status().locked => self.state = ReadAccessState::default(),
            Err(e) => self.load_error = Some(friendly_error_text(e.kind, Some(&e.message))),
        }
    }

    // PRIVACY: a check that is still running when the page is left or BetterRecall locks allows nothing.
    pub fn drop_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.presence.is_waiting() {
            PresencePrompt::cancel(|v: &mut Self| &mut v.presence, Self::done, window, cx, self);
            self.error = None;
        }
    }

    fn done(&mut self, res: Result<(), String>, _window: &mut Window, cx: &mut Context<Self>) {
        self.busy = false;
        self.error = res.err();
        self.reload(cx);
        cx.notify();
    }

    fn change(&mut self, change: ReadAccessChange, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.run(Arc::new(move |agent| agent.read_access_change(change, &id).map(|_| ())), window, cx);
    }

    fn run(&mut self, call: PresenceCall, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        self.error = None;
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

    fn pause_row(&self, s: &ReadAccessState, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        row(t)
            .flex_wrap()
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(180.0))
                    .gap(px(2.0))
                    .child(
                        body(trf("BetterRecall is not asking about new programs, {0}", &[&minutes_left(s.paused_minutes)]))
                            .text_color(t.text_primary),
                    )
                    .child(
                        caption(tr("3 questions were denied or not answered. New programs are refused until then. Programs you allowed keep working."))
                            .text_color(t.text_secondary),
                    )
                    .when(s.held_more > 0, |d| {
                        d.child(
                            caption(trn(
                                s.held_more as i64,
                                "1 more program was refused and is not listed.",
                                "{0} more programs were refused and are not listed.",
                            ))
                            .text_color(t.text_secondary),
                        )
                    }),
            )
            .child(
                FluentButton::new("program-access-resume")
                    .label(tr("Ask again now"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if !this.busy {
                            this.run(Arc::new(|agent| agent.read_access_resume().map(|_| ())), window, cx);
                        }
                    })),
            )
            .into_any_element()
    }

    pub fn render_dialogs(&self, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.presence.render(
            "program-access-presence-dlg",
            "program-access-presence-box",
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            Self::done,
            t,
            window,
            cx,
        )
    }

    fn keep_fresh(&mut self, cx: &mut Context<Self>) {
        self.drawn = true;
        if self.polling || !self.agent.is_live() {
            return;
        }
        self.polling = true;
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor().timer(RELOAD_EVERY).await;
                let go = weak.update(cx, |this, cx| {
                    let shown = std::mem::take(&mut this.drawn);
                    this.polling = shown;
                    if shown {
                        this.reload(cx);
                    }
                    shown
                });
                if !go.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    fn line(
        &self,
        name: &str,
        note: Option<String>,
        actions: &[(ReadAccessChange, &str)],
        slot: usize,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut buttons = h_flex().gap(px(8.0)).flex_wrap().flex_shrink_0();
        for (n, (change, id)) in actions.iter().enumerate() {
            let (change, id) = (*change, id.to_string());
            let label = change_label(change);
            buttons = buttons.child(
                FluentButton::new(("program-access-act", slot * 4 + n))
                    .label(label)
                    .accessible_name(format!("{name}: {label}"))
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| this.change(change, id.clone(), window, cx))),
            );
        }
        row(t)
            .flex_wrap()
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(180.0))
                    .gap(px(2.0))
                    .child(body(breakable(name)).text_color(t.text_primary))
                    .when_some(note, |d, n| d.child(caption(n).text_color(t.text_secondary))),
            )
            .child(buttons)
            .into_any_element()
    }
}

fn change_label(c: ReadAccessChange) -> &'static str {
    match c {
        ReadAccessChange::Allow => tr("Always allow"),
        ReadAccessChange::Remove => tr("Remove"),
        ReadAccessChange::End => tr("Ask again now"),
        ReadAccessChange::Block => tr("Block"),
        ReadAccessChange::Unblock => tr("Unblock"),
    }
}

pub fn minutes_left(n: i64) -> String {
    trn(n.max(1), "1 minute left", "{0} minutes left")
}

fn row_actions(r: &ReadAccessRow, waiting: bool) -> Vec<(ReadAccessChange, &str)> {
    let id = r.id.as_str();
    let mut out = Vec::new();
    if r.can_allow {
        out.push((ReadAccessChange::Allow, id));
    }
    if !waiting {
        out.push((ReadAccessChange::End, id));
    }
    if r.can_block {
        out.push((ReadAccessChange::Block, id));
    }
    out
}

fn card(t: &FluentTheme, title: &'static str, text: &'static str) -> Div {
    fluent_card(t).p(px(0.0)).child(
        v_flex()
            .w_full()
            .px(px(16.0))
            .py(px(12.0))
            .gap(px(2.0))
            .child(body(tr(title)).text_color(t.text_primary))
            .child(caption(tr(text)).text_color(t.text_secondary)),
    )
}

impl Render for ProgramAccessView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.keep_fresh(cx);
        let t = FluentTheme::of(cx);
        let locked = self.agent.status().locked;
        let offline = self.agent.connection_state() != AgentErrorKind::None;
        let s = self.state.clone();
        let mut slot = 0;
        let mut next = || {
            slot += 1;
            slot
        };

        let mut allowed = card(
            &t,
            "Programs that may read your history",
            "Other programs ask before they search or read what BetterRecall saved. This holds for scripts, the command line, the localhost API and AI clients.",
        );
        if s.paused_minutes > 0 && !locked && !offline {
            allowed = allowed.child(self.pause_row(&s, &t, cx));
        }
        let nothing = s.paused_minutes == 0 && s.allowed.is_empty() && s.temporary.is_empty() && s.waiting.is_empty() && s.denied.is_empty();
        if locked || offline || nothing {
            allowed = allowed.child(row(&t).child(
                caption(if offline {
                    tr("BetterRecall is not running")
                } else if locked {
                    tr("Unlock BetterRecall to see the programs.")
                } else {
                    tr("No programs yet. A program shows up here after its first question.")
                })
                .text_color(t.text_secondary),
            ));
        } else {
            for r in &s.waiting {
                let note = tr("Waits for your answer.").to_string();
                let acts = row_actions(r, true);
                allowed = allowed.child(self.line(&r.name, Some(note), &acts, next(), &t, cx));
            }
            for r in &s.temporary {
                let note = trf("Allowed, {0}", &[&minutes_left(r.minutes_left)]);
                allowed = allowed.child(self.line(&r.name, Some(note), &row_actions(r, false), next(), &t, cx));
            }
            for c in &s.allowed {
                let acts = [(ReadAccessChange::Remove, c.key.as_str()), (ReadAccessChange::Block, c.key.as_str())];
                allowed = allowed.child(self.line(&c.name, Some(tr("Always allowed").to_string()), &acts, next(), &t, cx));
            }
            for r in &s.denied {
                let note = if r.held {
                    trf("Refused without a question during the pause, {0}", &[&minutes_left(r.minutes_left)])
                } else {
                    trf("Not allowed. No new question yet: {0}", &[&minutes_left(r.minutes_left)])
                };
                allowed = allowed.child(self.line(&r.name, Some(note), &row_actions(r, false), next(), &t, cx));
            }
        }

        let mut blocked = card(
            &t,
            "Blocked programs",
            "They are refused without a question, also in Recall Gate and as AI clients. Unblocking needs Windows Hello or your password.",
        );
        if locked || offline || (s.blocked.is_empty() && s.blocked_now.is_empty()) {
            if !locked && !offline {
                blocked = blocked.child(row(&t).child(caption(tr("No programs blocked.")).text_color(t.text_secondary)));
            }
        } else {
            for c in &s.blocked {
                blocked = blocked.child(self.line(&c.name, None, &[(ReadAccessChange::Unblock, c.key.as_str())], next(), &t, cx));
            }
            for b in &s.blocked_now {
                let note = tr("Blocked until this program closes.").to_string();
                blocked = blocked.child(self.line(&b.name, Some(note), &[(ReadAccessChange::Unblock, b.id.as_str())], next(), &t, cx));
            }
        }

        v_flex()
            .w_full()
            .gap(px(4.0))
            .when_some(self.error.clone().or_else(|| self.load_error.clone()), |d, e| d.child(dialog_error(e, &t)))
            .child(allowed)
            .child(blocked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lasting_approval_is_offered_only_when_the_agent_can_give_one() {
        let _why = br_testwhy::why!("0.8.0 D-26 verified 2026-12-24: a program without a checked identity can be blocked but not allowed for good; without canAllow the page offers no Always allow, and a waiting program can only be allowed or blocked");
        let state: ReadAccessState = serde_json::from_str(
            r#"{"temporary":[{"id":"r1","name":"a","minutesLeft":3,"mcp":false,"canBlock":true}],
                "denied":[{"id":"r2","name":"b","minutesLeft":3,"mcp":false,"canBlock":true,"canAllow":true}],
                "waiting":[{"id":"r3","name":"d","minutesLeft":0,"mcp":false,"canBlock":true,"canAllow":true,"held":false}],
                "pausedMinutes":4,"heldMore":2}"#,
        )
        .unwrap();
        let kinds = |r: &ReadAccessRow| row_actions(r, false).into_iter().map(|(c, _)| c).collect::<Vec<_>>();
        assert_eq!(vec![ReadAccessChange::End, ReadAccessChange::Block], kinds(&state.temporary[0]));
        assert_eq!(
            vec![ReadAccessChange::Allow, ReadAccessChange::End, ReadAccessChange::Block],
            kinds(&state.denied[0])
        );
        let waiting: Vec<_> = row_actions(&state.waiting[0], true).into_iter().map(|(c, _)| c).collect();
        assert_eq!(vec![ReadAccessChange::Allow, ReadAccessChange::Block], waiting, "end does not work on an open question");
        assert_eq!((4, 2), (state.paused_minutes, state.held_more));
    }
}
