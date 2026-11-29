// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use gpui::{
    Context, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, FluentInfoBar, InfoBarSeverity, fluent_card};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body_strong, caption, title};
use crate::links;

pub enum HelpEvent {
    ShowIntroduction,
}

pub struct HelpView {
    no_shell: bool,
    status_message: Option<(bool, String)>,
}

impl EventEmitter<HelpEvent> for HelpView {}

impl HelpView {
    pub fn new(no_shell: bool) -> Self {
        Self {
            no_shell,
            status_message: None,
        }
    }

    fn open_user_guide(&mut self, cx: &mut Context<Self>) {
        match links::open_url(links::USER_GUIDE, self.no_shell) {
            Ok(()) => {
                self.status_message = Some((
                    false,
                    if self.no_shell {
                        format!("Link logged (--mock-no-shell): {}", links::USER_GUIDE)
                    } else {
                        "Opened user guide in your default browser.".to_string()
                    },
                ));
            }
            Err(e) => {
                self.status_message = Some((true, format!("Could not open link: {e}")));
            }
        }
        cx.notify();
    }
}

impl Render for HelpView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);

        div()
            .id("help-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(900.0))
                    .pt(px(8.0))
                    .px(px(24.0))
                    .pb(px(24.0))
                    .gap(px(8.0))
                    .child(
                        title("Help")
                            .text_color(t.text_primary)
                            .min_h(px(38.0))
                            .mb(px(4.0)),
                    )
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            h_flex()
                                .w_full()
                                .gap(px(16.0))
                                .items_center()
                                .justify_between()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.0))
                                        .child(body_strong("Introduction").text_color(t.text_primary))
                                        .child(
                                            caption(
                                                "Walk through capture, privacy controls, hotkeys, and initial setup again.",
                                            )
                                            .text_color(t.text_secondary),
                                        ),
                                )
                                .child(
                                    FluentButton::new("help-show-intro")
                                        .accent()
                                        .label("Show the introduction again")
                                        .on_click(cx.listener(|_this, _, _, cx| {
                                            cx.emit(HelpEvent::ShowIntroduction);
                                        })),
                                ),
                        ),
                    )
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            h_flex()
                                .w_full()
                                .gap(px(16.0))
                                .items_center()
                                .justify_between()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.0))
                                        .child(body_strong("User guide").text_color(t.text_primary))
                                        .child(
                                            caption("Read the BetterRecall user guide on GitHub.")
                                                .text_color(t.text_secondary),
                                        ),
                                )
                                .child(
                                    FluentButton::new("help-user-guide")
                                        .label("User guide")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_user_guide(cx);
                                        })),
                                ),
                        ),
                    )
                    .when_some(self.status_message.clone(), |col, (is_err, msg)| {
                        col.child(
                            FluentInfoBar::new(
                                "help-status-bar",
                                if is_err {
                                    InfoBarSeverity::Error
                                } else {
                                    InfoBarSeverity::Informational
                                },
                                "",
                                msg,
                            )
                            .closable(true)
                            .on_close(cx.listener(|this, _, _, cx| {
                                this.status_message = None;
                                cx.notify();
                            })),
                        )
                    }),
            )
    }
}
