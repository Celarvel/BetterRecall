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
use crate::mock::{AgentApi, EffectiveUnlockMode, effective_unlock_mode};

pub type UnlockCallback = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct UnlockPanelView {
    agent: Arc<dyn AgentApi>,
    pass_input: Entity<InputState>,
    error: Option<String>,
    busy: bool,
    last_mode: Option<EffectiveUnlockMode>,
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
                .placeholder("Passphrase")
        });
        let sub = cx.subscribe_in(&pass_input, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.submit_password(window, cx);
            }
        });
        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut view = Self {
            agent,
            pass_input,
            error: None,
            busy: false,
            last_mode: None,
            on_unlocked,
            on_wipe_requested,
            focus_handle,
            _subscriptions: vec![sub],
        };
        view.refresh(false, window, cx);
        view
    }

    pub fn refresh(&mut self, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent.is_live() {
            let agent = self.agent.clone();
            cx.spawn(async move |weak, cx| {
                cx.background_spawn(async move {
                    agent.refresh_password_status();
                    agent.refresh_status();
                })
                .await;
                let _ = weak.update(cx, |_this, cx| cx.notify());
            })
            .detach();
        }
        let mode = effective_unlock_mode(self.agent.as_ref());
        self.last_mode = Some(mode);
        self.error = None;
        let hint = if mode == EffectiveUnlockMode::Password {
            "Unlock password"
        } else {
            "Passphrase"
        };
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
                    Err(e) => {
                        this.error = Some(e.message);
                    }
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
                        this.error = Some(e.message);
                        this.pass_input.update(cx, |inp, cx| inp.focus(window, cx));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for UnlockPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let mode = effective_unlock_mode(self.agent.as_ref());
        let pw_status = self.agent.password_status();
        let hello_missing = mode == EffectiveUnlockMode::Hello && !pw_status.hello_available;

        if self.last_mode != Some(mode) {
            self.last_mode = Some(mode);
            let hint = if mode == EffectiveUnlockMode::Password {
                "Unlock password"
            } else {
                "Passphrase"
            };
            self.pass_input
                .update(cx, |inp, cx| inp.set_placeholder(hint, window, cx));
        }

        let body_text = match mode {
            EffectiveUnlockMode::Password => {
                "Your history is locked. Enter your unlock password to search and view it."
            }
            EffectiveUnlockMode::Passphrase => {
                "Your history is locked. Enter your BetterRecall passphrase to unlock it."
            }
            EffectiveUnlockMode::Hello if hello_missing => {
                "Your history is locked, and Windows Hello is not set up on this PC. Set an unlock password in Settings > Security, or set up Windows Hello in Windows Settings, then unlock."
            }
            EffectiveUnlockMode::Hello => {
                "Your history is locked. Unlock with Windows Hello to search and view it."
            }
        };

        let pass_mode = mode != EffectiveUnlockMode::Hello;
        let show_less_secure = mode == EffectiveUnlockMode::Password;
        let show_forgot = mode == EffectiveUnlockMode::Passphrase && self.on_wipe_requested.is_some();

        // Opaque SolidBackgroundFillColorBaseBrush so nothing captured shows through while locked.
        div()
            .id("unlock-panel-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(t.solid_bg_base)
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(440.0))
                    .p(px(24.0))
                    .gap(px(12.0))
                    .items_center()
                    .child(glyph_icon(LOCK, 40.0).text_color(t.text_primary))
                    .child(
                        subtitle("BetterRecall is locked")
                            .text_color(t.text_primary)
                            .text_center(),
                    )
                    .child(
                        body(body_text)
                            .text_color(t.text_secondary)
                            .text_center(),
                    )
                    .when(!pass_mode, |col| {
                        col.child(
                            FluentButton::new("unlock-hello-btn")
                                .accent()
                                .disabled(self.busy)
                                .size(px(392.0), px(32.0))
                                .label(if hello_missing {
                                    "Try to unlock"
                                } else {
                                    "Unlock with Windows Hello"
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
                                .child(
                                    FluentButton::new("unlock-pass-btn")
                                        .accent()
                                        .disabled(self.busy)
                                        .size(px(392.0), px(32.0))
                                        .label("Unlock")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.submit_password(window, cx);
                                        })),
                                )
                                .when(show_less_secure, |p| {
                                    p.child(
                                        caption(
                                            "Unlocking with a password is less secure than Windows Hello: anyone who learns it can open your history on this PC. You can switch back in Settings > Security.",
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
                                                "Forgot passphrase? Wipe all data",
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
                    .when_some(self.error.clone(), |col, err| {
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
