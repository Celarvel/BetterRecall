// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `ConsentPage.xaml(.cs)` port (`--page consent` and `--mock-firstrun`):
//! First-run consent explanation ("Before BetterRecall starts"), 3 info cards, "The limit"
//! Warning InfoBar, "I agree, start capturing" / "Not now", and post-consent Benchmark offer.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::args::Page;
use crate::fluent::controls::{FluentButton, FluentInfoBar, InfoBarSeverity, fluent_card};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, title};
use crate::mock::AgentApi;
use crate::views::settings::SettingsNavigateCb;

pub type ConsentHideCb = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct ConsentView {
    agent: Arc<dyn AgentApi>,
    on_navigate: SettingsNavigateCb,
    on_not_now: ConsentHideCb,
    consented_here: bool,
    error: Option<String>,
    focus_handle: FocusHandle,
}

impl ConsentView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        on_navigate: SettingsNavigateCb,
        on_not_now: ConsentHideCb,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle().tab_stop(true);
        Self {
            agent,
            on_navigate,
            on_not_now,
            consented_here: false,
            error: None,
            focus_handle,
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.consented_here = false;
        self.error = None;
        cx.notify();
    }
}

impl Render for ConsentView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let on_not_now = self.on_not_now.clone();
        let on_nav_bench = self.on_navigate.clone();
        let on_nav_skip = self.on_navigate.clone();

        div()
            .id("consent-scroll")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(991.0))
                    .pt(px(8.0))
                    .px(px(24.0))
                    .pb(px(24.0))
                    .gap(px(14.0))
                    .child(
                        title("Before BetterRecall starts")
                            .text_color(t.text_primary)
                            .min_h(px(38.0))
                            .mb(px(12.0)),
                    )
                    .child(
                        body("BetterRecall keeps a searchable history of what you see and hear on this PC. Nothing is captured until you agree.")
                            .text_color(t.text_primary),
                    )
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            v_flex()
                                .w_full()
                                .gap(px(6.0))
                                .child(body_strong("What is captured").text_color(t.text_primary))
                                .child(
                                    body("• A screen image (keyframe) about every 2 seconds while the screen changes, with the window title and app name.")
                                        .text_color(t.text_primary),
                                )
                                .child(
                                    body("• The last 2 minutes of screen video and desktop audio, in memory only. It reaches disk only when you save a replay.")
                                        .text_color(t.text_primary),
                                )
                                .child(
                                    body("• Audio transcripts, only if you turn on system audio or the microphone in Settings.")
                                        .text_color(t.text_primary),
                                )
                                .child(
                                    body("• The text on each kept screen image, read on this PC (OCR) and stored encrypted for search. Screen images are also searched by an AI model that runs on this PC.")
                                        .text_color(t.text_primary),
                                ),
                        ),
                    )
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            v_flex()
                                .w_full()
                                .gap(px(6.0))
                                .child(body_strong("Where it is stored").text_color(t.text_primary))
                                .child(
                                    body("• Only on this PC, in your user profile (%LOCALAPPDATA%\\BetterRecall), encrypted with a key protected by the TPM, a passphrase or Windows.")
                                        .text_color(t.text_primary),
                                )
                                .child(
                                    body("• Kept for 30 days by default. You can delete a time range, an app, or everything at any time.")
                                        .text_color(t.text_primary),
                                )
                                .child(
                                    body("• BetterRecall makes no network connections while Cloud describe is off, which is the default. Turned on in Settings, it sends only what you approve to the AI provider you choose.")
                                        .text_color(t.text_primary),
                                ),
                        ),
                    )
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            v_flex()
                                .w_full()
                                .gap(px(6.0))
                                .child(body_strong("What is never captured").text_color(t.text_primary))
                                .child(
                                    body("• Password managers, remote desktop, sign-in and UAC screens, and private browser windows.")
                                        .text_color(t.text_primary),
                                )
                                .child(
                                    body("• Explicit images are filtered out before indexing. BetterRecall's own windows are hidden from capture.")
                                        .text_color(t.text_primary),
                                ),
                        ),
                    )
                    .child(
                        FluentInfoBar::new(
                            "consent-limit-bar",
                            InfoBarSeverity::Warning,
                            "The limit",
                            "Windows Hello unlock protects your history from disk theft and from other accounts. It cannot protect it from malware running as you while you are signed in.",
                        )
                        .closable(false),
                    )
                    .when(!self.consented_here, |col| {
                        col.child(
                            h_flex()
                                .gap(px(8.0))
                                .items_center()
                                .child(
                                    FluentButton::new("consent-agree-btn")
                                        .accent()
                                        .label("I agree, start capturing")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            match this.agent.consent() {
                                                Ok(()) => {
                                                    this.error = None;
                                                    this.consented_here = true;
                                                }
                                                Err(e) => {
                                                    this.error = Some(e.message);
                                                }
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    FluentButton::new("consent-not-now-btn")
                                        .label("Not now")
                                        .on_click(move |_, window, cx| {
                                            on_not_now(window, cx);
                                        }),
                                ),
                        )
                    })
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
                                        body_strong("Tune BetterRecall for this PC?")
                                            .text_color(t.text_primary),
                                    )
                                    .child(
                                        body("A benchmark measures your graphics adapters and AI devices and proposes settings. It takes a few minutes and changes nothing until you apply.")
                                            .text_color(t.text_primary),
                                    )
                                    .child(
                                        h_flex()
                                            .gap(px(8.0))
                                            .child(
                                                FluentButton::new("consent-bench-run")
                                                    .accent()
                                                    .label("Run benchmark now")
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
                                                    .label("Skip")
                                                    .on_click(move |_, window, cx| {
                                                        on_nav_skip(Page::Home, None, window, cx);
                                                    }),
                                            ),
                                    ),
                            ),
                        )
                    }),
            )
    }
}
