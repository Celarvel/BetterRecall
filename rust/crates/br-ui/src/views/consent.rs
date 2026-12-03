// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `ConsentPage.xaml(.cs)` port (`--page consent` and `--mock-firstrun`):
//! First-run consent explanation ("Before BetterRecall starts"), 3 info cards, "The limit"
//! Warning InfoBar, "I agree, start capturing" / "Not now", and post-consent Benchmark offer.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::args::Page;
use crate::fluent::controls::{FluentButton, FluentInfoBar, InfoBarSeverity, fluent_card};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, title};
use crate::i18n::tr;
use crate::mock::AgentApi;
use crate::views::settings::SettingsNavigateCb;

pub type ConsentHideCb = Rc<dyn Fn(&mut Window, &mut App)>;

/// Consent was given on this page: the shell starts onboarding (plan 0.4.2 item 4).
pub enum ConsentEvent {
    Agreed,
}

impl gpui::EventEmitter<ConsentEvent> for ConsentView {}

pub struct ConsentView {
    agent: Arc<dyn AgentApi>,
    on_navigate: SettingsNavigateCb,
    on_not_now: ConsentHideCb,
    consented_here: bool,
    /// B5: the consent call is running off the GPUI thread.
    agree_busy: bool,
    error: Option<String>,
    focus_handle: FocusHandle,
    agree_focus_handle: FocusHandle,
}

impl ConsentView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        on_navigate: SettingsNavigateCb,
        on_not_now: ConsentHideCb,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle().tab_stop(true);
        let agree_focus_handle = cx.focus_handle().tab_stop(true);
        Self {
            agent,
            on_navigate,
            on_not_now,
            consented_here: false,
            agree_busy: false,
            error: None,
            focus_handle,
            agree_focus_handle,
        }
    }

    pub fn agree_focus_handle(&self) -> FocusHandle {
        self.agree_focus_handle.clone()
    }

    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.consented_here = false;
        self.error = None;
        cx.notify();
    }
}

/// "The limit" names the unlock method this PC actually uses (sweep 12 V31, U17 family): no
/// Windows Hello talk on a PC without Hello.
fn limit_text(hello_available: bool, unlock_method: &str) -> &'static str {
    if hello_available && unlock_method != "password" {
        "Windows Hello unlock protects your history from disk theft and from other accounts. It cannot protect it from malware running as you while you are signed in."
    } else {
        "The unlock password protects your history from disk theft and from other accounts. It cannot protect it from malware running as you while you are signed in."
    }
}

