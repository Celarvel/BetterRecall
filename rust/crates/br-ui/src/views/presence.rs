// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Shared `confirm-presence` (Windows Hello / unlock password) retry helper used by Settings
//! and About pages so privacy-weakening saves follow one flow without duplicating UI or logic.

use std::any::Any;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use br_core::{CancelSource, CancelToken};
use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    input::{InputEvent, InputState},
    v_flex,
};

use crate::fluent::controls::{DialogHandler, render_content_dialog_async, render_fluent_text_box};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::body;
use crate::i18n::tr;
use crate::mock::{
    AgentApi, AgentError, AgentErrors, EffectiveUnlockMode, effective_unlock_mode, friendly_error_text,
};
use crate::views::bypass::error_is_one_of;

pub const PRESENCE_CANCEL_TEXT: &str =
    "Not saved: lowering privacy protection needs you to confirm it is you.";
pub const PRESENCE_QUESTION_TEXT: &str = "Lowering privacy protection needs your unlock password.";

// PRIVACY: A closed dialog cancels its action; every call that follows a presence check tests its ticket first.
#[derive(Clone, Default)]
pub struct DialogEpoch(Arc<AtomicU64>, Arc<Mutex<CancelSource>>);

#[derive(Clone)]
pub struct DialogTicket {
    epoch: DialogEpoch,
    at: u64,
    cancel: CancelToken,
}

impl DialogEpoch {
    pub fn ticket(&self) -> DialogTicket {
        let source = self.1.lock().unwrap_or_else(|e| e.into_inner());
        DialogTicket {
            epoch: self.clone(),
            at: self.0.load(Ordering::SeqCst),
            cancel: source.token(),
        }
    }

    pub fn close(&self) {
        let ended = {
            let mut source = self.1.lock().unwrap_or_else(|e| e.into_inner());
            self.0.fetch_add(1, Ordering::SeqCst);
            std::mem::take(&mut *source)
        };
        ended.cancel();
    }
}

impl DialogTicket {
    pub fn is_open(&self) -> bool {
        self.epoch.0.load(Ordering::SeqCst) == self.at
    }

    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }
}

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

pub fn escape_cancels(
    dialog: AnyElement,
    on_cancel: DialogHandler,
) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            if ev.keystroke.key == "escape" {
                on_cancel(&ClickEvent::default(), window, cx);
                cx.stop_propagation();
            }
        })
        .child(dialog)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_presence_password_dialog<V: 'static>(
    id: &'static str,
    input_id: &'static str,
    question: &'static str,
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
            body(tr(question))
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
            col.child(crate::fluent::controls::dialog_error(e, t))
        })
        .into_any_element();

    let on_cancel: DialogHandler = Rc::new(on_cancel);
    let cancel_click = on_cancel.clone();
    let dialog = render_content_dialog_async(
        id,
        tr("Confirm it is you"),
        body_el,
        tr("Continue"),
        tr("Cancel"),
        true,
        false,
        t,
        on_confirm,
        move |ev, window, cx| cancel_click(ev, window, cx),
    );
    escape_cancels(dialog, on_cancel)
}

pub type PresenceDone<V> = fn(&mut V, Result<(), String>, &mut Window, &mut Context<V>);

pub type PresenceCall = Arc<dyn Fn(&dyn AgentApi) -> Result<(), AgentError> + Send + Sync>;

struct Flight {
    sent: bool,
    wanted: bool,
}

#[derive(Default)]
pub struct LiveSwitches(HashMap<String, Flight>);

impl LiveSwitches {
    pub fn want(&mut self, key: &str, value: bool) -> bool {
        if let Some(f) = self.0.get_mut(key) {
            f.wanted = value;
            return false;
        }
        self.0.insert(key.to_string(), Flight { sent: value, wanted: value });
        true
    }

    pub fn ended(&mut self, key: &str) -> Option<bool> {
        let f = self.0.remove(key)?;
        if f.wanted == f.sent {
            return None;
        }
        self.want(key, f.wanted);
        Some(f.wanted)
    }

    fn drop_key(&mut self, key: &str) {
        self.0.remove(key);
    }

    pub fn shown(&self, key: &str, saved: bool) -> bool {
        self.0.get(key).map_or(saved, |f| f.wanted)
    }
}

// PRIVACY: whoever asked gets the answer. The dialog that confirms belongs to the page, the continuation to the one request.
struct Pending {
    switch: Option<String>,
    call: PresenceCall,
    done: Rc<dyn Any>,
}

impl Pending {
    fn new<V: 'static>(switch: Option<String>, call: PresenceCall, done: PresenceDone<V>) -> Self {
        Self { switch, call, done: Rc::new(done) }
    }
}

