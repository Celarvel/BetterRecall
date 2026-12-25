// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `UpdatePage` port (`src/BetterRecall.UI/Views/UpdatePage.xaml(.cs)`):
//! Installed version, Check for updates, Last checked, status headline, Download & install
//! with confirmation dialog, Release notes link, and "Install updates automatically" toggle.

use std::rc::Rc;
use std::sync::Arc;

use gpui::AppContext as _;
use gpui::{
    AnyElement, App, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentHyperlinkButton, FluentInfoBar, FluentProgressBar, FluentProgressRing,
    FluentToggleSwitch, InfoBarSeverity, fluent_card, render_content_dialog,
};
use crate::fluent::page::page_column;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::i18n::{tr, trf};
use crate::mock::{AgentApi, AgentError, UpdateStatus, format_date_time_g};
use crate::views::presence::PresencePrompt;
use crate::views::release_notes::{NotesLine, notes_lines};
use crate::views::settings_schema::format_decimal_size;
use crate::views::templates::TransferRate;

pub type SettingsChangedCallback = Rc<dyn Fn(&mut Window, &mut App)>;

fn says_up_to_date(st: &UpdateStatus) -> bool {
    !st.available && st.last_check.is_some() && st.state != "error"
}

fn models_line(st: &UpdateStatus) -> String {
    match st.model_bytes.filter(|&b| b > 0) {
        Some(b) => trf("New AI models: {0}. They replace the old ones.", &[&format_decimal_size(b)]),
        None => tr("If this version has new AI models, they are downloaded too and replace the old ones.").to_string(),
    }
}

pub(crate) fn busy_poll_delay(polls: u32) -> std::time::Duration {
    std::time::Duration::from_secs(if polls < 30 { 1 } else { 5 })
}

pub struct UpdateView {
    agent: Arc<dyn AgentApi>,
    status: UpdateStatus,
    checking: bool,
    result_banner: Option<(InfoBarSeverity, String)>,
    confirm_install: bool,
    downloading: bool,
    applying: bool,
    polling: bool,
    drawn: bool,
    progress: Option<br_contracts::UpdateProgress>,
    bytes_per_second: f64,
    download_cancel: Option<br_core::CancelSource>,
    on_settings_changed: SettingsChangedCallback,
    focus_handle: FocusHandle,
    embedded: bool,
    presence: PresencePrompt,
    _presence_enter: Subscription,
    notes_dialog: Option<Vec<NotesLine>>,
}

const AUTO_KEY: &str = "update.auto";

