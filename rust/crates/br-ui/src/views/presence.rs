// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Shared `confirm-presence` (Windows Hello / unlock password) retry helper used by Settings
//! and About pages so privacy-weakening saves follow one flow without duplicating UI or logic.

use std::sync::Arc;

use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, IntoElement, ParentElement as _, Styled as _,
    Subscription, Window, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    input::{InputEvent, InputState},
    v_flex,
};

use crate::fluent::controls::{render_content_dialog_async, render_fluent_text_box};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption};
use crate::i18n::tr;
use crate::mock::{
    AgentApi, AgentError, AgentErrors, EffectiveUnlockMode, effective_unlock_mode, friendly_error_text,
};
use crate::views::bypass::error_is_one_of;

pub const PRESENCE_CANCEL_TEXT: &str =
    "Not saved: lowering privacy protection needs you to confirm it is you.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresenceStart {
    NeedsPassword,
    RunHello,
}

pub fn decide_presence_start(agent: &dyn AgentApi) -> PresenceStart {
    if effective_unlock_mode(agent) == EffectiveUnlockMode::Password {
        PresenceStart::NeedsPassword
    } else {
        PresenceStart::RunHello
    }
}

pub enum HelloPresenceOutcome {
    Confirmed,
    FallbackToPassword,
    Cancelled(Option<String>),
}

