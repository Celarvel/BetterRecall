// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `UnlockPanel.xaml(.cs)` port — shared between `MainShell` (over data pages
//! when locked or when Unlock is clicked) and `LauncherWindow` (leaving Close uncovered, S8-9).

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::v_flex;

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{
    FluentButton, FluentHyperlinkButton, FluentInfoBar, InfoBarSeverity, render_fluent_text_box,
};
use crate::fluent::icons::{LOCK, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption, subtitle};
use crate::i18n::tr;
use crate::mock::{AgentApi, EffectiveUnlockMode, effective_unlock_mode};

pub type UnlockCallback = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrField {
    Panel,
    Code,
    New,
    Confirm,
    Secret,
}

fn error_field(msg: &str) -> ErrField {
    error_field_in(msg, tr)
}

fn error_field_in<'a>(msg: &str, tr: impl Fn(&'static str) -> &'a str) -> ErrField {
    let is = |en: &'static str| msg == en || msg == tr(en);
    if is("Enter your recovery code.")
        || is("Wrong recovery code.")
        || is("This code belongs to an earlier history.")
        || msg.to_ascii_lowercase().contains("recovery code") {
        ErrField::Code
    } else if is("The new passwords do not match.") {
        ErrField::Confirm
    } else if is("The password must be 6 to 256 characters.") {
        ErrField::New
    } else {
        ErrField::Panel
    }
}

const LOCK_ICON_MIN_H: f32 = 560.0;

pub fn panel_top(viewport_h: f32) -> f32 {
    (viewport_h * 0.18).clamp(24.0, 160.0)
}

fn body_line(mode: EffectiveUnlockMode, hello_missing: bool) -> &'static str {
    match mode {
        EffectiveUnlockMode::Password => {
            "Enter your unlock password to search and view your history."
        }
        EffectiveUnlockMode::Passphrase => {
            "Enter your BetterRecall passphrase to open your history."
        }
        EffectiveUnlockMode::NewPassphrase if hello_missing => {
            "Choose a new passphrase for your history."
        }
        EffectiveUnlockMode::NewPassphrase => {
            "Choose a new passphrase for your history. Windows Hello confirms it is you."
        }
        EffectiveUnlockMode::Hello if hello_missing => {
            "Windows Hello is not set up on this PC. Set an unlock password to open your history."
        }
        EffectiveUnlockMode::Hello => "Unlock with Windows Hello to search and view your history.",
    }
}

fn secret_hint(mode: EffectiveUnlockMode) -> &'static str {
    match mode {
        EffectiveUnlockMode::Password => "Unlock password",
        EffectiveUnlockMode::NewPassphrase => "New passphrase",
        _ => "Passphrase",
    }
}

const CODE_TEXT: &str = "Type the recovery code you saved to open your history. The forgotten passphrase stays until you change it: right after this, set Key protection to Automatic in Settings > Privacy & Security > Security.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodeOffer {
    Hidden,
    Link,
    NoCode,
}

fn code_offer(mode: EffectiveUnlockMode, code_set: Option<bool>) -> CodeOffer {
    match (mode, code_set) {
        (EffectiveUnlockMode::Passphrase, Some(true)) => CodeOffer::Link,
        (EffectiveUnlockMode::Passphrase, Some(false)) => CodeOffer::NoCode,
        _ => CodeOffer::Hidden,
    }
}

