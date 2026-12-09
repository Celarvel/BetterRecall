// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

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

use crate::fluent::controls::{
    FluentButton, FluentHyperlinkButton, FluentInfoBar, InfoBarSeverity, render_fluent_text_box,
};
use crate::fluent::icons::{LOCK, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption, subtitle};
use crate::i18n::tr;
use crate::mock::{AgentApi, EffectiveUnlockMode, effective_unlock_mode};

pub type UnlockCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Which field an error is about; it is shown under that field (sweep 12 V35).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrField {
    /// Not about one field: shown at the bottom of the panel.
    Panel,
    Code,
    New,
    Confirm,
    /// The unlock password / passphrase box.
    Secret,
}

/// Field an agent or UI error from the new-password form belongs to, from its text.
fn error_field(msg: &str) -> ErrField {
    let m = msg.to_ascii_lowercase();
    if m.contains("recovery code") {
        ErrField::Code
    } else if m.contains("do not match") {
        ErrField::Confirm
    } else if m.contains("6 to 256") {
        ErrField::New
    } else {
        ErrField::Panel
    }
}

/// Top of the lock panel from the window height: the same in every state and on every page
/// (sweep 12 V15: centring it moved it with the status bar, the error bar and the reset form).
pub fn panel_top(viewport_h: f32) -> f32 {
    (viewport_h * 0.18).clamp(24.0, 160.0)
}