// PRIVACY: Fail closed on Hello errors; only fall back to password when Hello is missing and a password is set.
pub fn classify_hello_presence(
    res: Result<(), AgentError>,
    password_set: bool,
) -> HelloPresenceOutcome {
    match res {
        Ok(()) => HelloPresenceOutcome::Confirmed,
        Err(e) if error_is_one_of(&e.message, &[AgentErrors::HELLO_MISSING]) && password_set => {
            HelloPresenceOutcome::FallbackToPassword
        }
        Err(e) if error_is_one_of(&e.message, &[AgentErrors::UNLOCK_CANCELLED]) => {
            HelloPresenceOutcome::Cancelled(None)
        }
        Err(e) => HelloPresenceOutcome::Cancelled(Some(friendly_error_text(e.kind, Some(&e.message)))),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_presence_password_dialog<V: 'static>(
    id: &'static str,
    input_id: &'static str,
    input: &Entity<InputState>,
    error: Option<String>,
    t: &FluentTheme,
    on_confirm: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    on_cancel: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    window: &Window,
    cx: &mut Context<V>,
) -> AnyElement {
    let body_el = v_flex()
        .min_w(px(320.0))
        .gap(px(8.0))
        .child(
            body(tr("Lowering privacy protection needs your unlock password."))
                .text_color(t.text_primary),
        )
        .child(render_fluent_text_box(
            input_id,
            input,
            false,
            true,
            None,
            window,
            cx,
        ))
        .when_some(error, |col, e| {
            col.child(caption(e).text_color(t.system_critical))
        })
        .into_any_element();

    render_content_dialog_async(
        id,
        tr("Confirm it is you"),
        body_el,
        tr("Continue"),
        tr("Cancel"),
        true,
        false,
        t,
        on_confirm,
        on_cancel,
    )
}

pub type PresenceDone<V> = fn(&mut V, Result<(), String>, &mut Window, &mut Context<V>);

pub type PresenceCall = Arc<dyn Fn(&dyn AgentApi) -> Result<(), AgentError> + Send + Sync>;

pub struct PresencePrompt {
    input: Entity<InputState>,
    dialog: Option<Option<String>>,
    busy: bool,
    pending: Option<PresenceCall>,
}

impl PresencePrompt {
    pub fn new<V: 'static>(window: &mut Window, cx: &mut Context<V>) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Unlock password")));
        Self {
            input,
            dialog: None,
            busy: false,
            pending: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub fn subscribe_enter<V: 'static>(
        &self,
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        done: PresenceDone<V>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Subscription {
        cx.subscribe_in(&self.input, window, move |this, _state, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) && get(this).is_open() {
                Self::submit(get, agent.clone(), done, window, cx, this);
            }
        })
    }

    fn open_dialog<V: 'static>(&mut self, error: Option<String>, window: &mut Window, cx: &mut Context<V>) {
        self.input.update(cx, |i, cx| {
            i.set_value(String::new(), window, cx);
            i.focus(window, cx);
        });
        self.dialog = Some(error);
    }

    pub fn set_bool_with_presence<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        key: String,
        value: bool,
        done: PresenceDone<V>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let call: PresenceCall = Arc::new(move |agent| agent.set_bool_setting(&key, value).map(|_| ()));
        Self::call_with_presence(get, agent, call, done, window, cx);
    }

    pub fn call_with_presence<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        call: PresenceCall,
        done: PresenceDone<V>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn({
                    let agent = agent.clone();
                    let call = call.clone();
                    async move { call(agent.as_ref()) }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| match res {
                Ok(()) => done(this, Ok(()), window, cx),
                // PRIVACY: Hold privacy-weakening writes pending until presence is confirmed via Hello or password.
                Err(e) if AgentErrors::is_presence_required(&e.message) => {
                    get(this).pending = Some(call);
                    Self::confirm(get, agent, done, this, window, cx);
                }
                Err(e) => done(this, Err(e.message), window, cx),
            });
        })
        .detach();
    }

    fn confirm<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        done: PresenceDone<V>,
        view: &mut V,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        if decide_presence_start(agent.as_ref()) == PresenceStart::NeedsPassword {
            get(view).open_dialog(None, window, cx);
            cx.notify();
            return;
        }
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn({
                    let agent = agent.clone();
                    async move { agent.confirm_presence(None) }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                match classify_hello_presence(res, agent.password_status().set) {
                    HelloPresenceOutcome::Confirmed => Self::retry(get, agent, done, window, cx),
                    HelloPresenceOutcome::FallbackToPassword => {
                        get(this).open_dialog(None, window, cx);
                        cx.notify();
                    }
                    HelloPresenceOutcome::Cancelled(detail) => {
                        get(this).pending = None;
                        done(this, Err(detail.unwrap_or_else(|| tr(PRESENCE_CANCEL_TEXT).to_string())), window, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn retry<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        done: PresenceDone<V>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        cx.spawn_in(window, async move |weak, cx| {
            let pending = weak
                .update(cx, |this, _| get(this).pending.take())
                .ok()
                .flatten();
            let Some(call) = pending else {
                return;
            };
            let res = cx
                .background_spawn(async move { call(agent.as_ref()) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                done(this, res.map_err(|e| e.message), window, cx);
            });
        })
        .detach();
    }

    pub fn submit<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        done: PresenceDone<V>,
        window: &mut Window,
        cx: &mut Context<V>,
        view: &mut V,
    ) {
        let p = get(view);
        let pass = p.input.read(cx).value().to_string();
        if pass.is_empty() || p.busy {
            return;
        }
        p.busy = true;
        // PRIVACY: Clear the password field before confirming presence so the secret does not remain in UI state.
        p.input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        cx.notify();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn({
                    let agent = agent.clone();
                    async move { agent.confirm_presence(Some(&pass)) }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                let p = get(this);
                p.busy = false;
                match res {
                    Ok(()) => {
                        p.dialog = None;
                        Self::retry(get, agent, done, window, cx);
                    }
                    Err(e) => p.dialog = Some(Some(friendly_error_text(e.kind, Some(&e.message)))),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // PRIVACY: Fail closed on cancel by wiping the password field and discarding the pending privacy change.
    pub fn cancel<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        done: PresenceDone<V>,
        window: &mut Window,
        cx: &mut Context<V>,
        view: &mut V,
    ) {
        let p = get(view);
        p.input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        p.dialog = None;
        p.pending = None;
        done(view, Err(tr(PRESENCE_CANCEL_TEXT).to_string()), window, cx);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render<V: 'static>(
        &self,
        id: &'static str,
        input_id: &'static str,
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        done: PresenceDone<V>,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<V>,
    ) -> Option<AnyElement> {
        let error = self.dialog.clone()?;
        Some(render_presence_password_dialog(
            id,
            input_id,
            &self.input,
            error,
            t,
            cx.listener(move |this, _, window, cx| {
                Self::submit(get, agent.clone(), done, window, cx, this);
            }),
            cx.listener(move |this, _, window, cx| {
                Self::cancel(get, done, window, cx, this);
            }),
            window,
            cx,
        ))
    }
}

#[cfg(test)]
pub fn run_with_presence_retry<T>(
    mut save: impl FnMut() -> Result<T, AgentError>,
    confirm: impl FnOnce() -> Result<(), AgentError>,
) -> Result<T, (AgentError, bool)> {
    match save() {
        Ok(val) => Ok(val),
        Err(err) if AgentErrors::is_presence_required(&err.message) => match confirm() {
            Ok(()) => save().map_err(|e| (e, false)),
            Err(e) => Err((e, true)),
        },
        Err(err) => Err((err, false)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::AgentErrorKind;

    #[test]
    fn hello_failure_keeps_its_reason_but_a_cancel_does_not_s19_c07() {
        let _why = br_testwhy::why!("S19-C-07: every Hello error except HELLO_MISSING showed the generic cancel text; Cancelled now carries the friendly error unless the user cancelled");
        let err = |kind, m: &str| Err(AgentError { kind, message: m.to_string() });
        assert!(matches!(
            classify_hello_presence(err(AgentErrorKind::Server, AgentErrors::UNLOCK_CANCELLED), true),
            HelloPresenceOutcome::Cancelled(None)
        ));
        assert!(matches!(
            classify_hello_presence(err(AgentErrorKind::NotRunning, "x"), false),
            HelloPresenceOutcome::Cancelled(Some(_))
        ));
        assert!(matches!(
            classify_hello_presence(err(AgentErrorKind::Server, AgentErrors::HELLO_MISSING), true),
            HelloPresenceOutcome::FallbackToPassword
        ));
        assert!(matches!(classify_hello_presence(Ok(()), false), HelloPresenceOutcome::Confirmed));
    }
}
