// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use gpui::{
    Context, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, FluentInfoBar, InfoBarSeverity, fluent_card};
use crate::fluent::page::page_column;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::i18n::{tr, trf};
use crate::links;
use crate::platform;

/// About asks the shell to open the donation prompt.
pub enum AboutEvent {
    ShowDonate,
}

impl EventEmitter<AboutEvent> for AboutView {}

pub struct AboutView {
    no_shell: bool,
    windows_build: String,
    status_message: Option<(bool, String)>,
    agent: std::sync::Arc<dyn crate::mock::AgentApi>,
}

impl AboutView {
    pub fn new(no_shell: bool, agent: std::sync::Arc<dyn crate::mock::AgentApi>) -> Self {
        #[cfg(windows)]
        let windows_build = platform::shell::windows_build_string();
        #[cfg(not(windows))]
        let windows_build = "unknown".to_string();

        Self {
            no_shell,
            windows_build,
            status_message: None,
            agent,
        }
    }

    fn open_link(&mut self, url: &str, cx: &mut Context<Self>) {
        match links::open_url(url, self.no_shell) {
            Ok(()) => {
                self.status_message = Some((
                    false,
                    if self.no_shell {
                        trf("Link logged (--mock-no-shell): {0}", &[&url])
                    } else {
                        tr("Opened in your default browser.").to_string()
                    },
                ));
            }
            Err(e) => {
                self.status_message = Some((true, trf("Could not open link: {0}", &[&e])));
            }
        }
        cx.notify();
    }
}

impl Render for AboutView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);

        let link_row = |id: &'static str,
                        heading: &'static str,
                        desc: &'static str,
                        btn_label: &'static str,
                        url: String,
                        cx: &mut Context<Self>| {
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
                            .child(body_strong(tr(heading)).text_color(t.text_primary))
                            .child(caption(tr(desc)).text_color(t.text_secondary)),
                    )
                    .child(
                        FluentButton::new(id)
                            .label(tr(btn_label))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_link(&url, cx);
                            })),
                    ),
            )
        };

        let bug_report_url =
            links::build_bug_report_url(env!("CARGO_PKG_VERSION"), &self.windows_build);

        div()
            .id("about-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(
                page_column()
                    .gap(px(8.0))
                    .child(
                        title(tr("About BetterRecall"))
                            .text_color(t.text_primary)
                            .min_h(px(38.0))
                            .mb(px(4.0)),
                    )
                    .child(
                        fluent_card(&t).p(px(16.0)).child(
                            v_flex()
                                .gap(px(4.0))
                                .child(
                                    // Plan 0.4.2 item 9: the edition next to the version.
                                    body_strong(trf(
                                        "Version {0} \u{b7} {1}",
                                        &[
                                            &env!("CARGO_PKG_VERSION"),
                                            &crate::views::edition::edition(&self.agent.settings())
                                                .product_name(),
                                        ],
                                    ))
                                        .text_color(t.text_primary),
                                )
                                .child(
                                    body(tr("Publisher: Celarvel"))
                                        .text_color(t.text_secondary),
                                )
                                .child(
                                    body(tr("Licence: AGPL-3.0-only")).text_color(t.text_secondary),
                                ),
                        ),
                    )
                    .child(link_row(
                        "about-website",
                        "Celarvel",
                        "celarvel.com",
                        "Open",
                        links::WEBSITE.to_string(),
                        cx,
                    ))
                    .child(link_row(
                        "about-github",
                        "GitHub",
                        "Source code, releases, and issue tracker",
                        "Open",
                        links::GITHUB.to_string(),
                        cx,
                    ))
                    .child(link_row(
                        "about-models",
                        "Models on Hugging Face",
                        "Local OCR, speech, and embedding weights",
                        "Open",
                        links::MODELS.to_string(),
                        cx,
                    ))
                    .child(link_row(
                        "about-licences",
                        "Licences",
                        "AGPL-3.0-only and third-party notices",
                        "Open",
                        links::LICENCES.to_string(),
                        cx,
                    ))
                    .child(link_row(
                        "about-report-problem",
                        "Report a problem",
                        "Opens a pre-filled GitHub issue with version and Windows build only",
                        "Report a problem",
                        bug_report_url,
                        cx,
                    ))
                    // 0.4.4: the Donate button opens the donation prompt.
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
                                        .child(
                                            body_strong(tr("Support BetterRecall"))
                                                .text_color(t.text_primary),
                                        )
                                        .child(
                                            caption(tr("Donate to or sponsor Celarvel, the team behind BetterRecall"))
                                                .text_color(t.text_secondary),
                                        ),
                                )
                                .child(
                                    FluentButton::new("about-donate")
                                        .label(tr("\u{2764}\u{FE0F} Donate"))
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(AboutEvent::ShowDonate);
                                        })),
                                ),
                        ),
                    )
                    .when_some(self.status_message.clone(), |col, (is_err, msg)| {
                        col.child(
                            FluentInfoBar::new(
                                "about-status-bar",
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
