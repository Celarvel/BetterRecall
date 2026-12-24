// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, input::InputState, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentInfoBar, FluentToggleSwitch, InfoBarSeverity, fluent_card,
    render_content_dialog_focused, trap_tab,
};
use crate::fluent::page::page_column;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption};
use crate::i18n::{tr, trf};
use crate::links;
use crate::mock::{AgentApi, AgentErrorKind, AgentErrors, friendly_error_text};
use crate::platform;
use crate::platform::dev_mode::DevModeMachineFlag;
use crate::views::presence::{
    DialogEpoch, DialogTicket, HelloPresenceOutcome, PRESENCE_CANCEL_TEXT, PRESENCE_QUESTION_TEXT, PresenceStart, classify_hello_presence,
    decide_presence_start, render_presence_password_dialog,
};
use crate::views::update_page::{SettingsChangedCallback, UpdateView};

pub const DEV_MODE_COUNTDOWN_SECS: u64 = 10;

pub const UAC_DECLINED_TEXT: &str =
    "Developer Mode was not turned on: administrator approval was not given.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevModeFlowOutcome {
    Enabled,
    Disabled,
    #[cfg_attr(not(test), allow(dead_code))]
    PresenceFailed(String),
    UacDeclined(String),
    Error(String),
}

// PRIVACY: Developer Mode lowers protection, so a dialog closed before the administrator prompt leaves it off.
fn finish_enable_if_open(
    agent: &dyn AgentApi,
    flag: &dyn DevModeMachineFlag,
    ticket: &DialogTicket,
) -> Option<DevModeFlowOutcome> {
    if !ticket.is_open() {
        let _ = agent.set_bool_setting("developer.mode", false);
        return None;
    }
    Some(finish_enable_developer_mode_uac(agent, flag))
}

pub fn finish_enable_developer_mode_uac(
    agent: &dyn AgentApi,
    flag: &dyn DevModeMachineFlag,
) -> DevModeFlowOutcome {
    let uac_ok = flag.create_elevated().is_ok();
    if !uac_ok || !flag.is_present() {
        let _ = agent.set_bool_setting("developer.mode", false);
        return DevModeFlowOutcome::UacDeclined(tr(UAC_DECLINED_TEXT).to_string());
    }
    let _ = agent.status();
    DevModeFlowOutcome::Enabled
}

#[cfg(test)]
pub fn run_enable_developer_mode(
    agent: &dyn AgentApi,
    flag: &dyn DevModeMachineFlag,
    confirm_presence: impl FnOnce() -> Result<(), crate::mock::AgentError>,
) -> DevModeFlowOutcome {
    match crate::views::presence::run_with_presence_retry(
        || agent.set_bool_setting("developer.mode", true),
        confirm_presence,
    ) {
        Ok(_) => finish_enable_developer_mode_uac(agent, flag),
        Err((err, true)) => DevModeFlowOutcome::PresenceFailed(err.message),
        Err((err, false)) => DevModeFlowOutcome::Error(err.message),
    }
}

pub fn run_disable_developer_mode(
    agent: &dyn AgentApi,
    flag: &dyn DevModeMachineFlag,
) -> DevModeFlowOutcome {
    if let Err(e) = flag.delete() {
        br_core::Log::warn_err("developer mode machine flag delete failed", &e);
    }
    if let Err(e) = agent.set_bool_setting("inference.fake", false) {
        br_core::Log::warn_err("fake inference disable failed", &e.message);
    }
    match agent.set_bool_setting("developer.mode", false) {
        Ok(_) => DevModeFlowOutcome::Disabled,
        Err(e) => DevModeFlowOutcome::Error(e.message),
    }
}

