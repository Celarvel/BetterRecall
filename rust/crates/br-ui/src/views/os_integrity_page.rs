// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Settings > OS Integrity (0.4.2 item 1): the Recommended on/off switch, Check now, findings with
//! their manual steps and Ignore, Ignore all, "not checked" rows, and the Ignored list with Stop
//! ignoring. Detection only (0.4.3): BetterRecall never changes Windows settings or asks for admin.

use std::rc::Rc;
use std::sync::Arc;

use br_contracts::{OsIntegrityFinding, OsIntegrityRow, OsIntegrityState};
use gpui::AppContext as _;
use gpui::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentInfoBar, FluentProgressRing, FluentToggleSwitch, InfoBarSeverity,
    fluent_card,
};
use crate::fluent::page::{page_column, row_width};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, subtitle, title};
use crate::i18n::{tr, trf};
use crate::mock::AgentApi;

pub type SettingsChangedCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Red banner / page headline text for an open critical finding (plan 0.4.2 item 1).
pub const CRITICAL_TITLE: &str = "Someone may be able to open your BetterRecall data";

const INTRO: &str = "Looks for common Windows backdoors and weak security settings that would let another person or program read your BetterRecall data. It reads a fixed list of places; it does not scan your files. Read-only, no admin rights, no network. Runs when BetterRecall starts and once a day. A finding only warns; it never locks BetterRecall or pauses capture.";

/// Shown at the top of the page: there is no Fix button any more (0.4.3, detection only).
pub const CHECK_ONLY: &str = "BetterRecall only checks; it does not change Windows settings.";

pub struct OsIntegrityView {
    agent: Arc<dyn AgentApi>,
    state: OsIntegrityState,
    busy: bool,
    banner: Option<(InfoBarSeverity, String)>,
    on_settings_changed: SettingsChangedCallback,
}

impl OsIntegrityView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        on_settings_changed: SettingsChangedCallback,
        _cx: &mut Context<Self>,
    ) -> Self {
        // Sweep 10 L6: loaded off the GPUI thread when the page opens (`reload`).
        let state = if agent.is_live() {
            OsIntegrityState::default()
        } else {
            agent.os_integrity_state().unwrap_or_default()
        };
        Self {
            agent,
            state,
            busy: false,
            banner: None,
            on_settings_changed,
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let st = cx.background_spawn(async move { agent.os_integrity_state() }).await;
            let _ = weak.update(cx, |this, cx| {
                if let Ok(st) = st {
                    this.state = st;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Runs one agent call off the UI thread, then takes the new state or shows the error.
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
                    Ok(st) => this.state = st,
                    Err(e) => this.banner = Some((InfoBarSeverity::Error, e.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    agent
                        .set_bool_setting("security.osIntegrity", next)
                        .map(|_| agent.os_integrity_state().unwrap_or_default())
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                match res {
                    Ok(st) => {
                        this.state = st;
                        this.state.enabled = next;
                        (this.on_settings_changed)(window, cx);
                        if next {
                            // The agent runs the check when the switch turns on; show it soon.
                            this.call(|a| a.os_integrity_run(), cx);
                        }
                    }
                    Err(e) => this.banner = Some((InfoBarSeverity::Error, e.message)),
                }
                cx.notify();
            });
        })
        .detach();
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
                            .child(body_strong(f.title.clone()).text_color(t.text_primary))
                            .child(caption(f.detail.clone()).text_color(t.text_secondary))
                            .when_some(f.manual.clone(), |d, m| {
                                d.child(
                                    caption(trf("What you can do: {0}", &[&m]))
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
        let t = FluentTheme::of(cx);
        let st = self.state.clone();
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let bar_w = row_width(crate::views::settings::settings_page_width(viewport_w));
        let mut cards: Vec<AnyElement> = Vec::new();

        cards.push(
            title(tr("OS Integrity"))
                .text_color(t.text_primary)
                .min_h(px(38.0))
                .mb(px(12.0))
                .into_any_element(),
        );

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
                // V19: laid out like every settings row: text on the left (title, then the
                // descriptions 2 px apart), the switch in the right column; "Recommended" in plain
                // accent text as on the onboarding cards.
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
                            FluentToggleSwitch::new("osi-toggle", st.enabled)
                                .on_off_content(tr("On"), tr("Off"))
                                .disabled(self.busy)
                                .on_toggle(move |next, window, cx| {
                                    let _ = weak.update(cx, |this, cx| this.toggle(next, window, cx));
                                }),
                        ),
                )
                .into_any_element(),
        );

        // Status line and actions.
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

        // Open findings, most severe first.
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

        // Checks that could not run on this PC or in the time budget.
        let not_checked: Vec<&OsIntegrityRow> =
            st.rows.iter().filter(|r| r.state == "notChecked").collect();
        if !not_checked.is_empty() {
            cards.push(subtitle(tr("Not checked")).text_color(t.text_primary).mt(px(12.0)).into_any_element());
            let mut col = v_flex().w_full().gap(px(4.0));
            for r in not_checked {
                col = col.child(
                    caption(format!(
                        "{}: {}",
                        r.title,
                        r.reason.clone().unwrap_or_default()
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

        // Ignored findings with Stop ignoring.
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
                                        .child(body(f.title.clone()).text_color(t.text_primary))
                                        .child(caption(f.detail.clone()).text_color(t.text_secondary)),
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

/// U24: the agent's ISO 8601 UTC time as local `M/d/yyyy h:mm AM/PM`; unparsable text stays as is.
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
        let s = last_check_text("2026-12-01T14:05:03.123Z");
        assert!(!s.contains('T') && !s.contains(".123"), "{s}");
        assert!(s.contains("2026") && (s.ends_with("AM") || s.ends_with("PM")), "{s}");
        assert_eq!(last_check_text("garbage"), "garbage");
    }
}
