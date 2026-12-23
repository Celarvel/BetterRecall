// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Settings > OS Integrity (0.4.2 item 1): the Recommended on/off switch, Check now, findings with
//! their manual steps and Ignore, Ignore all, "not checked" rows, and the Ignored list with Stop
//! ignoring.

use std::rc::Rc;
use std::sync::Arc;

use br_contracts::{OsIntegrityFinding, OsIntegrityRow, OsIntegrityState};
use gpui::AppContext as _;
use gpui::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentInfoBar, FluentProgressRing, FluentToggleSwitch, InfoBarSeverity,
    fluent_card,
};
use crate::fluent::page::{page_column, row_width};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, subtitle};
use crate::i18n::{tr, trf};
use crate::mock::{AgentApi, friendly_error_text};
use crate::agent_text::agent_text;
use crate::views::presence::PresencePrompt;

pub type SettingsChangedCallback = Rc<dyn Fn(&mut Window, &mut App)>;

pub const CRITICAL_TITLE: &str = "Someone may be able to open your BetterRecall data";

const INTRO: &str = "Looks for common Windows backdoors and weak security settings that would let another person or program read your BetterRecall data. It reads a fixed list of places; it does not scan your files. Read-only, no admin rights, no network. Runs when BetterRecall starts and once a day. A finding only warns; it never locks BetterRecall or pauses capture.";

pub const CHECK_ONLY: &str = "BetterRecall only checks; it does not change Windows settings.";

pub struct OsIntegrityView {
    agent: Arc<dyn AgentApi>,
    state: OsIntegrityState,
    busy: bool,
    polling: bool,
    drawn: bool,
    loaded: bool,
    presence: PresencePrompt,
    _presence_enter: Subscription,
    banner: Option<(InfoBarSeverity, String)>,
    on_settings_changed: SettingsChangedCallback,
}

const SWITCH_KEY: &str = "security.osIntegrity";

