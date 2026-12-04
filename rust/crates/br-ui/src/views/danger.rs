// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `DangerZonePage.xaml(.cs)` port + sweep finding S8-6:
//! - Panic flush, Export captures, Delete a time range, Delete one app, Delete everything.
//! - S8-6: Purge All asks for the unlock password whenever Hello is unavailable and a password
//!   is set (never falling back to a Hello prompt that cannot succeed).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Timelike, Utc};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Pixels,
    Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window, anchored, deferred,
    div, point, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentCalendarDatePicker, FluentCheckBox, FluentInfoBar, FluentProgressRing,
    FluentTimePicker, InfoBarSeverity, fluent_card, render_calendar_popup,
    render_content_dialog_focused, render_fluent_text_box, render_time_picker_popup,
    time_picker_hour_index,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, title};
use crate::i18n::{tr, trf};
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

/// Button on the result bar (WinUI `ResultBar.ActionButton`), shown only while the bar still
/// carries the message it was made for.
#[derive(Debug, Clone)]
enum DangerResultAction {
    /// "Cancel" while a live export runs.
    CancelExport,
    /// "Show in folder" after a live export.
    ShowInFolder(PathBuf),
}

/// S8-6: did Hello fail in a way the unlock password can fix? `PipeAgent` errors carry the
/// friendly text, so both the wire string and its `friendly_server_error` text match.
fn hello_could_not_unlock(e: &AgentError) -> bool {
    [AgentErrors::UNLOCK_REQUIRED, AgentErrors::HELLO_MISSING]
        .iter()
        .any(|raw| e.message == *raw || e.message == friendly_server_error(Some(raw)))
}

/// The agent answered a wipe-without-unlocking with "unlock first": the key is not locked by a
/// passphrase (V30, hand-edited `keyProtection`).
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
}

/// Window bounds of each picker trigger at the last paint (its flyout opens under it).
type PickerBounds = Rc<RefCell<HashMap<(PickerSlot, PickerKind), Bounds<Pixels>>>>;

pub struct DangerZoneView {
    agent: Arc<dyn AgentApi>,
    on_status_changed: DangerStatusCb,
    on_wipe_cancelled: Option<DangerStatusCb>,
    wipe_only: bool,
    /// B5: "Panic flush now" is running off the GPUI thread (the button stays disabled).
    panic_busy: bool,
    result_bar: Option<(InfoBarSeverity, String)>,
    /// (message it belongs to, action): dropped as soon as `result_bar` shows anything else.
    result_action: Option<(String, DangerResultAction)>,
    /// Live export in flight: sequence number and Cancel source (WinUI `_exportCts`).
    export_cancel: Option<(u64, br_core::CancelSource)>,
    export_seq: u64,
    /// S8-6 `ShowPass()`: Hello could not unlock, so the password box is shown.
    force_pass: bool,
    /// Sweep 12 V30: the agent refused "wipe without unlocking" (the key is not locked by a
    /// passphrase). The confirmation then asks for the unlock password when one is set, or uses
    /// Windows Hello; never for a passphrase that does not exist.
    wipe_refused: bool,

    export_from: DateTimeSelection,
    export_to: DateTimeSelection,
    export_app_input: Entity<InputState>,
    export_jpeg: bool,

    range_from: DateTimeSelection,
    range_to: DateTimeSelection,
    purge_app_input: Entity<InputState>,

    /// Currently open date/time flyout (at most one across the page).
    open_picker: Option<(PickerSlot, PickerKind)>,
    cal_year: i32,
    cal_month: u32,
    pending_time: (u32, u32),
    time_hour_scroll: gpui::ScrollHandle,
    time_min_scroll: gpui::ScrollHandle,
    picker_bounds: PickerBounds,

    all_confirm_open: bool,
    all_phrase_input: Entity<InputState>,
    all_pass_input: Entity<InputState>,
    /// English text of `all_pass_input`'s placeholder ("Passphrase" or "Unlock password").
    all_pass_hint: &'static str,
    /// Language the placeholder was set in; it is set again when it changes.
    last_lang: &'static str,

    dialog: Option<DangerDialog>,
    focus_handle: FocusHandle,
    /// The open dialog's container: Tab stays inside it (sweep 13 Part E).
    dialog_focus: FocusHandle,
    /// The open dialog's primary and close buttons (Tab cycles between them).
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