impl UpdateView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        on_settings_changed: SettingsChangedCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let status = agent.update_status();
        let presence = PresencePrompt::new(window, cx);
        let presence_enter = presence.subscribe_enter(
            |v: &mut Self| &mut v.presence,
            agent.clone(),
            Self::auto_saved,
            window,
            cx,
        );
        Self {
            agent,
            status,
            checking: false,
            result_banner: None,
            confirm_install: false,
            downloading: false,
            applying: false,
            polling: false,
            drawn: true,
            progress: None,
            bytes_per_second: 0.0,
            download_cancel: None,
            on_settings_changed,
            focus_handle: cx.focus_handle().tab_stop(true),
            embedded: false,
            presence,
            _presence_enter: presence_enter,
            notes_dialog: None,
        }
    }

    pub fn with_embedded(mut self, embedded: bool) -> Self {
        self.embedded = embedded;
        self
    }

    pub fn is_confirming_install(&self) -> bool {
        self.confirm_install
    }

    pub fn cancel_install_confirm(&mut self, cx: &mut Context<Self>) {
        self.confirm_install = false;
        cx.notify();
    }

    pub fn has_dialog(&self) -> bool {
        self.is_confirming_install() || self.notes_dialog.is_some() || self.presence.is_open()
    }

    // PRIVACY: A check that is still running when the page is left or locked must not turn updates off.
    pub fn drop_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.presence.is_waiting() {
            PresencePrompt::cancel(|v: &mut Self| &mut v.presence, Self::auto_saved, window, cx, self);
        }
    }

    pub fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_prompts(window, cx);
        self.notes_dialog = None;
        self.cancel_install_confirm(cx);
    }

    pub fn render_dialog(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.presence
            .render(
                "update-presence-dlg",
                "update-presence-box",
                |v: &mut Self| &mut v.presence,
                self.agent.clone(),
                Self::auto_saved,
                t,
                window,
                cx,
            )
            .or_else(|| self.render_install_dialog(t, cx))
            .or_else(|| self.render_notes_dialog(t, cx))
    }

    pub fn open_changelog(&mut self, cx: &mut Context<Self>) {
        let dir = self.agent.ui_exe_dir();
        self.notes_dialog = Some(notes_lines(
            dir.as_deref(),
            tr("Release notes are not included in this install."),
        ));
        cx.notify();
    }

    fn render_notes_dialog(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let lines = self.notes_dialog.as_ref()?;
        let mut body_col = v_flex()
            .id("update-release-notes-body")
            .w_full()
            .max_h(px(420.0))
            .overflow_y_scroll()
            .gap(px(4.0));
        for line in lines {
            body_col = match line {
                NotesLine::Heading(text) => body_col.child(
                    body_strong(text.clone())
                        .text_color(t.text_primary)
                        .mt(px(4.0)),
                ),
                NotesLine::Bullet { depth, text } => body_col.child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(6.0))
                        .pl(px(8.0 + 16.0 * (*depth).min(4) as f32))
                        .child(body("\u{2022}").text_color(t.text_primary))
                        .child(body(text.clone()).text_color(t.text_primary).flex_1().min_w_0()),
                ),
                NotesLine::Text(text) => {
                    body_col.child(body(text.clone()).text_color(t.text_primary))
                }
                NotesLine::Blank => body_col.child(div().h(px(4.0))),
            };
        }
        Some(render_content_dialog(
            "update-release-notes",
            trf("What's new in {0}", &[&env!("CARGO_PKG_VERSION")]),
            body_col.into_any_element(),
            tr("View on GitHub"),
            tr("Close"),
            false,
            false,
            t,
            cx.listener(|this, _, _, cx| {
                let url = installed_notes_url();
                if notes_url_allowed(&url)
                    && let Err(e) = crate::links::open_url(&url, false) {
                        this.result_banner = Some((
                            InfoBarSeverity::Error,
                            trf("Could not open the changelog: {0}", &[&e]),
                        ));
                    }
                this.notes_dialog = None;
                cx.notify();
            }),
            cx.listener(|this, _, _, cx| {
                this.notes_dialog = None;
                cx.notify();
            }),
        ))
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.status = self.agent.update_status();
        cx.notify();
        if !self.agent.is_live() {
            return;
        }
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let st = cx
                .background_spawn(async move {
                    agent.refresh_update_status();
                    agent.update_status()
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.set_status(st, cx);
            });
        })
        .detach();
    }

    fn set_status(&mut self, st: UpdateStatus, cx: &mut Context<Self>) {
        if st.state == "error"
            && let Some(err) = st.error.as_deref().filter(|e| !e.trim().is_empty())
        {
            self.result_banner = Some((InfoBarSeverity::Error, crate::agent_text::agent_text(err).to_string()));
        }
        self.status = st;
        cx.notify();
        if self.agent_busy_elsewhere() {
            self.poll_while_applying(cx);
        }
    }

    fn agent_busy_elsewhere(&self) -> bool {
        matches!(self.status.state.as_str(), "applying" | "downloading" | "checking")
            && !self.downloading
            && !self.applying
            && !self.checking
    }

    fn poll_while_applying(&mut self, cx: &mut Context<Self>) {
        if self.polling || !self.agent.is_live() {
            return;
        }
        self.polling = true;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            for polls in 0.. {
                cx.background_executor().timer(busy_poll_delay(polls)).await;
                let still = weak
                    .update(cx, |this, _| this.agent_busy_elsewhere() && std::mem::take(&mut this.drawn))
                    .unwrap_or(false);
                if !still {
                    break;
                }
                let a = agent.clone();
                let st = cx
                    .background_spawn(async move {
                        a.refresh_update_status();
                        a.update_status()
                    })
                    .await;
                let done = weak
                    .update(cx, |this, cx| {
                        this.status = st;
                        cx.notify();
                        !this.agent_busy_elsewhere()
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
            let _ = weak.update(cx, |this, _| this.polling = false);
        })
        .detach();
    }

    fn start_live_install(&mut self, cx: &mut Context<Self>) {
        if self.downloading || self.applying {
            return;
        }
        let source = br_core::CancelSource::new();
        let ct = source.token();
        self.download_cancel = Some(source);
        self.downloading = true;
        self.progress = None;
        self.bytes_per_second = 0.0;
        self.result_banner = None;
        cx.notify();
        let agent = self.agent.clone();
        let (tx, rx) = async_channel::unbounded::<br_contracts::UpdateProgress>();
        let ct_bg = ct.clone();
        let work = cx.background_spawn(async move {
            let on_progress = move |p: br_contracts::UpdateProgress| {
                let _ = tx.send_blocking(p);
            };
            agent.update_download_and_apply(&on_progress, &ct_bg)
        });
        cx.spawn(async move |weak, cx| {
            let mut rate = TransferRate::new();
            while let Ok(p) = rx.recv().await {
                let now = std::time::Instant::now();
                let alive = weak.update(cx, |this, cx| {
                    rate.sample(now, p.done_bytes, &mut this.bytes_per_second);
                    if p.phase == "done" {
                        this.downloading = false;
                        this.applying = true;
                    }
                    this.progress = Some(p);
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
            let res = work.await;
            let _ = weak.update(cx, |this, cx| {
                this.finish_install(res, ct.is_cancelled(), cx);
            });
        })
        .detach();
    }

    fn finish_install(&mut self, res: Result<UpdateStatus, AgentError>, cancelled: bool, cx: &mut Context<Self>) {
        let phase = self.progress.as_ref().map(|p| p.phase.clone()).unwrap_or_default();
        let final_error = self.progress.as_ref().and_then(|p| p.error.clone());
        self.downloading = false;
        self.applying = false;
        self.download_cancel = None;
        self.progress = None;
        match res {
            Ok(st) => self.set_status(st, cx),
            Err(e) => {
                self.result_banner = Some(if cancelled || phase == "cancelled" {
                    (
                        InfoBarSeverity::Informational,
                        tr("Download cancelled. Partial download was kept so you can resume later.").to_string(),
                    )
                } else if phase == "offline" {
                    (InfoBarSeverity::Warning, tr("No internet connection. Try again later.").to_string())
                } else if phase == "failed" {
                    (
                        InfoBarSeverity::Error,
                        trf("Update failed: {0}", &[&crate::agent_text::agent_text(final_error.as_deref().unwrap_or(&e.message))]),
                    )
                } else {
                    (InfoBarSeverity::Error, e.message)
                });
                cx.notify();
                self.reload(cx);
            }
        }
    }

    fn progress_line(&self) -> (Option<f32>, String) {
        let Some(p) = self.progress.as_ref() else {
            return (None, tr("Checking for updates\u{2026}").to_string());
        };
        if self.applying {
            return (None, tr("Installing\u{2026} BetterRecall will close and start again.").to_string());
        }
        if p.phase == "verifying" {
            return (None, tr("Verifying download\u{2026}").to_string());
        }
        if p.phase == "checking" || p.total_bytes == 0 {
            return (None, tr("Checking for updates\u{2026}").to_string());
        }
        let (done, total) = (p.done_bytes.min(p.total_bytes) as f64, p.total_bytes as f64);
        let speed = trf("{0} MB/s", &[&crate::i18n::decimal(self.bytes_per_second.max(0.0) / 1_000_000.0, 1)]);
        let text = if total >= 1_000_000_000.0 {
            trf("{0} of {1} GB, {2}", &[&crate::i18n::decimal(done / 1e9, 1), &crate::i18n::decimal(total / 1e9, 1), &speed])
        } else {
            trf("{0} of {1} MB, {2}", &[&crate::i18n::decimal(done / 1e6, 1), &crate::i18n::decimal(total / 1e6, 1), &speed])
        };
        let text = if p.phase == "models" {
            trf("New AI models, they replace the old ones: {0}", &[&text])
        } else {
            text
        };
        (Some((done / total) as f32), text)
    }

    fn check_now(&mut self, cx: &mut Context<Self>) {
        if self.checking {
            return;
        }
        self.result_banner = None;
        if !self.agent.is_live() {
            let res = self.agent.update_check();
            self.finish_check(res, cx);
            return;
        }
        self.checking = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.update_check() }).await;
            let _ = weak.update(cx, |this, cx| this.finish_check(res, cx));
        })
        .detach();
    }

    fn finish_check(&mut self, res: Result<UpdateStatus, AgentError>, cx: &mut Context<Self>) {
        self.checking = false;
        match res {
            Ok(st) => {
                self.set_status(st, cx);
                return;
            }
            Err(err) => {
                self.result_banner = Some((InfoBarSeverity::Error, err.message));
            }
        }
        cx.notify();
    }

    fn toggle_auto(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        PresencePrompt::set_bool_with_presence(
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            AUTO_KEY.to_string(),
            next,
            Self::auto_saved,
            window,
            cx,
            self,
        );
    }

    fn auto_saved(&mut self, res: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        match res {
            Ok(()) => {
                self.status.auto = self.agent.settings().update.auto;
                (self.on_settings_changed)(window, cx);
            }
            Err(e) => self.result_banner = Some((InfoBarSeverity::Error, e)),
        }
        cx.notify();
    }

    pub fn render_install_dialog(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.confirm_install {
            return None;
        }
        let version = self.status.latest_version.as_deref().unwrap_or("");
        let size_text = self
            .status
            .installer_bytes
            .filter(|&b| b > 0)
            .map(format_decimal_size)
            .unwrap_or_else(|| tr("Unknown").to_string());

        let body_el = v_flex()
            .gap(px(6.0))
            .child(body(tr("Source: github.com/Celarvel/BetterRecall")).text_color(t.text_primary))
            .child(body(trf("Download size: {0}", &[&size_text])).text_color(t.text_primary))
            .child(body(models_line(&self.status)).text_color(t.text_primary))
            .child(
                body(tr("The update's signature and checksum are checked before it runs."))
                    .text_color(t.text_primary),
            )
            .child(
                body(tr("BetterRecall will close while the update installs and then start again."))
                    .text_color(t.text_primary),
            )
            .into_any_element();

        Some(render_content_dialog(
            "update-install-confirm",
            trf("Install BetterRecall {0}?", &[&version]),
            body_el,
            tr("Download and install"),
            tr("Cancel"),
            false,
            false,
            t,
            cx.listener(|this, _, _, cx| {
                this.confirm_install = false;
                if this.agent.is_live() {
                    this.start_live_install(cx);
                    return;
                }
                this.result_banner = Some((
                    InfoBarSeverity::Informational,
                    tr("Installing\u{2026} BetterRecall will close and start again.").to_string(),
                ));
                cx.notify();
            }),
            cx.listener(|this, _, _, cx| {
                this.confirm_install = false;
                cx.notify();
            }),
        ))
    }
}