impl Render for ConsentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let on_not_now = self.on_not_now.clone();
        let on_nav_bench = self.on_navigate.clone();
        let on_nav_skip = self.on_navigate.clone();
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let col_w = viewport_w;
        let inner_card_w = (col_w - 48.0).max(240.0);
        let bullet_w = (inner_card_w - 34.0).max(200.0);

        let wrap_body = |text: &'static str| {
            body(tr(text))
                .w(px(bullet_w))
                .min_w_0()
                .text_color(t.text_primary)
        };

        v_flex()
            .track_focus(&self.focus_handle)
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(
                // The text scrolls; the consent buttons stay at the window's bottom edge.
                v_flex()
                    .id("consent-scroll")
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .child(
                v_flex()
                    .w(px(col_w))
                    .min_w_0()
                    .pt(px(8.0))
                    .px(px(24.0))
                    .pb(px(24.0))
                    .gap(px(14.0))
                    .child(
                        title(tr("Before BetterRecall starts"))
                            .text_color(t.text_primary)
                            .min_h(px(38.0))
                            .mb(px(12.0)),
                    )
                    .child(
                        body(tr("BetterRecall keeps a searchable history of what you see and hear on this PC. Nothing is captured until you agree."))
                            .w(px(inner_card_w))
                            .min_w_0()
                            .text_color(t.text_primary),
                    )
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.0))
                                .child(body_strong(tr("What is captured")).text_color(t.text_primary))
                                .child(wrap_body("• A screen image (keyframe) about every 2 seconds while the screen changes, with the window title and app name."))
                                .child(wrap_body("• The last 2 minutes of screen video and desktop audio, in memory only. It reaches disk only when you save a replay."))
                                .child(wrap_body("• Audio transcripts, only if you turn on system audio or the microphone in Settings."))
                                .child(wrap_body("• The text on each kept screen image, read on this PC (OCR) and stored encrypted for search. Screen images are also searched by an AI model that runs on this PC.")),
                        ),
                    )
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.0))
                                .child(body_strong(tr("Where it is stored")).text_color(t.text_primary))
                                .child(wrap_body("• Only on this PC, in your user profile (%LOCALAPPDATA%\\BetterRecall), encrypted with a key protected by the TPM, a passphrase or Windows. Data protected by the TPM or Windows cannot be opened on another PC, after a TPM clear or a Windows reinstall; a passphrase or a recovery code can."))
                                .child(wrap_body("• On a PC without a TPM, BetterRecall still runs but makes no security guarantee: Windows protects the key, so anyone signed in to your Windows account could open the history. A passphrase closes that gap."))
                                .child(wrap_body("• Kept for 30 days by default. You can delete a time range, an app, or everything at any time."))
                                .child(wrap_body("• BetterRecall makes no network connections while Cloud describe is off, which is the default. Turned on in Settings, it sends only what you approve to the AI provider you choose.")),
                        ),
                    )
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.0))
                                .child(body_strong(tr("What is never captured")).text_color(t.text_primary))
                                .child(wrap_body("• Password managers, remote desktop, sign-in and UAC screens, and private browser windows."))
                                .child(wrap_body("• Explicit images are filtered out before indexing. BetterRecall's own windows are hidden from capture.")),
                        ),
                    )
                    .child(
                        FluentInfoBar::new(
                            "consent-limit-bar",
                            InfoBarSeverity::Warning,
                            tr("The limit"),
                            tr(limit_text(
                                self.agent.password_status().hello_available,
                                &self.agent.settings().security.unlock_method,
                            )),
                        )
                        .closable(false)
                        .available_width(inner_card_w),
                    )
                    .when_some(self.error.clone(), |col, err| {
                        col.child(
                            FluentInfoBar::new("consent-err-bar", InfoBarSeverity::Error, "", err)
                                .closable(false),
                        )
                    })
                    .when(self.consented_here, |col| {
                        col.child(
                            fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                                v_flex()
                                    .w_full()
                                    .gap(px(8.0))
                                    .child(
                                        body_strong(tr("Tune BetterRecall for this PC?"))
                                            .text_color(t.text_primary),
                                    )
                                    .child(
                                        body(tr("A benchmark measures your graphics adapters and AI devices and proposes settings. It takes a few minutes and changes nothing until you apply."))
                                            .text_color(t.text_primary),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_wrap()
                                            .gap(px(8.0))
                                            .child(
                                                FluentButton::new("consent-bench-run")
                                                    .accent()
                                                    .label(tr("Run benchmark now"))
                                                    .on_click(move |_, window, cx| {
                                                        on_nav_bench(
                                                            Page::Bench,
                                                            Some("run".to_string()),
                                                            window,
                                                            cx,
                                                        );
                                                    }),
                                            )
                                            .child(
                                                FluentButton::new("consent-bench-skip")
                                                    .label(tr("Skip"))
                                                    .on_click(move |_, window, cx| {
                                                        on_nav_skip(Page::Home, None, window, cx);
                                                    }),
                                            ),
                                    ),
                            ),
                        )
                    }),
                    ),
            )
            .when(!self.consented_here, |root| {
                // "Not now" at the bottom-left edge, "I agree" at the bottom-right edge.
                root.child(
                            h_flex()
                                .w_full()
                                .flex_none()
                                .px(px(24.0))
                                .py(px(16.0))
                                .gap(px(8.0))
                                .items_center()
                                .justify_between()
                                .child(
                                    FluentButton::new("consent-not-now-btn")
                                        .label(tr("Not now"))
                                        .on_click(move |_, window, cx| {
                                            on_not_now(window, cx);
                                        }),
                                )
                                .child(
                                    FluentButton::new("consent-agree-btn")
                                        .accent()
                                        .focus_handle(self.agree_focus_handle.clone())
                                        .label(tr("I agree, start capturing"))
                                        .disabled(self.agree_busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if this.agree_busy {
                                                return;
                                            }
                                            this.agree_busy = true;
                                            cx.notify();
                                            let agent = this.agent.clone();
                                            cx.spawn(async move |weak, cx| {
                                                let res = cx
                                                    .background_spawn(async move { agent.consent() })
                                                    .await;
                                                let _ = weak.update(cx, |this, cx| {
                                                    this.agree_busy = false;
                                                    match res {
                                                        Ok(()) => {
                                                            this.error = None;
                                                            this.consented_here = true;
                                                            cx.emit(ConsentEvent::Agreed);
                                                        }
                                                        Err(e) => {
                                                            this.error = Some(e.message);
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            })
                                            .detach();
                                        })),
                                ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::limit_text;

    #[test]
    fn limit_names_the_real_unlock_method() {
        assert!(limit_text(true, "hello").contains("Windows Hello"));
        assert!(!limit_text(false, "hello").contains("Hello"));
        assert!(!limit_text(true, "password").contains("Hello"));
        assert!(limit_text(false, "hello").contains("password"));
    }
}
