// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use gpui::{
    AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, FluentInfoBar, InfoBarSeverity, fluent_card};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::links;
use crate::motion;
use crate::platform;
use crate::theme::NativeThemeInfo;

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
                        format!("Link logged (--mock-no-shell): {url}")
                    } else {
                        "Opened in your default browser.".to_string()
                    },
                ));
            }
            Err(e) => {
                self.status_message = Some((true, format!("Could not open link: {e}")));
            }
        }
        cx.notify();
    }

    /// Sweep 12 Dc10: the agent's real device, capture state, Instant replay and warning codes.
    fn diagnostics_state(&self) -> links::DiagnosticsState {
        use crate::mock::AgentErrorKind;
        let conn = self.agent.connection_state();
        let connected = self.agent.has_status()
            && !matches!(conn, AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted);
        if !connected {
            return links::DiagnosticsState::default();
        }
        let st = self.agent.status();
        links::DiagnosticsState {
            connected,
            device: st.device.clone(),
            capture: crate::mock::types::status_state_parts(&st, self.agent.now()).join(", "),
            instant_replay: crate::views::edition::is_on(
                br_contracts::Feature::InstantReplay,
                &self.agent.settings(),
            ) && self.agent.settings().replay.enabled,
            warnings: st.warnings.clone(),
        }
    }

    /// Sweep 12 V12: the cached status can lag the agent (a warning such as
    /// `replay-text-unchecked` that appeared with no status push), so the status is read fresh
    /// before the warning codes are written.
    fn copy_diagnostics(&mut self, cx: &mut Context<Self>) {
        if !self.agent.is_live() {
            self.write_diagnostics(cx);
            return;
        }
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            cx.background_spawn(async move { agent.refresh_status() })
                .await;
            let _ = weak.update(cx, |this, cx| this.write_diagnostics(cx));
        })
        .detach();
    }

    fn write_diagnostics(&mut self, cx: &mut Context<Self>) {
        let theme_mode = match cx.try_global::<NativeThemeInfo>() {
            Some(NativeThemeInfo { label: Some(l), .. }) => l,
            Some(i) if i.high_contrast => "High Contrast",
            Some(i) if i.is_dark => "Dark",
            Some(_) => "Light",
            None => "Unknown",
        };
        let motion_mode = motion::current_mode(cx).as_str();
        let text = links::format_diagnostics(
            env!("CARGO_PKG_VERSION"),
            &self.windows_build,
            theme_mode,
            motion_mode,
            &self.diagnostics_state(),
        );

        let result = platform::clipboard::copy_text_excluded(&text);
        if self.no_shell {
            eprintln!("clipboard-diagnostics {} bytes", text.len());
        }
        match result {
            Ok(()) => {
                self.status_message = Some((
                    false,
                    "Copied diagnostics to clipboard (excluded from clipboard history)."
                        .to_string(),
                ));
            }
            Err(e) => {
                self.status_message = Some((true, format!("Clipboard error: {e}")));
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
                            .child(body_strong(heading).text_color(t.text_primary))
                            .child(caption(desc).text_color(t.text_secondary)),
                    )
                    .child(
                        FluentButton::new(id)
                            .label(btn_label)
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
                v_flex()
                    .w_full()
                    .max_w(px(900.0))
                    .pt(px(8.0))
                    .px(px(24.0))
                    .pb(px(24.0))
                    .gap(px(8.0))
                    .child(
                        title("About BetterRecall")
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
                                    body_strong(format!(
                                        "Version {} \u{b7} {}",
                                        env!("CARGO_PKG_VERSION"),
                                        crate::views::edition::edition(&self.agent.settings())
                                            .product_name()
                                    ))
                                        .text_color(t.text_primary),
                                )
                                .child(
                                    body("Publisher: Celarvel")
                                        .text_color(t.text_secondary),
                                )
                                .child(
                                    body("Licence: AGPL-3.0-only").text_color(t.text_secondary),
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
                    // Dc10: no Support row while the link is a placeholder (TODO(user): real link in links.rs).
                    .when(links::support_link_ready(), |d| {
                        d.child(link_row(
                            "about-support",
                            "Support development",
                            "Help fund BetterRecall development",
                            "Support development",
                            links::SUPPORT.to_string(),
                            cx,
                        ))
                    })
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
                                        .child(body_strong("Diagnostics").text_color(t.text_primary))
                                        .child(
                                            caption(
                                                "Copies versions, theme and motion mode, capture state and warning codes, with no paths, titles, or secrets.",
                                            )
                                            .text_color(t.text_secondary),
                                        ),
                                )
                                .child(
                                    FluentButton::new("about-copy-diagnostics")
                                        .accent()
                                        .label("Copy diagnostics")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copy_diagnostics(cx);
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
