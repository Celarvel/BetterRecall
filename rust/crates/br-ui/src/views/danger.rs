// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `DangerZonePage.xaml(.cs)` port + sweep finding S8-6:
//! - Panic flush, Export captures, Delete a time range, Delete one app, Delete everything.
//! - S8-6: Purge All asks for the unlock password whenever Hello is unavailable and a password
//!   is set (never falling back to a Hello prompt that cannot succeed).

use std::rc::Rc;
use std::sync::Arc;

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Timelike, Utc};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentCheckBox, FluentInfoBar, InfoBarSeverity, fluent_card,
    render_content_dialog, render_fluent_text_box,
};
use crate::fluent::icons::{CALENDAR, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, title};
use crate::mock::{
    AgentApi, AgentError, EffectiveUnlockMode, FreshPurge, PURGE_CONFIRM_ROUNDS, PurgeScope,
    effective_unlock_mode, format_date_time_g, purge_confirm_fresh,
    format_int_commas,
};

pub type DangerStatusCb = Rc<dyn Fn(&mut Window, &mut App)>;

const CONFIRM_PHRASE: &str = "delete everything";

#[derive(Debug, Clone)]
enum DangerDialog {
    ExportWarn {
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        app: Option<String>,
        jpeg: bool,
        count: usize,
        images: usize,
    },
    PurgeConfirm {
        what: String,
        rows: usize,
        scope: PurgeScope,
        round: u8,
    },
}

#[derive(Debug, Clone, Copy)]
struct DateTimeSelection {
    date: NaiveDate,
    hour: u32,
    minute: u32,
}

impl DateTimeSelection {
    fn to_utc(self) -> DateTime<Utc> {
        let naive = self
            .date
            .and_hms_opt(self.hour.min(23), self.minute.min(59), 0)
            .unwrap_or_else(|| self.date.and_hms_opt(0, 0, 0).unwrap());
        Local
            .from_local_datetime(&naive)
            .earliest()
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(Utc::now)
    }

    fn format_date(self) -> String {
        format!("{}/{}/{}", self.date.month(), self.date.day(), self.date.year())
    }
}

pub struct DangerZoneView {
    agent: Arc<dyn AgentApi>,
    on_status_changed: DangerStatusCb,
    on_wipe_cancelled: Option<DangerStatusCb>,
    wipe_only: bool,
    result_bar: Option<(InfoBarSeverity, String)>,

    export_from: DateTimeSelection,
    export_to: DateTimeSelection,
    export_app_input: Entity<InputState>,
    export_jpeg: bool,

    range_from: DateTimeSelection,
    range_to: DateTimeSelection,
    purge_app_input: Entity<InputState>,

    all_confirm_open: bool,
    all_phrase_input: Entity<InputState>,
    all_pass_input: Entity<InputState>,

    dialog: Option<DangerDialog>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl DangerZoneView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        on_status_changed: DangerStatusCb,
        on_wipe_cancelled: Option<DangerStatusCb>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let now_local = agent.now().with_timezone(&Local);
        let today = now_local.date_naive();
        let start = DateTimeSelection {
            date: today,
            hour: 0,
            minute: 0,
        };
        let end = DateTimeSelection {
            date: today,
            hour: now_local.hour(),
            minute: now_local.minute(),
        };

