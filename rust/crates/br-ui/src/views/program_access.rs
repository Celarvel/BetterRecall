// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Programs that may read the history, that wait for an answer, or that are blocked: two cards on Settings > IPC and MCP, one list on the page AI assistants.

use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _,
    AnyElement, Context, Div, IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, dialog_error, fluent_card};
use crate::fluent::icons::{CHECKMARK_GLYPH, DISMISS, HISTORY, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption};
use crate::i18n::{tr, trf, trn};
use crate::mock::{AgentApi, AgentError, AgentErrorKind, ReadAccessChange, ReadAccessRow, ReadAccessState, friendly_error_text};
use crate::views::bypass::row;
use crate::views::detail_pane::breakable;
use crate::views::presence::{PresenceCall, PresencePrompt};

const GLYPH_BLOCKED: &str = "\u{E733}";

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

    fn pause_row(&self, s: &ReadAccessState, t: &FluentTheme, first: bool, cx: &mut Context<Self>) -> AnyElement {
        row(t)
            .flex_wrap()
            .when(first, |d| d.border_t_0())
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

    fn buttons(&self, e: &Entry, slot: usize, usable: impl Fn(ReadAccessChange) -> bool, cx: &mut Context<Self>) -> Div {
        let mut buttons = h_flex().gap(px(8.0)).flex_wrap().flex_shrink_0();
        for (n, &change) in e.acts.iter().enumerate() {
            let id = e.id.clone();
            let label = change_label(change);
            buttons = buttons.child(
                FluentButton::new(("program-access-act", slot * 4 + n))
                    .label(label)
                    .min_w(px(88.0))
                    .accessible_name(format!("{}: {label}", e.name))
                    .disabled(self.busy || !usable(change))
                    .on_click(cx.listener(move |this, _, window, cx| this.change(change, id.clone(), window, cx))),
            );
        }
        buttons
    }

    fn message(&self, nothing: bool) -> Option<&'static str> {
        if self.agent.connection_state() != AgentErrorKind::None {
            Some(tr("BetterRecall is not running"))
        } else if self.agent.status().locked {
            Some(tr("Unlock BetterRecall to see the programs."))
        } else {
            nothing.then(|| tr("No programs yet. A program shows up here after its first question."))
        }
    }

    pub fn render_list(&mut self, off: bool, cx: &mut Context<Self>) -> ProgramList {
        self.keep_fresh(cx);
        let t = FluentTheme::of(cx);
        let s = self.state.clone();
        let hidden = self.message(false).is_some();
        let mut rows = Vec::new();
        if !hidden {
            if s.paused_minutes > 0 && !off {
                rows.push(self.pause_row(&s, &t, true, cx));
            }
            for (slot, mut e) in entries(&s).into_iter().enumerate() {
                if e.kind == EntryKind::Allowed {
                    e.acts.retain(|c| *c != ReadAccessChange::Block);
                    e.note = Some(tr("Reads without asking").to_string());
                } else if e.kind == EntryKind::Blocked && e.note.is_none() {
                    e.note = Some(tr("Blocked").to_string());
                }
                let glyph = match e.kind {
                    EntryKind::Allowed => CHECKMARK_GLYPH,
                    EntryKind::Temporary | EntryKind::Waiting => HISTORY,
                    EntryKind::Denied => DISMISS,
                    EntryKind::Blocked => GLYPH_BLOCKED,
                };
                let ends = matches!(e.kind, EntryKind::Allowed | EntryKind::Temporary);
                let usable = move |c| !off || (ends && matches!(c, ReadAccessChange::Remove | ReadAccessChange::End));
                let buttons = self.buttons(&e, slot, usable, cx);
                rows.push(list_row(&t, rows.is_empty(), off && !ends, Some(glyph), &e.name, e.note, buttons).into_any_element());
            }
        }
        ProgramList {
            message: self.message(rows.is_empty()),
            rows,
            error: self.error.clone().or_else(|| self.load_error.clone()),
        }
    }
}

pub struct ProgramList {
    pub rows: Vec<AnyElement>,
    pub message: Option<&'static str>,
    pub error: Option<String>,
}

pub(crate) fn list_row(
    t: &FluentTheme,
    first: bool,
    off: bool,
    glyph: Option<&'static str>,
    name: &str,
    note: Option<String>,
    right: impl IntoElement,
) -> Div {
    let (main, second) = if off { (t.text_disabled, t.text_disabled) } else { (t.text_primary, t.text_secondary) };
    row(t)
        .flex_wrap()
        .when(first, |d| d.border_t_0())
        .child(
            h_flex()
                .flex_1()
                .min_w(px(180.0))
                .gap(px(12.0))
                .when_some(glyph, |d, g| d.child(glyph_icon(g, 16.0).flex_none().text_color(main)))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(body(breakable(name)).text_color(main))
                        .when_some(note, |d, n| d.child(caption(breakable(&n)).text_color(second))),
                ),
        )
        .child(right)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Waiting,
    Temporary,
    Allowed,
    Denied,
    Blocked,
}

