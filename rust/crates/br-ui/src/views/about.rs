// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::time::{Duration, Instant};

use gpui::{
    Context, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentInfoBar, FluentToggleSwitch, InfoBarSeverity, fluent_card,
    render_content_dialog_focused, trap_tab,
};
use crate::fluent::page::page_column;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::i18n::{tr, trf};
use crate::links;
use crate::platform;
use crate::views::update_page::SettingsChangedCallback;

/// Countdown duration before "Turn on" is enabled in the Developer Mode confirmation dialog.
pub const DEV_MODE_COUNTDOWN_SECS: u64 = 10;

/// Pure state machine for the "Turn on Developer Mode?" 10-second countdown button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DevModeCountdown {
    total_secs: u64,
}

impl Default for DevModeCountdown {
    fn default() -> Self {
        Self::new()
    }
}

impl DevModeCountdown {
    pub const fn new() -> Self {
        Self {
            total_secs: DEV_MODE_COUNTDOWN_SECS,
        }
    }

    /// Whole seconds remaining (10 down to 0) after `elapsed`.
    pub fn remaining_secs(&self, elapsed: Duration) -> u64 {
        self.total_secs.saturating_sub(elapsed.as_secs())
    }

    /// True while the "Turn on" button must remain disabled.
    pub fn is_disabled(&self, elapsed: Duration) -> bool {
        self.remaining_secs(elapsed) > 0
    }

    /// Label for the "Turn on" button: `"Turn on (10)"` ... `"Turn on (1)"`, then `"Turn on"`.
    pub fn button_label(&self, elapsed: Duration) -> String {
        let rem = self.remaining_secs(elapsed);
        if rem > 0 {
            trf("Turn on ({0})", &[&rem])
        } else {
            tr("Turn on").to_string()
        }
    }
}

/// Pure key handling decision for the Developer Mode confirmation dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevModeDialogKeyAction {
    Cancel,
    Ignore,
}

/// Escape always cancels; Enter cancels when Cancel is focused (the default) or while Turn on is
/// still disabled by the countdown.
pub fn dev_mode_dialog_key_action(
    key: &str,
    cancel_focused: bool,
    turn_on_disabled: bool,
) -> DevModeDialogKeyAction {
    if key == "escape" || (key == "enter" && (cancel_focused || turn_on_disabled)) {
        DevModeDialogKeyAction::Cancel
    } else {
        DevModeDialogKeyAction::Ignore
    }
}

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
    on_settings_changed: SettingsChangedCallback,
    focus_handle: FocusHandle,
    dialog_buttons: (FocusHandle, FocusHandle),
    dev_dialog_opened_at: Option<Instant>,
    dev_dialog_busy: bool,
    dev_dialog_error: Option<String>,
}

impl AboutView {
    pub fn new(
        no_shell: bool,
        agent: std::sync::Arc<dyn crate::mock::AgentApi>,
        on_settings_changed: SettingsChangedCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(windows)]
        let windows_build = platform::shell::windows_build_string();
        #[cfg(not(windows))]
        let windows_build = "unknown".to_string();