        let export_app_input = cx.new(|cx| InputState::new(window, cx).placeholder("chrome"));
        let purge_app_input = cx.new(|cx| InputState::new(window, cx).placeholder("chrome.exe"));
        let all_phrase_input = cx.new(|cx| InputState::new(window, cx));
        let all_pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Passphrase")
        });

        let sub1 = cx.subscribe_in(&all_phrase_input, window, |_, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        let sub2 = cx.subscribe_in(&all_pass_input, window, |_, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });

        let focus_handle = cx.focus_handle().tab_stop(true);
        Self {
            agent,
            on_status_changed,
            on_wipe_cancelled,
            wipe_only: false,
            result_bar: None,
            export_from: start,
            export_to: end,
            export_app_input,
            export_jpeg: false,
            range_from: start,
            range_to: end,
            purge_app_input,
            all_confirm_open: false,
            all_phrase_input,
            all_pass_input,
            dialog: None,
            focus_handle,
            _subscriptions: vec![sub1, sub2],
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn reload(&mut self, wipe_only: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.result_bar = None;
        self.wipe_only = wipe_only && self.agent.status().locked;
        if self.wipe_only {
            self.all_confirm_open = true;
            self.all_phrase_input
                .update(cx, |i, cx| i.set_value(String::new(), window, cx));
            self.all_pass_input
                .update(cx, |i, cx| i.set_value(String::new(), window, cx));
            self.all_phrase_input.update(cx, |i, cx| i.focus(window, cx));
        }
        cx.notify();
    }

    fn phrase_matches(&self, cx: &App) -> bool {
        self.all_phrase_input
            .read(cx)
            .value()
            .trim()
            .eq_ignore_ascii_case(CONFIRM_PHRASE)
    }

    fn start_export(&mut self, cx: &mut Context<Self>) {
        let from = self.export_from.to_utc();
        let to = self.export_to.to_utc();
        if from >= to {
            self.result_bar = Some((
                InfoBarSeverity::Error,
                "The start must be before the end.".to_string(),
            ));
            cx.notify();
            return;
        }
        let app_txt = self.export_app_input.read(cx).value().trim().to_string();
        let app = (!app_txt.is_empty()).then_some(app_txt);
        let jpeg = self.export_jpeg;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    agent
                        .export_captures(from, to, app.as_deref(), jpeg, true)
                        .map(|r| (r, app))
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok((res, _)) if res.count == 0 => {
                        this.result_bar = Some((
                            InfoBarSeverity::Informational,
                            "Nothing was captured in that range.".to_string(),
                        ));
                    }
                    Ok((res, app)) => {
                        this.dialog = Some(DangerDialog::ExportWarn {
                            from,
                            to,
                            app,
                            jpeg,
                            count: res.count,
                            images: res.images,
                        });
                    }
                    Err(e) => {
                        this.result_bar = Some((InfoBarSeverity::Error, e.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_purge_range(&mut self, cx: &mut Context<Self>) {
        let from = self.range_from.to_utc();
        let to = self.range_to.to_utc();
        if from >= to {
            self.result_bar = Some((
                InfoBarSeverity::Error,
                "The start must be before the end.".to_string(),
            ));
            cx.notify();
            return;
        }
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.purge_preview(PurgeScope::Range { from, to }) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(reply) => {
                        let rows = reply.rows.unwrap_or(0);
                        let what = format!(
                            "Delete everything captured from {} to {}?",
                            format_date_time_g(from),
                            format_date_time_g(to)
                        );
                        this.dialog = Some(DangerDialog::PurgeConfirm {
                            what,
                            rows,
                            scope: PurgeScope::Range { from, to },
                            round: 1,
                        });
                    }
                    Err(e) => {
                        this.result_bar = Some((InfoBarSeverity::Error, e.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_purge_app(&mut self, cx: &mut Context<Self>) {
        let app = self.purge_app_input.read(cx).value().trim().to_string();
        if app.is_empty() {
            return;
        }
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    agent.purge_preview(PurgeScope::App(app.clone())).map(|r| (r, app))
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok((reply, app)) => {
                        let rows = reply.rows.unwrap_or(0);
                        let what = format!("Delete everything captured from {app}?");
                        this.dialog = Some(DangerDialog::PurgeConfirm {
                            what,
                            rows,
                            scope: PurgeScope::App(app),
                            round: 1,
                        });
                    }
                    Err(e) => {
                        this.result_bar = Some((InfoBarSeverity::Error, e.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_all_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.all_confirm_open = true;
        let mode = effective_unlock_mode(self.agent.as_ref());
        let hint = if mode == EffectiveUnlockMode::Password {
            "Unlock password"
        } else {
            "Passphrase"
        };
        self.all_phrase_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.all_pass_input.update(cx, |i, cx| {
            i.set_value(String::new(), window, cx);
            i.set_placeholder(hint, window, cx);
        });
        self.all_phrase_input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    fn cancel_all_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.all_confirm_open = false;
        self.all_phrase_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.all_pass_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        if self.wipe_only {
            self.wipe_only = false;
            if let Some(cb) = &self.on_wipe_cancelled {
                cb(window, cx);
            }
        }
        cx.notify();
    }

    fn execute_purge_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.phrase_matches(cx) {
            return;
        }
        let mode = effective_unlock_mode(self.agent.as_ref());
        let needs_secret = !self.wipe_only && mode != EffectiveUnlockMode::Hello;
        let pass = if needs_secret {
            let v = self.all_pass_input.read(cx).value().to_string();
            Some(v)
        } else {
            None
        };
        self.all_pass_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));

        let wipe_only = self.wipe_only;
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.purge_all(pass.as_deref(), wipe_only) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                match res {
                    Ok(res) => {
                        this.wipe_only = false;
                        this.all_confirm_open = false;
                        this.all_phrase_input
                            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
                        let mut msg = format!(
                            "Everything was deleted ({} captures).",
                            format_int_commas(res.purged as i64)
                        );
                        if res.undeleted > 0 {
                            msg.push_str(&format!(
                                " {} replay files could not be deleted yet; they will be removed the next time BetterRecall starts.",
                                format_int_commas(res.undeleted as i64)
                            ));
                        }
                        this.result_bar = Some((
                            if res.undeleted > 0 {
                                InfoBarSeverity::Warning
                            } else {
                                InfoBarSeverity::Success
                            },
                            msg,
                        ));
                        (this.on_status_changed)(window, cx);
                    }
                    Err(e) => {
                        this.result_bar = Some((InfoBarSeverity::Error, e.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_date_picker(
        id: &'static str,
        header: &'static str,
        sel: DateTimeSelection,
        t: &FluentTheme,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let hover_bg = t.control_fill_secondary;
        v_flex()
            .gap(px(8.0))
            .child(body(header).text_color(t.text_primary))
            .child(
                h_flex()
                    .id(id)
                    .w(px(242.0))
                    .h(px(32.0))
                    .px(px(12.0))
                    .items_center()
                    .justify_between()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(t.control_stroke_default)
                    .bg(t.control_fill_default)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(on_click)
                    .child(body(sel.format_date()).text_color(t.text_primary))
                    .child(glyph_icon(CALENDAR, 14.0).text_color(t.text_secondary)),
            )
            .into_any_element()
    }

    fn render_time_picker(
        id: &'static str,
        header: &'static str,
        sel: DateTimeSelection,
        t: &FluentTheme,
        on_bump_hour: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        on_bump_min: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let hover_bg = t.control_fill_secondary;
        v_flex()
            .gap(px(8.0))
            .child(body(header).text_color(t.text_primary))
            .child(
                h_flex()
                    .w(px(242.0))
                    .h(px(32.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(t.control_stroke_default)
                    .bg(t.control_fill_default)
                    .overflow_hidden()
                    .child(
                        div()
                            .id((id, 0usize))
                            .flex_1()
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(on_bump_hour)
                            .child(body(sel.hour.to_string()).text_color(t.text_primary)),
                    )
                    .child(div().w(px(1.0)).h_full().bg(t.control_stroke_default))
                    .child(
                        div()
                            .id((id, 1usize))
                            .flex_1()
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(on_bump_min)
                            .child(body(format!("{:02}", sel.minute)).text_color(t.text_primary)),
                    ),
            )
            .into_any_element()
    }
}

impl DangerZoneView {
    fn after_fresh_purge(
        &mut self,
        res: FreshPurge,
        what: String,
        scope: PurgeScope,
        round: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match res {
            FreshPurge::Done(r) => self.finish_purge_confirm(r, window, cx),
            FreshPurge::More(rows) if round < PURGE_CONFIRM_ROUNDS => {
                self.dialog = Some(DangerDialog::PurgeConfirm { what, rows, scope, round: round + 1 });
                cx.notify();
            }
            FreshPurge::More(_) => cx.notify(),
        }
    }

    fn finish_purge_confirm(
        &mut self,
        res: Result<usize, AgentError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match res {
            Ok(n) => {
                self.result_bar = Some((
                    InfoBarSeverity::Success,
                    format!("Deleted {} captures.", format_int_commas(n as i64)),
                ));
                (self.on_status_changed)(window, cx);
            }
            Err(e) => {
                self.result_bar = Some((InfoBarSeverity::Error, e.message));
            }
        }
        cx.notify();
    }
}

impl Render for DangerZoneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let wipe = self.wipe_only && self.agent.status().locked;
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let stack_pickers = viewport_w < 880.0;

        // S8-6: Resolve effective unlock mode — if Hello is unavailable and a password is set,
        // Password mode is active so Purge All prompts for the password instead of broken Hello.
        let unlock_mode = effective_unlock_mode(self.agent.as_ref());
        let show_pass_field = !wipe && unlock_mode != EffectiveUnlockMode::Hello;
        let pass_header = if unlock_mode == EffectiveUnlockMode::Password {
            "Unlock password"
        } else {
            "Passphrase"
        };
        let phrase_ok = self.phrase_matches(cx);
        let pass_ok = !show_pass_field || !self.all_pass_input.read(cx).value().is_empty();
        let can_purge_all = phrase_ok && pass_ok;

        let picker_row = |a: AnyElement, b: AnyElement| -> AnyElement {
            if stack_pickers {
                v_flex().gap(px(8.0)).child(a).child(b).into_any_element()
            } else {
                h_flex().gap(px(8.0)).child(a).child(b).into_any_element()
            }
        };

        let dialog_overlay = self.dialog.clone().map(|dlg| match dlg {
            DangerDialog::ExportWarn {
                from,
                to,
                app,
                jpeg,
                count,
                images,
            } => {
                let msg = format!(
                    "{} captures ({} images) will be written to a zip file that is not encrypted. Anyone who can open that folder can see them. Delete the copy when you are done.",
                    format_int_commas(count as i64),
                    format_int_commas(images as i64)
                );
                render_content_dialog(
                    "danger-export-warn",
                    "The export is not encrypted",
                    body(msg).text_color(t.text_primary).into_any_element(),
                    "Choose file",
                    "Cancel",
                    false,
                    false,
                    &t,
                    cx.listener(move |this, _, _, cx| {
                        this.dialog = None;
                        let path = format!(
                            r"C:\Users\you\Documents\BetterRecall-export-{}.zip",
                            from.format("%Y%m%d-%H%M")
                        );
                        let agent = this.agent.clone();
                        let app = app.clone();
                        cx.spawn(async move |weak, cx| {
                            let res = cx
                                .background_spawn(async move {
                                    agent.export_captures(from, to, app.as_deref(), jpeg, false)
                                })
                                .await;
                            let _ = weak.update(cx, |this, cx| {
                                match res {
                                    Ok(r) => {
                                        this.result_bar = Some((
                                            InfoBarSeverity::Success,
                                            format!(
                                                "Exported {} captures to {path}. This copy is not encrypted.",
                                                format_int_commas(r.count as i64)
                                            ),
                                        ));
                                    }
                                    Err(e) => {
                                        this.result_bar = Some((InfoBarSeverity::Error, e.message));
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                )
            }
            DangerDialog::PurgeConfirm { what, rows, scope, round } => {
                let msg = format!(
                    "{what}\n\n{} captures will be deleted. This cannot be undone.",
                    format_int_commas(rows as i64)
                );
                render_content_dialog(
                    "danger-purge-confirm",
                    "Delete captures?",
                    body(msg).text_color(t.text_primary).into_any_element(),
                    "Delete",
                    "Cancel",
                    true,
                    false,
                    &t,
                    cx.listener(move |this, _, window, cx| {
                        this.dialog = None;
                        let (what, scope) = (what.clone(), scope.clone());
                        if !this.agent.is_live() {
                            let res = purge_confirm_fresh(&*this.agent, scope.clone(), rows);
                            this.after_fresh_purge(res, what, scope, round, window, cx);
                            return;
                        }
                        // A fresh preview, then the purge, which can take a while on a large store: off the UI thread.
                        let agent = this.agent.clone();
                        cx.spawn_in(window, async move |weak, cx| {
                            let s = scope.clone();
                            let res = cx
                                .background_spawn(async move { purge_confirm_fresh(&*agent, s, rows) })
                                .await;
                            let _ = weak.update_in(cx, |this, window, cx| {
                                this.after_fresh_purge(res, what, scope, round, window, cx);
                            });
                        })
                        .detach();
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                )
            }
        });

        let nav_w = if viewport_w >= 1008.0 {
            261.0
        } else if viewport_w >= 641.0 {
            49.0
        } else {
            28.0
        };
        let col_w = (viewport_w - nav_w).clamp(320.0, 997.0);

        div()
            .id("danger-root")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .child(
                v_flex()
                    .id("danger-scroll")
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .child(
                        v_flex()
                            .w(px(col_w))
                            .min_w_0()
                            .pt(px(8.0))
                            .px(px(24.0))
                            .pb(px(24.0))
                            .gap(px(12.0))
                            .child(
                                title("Danger zone")
                                    .text_color(t.text_primary)
                                    .min_h(px(38.0))
                                    .mb(px(12.0)),
                            )
                            .when_some(self.result_bar.clone(), |col, (sev, msg)| {
                                col.child(
                                    FluentInfoBar::new("danger-result-bar", sev, "", msg)
                                        .closable(true)
                                        .on_close(cx.listener(|this, _, _, cx| {
                                            this.result_bar = None;
                                            cx.notify();
                                        })),
                                )
                            })
                            // 1. Panic flush
                            .when(!wipe, |col| {
                                col.child(
                                    fluent_card(&t)
                                        .px(px(16.0))
                                        .py(px(12.0))
                                        .when(self.result_bar.is_none(), |c| c.mt(px(12.0)))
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
                                                        body_strong("Panic flush")
                                                            .text_color(t.text_primary),
                                                    )
                                                    .child(
                                                        body("Clears the replay buffer, queues and preview cache from memory and flushes the database log. If panic purge minutes is set, it also deletes that many recent minutes.")
                                                            .text_color(t.text_secondary),
                                                    ),
                                            )
                                            .child(
                                                FluentButton::new("danger-panic-btn")
                                                    .danger()
                                                    .label("Panic flush now")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        match this.agent.panic_flush() {
                                                            Ok(()) => {
                                                                this.result_bar = Some((
                                                                    InfoBarSeverity::Success,
                                                                    "Panic flush done.".to_string(),
                                                                ));
                                                                (this.on_status_changed)(window, cx);
                                                            }
                                                            Err(e) => {
                                                                this.result_bar = Some((
                                                                    InfoBarSeverity::Error,
                                                                    e.message,
                                                                ));
                                                            }
                                                        }
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                                )
                            })
                            // 2. Export captures
                            .when(!wipe, |col| {
                                let exp_from = picker_row(
                                    Self::render_date_picker(
                                        "exp-from-date",
                                        "From",
                                        self.export_from,
                                        &t,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(d) = this.export_from.date.pred_opt() {
                                                this.export_from.date = d;
                                                cx.notify();
                                            }
                                        }),
                                    ),
                                    Self::render_time_picker(
                                        "exp-from-time",
                                        "From time",
                                        self.export_from,
                                        &t,
                                        cx.listener(|this, _, _, cx| {
                                            this.export_from.hour = (this.export_from.hour + 1) % 24;
                                            cx.notify();
                                        }),
                                        cx.listener(|this, _, _, cx| {
                                            this.export_from.minute =
                                                (this.export_from.minute + 15) % 60;
                                            cx.notify();
                                        }),
                                    ),
                                );
                                let exp_to = picker_row(
                                    Self::render_date_picker(
                                        "exp-to-date",
                                        "To",
                                        self.export_to,
                                        &t,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(d) = this.export_to.date.succ_opt() {
                                                this.export_to.date = d;
                                                cx.notify();
                                            }
                                        }),
                                    ),
                                    Self::render_time_picker(
                                        "exp-to-time",
                                        "To time",
                                        self.export_to,
                                        &t,
                                        cx.listener(|this, _, _, cx| {
                                            this.export_to.hour = (this.export_to.hour + 1) % 24;
                                            cx.notify();
                                        }),
                                        cx.listener(|this, _, _, cx| {
                                            this.export_to.minute =
                                                (this.export_to.minute + 15) % 60;
                                            cx.notify();
                                        }),
                                    ),
                                );

                                col.child(
                                    fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                                        v_flex()
                                            .w_full()
                                            .gap(px(8.0))
                                            .child(
                                                body_strong("Export captures")
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                body("Writes the captures of a time range, optionally of one app, to a zip file: the images plus captures.json with time, app, title and text.")
                                                    .text_color(t.text_secondary),
                                            )
                                            .child(exp_from)
                                            .child(exp_to)
                                            .child(
                                                v_flex()
                                                    .gap(px(8.0))
                                                    .child(
                                                        body("Process name (optional)")
                                                            .text_color(t.text_primary),
                                                    )
                                                    .child(
                                                        render_fluent_text_box(
                                                            "danger-export-app",
                                                            &self.export_app_input,
                                                            false,
                                                            false,
                                                            Some(240.0),
                                                            window,
                                                            cx,
                                                        )
                                                        .w(px(240.0)),
                                                    ),
                                            )
                                            .child({
                                                let weak = cx.entity().downgrade();
                                                FluentCheckBox::new(
                                                    "danger-export-jpeg",
                                                    self.export_jpeg,
                                                )
                                                .label("Convert images to JPEG")
                                                .on_toggle(move |next, _, cx| {
                                                    let _ = weak.update(cx, |this, cx| {
                                                        this.export_jpeg = next;
                                                        cx.notify();
                                                    });
                                                })
                                            })
                                            .child(
                                                h_flex().child(
                                                    FluentButton::new("danger-export-btn")
                                                        .label("Export\u{2026}")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.start_export(cx);
                                                        })),
                                                ),
                                            ),
                                    ),
                                )
                            })
                            // 3. Delete a time range
                            .when(!wipe, |col| {
                                let rng_from = picker_row(
                                    Self::render_date_picker(
                                        "rng-from-date",
                                        "From",
                                        self.range_from,
                                        &t,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(d) = this.range_from.date.pred_opt() {
                                                this.range_from.date = d;
                                                cx.notify();
                                            }
                                        }),
                                    ),
                                    Self::render_time_picker(
                                        "rng-from-time",
                                        "From time",
                                        self.range_from,
                                        &t,
                                        cx.listener(|this, _, _, cx| {
                                            this.range_from.hour = (this.range_from.hour + 1) % 24;
                                            cx.notify();
                                        }),
                                        cx.listener(|this, _, _, cx| {
                                            this.range_from.minute =
                                                (this.range_from.minute + 15) % 60;
                                            cx.notify();
                                        }),
                                    ),
                                );
                                let rng_to = picker_row(
                                    Self::render_date_picker(
                                        "rng-to-date",
                                        "To",
                                        self.range_to,
                                        &t,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(d) = this.range_to.date.succ_opt() {
                                                this.range_to.date = d;
                                                cx.notify();
                                            }
                                        }),
                                    ),
                                    Self::render_time_picker(
                                        "rng-to-time",
                                        "To time",
                                        self.range_to,
                                        &t,
                                        cx.listener(|this, _, _, cx| {
                                            this.range_to.hour = (this.range_to.hour + 1) % 24;
                                            cx.notify();
                                        }),
                                        cx.listener(|this, _, _, cx| {
                                            this.range_to.minute =
                                                (this.range_to.minute + 15) % 60;
                                            cx.notify();
                                        }),
                                    ),
                                );

                                col.child(
                                    fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                                        v_flex()
                                            .w_full()
                                            .gap(px(8.0))
                                            .child(
                                                body_strong("Delete a time range")
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                body("Deletes captures, transcripts and keyframes between two times. You see how many first.")
                                                    .text_color(t.text_secondary),
                                            )
                                            .child(rng_from)
                                            .child(rng_to)
                                            .child(
                                                h_flex().child(
                                                    FluentButton::new("danger-range-btn")
                                                        .label("Delete range\u{2026}")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.start_purge_range(cx);
                                                        })),
                                                ),
                                            ),
                                    ),
                                )
                            })
                            // 4. Delete one app
                            .when(!wipe, |col| {
                                col.child(
                                    fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                                        v_flex()
                                            .w_full()
                                            .gap(px(8.0))
                                            .child(
                                                body_strong("Delete one app")
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                body("Deletes every capture of one app, by process name.")
                                                    .text_color(t.text_secondary),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap(px(8.0))
                                                    .items_end()
                                                    .child(
                                                        v_flex()
                                                            .gap(px(8.0))
                                                            .child(
                                                                body("Process name")
                                                                    .text_color(t.text_primary),
                                                            )
                                                            .child(
                                                                render_fluent_text_box(
                                                                    "danger-app-input",
                                                                    &self.purge_app_input,
                                                                    false,
                                                                    false,
                                                                    Some(240.0),
                                                                    window,
                                                                    cx,
                                                                )
                                                                .w(px(240.0)),
                                                            ),
                                                    )
                                                    .child(
                                                        FluentButton::new("danger-app-btn")
                                                            .label("Delete app\u{2026}")
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    this.start_purge_app(cx);
                                                                },
                                                            )),
                                                    ),
                                            ),
                                    ),
                                )
                            })
                            // 5. Delete everything (critical border + S8-6 password fallback)
                            .child(
                                fluent_card(&t)
                                    .px(px(16.0))
                                    .py(px(12.0))
                                    .border_color(t.system_critical)
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .gap(px(8.0))
                                            .child(
                                                body_strong("Delete everything")
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                body("Destroys the encryption key and deletes every capture, keyframe, transcript and saved replay. Nothing can be recovered.")
                                                    .text_color(t.text_secondary),
                                            )
                                            .when(!self.all_confirm_open, |c| {
                                                c.child(
                                                    h_flex().child(
                                                        FluentButton::new("danger-all-start")
                                                            .label("Delete everything\u{2026}")
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.start_all_confirm(
                                                                        window, cx,
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                                )
                                            })
                                            .when(self.all_confirm_open, |c| {
                                                c.child(
                                                    v_flex()
                                                        .gap(px(8.0))
                                                        .child(
                                                            body(format!(
                                                                "To confirm, type: {CONFIRM_PHRASE}"
                                                            ))
                                                            .text_color(t.text_primary),
                                                        )
                                                        .child(
                                                            render_fluent_text_box(
                                                                "danger-all-phrase",
                                                                &self.all_phrase_input,
                                                                false,
                                                                false,
                                                                Some(280.0),
                                                                window,
                                                                cx,
                                                            )
                                                            .w(px(320.0)),
                                                        )
                                                        .when(show_pass_field, |cc| {
                                                            cc.child(
                                                                v_flex()
                                                                    .gap(px(6.0))
                                                                    .child(
                                                                        body(pass_header)
                                                                            .text_color(
                                                                                t.text_primary,
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        render_fluent_text_box(
                                                                            "danger-all-pass",
                                                                            &self.all_pass_input,
                                                                            false,
                                                                            true,
                                                                            Some(280.0),
                                                                            window,
                                                                            cx,
                                                                        )
                                                                        .w(px(320.0)),
                                                                    ),
                                                            )
                                                        })
                                                        .child(
                                                            h_flex()
                                                                .gap(px(8.0))
                                                                .items_center()
                                                                .child(
                                                                    FluentButton::new(
                                                                        "danger-all-go",
                                                                    )
                                                                    .danger()
                                                                    .disabled(!can_purge_all)
                                                                    .label(
                                                                        "Unlock and delete everything",
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, window, cx| {
                                                                            this.execute_purge_all(
                                                                                window, cx,
                                                                            );
                                                                        },
                                                                    )),
                                                                )
                                                                .child(
                                                                    FluentButton::new(
                                                                        "danger-all-cancel",
                                                                    )
                                                                    .label("Cancel")
                                                                    .on_click(cx.listener(
                                                                        |this, _, window, cx| {
                                                                            this.cancel_all_confirm(
                                                                                window, cx,
                                                                            );
                                                                        },
                                                                    )),
                                                                ),
                                                        ),
                                                )
                                            }),
                                    ),
                            ),
                    ),
            )
            .when_some(dialog_overlay, |d, el| d.child(el))
    }
}
