// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Settings > OS Integrity (0.4.2 item 1): the Recommended on/off switch, Check now, findings with
//! Fix / Ignore, Fix all, Undo last fix, "not checked" rows, and the Ignored list with Stop ignoring.

use std::rc::Rc;
use std::sync::Arc;

use br_contracts::{OsIntegrityFinding, OsIntegrityPlan, OsIntegrityRow, OsIntegrityState};
use gpui::AppContext as _;
use gpui::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentInfoBar, FluentProgressRing, FluentToggleSwitch, InfoBarSeverity,
    fluent_card, render_content_dialog,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, subtitle, title};
use crate::mock::AgentApi;

pub type SettingsChangedCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Red banner / page headline text for an open critical finding (plan 0.4.2 item 1).
pub const CRITICAL_TITLE: &str = "Someone may be able to open your BetterRecall data";

const INTRO: &str = "Looks for common Windows backdoors and weak security settings that would let another person or program read your BetterRecall data. It reads a fixed list of places; it does not scan your files. Read-only, no admin rights, no network. Runs when BetterRecall starts and once a day. A finding only warns; it never locks BetterRecall or pauses capture.";

pub struct OsIntegrityView {
    agent: Arc<dyn AgentApi>,
    state: OsIntegrityState,
    busy: bool,
    banner: Option<(InfoBarSeverity, String)>,
    /// Confirm dialog before the elevated fix: what will change, per finding.
    confirm: Option<OsIntegrityPlan>,
    confirm_undo: bool,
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
            confirm: None,
            confirm_undo: false,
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