type Answer = (Rc<dyn Any>, Result<(), String>);

fn answers(pending: &[Pending], results: Vec<Result<(), String>>, same: impl Fn(&dyn Any, &dyn Any) -> bool) -> Vec<Answer> {
    let mut out: Vec<Answer> = Vec::new();
    for (p, res) in pending.iter().zip(results) {
        match out.iter_mut().find(|(d, _)| same(d.as_ref(), p.done.as_ref())) {
            Some((_, first)) if first.is_ok() => *first = res,
            Some(_) => {}
            None => out.push((p.done.clone(), res)),
        }
    }
    out.sort_by_key(|(_, res)| res.is_err());
    out
}

fn same_done<V: 'static>(a: &dyn Any, b: &dyn Any) -> bool {
    matches!((a.downcast_ref::<PresenceDone<V>>(), b.downcast_ref::<PresenceDone<V>>()), (Some(a), Some(b)) if std::ptr::fn_addr_eq(*a, *b))
}

fn tell<V: 'static>(answers: Vec<Answer>, view: &mut V, window: &mut Window, cx: &mut Context<V>) {
    for (done, res) in answers {
        if let Some(done) = done.downcast_ref::<PresenceDone<V>>() {
            done(view, res, window, cx);
        }
    }
}

pub struct PresencePrompt {
    input: Entity<InputState>,
    dialog: Option<Option<String>>,
    epoch: DialogEpoch,
    hello: bool,
    busy: bool,
    asking: usize,
    pending: Vec<Pending>,
    switches: LiveSwitches,
}

fn run_calls(agent: &dyn AgentApi, calls: &[PresenceCall]) -> Vec<Result<(), String>> {
    calls.iter().map(|call| call(agent).map_err(|e| e.message)).collect()
}

