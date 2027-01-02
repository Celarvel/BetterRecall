// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `DangerZonePage.xaml(.cs)` port + sweep finding S8-6:
//! - Panic, Export captures, Delete a time range, Delete one app, Delete everything.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, Timelike, Utc};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Pixels,
    Render, Styled as _, Subscription, Window, anchored, deferred,
    div, point, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{
    FluentButton, FluentCalendarDatePicker, FluentCheckBox, FluentInfoBar, FluentProgressRing,
    DropdownNav, FluentDropdownButton, FluentHyperlinkButton, FluentTimePicker, InfoBarSeverity, fluent_card, render_dropdown_popup, render_calendar_popup,
    render_content_dialog_focused, render_fluent_text_box, render_time_picker_popup,
    time_picker_hour_index,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::icons::{APPS, GLOBE, glyph_icon};
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::i18n::{tr, trf, trn};
use br_contracts::app_names;
use crate::mock::{
    AgentApi, AgentError, AgentErrors, EffectiveUnlockMode, ExportResult, FreshPurge,
    PURGE_CONFIRM_ROUNDS, PurgeScope, effective_unlock_mode, format_date_time_g,
    format_int_commas, friendly_error_text, friendly_server_error, purge_confirm_fresh,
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

#[derive(Debug, Clone)]
enum DangerResultAction {
    CancelExport,
    ShowInFolder(PathBuf),
}

fn hello_could_not_unlock(e: &AgentError) -> bool {
    [AgentErrors::UNLOCK_REQUIRED, AgentErrors::HELLO_MISSING]
        .iter()
        .any(|raw| e.message == *raw || e.message == friendly_server_error(Some(raw)))
}

fn wipe_needs_unlock(e: &AgentError) -> bool {
    e.message == AgentErrors::UNLOCK_REQUIRED
        || e.message == friendly_server_error(Some(AgentErrors::UNLOCK_REQUIRED))
}

fn wipe_refused_text(password_set: bool) -> &'static str {
    if password_set {
        tr("Your history is not locked by a passphrase, so it cannot be deleted without unlocking. Enter your unlock password to delete everything.")
    } else {
        tr("Your history is not locked by a passphrase, so it cannot be deleted without unlocking. Delete everything again to confirm with Windows Hello.")
    }
}

#[derive(Debug, Clone, Copy)]
struct DateTimeSelection {
    date: NaiveDate,
    hour: u32,
    minute: u32,
}

impl DateTimeSelection {
    fn naive(self) -> NaiveDateTime {
        self.date
            .and_hms_opt(self.hour.min(23), self.minute.min(59), 0)
            .unwrap_or_else(|| self.date.and_hms_opt(0, 0, 0).unwrap())
    }

    fn start_utc(self) -> DateTime<Utc> {
        br_contracts::local_range_start(self.naive())
    }

    fn end_utc(self) -> DateTime<Utc> {
        br_contracts::local_range_end(self.naive())
    }
}

#[derive(Debug, Clone, Copy)]
struct RangePick {
    from: DateTimeSelection,
    to: DateTimeSelection,
    picked: bool,
}

impl RangePick {
    fn today(now: NaiveDateTime) -> Self {
        let date = now.date();
        Self {
            from: DateTimeSelection { date, hour: 0, minute: 0 },
            to: DateTimeSelection { date, hour: now.hour(), minute: now.minute() },
            picked: false,
        }
    }

    fn refresh(&mut self, now: NaiveDateTime) {
        if !self.picked {
            *self = Self::today(now);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PickerSlot {
    ExportFrom,
    ExportTo,
    RangeFrom,
    RangeTo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PickerKind {
    Date,
    Time,
    App,
}

#[derive(Debug, Clone)]
struct Source {
    name: String,
    is_site: bool,
    count: usize,
}

impl Source {
    fn shown(&self) -> &str {
        if self.is_site { &self.name } else { app_names::label(&self.name) }
    }
}

const SOURCES_SHORT: usize = 5;

type PickerBounds = Rc<RefCell<HashMap<(PickerSlot, PickerKind), Bounds<Pixels>>>>;

pub struct DangerZoneView {
    agent: Arc<dyn AgentApi>,
    on_status_changed: DangerStatusCb,
    on_wipe_cancelled: Option<DangerStatusCb>,
    wipe_only: bool,
    panic_busy: bool,
    panic_ask: Option<(std::time::Instant, i32)>,
    result_bar: Option<(InfoBarSeverity, String)>,
    all_bar: Option<(InfoBarSeverity, String)>,
    result_action: Option<(String, DangerResultAction)>,
    export_cancel: Option<(u64, br_core::CancelSource)>,
    visit: u64,
    export_seq: u64,
    export_msg: Option<String>,
    force_pass: bool,
    wipe_refused: bool,

    export_range: RangePick,
    export_app: Option<String>,
    export_app_hi: Option<usize>,
    export_jpeg: bool,

    purge_range: RangePick,
    source_filter: Entity<InputState>,
    sources: Vec<Source>,
    sources_all: bool,
    sources_seq: u64,

    open_picker: Option<(PickerSlot, PickerKind)>,
    cal_year: i32,
    cal_month: u32,
    pending_time: (u32, u32),
    time_hour_scroll: gpui::ScrollHandle,
    time_min_scroll: gpui::ScrollHandle,
    picker_bounds: PickerBounds,

    all_confirm_open: bool,
    purge_all_busy: bool,
    all_phrase_input: Entity<InputState>,
    all_pass_input: Entity<InputState>,
    all_pass_hint: &'static str,
    last_lang: &'static str,

    dialog: Option<DangerDialog>,
    focus_handle: FocusHandle,
    dialog_focus: FocusHandle,
    dialog_buttons: (FocusHandle, FocusHandle),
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
        let now_local = agent.now().with_timezone(&Local).naive_local();
        let today = now_local.date();
        let day_so_far = RangePick::today(now_local);

        let source_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Find an app or website")));
        let all_phrase_input = cx.new(|cx| InputState::new(window, cx));
        let all_pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("Passphrase"))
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

        let sub3 = cx.subscribe_in(&source_filter, window, |_, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });

        let focus_handle = cx.focus_handle().tab_stop(true);
        Self {
            agent,
            on_status_changed,
            on_wipe_cancelled,
            panic_busy: false,
            panic_ask: None,
            wipe_only: false,
            result_bar: None,
            all_bar: None,
            result_action: None,
            export_cancel: None,
            visit: 0,
            export_seq: 0,
            export_msg: None,
            force_pass: false,
            wipe_refused: false,
            export_range: day_so_far,
            export_app: None,
            export_app_hi: None,
            export_jpeg: false,
            purge_range: day_so_far,
            source_filter,
            sources: Vec::new(),
            sources_all: false,
            sources_seq: 0,
            open_picker: None,
            cal_year: today.year(),
            cal_month: today.month(),
            pending_time: (0, 0),
            time_hour_scroll: gpui::ScrollHandle::new(),
            time_min_scroll: gpui::ScrollHandle::new(),
            picker_bounds: Rc::new(RefCell::new(HashMap::new())),
            all_confirm_open: false,
            purge_all_busy: false,
            all_phrase_input,
            all_pass_input,
            all_pass_hint: "Passphrase",
            last_lang: crate::i18n::current(),
            dialog: None,
            focus_handle,
            dialog_focus: cx.focus_handle(),
            dialog_buttons: (
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
            ),
            _subscriptions: vec![sub1, sub2, sub3],
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn reload(&mut self, wipe_only: bool, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.agent.now().with_timezone(&Local).naive_local();
        self.export_range.refresh(now);
        self.purge_range.refresh(now);
        if self.export_cancel.as_ref().is_some_and(|(_, s)| !s.is_cancelled()) {
            self.show_exporting();
        } else if !self.shows_export_bar() {
            self.result_bar = None;
        }
        self.open_picker = None;
        self.all_bar = None;
        self.wipe_refused = false;
        self.wipe_only = wipe_only && self.agent.status().locked;
        if self.wipe_only {
            self.all_confirm_open = true;
            self.all_phrase_input
                .update(cx, |i, cx| i.set_value(String::new(), window, cx));
            self.all_pass_input
                .update(cx, |i, cx| i.set_value(String::new(), window, cx));
            self.all_phrase_input.update(cx, |i, cx| i.focus(window, cx));
        }
        self.load_sources(cx);
        cx.notify();
    }

    fn load_sources(&mut self, cx: &mut Context<Self>) {
        self.sources_seq = self.sources_seq.wrapping_add(1);
        if self.agent.status().locked {
            self.sources.clear();
            return;
        }
        let (seq, agent) = (self.sources_seq, self.agent.clone());
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.facets(None, None) }).await;
            let _ = weak.update(cx, |this, cx| {
                if this.sources_seq != seq || this.agent.status().locked {
                    return;
                }
                match res {
                    Ok(f) => {
                        let source = |is_site| move |c: crate::mock::FacetCount| Source { name: c.name, is_site, count: c.count };
                        this.sources = f.apps.into_iter().map(source(false)).chain(f.sites.into_iter().map(source(true))).collect();
                        this.sources.sort_by_key(|s| std::cmp::Reverse(s.count));
                    }
                    Err(e) => br_core::Log::warn(&format!("delete page: no list of apps | {}", e.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn drop_sources(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sources_seq = self.sources_seq.wrapping_add(1);
        self.sources.clear();
        self.sources_all = false;
        self.export_app = None;
        self.source_filter.update(cx, |i, cx| i.set_value(String::new(), window, cx));
    }

    fn shows_export_bar(&self) -> bool {
        self.result_bar.as_ref().is_some_and(|(_, msg)| self.export_msg.as_ref() == Some(msg))
    }

    fn set_export_bar(&mut self, severity: InfoBarSeverity, msg: String) {
        self.export_msg = Some(msg.clone());
        self.result_bar = Some((severity, msg));
    }

    fn show_exporting(&mut self) {
        let msg = tr("Exporting\u{2026} You can keep using the app.").to_string();
        self.result_action = Some((msg.clone(), DangerResultAction::CancelExport));
        self.set_export_bar(InfoBarSeverity::Informational, msg);
    }

    pub fn on_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_export();
        // PRIVACY: the export result names a folder on this PC; it goes with the lock.
        if self.shows_export_bar() {
            self.result_bar = None;
            self.result_action = None;
        }
        self.drop_sources(window, cx);
        self.dialog = None;
        self.open_picker = None;
        if self.all_confirm_open {
            self.all_bar = None;
        }
        self.all_confirm_open = false;
        self.force_pass = false;
        self.wipe_refused = false;
        self.all_phrase_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.all_pass_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        cx.notify();
    }

    fn phrase_matches(&self, cx: &App) -> bool {
        self.all_phrase_input
            .read(cx)
            .value()
            .trim()
            .eq_ignore_ascii_case(CONFIRM_PHRASE)
    }

    fn open_dialog(&mut self, dialog: DangerDialog) {
        self.open_picker = None;
        self.dialog = Some(dialog);
    }

    fn start_export(&mut self, cx: &mut Context<Self>) {
        let from = self.export_range.from.start_utc();
        let to = self.export_range.to.end_utc();
        if from >= to {
            self.result_bar = Some((
                InfoBarSeverity::Error,
                tr("The start must be before the end.").to_string(),
            ));
            cx.notify();
            return;
        }
        let app = self.export_app.clone();
        let jpeg = self.export_jpeg;
        let agent = self.agent.clone();
        let visit = self.visit;
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    agent
                        .export_preview(from, to, app.as_deref(), jpeg)
                        .map(|r| (r, app))
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    _ if this.visit != visit => {}
                    Ok((res, _)) if res.count == 0 => {
                        this.result_bar = Some((
                            InfoBarSeverity::Informational,
                            tr("Nothing was captured in that range.").to_string(),
                        ));
                    }
                    Ok((res, app)) => {
                        this.open_dialog(DangerDialog::ExportWarn {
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
        let from = self.purge_range.from.start_utc();
        let to = self.purge_range.to.end_utc();
        if from >= to {
            self.result_bar = Some((
                InfoBarSeverity::Error,
                tr("The start must be before the end.").to_string(),
            ));
            cx.notify();
            return;
        }
        let what = trf(
            "Delete everything captured from {0} to {1}?",
            &[&format_date_time_g(from), &format_date_time_g(to)],
        );
        self.start_purge(PurgeScope::Range { from, to }, what, cx);
    }

    fn start_purge_recent(&mut self, from: DateTime<Utc>, cx: &mut Context<Self>) {
        let to = self.agent.now();
        let what = trf(
            "Delete everything captured from {0} to {1}?",
            &[&format_date_time_g(from), &format_date_time_g(to)],
        );
        self.start_purge(PurgeScope::Range { from, to }, what, cx);
    }

    fn start_purge(&mut self, scope: PurgeScope, what: String, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        let visit = self.visit;
        let preview = scope.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.purge_preview(preview) }).await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    _ if this.visit != visit => {}
                    Ok(_) if this.agent.status().locked => {}
                    Ok(reply) => {
                        let rows = reply.rows.unwrap_or(0);
                        this.open_dialog(DangerDialog::PurgeConfirm { what, rows, scope, round: 1 });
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
        self.open_picker = None;
        self.all_confirm_open = true;
        self.all_bar = None;
        let mode = effective_unlock_mode(self.agent.as_ref());
        self.force_pass = false;
        self.all_pass_hint = if mode == EffectiveUnlockMode::Password {
            "Unlock password"
        } else {
            "Passphrase"
        };
        let hint = tr(self.all_pass_hint);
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
        if self.purge_all_busy {
            return;
        }
        self.all_confirm_open = false;
        self.all_bar = None;
        self.force_pass = false;
        self.wipe_refused = false;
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
        if self.purge_all_busy || !self.phrase_matches(cx) {
            return;
        }
        let mode = effective_unlock_mode(self.agent.as_ref());
        let pass_shown = if self.wipe_refused {
            self.force_pass
        } else {
            mode != EffectiveUnlockMode::Hello || self.force_pass
        };
        let needs_secret = !self.wipe_only && pass_shown;
        let pass = if needs_secret {
            let v = self.all_pass_input.read(cx).value().to_string();
            (!v.is_empty() || !self.force_pass).then_some(v)
        } else {
            None
        };
        self.all_pass_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));

        let wipe_only = self.wipe_only;
        let agent = self.agent.clone();
        self.purge_all_busy = true;
        self.all_bar = None;
        cx.notify();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.purge_all(pass.as_deref(), wipe_only) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.purge_all_busy = false;
                match res {
                    Ok(res) => {
                        // PRIVACY: unsaved rule text can quote captures; it goes with everything else.
                        cx.defer(crate::views::gate_editor::drop_edits);
                        this.wipe_only = false;
                        this.all_confirm_open = false;
                        this.force_pass = false;
                        this.all_phrase_input
                            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
                        let mut msg = trf(
                            "Everything was deleted ({0} captures).",
                            &[&format_int_commas(res.purged as i64)],
                        );
                        if res.undeleted > 0 {
                            msg.push_str(&trf(
                                " {0} replay files could not be deleted yet; they will be removed the next time BetterRecall starts.",
                                &[&format_int_commas(res.undeleted as i64)],
                            ));
                        }
                        this.all_bar = Some((
                            if res.undeleted > 0 {
                                InfoBarSeverity::Warning
                            } else {
                                InfoBarSeverity::Success
                            },
                            msg,
                        ));
                        (this.on_status_changed)(window, cx);
                    }
                    Err(e) if wipe_only && wipe_needs_unlock(&e) => {
                        this.wipe_only = false;
                        this.wipe_refused = true;
                        let pw_set = this.agent.password_status().set;
                        this.force_pass = pw_set;
                        this.all_bar = Some((
                            InfoBarSeverity::Warning,
                            wipe_refused_text(pw_set).to_string(),
                        ));
                        if pw_set {
                            this.all_pass_hint = "Unlock password";
                            this.all_pass_input.update(cx, |i, cx| {
                                i.set_placeholder(tr("Unlock password"), window, cx);
                                i.focus(window, cx);
                            });
                        }
                    }
                    Err(e) => {
                        let fallback = !wipe_only && !pass_shown && this.agent.password_status().set && hello_could_not_unlock(&e);
                        this.all_bar = Some((InfoBarSeverity::Error, e.message));
                        if fallback {
                            this.force_pass = true;
                            this.all_pass_hint = "Unlock password";
                            this.all_pass_input.update(cx, |i, cx| {
                                i.set_placeholder(tr("Unlock password"), window, cx);
                                i.focus(window, cx);
                            });
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_live_export(
        &mut self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        app: Option<String>,
        jpeg: bool,
        cx: &mut Context<Self>,
    ) {
        if self.agent.status().locked {
            return;
        }
        let suggested_name = format!(
            "BetterRecall-export-{}.zip",
            from.with_timezone(&Local).format("%Y%m%d-%H%M")
        );
        let start_dir = crate::platform::save_dialog_dir(crate::platform::documents_dir());
        let Some(hold) = crate::platform::claim_file_dialog() else {
            return;
        };
        let picked = cx.prompt_for_new_path(&start_dir, Some(&suggested_name));
        cx.spawn(async move |weak, cx| {
            let picked = picked.await;
            drop(hold);
            let mut path = match picked {
                Ok(Ok(Some(p))) => p,
                _ => return,
            };
            if path.extension().is_none() {
                path.set_extension("zip");
            }
            let _ = weak.update(cx, |this, cx| {
                this.run_live_export(from, to, app, jpeg, path, cx);
            });
        })
        .detach();
    }

    fn run_live_export(
        &mut self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        app: Option<String>,
        jpeg: bool,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.agent.status().locked {
            return;
        }
        let source = br_core::CancelSource::new();
        let ct = source.token();
        self.export_seq += 1;
        let seq = self.export_seq;
        self.export_cancel = Some((seq, source));
        self.show_exporting();
        cx.notify();

        let agent = self.agent.clone();
        let path_str = path.display().to_string();
        let out = path_str.clone();
        let ct_bg = ct.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    agent.export_captures_to(from, to, app.as_deref(), jpeg, &out, &ct_bg)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.finish_live_export(seq, res, ct.is_cancelled(), path_str, cx);
            });
        })
        .detach();
    }

    fn finish_live_export(
        &mut self,
        seq: u64,
        res: Result<ExportResult, AgentError>,
        cancelled: bool,
        path: String,
        cx: &mut Context<Self>,
    ) {
        if self.export_cancel.as_ref().is_some_and(|(s, _)| *s == seq) {
            self.export_cancel = None;
        }
        self.result_action = None;
        if cancelled {
            self.set_export_bar(
                InfoBarSeverity::Informational,
                tr("Export cancelled. No file was kept.").to_string(),
            );
            cx.notify();
            return;
        }
        let r = match res {
            Ok(r) => r,
            Err(e) => {
                self.set_export_bar(
                    InfoBarSeverity::Error,
                    friendly_error_text(e.kind, Some(&e.message)),
                );
                cx.notify();
                return;
            }
        };
        if self.agent.status().locked {
            self.result_bar = None;
            cx.notify();
            return;
        }
        let msg = trf(
            "Exported {0} captures to {1}. This copy is not encrypted.",
            &[&format_int_commas(r.count as i64), &path],
        );
        if Path::new(&path).is_file() {
            self.result_action = Some((msg.clone(), DangerResultAction::ShowInFolder(PathBuf::from(&path))));
        }
        self.set_export_bar(InfoBarSeverity::Success, msg);
        cx.notify();
    }

    pub fn on_leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visit += 1;
        self.drop_sources(window, cx);
        self.open_picker = None;
        self.dialog = None;
        if self.all_confirm_open && !self.wipe_only {
            self.cancel_all_confirm(window, cx);
        }
        cx.notify();
    }

    pub fn panic_ask(&self) -> Option<i32> {
        self.panic_ask.map(|(_, minutes)| minutes)
    }

    pub fn end_panic_ask(&mut self) {
        self.panic_ask = None;
    }

    pub fn run_panic(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panic_busy {
            return;
        }
        self.panic_busy = true;
        cx.notify();
        let agent = self.agent.clone();
        let minutes = agent.settings().privacy.panic_purge_minutes;
        let asked = std::time::Instant::now();
        let ask = (self.panic_ask.take().is_none() && minutes > 0).then_some((asked, minutes));
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.panic_flush() }).await;
            let armed = ask.is_some() && res.is_ok();
            let _ = weak.update_in(cx, |this, window, cx| {
                this.panic_busy = false;
                match res {
                    Ok(()) => {
                        this.panic_ask = ask;
                        this.result_bar =
                            Some((InfoBarSeverity::Success, tr("Locked and memory cleared.").to_string()));
                        (this.on_status_changed)(window, cx);
                    }
                    Err(e) => {
                        this.result_bar = Some((InfoBarSeverity::Error, e.message));
                    }
                }
                cx.notify();
            });
            if armed {
                cx.background_executor().timer(std::time::Duration::from_secs(10).saturating_sub(asked.elapsed())).await;
                let _ = weak.update_in(cx, |this, window, cx| {
                    if this.panic_ask.is_some_and(|(at, _)| at == asked) {
                        this.panic_ask = None;
                        (this.on_status_changed)(window, cx);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn cancel_export(&mut self) {
        if let Some((_, source)) = &self.export_cancel {
            source.cancel();
        }
    }

    fn selection(&self, slot: PickerSlot) -> DateTimeSelection {
        match slot {
            PickerSlot::ExportFrom => self.export_range.from,
            PickerSlot::ExportTo => self.export_range.to,
            PickerSlot::RangeFrom => self.purge_range.from,
            PickerSlot::RangeTo => self.purge_range.to,
        }
    }

    fn selection_mut(&mut self, slot: PickerSlot) -> &mut DateTimeSelection {
        let (range, start) = match slot {
            PickerSlot::ExportFrom => (&mut self.export_range, true),
            PickerSlot::ExportTo => (&mut self.export_range, false),
            PickerSlot::RangeFrom => (&mut self.purge_range, true),
            PickerSlot::RangeTo => (&mut self.purge_range, false),
        };
        range.picked = true;
        if start { &mut range.from } else { &mut range.to }
    }

    fn toggle_date_picker(&mut self, slot: PickerSlot, cx: &mut Context<Self>) {
        if self.open_picker == Some((slot, PickerKind::Date)) {
            self.open_picker = None;
        } else {
            let d = self.selection(slot).date;
            self.cal_year = d.year();
            self.cal_month = d.month();
            self.open_picker = Some((slot, PickerKind::Date));
        }
        cx.notify();
    }

    fn toggle_time_picker(&mut self, slot: PickerSlot, cx: &mut Context<Self>) {
        if self.open_picker == Some((slot, PickerKind::Time)) {
            self.open_picker = None;
        } else {
            let sel = self.selection(slot);
            self.pending_time = (sel.hour, sel.minute);
            self.time_hour_scroll
                .scroll_to_item(time_picker_hour_index(sel.hour, crate::i18n::uses_12_hour_clock()));
            self.time_min_scroll.scroll_to_item((sel.minute % 60) as usize);
            self.open_picker = Some((slot, PickerKind::Time));
        }
        cx.notify();
    }

    fn picker_bounds_probe(&self, key: (PickerSlot, PickerKind)) -> impl IntoElement {
        let map = self.picker_bounds.clone();
        gpui::canvas(
            move |bounds, _, _| {
                map.borrow_mut().insert(key, bounds);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    fn render_date_field(
        &self,
        id: &'static str,
        header: &'static str,
        slot: PickerSlot,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sel = self.selection(slot);
        let is_open = self.open_picker == Some((slot, PickerKind::Date));
        v_flex()
            .gap(px(8.0))
            .child(body(tr(header)).text_color(t.text_primary))
            .child(
                div()
                    .relative()
                    .w(px(242.0))
                    .child(
                        FluentCalendarDatePicker::new(id, crate::i18n::short_date(sel.date))
                            .w(px(242.0))
                            .open(is_open)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_date_picker(slot, cx);
                            })),
                    )
                    .child(self.picker_bounds_probe((slot, PickerKind::Date))),
            )
            .into_any_element()
    }

    fn render_time_field(
        &self,
        id: &'static str,
        header: &'static str,
        slot: PickerSlot,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sel = self.selection(slot);
        let is_open = self.open_picker == Some((slot, PickerKind::Time));
        v_flex()
            .gap(px(8.0))
            .child(body(tr(header)).text_color(t.text_primary))
            .child(
                div()
                    .relative()
                    .w(px(242.0))
                    .child(
                        FluentTimePicker::new(id, sel.hour, sel.minute)
                            .open(is_open)
                            .aria_label(tr(header))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_time_picker(slot, cx);
                            })),
                    )
                    .child(self.picker_bounds_probe((slot, PickerKind::Time))),
            )
            .into_any_element()
    }

    fn render_picker_overlay(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<(AnyElement, AnyElement)> {
        if self.dialog.is_some() {
            return None;
        }
        let (slot, kind) = self.open_picker?;
        let popup = match kind {
            PickerKind::Date => {
                let today = self.agent.now().with_timezone(&Local).date_naive();
                let cy = self.cal_year;
                let cm = self.cal_month;
                let prev_ym = if cm <= 1 { (cy - 1, 12) } else { (cy, cm - 1) };
                let next_ym = if cm >= 12 { (cy + 1, 1) } else { (cy, cm + 1) };
                let weak = cx.entity().downgrade();
                render_calendar_popup(
                    "danger-cal-popup",
                    cy,
                    cm,
                    self.selection(slot).date,
                    today,
                    None,
                    t,
                    cx.listener(move |this, _, _, cx| {
                        this.cal_year = prev_ym.0;
                        this.cal_month = prev_ym.1;
                        cx.notify();
                    }),
                    cx.listener(move |this, _, _, cx| {
                        this.cal_year = next_ym.0;
                        this.cal_month = next_ym.1;
                        cx.notify();
                    }),
                    move |picked, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.selection_mut(slot).date = picked;
                            this.open_picker = None;
                            cx.notify();
                        });
                    },
                )
            }
            PickerKind::App => {
                let apps = self.export_apps();
                let at = self.export_app.as_ref().and_then(|a| apps.iter().position(|x| x == a)).map_or(0, |i| i + 1);
                let items: Vec<gpui::SharedString> = std::iter::once(gpui::SharedString::from(tr("All apps")))
                    .chain(apps.iter().map(|a| app_names::label(a).to_string().into()))
                    .collect();
                let weak = cx.entity().downgrade();
                render_dropdown_popup("danger-export-app-list", &items, at, self.export_app_hi, 180.0, t, move |i, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.pick_export_app(i);
                        cx.notify();
                    });
                })
            }
            PickerKind::Time => {
                let (ph, pm) = self.pending_time;
                let weak_change = cx.entity().downgrade();
                let weak_accept = cx.entity().downgrade();
                let weak_dismiss = cx.entity().downgrade();
                render_time_picker_popup(
                    "danger-time-popup",
                    ph,
                    pm,
                    &self.time_hour_scroll,
                    &self.time_min_scroll,
                    t,
                    move |h, m, _, cx| {
                        let _ = weak_change.update(cx, |this, cx| {
                            this.pending_time = (h, m);
                            cx.notify();
                        });
                    },
                    move |_, cx| {
                        let _ = weak_accept.update(cx, |this, cx| {
                            let (h, m) = this.pending_time;
                            let sel = this.selection_mut(slot);
                            sel.hour = h;
                            sel.minute = m;
                            this.open_picker = None;
                            cx.notify();
                        });
                    },
                    move |_, cx| {
                        let _ = weak_dismiss.update(cx, |this, cx| {
                            this.open_picker = None;
                            cx.notify();
                        });
                    },
                )
            }
        };

        let vp = window.viewport_size();
        let backdrop = deferred(
            anchored()
                .position(point(px(0.0), px(0.0)))
                .child(
                    div()
                        .id("danger-picker-backdrop")
                        .w(vp.width)
                        .h(vp.height)
                        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.open_picker = None;
                                cx.notify();
                            }),
                        ),
                ),
        )
        .priority(10)
        .into_any_element();

        let flyout = match self.picker_bounds.borrow().get(&(slot, kind)).copied() {
            Some(b) => deferred(
                anchored()
                    .position(point(b.left(), b.bottom() + px(4.0)))
                    .snap_to_window()
                    .child(popup),
            )
            .priority(11)
            .into_any_element(),
            None => deferred(
                anchored()
                    .position(point(px(0.0), px(0.0)))
                    .child(
                        div()
                            .w(vp.width)
                            .h(vp.height)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(popup),
                    ),
            )
            .priority(11)
            .into_any_element(),
        };

        Some((backdrop, flyout))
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
                self.open_dialog(DangerDialog::PurgeConfirm { what, rows, scope, round: round + 1 });
                cx.notify();
            }
            FreshPurge::More(_) => {
                self.result_bar = Some((
                    InfoBarSeverity::Warning,
                    tr("More captures keep arriving. Pause capture and try again.").to_string(),
                ));
                cx.notify();
            }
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
                    trf("Deleted {0} captures.", &[&format_int_commas(n as i64)]),
                ));
                (self.on_status_changed)(window, cx);
                self.load_sources(cx);
            }
            Err(e) => {
                self.result_bar = Some((InfoBarSeverity::Error, e.message));
            }
        }
        cx.notify();
    }

    fn export_apps(&self) -> Vec<String> {
        self.sources.iter().filter(|s| !s.is_site).map(|s| s.name.clone()).collect()
    }

    fn export_app_nav(&mut self, nav: DropdownNav, cx: &mut Context<Self>) {
        match nav {
            DropdownNav::Open(at) => {
                self.open_picker = Some((PickerSlot::ExportFrom, PickerKind::App));
                self.export_app_hi = at;
            }
            DropdownNav::Move(i) => self.export_app_hi = Some(i),
            DropdownNav::Pick(i) => self.pick_export_app(i),
            DropdownNav::Close => self.open_picker = None,
            DropdownNav::Ignore => return,
        }
        cx.notify();
    }

    fn pick_export_app(&mut self, i: usize) {
        self.export_app = i.checked_sub(1).and_then(|i| self.export_apps().get(i).cloned());
        self.open_picker = None;
        self.export_app_hi = None;
    }

    fn render_export_app(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let key = (PickerSlot::ExportFrom, PickerKind::App);
        let apps = self.export_apps();
        let at = self.export_app.as_ref().and_then(|a| apps.iter().position(|x| x == a)).map_or(0, |i| i + 1);
        let open = self.open_picker == Some(key);
        let label = self.export_app.as_deref().map_or_else(|| tr("All apps").to_string(), |a| app_names::label(a).to_string());
        v_flex()
            .gap(px(8.0))
            .child(body(tr("App")).text_color(t.text_primary))
            .child(
                div()
                    .relative()
                    .child(
                        FluentDropdownButton::new("danger-export-app", label)
                            .min_w(px(180.0))
                            .max_w(px(240.0))
                            .open(open)
                            .keyboard(
                                apps.len() + 1,
                                Some(at),
                                self.export_app_hi.filter(|_| open),
                                cx.listener(|this, nav: &DropdownNav, _, cx| this.export_app_nav(*nav, cx)),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_picker = (this.open_picker != Some(key)).then_some(key);
                                this.export_app_hi = None;
                                cx.notify();
                            })),
                    )
                    .child(self.picker_bounds_probe(key)),
            )
            .into_any_element()
    }

    fn render_recent(&self, stacked: bool, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let text = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.0))
            .child(body_strong(tr("Delete recent captures")).text_color(t.text_primary))
            .child(
                body(tr("You see how many captures first. Saved replays are kept.")).text_color(t.text_secondary),
            );
        let buttons = h_flex()
            .flex_wrap()
            .gap(px(8.0))
            .child(FluentButton::new("danger-last-15").label(tr("Last 15 minutes\u{2026}")).on_click(cx.listener(
                |this, _, _, cx| this.start_purge_recent(this.agent.now() - chrono::Duration::minutes(15), cx),
            )))
            .child(FluentButton::new("danger-last-60").label(tr("Last hour\u{2026}")).on_click(cx.listener(
                |this, _, _, cx| this.start_purge_recent(this.agent.now() - chrono::Duration::hours(1), cx),
            )))
            .child(FluentButton::new("danger-today").label(tr("Today\u{2026}")).on_click(cx.listener(
                |this, _, _, cx| {
                    let now = this.agent.now().with_timezone(&Local).naive_local();
                    this.start_purge_recent(RangePick::today(now).from.start_utc(), cx);
                },
            )));
        let card = fluent_card(t).px(px(16.0)).py(px(12.0));
        if stacked {
            card.child(v_flex().w_full().gap(px(8.0)).child(text.flex_none()).child(buttons)).into_any_element()
        } else {
            card.child(h_flex().w_full().gap(px(16.0)).items_center().child(text).child(buttons.flex_shrink_0()))
                .into_any_element()
        }
    }

    fn render_sources(&self, stacked: bool, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let typed = self.source_filter.read(cx).value().trim().to_string();
        let wanted = typed.to_lowercase();
        let found: Vec<&Source> = self
            .sources
            .iter()
            .filter(|s| s.name.to_lowercase().contains(&wanted) || s.shown().to_lowercase().contains(&wanted))
            .collect();
        let total = found.len();
        let shown = if self.sources_all { total } else { total.min(SOURCES_SHORT) };
        let mut rows: Vec<AnyElement> = Vec::with_capacity(shown + 1);
        for (i, source) in found.into_iter().take(shown).enumerate() {
            rows.push(self.render_source_row(i, source.clone(), true, t, cx));
        }
        if total == 0 && !typed.is_empty() {
            let program = app_names::program_named(&typed);
            let is_site = program.is_none() && typed.contains('.') && !wanted.ends_with(".exe");
            let name = program.map_or(typed, str::to_string);
            rows.push(self.render_source_row(0, Source { name, is_site, count: 0 }, false, t, cx));
        }
        let heading = body_strong(tr("Delete an app or website")).text_color(t.text_primary);
        let filter = render_fluent_text_box("danger-source-filter", &self.source_filter, false, false, Some(260.0), window, cx)
            .w(px(260.0));
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .child(if stacked {
                        v_flex().w_full().gap(px(8.0)).pb(px(8.0)).child(heading).child(filter).into_any_element()
                    } else {
                        h_flex()
                            .w_full()
                            .pb(px(8.0))
                            .items_center()
                            .justify_between()
                            .child(heading)
                            .child(filter)
                            .into_any_element()
                    })
                    .children(rows)
                    .when(total > SOURCES_SHORT, |d| {
                        let label = if self.sources_all {
                            tr("Show fewer").to_string()
                        } else {
                            trf("Show all ({0})", &[&total])
                        };
                        d.child(h_flex().pt(px(6.0)).child(
                            FluentHyperlinkButton::new("danger-sources-all", label).padding(px(0.0), px(4.0), px(0.0), px(4.0)).on_click(cx.listener(|this, _, _, cx| {
                                this.sources_all = !this.sources_all;
                                cx.notify();
                            })),
                        ))
                    }),
            )
            .into_any_element()
    }

    fn render_source_row(&self, idx: usize, source: Source, counted: bool, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let shown = source.shown().to_string();
        let button = FluentButton::new(("danger-source", idx))
            .accessible_name(trf("Delete captures of {0}", &[&shown]))
            .label(tr("Delete\u{2026}"))
            .on_click({
                let source = source.clone();
                cx.listener(move |this, _, _, cx| {
                    let what = trf("Delete everything captured from {0}?", &[&source.shown()]);
                    let scope = if source.is_site {
                        PurgeScope::Site(source.name.clone())
                    } else {
                        PurgeScope::App(source.name.clone())
                    };
                    this.start_purge(scope, what, cx);
                })
            });
        h_flex()
            .w_full()
            .min_w_0()
            .min_h(px(44.0))
            .py(px(5.0))
            .gap(px(12.0))
            .items_center()
            .border_t_1()
            .border_color(t.divider_stroke_default)
            .child(glyph_icon(if source.is_site { GLOBE } else { APPS }, 16.0).flex_shrink_0().text_color(t.text_secondary))
            .child(
                body(shown).text_color(t.text_primary).flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis(),
            )
            .when(counted, |d| {
                d.child(
                    caption(trn(source.count as i64, "1 capture", "{0} captures"))
                        .flex_shrink_0()
                        .text_color(t.text_secondary),
                )
            })
            .child(button)
            .into_any_element()
    }
}