    /// Fix one finding or all fixable open ones: get the plan, then confirm before UAC.
    fn start_fix(&mut self, items: Vec<(String, String)>, cx: &mut Context<Self>) {
        if self.busy || items.is_empty() {
            return;
        }
        self.busy = true;
        self.banner = None;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.os_integrity_plan(&items) }).await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(plan) if plan.items.is_empty() => {
                        this.banner = Some((
                            InfoBarSeverity::Informational,
                            "Nothing to fix: the values changed since the last check. Check again.".to_string(),
                        ));
                    }
                    Ok(plan) => this.confirm = Some(plan),
                    Err(e) => this.banner = Some((InfoBarSeverity::Error, e.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_fix(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.confirm.take() else {
            return;
        };
        let items: Vec<(String, String)> = plan
            .items
            .iter()
            .map(|i| (i.check.clone(), i.fingerprint.clone()))
            .collect();
        let restart = plan.items.iter().any(|i| i.restart_needed);
        self.call(
            move |a| {
                a.os_integrity_fix(&items)?;
                a.os_integrity_run()
            },
            cx,
        );
        if restart {
            self.banner = Some((
                InfoBarSeverity::Informational,
                "Some changes take effect after you restart Windows.".to_string(),
            ));
        }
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
            "critical" => ("Critical", t.system_critical),
            "warning" => ("Warning", t.system_caution),
            _ => ("Info", t.text_secondary),
        };
        let check = row.check.clone();
        let fp = f.fingerprint.clone();
        let check2 = row.check.clone();
        let fp2 = f.fingerprint.clone();
        let has_fix = f.fix.is_some();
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
                            .when_some(f.manual.clone().filter(|_| !has_fix), |d, m| {
                                d.child(caption(m).text_color(t.text_secondary))
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap(px(8.0))
                            .when(has_fix, |d| {
                                d.child(
                                    FluentButton::new(("osi-fix", idx))
                                        .label("Fix")
                                        .disabled(self.busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.start_fix(vec![(check.clone(), fp.clone())], cx);
                                        })),
                                )
                            })
                            .child(
                                FluentButton::new(("osi-ignore", idx))
                                    .label("Ignore")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let (c, f) = (check2.clone(), fp2.clone());
                                        this.call(move |a| a.os_integrity_ignore(&c, &f, true), cx);
                                    })),
                            ),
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
        let bar_w = 960.0f32.min((viewport_w - 290.0).max(320.0)) - 48.0;
        let mut cards: Vec<AnyElement> = Vec::new();

        cards.push(
            title("OS Integrity")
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
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(6.0))
                        .child(
                            h_flex()
                                .gap(px(8.0))
                                .items_center()
                                .child(body_strong("Check Windows for backdoors").text_color(t.text_primary))
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .rounded(px(4.0))
                                        .bg(t.accent_fill_default)
                                        .child(caption("Recommended").text_color(t.text_on_accent_primary)),
                                ),
                        )
                        .child(caption(INTRO).text_color(t.text_secondary))
                        .child(
                            FluentToggleSwitch::new("osi-toggle", st.enabled)
                                .on_off_content("On", "Off")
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
            (_, true) => "Checking…".to_string(),
            (Some(when), false) => format!("Last check: {when} ({} ms)", st.elapsed_ms),
            (None, false) => "Not checked yet.".to_string(),
        };
        let fixable: Vec<(String, String)> = self
            .open_findings()
            .filter(|(_, f)| f.fix.is_some())
            .map(|(r, f)| (r.check.clone(), f.fingerprint.clone()))
            .collect();
        let any_open = self.open_findings().next().is_some();
        let last_fix = st.last_fix.clone();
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
                                .label("Check now")
                                .disabled(self.busy || st.running)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.call(|a| a.os_integrity_run(), cx);
                                })),
                        )
                        .when(!fixable.is_empty(), |d| {
                            let items = fixable.clone();
                            d.child(
                                FluentButton::new("osi-fix-all")
                                    .label("Fix all integrity problems")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.start_fix(items.clone(), cx);
                                    })),
                            )
                        })
                        .when(any_open, |d| {
                            d.child(
                                FluentButton::new("osi-ignore-all")
                                    .label("Ignore all")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.call(|a| a.os_integrity_ignore_all(), cx);
                                    })),
                            )
                        })
                        .when(last_fix.is_some(), |d| {
                            d.child(
                                FluentButton::new("osi-undo")
                                    .label("Undo last fix")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm_undo = true;
                                        cx.notify();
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
                    CRITICAL_TITLE,
                    "A sign of a backdoor was found below. Fix it, or ignore it if you made this change yourself.",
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
            cards.push(subtitle("Findings").text_color(t.text_primary).mt(px(12.0)).into_any_element());
            for (i, (r, f)) in open.iter().enumerate() {
                cards.push(self.render_finding(i, r, f, &t, cx));
            }
        } else if st.last_run.is_some() {
            cards.push(
                body("No open findings.")
                    .text_color(t.text_secondary)
                    .mt(px(8.0))
                    .into_any_element(),
            );
        }

        // Checks that could not run on this PC or in the time budget.
        let not_checked: Vec<&OsIntegrityRow> =
            st.rows.iter().filter(|r| r.state == "notChecked").collect();
        if !not_checked.is_empty() {
            cards.push(subtitle("Not checked").text_color(t.text_primary).mt(px(12.0)).into_any_element());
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
                caption(format!("{passed} of {} checks passed.", st.rows.len()))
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
            cards.push(subtitle("Ignored").text_color(t.text_primary).mt(px(12.0)).into_any_element());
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
                                        .label("Stop ignoring")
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

        let dialog: Option<AnyElement> = if let Some(plan) = self.confirm.clone() {
            let mut body_col = v_flex().gap(px(8.0)).child(
                body("BetterRecall asks for administrator rights once (UAC) and makes these changes. It creates a restore point first when System Restore is on, and saves every value it changes so Undo last fix can put them back.")
                    .text_color(t.text_primary),
            );
            for item in &plan.items {
                let mut c = v_flex().gap(px(2.0)).child(body_strong(item.title.clone()).text_color(t.text_primary));
                for line in &item.changes {
                    c = c.child(caption(format!("• {line}")).text_color(t.text_secondary));
                }
                if item.restart_needed {
                    c = c.child(caption("Takes effect after a restart.").text_color(t.system_caution));
                }
                body_col = body_col.child(c);
            }
            Some(render_content_dialog(
                "osi-confirm",
                "Fix these problems?",
                body_col.into_any_element(),
                "Fix",
                "Cancel",
                false,
                false,
                &t,
                cx.listener(|this, _, _, cx| this.run_fix(cx)),
                cx.listener(|this, _, _, cx| {
                    this.confirm = None;
                    cx.notify();
                }),
            ))
        } else if self.confirm_undo {
            let name = st.last_fix.clone().unwrap_or_default();
            Some(render_content_dialog(
                "osi-undo-confirm",
                "Undo the last fix?",
                body(format!("BetterRecall asks for administrator rights once (UAC) and puts back every value saved in {name}."))
                    .text_color(t.text_primary)
                    .into_any_element(),
                "Undo",
                "Cancel",
                false,
                false,
                &t,
                cx.listener(move |this, _, _, cx| {
                    this.confirm_undo = false;
                    let n = name.clone();
                    this.call(
                        move |a| {
                            a.os_integrity_undo(&n)?;
                            a.os_integrity_run()
                        },
                        cx,
                    );
                }),
                cx.listener(|this, _, _, cx| {
                    this.confirm_undo = false;
                    cx.notify();
                }),
            ))
        } else {
            None
        };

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
                        v_flex()
                            .w_full()
                            .max_w(px(1000.0))
                            .pt(px(9.0))
                            .px(px(24.0))
                            .pb(px(24.0))
                            .gap(px(4.0))
                            .children(cards),
                    ),
            )
            .children(dialog)
    }
}