impl PresencePrompt {
    pub fn new<V: 'static>(window: &mut Window, cx: &mut Context<V>) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Unlock password")));
        Self {
            input,
            dialog: None,
            epoch: DialogEpoch::default(),
            hello: false,
            asking: 0,
            busy: false,
            pending: Vec::new(),
            switches: LiveSwitches::default(),
        }
    }

    pub fn switches(&self) -> &LiveSwitches {
        &self.switches
    }

    fn drop_pending(&mut self) -> Vec<Pending> {
        let dropped = std::mem::take(&mut self.pending);
        for key in dropped.iter().filter_map(|p| p.switch.as_ref()) {
            self.switches.drop_key(key);
        }
        dropped
    }

    fn refuse<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        done: PresenceDone<V>,
        why: String,
        view: &mut V,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let dropped = get(view).drop_pending();
        if dropped.is_empty() {
            return done(view, Err(why), window, cx);
        }
        let results = dropped.iter().map(|_| Err(why.clone())).collect();
        tell(answers(&dropped, results, same_done::<V>), view, window, cx);
    }

    pub fn is_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub fn is_waiting(&self) -> bool {
        self.hello || self.is_open() || self.asking > 0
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
            i.set_placeholder(tr("Unlock password"), window, cx);
            i.focus(window, cx);
        });
        self.dialog = Some(error);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_bool_with_presence<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        key: String,
        value: bool,
        done: PresenceDone<V>,
        window: &mut Window,
        cx: &mut Context<V>,
        view: &mut V,
    ) {
        if get(view).switches.want(&key, value) {
            Self::send_switch(get, agent, key, value, done, window, cx);
        }
        cx.notify();
    }

    fn send_switch<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        key: String,
        value: bool,
        done: PresenceDone<V>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let switch = Some(key.clone());
        let call: PresenceCall = Arc::new(move |agent| agent.set_bool_setting(&key, value).map(|_| ()));
        Self::run_pending(get, agent, Pending::new(switch, call, done), done, window, cx);
    }

    fn switch_ended<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        key: Option<String>,
        done: PresenceDone<V>,
        view: &mut V,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        if let Some(key) = key
            && let Some(next) = get(view).switches.ended(&key)
        {
            Self::send_switch(get, agent, key, next, done, window, cx);
        }
    }

    pub fn call_with_presence<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        call: PresenceCall,
        done: PresenceDone<V>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        Self::run_pending(get, agent, Pending::new(None, call, done), done, window, cx);
    }

    fn run_pending<V: 'static>(
        get: fn(&mut V) -> &mut PresencePrompt,
        agent: Arc<dyn AgentApi>,
        pending: Pending,
        done: PresenceDone<V>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(ticket) = weak.update(cx, |this, _| {
                let p = get(this);
                p.asking += 1;
                p.epoch.ticket()
            }) else {
                return;
            };
            let res = cx
                .background_spawn({
                    let agent = agent.clone();
                    let call = pending.call.clone();
                    async move { call(agent.as_ref()) }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                get(this).asking -= 1;
                match res {
                    // PRIVACY: the page was left or BetterRecall was locked before the agent answered, so nothing opens any more.
                    Err(e) if AgentErrors::is_presence_required(&e.message) && !ticket.is_open() => {
                        done(this, Err(tr(PRESENCE_CANCEL_TEXT).to_string()), window, cx);
                        Self::switch_ended(get, agent, pending.switch, done, this, window, cx);
                    }
                    // PRIVACY: Hold privacy-weakening writes pending until presence is confirmed via Hello or password.
                    Err(e) if AgentErrors::is_presence_required(&e.message) => {
                        let p = get(this);
                        p.pending.push(pending);
                        if !p.hello && p.dialog.is_none() {
                            Self::confirm(get, agent, done, this, window, cx);
                        }
                    }
                    res => {
                        done(this, res.map_err(|e| e.message), window, cx);
                        Self::switch_ended(get, agent, pending.switch, done, this, window, cx);
                    }
                }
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
        let p = get(view);
        p.hello = true;
        let ticket = p.epoch.ticket();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn({
                    let agent = agent.clone();
                    let ticket = ticket.clone();
                    async move { agent.confirm_presence_until(None, ticket.cancel_token()) }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                // PRIVACY: a Windows Hello check that ends after the change was cancelled confirms nothing.
                if !ticket.is_open() {
                    return;
                }
                get(this).hello = false;
                match classify_hello_presence(res, agent.password_status().set) {
                    HelloPresenceOutcome::Confirmed => Self::retry(get, agent, done, window, cx),
                    HelloPresenceOutcome::FallbackToPassword => {
                        get(this).open_dialog(None, window, cx);
                        cx.notify();
                    }
                    HelloPresenceOutcome::Cancelled(detail) => {
                        let why = detail.unwrap_or_else(|| tr(PRESENCE_CANCEL_TEXT).to_string());
                        Self::refuse(get, done, why, this, window, cx);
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
                .update(cx, |this, _| std::mem::take(&mut get(this).pending))
                .unwrap_or_default();
            if pending.is_empty() {
                return;
            }
            let calls: Vec<PresenceCall> = pending.iter().map(|p| p.call.clone()).collect();
            let res = cx
                .background_spawn({
                    let agent = agent.clone();
                    async move { run_calls(agent.as_ref(), &calls) }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                tell(answers(&pending, res, same_done::<V>), this, window, cx);
                for p in pending {
                    let done = p.done.downcast_ref::<PresenceDone<V>>().copied().unwrap_or(done);
                    Self::switch_ended(get, agent.clone(), p.switch, done, this, window, cx);
                }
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
        let ticket = p.epoch.ticket();
        // PRIVACY: Clear the password field before confirming presence so the secret does not remain in UI state.
        p.input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        cx.notify();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn({
                    let agent = agent.clone();
                    let ticket = ticket.clone();
                    async move { agent.confirm_presence_until(Some(&pass), ticket.cancel_token()) }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !ticket.is_open() {
                    return;
                }
                let p = get(this);
                p.busy = false;
                match res {
                    Ok(()) => {
                        p.dialog = None;
                        Self::retry(get, agent, done, window, cx);
                    }
                    Err(e) => p.open_dialog(Some(friendly_error_text(e.kind, Some(&e.message))), window, cx),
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
        p.epoch.close();
        if !p.hello && p.dialog.is_none() && p.pending.is_empty() && p.asking > 0 {
            return;
        }
        p.dialog = None;
        p.hello = false;
        p.busy = false;
        Self::refuse(get, done, tr(PRESENCE_CANCEL_TEXT).to_string(), view, window, cx);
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
        self.render_asking(PRESENCE_QUESTION_TEXT, id, input_id, get, agent, done, t, window, cx)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_asking<V: 'static>(
        &self,
        question: &'static str,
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
            question,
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
pub use testing::through_password;

#[cfg(test)]
mod testing {
    use super::*;

    pub fn through_password<V: 'static>(agent: &dyn AgentApi, call: PresenceCall, done: PresenceDone<V>) -> (PresenceDone<V>, Result<(), String>) {
        let first = call(agent).expect_err("nobody was asked yet").message;
        assert!(AgentErrors::is_presence_required(&first), "{first}");
        assert_eq!(decide_presence_start(agent), PresenceStart::NeedsPassword);
        let waiting = [Pending::new(None, call.clone(), done)];
        agent.confirm_presence(Some("made-up")).unwrap();
        let mut told = answers(&waiting, run_calls(agent, &[call]), same_done::<V>);
        assert_eq!(told.len(), 1);
        let (done, res) = told.remove(0);
        (*done.downcast_ref::<PresenceDone<V>>().expect("the continuation of this view"), res)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{AgentErrorKind, MockAgent, MockOptions};

    #[test]
    fn a_closed_dialog_ends_only_the_tickets_given_before_s20_h7() {
        let _why = br_testwhy::why!("s20 H7: a password check that finished after Cancel still applied the change or opened the dialog again; every opened dialog has a ticket that Cancel ends");
        let epoch = DialogEpoch::default();
        let first = epoch.ticket();
        assert!(first.is_open() && first.clone().is_open());
        assert!(!first.cancel_token().is_cancelled());
        epoch.close();
        let second = epoch.ticket();
        assert!(first.cancel_token().is_cancelled(), "UI-5: the check of a closed dialog is stopped");
        assert!(!second.cancel_token().is_cancelled());
        assert!(!first.is_open());
        assert!(second.is_open());
    }

    #[test]
    fn quick_clicks_keep_one_call_and_the_last_value_h37() {
        let _why = br_testwhy::why!("H37 a quick double click on a live switch sent two calls that could end in the wrong order; one call is in flight and only the last wanted value is sent after it");
        let mut s = LiveSwitches::default();
        assert!(!s.shown("audio.mic", false));
        assert!(s.want("audio.mic", true));
        assert!(!s.want("audio.mic", false));
        assert!(!s.shown("audio.mic", true), "the switch shows the last click");
        assert!(s.want("audio.system", true), "each switch has its own call");
        assert_eq!(s.ended("audio.mic"), Some(false));
        assert!(!s.want("audio.mic", true) && !s.want("audio.mic", false));
        assert_eq!(s.ended("audio.mic"), None, "back at the sent value: nothing more to send");
        assert!(s.shown("audio.mic", true), "then the saved value counts");
        s.drop_key("audio.system");
        assert!(!s.shown("audio.system", false));
    }

    #[test]
    fn two_switches_waiting_for_one_check_are_both_applied_s20_d15() {
        let _why = br_testwhy::why!("s20 D15 (in H7): a second Home switch replaced the first one that waited for Windows Hello, so the first was dropped without a word; both wait and both run");
        let agent = MockAgent::new(MockOptions::default());
        agent.confirm_presence(None).unwrap();
        let set = |key: &'static str| -> PresenceCall {
            Arc::new(move |a| a.set_bool_setting(key, true).map(|_| ()))
        };
        let fail: PresenceCall = Arc::new(|_| Err(AgentError::server("no")));
        assert_eq!(run_calls(&agent, &[set("audio.mic"), set("audio.system")]), [Ok(()), Ok(())]);
        assert!(agent.settings().audio.mic && agent.settings().audio.system);
        assert_eq!(run_calls(&agent, &[fail, set("ui.searchAlwaysOnTop")]), [Err("no".to_string()), Ok(())]);
    }

    #[test]
    fn each_request_that_waits_gets_its_own_answer_f4() {
        let _why = br_testwhy::why!("F4 gate on the Optiplex: after the unlock password the answer went to the page and not to the request, so an opened backup was never shown; each request keeps its continuation");
        fn page(_: &mut u8, _: Result<(), String>, _: &mut Window, cx: &mut Context<u8>) {
            cx.notify();
        }
        fn dialog(v: &mut u8, _: Result<(), String>, _: &mut Window, _: &mut Context<u8>) {
            *v = 1;
        }
        let call: PresenceCall = Arc::new(|_| Ok(()));
        let wait = |done: PresenceDone<u8>| Pending::new(None, call.clone(), done);
        let waiting = [wait(dialog), wait(page), wait(page), wait(page)];
        let no = |s: &str| Err(s.to_string());
        let told = answers(&waiting, vec![no("wrong"), Ok(()), no("first"), no("second")], same_done::<u8>);
        let is = |i: usize, done: PresenceDone<u8>| same_done::<u8>(told[i].0.as_ref(), &done);
        assert_eq!(told.len(), 2);
        assert!(is(0, dialog) && told[0].1 == no("wrong"));
        assert!(is(1, page) && told[1].1 == no("first"));
        let told = answers(&waiting[..2], vec![no("wrong"), Ok(())], same_done::<u8>);
        assert!(told[0].1.is_ok() && told[1].1.is_err(), "a success does not cover an error");
    }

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