struct Entry {
    kind: EntryKind,
    id: String,
    name: String,
    note: Option<String>,
    acts: Vec<ReadAccessChange>,
}

fn entries(s: &ReadAccessState) -> Vec<Entry> {
    let of_row = |kind, r: &ReadAccessRow, note: String| Entry {
        kind,
        id: r.id.clone(),
        name: r.name.clone(),
        note: Some(note),
        acts: row_actions(r, kind == EntryKind::Waiting),
    };
    let mut out = Vec::new();
    out.extend(s.waiting.iter().map(|r| of_row(EntryKind::Waiting, r, tr("Waits for your answer.").to_string())));
    out.extend(s.temporary.iter().map(|r| of_row(EntryKind::Temporary, r, trf("Allowed, {0}", &[&minutes_left(r.minutes_left)]))));
    out.extend(s.allowed.iter().map(|c| Entry {
        kind: EntryKind::Allowed,
        id: c.key.clone(),
        name: c.name.clone(),
        note: Some(tr("Always allowed").to_string()),
        acts: vec![ReadAccessChange::Remove, ReadAccessChange::Block],
    }));
    out.extend(s.denied.iter().map(|r| {
        let left = minutes_left(r.minutes_left);
        let note = if r.held {
            trf("Refused without a question during the pause, {0}", &[&left])
        } else {
            trf("Not allowed. No new question yet: {0}", &[&left])
        };
        of_row(EntryKind::Denied, r, note)
    }));
    let blocked = |id: &str, name: &str, note| Entry {
        kind: EntryKind::Blocked,
        id: id.to_string(),
        name: name.to_string(),
        note,
        acts: vec![ReadAccessChange::Unblock],
    };
    out.extend(s.blocked.iter().map(|c| blocked(&c.key, &c.name, None)));
    out.extend(s.blocked_now.iter().map(|b| blocked(&b.id, &b.name, Some(tr("Blocked until this program closes.").to_string()))));
    out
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

fn row_actions(r: &ReadAccessRow, waiting: bool) -> Vec<ReadAccessChange> {
    let mut out = Vec::new();
    if r.can_allow {
        out.push(ReadAccessChange::Allow);
    }
    if !waiting {
        out.push(ReadAccessChange::End);
    }
    if r.can_block {
        out.push(ReadAccessChange::Block);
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
        let s = self.state.clone();
        let hidden = self.message(false).is_some();

        let mut allowed = card(
            &t,
            "Programs that may read your history",
            "Other programs ask before they search or read what BetterRecall saved. This holds for scripts, the command line, the localhost API and AI clients.",
        );
        let mut blocked = card(
            &t,
            "Blocked programs",
            "They are refused without a question, also in Recall Gate and as AI clients. Unblocking needs Windows Hello or your password.",
        );
        if s.paused_minutes > 0 && !hidden {
            allowed = allowed.child(self.pause_row(&s, &t, false, cx));
        }
        let all = if hidden { Vec::new() } else { entries(&s) };
        let none_blocked = !all.iter().any(|e| e.kind == EntryKind::Blocked);
        let nothing = s.paused_minutes == 0 && all.iter().all(|e| e.kind == EntryKind::Blocked);
        if let Some(text) = self.message(nothing) {
            allowed = allowed.child(row(&t).child(caption(text).text_color(t.text_secondary)));
        }
        for (slot, e) in all.into_iter().enumerate() {
            let buttons = self.buttons(&e, slot, |_| true, cx);
            let line = list_row(&t, false, false, None, &e.name, e.note, buttons);
            if e.kind == EntryKind::Blocked {
                blocked = blocked.child(line);
            } else {
                allowed = allowed.child(line);
            }
        }
        if none_blocked && !hidden {
            blocked = blocked.child(row(&t).child(caption(tr("No programs blocked.")).text_color(t.text_secondary)));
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
        let kinds = |r: &ReadAccessRow| row_actions(r, false);
        assert_eq!(vec![ReadAccessChange::End, ReadAccessChange::Block], kinds(&state.temporary[0]));
        assert_eq!(
            vec![ReadAccessChange::Allow, ReadAccessChange::End, ReadAccessChange::Block],
            kinds(&state.denied[0])
        );
        let waiting = row_actions(&state.waiting[0], true);
        assert_eq!(vec![ReadAccessChange::Allow, ReadAccessChange::Block], waiting, "end does not work on an open question");
        assert_eq!((4, 2), (state.paused_minutes, state.held_more));
    }
}