/// Body line under "BetterRecall is locked": what to do, not a restatement of the title.
fn body_line(mode: EffectiveUnlockMode, hello_missing: bool) -> &'static str {
    match mode {
        EffectiveUnlockMode::Password => {
            "Enter your unlock password to search and view your history."
        }
        EffectiveUnlockMode::Passphrase => {
            "Enter your BetterRecall passphrase to open your history."
        }
        EffectiveUnlockMode::NewPassphrase => {
            "Choose a passphrase for your history. Windows Hello confirms it is you."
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

pub struct UnlockPanelView {
    agent: Arc<dyn AgentApi>,
    pass_input: Entity<InputState>,
    /// New password and its confirmation: first-password setup (no Hello, no password) and
    /// Forgot password.
    new_input: Entity<InputState>,
    confirm_input: Entity<InputState>,
    /// Recovery code for Forgot password on a PC without Windows Hello.
    code_input: Entity<InputState>,
    /// Forgot password panel open (password mode only).
    reset_open: bool,
    /// A recovery code exists (fetched off the UI thread in `refresh`).
    recovery_set: bool,
    error: Option<String>,
    /// The field `error` is about.
    err_field: ErrField,
    busy: bool,
    last_mode: Option<EffectiveUnlockMode>,
    /// Language the placeholders were set in; they are set again when it changes.
    last_lang: &'static str,
    on_unlocked: UnlockCallback,
    on_wipe_requested: Option<UnlockCallback>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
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
        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut view = Self {
            agent,
            pass_input,
            new_input,
            confirm_input,
            code_input,
            reset_open: false,
            recovery_set: false,
            error: None,
            err_field: ErrField::Panel,
            busy: false,
            last_mode: None,
            last_lang: crate::i18n::current(),
            on_unlocked,
            on_wipe_requested,
            focus_handle,
            _subscriptions: vec![sub, sub_confirm],
        };
        view.refresh(false, window, cx);
        view
    }

    pub fn refresh(&mut self, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent.is_live() {
            let agent = self.agent.clone();
            cx.spawn(async move |weak, cx| {
                let recovery_set = cx
                    .background_spawn(async move {
                        agent.refresh_password_status();
                        agent.refresh_status();
                        agent.recovery_status().set
                    })
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    this.recovery_set = recovery_set;
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.recovery_set = self.agent.recovery_status().set;
        }
        self.reset_open = false;
        for inp in [&self.new_input, &self.confirm_input, &self.code_input] {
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
                    Err(e) => this.set_error(e.message, ErrField::Panel),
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

    /// Opens Forgot password with the focus in its first field: the recovery code when it is
    /// asked for (no Windows Hello), New password otherwise (sweep 12 V35).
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

    fn submit_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let secret = self.pass_input.read(cx).value().to_string();
        if secret.is_empty() {
            return;
        }
        self.pass_input
            .update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
        self.busy = true;
        self.error = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.unlock(Some(&secret)) })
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
                        this.pass_input.update(cx, |inp, cx| inp.focus(window, cx));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// First password (no Hello, no password) or Forgot password, depending on the state.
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

/// UI-side check before the agent sees the new password.
fn new_password_problem(next: &str, confirm: &str) -> Option<&'static str> {
    let n = next.chars().count();
    if !(6..=256).contains(&n) {
        Some("The password must be 6 to 256 characters.")
    } else if next != confirm {
        Some("The new passwords do not match.")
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
            self.last_mode = Some(mode);
            let hint = tr(secret_hint(mode));
            self.pass_input
                .update(cx, |inp, cx| inp.set_placeholder(hint, window, cx));
            if self.last_lang != lang {
                self.last_lang = lang;
                for (inp, text) in [
                    (&self.new_input, "New password"),
                    (&self.confirm_input, "Confirm new password"),
                    (&self.code_input, "Recovery code"),
                ] {
                    inp.update(cx, |inp, cx| inp.set_placeholder(tr(text), window, cx));
                }
            }
        }

        let body_text = body_line(mode, hello_missing);

        // No Hello and no password: the first password is set right here (agent `password setup`).
        let setup_mode = hello_missing && !pw_status.set;
        let reset_mode = mode == EffectiveUnlockMode::Password && self.reset_open;
        let body_text = if reset_mode {
            if pw_status.hello_available {
                "Choose a new unlock password. Windows Hello confirms it is you."
            } else if self.recovery_set {
                "Enter your recovery code and choose a new unlock password."
            } else {
                "This PC has no Windows Hello and no recovery code, so the password cannot be reset. You can delete everything and start over."
            }
        } else {
            body_text
        };
        let reset_possible = pw_status.hello_available || self.recovery_set;
        let new_form = setup_mode || (reset_mode && reset_possible);
        let pass_mode = mode != EffectiveUnlockMode::Hello && !reset_mode;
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
        let top = panel_top(f32::from(window.viewport_size().height));

        // Opaque SolidBackgroundFillColorBaseBrush so nothing captured shows through while locked.
        div()
            .id("unlock-panel-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(t.solid_bg_base)
            .flex()
            .flex_col()
            .items_center()
            .pt(px(top))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(440.0))
                    .p(px(24.0))
                    .gap(px(12.0))
                    .items_center()
                    .child(glyph_icon(LOCK, 40.0).text_color(t.text_primary))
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
                                .when_some(confirm_err, |p, e| p.child(err_line(e)))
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
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reset_open = false;
                                    this.error = None;
                                    this.pass_input.update(cx, |inp, cx| inp.focus(window, cx));
                                    cx.notify();
                                })),
                        )
                    })
                    .when(!pass_mode && !setup_mode && !reset_mode, |col| {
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
                                // Sweep 12 retest U17: no Windows Hello talk on a PC without Hello.
                                .when(show_less_secure && pw_status.hello_available, |p| {
                                    p.child(
                                        caption(
                                            tr("Unlocking with a password is less secure than Windows Hello: anyone who learns it can open your history on this PC. You can switch back in Settings > Privacy & Security > Security."),
                                        )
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
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_sit_next_to_their_field() {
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
    fn panel_top_is_one_value_per_window_height() {
        // Same window: same top, whatever the state (status bar, error, reset form).
        assert_eq!(panel_top(800.0), panel_top(800.0));
        assert!(panel_top(200.0) >= 24.0);
        assert!(panel_top(2000.0) <= 160.0);
    }

    #[test]
    fn body_line_does_not_repeat_the_title() {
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