        Self {
            no_shell,
            windows_build,
            status_message: None,
            agent,
            on_settings_changed,
            focus_handle: cx.focus_handle(),
            dialog_buttons: (
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
            ),
            dev_dialog_opened_at: None,
            dev_dialog_busy: false,
            dev_dialog_error: None,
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

    fn open_dev_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let opened = Instant::now();
        self.dev_dialog_opened_at = Some(opened);
        self.dev_dialog_error = None;
        window.focus(&self.dialog_buttons.1, cx);
        cx.notify();

        let countdown = DevModeCountdown::new();
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let keep_going = weak
                    .update(cx, |this, cx| {
                        if this.dev_dialog_opened_at != Some(opened) {
                            return false;
                        }
                        cx.notify();
                        countdown.is_disabled(opened.elapsed())
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn set_developer_mode(&mut self, enable: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.dev_dialog_busy {
            return;
        }
        self.dev_dialog_busy = true;
        self.dev_dialog_error = None;
        cx.notify();

        let agent = self.agent.clone();
        // DEVMODE-WIRE: if settings save returns ERR_PRESENCE_REQUIRED, prompt confirm-presence (Hello/password) and retry
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.set_bool_setting("developer.mode", enable) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.dev_dialog_busy = false;
                match res {
                    Ok(_) => {
                        this.dev_dialog_opened_at = None;
                        this.dev_dialog_error = None;
                        (this.on_settings_changed)(window, cx);
                    }
                    Err(e) => {
                        if enable {
                            this.dev_dialog_error = Some(e.message);
                        } else {
                            this.status_message = Some((true, e.message));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for AboutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let dev_mode_on = self.agent.settings().developer.mode;
        let countdown = DevModeCountdown::new();
        let dialog_elapsed = self.dev_dialog_opened_at.map(|opened| opened.elapsed());
        let turn_on_disabled = dialog_elapsed
            .is_some_and(|e| countdown.is_disabled(e))
            || self.dev_dialog_busy;

        if self.dev_dialog_opened_at.is_some()
            && !self.dialog_buttons.0.is_focused(window)
            && !self.dialog_buttons.1.is_focused(window)
        {
            window.focus(&self.dialog_buttons.1, cx);
        }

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

        let tab_weak = cx.entity().downgrade();
        let root = div()
            .id("about-root")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                if this.dev_dialog_opened_at.is_some() {
                    let cancel_focused = this.dialog_buttons.1.is_focused(window);
                    if dev_mode_dialog_key_action(
                        &ev.keystroke.key,
                        cancel_focused,
                        turn_on_disabled,
                    ) == DevModeDialogKeyAction::Cancel
                    {
                        this.dev_dialog_opened_at = None;
                        this.dev_dialog_error = None;
                        cx.notify();
                        cx.stop_propagation();
                    }
                }
            }));

        trap_tab(root, cx, move |_, window, cx| {
            let open = tab_weak
                .update(cx, |this, cx| {
                    let Some(opened) = this.dev_dialog_opened_at else {
                        return false;
                    };
                    let (primary, close) = this.dialog_buttons.clone();
                    let disabled =
                        DevModeCountdown::new().is_disabled(opened.elapsed()) || this.dev_dialog_busy;
                    let next = if disabled || primary.is_focused(window) {
                        close
                    } else {
                        primary
                    };
                    window.focus(&next, cx);
                    true
                })
                .unwrap_or(false);
            if !open {
                cx.propagate();
            }
        })
        .child(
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
                                                &crate::views::edition::edition(
                                                    &self.agent.settings(),
                                                )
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
                                        body(tr("Licence: AGPL-3.0-only"))
                                            .text_color(t.text_secondary),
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
                                                caption(tr(
                                                    "Donate to or sponsor Celarvel, the team behind BetterRecall",
                                                ))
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
                        // Developer Mode card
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
                                                body_strong(tr("Developer Mode"))
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                caption(tr(
                                                    "Test vectors instead of models, and security checks relaxed for testing. Search results are meaningless.",
                                                ))
                                                .text_color(t.text_secondary),
                                            ),
                                    )
                                    .child(
                                        FluentToggleSwitch::new(
                                            "about-developer-mode",
                                            dev_mode_on,
                                        )
                                        .disabled(self.dev_dialog_busy)
                                        .accessible_name(tr("Developer Mode"))
                                        .on_toggle({
                                            let weak = cx.entity().downgrade();
                                            move |next, window, cx| {
                                                let _ = weak.update(cx, |this, cx| {
                                                    if next {
                                                        this.open_dev_dialog(window, cx);
                                                    } else {
                                                        this.set_developer_mode(false, window, cx);
                                                    }
                                                });
                                            }
                                        }),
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
                ),
        )
        .when_some(dialog_elapsed, |el, elapsed| {
            let err_msg = self.dev_dialog_error.clone();
            let dialog_body = v_flex()
                .gap(px(10.0))
                .child(
                    body(tr(
                        "Developer Mode turns off protections that get in the way of testing: the unlock password and Windows Hello, confirmation prompts for privacy changes, the check that restores privacy settings changed outside the app, and stopping on damaged or changed program files. It also replaces the AI models with test vectors.",
                    ))
                    .text_color(t.text_primary),
                )
                .child(
                    body(tr(
                        "While it is on, BetterRecall's security, privacy and integrity are not guaranteed. They stay not guaranteed after you turn it off, until you delete all BetterRecall data (Settings > Danger zone, or uninstall with data removal) and reinstall the app.",
                    ))
                    .text_color(t.text_primary),
                )
                .when_some(err_msg, |col, msg| {
                    col.child(caption(msg).text_color(t.system_critical))
                })
                .into_any_element();

            el.child(render_content_dialog_focused(
                "about-dev-mode-dialog",
                tr("Turn on Developer Mode?"),
                dialog_body,
                countdown.button_label(elapsed),
                tr("Cancel"),
                true,
                turn_on_disabled,
                &t,
                cx.listener(|this, _, window, cx| {
                    this.set_developer_mode(true, window, cx);
                }),
                cx.listener(|this, _, _, cx| {
                    this.dev_dialog_opened_at = None;
                    this.dev_dialog_error = None;
                    cx.notify();
                }),
                &self.dialog_buttons,
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_disables_turn_on_for_ten_seconds() {
        let c = DevModeCountdown::new();
        assert!(c.is_disabled(Duration::from_secs(0)));
        assert_eq!(c.remaining_secs(Duration::from_secs(0)), 10);
        assert_eq!(c.button_label(Duration::from_secs(0)), "Turn on (10)");

        assert!(c.is_disabled(Duration::from_secs(9)));
        assert_eq!(c.remaining_secs(Duration::from_secs(9)), 1);
        assert_eq!(c.button_label(Duration::from_secs(9)), "Turn on (1)");

        assert!(!c.is_disabled(Duration::from_secs(10)));
        assert_eq!(c.remaining_secs(Duration::from_secs(10)), 0);
        assert_eq!(c.button_label(Duration::from_secs(10)), "Turn on");

        assert!(!c.is_disabled(Duration::from_secs(25)));
        assert_eq!(c.button_label(Duration::from_secs(25)), "Turn on");
    }

    #[test]
    fn dialog_escape_and_enter_cancel() {
        // Escape always cancels.
        assert_eq!(
            dev_mode_dialog_key_action("escape", true, true),
            DevModeDialogKeyAction::Cancel
        );
        assert_eq!(
            dev_mode_dialog_key_action("escape", false, false),
            DevModeDialogKeyAction::Cancel
        );
        // Enter cancels when Cancel is focused (default) or while Turn on is disabled.
        assert_eq!(
            dev_mode_dialog_key_action("enter", true, true),
            DevModeDialogKeyAction::Cancel
        );
        assert_eq!(
            dev_mode_dialog_key_action("enter", true, false),
            DevModeDialogKeyAction::Cancel
        );
        assert_eq!(
            dev_mode_dialog_key_action("enter", false, true),
            DevModeDialogKeyAction::Cancel
        );
        // When Turn on is enabled and focused (Cancel not focused), Enter does not cancel.
        assert_eq!(
            dev_mode_dialog_key_action("enter", false, false),
            DevModeDialogKeyAction::Ignore
        );
    }
}
