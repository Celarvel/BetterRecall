// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Dropdowns and dialogs of the settings.

use super::*;

impl SettingsShellView {
    pub(super) fn dropdown_nav_keys(&self, key: &'static str) -> (usize, Option<usize>) {
        self.dropdown_entries(key)
            .map_or((0, None), |(_, values, idx, _)| (values.len(), Some(idx)))
    }

    pub(super) fn dropdown_key(&mut self, key: &'static str, nav: DropdownNav, cx: &mut Context<Self>) {
        let Some((_, values, _, _)) = self.dropdown_entries(key) else {
            return;
        };
        match nav {
            DropdownNav::Open(hi) => {
                self.open_dropdown = Some(key);
                self.dropdown_hi = hi;
            }
            DropdownNav::Move(i) => {
                if self.open_dropdown != Some(key) {
                    return;
                }
                self.dropdown_hi = Some(i);
            }
            DropdownNav::Pick(i) => {
                if let Some(val) = values.get(i).cloned() {
                    self.pick_dropdown(key, val);
                }
            }
            DropdownNav::Close => {
                if self.open_dropdown != Some(key) {
                    return;
                }
                self.open_dropdown = None;
                self.dropdown_hi = None;
            }
            DropdownNav::Ignore => return,
        }
        cx.notify();
    }