pub struct UnlockPanelView {
    agent: Arc<dyn AgentApi>,
    pass_input: Entity<InputState>,
    pass_confirm_input: Entity<InputState>,
    new_input: Entity<InputState>,
    confirm_input: Entity<InputState>,
    code_input: Entity<InputState>,
    reset_open: bool,
    code_open: bool,
    recovery_set: Option<bool>,
    error: Option<String>,
    err_field: ErrField,
    busy: bool,
    last_mode: Option<EffectiveUnlockMode>,
    mode_watch: bool,
    drawn: bool,
    last_lang: &'static str,
    on_unlocked: UnlockCallback,
    on_wipe_requested: Option<UnlockCallback>,
    focus_handle: FocusHandle,
    page_scroll: gpui::ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

const MODE_WATCH_EVERY: std::time::Duration = std::time::Duration::from_secs(3);

fn follows_mode(last: Option<EffectiveUnlockMode>, now: EffectiveUnlockMode, error_shown: bool) -> bool {
    last != Some(now) && (!error_shown || last == Some(EffectiveUnlockMode::NewPassphrase))
}

impl UnlockPanelView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        on_unlocked: UnlockCallback,
        on_wipe_requested: Option<UnlockCallback>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("Passphrase"))
        });
        let sub = cx.subscribe_in(&pass_input, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.submit_password(window, cx);
            }
        });
        let pass_confirm_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("New passphrase again"))
        });
        let sub_pass_confirm = cx.subscribe_in(
            &pass_confirm_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.submit_password(window, cx);
                }
            },
        );
        let new_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("New password"))
        });
        let confirm_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("Confirm new password"))
        });
        let code_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Recovery code")));
        let sub_confirm = cx.subscribe_in(
            &confirm_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.submit_new_password(window, cx);
                }
            },
        );
        let sub_code = cx.subscribe_in(&code_input, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev
                && this.code_open
            {
                this.submit_code(window, cx);
            }
        });
        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut view = Self {
            agent,
            pass_input,
            pass_confirm_input,
            new_input,
            confirm_input,
            code_input,
            reset_open: false,
            code_open: false,
            recovery_set: None,
            error: None,
            err_field: ErrField::Panel,
            busy: false,
            last_mode: None,
            mode_watch: false,
            drawn: false,
            last_lang: crate::i18n::current(),
            on_unlocked,
            on_wipe_requested,
            focus_handle,
            page_scroll: gpui::ScrollHandle::new(),
            _subscriptions: vec![sub, sub_pass_confirm, sub_confirm, sub_code],
        };
        view.refresh(false, window, cx);
        view
    }

    // PRIVACY: a half-typed password or recovery code does not outlive the hidden window.
    pub fn wipe_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.code_open = false;
        self.reset_open = false;
        self.error = None;
        for inp in [
            &self.pass_input,
            &self.pass_confirm_input,
            &self.new_input,
            &self.confirm_input,
            &self.code_input,
        ] {
            inp.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        }
    }

    pub fn on_reconnected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.last_mode == Some(effective_unlock_mode(self.agent.as_ref())) {
            self.load_code_status(cx);
        } else {
            self.refresh(true, window, cx);
        }
    }

    pub fn follow_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = effective_unlock_mode(self.agent.as_ref());
        if self.busy || self.code_open || self.reset_open || !follows_mode(self.last_mode, now, self.error.is_some()) {
            return;
        }
        let kept = self.error.take();
        self.refresh(true, window, cx);
        self.error = kept;
    }

    fn watch_new_passphrase(&mut self, cx: &mut Context<Self>) {
        self.drawn = true;
        if self.mode_watch || !self.agent.is_live() {
            return;
        }
        self.mode_watch = true;
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor().timer(MODE_WATCH_EVERY).await;
                let Ok(Some(agent)) = weak.update(cx, |this, _| {
                    this.mode_watch = std::mem::take(&mut this.drawn);
                    this.mode_watch.then(|| this.agent.clone())
                }) else {
                    return;
                };
                cx.background_spawn(async move { agent.refresh_status() }).await;
                if weak.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    pub fn load_code_status(&mut self, cx: &mut Context<Self>) {
        if self.agent.is_live() {
            let agent = self.agent.clone();
            cx.spawn(async move |weak, cx| {
                let recovery_set = cx
                    .background_spawn(async move {
                        agent.refresh_password_status();
                        agent.refresh_status();
                        agent.recovery_status_checked().map(|r| r.set)
                    })
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    this.recovery_set = recovery_set.or(this.recovery_set);
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.recovery_set = Some(self.agent.recovery_status().set);
        }
    }

    pub fn refresh(&mut self, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.load_code_status(cx);
        self.reset_open = false;
        self.code_open = false;
        // PRIVACY: Wipe password, new-password, and recovery-code inputs on refresh so secrets never linger in UI state.
        for inp in [&self.pass_confirm_input, &self.new_input, &self.confirm_input, &self.code_input] {
            inp.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        }
        let mode = effective_unlock_mode(self.agent.as_ref());
        self.last_mode = Some(mode);
        self.error = None;
        let hint = tr(secret_hint(mode));
        self.pass_input.update(cx, |inp, cx| {
            inp.set_value(String::new(), window, cx);
            inp.set_placeholder(hint, window, cx);
            if focus && mode != EffectiveUnlockMode::Hello {
                inp.focus(window, cx);
            }
        });
        if focus && mode == EffectiveUnlockMode::Hello {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.code_open || self.reset_open {
            return;
        }
        if effective_unlock_mode(self.agent.as_ref()) == EffectiveUnlockMode::Hello {
            self.submit_hello(window, cx);
        } else {
            self.pass_input.update(cx, |inp, cx| inp.focus(window, cx));
        }
    }

    fn submit_hello(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.unlock(None) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(_) => {
                        this.error = None;
                        (this.on_unlocked)(window, cx);
                    }
                    Err(e) => {
                        if effective_unlock_mode(this.agent.as_ref()) != EffectiveUnlockMode::Hello {
                            this.refresh(true, window, cx);
                        }
                        this.set_error(e.message, ErrField::Panel);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_error(&mut self, msg: String, field: ErrField) {
        self.error = Some(msg);
        self.err_field = field;
    }

    fn open_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_open = true;
        self.error = None;
        let first = if self.agent.password_status().hello_available {
            &self.new_input
        } else {
            &self.code_input
        };
        first.update(cx, |inp, cx| inp.focus(window, cx));
        cx.notify();
    }

    fn open_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.code_open = true;
        self.error = None;
        // PRIVACY: a half-typed passphrase does not wait behind the recovery code form.
        self.pass_input.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        self.code_input.update(cx, |inp, cx| inp.focus(window, cx));
        cx.notify();
    }

    fn close_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.code_open = false;
        self.error = None;
        self.code_input.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        self.pass_input.update(cx, |inp, cx| inp.focus(window, cx));
        cx.notify();
    }

    fn close_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_open = false;
        self.error = None;
        // PRIVACY: a half-typed code or new password does not stay behind the closed form.
        for inp in [&self.new_input, &self.confirm_input, &self.code_input] {
            inp.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        }
        self.pass_input.update(cx, |inp, cx| inp.focus(window, cx));
        cx.notify();
    }

    fn submit_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let code = self.code_input.read(cx).value().trim().to_string();
        if code.is_empty() {
            self.set_error(tr("Enter your recovery code.").to_string(), ErrField::Code);
            cx.notify();
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.recovery_unlock(&code) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(()) => {
                        this.code_open = false;
                        this.code_input.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
                        (this.on_unlocked)(window, cx);
                    }
                    Err(e) => this.set_error(e.message, ErrField::Code),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let secret = self.pass_input.read(cx).value().to_string();
        let s = self.agent.settings();
        let dev = br_contracts::developer::active_with(s.developer.mode, br_contracts::developer::machine_flag_present());
        let needs_secret = s.security.require_unlock && !dev;
        if secret.is_empty() && needs_secret {
            return;
        }
        if effective_unlock_mode(self.agent.as_ref()) == EffectiveUnlockMode::NewPassphrase
            && !secret.is_empty()
        {
            let confirm = self.pass_confirm_input.read(cx).value().to_string();
            if confirm.is_empty() && new_passphrase_problem(&secret, &secret).is_none() {
                self.error = None;
                self.pass_confirm_input.update(cx, |inp, cx| inp.focus(window, cx));
                cx.notify();
                return;
            }
            if let Some((msg, field)) = new_passphrase_problem(&secret, &confirm) {
                self.set_error(tr(msg).to_string(), field);
                cx.notify();
                return;
            }
        }
        // PRIVACY: Clear the password field before spawning unlock so the secret is not left in UI state.
        for inp in [&self.pass_input, &self.pass_confirm_input] {
            inp.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.unlock((!secret.is_empty()).then_some(secret.as_str())) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(_) => {
                        this.error = None;
                        (this.on_unlocked)(window, cx);
                    }
                    Err(e) => {
                        this.set_error(e.message, ErrField::Secret);
                        if this.last_mode == Some(EffectiveUnlockMode::NewPassphrase) {
                            this.load_code_status(cx);
                        }
                        this.pass_input.update(cx, |inp, cx| inp.focus(window, cx));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_new_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let setup = !self.reset_open;
        let next = self.new_input.read(cx).value().to_string();
        let confirm = self.confirm_input.read(cx).value().to_string();
        let code = self.code_input.read(cx).value().trim().to_string();
        if let Some(msg) = new_password_problem(&next, &confirm) {
            self.set_error(tr(msg).to_string(), error_field(msg));
            cx.notify();
            return;
        }
        let hello = self.agent.password_status().hello_available;
        // PRIVACY: Fail closed on password reset without Windows Hello; a recovery code is required.
        let code = (!setup && !hello).then_some(code);
        if code.as_deref().is_some_and(str::is_empty) {
            self.set_error(tr("Enter your recovery code.").to_string(), ErrField::Code);
            cx.notify();
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    if setup {
                        agent.password_setup(&next)
                    } else {
                        agent.password_reset(code.as_deref(), &next)
                    }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(unlocked) => {
                        this.error = None;
                        this.reset_open = false;
                        for inp in [&this.new_input, &this.confirm_input, &this.code_input] {
                            inp.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
                        }
                        if unlocked {
                            (this.on_unlocked)(window, cx);
                        }
                    }
                    Err(e) => {
                        let field = error_field(&e.message);
                        this.set_error(e.message, field);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

pub(crate) fn new_password_problem(next: &str, confirm: &str) -> Option<&'static str> {
    let n = next.chars().count();
    if !(6..=256).contains(&n) {
        Some("The password must be 6 to 256 characters.")
    } else if next != confirm {
        Some("The new passwords do not match.")
    } else {
        None
    }
}

fn new_passphrase_problem(next: &str, confirm: &str) -> Option<(&'static str, ErrField)> {
    let n = next.encode_utf16().count();
    if !(8..=1024).contains(&n) || next.trim().is_empty() {
        Some(("A new passphrase must be 8 to 1024 characters.", ErrField::Secret))
    } else if next != confirm {
        Some(("The passphrases do not match.", ErrField::Confirm))
    } else {
        None
    }
}

impl Render for UnlockPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let mode = effective_unlock_mode(self.agent.as_ref());
        let pw_status = self.agent.password_status();
        let hello_missing = mode == EffectiveUnlockMode::Hello && !pw_status.hello_available;

        let lang = crate::i18n::current();
        if self.last_mode != Some(mode) || self.last_lang != lang {
            if self.last_mode != Some(mode) && mode == EffectiveUnlockMode::Passphrase {
                self.load_code_status(cx);
            }
            self.last_mode = Some(mode);
            let hint = tr(secret_hint(mode));
            self.pass_input
                .update(cx, |inp, cx| inp.set_placeholder(hint, window, cx));
            if self.last_lang != lang {
                self.last_lang = lang;
                for (inp, text) in [
                    (&self.pass_confirm_input, "New passphrase again"),
                    (&self.new_input, "New password"),
                    (&self.confirm_input, "Confirm new password"),
                    (&self.code_input, "Recovery code"),
                ] {
                    inp.update(cx, |inp, cx| inp.set_placeholder(tr(text), window, cx));
                }
            }
        }

        if mode == EffectiveUnlockMode::NewPassphrase {
            self.watch_new_passphrase(cx);
        }

        let no_hello = !pw_status.hello_available || self.agent.settings().security.unlock_method == "password";
        let body_text = body_line(mode, hello_missing || (mode == EffectiveUnlockMode::NewPassphrase && no_hello));

        let setup_mode = hello_missing && !pw_status.set;
        let reset_mode = mode == EffectiveUnlockMode::Password && self.reset_open;
        let code_mode = mode == EffectiveUnlockMode::Passphrase && self.code_open;
        let body_text = if code_mode {
            CODE_TEXT
        } else if reset_mode {
            if pw_status.hello_available {
                "Choose a new unlock password. Windows Hello confirms it is you."
            } else if self.recovery_set != Some(false) {
                "Enter your recovery code and choose a new unlock password."
            } else {
                "This PC has no Windows Hello and no recovery code, so the password cannot be reset. You can delete everything and start over."
            }
        } else {
            body_text
        };
        let reset_possible = pw_status.hello_available || self.recovery_set != Some(false);
        let new_form = setup_mode || (reset_mode && reset_possible);
        let pass_mode = mode != EffectiveUnlockMode::Hello && !reset_mode && !code_mode;
        let offer = code_offer(mode, self.recovery_set);
        let new_passphrase = mode == EffectiveUnlockMode::NewPassphrase;
        let show_less_secure = mode == EffectiveUnlockMode::Password && !reset_mode;
        let show_forgot = mode == EffectiveUnlockMode::Passphrase && self.on_wipe_requested.is_some();
        let field_err = |f: ErrField| -> Option<String> {
            (self.err_field == f).then(|| self.error.clone()).flatten()
        };
        let critical = t.system_critical;
        let err_line = move |msg: String| caption(msg).text_color(critical);
        let panel_err = field_err(ErrField::Panel);
        let (code_err, new_err, confirm_err, secret_err) = (
            field_err(ErrField::Code),
            field_err(ErrField::New),
            field_err(ErrField::Confirm),
            field_err(ErrField::Secret),
        );
        let viewport_h = f32::from(window.viewport_size().height);
        let top = panel_top(viewport_h);

        let unlock_mode_key: usize = if code_mode {
            3
        } else if reset_mode {
            2
        } else if new_form {
            1
        } else {
            0
        };

        div()
            .id("unlock-panel-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(t.solid_bg_base)
            .flex()
            .flex_col()
            .items_center()
            .scroll_y().page_line()
            .track_scroll(&self.page_scroll)
            .child(div().h(px(top)).min_h_0().flex_shrink_1())
            .child(crate::fluent::controls::window_centered(crate::motion::rise_in(
                v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .max_w(px(440.0))
                    .p(px(24.0))
                    .gap(px(12.0))
                    .items_center()
                    .when(viewport_h >= LOCK_ICON_MIN_H, |d| {
                        d.child(glyph_icon(LOCK, 40.0).text_color(t.text_primary))
                    })
                    .child(
                        subtitle(tr("BetterRecall is locked"))
                            .text_color(t.text_primary)
                            .text_center(),
                    )
                    .child(
                        body(tr(body_text))
                            .text_color(t.text_secondary)
                            .text_center(),
                    )
                    .when(new_form, |col| {
                        col.child(
                            v_flex()
                                .w_full()
                                .gap(px(8.0))
                                .when(reset_mode && !pw_status.hello_available, |p| {
                                    p.child(render_fluent_text_box(
                                        "unlock-code-input",
                                        &self.code_input,
                                        false,
                                        false,
                                        None,
                                        window,
                                        cx,
                                    ))
                                    .when_some(code_err, |p, e| p.child(err_line(e)))
                                })
                                .child(render_fluent_text_box(
                                    "unlock-new-input",
                                    &self.new_input,
                                    false,
                                    true,
                                    None,
                                    window,
                                    cx,
                                ))
                                .when_some(new_err, |p, e| p.child(err_line(e)))
                                .child(render_fluent_text_box(
                                    "unlock-confirm-input",
                                    &self.confirm_input,
                                    false,
                                    true,
                                    None,
                                    window,
                                    cx,
                                ))
                                .when_some(confirm_err.clone(), |p, e| p.child(err_line(e)))
                                .child(caption(tr("6 to 256 characters.")).text_color(t.text_secondary))
                                .child(
                                    FluentButton::new("unlock-new-btn")
                                        .accent()
                                        .disabled(self.busy)
                                        .size(px(392.0), px(32.0))
                                        .label(if setup_mode {
                                            tr("Set password and unlock")
                                        } else {
                                            tr("Reset password and unlock")
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.submit_new_password(window, cx);
                                        })),
                                ),
                        )
                    })
                    .when(reset_mode && !reset_possible, |col| {
                        let on_wipe = self.on_wipe_requested.clone();
                        col.when_some(on_wipe, |col, on_wipe| {
                            col.child(
                                FluentHyperlinkButton::new("unlock-reset-wipe", tr("Delete everything"))
                                    .on_click(move |_, window, cx| on_wipe(window, cx)),
                            )
                        })
                    })
                    .when(reset_mode, |col| {
                        col.child(
                            FluentHyperlinkButton::new("unlock-reset-back", tr("Back to unlock"))
                                .on_click(cx.listener(|this, _, window, cx| this.close_reset(window, cx))),
                        )
                    })
                    .when(code_mode, |col| {
                        col.child(
                            v_flex()
                                .w_full()
                                .gap(px(8.0))
                                .child(render_fluent_text_box(
                                    "unlock-recovery-input",
                                    &self.code_input,
                                    false,
                                    false,
                                    None,
                                    window,
                                    cx,
                                ))
                                .when_some(field_err(ErrField::Code), |p, e| p.child(err_line(e)))
                                .child(
                                    FluentButton::new("unlock-recovery-btn")
                                        .accent()
                                        .disabled(self.busy)
                                        .size(px(392.0), px(32.0))
                                        .label(tr("Open history"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.submit_code(window, cx);
                                        })),
                                )
                                .child(
                                    div().w_full().flex().justify_center().child(
                                        FluentHyperlinkButton::new("unlock-recovery-back", tr("Back to unlock"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.close_code(window, cx);
                                            })),
                                    ),
                                ),
                        )
                    })
                    .when(!pass_mode && !setup_mode && !reset_mode && !code_mode, |col| {
                        col.child(
                            FluentButton::new("unlock-hello-btn")
                                .accent()
                                .disabled(self.busy)
                                .size(px(392.0), px(32.0))
                                .label(if hello_missing {
                                    tr("Try to unlock")
                                } else {
                                    tr("Unlock with Windows Hello")
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_hello(window, cx);
                                })),
                        )
                    })
                    .when(pass_mode, |col| {
                        col.child(
                            v_flex()
                                .w_full()
                                .gap(px(8.0))
                                .child(render_fluent_text_box(
                                    "unlock-pass-input",
                                    &self.pass_input,
                                    false,
                                    true,
                                    None,
                                    window,
                                    cx,
                                ))
                                .when_some(secret_err, |p, e| p.child(err_line(e)))
                                .when(new_passphrase, |p| {
                                    p.child(render_fluent_text_box(
                                        "unlock-pass-confirm-input",
                                        &self.pass_confirm_input,
                                        false,
                                        true,
                                        None,
                                        window,
                                        cx,
                                    ))
                                    .when_some(confirm_err, |p, e| p.child(err_line(e)))
                                    .child(
                                        caption(tr("8 to 1024 characters. A forgotten passphrase cannot be recovered."))
                                            .text_color(t.text_secondary),
                                    )
                                })
                                .child(
                                    FluentButton::new("unlock-pass-btn")
                                        .accent()
                                        .disabled(self.busy)
                                        .size(px(392.0), px(32.0))
                                        .label(tr("Unlock"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.submit_password(window, cx);
                                        })),
                                )
                                .when(show_less_secure, |p| {
                                    p.child(
                                        div().w_full().flex().justify_center().child(
                                            FluentHyperlinkButton::new(
                                                "unlock-forgot-pw-btn",
                                                tr("Forgot password?"),
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_reset(window, cx);
                                            })),
                                        ),
                                    )
                                })
                                .when(show_less_secure && pw_status.hello_available, |p| {
                                    p.child(
                                        caption(
                                            tr("Unlocking with a password is less secure than Windows Hello: anyone who learns it can open your history on this PC. You can switch back in Settings > Privacy & Security > Security."),
                                        )
                                        .text_color(t.text_secondary),
                                    )
                                })
                                .when(offer == CodeOffer::Link, |p| {
                                    p.child(
                                        div().w_full().flex().justify_center().child(
                                            FluentHyperlinkButton::new(
                                                "unlock-recovery-link",
                                                tr("Use a recovery code"),
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_code(window, cx);
                                            })),
                                        ),
                                    )
                                })
                                .when(offer == CodeOffer::NoCode, |p| {
                                    p.child(
                                        caption(tr("No recovery code is set."))
                                            .w_full()
                                            .text_center()
                                            .text_color(t.text_secondary),
                                    )
                                })
                                .when(show_forgot, |p| {
                                    let on_wipe = self.on_wipe_requested.clone();
                                    p.child(
                                        div().w_full().flex().justify_center().child(
                                            FluentHyperlinkButton::new(
                                                "unlock-forgot-btn",
                                                tr("Forgot passphrase? Wipe all data"),
                                            )
                                            .on_click(move |_, window, cx| {
                                                if let Some(cb) = &on_wipe {
                                                    cb(window, cx);
                                                }
                                            }),
                                        ),
                                    )
                                }),
                        )
                    })
                    .when_some(panel_err, |col, err| {
                        col.child(
                            FluentInfoBar::new(
                                "unlock-err-bar",
                                InfoBarSeverity::Error,
                                "",
                                err,
                            )
                            .closable(false),
                        )
                    }),
                ("unlock-form-enter", unlock_mode_key),
                crate::motion::SUBPAGE_ENTER_DY,
                crate::motion::NORMAL,
                crate::motion::PAGE_ENTER_FROM_OPACITY,
            ), false))
    }
}