pub fn fake_switch_visible(dev_mode_active: bool) -> bool {
    dev_mode_active
}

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

    pub fn remaining_secs(&self, elapsed: Duration) -> u64 {
        self.total_secs.saturating_sub(elapsed.as_secs())
    }

    pub fn is_disabled(&self, elapsed: Duration) -> bool {
        self.remaining_secs(elapsed) > 0
    }

    pub fn button_label(&self, elapsed: Duration) -> String {
        let rem = self.remaining_secs(elapsed);
        if rem > 0 {
            trf("Turn on ({0})", &[&rem])
        } else {
            tr("Turn on").to_string()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevModeDialogKeyAction {
    Cancel,
    Ignore,
}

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

pub enum AboutEvent {
    ShowDonate,
    OpenSettings(&'static str),
}

impl EventEmitter<AboutEvent> for AboutView {}

pub struct AboutView {
    no_shell: bool,
    windows_build: String,
    status_message: Option<(bool, String)>,
    agent: Arc<dyn AgentApi>,
    machine_flag: Arc<dyn DevModeMachineFlag>,
    on_settings_changed: SettingsChangedCallback,
    update_view: Entity<UpdateView>,
    focus_handle: FocusHandle,
    dialog_buttons: (FocusHandle, FocusHandle),
    presence_input: Entity<InputState>,
    presence_dialog: Option<Option<String>>,
    dev_dialog_opened_at: Option<Instant>,
    dev_epoch: DialogEpoch,
    dev_dialog_busy: bool,
    dev_dialog_error: Option<String>,
}

impl AboutView {
    pub fn new(
        no_shell: bool,
        agent: Arc<dyn AgentApi>,
        machine_flag: Arc<dyn DevModeMachineFlag>,
        on_settings_changed: SettingsChangedCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(windows)]
        let windows_build = platform::shell::windows_build_string();
        #[cfg(not(windows))]
        let windows_build = "unknown".to_string();

        let presence_input =
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Unlock password")));
        let update_view = cx.new(|cx| {
            UpdateView::new(agent.clone(), on_settings_changed.clone(), window, cx).with_embedded(true)
        });

        Self {
            no_shell,
            windows_build,
            status_message: None,
            agent,
            machine_flag,
            on_settings_changed,
            update_view,
            focus_handle: cx.focus_handle(),
            dialog_buttons: (
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
            ),
            presence_input,
            presence_dialog: None,
            dev_dialog_opened_at: None,
            dev_epoch: DialogEpoch::default(),
            dev_dialog_busy: false,
            dev_dialog_error: None,
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.update_view.update(cx, |v, cx| v.reload(cx));
    }

    pub fn drop_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_view.update(cx, |v, cx| v.drop_prompts(window, cx));
    }

    pub fn show_whats_new(&mut self, cx: &mut Context<Self>) {
        self.update_view.update(cx, |v, cx| v.open_changelog(cx));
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

    fn close_dev_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dev_epoch.close();
        self.dev_dialog_opened_at = None;
        self.dev_dialog_error = None;
        self.presence_dialog = None;
        self.presence_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        cx.notify();
    }

    fn cancel_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dev_epoch.close();
        self.presence_dialog = None;
        self.presence_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.dev_dialog_error = Some(tr(PRESENCE_CANCEL_TEXT).to_string());
        cx.notify();
    }

    fn open_presence_password_dialog(
        &mut self,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.presence_input.update(cx, |i, cx| {
            i.set_value(String::new(), window, cx);
            i.set_placeholder(tr("Unlock password"), window, cx);
            i.focus(window, cx);
        });
        self.presence_dialog = Some(error);
    }

    fn enable_developer_mode(
        &mut self,
        allow_presence_retry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dev_dialog_busy {
            return;
        }
        self.dev_dialog_busy = true;
        self.dev_dialog_error = None;
        let ticket = self.dev_epoch.ticket();
        cx.notify();

        let agent = self.agent.clone();
        let flag = self.machine_flag.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let save_res = cx
                .background_spawn({
                    let agent = agent.clone();
                    async move { agent.set_bool_setting("developer.mode", true) }
                })
                .await;

            match save_res {
                Ok(_) => {
                    let outcome = cx
                        .background_spawn({
                            let ticket = ticket.clone();
                            async move { finish_enable_if_open(agent.as_ref(), flag.as_ref(), &ticket) }
                        })
                        .await;
                    let _ = weak.update_in(cx, |this, window, cx| {
                        this.dev_dialog_busy = false;
                        let Some(outcome) = outcome.filter(|_| ticket.is_open()) else {
                            this.disable_developer_mode(window, cx);
                            return;
                        };
                        match outcome {
                            DevModeFlowOutcome::Enabled => {
                                this.dev_dialog_opened_at = None;
                                this.dev_dialog_error = None;
                                this.presence_dialog = None;
                                this.status_message = None;
                                (this.on_settings_changed)(window, cx);
                            }
                            DevModeFlowOutcome::UacDeclined(msg) => {
                                this.dev_dialog_opened_at = None;
                                this.dev_dialog_error = None;
                                this.presence_dialog = None;
                                this.status_message = Some((true, msg));
                                (this.on_settings_changed)(window, cx);
                            }
                            DevModeFlowOutcome::Error(msg)
                            | DevModeFlowOutcome::PresenceFailed(msg) => {
                                this.dev_dialog_error = Some(msg);
                            }
                            DevModeFlowOutcome::Disabled => {}
                        }
                        cx.notify();
                    });
                }
                Err(err)
                    if allow_presence_retry
                        && AgentErrors::is_presence_required(&err.message) =>
                {
                    let _ = weak.update_in(cx, |this, window, cx| {
                        if !ticket.is_open() {
                            this.dev_dialog_busy = false;
                            cx.notify();
                            return;
                        }
                        match decide_presence_start(this.agent.as_ref()) {
                            PresenceStart::NeedsPassword => {
                                this.dev_dialog_busy = false;
                                this.open_presence_password_dialog(None, window, cx);
                                cx.notify();
                            }
                            PresenceStart::RunHello => {
                                let agent = this.agent.clone();
                                cx.spawn_in(window, async move |weak, cx| {
                                    let confirm_res = cx
                                        .background_spawn({
                                            let ticket = ticket.clone();
                                            async move { agent.confirm_presence_until(None, ticket.cancel_token()) }
                                        })
                                        .await;
                                    let _ = weak.update_in(cx, |this, window, cx| {
                                        this.dev_dialog_busy = false;
                                        if !ticket.is_open() {
                                            cx.notify();
                                            return;
                                        }
                                        match classify_hello_presence(
                                            confirm_res,
                                            this.agent.password_status().set,
                                        ) {
                                            HelloPresenceOutcome::Confirmed => {
                                                this.enable_developer_mode(false, window, cx);
                                            }
                                            HelloPresenceOutcome::FallbackToPassword => {
                                                this.open_presence_password_dialog(
                                                    None, window, cx,
                                                );
                                            }
                                            HelloPresenceOutcome::Cancelled(detail) => {
                                                this.dev_dialog_error =
                                                    Some(detail.unwrap_or_else(|| tr(PRESENCE_CANCEL_TEXT).to_string()));
                                            }
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            }
                        }
                    });
                }
                Err(e) => {
                    let _ = weak.update_in(cx, |this, _window, cx| {
                        this.dev_dialog_busy = false;
                        if ticket.is_open() {
                            this.dev_dialog_error =
                                Some(friendly_error_text(e.kind, Some(&e.message)));
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn disable_developer_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dev_dialog_busy {
            return;
        }
        self.dev_dialog_busy = true;
        self.dev_dialog_error = None;
        cx.notify();

        let agent = self.agent.clone();
        let flag = self.machine_flag.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let outcome = cx
                .background_spawn(async move {
                    run_disable_developer_mode(agent.as_ref(), flag.as_ref())
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.dev_dialog_busy = false;
                match outcome {
                    DevModeFlowOutcome::Disabled => {
                        this.dev_dialog_opened_at = None;
                        this.dev_dialog_error = None;
                        (this.on_settings_changed)(window, cx);
                    }
                    DevModeFlowOutcome::Error(msg)
                    | DevModeFlowOutcome::UacDeclined(msg)
                    | DevModeFlowOutcome::PresenceFailed(msg) => {
                        this.status_message = Some((true, msg));
                    }
                    DevModeFlowOutcome::Enabled => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_fake_inference(&mut self, value: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.dev_dialog_busy {
            return;
        }
        self.dev_dialog_busy = true;
        cx.notify();

        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.set_bool_setting("inference.fake", value) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.dev_dialog_busy = false;
                match res {
                    Ok(_) => {
                        this.status_message = None;
                        (this.on_settings_changed)(window, cx);
                    }
                    Err(e) => {
                        this.status_message =
                            Some((true, friendly_error_text(e.kind, Some(&e.message))));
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
        let settings = self.agent.settings();
        let dev_mode_on = br_contracts::developer::active_with(
            settings.developer.mode,
            self.machine_flag.is_present(),
        );
        let fake_inference_on = settings.inference.fake;
        let countdown = DevModeCountdown::new();
        let dialog_elapsed = self.dev_dialog_opened_at.map(|opened| opened.elapsed());
        let turn_on_disabled = dialog_elapsed
            .is_some_and(|e| countdown.is_disabled(e))
            || self.dev_dialog_busy;

        if dev_dialog_owns_keys(self.dev_dialog_opened_at.is_some(), self.presence_dialog.is_some())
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

        let conn = self.agent.connection_state();
        let guarantee = if matches!(conn, AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted) {
            Err(friendly_error_text(conn, None))
        } else if !self.agent.has_status() {
            Err(tr("Connecting to BetterRecall…").to_string())
        } else {
            Ok(crate::views::notices::guarantee_status(&settings, self.agent.status().exits))
        };
        let guarantee_card = fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
            h_flex()
                .w_full()
                .gap(px(6.0))
                .child(body_strong(tr("No-network guarantee")).text_color(t.text_primary))
                .map(|col| match &guarantee {
                    Ok(g) => {
                        let color = if g.on { t.text_secondary } else { t.system_caution };
                        col.children(g.lines.iter().enumerate().map(|(i, &(line, group))| {
                            h_flex()
                                .w_full()
                                .gap(px(16.0))
                                .items_center()
                                .justify_between()
                                .child(div().flex_1().min_w_0().child(caption(line).text_color(color)))
                                .child(
                                    FluentButton::new(("about-guarantee", i))
                                        .label(tr("Open"))
                                        .accessible_name(line)
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            cx.emit(AboutEvent::OpenSettings(group));
                                        })),
                                )
                        }))
                    }
                    Err(text) => col.child(caption(text.clone()).text_color(t.text_secondary)),
                }),
        );

        let bug_report_url =
            links::build_bug_report_url(env!("CARGO_PKG_VERSION"), &self.windows_build);
        let update_dialog = if self.update_view.read(cx).has_dialog() {
            self.update_view
                .update(cx, |u, cx| u.render_dialog(&t, window, cx))
        } else {
            None
        };

        let tab_weak = cx.entity().downgrade();
        let root = div()
            .id("about-root")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                if this.presence_dialog.is_some() {
                    if ev.keystroke.key == "escape" {
                        this.cancel_presence(window, cx);
                        cx.stop_propagation();
                    }
                } else if this.dev_dialog_opened_at.is_some() {
                    let cancel_focused = this.dialog_buttons.1.is_focused(window);
                    if dev_mode_dialog_key_action(
                        &ev.keystroke.key,
                        cancel_focused,
                        turn_on_disabled,
                    ) == DevModeDialogKeyAction::Cancel
                    {
                        this.close_dev_dialog(window, cx);
                        cx.stop_propagation();
                    }
                } else if ev.keystroke.key == "escape"
                    && this.update_view.read(cx).has_dialog()
                {
                    this.update_view
                        .update(cx, |u, cx| u.close_dialog(window, cx));
                    cx.stop_propagation();
                }
            }));

        trap_tab(root, cx, move |_, window, cx| {
            let open = tab_weak
                .update(cx, |this, cx| {
                    let Some(opened) = this.dev_dialog_opened_at else {
                        return false;
                    };
                    if !dev_dialog_owns_keys(true, this.presence_dialog.is_some()) {
                        return false;
                    }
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
                            fluent_card(&t).p(px(16.0)).child(
                                v_flex()
                                    .w_full()
                                    .gap(px(12.0))
                                    .child(
                                        v_flex()
                                            .gap(px(4.0))
                                            .child(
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
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(1.0))
                                            .bg(t.divider_stroke_default),
                                    )
                                    .child(self.update_view.clone()),
                            ),
                        )
                        .child(guarantee_card)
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
                        .child(
                            fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                                v_flex()
                                    .w_full()
                                    .gap(px(12.0))
                                    .child(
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
                                                            "Security checks relaxed for testing. Security and privacy are not guaranteed while it is on.",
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
                                                                this.disable_developer_mode(
                                                                    window, cx,
                                                                );
                                                            }
                                                        });
                                                    }
                                                }),
                                            ),
                                    )
                                    .when(fake_switch_visible(dev_mode_on), |col| {
                                        col.child(
                                            div()
                                                .w_full()
                                                .h(px(1.0))
                                                .bg(t.divider_stroke_default),
                                        )
                                        .child(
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
                                                            body_strong(tr("Fake inference"))
                                                                .text_color(t.text_primary),
                                                        )
                                                        .child(
                                                            caption(tr(
                                                                "Search, text recognition and redaction return placeholder results. For testing only.",
                                                            ))
                                                            .text_color(t.text_secondary),
                                                        ),
                                                )
                                                .child(
                                                    FluentToggleSwitch::new(
                                                        "about-fake-inference",
                                                        fake_inference_on,
                                                    )
                                                    .disabled(self.dev_dialog_busy)
                                                    .accessible_name(tr("Fake inference"))
                                                    .on_toggle({
                                                        let weak = cx.entity().downgrade();
                                                        move |next, window, cx| {
                                                            let _ = weak.update(cx, |this, cx| {
                                                                this.set_fake_inference(
                                                                    next, window, cx,
                                                                );
                                                            });
                                                        }
                                                    }),
                                                ),
                                        )
                                    }),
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
                        "Developer Mode turns off protections that get in the way of testing: the unlock password and Windows Hello, confirmation prompts for privacy changes, the check that restores privacy settings changed outside the app, and stopping on damaged or changed program files.",
                    ))
                    .text_color(t.text_primary),
                )
                .child(
                    body(tr(
                        "While it is on, BetterRecall's security, privacy and integrity are not guaranteed. They stay not guaranteed after you turn it off, until you delete all BetterRecall data (the Danger zone page, or uninstall with data removal) and reinstall the app.",
                    ))
                    .text_color(t.text_primary),
                )
                .when_some(err_msg, |col, msg| {
                    col.child(crate::fluent::controls::dialog_error(msg, &t))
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
                    this.enable_developer_mode(true, window, cx);
                }),
                cx.listener(|this, _, window, cx| this.close_dev_dialog(window, cx)),
                &self.dialog_buttons,
            ))
        })
        .when_some(self.presence_dialog.clone(), |el, err| {
            el.child(render_presence_password_dialog(
                "about-presence-dlg",
                "about-presence-box",
                PRESENCE_QUESTION_TEXT,
                &self.presence_input,
                err,
                &t,
                cx.listener(|this, _, window, cx| {
                    let pass = this.presence_input.read(cx).value().to_string();
                    if pass.is_empty() || this.dev_dialog_busy {
                        return;
                    }
                    this.presence_input.update(cx, |i, cx| {
                        i.set_value(String::new(), window, cx);
                    });
                    this.dev_dialog_busy = true;
                    let ticket = this.dev_epoch.ticket();
                    cx.notify();
                    let agent = this.agent.clone();
                    cx.spawn_in(window, async move |weak, cx| {
                        let res = cx
                            .background_spawn(async move { agent.confirm_presence(Some(&pass)) })
                            .await;
                        let _ = weak.update_in(cx, |this, window, cx| {
                            this.dev_dialog_busy = false;
                            match res {
                                _ if !ticket.is_open() => {}
                                Ok(()) => {
                                    this.presence_dialog = None;
                                    this.enable_developer_mode(false, window, cx);
                                }
                                Err(err) => {
                                    this.presence_dialog = Some(Some(friendly_error_text(
                                        err.kind,
                                        Some(&err.message),
                                    )));
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }),
                cx.listener(|this, _, window, cx| this.cancel_presence(window, cx)),
                window,
                cx,
            ))
        })
        .when_some(update_dialog, |el, dlg| el.child(dlg))
    }
}

fn dev_dialog_owns_keys(dev_dialog_open: bool, presence_dialog_open: bool) -> bool {
    dev_dialog_open && !presence_dialog_open
}

#[cfg(test)]
mod tests {
    #[test]
    fn presence_dialog_takes_keys_and_focus_from_the_dev_dialog() {
        let _why = br_testwhy::why!("E-16 (95615b3): Developer Mode presence password dialog lost focus and keys to the underlying dev dialog (agents.md 3.12)");
        assert!(super::dev_dialog_owns_keys(true, false));
        assert!(!super::dev_dialog_owns_keys(true, true));
        assert!(!super::dev_dialog_owns_keys(false, false));
    }

    use super::*;

    #[test]
    fn countdown_disables_turn_on_for_ten_seconds() {
        let _why = br_testwhy::why!("documented: Developer Mode confirmation dialog enforces a 10-second countdown before Turn on is enabled (agents.md 3.12)");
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
        let _why = br_testwhy::why!("documented: Escape and Enter in the Developer Mode confirmation dialog default to Cancel so accidental keypresses never enable it (agents.md 3.12)");
        assert_eq!(
            dev_mode_dialog_key_action("escape", true, true),
            DevModeDialogKeyAction::Cancel
        );
        assert_eq!(
            dev_mode_dialog_key_action("escape", false, false),
            DevModeDialogKeyAction::Cancel
        );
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
        assert_eq!(
            dev_mode_dialog_key_action("enter", false, false),
            DevModeDialogKeyAction::Ignore
        );
    }

    #[test]
    fn about_flow_presence_fail_saves_nothing() {
        let _why = br_testwhy::why!("documented: Developer Mode UAC flow must not save developer.mode or write the HKLM flag when presence confirmation fails (agents.md 3.12)");
        use crate::mock::{MockAgent, MockOptions};
        use crate::platform::dev_mode::MemoryDevModeMachineFlag;

        let agent = MockAgent::new(MockOptions::default());
        let flag = MemoryDevModeMachineFlag::new(false);

        let out = run_enable_developer_mode(&agent, &flag, || {
            Err(crate::mock::AgentError::server(AgentErrors::UNLOCK_CANCELLED))
        });
        assert!(matches!(out, DevModeFlowOutcome::PresenceFailed(_)));
        assert!(!agent.settings().developer.mode);
        assert!(!flag.is_present());
    }

    #[test]
    fn about_flow_cancel_before_the_admin_prompt_leaves_it_off_s20_h7() {
        let _why = br_testwhy::why!("s20 H7: Cancel in the Developer Mode dialog while a check ran did not cancel it; a closed ticket rolls developer.mode back and shows no administrator prompt");
        use crate::mock::{MockAgent, MockOptions};
        use crate::platform::dev_mode::MemoryDevModeMachineFlag;

        let agent = MockAgent::new(MockOptions::default());
        let flag = MemoryDevModeMachineFlag::new(false);
        agent.confirm_presence(None).unwrap();
        agent.set_bool_setting("developer.mode", true).unwrap();
        let epoch = DialogEpoch::default();
        let ticket = epoch.ticket();
        epoch.close();
        assert_eq!(finish_enable_if_open(&agent, &flag, &ticket), None);
        assert!(!agent.settings().developer.mode);
        assert!(!flag.is_present());
        assert_eq!(
            finish_enable_if_open(&agent, &flag, &epoch.ticket()),
            Some(DevModeFlowOutcome::Enabled)
        );
    }

    #[test]
    fn about_flow_uac_declined_and_missing_flag_roll_back_with_message() {
        let _why = br_testwhy::why!("documented: declining UAC or missing the HKLM DeveloperMode flag rolls back developer.mode to false (agents.md 3.12)");
        use crate::mock::{MockAgent, MockOptions};
        use crate::platform::dev_mode::MemoryDevModeMachineFlag;

        let agent = MockAgent::new(MockOptions::default());
        let flag = MemoryDevModeMachineFlag::new(false);
        flag.set_fail_uac(true);

        let out = run_enable_developer_mode(&agent, &flag, || agent.confirm_presence(None));
        assert_eq!(
            out,
            DevModeFlowOutcome::UacDeclined(UAC_DECLINED_TEXT.to_string())
        );
        assert!(!agent.settings().developer.mode);
        assert!(!flag.is_present());

        let agent2 = MockAgent::new(MockOptions::default());
        let flag2 = MemoryDevModeMachineFlag::new(false);
        flag2.set_leave_absent_after_uac(true);

        let out2 = run_enable_developer_mode(&agent2, &flag2, || agent2.confirm_presence(None));
        assert_eq!(
            out2,
            DevModeFlowOutcome::UacDeclined(UAC_DECLINED_TEXT.to_string())
        );
        assert!(!agent2.settings().developer.mode);
        assert!(!flag2.is_present());
    }

    #[test]
    fn about_flow_uac_ok_and_turn_off_deletes_key_and_saves_false() {
        let _why = br_testwhy::why!("documented: turning off Developer Mode deletes the HKLM flag and disables both developer.mode and inference.fake even if key delete fails (agents.md 3.12)");
        use crate::mock::{MockAgent, MockOptions};
        use crate::platform::dev_mode::MemoryDevModeMachineFlag;

        let agent = MockAgent::new(MockOptions::default());
        let flag = MemoryDevModeMachineFlag::new(false);

        let out = run_enable_developer_mode(&agent, &flag, || agent.confirm_presence(None));
        assert_eq!(out, DevModeFlowOutcome::Enabled);
        assert!(agent.settings().developer.mode);
        assert!(flag.is_present());

        agent.set_bool_setting("inference.fake", true).unwrap();
        assert!(agent.settings().inference.fake);
        let off = run_disable_developer_mode(&agent, &flag);
        assert_eq!(off, DevModeFlowOutcome::Disabled);
        assert!(!flag.is_present());
        assert!(!agent.settings().developer.mode);
        assert!(!agent.settings().inference.fake);

        let out2 = run_enable_developer_mode(&agent, &flag, || agent.confirm_presence(None));
        assert_eq!(out2, DevModeFlowOutcome::Enabled);
        agent.set_bool_setting("inference.fake", true).unwrap();
        flag.set_fail_delete(true);
        let off2 = run_disable_developer_mode(&agent, &flag);
        assert_eq!(off2, DevModeFlowOutcome::Disabled);
        assert!(!agent.settings().developer.mode);
        assert!(!agent.settings().inference.fake);
    }

    #[test]
    fn fake_switch_visible_only_when_dev_mode_active() {
        let _why = br_testwhy::why!("documented: Fake inference switch on About is visible only when Developer Mode is active (f810c62, agents.md 3.10, 3.12)");
        assert!(!fake_switch_visible(false));
        assert!(fake_switch_visible(true));
    }
}
