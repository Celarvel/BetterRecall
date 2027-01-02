// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Settings > Recall Gate view: rejected-file banner, status line, toolbar, rule expanders,
//! raw TOML editor, run history, direct edit bar, and confirm-presence retry flow.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState, Textarea, TextareaState};
use br_contracts::edition::Edition;
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{
    FluentButton, FluentInfoBar, FluentToggleSwitch, InfoBarSeverity, dialog_list, render_content_dialog_async,
};
use crate::fluent::icons::{CHEVRON_DOWN, CHEVRON_UP, glyph_icon};
use crate::fluent::page::row_width;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption};
use crate::i18n::{tr, trf, trn};
use crate::mock::{
    AgentApi, AgentError, AgentErrors, GATE_MAX_ENCODED_BYTES, GateEditBeginReply, GateListReply,
    GateRuleInfo, GateRunRecord, format_date_time_g, format_relative_time, friendly_error_text,
};
use crate::views::notices::{hide_notice, notice_is_hidden};
use crate::views::presence::{
    DialogEpoch, HelloPresenceOutcome, PRESENCE_CANCEL_TEXT, PRESENCE_QUESTION_TEXT, PresenceStart, classify_hello_presence,
    decide_presence_start, render_presence_password_dialog,
};
use crate::views::settings::settings_page_width;

const MAX_IMPORT_FILE_BYTES: u64 = 1024 * 1024;
const GATE_DIALOG_BODY_W: f32 = 498.0;

#[derive(Debug, Clone)]
enum GateDialog {
    Editor {
        errors: Vec<String>,
        saving: bool,
    },
    History {
        rule: String,
        runs: Vec<GateRunRecord>,
        error: Option<String>,
    },
    RejectedView {
        name: String,
        toml: String,
    },
    Presence {
        error: Option<String>,
    },
    Review {
        lines: Vec<(String, String)>,
    },
    ImportReplace {
        toml: String,
        base: String,
        lines: Vec<(String, String)>,
    },
    LockedNotice,
}

pub(crate) const NOTICE_GATE_LOCKED: &str = "gateLocked";

#[derive(Debug, Clone)]
enum PendingGateAction {
    SetToml { toml: String, base: Option<String> },
    ImportToml { toml: String, base: String },
    EnableRule { rule: String, on: bool },
    WhileLocked { rule: String, on: bool },
    AcceptRejected(String),
    EditApply(String),
}

#[derive(Debug, Clone)]
pub enum ExternalSave {
    Saved,
    Changed,
    Failed(Vec<String>),
    Cancelled(String),
}

pub type GateTurnOnFn = std::rc::Rc<dyn Fn(&mut Window, &mut App)>;

pub struct GateView {
    checks: DialogEpoch,
    on_turn_on: Option<GateTurnOnFn>,
    agent: Arc<dyn AgentApi>,
    list: GateListReply,
    loaded: bool,
    expanded: HashSet<String>,
    notice_pending: bool,
    notice_armed: bool,
    on_page: bool,
    busy: bool,
    banner: Option<(InfoBarSeverity, String)>,
    edit_session: Option<GateEditBeginReply>,
    dialog: Option<GateDialog>,
    editor_input: Entity<TextareaState>,
    editor_base: Option<String>,
    editor_loaded: String,
    presence_input: Entity<InputState>,
    presence_busy: bool,
    pending_presence: Option<PendingGateAction>,
    external_save: bool,
    review_shown: Vec<(String, String)>,
    try_without_hello: bool,
    settling: usize,
    _presence_sub: Subscription,
    _activation_sub: Subscription,
}

impl EventEmitter<ExternalSave> for GateView {}

// PRIVACY: text typed in Edit rules stays in this process's memory only while BetterRecall is locked; deleting everything drops it.
#[derive(Default)]
struct KeptRulesText(Option<(String, Option<String>)>);

impl gpui::Global for KeptRulesText {}

pub fn drop_kept_text(cx: &mut App) {
    if cx.has_global::<KeptRulesText>() {
        cx.set_global(KeptRulesText(None));
    }
}

fn text_to_keep(editing: bool, text: &str, loaded: &str, base: Option<&String>) -> Option<(String, Option<String>)> {
    (editing && text != loaded).then(|| (text.to_string(), base.cloned()))
}

fn check_toml_size(toml: &str) -> Result<(), String> {
    let encoded = serde_json::to_string(toml).map_err(|_| tr("Invalid TOML string.").to_string())?;
    if encoded.len() > GATE_MAX_ENCODED_BYTES {
        return Err(tr("This rules file is too large (limit 60 KB).").to_string());
    }
    Ok(())
}

fn needs_full(trigger: &str) -> bool {
    let mut words = trigger.split(' ');
    match words.next() {
        Some("transcript") => true,
        Some("capture") => {
            let entity = words.clone().next().and_then(|w| w.strip_prefix("entity="));
            entity.is_some_and(|kinds| !kinds.split(',').any(|k| ["email", "phone", "card"].contains(&k)))
                || words.any(|w| w.eq_ignore_ascii_case("kind=audio"))
        }
        _ => false,
    }
}

pub(crate) fn never_runs(trigger: &str, s: &crate::mock::Settings) -> bool {
    needs_full(trigger) && crate::views::edition::edition(s) == Edition::Lite
}

fn split_error_lines(msg: &str) -> Vec<String> {
    let lines: Vec<String> = msg
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    if lines.is_empty() {
        vec![msg.to_string()]
    } else {
        lines
    }
}

fn format_unix_relative(ts: i64, now: DateTime<Utc>) -> String {
    DateTime::from_timestamp_millis(ts)
        .map(|dt| format_relative_time(dt, now))
        .unwrap_or_default()
}

fn format_unix_datetime(ts: i64) -> String {
    DateTime::from_timestamp_millis(ts)
        .map(format_date_time_g)
        .unwrap_or_default()
}

impl GateView {
    pub fn set_on_turn_on(&mut self, f: GateTurnOnFn) {
        self.on_turn_on = Some(f);
    }