        let focus_handle = cx.focus_handle().tab_stop(true);
        Self {
            agent,
            on_status_changed,
            on_wipe_cancelled,
            panic_busy: false,
            wipe_only: false,
            result_bar: None,
            result_action: None,
            export_cancel: None,
            export_seq: 0,
            force_pass: false,
            wipe_refused: false,
            export_from: start,
            export_to: end,
            export_app_input,
            export_jpeg: false,
            range_from: start,
            range_to: end,
            purge_app_input,
            open_picker: None,
            cal_year: today.year(),
            cal_month: today.month(),
            pending_time: (0, 0),
            time_hour_scroll: gpui::ScrollHandle::new(),
            time_min_scroll: gpui::ScrollHandle::new(),
            picker_bounds: Rc::new(RefCell::new(HashMap::new())),
            all_confirm_open: false,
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
            _subscriptions: vec![sub1, sub2],
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn reload(&mut self, wipe_only: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.result_bar = None;
        self.open_picker = None;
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
        let from = self.export_from.to_utc();
        let to = self.export_to.to_utc();
        if from >= to {
            self.result_bar = Some((
                InfoBarSeverity::Error,
                tr("The start must be before the end.").to_string(),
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
        let from = self.range_from.to_utc();
        let to = self.range_to.to_utc();
        if from >= to {
            self.result_bar = Some((
                InfoBarSeverity::Error,
                tr("The start must be before the end.").to_string(),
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
                        let what = trf(
                            "Delete everything captured from {0} to {1}?",
                            &[&format_date_time_g(from), &format_date_time_g(to)],
                        );
                        this.open_dialog(DangerDialog::PurgeConfirm {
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
                        let what = trf("Delete everything captured from {0}?", &[&app]);
                        this.open_dialog(DangerDialog::PurgeConfirm {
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
        self.open_picker = None;
        self.all_confirm_open = true;
        let mode = effective_unlock_mode(self.agent.as_ref());
        // S8-6 `ShowPassWithoutHelloAsync`: no Windows Hello on this PC, ask for the password.
        self.force_pass = self.agent.is_live()
            && mode == EffectiveUnlockMode::Hello
            && !self.agent.password_status().hello_available;
        self.all_pass_hint = if mode == EffectiveUnlockMode::Password || self.force_pass {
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
        self.all_confirm_open = false;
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
        if !self.phrase_matches(cx) {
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
            // WinUI sends no secret for an empty box (Hello path).
            (!v.is_empty() || !self.force_pass).then_some(v)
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
                    Err(e) if wipe_only && wipe_needs_unlock(&e) => {
                        // V30: no passphrase-locked key to wipe without unlocking. Confirm the
                        // normal way instead: unlock password when set, Windows Hello otherwise.
                        this.wipe_only = false;
                        this.wipe_refused = true;
                        let pw_set = this.agent.password_status().set;
                        this.force_pass = pw_set;
                        this.result_bar = Some((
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
                        let fallback = !wipe_only && !pass_shown && hello_could_not_unlock(&e);
                        this.result_bar = Some((InfoBarSeverity::Error, e.message));
                        if fallback {
                            // S8-6: Hello could not unlock; keep the confirmation open and ask for
                            // the password (WinUI `ShowPass()`).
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

    /// WinUI `Export_Click` after the warning: save picker (.zip, Documents); cancel = nothing.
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
        let start_dir = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|p| p.join("Documents"))
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let picked = cx.prompt_for_new_path(&start_dir, Some(&suggested_name));
        cx.spawn(async move |weak, cx| {
            let mut path = match picked.await {
                Ok(Ok(Some(p))) => p,
                // Cancelled, or the dialog failed: nothing is written (WinUI `picked is null`).
                _ => return,
            };
            // FileSavePicker's single ".zip" choice always adds the extension.
            if path.extension().is_none() {
                path.set_extension("zip");
            }
            let _ = weak.update(cx, |this, cx| {
                this.run_live_export(from, to, app, jpeg, path, cx);
            });
        })
        .detach();
    }

    /// Export on its own connection with Cancel in the result bar (`Danger_Exporting`).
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
        let msg = tr("Exporting\u{2026} You can keep using the app.").to_string();
        self.result_action = Some((msg.clone(), DangerResultAction::CancelExport));
        self.result_bar = Some((InfoBarSeverity::Informational, msg));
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
            self.result_bar = Some((
                InfoBarSeverity::Informational,
                tr("Export cancelled. No file was kept.").to_string(),
            ));
            cx.notify();
            return;
        }
        let r = match res {
            Ok(r) => r,
            Err(e) => {
                self.result_bar = Some((
                    InfoBarSeverity::Error,
                    friendly_error_text(e.kind, Some(&e.message)),
                ));
                cx.notify();
                return;
            }
        };
        if self.agent.status().locked {
            // Locked meanwhile: the "Exporting" bar is stale and nothing is offered.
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
        self.result_bar = Some((InfoBarSeverity::Success, msg));
        cx.notify();
    }

    /// Page left or window hidden: a running export stops (WinUI Unloaded cancels it).
    pub fn on_leave(&mut self, cx: &mut Context<Self>) {
        self.open_picker = None;
        self.cancel_export();
        cx.notify();
    }

    /// B5: the agent purges the last N minutes before it answers, so the call runs off the GPUI thread.
    fn run_panic_flush(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panic_busy {
            return;
        }
        self.panic_busy = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.panic_flush() }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.panic_busy = false;
                match res {
                    Ok(()) => {
                        this.result_bar =
                            Some((InfoBarSeverity::Success, tr("Panic flush done.").to_string()));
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

    fn cancel_export(&mut self) {
        if let Some((_, source)) = &self.export_cancel {
            source.cancel();
        }
    }

    fn selection(&self, slot: PickerSlot) -> DateTimeSelection {
        match slot {
            PickerSlot::ExportFrom => self.export_from,
            PickerSlot::ExportTo => self.export_to,
            PickerSlot::RangeFrom => self.range_from,
            PickerSlot::RangeTo => self.range_to,
        }
    }

    fn selection_mut(&mut self, slot: PickerSlot) -> &mut DateTimeSelection {
        match slot {
            PickerSlot::ExportFrom => &mut self.export_from,
            PickerSlot::ExportTo => &mut self.export_to,
            PickerSlot::RangeFrom => &mut self.range_from,
            PickerSlot::RangeTo => &mut self.range_to,
        }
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
                    trf("Deleted {0} captures.", &[&format_int_commas(n as i64)]),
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
        let lang = crate::i18n::current();
        if self.last_lang != lang {
            self.last_lang = lang;
            let hint = tr(self.all_pass_hint);
            self.all_pass_input
                .update(cx, |i, cx| i.set_placeholder(hint, window, cx));
        }
        let t = FluentTheme::of(cx);
        // WinUI `OnLockedChanged`: locking stops a running export.
        if self.export_cancel.is_some() && self.agent.status().locked {
            self.cancel_export();
        }
        let wipe = self.wipe_only && self.agent.status().locked;
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let stack_pickers = viewport_w < 880.0;

        // S8-6: Resolve effective unlock mode — if Hello is unavailable and a password is set,
        // Password mode is active so Purge All prompts for the password instead of broken Hello.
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
                                    agent.export_captures(from, to, app.as_deref(), jpeg, false)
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
                    &self.dialog_buttons,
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

        // Sweep 13 Part D: Escape did not close these dialogs (it did on Replays). With a dialog
        // open, focus moves into it so Escape reaches the page; it starts on Cancel, so Enter
        // right after opening never deletes (Part F: the first Tab landed on Delete).
        if self.dialog.is_some() && !self.dialog_focus.contains_focused(window, cx) {
            window.focus(&self.dialog_buttons.1, cx);
        }
        // Sweep 13 Part E/F/G2: Tab walked the page behind the dialog. Tab arrives as Root's action
        // (before any key handler), so `trap_tab` catches it: with a dialog open, Tab and
        // Shift+Tab switch between its two buttons; otherwise Root moves focus as usual.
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
                                title(tr("Danger zone"))
                                    .text_color(t.text_primary)
                                    .min_h(px(38.0))
                                    .mb(px(12.0)),
                            )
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
                                                        body_strong(tr("Panic flush"))
                                                            .text_color(t.text_primary),
                                                    )
                                                    .child(
                                                        body(tr("Clears the replay buffer, queues and preview cache from memory and flushes the database log. If panic purge minutes is set, it also deletes that many recent minutes."))
                                                            .text_color(t.text_secondary),
                                                    ),
                                            )
                                            .child(
                                                FluentButton::new("danger-panic-btn")
                                                    .danger()
                                                    .label(tr("Panic flush now"))
                                                    .disabled(self.panic_busy)
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.run_panic_flush(window, cx);
                                                    })),
                                            ),
                                    ),
                                )
                            })
                            // 2. Export captures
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
                                            .child(
                                                v_flex()
                                                    .gap(px(8.0))
                                                    .child(
                                                        body(tr("Process name (optional)"))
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
                            // 3. Delete a time range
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
                                                body(tr("Deletes captures, transcripts and keyframes between two times. You see how many first."))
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
                            // 4. Delete one app
                            .when(!wipe, |col| {
                                col.child(
                                    fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                                        v_flex()
                                            .w_full()
                                            .gap(px(8.0))
                                            .child(
                                                body_strong(tr("Delete one app"))
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                body(tr("Deletes every capture of one app, by process name."))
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
                                                                body(tr("Process name"))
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
                                                            .label(tr("Delete app\u{2026}"))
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
                                                body_strong(tr("Delete everything"))
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                body(tr("Destroys the encryption key and deletes every capture, keyframe, transcript and saved replay. Nothing can be recovered."))
                                                    .text_color(t.text_secondary),
                                            )
                                            .when(!self.all_confirm_open, |c| {
                                                c.child(
                                                    h_flex().child(
                                                        FluentButton::new("danger-all-start")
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
                                                                    .label(tr(
                                                                        "Unlock and delete everything",
                                                                    ))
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
    fn refused_wipe_is_recognised_and_never_asks_for_a_passphrase() {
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