#[cfg(test)]
mod code_offer_tests {
    use super::{CodeOffer, code_offer};
    use crate::mock::EffectiveUnlockMode as M;

    #[test]
    fn a_forgotten_passphrase_has_a_way_in_r1() {
        let _why = br_testwhy::why!("Optiplex 0.7.0 find 2: with a passphrase the locked screen offered only to wipe everything; it offers the recovery code, and says so when there is none, but claims nothing before the agent answered");
        assert_eq!(CodeOffer::Link, code_offer(M::Passphrase, Some(true)));
        assert_eq!(CodeOffer::NoCode, code_offer(M::Passphrase, Some(false)));
        assert_eq!(CodeOffer::Hidden, code_offer(M::Passphrase, None));
        for m in [M::Hello, M::Password, M::NewPassphrase] {
            assert_eq!(CodeOffer::Hidden, code_offer(m, Some(true)), "{m:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn going_back_from_the_reset_form_clears_it_sweep26_f9() {
        let _why = br_testwhy::why!("sweep 26 F9: 'Back to unlock' kept the half-typed new password and recovery code behind the closed form; it clears them");
        let mut cx = gpui::TestAppContext::single();
        cx.update(gpui_component::init);
        let agent: Arc<dyn AgentApi> = Arc::new(crate::mock::MockAgent::new(crate::mock::MockOptions::default()));
        cx.add_empty_window().update(|window, cx| {
            let view = cx.new(|cx| UnlockPanelView::new(agent, Rc::new(|_, _| {}), None, window, cx));
            view.update(cx, |v, cx| {
                v.open_reset(window, cx);
                let inputs = [v.new_input.clone(), v.confirm_input.clone(), v.code_input.clone()];
                for i in &inputs {
                    i.update(cx, |i, cx| i.set_value("half-typed", window, cx));
                    assert_eq!("half-typed", i.read(cx).value().to_string());
                }
                v.close_reset(window, cx);
                assert!(!v.reset_open);
                for i in &inputs {
                    assert_eq!("", i.read(cx).value().to_string());
                }
            });
        });
        let source = include_str!("unlock.rs").split("#[cfg(test)]").next().unwrap();
        assert!(source.contains("this.close_reset(window, cx)"), "the link must use it");
    }

    #[test]
    fn a_passphrase_that_is_back_is_asked_for_once() {
        let _why = br_testwhy::why!("0.7.1 hand check p-120: with the key file back while the locked page was open, the page went on asking for a new passphrase in two boxes, even after 'not correct'; the main window follows the mode and a shown refusal does not stop that");
        use EffectiveUnlockMode::{NewPassphrase, Passphrase, Password};
        assert!(follows_mode(Some(NewPassphrase), Passphrase, false));
        assert!(follows_mode(Some(NewPassphrase), Passphrase, true));
        assert!(!follows_mode(Some(Passphrase), Passphrase, false));
        assert!(!follows_mode(Some(Password), Passphrase, true), "an error stays with its boxes");
    }

    #[test]
    fn errors_sit_next_to_their_field() {
        let _why = br_testwhy::why!("214cdbb: unlock panel showed field errors away from their inputs; error_field must route code, confirm, new-password and panel errors to their fields");
        assert_eq!(ErrField::Code, error_field("Wrong recovery code."));
        assert_eq!(ErrField::Code, error_field("Enter your recovery code."));
        assert_eq!(
            ErrField::Confirm,
            error_field(new_password_problem("abcdef", "abcdeg").unwrap())
        );
        assert_eq!(
            ErrField::New,
            error_field(new_password_problem("abc", "abc").unwrap())
        );
        assert_eq!(ErrField::Panel, error_field("BetterRecall is not running."));
    }

    #[test]
    fn translated_errors_still_sit_next_to_their_field_s17_5_06() {
        let _why = br_testwhy::why!("S17-5-06 (bcd1132): unlock errors were misplaced in non-English UI because matching used English substrings; error_field_in must match translated strings");
        let de = crate::i18n::parse_catalog(include_str!("../../locales/de.json")).unwrap();
        let tr_de = |en: &'static str| -> &'static str { de.get(en).copied().unwrap_or(en) };
        let rule = tr_de("The password must be 6 to 256 characters.");
        assert_ne!(rule, "The password must be 6 to 256 characters.");
        assert_eq!(ErrField::New, error_field_in(rule, tr_de));
        assert_eq!(
            ErrField::Confirm,
            error_field_in(tr_de("The new passwords do not match."), tr_de)
        );
        assert_eq!(
            ErrField::Code,
            error_field_in(tr_de("Enter your recovery code."), tr_de)
        );
        assert_eq!(ErrField::Code, error_field_in("Wrong recovery code.", tr_de));
        assert_eq!(
            ErrField::New,
            error_field_in("The password must be 6 to 256 characters.", tr_de)
        );
        assert_eq!(ErrField::Panel, error_field_in(tr_de("BetterRecall is currently locked."), tr_de));
    }

    #[test]
    fn new_passphrase_needs_confirm_and_agent_rule_s19_a_01() {
        let _why = br_testwhy::why!("S19-A-01: NewPassphrase unlock took one unconfirmed box, a typo became the permanent key passphrase; second box must match and 8-1024 rule is checked before unlock");
        assert_eq!(None, new_passphrase_problem("correct horse", "correct horse"));
        assert_eq!(
            Some(("The passphrases do not match.", ErrField::Confirm)),
            new_passphrase_problem("correct horse", "correct horsf")
        );
        assert_eq!(ErrField::Secret, new_passphrase_problem("short", "short").unwrap().1);
        assert_eq!(ErrField::Secret, new_passphrase_problem("        ", "        ").unwrap().1);
        let long = "a".repeat(1025);
        assert_eq!(ErrField::Secret, new_passphrase_problem(&long, &long).unwrap().1);
        let max = "a".repeat(1024);
        assert_eq!(None, new_passphrase_problem(&max, &max));
    }

    #[test]
    fn panel_top_is_one_value_per_window_height() {
        let _why = br_testwhy::why!("214cdbb: unlock panel jumped vertically across states; panel_top must be deterministic per window height within [24, 160] px");
        assert_eq!(panel_top(800.0), panel_top(800.0));
        assert!(panel_top(200.0) >= 24.0);
        assert!(panel_top(2000.0) <= 160.0);
    }

    #[test]
    fn body_line_does_not_repeat_the_title() {
        let _why = br_testwhy::why!("214cdbb: unlock panel body line repeated the 'is locked' title across unlock modes; body_line must not duplicate the heading");
        for mode in [
            EffectiveUnlockMode::Hello,
            EffectiveUnlockMode::Password,
            EffectiveUnlockMode::Passphrase,
            EffectiveUnlockMode::NewPassphrase,
        ] {
            for hm in [false, true] {
                assert!(
                    !body_line(mode, hm).to_lowercase().contains("is locked"),
                    "{mode:?}"
                );
            }
        }
    }
}