    pub(super) fn pick_dropdown(&mut self, key: &'static str, val: String) {
        if key == LOCAL_MODEL_KEY && self.cloud_model_needs_consent(&val) {
            self.dialog = Some(SettingsDialog::ConfirmCloudModel { model: val, save: false });
        } else if key == LOCAL_MODEL_KEY {
            self.pick_local_model(&val);
        } else if key == "ocr.engine" {
            if let Some(pick) = OcrEngineChoice::from_value(&val) {
                self.editor.set_ocr_engine(pick.value());
            }
        } else if key == "ai.provider" && provider_ends_guarantee(&self.editor.original, &self.editor.working, &val) {
            self.dialog = Some(SettingsDialog::ConfirmCloudProvider { provider: val });
        } else {
            self.editor.set_choice(key, val);
        }
        self.open_dropdown = None;
        self.dropdown_hi = None;
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn dropdown_entries(
        &self,
        key: &'static str,
    ) -> Option<(Vec<SharedString>, Vec<String>, usize, f32)> {
        if key == LOCAL_MODEL_KEY {
            return self.local_model_entries();
        }
        let d = find_descriptor(key)?;
        Some(
            if d.kind == SettingKind::Adapter {
                let mut vals = vec!["auto".to_string()];
                let mut labels = vec![SharedString::new_static(tr("Automatic"))];
                for gpu in &self.gpu_adapters {
                    vals.push(gpu.clone());
                    labels.push(gpu.clone().into());
                }
                let cur = get_string(&self.editor.working, key);
                let idx = vals
                    .iter()
                    .position(|v| v.eq_ignore_ascii_case(&cur))
                    .unwrap_or(0);
                (labels, vals, idx, 260.0)
            } else if key == "ocr.engine" {
                let cur = OcrEngineChoice::from_settings(&self.editor.working);
                let labels: Vec<SharedString> = OcrEngineChoice::ALL
                    .iter()
                    .map(|c| SharedString::new_static(c.label(&self.editor.working)))
                    .collect();
                let vals: Vec<String> = OcrEngineChoice::ALL
                    .iter()
                    .map(|c| c.value().to_string())
                    .collect();
                let idx = OcrEngineChoice::ALL
                    .iter()
                    .position(|c| *c == cur)
                    .unwrap_or(0);
                (labels, vals, idx, 180.0)
            } else {
                let shown = self.displayed_settings(key);
                let cur = if d.kind == SettingKind::IntChoice {
                    get_int(shown, key).to_string()
                } else {
                    get_string(shown, key)
                };
                let cur = shown_choice(key, &cur, self.pw_status.hello_available);
                let ctx = self.offer_ctx();
                let offered: Vec<_> = d
                    .choices
                    .iter()
                    .filter(|c| choice_offered(key, c.value, &cur, &ctx))
                    .collect();
                let labels: Vec<SharedString> = offered
                    .iter()
                    .map(|c| crate::views::settings_schema::choice_label(key, c).into())
                    .collect();
                let vals: Vec<String> = offered.iter().map(|c| c.value.to_string()).collect();
                let idx = vals.iter().position(|v| v == &cur).unwrap_or(0);
                (labels, vals, idx, 180.0)
            },
        )
    }

    pub(super) fn render_active_dropdown_overlay(
        &self,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = self.open_dropdown?;
        let (items, values, selected_idx, min_w) = self.dropdown_entries(key)?;
        let anchor = self.combo_bounds.borrow().get(key).copied();
        let min_w = anchor.map_or(min_w, |b| min_w.max(f32::from(b.size.width)));
        let weak = cx.entity().downgrade();
        let popup = render_dropdown_popup(
            "settings-combo-popup",
            &items,
            selected_idx,
            self.dropdown_hi,
            min_w,
            t,
            move |idx, _window, cx| {
                if let Some(val) = values.get(idx).cloned() {
                    let _ = weak.update(cx, |this, cx| {
                        this.pick_dropdown(key, val);
                        cx.notify();
                    });
                }
            },
        );

        Some(crate::fluent::controls::render_popup_layer(
            "settings-combo-backdrop",
            anchor,
            match anchor.filter(|_| self.active_group == "performance") {
                Some(at) => crate::fluent::controls::below_anchor_end(at, COMBO_POPUP_GAP, popup),
                None => crate::fluent::controls::below_anchor(anchor, COMBO_POPUP_GAP, popup),
            },
            cx.listener(|this, _, _, cx| {
                this.open_dropdown = None;
                cx.notify();
            }),
        ))
    }

    pub(super) fn combo_bounds_probe(&self, key: &'static str) -> impl IntoElement {
        let map = self.combo_bounds.clone();
        gpui::canvas(
            move |bounds, _, _| {
                map.borrow_mut().insert(key, bounds);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    pub(super) fn turn_on_dialog(&self, w: TurnOnWarning, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let (key, value) = (w.key(), w.value());
        let ends_guarantee = matches!(w, TurnOnWarning::Cloud { .. });
        render_turn_on_dialog(
            &w,
            t,
            cx.listener(move |this, _, _, cx| {
                this.dialog = None;
                this.editor.set_bool(key, value);
                if ends_guarantee {
                    this.cloud_model_accepted = Some(this.editor.working.ai.model.trim().to_string());
                }
                cx.notify();
            }),
            cx.listener(|this, _, _, cx| {
                this.dialog = None;
                cx.notify();
            }),
        )
    }

    pub(super) fn render_dialog(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match self.dialog.as_ref()? {
            SettingsDialog::ConfirmSwitch(w) => Some(self.turn_on_dialog(w.clone(), t, cx)),
            SettingsDialog::ConfirmCloudProvider { provider } => {
                let w = TurnOnWarning::Cloud { provider_label: provider_display_name(provider).to_string() };
                let provider = provider.clone();
                Some(render_content_dialog_scroll(
                    "settings-ai-provider-confirm",
                    w.title(),
                    body(w.message()).text_color(t.text_primary).into_any_element(),
                    tr("Switch and end guarantee"),
                    tr("Cancel"),
                    true,
                    t,
                    cx.listener(move |this, _, _, cx| {
                        this.dialog = None;
                        this.editor.set_choice("ai.provider", provider.clone());
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::ConfirmCloudModel { model, save } => {
                let save = *save;
                let w = TurnOnWarning::Cloud { provider_label: model.clone() };
                let model = model.clone();
                Some(render_content_dialog_scroll(
                    "settings-ai-model-confirm",
                    w.title(),
                    body(w.message()).text_color(t.text_primary).into_any_element(),
                    tr("Switch and end guarantee"),
                    tr("Cancel"),
                    true,
                    t,
                    cx.listener(move |this, _, window, cx| {
                        this.dialog = None;
                        this.cloud_model_accepted = Some(model.clone());
                        if save {
                            this.save_changes(window, cx);
                        } else {
                            this.pick_local_model(&model);
                        }
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::ConfirmGateEnable => Some(self.turn_on_dialog(TurnOnWarning::Gate, t, cx)),
            SettingsDialog::ConfirmShotsEnable => Some(self.turn_on_dialog(TurnOnWarning::ScreenshotsOut, t, cx)),
            SettingsDialog::ConfirmShotsNoConfirm => {
                let body_el = v_flex()
                    .gap(px(10.0))
                    .child(
                        FluentInfoBar::new(
                            "settings-shots-no-confirm-bar",
                            InfoBarSeverity::Error,
                            tr("Warning: screenshots will be sent without asking"),
                            tr("You will not see the image before it leaves BetterRecall."),
                        )
                        .closable(false)
                        .into_any_element(),
                    )
                    .child(body(tr(SHOTS_NO_CONFIRM_TEXT)).text_color(t.text_primary))
                    .into_any_element();
                Some(render_content_dialog(
                    "settings-shots-no-confirm",
                    tr("Send screenshots without asking?"),
                    body_el,
                    tr("Turn off confirmation"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        this.editor.set_bool("gate.screenshotsOutConfirm", false);
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::ConfirmHttpEnable => Some(self.turn_on_dialog(TurnOnWarning::Http, t, cx)),
            SettingsDialog::ConfirmWebhooksEnable => {
                Some(self.turn_on_dialog(TurnOnWarning::Webhooks, t, cx))
            }
            SettingsDialog::ConfirmHomeAssistantEnable => {
                Some(self.turn_on_dialog(TurnOnWarning::HomeAssistant, t, cx))
            }
            SettingsDialog::ConfirmLocalApiEnable => {
                Some(self.turn_on_dialog(TurnOnWarning::LocalApi, t, cx))
            }
            SettingsDialog::LocalApiTokenReplace => Some(render_content_dialog(
                "settings-local-api-replace-dlg",
                tr("Create a new API token?"),
                body(tr("Programs that use the current token stop working right away, and open event streams close."))
                    .text_color(t.text_primary)
                    .into_any_element(),
                tr("Create new token"),
                tr("Cancel"),
                true,
                false,
                t,
                cx.listener(|this, _, window, cx| {
                    this.dialog = None;
                    this.new_local_api_token(window, cx);
                    cx.notify();
                }),
                cx.listener(|this, _, _, cx| {
                    this.dialog = None;
                    cx.notify();
                }),
            )),
            SettingsDialog::LocalApiTokenShow { token } => {
                let copy = token.clone();
                let body_el = v_flex()
                    .min_w(px(460.0))
                    .gap(px(12.0))
                    .child(
                        body(tr("Copy the token now and keep it somewhere safe. BetterRecall keeps only a hash and cannot show it again."))
                            .text_color(t.text_primary),
                    )
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(10.0))
                            .rounded(px(4.0))
                            .bg(t.passive_fill(t.control_fill_secondary))
                            .child(body(crate::views::detail_pane::breakable(token)).text_color(t.text_primary)),
                    )
                    .child(
                        FluentButton::new("settings-local-api-copy")
                            .label(tr("Copy"))
                            .on_click(move |_, _, _cx: &mut App| {
                                let _ = crate::platform::clipboard::copy_text_excluded(&copy);
                            }),
                    )
                    .into_any_element();
                Some(render_content_dialog(
                    "settings-local-api-token-dlg",
                    tr("Your API token"),
                    body_el,
                    tr("Done"),
                    tr("Close"),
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
            SettingsDialog::ConfirmReembed { family, captures, eta_s } => {
                let msg = crate::views::engine_choice::reembed_confirm_text(family, *captures, *eta_s);
                let family = family.clone();
                Some(render_content_dialog(
                    "settings-reembed-confirm",
                    tr(crate::views::engine_choice::REEMBED_CONFIRM_TITLE),
                    body(msg).text_color(t.text_primary).into_any_element(),
                    tr(crate::views::engine_choice::REEMBED_CONFIRM_OK),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(move |this, _, window, cx| {
                        this.dialog = None;
                        this.reembed_confirmed = Some(family.clone());
                        this.save_changes(window, cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::ConfirmFilterModel { bytes } => {
                let size = crate::views::settings_schema::format_decimal_size(*bytes);
                Some(render_content_dialog(
                    "settings-filter-model-confirm",
                    tr(crate::views::engine_choice::NSFW_DOWNLOAD_TITLE),
                    body(trf(crate::views::engine_choice::NSFW_DOWNLOAD_TEXT, &[&size]))
                        .text_color(t.text_primary)
                        .into_any_element(),
                    tr("Download"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(|this, _, window, cx| {
                        this.dialog = None;
                        this.filter_model = FilterModel::Fetch;
                        this.save_changes(window, cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::PasswordSet { is_change, error } => {
                let is_change = *is_change;
                let body_el = v_flex()
                    .min_w(px(320.0))
                    .gap(px(8.0))
                    .child(
                        body(tr(password_dialog_text(self.agent.password_status().hello_available)))
                            .text_color(t.text_primary),
                    )
                    .when(is_change, |col| {
                        col.child(caption(tr("Current password")).text_color(t.text_secondary))
                            .child(render_fluent_text_box(
                                "pw-dlg-cur",
                                &self.pw_current_input,
                                false,
                                true,
                                None,
                                window,
                                cx,
                            ))
                    })
                    .child(caption(tr("New password")).text_color(t.text_secondary))
                    .child(render_fluent_text_box(
                        "pw-dlg-new",
                        &self.pw_new_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .child(caption(tr("New password again")).text_color(t.text_secondary))
                    .child(render_fluent_text_box(
                        "pw-dlg-again",
                        &self.pw_again_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .when_some(error.clone(), |col, e| {
                        col.child(crate::fluent::controls::dialog_error(e, t))
                    })
                    .into_any_element();

                Some(render_content_dialog_async(
                    "settings-pw-set-dlg",
                    if is_change {
                        tr("Change password")
                    } else {
                        tr("Set password")
                    },
                    body_el,
                    tr("Save"),
                    tr("Cancel"),
                    false,
                    self.agent_busy,
                    t,
                    cx.listener(|this, _, window, cx| this.submit_new_password(window, cx)),
                    cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                ))
            }
            SettingsDialog::PassphrasePrompt { error } => {
                let body_el = v_flex()
                    .gap(px(8.0))
                    .min_w(px(320.0))
                    .child(
                        body(tr("Your encryption key is protected by a passphrase. Enter the passphrase to change key protection."))
                            .text_color(t.text_primary),
                    )
                    .child(render_fluent_text_box(
                        "settings-passphrase-box",
                        &self.passphrase_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .when_some(error.clone(), |col, e| {
                        col.child(crate::fluent::controls::dialog_error(e, t))
                    })
                    .into_any_element();

                Some(render_content_dialog_async(
                    "settings-passphrase-dlg",
                    tr("Enter data-key passphrase"),
                    body_el,
                    tr("Continue"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(|this, _, window, cx| this.submit_passphrase(window, cx)),
                    cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                ))
            }
            SettingsDialog::PresencePrompt { error } => Some(render_presence_password_dialog(
                "settings-presence-dlg",
                "settings-presence-box",
                presence_texts(self.new_passphrase.is_some()).0,
                &self.passphrase_input,
                error.clone(),
                t,
                cx.listener(|this, _, window, cx| this.submit_presence(window, cx)),
                cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                window,
                cx,
            )),
            SettingsDialog::PassphraseRescue { for_save, error } => {
                let for_save = *for_save;
                let body_el = v_flex()
                    .min_w(px(320.0))
                    .gap(px(8.0))
                    .child(body(tr(if for_save { NEW_PASSPHRASE_TEXT } else { RESCUE_TEXT })).text_color(t.text_primary))
                    .child(caption(tr("New passphrase")).text_color(t.text_secondary))
                    .child(render_fluent_text_box(
                        "rescue-dlg-new",
                        &self.pw_new_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .child(caption(tr("New passphrase again")).text_color(t.text_secondary))
                    .child(render_fluent_text_box(
                        "rescue-dlg-again",
                        &self.pw_again_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .when_some(error.clone(), |col, e| {
                        col.child(crate::fluent::controls::dialog_error(e, t))
                    })
                    .into_any_element();
                Some(render_content_dialog_async(
                    "settings-rescue-dlg",
                    tr("Protect with a passphrase"),
                    body_el,
                    tr("Protect"),
                    tr("Cancel"),
                    false,
                    self.agent_busy,
                    t,
                    cx.listener(|this, _, window, cx| this.submit_new_passphrase(window, cx)),
                    cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                ))
            }
            SettingsDialog::RecoveryShow { code } => {
                let copy = code.clone();
                let body_el = v_flex()
                    .min_w(px(360.0))
                    .gap(px(12.0))
                    .child(body(tr(RECOVERY_SHOW_TEXT)).text_color(t.text_primary))
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(10.0))
                            .rounded(px(4.0))
                            .bg(t.passive_fill(t.control_fill_secondary))
                            .child(subtitle(code.clone()).text_color(t.text_primary)),
                    )
                    .child(
                        FluentButton::new("settings-recovery-copy")
                            .label(tr("Copy"))
                            .on_click(move |_, _, _cx: &mut App| {
                                let _ = crate::platform::clipboard::copy_text_excluded(&copy);
                            }),
                    )
                    .into_any_element();
                Some(render_content_dialog(
                    "settings-recovery-show-dlg",
                    tr("Your recovery code"),
                    body_el,
                    tr("Done"),
                    tr("Close"),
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
            SettingsDialog::RecoveryReplace => {
                let body_el = v_flex()
                    .min_w(px(320.0))
                    .gap(px(8.0))
                    .child(
                        body(tr("Replace the recovery code? The current code stops working right away."))
                            .text_color(t.text_primary),
                    )
                    .into_any_element();
                Some(render_content_dialog_async(
                    "settings-recovery-replace-dlg",
                    tr("Replace recovery code"),
                    body_el,
                    tr("Replace"),
                    tr("Cancel"),
                    true,
                    self.agent_busy,
                    t,
                    cx.listener(|this, _, window, cx| {
                        this.dialog = None;
                        this.create_recovery(window, cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::RecoveryRemove { error } => {
                let body_el = v_flex()
                    .min_w(px(320.0))
                    .gap(px(8.0))
                    .child(
                        body(tr(recovery_remove_text(self.agent.settings().security.key_protection == "passphrase")))
                            .text_color(t.text_primary),
                    )
                    .when_some(error.clone(), |col, e| {
                        col.child(crate::fluent::controls::dialog_error(e, t))
                    })
                    .into_any_element();
                Some(render_content_dialog_async(
                    "settings-recovery-remove-dlg",
                    tr("Remove recovery code"),
                    body_el,
                    tr("Remove"),
                    tr("Cancel"),
                    true,
                    self.agent_busy,
                    t,
                    cx.listener(|this, _, window, cx| {
                        let ticket = this.dialog_epoch.ticket();
                        this.run_agent_call(
                            |agent| agent.recovery_remove(),
                            move |this, res, _window, _cx| match res {
                                Ok(()) => {
                                    this.recovery_set = Some(false);
                                    this.dialog_done(&ticket);
                                }
                                Err(err) => this.dialog_failed(
                                    &ticket,
                                    SettingsDialog::RecoveryRemove {
                                        error: Some(friendly_error_text(
                                            err.kind,
                                            Some(&err.message),
                                        )),
                                    },
                                ),
                            },
                            window,
                            cx,
                        );
                    }),
                    cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                ))
            }
            SettingsDialog::PasswordRemove { error } => {
                let body_el = v_flex()
                    .min_w(px(320.0))
                    .gap(px(8.0))
                    .child(
                        body(tr(remove_password_text(self.pw_status.hello_available)))
                            .text_color(t.text_primary),
                    )
                    .child(caption(tr("Current password")).text_color(t.text_secondary))
                    .child(render_fluent_text_box(
                        "pw-rem-cur",
                        &self.pw_current_input,
                        false,
                        true,
                        None,
                        window,
                        cx,
                    ))
                    .when_some(error.clone(), |col, e| {
                        col.child(crate::fluent::controls::dialog_error(e, t))
                    })
                    .into_any_element();

                Some(render_content_dialog_async(
                    "settings-pw-rem-dlg",
                    tr("Remove password"),
                    body_el,
                    tr("Remove password"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(|this, _, window, cx| this.submit_password_remove(window, cx)),
                    cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                ))
            }
        }
    }

    pub(super) fn take_passphrase_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        let pass = self.passphrase_input.read(cx).value().to_string();
        if pass.is_empty() || self.agent_busy {
            return None;
        }
        self.passphrase_input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        Some(pass)
    }

    pub(super) fn submit_passphrase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pass) = self.take_passphrase_input(window, cx) else {
            return;
        };
        let ticket = self.dialog_epoch.ticket();
        let to = self.editor.working.security.key_protection.clone();
        self.run_agent_call(
            move |agent| agent.verify_passphrase(&pass, &to),
            move |this, res, window, cx| match res {
                _ if !ticket.is_open() => {}
                Ok(()) => {
                    this.dialog = None;
                    this.save_changes(window, cx);
                }
                Err(err) => {
                    this.dialog = Some(SettingsDialog::PassphrasePrompt {
                        error: Some(friendly_error_text(err.kind, Some(&err.message))),
                    });
                    this.passphrase_input.update(cx, |i, cx| i.focus(window, cx));
                }
            },
            window,
            cx,
        );
    }

    pub(super) fn submit_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pass) = self.take_passphrase_input(window, cx) else {
            return;
        };
        let ticket = self.dialog_epoch.ticket();
        self.run_agent_call(
            {
                let ticket = ticket.clone();
                move |agent| agent.confirm_presence_until(Some(&pass), ticket.cancel_token())
            },
            move |this, res, window, cx| match res {
                _ if !ticket.is_open() => {}
                Ok(()) => {
                    this.dialog = None;
                    this.presence_confirmed(window, cx);
                }
                Err(err) => {
                    this.dialog = Some(SettingsDialog::PresencePrompt {
                        error: Some(friendly_error_text(err.kind, Some(&err.message))),
                    });
                    this.passphrase_input.update(cx, |i, cx| i.focus(window, cx));
                }
            },
            window,
            cx,
        );
    }

    pub(super) fn submit_password_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_busy || !matches!(self.dialog, Some(SettingsDialog::PasswordRemove { .. })) {
            return;
        }
        let cur = self.pw_current_input.read(cx).value().to_string();
        self.pw_current_input.update(cx, |i, cx| {
            i.set_value(String::new(), window, cx);
        });
        let hello = self.pw_status.hello_available;
        let ticket = self.dialog_epoch.ticket();
        self.run_agent_call(
            move |agent| remove_password(agent, &cur, hello),
            move |this, res, window, cx| match res {
                Ok(fresh) => {
                    this.dialog_done(&ticket);
                    this.pw_status = this.agent.password_status();
                    if let Some(fresh) = fresh {
                        this.rebase_on(fresh, window, cx);
                        (this.on_settings_changed)(window, cx);
                    }
                }
                Err(err) => this.dialog_failed(
                    &ticket,
                    SettingsDialog::PasswordRemove { error: Some(err.message) },
                ),
            },
            window,
            cx,
        );
    }
}
