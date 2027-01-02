// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Saving, presence and passphrase changes.

use super::*;

impl SettingsShellView {
    pub(super) fn create_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let made: Arc<Mutex<Option<String>>> = Arc::default();
        let call: PresenceCall = {
            let made = made.clone();
            Arc::new(move |agent| {
                *made.lock().unwrap_or_else(|e| e.into_inner()) = Some(agent.recovery_create()?);
                Ok(())
            })
        };
        self.run_recovery(RecoveryOp::Create(made), call, window, cx);
    }

    pub(super) fn remove_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_recovery(RecoveryOp::Remove, Arc::new(|agent| agent.recovery_remove()), window, cx);
    }

    // PRIVACY: the recovery code opens the history without the password, so a new one and its removal need Windows Hello or the password.
    fn run_recovery(&mut self, op: RecoveryOp, call: PresenceCall, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_busy || self.outside_pending.is_some() || self.outside_answering.is_some() {
            return;
        }
        self.agent_busy = true;
        self.recovery_op = Some(op);
        PresencePrompt::call_with_presence(
            |v: &mut Self| &mut v.outside_presence,
            self.agent.clone(),
            call,
            Self::outside_presence_done,
            window,
            cx,
        );
        cx.notify();
    }

    pub(super) fn recovery_done(&mut self, op: RecoveryOp, res: Result<(), String>) {
        self.agent_busy = false;
        match (res, op) {
            (Err(e), _) if e == tr(PRESENCE_CANCEL_TEXT) => {
                self.save_bar = Some((InfoBarSeverity::Error, tr(RECOVERY_CANCEL_TEXT).to_string()));
            }
            (Err(e), _) => self.save_bar = Some((InfoBarSeverity::Error, e)),
            (Ok(()), RecoveryOp::Remove) => self.recovery_set = Some(false),
            (Ok(()), RecoveryOp::Create(made)) => {
                self.recovery_set = Some(true);
                let code = made.lock().unwrap_or_else(|e| e.into_inner()).take();
                match code {
                    Some(code) if !self.agent.status().locked => self.dialog = Some(SettingsDialog::RecoveryShow { code }),
                    _ => self.save_bar = Some((InfoBarSeverity::Warning, tr(RECOVERY_LOST_TEXT).to_string())),
                }
            }
        }
    }

    pub(super) fn render_recovery_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let set = self.recovery_set == Some(true);
        let unknown = self.recovery_set.is_none();
        let locked = self.agent.status().locked;
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header("Recovery code", RECOVERY_CARD_TEXT, t))
                    .child(
                        caption(match (locked, self.recovery_set) {
                            (true, _) => tr(LOCKED_SECURITY_TEXT),
                            (false, Some(true)) => tr("A recovery code is set."),
                            (false, Some(false)) => tr("No recovery code is set."),
                            (false, None) if self.recovery_read => tr("A file of your history is in use. Try again."),
                            (false, None) => "",
                        })
                        .text_color(t.text_secondary),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                FluentButton::new("settings-recovery-create")
                                    .label(if set { tr("Replace") } else { tr("Create a recovery code") })
                                    .disabled(self.agent_busy || locked || unknown)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if set {
                                            this.dialog = Some(SettingsDialog::RecoveryReplace);
                                            cx.notify();
                                        } else {
                                            this.create_recovery(window, cx);
                                        }
                                    })),
                            )
                            .when(set, |row| {
                                row.child(
                                    FluentButton::new("settings-recovery-remove")
                                        .label(tr("Remove"))
                                        .disabled(self.agent_busy || locked)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.dialog =
                                                Some(SettingsDialog::RecoveryRemove { error: None });
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn run_agent_call<T: Send + 'static>(
        &mut self,
        call: impl FnOnce(&dyn AgentApi) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_busy {
            return;
        }
        self.agent_busy = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { call(agent.as_ref()) }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.agent_busy = false;
                done(this, res, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_on_unlock(&mut self, f: SettingsChangedCallback) {
        self.on_unlock = Some(f);
    }

    pub(super) fn save_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.agent_busy {
            self.add_typed_entries(window, cx);
        }
        self.save_changes_inner(true, window, cx);
    }

    pub(super) fn save_changes_inner(
        &mut self,
        allow_presence_retry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_busy {
            return;
        }
        self.save_locked = false;
        if self.editor.changed_keys().is_empty() {
            return;
        }
        if !self.editor.validate_all_changed() {
            let mut other_groups: Vec<&'static str> = Vec::new();
            for key in self.editor.errors.keys() {
                if let Some(d) = find_descriptor(key)
                    && !crate::views::settings_schema::on_page(d, &self.active_group)
                {
                    let label = group_label(d.group);
                    if !other_groups.contains(&label) {
                        other_groups.push(label);
                    }
                }
            }
            let wrong: Vec<String> = self.editor.errors.keys().map(|k| k.to_string()).collect();
            for key in &wrong {
                self.hardware.open_for(key);
            }
            let msg = if other_groups.is_empty() {
                tr("Some values are not valid. Fix the highlighted settings.").to_string()
            } else {
                trf(
                    "Some values are not valid in: {0}.",
                    &[&other_groups.join(", ")],
                )
            };
            self.save_bar = Some((InfoBarSeverity::Error, msg));
            self.reembed_confirmed = None;
            self.filter_model = FilterModel::Unknown;
            cx.notify();
            return;
        }

        let model = self.editor.working.ai.model.trim().to_string();
        if self.cloud_model_needs_consent(&model) {
            self.dialog = Some(SettingsDialog::ConfirmCloudModel { model, save: true });
            cx.notify();
            return;
        }
        if br_contracts::AiDefaults::is_local(&self.editor.working.ai) {
            self.remember_where_model_runs();
        }

        let to_family = self.editor.working.inference.embedding_model.clone();
        let family_switch = crate::views::engine_choice::switch_needs_reembed(
            &self.editor.original.inference.embedding_model,
            &to_family,
        );
        if family_switch && self.reembed_confirmed.as_deref() != Some(to_family.as_str()) {
            let fam = to_family.clone();
            self.run_agent_call(
                move |agent| agent.embedding_switch_estimate(&fam),
                move |this, res, _window, cx| {
                    let est = res.ok().flatten();
                    this.dialog = Some(SettingsDialog::ConfirmReembed {
                        family: to_family,
                        captures: est.as_ref().map(|e| e.captures),
                        eta_s: est.as_ref().map(|e| e.eta_s),
                    });
                    cx.notify();
                },
                window,
                cx,
            );
            return;
        }
        let filter_asked =
            crate::views::engine_choice::filter_model_asked(&self.editor.original, &self.editor.working);
        if filter_asked && self.filter_model == FilterModel::Unknown {
            self.run_agent_call(
                |agent| agent.models_list(),
                move |this, list, window, cx| {
                    match crate::views::engine_choice::filter_model_to_fetch(&list) {
                        Some(bytes) => this.dialog = Some(SettingsDialog::ConfirmFilterModel { bytes }),
                        None => {
                            this.filter_model = FilterModel::Ready;
                            this.save_changes_inner(allow_presence_retry, window, cx);
                        }
                    }
                    cx.notify();
                },
                window,
                cx,
            );
            return;
        }
        let level_later = (filter_asked && self.filter_model == FilterModel::Fetch)
            .then(|| self.editor.working.privacy.nsfw_level.clone());
        let theme_changed = self.editor.original.ui.theme != self.editor.working.ui.theme
            || self.editor.original.ui.catppuccin_accent != self.editor.working.ui.catppuccin_accent;
        let mut working = self.editor.working.clone();
        if level_later.is_some() {
            working.privacy.nsfw_filter = self.editor.original.privacy.nsfw_filter;
            working.privacy.nsfw_level = self.editor.original.privacy.nsfw_level.clone();
        }
        let ocr_download_needed = download_target_after_save(&self.editor.original, &working);
        self.sent = Some(self.editor.clone());
        let visit = self.visit.ticket();
        self.run_agent_call(
            move |agent| agent.apply_settings(working),
            move |this, res, window, cx| {
                let saved = res.is_ok();
                let allow_presence_retry = allow_presence_retry && visit.is_open();
                this.finish_save(
                    res,
                    theme_changed,
                    ocr_download_needed,
                    allow_presence_retry,
                    window,
                    cx,
                );
                if saved {
                    this.reembed_confirmed = None;
                    this.filter_model = FilterModel::Unknown;
                    if let Some(level) = level_later {
                        let now = this.agent.settings();
                        let chosen_at = br_contracts::nsfw::filter_state(&now.privacy);
                        let target = br_contracts::nsfw::download_then_level(&level, chosen_at);
                        this.models_view.update(cx, |v, cx| {
                            v.drop_level_downloads(None);
                            v.execute_download(&target, cx);
                        });
                        this.save_bar = Some((
                            InfoBarSeverity::Informational,
                            tr(crate::views::engine_choice::NSFW_DOWNLOAD_SAVED).to_string(),
                        ));
                    }
                }
                if saved && family_switch {
                    let agent = this.agent.clone();
                    cx.background_spawn(async move {
                        let _ = agent.reindex_start();
                    })
                    .detach();
                }
            },
            window,
            cx,
        );
    }

    pub(super) fn finish_save(
        &mut self,
        res: Result<crate::mock::Settings, crate::mock::AgentError>,
        theme_changed: bool,
        ocr_download_needed: Option<&'static str>,
        allow_presence_retry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sent = self.sent.take();
        if res.is_err() {
            self.rebase_on(self.agent.settings(), window, cx);
        }
        match res {
            Ok(_) => {
                let saved = self.agent.settings();
                self.drop_older_level_choice(&saved, cx);
                let new_theme = saved.ui.clone();
                let done_text = saved_text(&self.editor.original, &saved);
                let builds = ["inference.embeddingPrecision", "inference.nerPrecision", "ocr.precision"];
                let build = builds.into_iter().find(|k| get_string(&self.editor.original, k) != get_string(&saved, k));
                let sent = sent.unwrap_or_else(|| self.editor.clone());
                let pending = self.editor.load_saved(saved, sent);
                self.sync_inputs_skipping(&pending, None, window, cx);
                self.load_perf_state(window, cx);
                self.ai_status = self.agent.ai_status();
                self.pw_status = self.agent.password_status();
                if theme_changed {
                    theme::apply_theme_setting(&new_theme.theme, &new_theme.catppuccin_accent, cx);
                }
                crate::i18n::apply_language_setting(&new_theme.language, cx);
                crate::motion::apply_setting(&new_theme.motion, cx);
                if let Some(key) = build {
                    self.models_view.update(cx, |v, cx| v.precision_saved(key, cx));
                }
                if let Some(target) = ocr_download_needed {
                    self.models_view
                        .update(cx, |v, cx| v.execute_download(target, cx));
                }
                (self.on_settings_changed)(window, cx);
                self.save_bar = Some((InfoBarSeverity::Success, done_text.to_string()));
            }
            Err(err) if allow_presence_retry && AgentErrors::is_presence_required(&err.message) => {
                self.ask_presence(window, cx);
            }
            Err(err) if is_passphrase_missing(&err.message) => {
                self.open_new_passphrase(true, window, cx);
            }
            Err(err) if is_passphrase_needed(&err.message) => {
                self.dialog = Some(SettingsDialog::PassphrasePrompt { error: None });
                self.passphrase_input.update(cx, |i, cx| {
                    i.set_value(String::new(), window, cx);
                    i.set_placeholder(tr("Passphrase"), window, cx);
                    i.focus(window, cx);
                });
            }
            Err(err) => {
                self.reembed_confirmed = None;
                self.filter_model = FilterModel::Unknown;
                self.save_locked = is_store_locked(&err);
                if let Some(bad) = self.editor.note_agent_error(&err.message) {
                    self.hardware.open_for(bad);
                    let msg = match find_descriptor(bad) {
                        Some(d) if !crate::views::settings_schema::on_page(d, &self.active_group) => {
                            trf("Some values are not valid in: {0}.", &[&group_label(d.group)])
                        }
                        _ => tr("Some values are not valid. Fix the highlighted settings.").to_string(),
                    };
                    self.save_bar = Some((InfoBarSeverity::Error, msg));
                } else {
                    self.save_bar = Some((
                        InfoBarSeverity::Error,
                        friendly_error_text(err.kind, Some(&err.message)),
                    ));
                }
            }
        }
        cx.notify();
    }

    pub(super) fn ask_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match decide_presence_start(self.agent.as_ref()) {
            PresenceStart::NeedsPassword => self.ask_presence_password(window, cx),
            PresenceStart::RunHello => {
                let visit = self.visit.ticket();
                let cancel_text = presence_texts(self.new_passphrase.is_some()).1;
                self.run_agent_call(
                    {
                        let visit = visit.clone();
                        move |agent| agent.confirm_presence_until(None, visit.cancel_token())
                    },
                    move |this, confirm_res, window, cx| {
                        if !visit.is_open() {
                            this.reembed_confirmed = None;
                            this.filter_model = FilterModel::Unknown;
                            this.save_bar = Some((
                                InfoBarSeverity::Warning,
                                tr(cancel_text).to_string(),
                            ));
                            return;
                        }
                        let password_set = this.agent.password_status().set;
                        let for_save = this.new_passphrase.as_ref().map(|(_, for_save)| *for_save);
                        match classify_hello_presence(confirm_res, password_set) {
                            HelloPresenceOutcome::Cancelled(_) if password_after_hello(for_save, password_set) => {
                                this.ask_presence_password(window, cx);
                            }
                            HelloPresenceOutcome::Confirmed => this.presence_confirmed(window, cx),
                            HelloPresenceOutcome::FallbackToPassword => {
                                this.ask_presence_password(window, cx);
                            }
                            HelloPresenceOutcome::Cancelled(detail) => {
                                this.new_passphrase = None;
                                this.reembed_confirmed = None;
                                this.filter_model = FilterModel::Unknown;
                                this.save_bar = Some((
                                    InfoBarSeverity::Warning,
                                    detail.unwrap_or_else(|| tr(cancel_text).to_string()),
                                ));
                            }
                        }
                    },
                    window,
                    cx,
                );
            }
        }
    }

    pub(super) fn ask_presence_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.passphrase_input.update(cx, |i, cx| {
            i.set_value(String::new(), window, cx);
            i.set_placeholder(tr("Unlock password"), window, cx);
            i.focus(window, cx);
        });
        self.dialog = Some(SettingsDialog::PresencePrompt { error: None });
    }

    pub(super) fn presence_confirmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.new_passphrase.take() {
            Some((pass, for_save)) => self.set_key_passphrase(pass, for_save, false, window, cx),
            None => self.save_changes_inner(false, window, cx),
        }
    }

    pub(super) fn open_new_passphrase(&mut self, for_save: bool, window: &mut Window, cx: &mut Context<Self>) {
        for input in [&self.pw_new_input, &self.pw_again_input] {
            input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        }
        self.set_new_secret_hints(true, window, cx);
        self.dialog = Some(SettingsDialog::PassphraseRescue { for_save, error: None });
        self.pw_new_input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    pub(super) fn submit_new_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(SettingsDialog::PasswordSet { is_change, .. }) = self.dialog else { return };
        if self.agent_busy {
            return;
        }
        let cur = self.pw_current_input.read(cx).value().to_string();
        let next = self.pw_new_input.read(cx).value().to_string();
        let again = self.pw_again_input.read(cx).value().to_string();
        for input in [&self.pw_current_input, &self.pw_new_input, &self.pw_again_input] {
            input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        }
        if let Some(problem) = crate::views::unlock::new_password_problem(&next, &again) {
            self.dialog = Some(SettingsDialog::PasswordSet { is_change, error: Some(tr(problem).to_string()) });
            let first = if is_change { &self.pw_current_input } else { &self.pw_new_input };
            first.update(cx, |i, cx| i.focus(window, cx));
            cx.notify();
            return;
        }
        let ticket = self.dialog_epoch.ticket();
        self.run_agent_call(
            move |agent| agent.password_set(is_change.then_some(cur.as_str()), &next),
            move |this, res, _window, _cx| match res {
                Ok(()) => {
                    this.dialog_done(&ticket);
                    this.pw_status = this.agent.password_status();
                }
                Err(err) => this.dialog_failed(
                    &ticket,
                    SettingsDialog::PasswordSet { is_change, error: Some(err.message) },
                ),
            },
            window,
            cx,
        );
    }

    pub(super) fn submit_new_passphrase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(SettingsDialog::PassphraseRescue { for_save, .. }) = self.dialog else { return };
        if self.agent_busy {
            return;
        }
        let next = Zeroizing::new(self.pw_new_input.read(cx).value().to_string());
        let again = Zeroizing::new(self.pw_again_input.read(cx).value().to_string());
        let err = if next != again {
            Some(tr("The passphrases do not match."))
        } else if next.chars().count() < 8 {
            Some(tr("A new passphrase must be 8 to 1024 characters."))
        } else {
            None
        };
        if let Some(e) = err {
            self.dialog = Some(SettingsDialog::PassphraseRescue { for_save, error: Some(e.to_string()) });
            cx.notify();
            return;
        }
        for input in [&self.pw_new_input, &self.pw_again_input] {
            input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        }
        self.set_key_passphrase(next, for_save, true, window, cx);
    }

    pub(super) fn set_key_passphrase(
        &mut self,
        pass: Zeroizing<String>,
        for_save: bool,
        allow_presence_retry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ticket = self.dialog_epoch.ticket();
        let visit = self.visit.ticket();
        self.run_agent_call(
            move |agent| {
                let res = agent.passphrase_rescue(&pass);
                if res.is_ok() {
                    let _ = agent.refresh_settings();
                }
                (res, pass)
            },
            move |this, (res, pass), window, cx| match res {
                Ok(()) => {
                    let still_open = ticket.is_open();
                    this.dialog_done(&ticket);
                    if !still_open {
                        this.reload_from_agent(window, cx);
                        return;
                    }
                    this.save_bar = Some((
                        InfoBarSeverity::Success,
                        tr("Your data key is now protected by the passphrase.").to_string(),
                    ));
                    if for_save && visit.is_open() {
                        this.rebase_on(this.agent.settings(), window, cx);
                        this.save_changes_inner(true, window, cx);
                    } else {
                        this.reload_from_agent(window, cx);
                    }
                }
                Err(err)
                    if allow_presence_retry
                        && ticket.is_open()
                        && AgentErrors::is_presence_required(&err.message) =>
                {
                    this.dialog = None;
                    this.new_passphrase = Some((pass, for_save));
                    this.ask_presence(window, cx);
                }
                Err(err) => this.dialog_failed(
                    &ticket,
                    SettingsDialog::PassphraseRescue {
                        for_save,
                        error: Some(friendly_error_text(err.kind, Some(&err.message))),
                    },
                ),
            },
            window,
            cx,
        );
    }

    pub(super) fn discard_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.discard();
        self.reembed_confirmed = None;
        self.filter_model = FilterModel::Unknown;
        self.save_bar = None;
        self.open_dropdown = None;
        self.clear_typed_entries(window, cx);
        self.sync_inputs_from_working(window, cx);
        cx.notify();
    }
}