impl Render for UpdateView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        self.drawn = true;
        if self.agent_busy_elsewhere() {
            self.poll_while_applying(cx);
        }
        let st = &self.status;
        let busy = self.checking
            || self.downloading
            || self.applying
            || matches!(
                st.state.as_str(),
                "checking" | "downloading" | "applying"
            );

        let last_check_text = match st.last_check {
            Some(ts) => trf("Last checked: {0}", &[&format_date_time_g(ts)]),
            None => tr("Not checked yet").to_string(),
        };

        let (headline, detail) = if st.state == "applying" || self.applying {
            (
                tr("Installing\u{2026} BetterRecall will close and start again.").to_string(),
                None,
            )
        } else if st.available {
            let ver = st.latest_version.as_deref().unwrap_or("");
            let det = st
                .installer_bytes
                .filter(|&b| b > 0)
                .map(|b| trf("Download size: {0}", &[&format_decimal_size(b)]));
            (trf("Version {0} is available", &[&ver]), det)
        } else if says_up_to_date(st) {
            (tr("BetterRecall is up to date.").to_string(), None)
        } else {
            (String::new(), None)
        };

        let models_detail = (st.available && st.can_install && !self.applying && st.state != "applying").then(|| models_line(st));
        let show_download = st.available && st.state != "applying";
        let in_progress = self.downloading || self.applying;
        let downloading = self.downloading;
        let progress_line = in_progress.then(|| self.progress_line());
        let can_download = !busy && st.available && st.can_install;
        let has_notes = st.available && st.notes_url.as_deref().is_some_and(notes_url_allowed);
        let latest_for_notes = st.latest_version.clone().unwrap_or_default();

        let installed_signer = st
            .installed_signed_by
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| trf("Signed by {0}", &[&s]));
        let trust_row = st.trust_version.map(|ver| match st.trust_expires.as_deref() {
            Some(exp) if !exp.trim().is_empty() => {
                trf("Trust version {0}, expires {1}", &[&ver, &format_trust_date(exp)])
            }
            _ => trf("Trust version {0}", &[&ver]),
        });
        let trust_expiry_warning = if st.trust_expiring_soon {
            st.trust_expires
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|exp| trf("Trust list expires on {0}", &[&format_trust_date(exp)]))
        } else {
            None
        };
        let offered_signer = if st.available {
            st.latest_signed_by
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| trf("Signed by {0}", &[&s]))
        } else {
            None
        };

        let status_body = v_flex()
                .w_full()
                .gap(px(10.0))
                .child(
                    body_strong(trf("Installed version: {0}", &[&st.current_version]))
                        .text_color(t.text_primary),
                )
                .when_some(installed_signer, |d, line| {
                    d.child(caption(line).text_color(t.text_secondary))
                })
                .when_some(trust_row, |d, line| {
                    d.child(caption(line).text_color(t.text_secondary))
                })
                .when_some(trust_expiry_warning, |d, line| {
                    d.child(caption(line).text_color(t.text_primary))
                })
                .child(
                    h_flex()
                        .gap(px(10.0))
                        .items_center()
                        .child(
                            FluentButton::new("update-check-btn")
                                .label(tr("Check for updates"))
                                .disabled(busy || br_core::install_integrity::is_eval_build())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.check_now(cx);
                                })),
                        )
                        .when(self.checking, |d| {
                            d.child(FluentProgressRing::new("update-check-ring").size(20.0))
                        })
                        .child(caption(last_check_text).text_color(t.text_secondary)),
                )
                .when(!headline.is_empty(), |d| {
                    d.child(body_strong(headline).text_color(t.text_primary))
                })
                .when_some(offered_signer, |d, line| {
                    d.child(caption(line).text_color(t.text_secondary))
                })
                .when_some(detail, |d, det| {
                    d.child(caption(det).text_color(t.text_secondary))
                })
                .when_some(models_detail, |d, line| {
                    d.child(caption(line).text_color(t.text_secondary))
                })
                .when(st.waits_for_unmetered && !busy, |d| {
                    d.child(
                        caption(tr("The automatic download waits for an unmetered connection."))
                            .text_color(t.text_secondary),
                    )
                })
                .when(st.metered_download, |d| {
                    d.child(
                        caption(tr("Downloading on a metered connection, because the key that signed the installed version has been withdrawn."))
                            .text_color(t.text_secondary),
                    )
                })
                .when(!st.can_install, |d| {
                    d.when_some(st.reason.clone(), |d2, reason| {
                        d2.child(caption(crate::agent_text::agent_text(&reason).to_string()).text_color(t.text_secondary))
                    })
                })
                .when_some(progress_line, |d, (frac, text)| {
                    d.child(
                        v_flex()
                            .w_full()
                            .gap(px(6.0))
                            .child(match frac {
                                Some(f) => FluentProgressBar::new("update-progress-bar", f),
                                None => FluentProgressBar::new("update-progress-bar", 0.0).indeterminate(true),
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap(px(8.0))
                                    .items_center()
                                    .child(caption(text).text_color(t.text_secondary).flex_1())
                                    .when(downloading, |row| {
                                        row.child(
                                            FluentButton::new("update-cancel-btn")
                                                .label(tr("Cancel"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(c) = this.download_cancel.take() {
                                                        c.cancel();
                                                        cx.notify();
                                                    }
                                                })),
                                        )
                                    }),
                            ),
                    )
                })
                .child(
                        h_flex()
                            .gap(px(12.0))
                            .items_center()
                            .when(show_download, |row| {
                                row.child(
                                    FluentButton::new("update-download-btn")
                                        .accent()
                                        .label(tr("Download and install"))
                                        .disabled(!can_download)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.confirm_install = true;
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(has_notes, |row| {
                                row.child(
                                    FluentHyperlinkButton::new(
                                        "update-notes-link",
                                        trf("What's new in {0}", &[&latest_for_notes]),
                                    )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(url) = this.status.notes_url.clone() {
                                                if this.agent.is_live() {
                                                    if let Err(e) = crate::links::open_url(&url, false) {
                                                        this.result_banner = Some((
                                                            InfoBarSeverity::Error,
                                                            trf("Could not open release notes: {0}", &[&e]),
                                                        ));
                                                    }
                                                } else {
                                                    this.result_banner = Some((
                                                        InfoBarSeverity::Informational,
                                                        trf("Release notes: {0}", &[&url]),
                                                    ));
                                                }
                                                cx.notify();
                                            }
                                        })),
                                )
                            })
                            .child(
                                FluentButton::new("update-changelog-btn")
                                    .label(tr("Changelog"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_changelog(cx);
                                    })),
                            ),
                );

        let weak_auto = cx.entity().downgrade();
        let auto_body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.0))
            .child(
                FluentToggleSwitch::new("update-auto-toggle", self.presence.switches().shown(AUTO_KEY, st.auto))
                    .header(tr("Install updates automatically"))
                    .on_off_content(tr("On"), tr("Off"))
                    .disabled(!st.can_install || in_progress || st.state == "applying")
                    .on_toggle(move |next, window, cx| {
                        let _ = weak_auto.update(cx, |this, cx| {
                            this.toggle_auto(next, window, cx);
                        });
                    }),
            )
            .child(
                caption(tr(
                    "When on, BetterRecall checks GitHub every 12 hours and installs signed updates while you are away from the PC. When off, it connects only when you select Check for updates. Revocations reach this PC only through update checks.",
                ))
                .w_full()
                .min_w_0()
                .text_color(t.text_secondary),
            );

        if self.embedded {
            return v_flex()
                .id("update-embedded")
                .w_full()
                .gap(px(12.0))
                .when_some(self.result_banner.clone(), |d, (sev, msg)| {
                    d.child(
                        FluentInfoBar::new("update-result-bar", sev, "", msg)
                            .closable(true)
                            .on_close(cx.listener(|this, _, _, cx| {
                                this.result_banner = None;
                                cx.notify();
                            })),
                    )
                })
                .child(status_body)
                .child(
                    div()
                        .w_full()
                        .h(px(1.0))
                        .bg(t.divider_stroke_default),
                )
                .child(auto_body)
                .into_any_element();
        }

        let status_card = fluent_card(&t).py(px(12.0)).px(px(16.0)).child(status_body);
        let auto_card = fluent_card(&t).py(px(12.0)).px(px(16.0)).child(auto_body);

        let dialog_overlay = self.render_dialog(&t, window, cx);

        div()
            .id("update-page")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.as_str() == "escape" && this.has_dialog() {
                    this.close_dialog(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                v_flex()
                    .id("update-scroll")
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .child(
                        page_column()
                            .gap(px(12.0))
                            .child(
                                title(tr("Update"))
                                    .text_color(t.text_primary)
                                    .min_h(px(38.0))
                                    .mb(px(12.0)),
                            )
                            .child(
                                body(tr("BetterRecall can update itself from GitHub Releases."))
                                    .text_color(t.text_secondary)
                                    .mt(px(-8.0)),
                            )
                            .when_some(self.result_banner.clone(), |d, (sev, msg)| {
                                d.child(
                                    FluentInfoBar::new("update-result-bar", sev, "", msg)
                                        .closable(true)
                                        .on_close(cx.listener(|this, _, _, cx| {
                                            this.result_banner = None;
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(status_card)
                            .child(auto_card),
                    ),
            )
            .when_some(dialog_overlay, |d, el| d.child(el))
            .into_any_element()
    }
}

fn format_trust_date(raw: &str) -> &str {
    raw.split('T').next().unwrap_or(raw)
}

const RELEASES_PREFIX: &str = "https://github.com/Celarvel/BetterRecall/releases/";

pub fn notes_url_allowed(url: &str) -> bool {
    url.starts_with(RELEASES_PREFIX) && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub fn installed_notes_url() -> String {
    format!("{RELEASES_PREFIX}tag/v{}", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_notes_url_uses_tag_and_passes_prefix_check() {
        let _why = br_testwhy::why!("documented: installed release notes URL uses Celarvel/BetterRecall tag format and passes the allowed-prefix security check (agents.md 1, 3.9)");
        let url = installed_notes_url();
        assert_eq!(
            url,
            format!(
                "https://github.com/Celarvel/BetterRecall/releases/tag/v{}",
                env!("CARGO_PKG_VERSION")
            )
        );
        assert!(notes_url_allowed(&url));
    }

    #[test]
    fn notes_url_allowed_rejects_other_hosts() {
        let _why = br_testwhy::why!("documented: release notes URL security check allows only https://github.com/Celarvel/BetterRecall/releases/ without whitespace (agents.md 1, 3.9)");
        assert!(!notes_url_allowed("https://github.com/evil/BetterRecall/releases/tag/v1"));
        assert!(!notes_url_allowed("https://example.com/Celarvel/BetterRecall/releases/"));
        assert!(!notes_url_allowed("http://github.com/Celarvel/BetterRecall/releases/tag/v1"));
        assert!(!notes_url_allowed("https://github.com/Celarvel/BetterRecall/releases/tag/v1 x"));
        assert!(!notes_url_allowed(""));
        assert!(notes_url_allowed("https://github.com/Celarvel/BetterRecall/releases/tag/v0.4.6"));
    }
}

#[cfg(test)]
mod headline_tests {
    use super::says_up_to_date;

    #[test]
    fn failed_check_does_not_say_up_to_date_h13() {
        let _why = br_testwhy::why!("s21 H13: after a failed check the page showed the error and still said BetterRecall is up to date because an older check had worked");
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let mut st = MockAgent::new(MockOptions::default()).update_status();
        st.available = false;
        st.last_check = Some(chrono::Utc::now());
        st.state = "idle".to_string();
        assert!(says_up_to_date(&st));
        st.state = "error".to_string();
        assert!(!says_up_to_date(&st));
    }
}