    pub fn new(agent: Arc<dyn AgentApi>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let list = if agent.is_live() {
            GateListReply::default()
        } else {
            agent.gate_list().unwrap_or_default()
        };
        let loaded = !agent.is_live();
        let editor_input = cx.new(|cx| TextareaState::new(window, cx));
        let presence_input =
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Unlock password")));
        let presence_sub = cx.subscribe_in(
            &presence_input,
            window,
            |this, _state, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. })
                    && matches!(this.dialog, Some(GateDialog::Presence { .. }))
                {
                    this.submit_presence(window, cx);
                }
            },
        );
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.on_page && this.dialog.is_none() && !this.busy {
                this.reload(cx);
            }
        });
        Self {
            on_turn_on: None,
            agent,
            list,
            loaded,
            expanded: HashSet::new(),
            notice_pending: false,
            notice_armed: false,
            on_page: true,
            busy: false,
            banner: None,
            edit_session: None,
            dialog: None,
            editor_input,
            editor_loaded: String::new(),
            editor_base: None,
            presence_input,
            presence_busy: false,
            checks: DialogEpoch::default(),
            pending_presence: None,
            external_save: false,
            review_shown: Vec::new(),
            try_without_hello: false,
            settling: 0,
            _presence_sub: presence_sub,
            _activation_sub: activation_sub,
        }
    }

    pub fn is_off(&self) -> bool {
        !self.agent.settings().gate.enabled
    }

    pub fn turn_on_action(&self) -> Option<GateTurnOnFn> {
        self.on_turn_on.clone()
    }

    pub fn has_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    pub fn as_save_engine(&mut self) {
        self.on_page = false;
        self.notice_armed = true;
    }

    pub fn set_on_page(&mut self, on: bool) {
        self.on_page = on;
    }

    pub fn on_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editing = !self.external_save
            && (matches!(self.dialog, Some(GateDialog::Editor { .. }))
                || matches!(self.pending_presence, Some(PendingGateAction::SetToml { .. })));
        let text = self.editor_input.read(cx).value().to_string();
        if let Some(kept) = text_to_keep(editing, &text, &self.editor_loaded, self.editor_base.as_ref()) {
            cx.set_global(KeptRulesText(Some(kept)));
        }
        self.editor_loaded.clear();
        self.dialog = None;
        self.checks.close();
        self.pending_presence = None;
        self.external_save = false;
        self.presence_busy = false;
        self.presence_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.editor_input
            .update(cx, |st, cx| st.set_value(String::new(), window, cx));
        self.list = GateListReply::default();
        self.loaded = false;
        self.expanded.clear();
        self.notice_pending = false;
        self.banner = None;
        cx.notify();
    }

    // PRIVACY: a check that waits ends with the page; rule text in the editor is the user's work and stays.
    pub fn drop_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_presence.is_some() {
            self.cancel_presence(None, window, cx);
        } else if !matches!(self.dialog, None | Some(GateDialog::Editor { .. } | GateDialog::LockedNotice)) {
            self.close_dialog(window, cx);
        }
    }

    pub fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.dialog,
            Some(GateDialog::Presence { .. } | GateDialog::Review { .. })
        ) {
            self.cancel_presence(None, window, cx);
            return;
        }
        self.editor_loaded.clear();
        self.dialog = None;
        cx.notify();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.gate_list() }).await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(list) => {
                        if matches!(this.banner, Some((InfoBarSeverity::Error, _))) {
                            this.banner = None;
                        }
                        this.list = list;
                        this.loaded = true;
                        this.hint_lite_rules();
                        if this.banner.is_none() && cx.try_global::<KeptRulesText>().is_some_and(|k| k.0.is_some()) {
                            this.banner = Some((
                                InfoBarSeverity::Informational,
                                tr("Your unsaved rule changes from before the lock are kept. Press Edit rules to go on.").to_string(),
                            ));
                        }
                        this.maybe_locked_notice();
                    }
                    Err(e) => {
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

    fn never_runs_here(&self, r: &GateRuleInfo) -> bool {
        never_runs(&r.trigger, &self.agent.settings())
    }

    fn hint_lite_rules(&mut self) {
        if self.settling == 0
            && self.list.rules.iter().any(|r| r.enabled && self.never_runs_here(r))
            && let Some((severity @ InfoBarSeverity::Success, text)) = &mut self.banner
        {
            *severity = InfoBarSeverity::Warning;
            text.push(' ');
            text.push_str(tr("Some rules never run in BetterRecall Lite; they are marked below."));
        }
    }

    pub fn reload_after_change(&mut self, cx: &mut Context<Self>) {
        self.settling += 1;
        self.reload(cx);
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(1500)).await;
            let _ = weak.update(cx, |this, cx| {
                this.settling -= 1;
                this.reload(cx);
            });
        })
        .detach();
    }

    fn maybe_locked_notice(&mut self) {
        if self.dialog.is_some() || !self.list.rules.iter().any(|r| r.enabled) {
            return;
        }
        let s = self.agent.settings();
        if !s.ipc.work_while_locked
            || notice_is_hidden(&s.ui.notices_hidden, NOTICE_GATE_LOCKED)
        {
            return;
        }
        self.notice_pending = true;
    }

    fn close_locked_notice(&mut self, turn_off: bool, cx: &mut Context<Self>) {
        self.dialog = None;
        self.notice_pending = false;
        self.notice_armed = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    let off = if turn_off {
                        agent.set_bool_setting("ipc.workWhileLocked", false).map(|_| ())
                    } else {
                        Ok(())
                    };
                    let hide = hide_notice(&*agent, NOTICE_GATE_LOCKED);
                    off.and(hide)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if let Err(e) = res {
                    this.banner = Some((
                        InfoBarSeverity::Error,
                        friendly_error_text(e.kind, Some(&e.message)),
                    ));
                }
                this.reload_after_change(cx);
            });
        })
        .detach();
    }

    fn set_while_locked(&mut self, rule: String, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        let rule_call = rule.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.gate_while_locked(&rule_call, on) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(()) => this.reload(cx),
                    Err(e) if AgentErrors::is_presence_required(&e.message) => {
                        this.pending_presence = Some(PendingGateAction::WhileLocked { rule, on });
                        this.review_then_presence(&e.message, window, cx);
                    }
                    Err(e) => {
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

    fn toggle_rule(&mut self, rule: String, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        let rule_call = rule.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.gate_enable(&rule_call, on) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(()) => this.reload(cx),
                    Err(e) if AgentErrors::is_presence_required(&e.message) => {
                        this.pending_presence = Some(PendingGateAction::EnableRule { rule, on });
                        this.review_then_presence(&e.message, window, cx);
                    }
                    Err(e) => {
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

    fn run_rule(&mut self, rule: String, dry: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        let rule_call = rule.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.gate_run(&rule_call, dry) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(_) => {
                        let msg = if dry {
                            trf("Dry run started for {0}.", &[&rule])
                        } else {
                            trf("Started {0}.", &[&rule])
                        };
                        this.banner = Some((InfoBarSeverity::Success, msg));
                        this.reload_after_change(cx);
                    }
                    Err(e) => {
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

    fn open_history(&mut self, rule: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        let rule_call = rule.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.gate_history(&rule_call) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(runs) => {
                        this.dialog = Some(GateDialog::History {
                            rule,
                            runs,
                            error: None,
                        });
                    }
                    Err(e) => {
                        this.dialog = Some(GateDialog::History {
                            rule,
                            runs: Vec::new(),
                            error: Some(friendly_error_text(e.kind, Some(&e.message))),
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.gate_get() }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(toml) => {
                        this.editor_base = Some(br_core::rules_hash(&toml));
                        this.editor_loaded = toml.clone();
                        let kept = cx
                            .has_global::<KeptRulesText>()
                            .then(|| cx.global_mut::<KeptRulesText>().0.take())
                            .flatten();
                        let (toml, errors) = match kept {
                            Some((text, base)) => {
                                this.editor_base = base;
                                (text, vec![tr("Your unsaved changes from before the lock are back.").to_string()])
                            }
                            None => (toml, Vec::new()),
                        };
                        this.editor_input.update(cx, |st, cx| {
                            st.set_value(toml, window, cx);
                            st.focus(window, cx);
                        });
                        this.dialog = Some(GateDialog::Editor { errors, saving: false });
                    }
                    Err(e) => {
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

    fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(GateDialog::Editor { saving, .. }) = self.dialog else {
            return;
        };
        if saving {
            return;
        }
        let toml = self.editor_input.read(cx).value().to_string();
        if let Err(err) = check_toml_size(&toml) {
            self.dialog = Some(GateDialog::Editor {
                errors: vec![err],
                saving: false,
            });
            cx.notify();
            return;
        }
        self.dialog = Some(GateDialog::Editor {
            errors: Vec::new(),
            saving: true,
        });
        cx.notify();
        let agent = self.agent.clone();
        let toml_call = toml.clone();
        let base = self.editor_base.clone();
        let base_call = base.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.gate_set(&toml_call, base_call.as_deref()) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                match res {
                    Ok(()) => {
                        drop_kept_text(cx);
                        this.editor_loaded.clear();
                        this.dialog = None;
                        this.banner = Some((
                            InfoBarSeverity::Success,
                            tr("Rules saved.").to_string(),
                        ));
                        this.reload_after_change(cx);
                    }
                    Err(_) if this.dialog.is_none() && this.agent.status().locked => {}
                    Err(e) if AgentErrors::is_presence_required(&e.message) => {
                        this.pending_presence = Some(PendingGateAction::SetToml { toml, base });
                        this.review_then_presence(&e.message, window, cx);
                    }
                    Err(e) => {
                        let errors = this.editor_errors(&e);
                        this.dialog = Some(GateDialog::Editor { errors, saving: false });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn editor_errors(&mut self, e: &AgentError) -> Vec<String> {
        if AgentErrors::is_rules_changed(&e.message) {
            self.editor_base = None;
            return vec![Self::save_error_text(e)];
        }
        split_error_lines(&friendly_error_text(e.kind, Some(&e.message)))
    }

    fn save_error_text(e: &AgentError) -> String {
        if AgentErrors::is_rules_changed(&e.message) {
            return tr("The rules were changed somewhere else since you opened them. Save again to replace them with yours, or cancel to keep them.").to_string();
        }
        friendly_error_text(e.kind, Some(&e.message))
    }

    fn external_failure(e: &AgentError) -> ExternalSave {
        if AgentErrors::is_rules_changed(&e.message) {
            return ExternalSave::Changed;
        }
        ExternalSave::Failed(split_error_lines(&friendly_error_text(e.kind, Some(&e.message))))
    }

    pub fn save_external(&mut self, toml: String, base: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.external_save {
            return;
        }
        if let Err(err) = check_toml_size(&toml) {
            cx.emit(ExternalSave::Failed(vec![err]));
            return;
        }
        self.external_save = true;
        let agent = self.agent.clone();
        let toml_call = toml.clone();
        let base_call = base.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.gate_set(&toml_call, base_call.as_deref()) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                match res {
                    Ok(()) => {
                        this.external_save = false;
                        this.reload_after_change(cx);
                        cx.emit(ExternalSave::Saved);
                    }
                    Err(e) if AgentErrors::is_presence_required(&e.message) => {
                        this.pending_presence = Some(PendingGateAction::SetToml { toml, base });
                        this.review_then_presence(&e.message, window, cx);
                    }
                    Err(e) => {
                        this.external_save = false;
                        cx.emit(Self::external_failure(&e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if !self.agent.is_live() {
            let sample = self.agent.gate_get().unwrap_or_default();
            self.finish_import(sample, window, cx);
            return;
        }
        let Some(hold) = crate::platform::claim_file_dialog() else {
            return;
        };
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Import rules (.toml)").into()),
        });
        cx.spawn_in(window, async move |weak, cx| {
            let picked = picked.await;
            drop(hold);
            let Ok(Ok(Some(paths))) = picked else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let read_res = cx
                .background_spawn(async move {
                    let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
                    if meta.len() > MAX_IMPORT_FILE_BYTES {
                        return Err(tr("This rules file is too large (limit 60 KB).").to_string());
                    }
                    std::fs::read_to_string(&path).map_err(|e| e.to_string())
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| match read_res {
                Ok(toml) => this.finish_import(toml, window, cx),
                Err(msg) => {
                    this.banner = Some((InfoBarSeverity::Error, msg));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn finish_import(&mut self, toml: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = check_toml_size(&toml) {
            self.banner = Some((InfoBarSeverity::Error, err));
            cx.notify();
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let old = cx.background_spawn(async move { agent.gate_get() }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                match old.map(|old| (br_core::rules_hash(&old), replaced_rules(&old, &toml))) {
                    Ok((base, lines)) if lines.is_empty() => this.import_now(toml, base, window, cx),
                    Ok((base, lines)) => this.dialog = Some(GateDialog::ImportReplace { toml, base, lines }),
                    Err(e) => {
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

    fn import_now(&mut self, toml: String, base: String, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        let (toml_call, base_call) = (toml.clone(), base.clone());
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.gate_set(&toml_call, Some(&base_call)) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(()) => {
                        this.banner = Some((
                            InfoBarSeverity::Success,
                            tr("Rules imported.").to_string(),
                        ));
                        this.reload_after_change(cx);
                    }
                    Err(e) if AgentErrors::is_presence_required(&e.message) => {
                        this.pending_presence = Some(PendingGateAction::ImportToml { toml, base });
                        this.review_then_presence(&e.message, window, cx);
                    }
                    Err(e) if AgentErrors::is_rules_changed(&e.message) => this.finish_import(toml, window, cx),
                    Err(e) => {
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

    fn start_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if !self.agent.is_live() {
            self.banner = Some((
                InfoBarSeverity::Success,
                tr("Rules exported.").to_string(),
            ));
            cx.notify();
            return;
        }
        let start_dir = crate::platform::save_dialog_dir(crate::platform::documents_dir());
        let Some(hold) = crate::platform::claim_file_dialog() else {
            return;
        };
        let picked = cx.prompt_for_new_path(&start_dir, Some("rules.toml"));
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let picked = picked.await;
            drop(hold);
            let Ok(Ok(Some(dest))) = picked else {
                return;
            };
            let res = cx
                .background_spawn(async move {
                    let toml = agent.gate_export().map_err(|e| friendly_error_text(e.kind, Some(&e.message)))?;
                    std::fs::write(&dest, toml).map_err(|e| e.to_string())
                })
                .await;
            let _ = weak.update_in(cx, |this, _window, cx| {
                match res {
                    Ok(()) => {
                        this.banner = Some((
                            InfoBarSeverity::Success,
                            tr("Rules exported.").to_string(),
                        ));
                    }
                    Err(msg) => {
                        this.banner = Some((InfoBarSeverity::Error, msg));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn begin_direct_edit(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        let is_live = agent.is_live();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.gate_edit_begin() }).await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(session) => {
                        if is_live
                            && let Err(err) = crate::platform::shell::open_in_editor(&session.path)
                        {
                            this.banner = Some((InfoBarSeverity::Warning, err));
                        }
                        this.edit_session = Some(session);
                    }
                    Err(e) => {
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

    fn apply_direct_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.edit_session.clone() else {
            return;
        };
        if self.busy || self.is_off() {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        let nonce = session.nonce.clone();
        let nonce_call = nonce.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.gate_edit_apply(&nonce_call) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(()) => {
                        this.edit_session = None;
                        this.banner = Some((
                            InfoBarSeverity::Success,
                            tr("Rules saved.").to_string(),
                        ));
                        this.reload_after_change(cx);
                    }
                    Err(e) if AgentErrors::is_presence_required(&e.message) => {
                        this.pending_presence = Some(PendingGateAction::EditApply(nonce));
                        this.review_then_presence(&e.message, window, cx);
                    }
                    Err(e) => {
                        this.banner = Some((InfoBarSeverity::Error, Self::save_error_text(&e)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_direct_edit(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.edit_session.take() else {
            return;
        };
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let _ = cx
                .background_spawn(async move { agent.gate_edit_cancel(&session.nonce) })
                .await;
            let _ = weak.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    fn view_rejected(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.gate_rejected() }).await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(reply) => {
                        if let Some(first) = reply.first {
                            this.dialog = Some(GateDialog::RejectedView {
                                name: first.name,
                                toml: first.toml,
                            });
                        }
                    }
                    Err(e) => {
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

    fn accept_rejected(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        let name_call = name.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.gate_accept_rejected(&name_call) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                match res {
                    Ok(()) => {
                        this.dialog = None;
                        this.banner = Some((
                            InfoBarSeverity::Success,
                            tr("Changed rules file accepted.").to_string(),
                        ));
                        this.reload_after_change(cx);
                    }
                    Err(e) if AgentErrors::is_presence_required(&e.message) => {
                        this.pending_presence = Some(PendingGateAction::AcceptRejected(name));
                        this.review_then_presence(&e.message, window, cx);
                    }
                    Err(e) => {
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

    fn discard_rejected(&mut self, name: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.gate_discard_rejected(&name) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(()) => {
                        this.dialog = None;
                        this.reload_after_change(cx);
                    }
                    Err(e) => {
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

    fn open_presence_dialog(&mut self, error: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.presence_input.update(cx, |i, cx| {
            i.set_value(String::new(), window, cx);
            i.set_placeholder(tr("Unlock password"), window, cx);
            i.focus(window, cx);
        });
        self.dialog = Some(GateDialog::Presence { error });
    }

    fn review_then_presence(&mut self, message: &str, window: &mut Window, cx: &mut Context<Self>) {
        let lines = review_lines(message);
        if lines.is_empty() {
            self.start_presence(window, cx);
            return;
        }
        self.review_shown = lines.clone();
        self.dialog = Some(GateDialog::Review { lines });
        cx.notify();
    }

    fn after_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.pending_presence {
            Some(PendingGateAction::SetToml { .. } | PendingGateAction::ImportToml { .. } | PendingGateAction::EnableRule { .. } | PendingGateAction::EditApply(_)) => {
                self.try_without_hello = true;
                self.retry_pending_presence(window, cx);
            }
            _ => self.start_presence(window, cx),
        }
    }

    fn start_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if decide_presence_start(self.agent.as_ref()) == PresenceStart::NeedsPassword {
            self.open_presence_dialog(None, window, cx);
            cx.notify();
            return;
        }
        let agent = self.agent.clone();
        let ticket = self.checks.ticket();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn({
                    let (agent, ticket) = (agent.clone(), ticket.clone());
                    async move { agent.confirm_presence_until(None, ticket.cancel_token()) }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                // PRIVACY: a check confirms only the change it was opened for, never one that waits by now.
                if !ticket.is_open() {
                    return;
                }
                match classify_hello_presence(res, agent.password_status().set) {
                    HelloPresenceOutcome::Confirmed => this.retry_pending_presence(window, cx),
                    HelloPresenceOutcome::FallbackToPassword => {
                        this.open_presence_dialog(None, window, cx);
                        cx.notify();
                    }
                    HelloPresenceOutcome::Cancelled(detail) => {
                        this.cancel_presence(detail, window, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn submit_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pass = self.presence_input.read(cx).value().to_string();
        if pass.is_empty() || self.presence_busy {
            return;
        }
        self.presence_busy = true;
        self.presence_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        cx.notify();
        let agent = self.agent.clone();
        let ticket = self.checks.ticket();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn({
                    let ticket = ticket.clone();
                    async move { agent.confirm_presence_until(Some(&pass), ticket.cancel_token()) }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !ticket.is_open() {
                    return;
                }
                this.presence_busy = false;
                if this.pending_presence.is_none() {
                    cx.notify();
                    return;
                }
                match res {
                    Ok(()) => {
                        this.dialog = None;
                        this.retry_pending_presence(window, cx);
                    }
                    Err(e) => {
                        this.dialog = Some(GateDialog::Presence {
                            error: Some(friendly_error_text(e.kind, Some(&e.message))),
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_presence(&mut self, detail: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.checks.close();
        self.presence_busy = false;
        self.presence_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        let text = detail.unwrap_or_else(|| tr(PRESENCE_CANCEL_TEXT).to_string());
        let pending = self.pending_presence.take();
        if self.external_save && matches!(pending, Some(PendingGateAction::SetToml { .. })) {
            self.external_save = false;
            self.dialog = None;
            cx.emit(ExternalSave::Cancelled(text));
            cx.notify();
            return;
        }
        if let Some(PendingGateAction::SetToml { .. }) = pending {
            self.dialog = Some(GateDialog::Editor {
                errors: vec![text],
                saving: false,
            });
        } else {
            self.dialog = None;
            self.banner = Some((
                InfoBarSeverity::Warning,
                text,
            ));
        }
        cx.notify();
    }

    fn retry_pending_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(action) = self.pending_presence.take() else {
            return;
        };
        let agent = self.agent.clone();
        let action_bg = action.clone();
        self.busy = true;
        cx.notify();
        cx.spawn_in(window, async move |weak, cx| {
            let res: Result<(), AgentError> = cx
                .background_spawn(async move {
                    match action_bg {
                        PendingGateAction::SetToml { toml, base } => agent.gate_set(&toml, base.as_deref()),
                        PendingGateAction::ImportToml { toml, base } => agent.gate_set(&toml, Some(&base)),
                        PendingGateAction::EnableRule { rule, on } => agent.gate_enable(&rule, on),
                        PendingGateAction::WhileLocked { rule, on } => agent.gate_while_locked(&rule, on),
                        PendingGateAction::AcceptRejected(name) => agent.gate_accept_rejected(&name),
                        PendingGateAction::EditApply(nonce) => agent.gate_edit_apply(&nonce),
                    }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                let first = std::mem::take(&mut this.try_without_hello);
                if let Err(e) = &res
                    && AgentErrors::is_presence_required(&e.message)
                {
                    // PRIVACY: changes that were not in the list that was shown are shown before anything is saved.
                    let lines = review_lines(&e.message);
                    if first && lines == this.review_shown {
                        this.pending_presence = Some(action);
                        this.start_presence(window, cx);
                        cx.notify();
                        return;
                    }
                    if !lines.is_empty() {
                        this.pending_presence = Some(action);
                        this.review_then_presence(&e.message, window, cx);
                        return;
                    }
                }
                if this.external_save && matches!(action, PendingGateAction::SetToml { .. }) {
                    this.external_save = false;
                    this.dialog = None;
                    match res {
                        Ok(()) => {
                            this.reload_after_change(cx);
                            cx.emit(ExternalSave::Saved);
                        }
                        Err(e) => cx.emit(Self::external_failure(&e)),
                    }
                    cx.notify();
                    return;
                }
                match res {
                    Ok(()) => {
                        this.dialog = None;
                        this.editor_loaded.clear();
                        if matches!(action, PendingGateAction::EditApply(_)) {
                            this.edit_session = None;
                        }
                        let msg = match action {
                            PendingGateAction::SetToml { .. } | PendingGateAction::EditApply(_) => {
                                Some(tr("Rules saved.").to_string())
                            }
                            PendingGateAction::ImportToml { .. } => {
                                Some(tr("Rules imported.").to_string())
                            }
                            PendingGateAction::AcceptRejected(_) => {
                                Some(tr("Changed rules file accepted.").to_string())
                            }
                            PendingGateAction::EnableRule { .. }
                            | PendingGateAction::WhileLocked { .. } => None,
                        };
                        if let Some(m) = msg {
                            this.banner = Some((InfoBarSeverity::Success, m));
                        }
                        this.reload_after_change(cx);
                    }
                    Err(e) if AgentErrors::is_rules_changed(&e.message) && matches!(action, PendingGateAction::ImportToml { .. }) => {
                        if let PendingGateAction::ImportToml { toml, .. } = action {
                            this.finish_import(toml, window, cx);
                        }
                    }
                    Err(e) => {
                        if let PendingGateAction::SetToml { .. } = action {
                            let errors = this.editor_errors(&e);
                            this.dialog = Some(GateDialog::Editor { errors, saving: false });
                        } else {
                            this.dialog = None;
                            this.banner = Some((InfoBarSeverity::Error, Self::save_error_text(&e)));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn render_dialog(
        &mut self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.notice_pending
            && !self.notice_armed
            && !self.is_off()
            && self.dialog.is_none()
            && window.is_window_active()
        {
            self.notice_armed = true;
            cx.spawn(async move |weak, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                let _ = weak.update(cx, |this, cx| {
                    this.notice_armed = false;
                    if this.notice_pending && !this.is_off() && this.on_page && this.dialog.is_none() {
                        this.notice_pending = false;
                        this.dialog = Some(GateDialog::LockedNotice);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        let dialog = self.dialog.clone()?;
        let list_h = (f32::from(window.viewport_size().height) - 360.0).clamp(100.0, 380.0);
        match dialog {
            GateDialog::LockedNotice => Some(render_content_dialog_async(
                "gate-locked-notice",
                tr("Rules keep running while BetterRecall is locked"),
                v_flex()
                    .w(px(480.0))
                    .max_w_full()
                    .gap(px(8.0))
                    .child(
                        body(tr("\"Keep scripts, MCP and Recall Gate working while BetterRecall locks itself\" is on by default. Recall Gate rules keep running after BetterRecall locks itself on a timer, when minimized or in the tray. They always stop when you lock BetterRecall yourself or press the panic key."))
                            .text_color(t.text_primary),
                    )
                    .child(
                        caption(tr("You can change this in Settings > IPC and MCP, or for each rule with \"Run while BetterRecall is locked\"."))
                            .text_color(t.text_secondary),
                    )
                    .into_any_element(),
                tr("OK"),
                tr("Turn off"),
                false,
                false,
                t,
                cx.listener(|this, _, _, cx| this.close_locked_notice(false, cx)),
                cx.listener(|this, _, _, cx| this.close_locked_notice(true, cx)),
            )),
            GateDialog::Review { lines } => {
                let mut col = v_flex()
                    .w(px(GATE_DIALOG_BODY_W))
                    .max_w_full()
                    .gap(px(6.0))
                    .child(
                        body(tr("Check what these rules will do. Only continue if you wrote them or trust where they came from."))
                            .text_color(t.text_primary),
                    );
                let mut last_rule = String::new();
                for (rule, what) in lines {
                    if rule != last_rule {
                        col = col.child(body_strong(rule.clone()).text_color(t.text_primary));
                        last_rule = rule;
                    }
                    col = col.child(caption(what).text_color(t.text_secondary));
                }
                Some(render_content_dialog_async(
                    "gate-review-dialog",
                    tr("Review rule actions"),
                    dialog_list("gate-review-dialog", px(list_h), col),
                    tr("Continue"),
                    tr("Cancel"),
                    false,
                    false,
                    t,
                    cx.listener(|this, _, window, cx| {
                        this.dialog = None;
                        this.after_review(window, cx);
                    }),
                    cx.listener(|this, _, window, cx| this.cancel_presence(None, window, cx)),
                ))
            }
            GateDialog::ImportReplace { toml, base, lines } => {
                let mut col = v_flex()
                    .w(px(GATE_DIALOG_BODY_W))
                    .max_w_full()
                    .gap(px(6.0));
                for (rule, what) in lines {
                    col = col
                        .child(body_strong(rule).text_color(t.text_primary))
                        .child(caption(what).text_color(t.text_secondary));
                }
                Some(render_content_dialog_async(
                    "gate-import-dialog",
                    tr("Import rules (.toml)"),
                    dialog_list("gate-import-dialog", px(list_h), col),
                    tr("Replace"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(move |this, _, window, cx| {
                        this.dialog = None;
                        this.import_now(toml.clone(), base.clone(), window, cx);
                    }),
                    cx.listener(|this, _, window, cx| this.close_dialog(window, cx)),
                ))
            }
            GateDialog::Presence { error } => Some(render_presence_password_dialog(
                "gate-presence-dialog",
                "gate-presence-input",
                PRESENCE_QUESTION_TEXT,
                &self.presence_input,
                error,
                t,
                cx.listener(|this, _, window, cx| this.submit_presence(window, cx)),
                cx.listener(|this, _, window, cx| this.cancel_presence(None, window, cx)),
                window,
                cx,
            )),
            GateDialog::Editor {
                errors,
                saving,
            } => {
                let body_el = v_flex()
                    .w(px(GATE_DIALOG_BODY_W))
                    .max_w_full()
                    .gap(px(8.0))
                    .child(
                        caption(tr("TOML"))
                            .text_color(t.text_secondary),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(300.0))
                            .rounded(px(4.0))
                            .bg(t.control_fill_input_active)
                            .border_1()
                            .border_color(t.text_control_border_default)
                            .p(px(6.0))
                            .child(
                                Textarea::new(&self.editor_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .h(px(286.0))
                                    .font_family(SharedString::new_static("Consolas"))
                                    .text_size(px(13.0))
                                    .text_color(t.text_primary),
                            ),
                    )
                    .when(!errors.is_empty(), |col| {
                        col.child(
                            v_flex()
                                .w_full()
                                .gap(px(2.0))
                                .children(errors.into_iter().map(|line| {
                                    caption(line).text_color(t.system_critical)
                                })),
                        )
                    })
                    .into_any_element();

                Some(render_content_dialog_async(
                    "gate-editor-dialog",
                    tr("Edit rules"),
                    body_el,
                    tr("Save"),
                    tr("Cancel"),
                    false,
                    saving,
                    t,
                    cx.listener(|this, _, window, cx| this.save_editor(window, cx)),
                    cx.listener(|this, _, _, cx| {
                        this.editor_loaded.clear();
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            GateDialog::History { rule, runs, error } => {
                let now = self.agent.now();
                let body_el = v_flex()
                    .w(px(GATE_DIALOG_BODY_W))
                    .max_w_full()
                    .max_h(px(list_h))
                    .gap(px(8.0))
                    .when_some(error, |col, err| {
                        col.child(caption(err).text_color(t.system_critical))
                    })
                    .when(runs.is_empty(), |col| {
                        col.child(body(tr("No runs yet.")).text_color(t.text_secondary))
                    })
                    .when(!runs.is_empty(), |col| {
                        col.child(
                            v_flex()
                                .id("gate-history-list")
                                .scroll_y()
                                .max_h(px((list_h - 40.0).max(80.0)))
                                .gap(px(8.0))
                                .children(runs.into_iter().map(|run| {
                                    let is_err = run.result.starts_with("error");
                                    let partly = run.result == "ok" && run.steps.iter().any(|s| s.result.starts_with("error"));
                                    let heading = if partly { format!("{} · {}", run.result, tr("some steps failed")) } else { run.result };
                                    let when_text = format!(
                                        "{} ({})",
                                        format_unix_relative(run.start, now),
                                        format_unix_datetime(run.start)
                                    );
                                    let result_color = if is_err {
                                        t.system_critical
                                    } else if partly {
                                        t.system_caution
                                    } else {
                                        t.text_primary
                                    };
                                    v_flex()
                                        .w_full()
                                        .p(px(10.0))
                                        .gap(px(4.0))
                                        .bg(t.layer_fill_default)
                                        .border_1()
                                        .border_color(t.card_stroke_default)
                                        .rounded(px(6.0))
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .justify_between()
                                                .gap(px(8.0))
                                                .child(
                                                    body_strong(heading)
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_color(result_color),
                                                )
                                                .child(
                                                    caption(when_text)
                                                        .flex_shrink_0()
                                                        .text_color(t.text_secondary),
                                                ),
                                        )
                                        .when(!run.trigger.is_empty(), |card| {
                                            card.child(
                                                caption(trf("Trigger: {0}", &[&run.trigger]))
                                                    .text_color(t.text_secondary),
                                            )
                                        })
                                        .children(run.steps.into_iter().map(|step| {
                                            caption(format!("{} — {}", step.step, step.result))
                                                .text_color(t.text_secondary)
                                                .pl(px(8.0))
                                        }))
                                })),
                        )
                    })
                    .into_any_element();

                Some(render_content_dialog_async(
                    "gate-history-dialog",
                    trf("History: {0}", &[&rule]),
                    body_el,
                    tr("Close"),
                    "",
                    false,
                    false,
                    t,
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            GateDialog::RejectedView { name, toml } => {
                let body_el = v_flex()
                    .w(px(GATE_DIALOG_BODY_W))
                    .max_w_full()
                    .gap(px(8.0))
                    .child(caption(name).text_color(t.text_secondary))
                    .child(
                        div()
                            .id("gate-rejected-toml-scroll")
                            .w_full()
                            .max_h(px((list_h - 40.0).clamp(80.0, 320.0)))
                            .scroll_y()
                            .rounded(px(4.0))
                            .bg(t.layer_fill_default)
                            .border_1()
                            .border_color(t.card_stroke_default)
                            .p(px(10.0))
                            .child(
                                div()
                                    .font_family(SharedString::new_static("Consolas"))
                                    .text_size(px(12.0))
                                    .line_height(px(18.0))
                                    .text_color(t.text_primary)
                                    .child(toml),
                            ),
                    )
                    .into_any_element();

                Some(render_content_dialog_async(
                    "gate-rejected-dialog",
                    tr("Changed rules file"),
                    body_el,
                    tr("Close"),
                    "",
                    false,
                    false,
                    t,
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_rule_expander(
        &self,
        idx: usize,
        rule: &GateRuleInfo,
        is_powerful: bool,
        now: DateTime<Utc>,
        t: &FluentTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blocked = self.busy || self.is_off();
        let expanded = self.expanded.contains(&rule.name);
        let reveal = crate::motion::Reveal::track(
            gpui::ElementId::Name(format!("gate-rule-reveal-{}", rule.name).into()),
            expanded,
            window,
            cx,
        );
        let name_toggle = rule.name.clone();
        let name_expand = rule.name.clone();
        let name_run = rule.name.clone();
        let name_dry = rule.name.clone();
        let name_hist = rule.name.clone();
        let name_locked = rule.name.clone();
        let passive_hover = t.passive_fill(t.control_fill_secondary);

        let last_summary = match (rule.last_run, rule.last_result.as_deref()) {
            (Some(ts), Some(res)) => Some((
                format!("{} · {}", format_unix_relative(ts, now), res),
                res.starts_with("error"),
            )),
            (Some(ts), None) => Some((format_unix_relative(ts, now), false)),
            (None, Some(res)) => Some((res.to_string(), res.starts_with("error"))),
            (None, None) => None,
        };

        v_flex()
            .w_full()
            .bg(t.card_bg_default)
            .border_1()
            .border_color(t.card_stroke_default)
            .rounded(px(8.0))
            .overflow_hidden()
            .child(
                h_flex()
                    .id(("gate-rule-header", idx))
                    .w_full()
                    .min_h(px(56.0))
                    .px(px(16.0))
                    .py(px(10.0))
                    .items_center()
                    .gap(px(12.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(passive_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded.remove(&name_expand) {
                            this.expanded.insert(name_expand.clone());
                        }
                        cx.notify();
                    }))
                    .child({
                        let weak = cx.entity().downgrade();
                        FluentToggleSwitch::new(("gate-rule-toggle", idx), rule.enabled)
                            .accessible_name(rule.name.clone())
                            .disabled(blocked)
                            .on_toggle(move |on, window, cx| {
                                let name = name_toggle.clone();
                                let _ = weak.update(cx, |this, cx| {
                                    this.toggle_rule(name, on, window, cx);
                                });
                            })
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                body_strong(rule.name.clone())
                                    .text_color(t.text_primary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis(),
                            )
                            .child(
                                caption(rule.trigger.clone())
                                    .text_color(t.text_secondary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis(),
                            )
                            .when(self.never_runs_here(rule), |col| {
                                col.child(caption(tr("Never runs in BetterRecall Lite")).text_color(t.system_caution))
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(10.0))
                            .when_some(last_summary, |row, (text, is_err)| {
                                row.child(caption(text).text_color(if is_err {
                                    t.system_critical
                                } else {
                                    t.text_secondary
                                }))
                            })
                            .when(rule.locked_run, |row| {
                                row.child(caption(tr("Locked")).text_color(t.text_secondary))
                            })
                            .child(
                                glyph_icon(if expanded { CHEVRON_UP } else { CHEVRON_DOWN }, 12.0)
                                    .text_color(t.text_secondary),
                            ),
                    ),
            )
            .when(reveal.is_visible(), |card| {
                card.child(reveal.wrap(
                    v_flex()
                        .w_full()
                        .px(px(16.0))
                        .py(px(12.0))
                        .gap(px(8.0))
                        .bg(t.layer_fill_default)
                        .border_t_1()
                        .border_color(t.divider_stroke_default)
                        .child({
                            let weak = cx.entity().downgrade();
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap(px(12.0))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.0))
                                        .child(body(tr("Run while BetterRecall is locked")).text_color(t.text_primary))
                                        .when(rule.while_locked_default, |col| {
                                            col.child(
                                                caption(tr("Follows \"Keep scripts, MCP and Recall Gate working while BetterRecall locks itself\" in Settings."))
                                                    .text_color(t.text_secondary),
                                            )
                                        }),
                                )
                                .child(
                                    FluentToggleSwitch::new(("gate-rule-locked", idx), rule.while_locked)
                                        .accessible_name(tr("Run while BetterRecall is locked"))
                                        .disabled(blocked)
                                        .on_toggle(move |on, window, cx| {
                                            let name = name_locked.clone();
                                            let _ = weak.update(cx, |this, cx| {
                                                this.set_while_locked(name, on, window, cx);
                                            });
                                        }),
                                )
                        })
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(
                                    FluentButton::new(("gate-rule-run", idx))
                                        .label(tr("Run"))
                                        .disabled(blocked)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.run_rule(name_run.clone(), false, cx);
                                        })),
                                )
                                .child(
                                    FluentButton::new(("gate-rule-dry", idx))
                                        .label(tr("Dry run"))
                                        .disabled(blocked)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.run_rule(name_dry.clone(), true, cx);
                                        })),
                                )
                                .child(
                                    FluentButton::new(("gate-rule-history", idx))
                                        .label(tr("History"))
                                        .disabled(blocked)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_history(name_hist.clone(), cx);
                                        })),
                                )
                                .child(
                                    FluentButton::new(("gate-rule-edit", idx))
                                        .label(tr("Edit"))
                                        .disabled(blocked)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_editor(window, cx);
                                        })),
                                ),
                        )
                        .when(is_powerful, |col| {
                            col.child(
                                caption(tr(
                                    "Runs programs, scripts, writes files or calls the network.",
                                ))
                                .text_color(t.text_secondary),
                            )
                        }),
                ))
            })
            .into_any_element()
    }
}

impl GateView {
    pub fn render_rejected(&self, bar_w: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let name_accept = self.list.rejected.first()?.name.clone();
        let name_discard = name_accept.clone();
        Some(
    v_flex()
                .w_full()
                .gap(px(6.0))
                .child(
                    FluentInfoBar::new(
                        "gate-rejected-banner",
                        InfoBarSeverity::Warning,
                        "",
                        tr("A rules file was changed outside BetterRecall and was not loaded."),
                    )
                    .closable(false)
                    .available_width(bar_w),
                )
                .child(
                    h_flex()
                        .gap(px(8.0))
                        .child(
                            FluentButton::new("gate-rejected-view")
                                .label(tr("View"))
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.view_rejected(cx);
                                })),
                        )
                        .child(
                            FluentButton::new("gate-rejected-accept")
                                .label(tr("Accept"))
                                .accent()
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.accept_rejected(name_accept.clone(), window, cx);
                                })),
                        )
                        .child(
                            FluentButton::new("gate-rejected-discard")
                                .label(tr("Discard"))
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.discard_rejected(name_discard.clone(), cx);
                                })),
                        ),
                )
            .into_any_element(),
        )
    }

    pub fn render_result(&self, bar_w: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (sev, msg) = self.banner.clone()?;
        Some(
    FluentInfoBar::new("gate-feedback-bar", sev, "", msg)
                .closable(true)
                .available_width(bar_w)
                .on_close(cx.listener(|this, _, _, cx| {
                    this.banner = None;
                    cx.notify();
                }))
            .into_any_element(),
        )
    }
}

impl Render for GateView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let bar_w = row_width(settings_page_width(viewport_w));
        let blocked = self.busy || self.is_off();
        let now = self.agent.now();

        let (rule_count, enabled_count, paused) = match self.list.status.as_ref() {
            Some(s) => (s.rules as usize, s.enabled as usize, s.paused),
            None => (
                self.list.rules.len(),
                self.list.rules.iter().filter(|r| r.enabled).count(),
                false,
            ),
        };
        let locked = self.agent.status().locked;
        let paused = paused && locked;
        let hidden_by_lock = locked && self.list.rules.is_empty();
        let status_line = trf("{0}, {1} on", &[&trn(rule_count as i64, "1 rule", "{0} rules"), &enabled_count]);

        let rules_els: Vec<AnyElement> = self
            .list
            .rules
            .iter()
            .enumerate()
            .map(|(idx, rule)| {
                let is_powerful = self.list.powerful.iter().any(|p| p == &rule.name);
                self.render_rule_expander(idx, rule, is_powerful, now, &t, window, cx)
            })
            .collect();

        v_flex()
            .w_full()
            .gap(px(10.0))
            .mb(px(8.0))
            .children((!self.is_off()).then(|| self.render_rejected(bar_w, cx)).flatten())
            .when(self.edit_session.is_some() && !self.is_off(), |col| {
                col.child(
                    FluentInfoBar::new(
                        "gate-direct-edit-bar",
                        InfoBarSeverity::Informational,
                        "",
                        tr("Editing in your editor. Save the file, then select Apply."),
                    )
                    .closable(false)
                    .available_width(bar_w)
                    .action(
                        tr("Apply"),
                        cx.listener(|this, _, window, cx| this.apply_direct_edit(window, cx)),
                    )
                    .secondary_action(
                        tr("Cancel"),
                        cx.listener(|this, _, _, cx| this.cancel_direct_edit(cx)),
                    ),
                )
            })
            .children((!self.is_off()).then(|| self.render_result(bar_w, cx)).flatten())
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .flex_wrap()
                    .gap(px(10.0))
                    .when(self.loaded && !hidden_by_lock, |row| row.child(body(status_line).text_color(t.text_primary)))
                    .when(paused, |row| {
                        row.child(
                            caption(tr("Paused while BetterRecall is locked"))
                                .text_color(t.system_caution),
                        )
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(
                        FluentButton::new("gate-open-editor")
                            .label(tr("Open editor"))
                            .accent()
                            .disabled(blocked)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let agent = this.agent.clone();
                                cx.defer(move |cx| crate::views::gate_editor::open(agent, None, cx));
                            })),
                    )
                    .child(
                        FluentButton::new("gate-import")
                            .label(tr("Import"))
                            .disabled(blocked)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_import(window, cx);
                            })),
                    )
                    .child(
                        FluentButton::new("gate-export")
                            .label(tr("Export"))
                            .disabled(blocked)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_export(window, cx);
                            })),
                    )
                    .child(
                        FluentButton::new("gate-direct-edit")
                            .label(tr(crate::platform::shell::edit_in_label()))
                            .disabled(blocked)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.begin_direct_edit(cx);
                            })),
                    )
                    .child(
                        FluentButton::new("gate-refresh")
                            .label(tr("Refresh"))
                            .disabled(blocked)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reload(cx);
                            })),
                    ),
            )
            .when((self.loaded || hidden_by_lock) && rules_els.is_empty(), |col| {
                col.child(
                    body(if hidden_by_lock {
                        tr("Unlock BetterRecall to see your rules.")
                    } else {
                        tr("No rules yet. Open the editor to add one.")
                    })
                        .text_color(t.text_secondary)
                        .py(px(8.0)),
                )
            })
            .when(!rules_els.is_empty(), |col| {
                col.child(v_flex().w_full().gap(px(6.0)).children(rules_els))
            })
    }
}

fn replaced_rules(old: &str, new: &str) -> Vec<(String, String)> {
    let text = |s: String| s.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
    let parts = |toml: &str| -> Option<Vec<(String, String, bool)>> {
        let doc = toml.parse::<toml_edit::DocumentMut>().ok()?;
        let name = |t: &dyn toml_edit::TableLike| t.get("name").and_then(|n| n.as_str()).unwrap_or_default().trim().to_string();
        let mut out = Vec::new();
        for (key, item) in doc.iter() {
            match item {
                toml_edit::Item::ArrayOfTables(a) if key == "rule" => {
                    for t in a.iter() {
                        let mut one = toml_edit::DocumentMut::new();
                        one.insert("rule", toml_edit::Item::Table(t.clone()));
                        out.push((name(t), text(one.to_string()), true));
                    }
                }
                toml_edit::Item::Value(toml_edit::Value::Array(a)) if key == "rule" => {
                    out.extend(a.iter().filter_map(|v| v.as_inline_table()).map(|t| (name(t), text(t.to_string()), true)));
                }
                _ if key == "version" => {}
                _ => match item.as_table_like() {
                    Some(t) => out.extend(t.iter().map(|(k, v)| (format!("[{key}] {k}"), text(v.to_string()).trim().to_string(), false))),
                    None => out.push((key.to_string(), text(item.to_string()).trim().to_string(), false)),
                },
            }
        }
        Some(out)
    };
    let (Some(old), Some(new)) = (parts(old), parts(new)) else {
        return Vec::new();
    };
    let mut lines: Vec<(String, String)> = old
        .iter()
        .filter_map(|(name, text, _)| match new.iter().find(|(n, _, _)| n == name) {
            None => Some((name.clone(), tr("Removed").to_string())),
            Some((_, t, _)) if t != text => Some((name.clone(), tr("Updated").to_string())),
            Some(_) => None,
        })
        .collect();
    if !lines.is_empty() {
        let added = new.iter().filter(|(n, _, rule)| *rule && !old.iter().any(|(o, _, _)| o == n));
        lines.extend(added.map(|(n, _, _)| (n.clone(), tr("Added").to_string())));
    }
    lines.into_iter().map(|(n, what)| (br_contracts::gate_names::gate_name_shown(&n), what)).collect()
}

fn review_lines(message: &str) -> Vec<(String, String)> {
    message
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let rule = parts.next()?.to_string();
            let kind = parts.next()?;
            let detail = parts.next().unwrap_or("");
            let what = match kind {
                "powershell-file" => trf("Runs the PowerShell script {0}", &[&detail]),
                "powershell" if detail.is_empty() => tr("Runs a PowerShell command").to_string(),
                "powershell" => trf("Runs the PowerShell command {0}", &[&detail]),
                "program" => trf("Runs the program {0}", &[&detail]),
                "pipe" => trf("Sends a message to the pipe {0}", &[&detail]),
                "pipe-unpinned" => trf("Sends a message to the pipe {0}, owned by any program", &[&detail]),
                "write" => trf("Writes to the file {0}", &[&detail]),
                "http" => trf("Sends data to {0}", &[&detail]),
                "http-dynamic" => trf("Sends data to an address built when it runs: {0}", &[&detail]),
                "webhook" => trf("Sends a webhook to {0}", &[&detail]),
                "webhook-dynamic" => trf("Sends a webhook to an address built when it runs: {0}", &[&detail]),
                "home-assistant" => trf("Calls the Home Assistant service {0}", &[&detail]),
                "screenshot" if detail.is_empty() => tr("Takes a screenshot").to_string(),
                "screenshot" => trf("Takes a screenshot of {0}", &[&detail]),
                "reply" => trf("Sends screenshot {0} back to the program that ran the rule", &[&detail]),
                "outside" => tr("Other programs can run this rule").to_string(),
                "mcp" => tr("AI assistants (MCP) can run this rule without asking").to_string(),
                "while-locked" => tr("Runs while BetterRecall is locked").to_string(),
                _ => detail.to_string(),
            };
            Some((rule, what))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_rule_for_sound_only_never_runs_in_lite_s26_e12() {
        let _why = br_testwhy::why!("sweep 26 E12: a rule on captures of the kind audio had no note in Lite, where no sound is recorded; the kind is part of the trigger text and counts like a transcript");
        assert!(super::needs_full("capture kind=audio") && super::needs_full("capture app=x kind=Audio text"));
        assert!(!super::needs_full("capture kind=screen") && !super::needs_full("capture app=x"));
        let mut g = crate::views::gate_editor::graph::RuleGraph::new_named("r");
        g.trigger.clear();
        g.set_trigger("capture", Some("{ kind = \"audio\" }".parse().unwrap()));
        assert!(super::needs_full(&g.trigger_text()), "the editor shows the same note");
    }

    #[test]
    fn an_import_names_the_rules_it_replaces() {
        let _why = br_testwhy::why!("B5: Import on the Recall Gate page replaced every saved rule without a word, 7 rules became 3; the page lists the rules that go or change and asks first");
        let rule = |name: &str, text: &str| format!("[[rule]]\nname = \"{name}\"\ntrigger = {{ manual = true }}\nstep = [{{ notify = {{ text = \"{text}\" }} }}]\n\n");
        let old = format!("version = 1\n\n{}{}{}", rule("a", "x"), rule("b", "x"), rule("c", "x"));
        let lines = |new: &str| super::replaced_rules(&old, new);
        let row = |name: &str, what: &str| (name.to_string(), what.to_string());
        assert_eq!(lines(&format!("version = 1\n{}{}", rule("d", "x"), rule("b", "y"))), [row("a", "Removed"), row("b", "Updated"), row("c", "Removed"), row("d", "Added")]);
        assert_eq!(lines("version = 1\n").len(), 3);
        assert!(lines(&old).is_empty() && lines(&format!("{old}{}", rule("d", "x"))).is_empty(), "nothing is lost");
        assert!(lines("not toml [").is_empty(), "the agent names the error");
        let tables = |extra: &str, msg: &str, vars: &str| {
            format!("version = 1\n{vars}\n[[rule]]\nname = \"a\"\n[rule.trigger]\nmanual = true\n{extra}\n[[rule.step]]\nnotify = {{ text = \"{msg}\" }}\n")
        };
        let vars = "[limits]\nactions_per_minute = 5\n[vars]\nlast = \"\"\nn = 1\n";
        let base = tables("", "x", vars);
        let changed = |new: String| super::replaced_rules(&base, &new);
        assert_eq!(changed(tables("", "y", vars)), [row("a", "Updated")], "a step in its own table");
        assert_eq!(changed(tables("when = \"1 < 2\"", "x", vars)), [row("a", "Updated")], "the trigger in its own table");
        assert!(changed(base.replace("\n[[rule", "\n\n\n[[rule")).is_empty(), "blank lines are no change");
        assert_eq!(changed(tables("", "x", "[vars]\nn = 2\n")), [row("[limits] actions_per_minute", "Removed"), row("[vars] last", "Removed"), row("[vars] n", "Updated")]);
        assert!(super::replaced_rules("", &old).is_empty() && super::replaced_rules("version = 1\n", &old).is_empty());
    }

    #[test]
    fn a_rule_name_cannot_fake_a_row_in_the_import_question() {
        let _why = br_testwhy::why!("review W4 of 0.7.1: the import question showed names as they are in the file, so line breaks or text direction characters in a name could fake another row; every name is one short line of visible characters");
        let rule = |name: &str, text: &str| format!("[[rule]]\nname = \"{name}\"\ntrigger = {{ manual = true }}\nstep = [{{ notify = {{ text = \"{text}\" }} }}]\n");
        let long = "n".repeat(200);
        let old = format!("version = 1\n{}{}", rule("gone\\nb\\tUpdated", "x"), rule("b\\u202Ec", "x"));
        let new = format!("version = 1\n{}{}", rule("b\\u202Ec", "y"), rule(&format!("new\\r\\n\\u2028{long}"), "x"));
        let lines = super::replaced_rules(&old, &new);
        assert_eq!(lines[0], ("gone b Updated".to_string(), "Removed".to_string()));
        assert_eq!(lines[1], ("b[U+202E]c".to_string(), "Updated".to_string()));
        assert_eq!((lines[2].0.chars().count(), lines[2].1.as_str()), (60, "Added"));
        assert!(lines[2].0.starts_with("new nnn") && lines[2].0.ends_with('\u{2026}'));
    }

    #[test]
    fn run_times_are_read_as_milliseconds() {
        let _why = br_testwhy::why!("B12: the agent sends run times in milliseconds and the page read seconds, so every run was 'just now' and History showed the year 58946");
        let now = chrono::DateTime::from_timestamp(1_798_000_000, 0).unwrap();
        let two_hours_ago = (now - chrono::Duration::hours(2)).timestamp_millis();
        assert_eq!(super::format_unix_relative(two_hours_ago, now), super::format_relative_time(now - chrono::Duration::hours(2), now));
        assert_ne!(super::format_unix_relative(two_hours_ago, now), super::format_unix_relative(now.timestamp_millis(), now));
        assert!(super::format_unix_datetime(two_hours_ago).contains("2026"));
    }

    #[test]
    fn notice_ids_pass_the_agent_validator() {
        let _why = br_testwhy::why!("S18-4-01: notice id gate-locked failed ui.noticesHidden validation, so OK never stuck and Turn off never cleared ipc.workWhileLocked; ids are alphanumeric now");
        let ids = [
            super::NOTICE_GATE_LOCKED,
            "embPrecision",
            crate::views::shell::NOTICE_CAPTURE_BORDER,
        ];
        let mut s = br_contracts::settings::Settings::default();
        s.ui.notices_hidden = ids.join(",");
        assert_eq!(None, br_contracts::validate_settings(&s), "{}", s.ui.notices_hidden);
    }
}

#[cfg(test)]
mod lite_rule_tests {
    use super::needs_full;

    #[test]
    fn rules_that_never_run_in_lite_are_found_g1() {
        let _why = br_testwhy::why!("G1: rules on speech or on names were saved in Lite without a word and never ran; the page marks them, while email, phone and card rules work in Lite and stay unmarked");
        for t in ["transcript", "transcript source=mic", "capture entity=person", "capture entity=person,address app=x"] {
            assert!(needs_full(t), "{t}");
        }
        for t in ["capture", "capture entity=email", "capture entity=person,phone text", "capture entity=card app=x", "capture app=x entity=person", "schedule every 5m", "file transcript"] {
            assert!(!needs_full(t), "{t}");
        }
    }
}

#[cfg(test)]
mod kept_text_tests {
    use super::text_to_keep;

    #[test]
    fn lock_keeps_only_changed_rule_text_h7() {
        let _why = br_testwhy::why!("s21 H7: a lock wiped the text typed in Edit rules without a word; changed text is kept in memory and comes back with its base");
        let base = "hash".to_string();
        assert_eq!(text_to_keep(true, "a = 1", "a = 0", Some(&base)), Some(("a = 1".to_string(), Some(base.clone()))));
        assert_eq!(text_to_keep(true, "a = 0", "a = 0", Some(&base)), None);
        assert_eq!(text_to_keep(false, "a = 1", "a = 0", Some(&base)), None);
    }
}