impl OsIntegrityView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        on_settings_changed: SettingsChangedCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let presence = PresencePrompt::new(window, cx);
        let presence_enter = presence.subscribe_enter(
            |v: &mut Self| &mut v.presence,
            agent.clone(),
            Self::switch_saved,
            window,
            cx,
        );
        let loaded = !agent.is_live();
        let state = if agent.is_live() {
            OsIntegrityState::default()
        } else {
            agent.os_integrity_state().unwrap_or_default()
        };
        Self {
            agent,
            state,
            busy: false,
            polling: false,
            drawn: false,
            loaded,
            presence,
            _presence_enter: presence_enter,
            banner: None,
            on_settings_changed,
        }
    }

    fn agent_checks(&self) -> bool {
        self.state.running && !self.busy
    }

    fn poll_while_running(&mut self, cx: &mut Context<Self>) {
        if self.polling || !self.agent.is_live() {
            return;
        }
        self.polling = true;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            for polls in 0.. {
                cx.background_executor().timer(crate::views::update_page::busy_poll_delay(polls)).await;
                let still = weak
                    .update(cx, |this, _| this.agent_checks() && std::mem::take(&mut this.drawn))
                    .unwrap_or(false);
                if !still {
                    break;
                }
                let a = agent.clone();
                let res = cx.background_spawn(async move { a.os_integrity_state() }).await;
                let _ = weak.update(cx, |this, cx| {
                    if let Ok(st) = res
                        && this.agent_checks()
                    {
                        this.state = st;
                    }
                    cx.notify();
                });
            }
            let _ = weak.update(cx, |this, _| this.polling = false);
        })
        .detach();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let st = cx.background_spawn(async move { agent.os_integrity_state() }).await;
            let _ = weak.update(cx, |this, cx| {
                match st {
                    Ok(st) => {
                        this.state = st;
                        this.loaded = true;
                        if matches!(this.banner, Some((InfoBarSeverity::Error, _))) {
                            this.banner = None;
                        }
                    }
                    Err(e) => {
                        this.loaded = false;
                        this.banner = Some((
                            InfoBarSeverity::Error,
                            friendly_error_text(e.kind, Some(&e.message)),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn call(
        &mut self,
        f: impl FnOnce(&dyn AgentApi) -> Result<OsIntegrityState, crate::mock::AgentError>
        + Send
        + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { f(agent.as_ref()) }).await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(st) => {
                        this.state = st;
                        this.loaded = true;
                    }
                    Err(e) => this.banner = Some((InfoBarSeverity::Error, e.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        PresencePrompt::set_bool_with_presence(
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            SWITCH_KEY.to_string(),
            next,
            Self::switch_saved,
            window,
            cx,
            self,
        );
    }

    fn switch_saved(&mut self, res: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        match res {
            Ok(()) => {
                let on = self.agent.settings().security.os_integrity;
                let started = on && !self.state.enabled;
                self.state.enabled = on;
                (self.on_settings_changed)(window, cx);
                if started && self.presence.switches().shown(SWITCH_KEY, on) {
                    self.call(|a| a.os_integrity_run(), cx);
                } else {
                    self.reload(cx);
                }
            }
            Err(e) => self.banner = Some((InfoBarSeverity::Error, e)),
        }
        cx.notify();
    }

    // PRIVACY: A check that is still running when the page is left or locked must not turn the checks off.
    pub fn drop_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.presence.is_waiting() {
            PresencePrompt::cancel(|v: &mut Self| &mut v.presence, Self::switch_saved, window, cx, self);
        }
    }

    pub fn prompt_open(&self) -> bool {
        self.presence.is_open()
    }

    pub fn render_prompt(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.presence.render(
            "osi-presence-dlg",
            "osi-presence-box",
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            Self::switch_saved,
            t,
            window,
            cx,
        )
    }

    fn open_findings(&self) -> impl Iterator<Item = (&OsIntegrityRow, &OsIntegrityFinding)> {
        self.state
            .rows
            .iter()
            .flat_map(|r| r.findings.iter().map(move |f| (r, f)))
            .filter(|(_, f)| !f.ignored)
    }

    fn render_finding(
        &self,
        idx: usize,
        row: &OsIntegrityRow,
        f: &OsIntegrityFinding,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (sev_text, sev_color) = match f.severity.as_str() {
            "critical" => (tr("Critical"), t.system_critical),
            "warning" => (tr("Warning"), t.system_caution),
            _ => (tr("Info"), t.text_secondary),
        };
        let check = row.check.clone();
        let fp = f.fingerprint.clone();
        fluent_card(t)
            .py(px(12.0))
            .px(px(16.0))
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(16.0))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(caption(sev_text).text_color(sev_color))
                            .child(body_strong(shown_text(&f.title)).text_color(t.text_primary))
                            .child(caption(shown_text(&f.detail)).text_color(t.text_secondary))
                            .when_some(f.manual.clone(), |d, m| {
                                d.child(
                                    caption(trf("What you can do: {0}", &[&shown_text(&m)]))
                                        .text_color(t.text_primary)
                                        .mt(px(4.0)),
                                )
                            }),
                    )
                    .child(
                        FluentButton::new(("osi-ignore", idx))
                            .label(tr("Ignore"))
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let (c, f) = (check.clone(), fp.clone());
                                this.call(move |a| a.os_integrity_ignore(&c, &f, true), cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl Render for OsIntegrityView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drawn = true;
        if self.agent_checks() {
            self.poll_while_running(cx);
        }
        let t = FluentTheme::of(cx);
        let st = self.state.clone();
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let bar_w = row_width(crate::views::settings::settings_page_width(viewport_w));
        let mut cards: Vec<AnyElement> = Vec::new();

        if let Some((sev, msg)) = self.banner.clone() {
            cards.push(
                FluentInfoBar::new("osi-result", sev, "", msg)
                    .available_width(bar_w)
                    .on_close(cx.listener(|this, _, _, cx| {
                        this.banner = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }

        let weak = cx.entity().downgrade();
        cards.push(
            fluent_card(&t)
                .py(px(12.0))
                .px(px(16.0))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(16.0))
                        .items_center()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(
                                    h_flex()
                                        .gap(px(8.0))
                                        .items_center()
                                        .child(
                                            body(tr("Check Windows for backdoors"))
                                                .text_color(t.text_primary),
                                        )
                                        .child(
                                            caption(tr("Recommended"))
                                                .text_color(t.accent_text_primary),
                                        ),
                                )
                                .child(caption(tr(INTRO)).text_color(t.text_secondary))
                                .child(caption(tr(CHECK_ONLY)).text_color(t.text_secondary)),
                        )
                        .child(
                            FluentToggleSwitch::new("osi-toggle", self.presence.switches().shown(SWITCH_KEY, st.enabled))
                                .on_off_content(tr("On"), tr("Off"))
                                .disabled(self.busy || !self.loaded)
                                .on_toggle(move |next, window, cx| {
                                    let _ = weak.update(cx, |this, cx| this.toggle(next, window, cx));
                                }),
                        ),
                )
                .into_any_element(),
        );

        let last = match (&st.last_run, st.running || self.busy) {
            (_, true) => tr("Checking…").to_string(),
            (Some(when), false) => trf("Last check: {0}", &[&last_check_text(when)]),
            (None, false) => tr("Not checked yet.").to_string(),
        };
        let any_open = self.open_findings().next().is_some();
        cards.push(
            fluent_card(&t)
                .py(px(12.0))
                .px(px(16.0))
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            FluentButton::new("osi-check-now")
                                .accent()
                                .label(tr("Check now"))
                                .disabled(self.busy || st.running)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.call(|a| a.os_integrity_run(), cx);
                                })),
                        )
                        .when(any_open, |d| {
                            d.child(
                                FluentButton::new("osi-ignore-all")
                                    .label(tr("Ignore all"))
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.call(|a| a.os_integrity_ignore_all(), cx);
                                    })),
                            )
                        })
                        .when(self.busy || st.running, |d| {
                            d.child(FluentProgressRing::new("osi-ring").size(20.0))
                        })
                        .child(caption(last).text_color(t.text_secondary)),
                )
                .into_any_element(),
        );

        if st.critical_open > 0 {
            cards.push(
                FluentInfoBar::new(
                    "osi-critical",
                    InfoBarSeverity::Error,
                    tr(CRITICAL_TITLE),
                    tr("A sign of a backdoor was found below. Follow its steps to undo it yourself, or ignore it if you made this change."),
                )
                .closable(false)
                .available_width(bar_w)
                .into_any_element(),
            );
        }

        let mut open: Vec<(OsIntegrityRow, OsIntegrityFinding)> = self
            .open_findings()
            .map(|(r, f)| (r.clone(), f.clone()))
            .collect();
        let rank = |s: &str| match s {
            "critical" => 0,
            "warning" => 1,
            _ => 2,
        };
        open.sort_by_key(|(_, f)| rank(&f.severity));
        if !open.is_empty() {
            cards.push(subtitle(tr("Findings")).text_color(t.text_primary).mt(px(12.0)).into_any_element());
            for (i, (r, f)) in open.iter().enumerate() {
                cards.push(self.render_finding(i, r, f, &t, cx));
            }
        } else if st.last_run.is_some() {
            cards.push(
                body(tr("No open findings."))
                    .text_color(t.text_secondary)
                    .mt(px(8.0))
                    .into_any_element(),
            );
        }

        let not_checked: Vec<&OsIntegrityRow> =
            st.rows.iter().filter(|r| r.state == "notChecked").collect();
        if !not_checked.is_empty() {
            cards.push(subtitle(tr("Not checked")).text_color(t.text_primary).mt(px(12.0)).into_any_element());
            let mut col = v_flex().w_full().gap(px(4.0));
            for r in not_checked {
                col = col.child(
                    caption(format!(
                        "{}: {}",
                        shown_text(&r.title),
                        r.reason.as_deref().map(shown_text).unwrap_or_default()
                    ))
                    .text_color(t.text_secondary),
                );
            }
            cards.push(fluent_card(&t).py(px(12.0)).px(px(16.0)).child(col).into_any_element());
        }

        let passed = st
            .rows
            .iter()
            .filter(|r| r.state == "clean" || r.state == "notPresent")
            .count();
        if st.last_run.is_some() {
            cards.push(
                caption(trf("{0} of {1} checks passed.", &[&passed, &st.rows.len()]))
                    .text_color(t.text_secondary)
                    .mt(px(8.0))
                    .into_any_element(),
            );
        }

        let ignored: Vec<(String, OsIntegrityFinding)> = st
            .rows
            .iter()
            .flat_map(|r| r.findings.iter().map(move |f| (r.check.clone(), f.clone())))
            .filter(|(_, f)| f.ignored)
            .collect();
        if !ignored.is_empty() {
            cards.push(subtitle(tr("Ignored")).text_color(t.text_primary).mt(px(12.0)).into_any_element());
            for (i, (check, f)) in ignored.into_iter().enumerate() {
                let fp = f.fingerprint.clone();
                cards.push(
                    fluent_card(&t)
                        .py(px(10.0))
                        .px(px(16.0))
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(16.0))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(body(shown_text(&f.title)).text_color(t.text_primary))
                                        .child(caption(shown_text(&f.detail)).text_color(t.text_secondary)),
                                )
                                .child(
                                    FluentButton::new(("osi-unignore", i))
                                        .label(tr("Stop ignoring"))
                                        .disabled(self.busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let (c, f) = (check.clone(), fp.clone());
                                            this.call(move |a| a.os_integrity_ignore(&c, &f, false), cx);
                                        })),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }

        div()
            .id("os-integrity-page")
            .relative()
            .size_full()
            .child(
                div()
                    .id("osi-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .child(
                        page_column()
                            .gap(px(4.0))
                            .children(cards),
                    ),
            )
    }
}

fn shown_text(text: &str) -> String {
    crate::views::detail_pane::breakable(&agent_text(text))
}

fn last_check_text(iso: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(iso)
        .map(|t| crate::mock::types::format_date_time_g(t.with_timezone(&chrono::Utc)))
        .unwrap_or_else(|_| iso.to_string())
}

#[cfg(test)]
mod tests {
    use super::last_check_text;

    #[test]
    fn last_check_is_local_short_time() {
        let _why = br_testwhy::why!("U24 (86e9aac): OS Integrity page displayed raw UTC timestamps; last_check_text must format valid timestamps in local time (agents.md 5)");
        let s = last_check_text("2026-12-01T14:05:03.123Z");
        assert!(!s.contains('T') && !s.contains(".123"), "{s}");
        assert!(s.contains("2026") && (s.ends_with("AM") || s.ends_with("PM")), "{s}");
        assert_eq!(last_check_text("garbage"), "garbage");
    }
}