impl Render for DangerZoneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = crate::i18n::current();
        if self.last_lang != lang {
            self.last_lang = lang;
            let hint = tr(self.all_pass_hint);
            self.all_pass_input
                .update(cx, |i, cx| i.set_placeholder(hint, window, cx));
        }
        let t = FluentTheme::of(cx);
        if self.export_cancel.is_some() && self.agent.status().locked {
            self.cancel_export();
        }
        let wipe = self.wipe_only && self.agent.status().locked;
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let stack_pickers = viewport_w < 880.0;

        let unlock_mode = effective_unlock_mode(self.agent.as_ref());
        let show_pass_field = !wipe
            && if self.wipe_refused {
                self.force_pass
            } else {
                unlock_mode != EffectiveUnlockMode::Hello || self.force_pass
            };
        let pass_header = if unlock_mode == EffectiveUnlockMode::Password || self.force_pass {
            tr("Unlock password")
        } else {
            tr("Passphrase")
        };
        let phrase_ok = self.phrase_matches(cx);
        let pass_ok = !show_pass_field || !self.all_pass_input.read(cx).value().is_empty();
        let can_purge_all = phrase_ok && pass_ok && !self.purge_all_busy;
        let purge_all_busy = self.purge_all_busy;
        let all_bar = self.all_bar.clone().map(|(severity, msg)| {
            FluentInfoBar::new("danger-all-bar", severity, "", msg)
                .closable(true)
                .on_close(cx.listener(|this, _, _, cx| {
                    this.all_bar = None;
                    cx.notify();
                }))
        });
        let (open_bar, closed_bar) =
            if self.all_confirm_open { (all_bar, None) } else { (None, all_bar) };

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
                let msg = trf(
                    "{0} captures ({1} images) will be written to a zip file that is not encrypted. Anyone who can open that folder can see them. Delete the copy when you are done.",
                    &[&format_int_commas(count as i64), &format_int_commas(images as i64)],
                );
                render_content_dialog_focused(
                    "danger-export-warn",
                    tr("The export is not encrypted"),
                    body(msg).text_color(t.text_primary).into_any_element(),
                    tr("Choose file"),
                    tr("Cancel"),
                    false,
                    false,
                    &t,
                    cx.listener(move |this, _, _, cx| {
                        this.dialog = None;
                        if this.agent.is_live() {
                            cx.notify();
                            this.start_live_export(from, to, app.clone(), jpeg, cx);
                            return;
                        }
                        let path = format!(
                            r"C:\Users\you\Documents\BetterRecall-export-{}.zip",
                            from.format("%Y%m%d-%H%M")
                        );
                        let agent = this.agent.clone();
                        let app = app.clone();
                        cx.spawn(async move |weak, cx| {
                            let res = cx
                                .background_spawn(async move {
                                    agent.export_preview(from, to, app.as_deref(), jpeg)
                                })
                                .await;
                            let _ = weak.update(cx, |this, cx| {
                                match res {
                                    Ok(r) => {
                                        this.result_bar = Some((
                                            InfoBarSeverity::Success,
                                            trf(
                                                "Exported {0} captures to {1}. This copy is not encrypted.",
                                                &[&format_int_commas(r.count as i64), &path],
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
                    &self.dialog_buttons,
                )
            }
            DangerDialog::PurgeConfirm { what, rows, scope, round } => {
                let msg = trf(
                    "{0}\n\n{1} captures will be deleted. This cannot be undone.",
                    &[&what, &format_int_commas(rows as i64)],
                );
                render_content_dialog_focused(
                    "danger-purge-confirm",
                    tr("Delete captures?"),
                    body(msg).text_color(t.text_primary).into_any_element(),
                    tr("Delete"),
                    tr("Cancel"),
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
                    &self.dialog_buttons,
                )
            }
        });

        if self.dialog.is_some() && !self.dialog_focus.contains_focused(window, cx) {
            window.focus(&self.dialog_buttons.1, cx);
        }
        let tab = cx.entity().downgrade();
        let picker_overlay = self.render_picker_overlay(&t, window, cx);

        let root = div()
            .id("danger-root")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                if ev.keystroke.key == "escape" {
                    if this.dialog.is_some() {
                        this.dialog = None;
                        cx.notify();
                        cx.stop_propagation();
                    } else if this.open_picker.is_some() {
                        this.open_picker = None;
                        cx.notify();
                        cx.stop_propagation();
                    }
                }
            }));
        crate::fluent::controls::trap_tab(root, cx, move |_, window, cx| {
            let open = tab
                .update(cx, |this, cx| {
                    if this.dialog.is_none() {
                        return false;
                    }
                    let (primary, close) = this.dialog_buttons.clone();
                    let next = if primary.is_focused(window) { close } else { primary };
                    window.focus(&next, cx);
                    true
                })
                .unwrap_or(false);
            if !open {
                cx.propagate();
            }
        })
            .child(
                v_flex()
                    .id("danger-scroll")
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .scroll_y().page_line()
                    .overflow_x_hidden()
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .pt(px(8.0))
                            .px(px(24.0))
                            .pb(px(24.0))
                            .gap(px(12.0))
                            .child(
                                crate::wiki::titled(title(tr("Delete and export"))
                                    .text_color(t.text_primary)
                                    .min_h(px(38.0))
                                    .mb(px(12.0)), "danger", cx),
                            )
                            .when(self.export_cancel.is_some() && !self.shows_export_bar(), |col| {
                                col.child(
                                    FluentInfoBar::new(
                                        "danger-export-bar",
                                        InfoBarSeverity::Informational,
                                        "",
                                        tr("Exporting\u{2026} You can keep using the app."),
                                    )
                                    .closable(false)
                                    .action(
                                        tr("Cancel"),
                                        cx.listener(|this, _, _, cx| {
                                            this.cancel_export();
                                            cx.notify();
                                        }),
                                    ),
                                )
                            })
                            .when_some(self.result_bar.clone(), |col, (sev, msg)| {
                                let action = self
                                    .result_action
                                    .as_ref()
                                    .filter(|(for_msg, _)| *for_msg == msg)
                                    .map(|(_, a)| a.clone());
                                let mut bar = FluentInfoBar::new("danger-result-bar", sev, "", msg)
                                    .closable(true)
                                    .on_close(cx.listener(|this, _, _, cx| {
                                        this.result_bar = None;
                                        this.result_action = None;
                                        cx.notify();
                                    }));
                                match action {
                                    Some(DangerResultAction::CancelExport) => {
                                        bar = bar.action(
                                            tr("Cancel"),
                                            cx.listener(|this, _, _, cx| {
                                                this.cancel_export();
                                                cx.notify();
                                            }),
                                        );
                                    }
                                    Some(DangerResultAction::ShowInFolder(path)) => {
                                        bar = bar.action(
                                            tr("Show in folder"),
                                            cx.listener(move |this, _, _, cx| {
                                                if !this.agent.status().locked {
                                                    cx.reveal_path(&path);
                                                }
                                            }),
                                        );
                                    }
                                    None => {}
                                }
                                col.child(bar)
                            })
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
                                                        body_strong(tr("Panic"))
                                                            .text_color(t.text_primary),
                                                    )
                                                    .child(
                                                        body(crate::views::edition::panic_text(&self.agent.settings()))
                                                            .text_color(t.text_secondary),
                                                    ),
                                            )
                                            .child(
                                                FluentButton::new("danger-panic-btn")
                                                    .label(tr("Panic now"))
                                                    .disabled(self.panic_busy)
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.run_panic(window, cx);
                                                    })),
                                            ),
                                    ),
                                )
                            })
                            .when(!wipe, |col| col.child(self.render_recent(stack_pickers, &t, cx)))
                            .when(!wipe, |col| {
                                let rng_from = picker_row(
                                    self.render_date_field(
                                        "rng-from-date",
                                        "From",
                                        PickerSlot::RangeFrom,
                                        &t,
                                        cx,
                                    ),
                                    self.render_time_field(
                                        "rng-from-time",
                                        "From time",
                                        PickerSlot::RangeFrom,
                                        &t,
                                        cx,
                                    ),
                                );
                                let rng_to = picker_row(
                                    self.render_date_field(
                                        "rng-to-date",
                                        "To",
                                        PickerSlot::RangeTo,
                                        &t,
                                        cx,
                                    ),
                                    self.render_time_field(
                                        "rng-to-time",
                                        "To time",
                                        PickerSlot::RangeTo,
                                        &t,
                                        cx,
                                    ),
                                );

                                col.child(
                                    fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                                        v_flex()
                                            .w_full()
                                            .gap(px(8.0))
                                            .child(
                                                body_strong(tr("Delete a time range"))
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                body(tr("Deletes captures, transcripts and keyframes between two times. You see how many first. Saved replays are kept."))
                                                    .text_color(t.text_secondary),
                                            )
                                            .child(rng_from)
                                            .child(rng_to)
                                            .child(
                                                h_flex().child(
                                                    FluentButton::new("danger-range-btn")
                                                        .label(tr("Delete range\u{2026}"))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.start_purge_range(cx);
                                                        })),
                                                ),
                                            ),
                                    ),
                                )
                            })
                            .when(!wipe, |col| col.child(self.render_sources(stack_pickers, &t, window, cx)))
                            .when(!wipe, |col| {
                                let exp_from = picker_row(
                                    self.render_date_field(
                                        "exp-from-date",
                                        "From",
                                        PickerSlot::ExportFrom,
                                        &t,
                                        cx,
                                    ),
                                    self.render_time_field(
                                        "exp-from-time",
                                        "From time",
                                        PickerSlot::ExportFrom,
                                        &t,
                                        cx,
                                    ),
                                );
                                let exp_to = picker_row(
                                    self.render_date_field(
                                        "exp-to-date",
                                        "To",
                                        PickerSlot::ExportTo,
                                        &t,
                                        cx,
                                    ),
                                    self.render_time_field(
                                        "exp-to-time",
                                        "To time",
                                        PickerSlot::ExportTo,
                                        &t,
                                        cx,
                                    ),
                                );

                                col.child(
                                    fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                                        v_flex()
                                            .w_full()
                                            .gap(px(8.0))
                                            .child(
                                                body_strong(tr("Export captures"))
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                body(tr("Writes the captures of a time range, optionally of one app, to a zip file: the images plus captures.json with time, app, title and text."))
                                                    .text_color(t.text_secondary),
                                            )
                                            .child(exp_from)
                                            .child(exp_to)
                                            .child(self.render_export_app(&t, cx))
                                            .child({
                                                let weak = cx.entity().downgrade();
                                                FluentCheckBox::new(
                                                    "danger-export-jpeg",
                                                    self.export_jpeg,
                                                )
                                                .label(tr("Convert images to JPEG"))
                                                .on_toggle(move |next, _, cx| {
                                                    let _ = weak.update(cx, |this, cx| {
                                                        this.export_jpeg = next;
                                                        cx.notify();
                                                    });
                                                })
                                            })
                                            .child(
                                                h_flex()
                                                    .gap(px(8.0))
                                                    .items_center()
                                                    .child(
                                                        FluentButton::new("danger-export-btn")
                                                            .label(tr("Export\u{2026}"))
                                                            .disabled(self.export_cancel.is_some())
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                this.start_export(cx);
                                                            })),
                                                    )
                                                    .when(self.export_cancel.is_some(), |d| {
                                                        d.child(
                                                            FluentProgressRing::new("danger-export-busy")
                                                                .size(20.0),
                                                        )
                                                    }),
                                            ),
                                    ),
                                )
                            })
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
                                                body_strong(tr("Delete everything"))
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                body(tr("Destroys the encryption key and deletes every capture, keyframe, transcript and saved replay, all AI chats, all Recall Gate rules with their saved variables, the search history and the audit log. Nothing can be recovered. Settings, downloaded models, the unlock password and saved keys for AI and integrations stay."))
                                                    .text_color(t.text_secondary),
                                            )
                                            .children(closed_bar)
                                            .when(!self.all_confirm_open, |c| {
                                                c.child(
                                                    h_flex().child(
                                                        FluentButton::new("danger-all-start")
                                                            .danger()
                                                            .label(tr("Delete everything\u{2026}"))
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
                                                            body(trf(
                                                                "To confirm, type: {0}",
                                                                &[&CONFIRM_PHRASE],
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
                                                        .children(open_bar)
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
                                                                    .label(if purge_all_busy {
                                                                        tr("Deleting\u{2026}")
                                                                    } else {
                                                                        tr("Unlock and delete everything")
                                                                    })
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
                                                                    .disabled(purge_all_busy)
                                                                    .label(tr("Cancel"))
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
            .when_some(picker_overlay, |d, (backdrop, flyout)| {
                d.child(backdrop).child(flyout)
            })
            .when_some(dialog_overlay, |d, el| {
                d.child(
                    div()
                        .id("danger-dialog-focus")
                        .absolute()
                        .inset_0()
                        .track_focus(&self.dialog_focus)
                        .child(el),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_list_shows_known_app_names_sweep26_h9() {
        let _why = br_testwhy::why!("sweep 26 H9: the delete list showed program names such as 'code' while the rest of the app says Visual Studio Code; it shows the known name, a website keeps its own");
        let source = |name: &str, is_site: bool| Source { name: name.to_string(), is_site, count: 1 };
        assert_eq!("Visual Studio Code", source("code", false).shown());
        assert_eq!("code", source("code", true).shown());
    }

    #[test]
    fn untouched_ranges_follow_the_day_d16() {
        let _why = br_testwhy::why!("D16: the Danger zone kept the day the app was started, so an export or delete the next day covered yesterday; ranges the user did not pick are set again on every visit");
        let day = |d: u32, h: u32| NaiveDate::from_ymd_opt(2026, 12, d).unwrap().and_hms_opt(h, 5, 0).unwrap();
        let mut r = RangePick::today(day(21, 9));
        r.refresh(day(22, 7));
        assert_eq!(day(22, 7), r.to.naive());
        assert_eq!((22, 0, 0), (r.from.date.day(), r.from.hour, r.from.minute));
        r.picked = true;
        r.refresh(day(23, 8));
        assert_eq!(day(22, 7), r.to.naive());
    }

    #[test]
    fn refused_wipe_is_recognised_and_never_asks_for_a_passphrase() {
        let _why = br_testwhy::why!("214cdbb: refused Delete everything previously prompted for an impossible passphrase wipe; must recognise UNLOCK_REQUIRED without asking for passphrase (agents.md 5)");
        let e = AgentError::from_wire(
            crate::mock::AgentErrorKind::Server,
            Some(AgentErrors::UNLOCK_REQUIRED),
        );
        assert!(wipe_needs_unlock(&e));
        for pw in [false, true] {
            assert!(!wipe_refused_text(pw).contains("Unlock again"));
            assert!(!wipe_refused_text(pw).contains("Enter your passphrase"));
        }
    }
}
