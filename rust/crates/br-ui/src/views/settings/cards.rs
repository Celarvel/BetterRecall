// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The card of a setting and the cards for speed and protection.

use super::*;
use crate::fluent::controls::FluentCheckBox;
use crate::views::settings_schema::{get_int_list, choice_label, is_own_choice, joined_row_shown, joined_rows, joined_switches, monitors_on, pc_monitors, toggle_monitor};

impl SettingsShellView {
    // PRIVACY: a monitor connected or removed since the page was drawn renumbers the others; the click then only draws the boxes again.
    fn pick_monitor(&mut self, index: i32, on: bool) {
        if self.agent.is_live() {
            let monitors = pc_monitors();
            if monitors != self.monitors {
                self.monitors = monitors;
                return;
            }
        }
        let attached: Vec<i32> = self.monitors.iter().map(|m| m.index).collect();
        let setting = get_int_list(&self.editor.working, "capture.monitors");
        let choice = self.agent.status().monitor_choice;
        let on_now = monitors_on(&attached, &setting, choice.as_ref());
        let away = choice.as_ref().map_or(self.agent.is_live() && !setting.is_empty(), |c| c.excluded_away);
        self.editor.set_monitors(toggle_monitor(&attached, &on_now, &setting, choice.as_ref(), away, index, on));
    }

    pub(super) fn render_setting_card(
        &self,
        d: &'static SettingDescriptor,
        t: &FluentTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let audio_reason = crate::views::edition::audio_models_reason(
            d.key,
            &self.editor.working,
            d.key.starts_with("audio.") && self.agent.status().audio.models_missing,
        );
        let dev_locked = dev_mode_locks(d.key, || self.dev_mode_active());
        let enabled = d.is_enabled(&self.editor.working) && audio_reason.is_none() && !dev_locked;
        let dev_caption = (dev_locked
            && d.key == "security.requireUnlock"
            && get_bool(&self.editor.working, d.key))
        .then(|| tr("Off while Developer Mode is on (saved: On)"));
        let wide = d.is_wide()
            || (stack_controls(f32::from(window.viewport_size().width))
                && d.kind != SettingKind::Bool);
        let has_desc = d.description.is_some();
        let err_text = self.editor.errors.get(d.key).cloned();
        let own = crate::views::settings_schema::is_advanced(d)
            && std::iter::once(d.key)
                .chain(joined_rows(d.key).iter().copied())
                .chain(joined_switches(d.key).iter().copied())
                .filter_map(find_descriptor)
                .any(|d| is_own_choice(d, &self.editor.original));
        let source_caption =
            if own { Some(tr("Set by you").to_string()) } else { self.mode_source_caption(d.key) };
        let warning = self.setting_note(d);
        let partly = self.partly_on(d.key).then(|| tr("Partly on: some of these notifications are off."));
        let gate_reason = crate::views::edition::key_reason(d.key, &self.editor.working)
            .filter(|_| crate::views::edition::group_banner(d.group, &self.editor.working).is_none())
            .or(audio_reason);

        let text_col = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.0))
            .justify_center()
            .child(body(tr(d.label)).text_color(if enabled {
                t.text_primary
            } else {
                t.text_disabled
            }))
            .when_some(
                setting_description(
                    d.key,
                    edition_description(d.key, d.description, &self.editor.working),
                    self.pw_status.hello_available,
                )
                .map(tr),
                |col, desc| {
                    col.child(caption(desc).text_color(if enabled {
                        t.text_secondary
                    } else {
                        t.text_disabled
                    }))
                },
            )
            .when_some(source_caption, |col, src| {
                col.child(caption(src).text_color(t.text_secondary))
            })
            .when_some(partly, |col, text| {
                col.child(caption(text).text_color(t.text_secondary))
            })
            .when_some(gate_reason, |col, why| {
                col.child(caption(why).text_color(t.text_secondary))
            })
            .when_some(dev_caption, |col, why| {
                col.child(caption(why).text_color(t.text_secondary))
            })
            .when_some(err_text, |col, err| {
                col.child(caption(err).text_color(t.system_critical))
            })
            .when_some(warning.clone().filter(|(_, risky)| !risky), |col, (text, _)| {
                col.child(caption(text).text_color(if enabled { t.text_secondary } else { t.text_disabled }))
            });
        let risk_bar = warning.filter(|(_, risky)| *risky).map(|(text, _)| {
            FluentInfoBar::new(key_id("set-warn", d.key), InfoBarSeverity::Warning, "", text)
                .closable(false)
                .compact(true)
        });

        let reset = own.then(|| {
            FluentButton::new(key_id("set-reset", d.key))
                .label(tr("Reset"))
                .accessible_name(trf("Reset {0}", &[&tr(d.label)]))
                .subtle()
                .disabled(self.agent_busy)
                .on_click(cx.listener(move |this, _, window, cx| this.reset_to_default(d, window, cx)))
        });
        let control = self.render_setting_control(d, enabled, 160.0, t, window, cx);
        let joined = self.render_joined(d.key, t, window, cx);

        let mut card = fluent_card(t);
        if self
            .highlight
            .get()
            .is_some_and(|(k, at)| k == d.key && at.elapsed() < HIGHLIGHT_FOR)
        {
            card = card.border_2().border_color(t.accent_fill_default);
        }
        if !has_desc && !wide {
            card = card.px(px(16.0)).py(px(6.0));
        } else {
            card = card.px(px(16.0)).py(px(12.0));
        }

        if wide {
            card.child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(text_col)
                    .child(h_flex().w_full().gap(px(8.0)).items_center().child(control).children(reset))
                    .children(risk_bar)
                    .children(joined),
            )
            .into_any_element()
        } else {
            card.child(
                v_flex()
                    .w_full()
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(16.0))
                            .items_center()
                            .child(text_col)
                            .children(reset)
                            .child(control),
                    )
                    .children(risk_bar)
                    .children(joined),
            )
            .into_any_element()
        }
    }

    fn partly_on(&self, key: &'static str) -> bool {
        let others = joined_switches(key);
        let first = get_bool(&self.editor.working, key);
        others.iter().any(|k| get_bool(&self.editor.working, k) != first)
    }

    fn render_joined(
        &self,
        key: &'static str,
        t: &FluentTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let line = || div().w_full().pt(px(10.0)).border_t_1().border_color(t.card_stroke_default);
        let mut out = Vec::new();
        for d in joined_rows(key).iter().filter_map(|k| find_descriptor(k)) {
            let error = self.editor.errors.get(d.key).cloned();
            let shown = error.is_some() || joined_row_shown(d.key, &self.editor.working);
            let reveal = crate::motion::Reveal::track(key_id("set-joined", d.key), shown, window, cx);
            if !reveal.is_visible() {
                continue;
            }
            let control = self.render_setting_control(d, shown, 160.0, t, window, cx);
            let text = v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.0))
                .child(body(tr(d.label)).text_color(t.text_primary))
                .children(d.description.map(|text| caption(tr(text)).text_color(t.text_secondary)))
                .children(error.map(|e| caption(e).text_color(t.system_critical)));
            let row = if stack_controls(f32::from(window.viewport_size().width)) {
                v_flex().w_full().gap(px(8.0)).child(text).child(control)
            } else {
                h_flex().w_full().gap(px(16.0)).items_center().child(text).child(control)
            };
            out.push(reveal.wrap(line().child(row)).into_any_element());
        }
        let secrets = match key {
            "integrations.homeAssistant" => {
                let set = self.integration_secret_names.iter().any(|n| n == HOME_ASSISTANT_SECRET);
                (set || get_bool(&self.editor.working, key)).then(|| self.render_home_assistant_token(t, window, cx))
            }
            "integrations.webhooks" => {
                let set = self.integration_secret_names.iter().any(|n| n != HOME_ASSISTANT_SECRET);
                (set || get_bool(&self.editor.working, key)).then(|| self.render_webhook_secrets(t, window, cx))
            }
            "integrations.localApi" => {
                (self.local_api.token_set || get_bool(&self.editor.working, key)).then(|| self.render_local_api_token(t, cx))
            }
            _ => None,
        };
        out.extend(secrets.map(|part| line().child(part).into_any_element()));
        out
    }

    pub(super) fn render_setting_control(
        &self,
        d: &'static SettingDescriptor,
        enabled: bool,
        control_w: f32,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match d.kind {
            SettingKind::ReadOnlyBool => {
                let val = get_bool(&self.editor.working, d.key);
                body(if val { tr("Yes") } else { tr("No") })
                    .text_color(t.text_primary)
                    .into_any_element()
            }
            SettingKind::Bool => {
                let checked = shown_bool(d.key, self.displayed_settings(d.key), &self.editor.working, || self.dev_mode_active())
                    || self.partly_on(d.key);
                let weak = cx.entity().downgrade();
                let key = d.key;
                FluentToggleSwitch::new(key_id("set-bool", key), checked)
                    .accessible_name(tr(d.label))
                    .disabled(!enabled)
                    .on_off_content(tr("On"), tr("Off"))
                    .on_toggle(move |next, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if key == "gate.enabled" && next && !this.editor.original.gate.enabled {
                                this.dialog = Some(SettingsDialog::ConfirmGateEnable);
                                cx.notify();
                                return;
                            }
                            if key == "gate.screenshotsOut" && next && !this.editor.original.gate.screenshots_out {
                                this.dialog = Some(SettingsDialog::ConfirmShotsEnable);
                                cx.notify();
                                return;
                            }
                            if key == "gate.screenshotsOutConfirm" && !next && this.editor.original.gate.screenshots_out_confirm {
                                this.dialog = Some(SettingsDialog::ConfirmShotsNoConfirm);
                                cx.notify();
                                return;
                            }
                            if key == "integrations.http" && next && !this.editor.original.integrations.http {
                                this.dialog = Some(SettingsDialog::ConfirmHttpEnable);
                                cx.notify();
                                return;
                            }
                            if key == "integrations.webhooks" && next && !this.editor.original.integrations.webhooks {
                                this.dialog = Some(SettingsDialog::ConfirmWebhooksEnable);
                                cx.notify();
                                return;
                            }
                            if key == "integrations.localApi"
                                && next
                                && !this.editor.original.integrations.local_api
                            {
                                this.dialog = Some(SettingsDialog::ConfirmLocalApiEnable);
                                cx.notify();
                                return;
                            }
                            if key == "integrations.homeAssistant"
                                && next
                                && !this.editor.original.integrations.home_assistant
                            {
                                this.dialog = Some(SettingsDialog::ConfirmHomeAssistantEnable);
                                cx.notify();
                                return;
                            }
                            if matches!(key, "ai.enabled" | "mcp.enabled" | "ipc.enabled" | "ocr.enabled")
                                && next != get_bool(&this.editor.original, key)
                                && let Some(w) = TurnOnWarning::for_change(key, next, &this.editor.working.ai)
                            {
                                this.dialog = Some(SettingsDialog::ConfirmSwitch(w));
                                cx.notify();
                                return;
                            }
                            this.editor.set_bool(key, next);
                            for other in joined_switches(key) {
                                this.editor.set_bool(other, next);
                            }
                            cx.notify();
                        });
                    })
                    .into_any_element()
            }
            SettingKind::Int | SettingKind::Double => {
                if let Some(ent) = self.inputs.get(d.key) {
                    render_fluent_number_box(
                        d.key,
                        ent,
                        !enabled,
                        control_w,
                        window,
                        cx,
                        cx.listener(move |this, _, window, cx| {
                            this.bump_number(d, 1.0, window, cx);
                        }),
                        cx.listener(move |this, _, window, cx| {
                            this.bump_number(d, -1.0, window, cx);
                        }),
                    )
                    .into_any_element()
                } else {
                    div().into_any_element()
                }
            }
            SettingKind::Choice | SettingKind::IntChoice => {
                let (cur_label, fit_choices): (String, Vec<SharedString>) = if d.key == "ocr.engine"
                {
                    let shown = self.ocr_label_settings();
                    let cur_label = ocr_engine_shown_label(&shown).to_string();
                    let choices = OcrEngineChoice::ALL
                        .iter()
                        .map(|c| SharedString::new_static(c.label(&shown)))
                        .collect();
                    (cur_label, choices)
                } else {
                    let shown = self.displayed_settings(d.key);
                    let cur_val = if d.kind == SettingKind::IntChoice {
                        get_int(shown, d.key).to_string()
                    } else {
                        get_string(shown, d.key)
                    };
                    let cur_val = shown_choice(d.key, &cur_val, self.pw_status.hello_available);
                    let cur_label = d
                        .choices
                        .iter()
                        .find(|c| c.value == cur_val)
                        .map(|c| choice_label(d.key, c).to_string())
                        .unwrap_or_else(|| cur_val.clone());
                    let ctx = self.offer_ctx();
                    let choices = d
                        .choices
                        .iter()
                        .filter(|c| choice_offered(d.key, c.value, &cur_val, &ctx))
                        .map(|c| SharedString::new_static(choice_label(d.key, c)))
                        .collect();
                    (cur_label, choices)
                };
                let is_open = self.open_dropdown == Some(d.key);
                let key = d.key;
                let (nav_len, nav_sel) = self.dropdown_nav_keys(key);

                div()
                    .relative()
                    .child(
                        FluentDropdownButton::new(key_id("set-combo", key), cur_label)
                            .min_w(px(control_w))
                            .max_w(px(if control_w < 160.0 { control_w } else { crate::fluent::controls::COMBO_MAX_W }))
                            .fit_choices(fit_choices)
                            .disabled(!enabled)
                            .open(is_open)
                            .keyboard(nav_len, nav_sel, self.dropdown_hi.filter(|_| is_open), cx.listener(move |this, nav: &DropdownNav, _, cx| {
                                this.dropdown_key(key, *nav, cx);
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_dropdown =
                                    if this.open_dropdown == Some(key) {
                                        None
                                    } else {
                                        Some(key)
                                    };
                                this.dropdown_hi = None;
                                cx.notify();
                            })),
                    )
                    .child(self.combo_bounds_probe(key))
                    .into_any_element()
            }
            SettingKind::Adapter => {
                let cur_val = get_string(&self.editor.working, d.key);
                let cur_label = if cur_val.eq_ignore_ascii_case("auto") || cur_val.is_empty() {
                    tr("Automatic").to_string()
                } else {
                    cur_val
                };
                let is_open = self.open_dropdown == Some(d.key);
                let key = d.key;
                let (nav_len, nav_sel) = self.dropdown_nav_keys(key);
                div()
                    .relative()
                    .child(
                        FluentDropdownButton::new(key_id("set-adapter", key), cur_label)
                            .min_w(px(260.0))
                            .max_w(px(crate::fluent::controls::COMBO_MAX_W))
                            .fit_choices(
                                std::iter::once(SharedString::new_static(tr("Automatic")))
                                    .chain(self.gpu_adapters.iter().map(|g| g.clone().into()))
                                    .collect(),
                            )
                            .disabled(!enabled)
                            .open(is_open)
                            .keyboard(nav_len, nav_sel, self.dropdown_hi.filter(|_| is_open), cx.listener(move |this, nav: &DropdownNav, _, cx| {
                                this.dropdown_key(key, *nav, cx);
                            }))
                            .arrows_open_list()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_dropdown = if this.open_dropdown == Some(key) {
                                    None
                                } else {
                                    Some(key)
                                };
                                this.dropdown_hi = None;
                                cx.notify();
                            })),
                    )
                    .child(self.combo_bounds_probe(key))
                    .into_any_element()
            }
            SettingKind::Text => {
                if let Some(ent) = self.inputs.get(d.key) {
                    render_fluent_text_box(
                        key_id("set-txt", d.key),
                        ent,
                        !enabled,
                        false,
                        Some(220.0),
                        window,
                        cx,
                    )
                    .w(px(220.0))
                    .into_any_element()
                } else {
                    div().into_any_element()
                }
            }
            SettingKind::IntList if d.key == "capture.monitors" && !self.monitors.is_empty() => {
                let attached: Vec<i32> = self.monitors.iter().map(|m| m.index).collect();
                let on_now = monitors_on(&attached, &get_int_list(&self.editor.working, d.key), self.agent.status().monitor_choice.as_ref());
                let on = |i: i32| on_now.contains(&i);
                let last = attached.iter().filter(|i| on(**i)).count() == 1;
                let boxes = self.monitors.iter().map(|m| {
                    let index = m.index;
                    let weak = cx.entity().downgrade();
                    FluentCheckBox::new(("set-monitor", index as usize), on(index))
                        .label(m.label(&self.monitors))
                        .disabled(!enabled || (last && on(index)))
                        .on_toggle(move |next, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.pick_monitor(index, next);
                                cx.notify();
                            });
                        })
                });
                v_flex().gap(px(4.0)).children(boxes).into_any_element()
            }
            SettingKind::IntList => {
                if let Some(ent) = self.inputs.get(d.key) {
                    render_fluent_text_box(
                        key_id("set-intlist", d.key),
                        ent,
                        !enabled,
                        false,
                        Some(160.0),
                        window,
                        cx,
                    )
                    .w(px(160.0))
                    .into_any_element()
                } else {
                    div().into_any_element()
                }
            }
            SettingKind::Path => {
                let key = d.key;
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .items_center()
                    .child(div().flex_1().min_w_0().when_some(
                        self.inputs.get(key),
                        |wrap, ent| {
                            wrap.child(render_fluent_text_box(
                                key_id("set-path", key),
                                ent,
                                !enabled,
                                false,
                                None,
                                window,
                                cx,
                            ))
                        },
                    ))
                    .child(
                        FluentButton::new(key_id("set-browse", key))
                            .label(tr("Browse"))
                            .disabled(!enabled)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if !this.agent.is_live() {
                                    let sample = match key {
                                        "inference.modelDir" => {
                                            r"C:\Users\you\AppData\Local\BetterRecall\models"
                                        }
                                        _ => r"C:\Users\you\Videos\BetterRecall",
                                    };
                                    this.set_path_value(key, sample.to_string(), window, cx);
                                    return;
                                }
                                let Some(hold) = crate::platform::claim_file_dialog() else {
                                    return;
                                };
                                let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: None,
                                });
                                cx.spawn_in(window, async move |weak, cx| {
                                    let picked = picked.await;
                                    drop(hold);
                                    let Ok(Ok(Some(paths))) = picked else {
                                        return;
                                    };
                                    let Some(dir) = paths.into_iter().next() else {
                                        return;
                                    };
                                    let _ = weak.update_in(cx, |this, window, cx| {
                                        this.set_path_value(key, dir.display().to_string(), window, cx);
                                    });
                                })
                                .detach();
                            })),
                    )
                    .into_any_element()
            }
            SettingKind::StringList => {
                let items = get_string_list(&self.editor.working, d.key);
                let sel_idx = self.list_selected.get(d.key).copied().flatten();
                let key = d.key;
                let hover_bg = t.subtle_fill_secondary;
                let hover = t.fill(hover_bg, if enabled { t.text_primary } else { t.text_disabled });

                let list_rows: Vec<AnyElement> = items
                    .iter()
                    .enumerate()
                    .map(|(i, text)| {
                        let is_sel = sel_idx == Some(i);
                        h_flex()
                            .id((key, i))
                            .painted(t.fill(crate::motion::clear_of(hover_bg), hover.fg))
                            .relative()
                            .w_full()
                            .min_h(px(38.0))
                            .flex_shrink_0()
                            .px(px(12.0))
                            .py(px(8.0))
                            .items_center()
                            .rounded(px(4.0))
                            .when(is_sel, |r| r.painted(hover))
                            .when(enabled, |r| {
                                keyboard_target(r, &self.row_focus(key, i, cx), gpui::Role::ListBoxOption, text.clone(), t)
                                    .aria_selected(is_sel)
                                    .cursor_pointer()
                                    .transitions(crate::motion::brushes)
                                    .hover(move |s| s.painted(hover))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.list_selected.insert(key, Some(i));
                                        cx.notify();
                                    }))
                            })
                            .when(is_sel, |r| {
                                r.child(
                                    div()
                                        .absolute()
                                        .left(px(0.0))
                                        .top(px(10.0))
                                        .w(px(3.0))
                                        .h(px(16.0))
                                        .rounded(px(1.5))
                                        .bg(t.accent_fill_default),
                                )
                            })
                            .child(div().flex_1().min_w_0().child(body(text.clone())))
                            .into_any_element()
                    })
                    .collect();

                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .when(items.is_empty(), |col| col.pt(px(10.0)))
                    .when(!items.is_empty(), |col| {
                        col.child(
                            div()
                                .id(key_id("set-strlist", key))
                                .w_full()
                                .max_h(px(248.0))
                                .scroll_y()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(t.card_stroke_default)
                                .p(px(4.0))
                                .child(v_flex().w_full().gap(px(2.0)).children(list_rows)),
                        )
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.0))
                            .items_center()
                            .child(div().flex_1().min_w_0().when_some(
                                self.list_add_inputs.get(key),
                                |wrap, ent| {
                                    wrap.child(render_fluent_text_box(
                                        key_id("set-listadd", key),
                                        ent,
                                        !enabled,
                                        false,
                                        None,
                                        window,
                                        cx,
                                    ))
                                },
                            ))
                            .child(
                                FluentButton::new(key_id("set-listadd-btn", key))
                                    .label(tr("Add"))
                                    .disabled(!enabled)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.add_string_list_entry(key, window, cx);
                                    })),
                            )
                            .child(
                                FluentButton::new(key_id("set-listrem-btn", key))
                                    .label(tr("Remove selected"))
                                    .disabled(!enabled || sel_idx.is_none())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_string_list_selected(key, cx);
                                    })),
                            ),
                    )
                    .into_any_element()
            }
        }
    }

    pub(super) fn render_reindex_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let st = self.agent.status();
        let entity_start = cx.entity().downgrade();
        let entity_stop = cx.entity().downgrade();
        crate::views::reindex::render_reindex_card(
            "settings-reindex",
            st.reindex.as_ref(),
            true,
            self.reindex_busy,
            self.reindex_error.as_deref(),
            Some(Rc::new(move |_window, cx| {
                let _ = entity_start.update(cx, |this, cx| {
                    if this.reindex_busy {
                        return;
                    }
                    this.reindex_busy = true;
                    this.reindex_error = None;
                    cx.notify();
                    let agent = this.agent.clone();
                    cx.spawn(async move |weak, cx| {
                        let res = cx
                            .background_spawn(async move { agent.reindex_start() })
                            .await;
                        let _ = weak.update(cx, |this, cx| {
                            this.reindex_busy = false;
                            this.reindex_error = res.err().map(|e| e.message);
                            cx.notify();
                        });
                    })
                    .detach();
                });
            })),
            Rc::new(move |_window, cx| {
                let _ = entity_stop.update(cx, |this, cx| {
                    if this.reindex_busy {
                        return;
                    }
                    this.reindex_busy = true;
                    this.reindex_error = None;
                    cx.notify();
                    let agent = this.agent.clone();
                    cx.spawn(async move |weak, cx| {
                        let res = cx
                            .background_spawn(async move { agent.reindex_stop() })
                            .await;
                        let _ = weak.update(cx, |this, cx| {
                            this.reindex_busy = false;
                            this.reindex_error = res.err().map(|e| e.message);
                            cx.notify();
                        });
                    })
                    .detach();
                });
            }),
            t,
        )
    }

    pub(super) fn render_protections_card(&self, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::fluent::icons::{CHEVRON_DOWN, CHEVRON_UP, SHIELD};
        use crate::views::protections::{ProtectionContext, ocr_ready, protection_lines};
        let open = self.protections_open;
        let weak = cx.entity().downgrade();
        let card = FluentSettingsCard::new(
            "settings-sec-protections",
            SHIELD,
            tr("What protects your moments"),
        )
        .description(tr("What keeps your history private with the settings as they are saved."))
        .action_glyph(if open { CHEVRON_UP } else { CHEVRON_DOWN })
        .on_click(move |_, _window, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.protections_open = !this.protections_open;
                cx.notify();
            });
        });
        let reveal = crate::motion::Reveal::track("settings-protections-reveal", open, window, cx);
        if !reveal.is_visible() {
            return card.into_any_element();
        }
        let s = self.agent.settings();
        let ctx = ProtectionContext {
            dev_active: br_contracts::developer::active_with(
                s.developer.mode,
                br_contracts::developer::machine_flag_present(),
            ),
            ocr_ready: ocr_ready(&s, &self.agent.models_list(), &self.agent.status().warnings),
            hello_available: self.pw_status.hello_available,
            password_set: self.pw_status.set,
            names_missing: crate::views::protections::names_missing(&self.agent.status().warnings),
            exits: self.agent.status().exits,
        };
        let rows: Vec<AnyElement> = protection_lines(&s, ctx)
            .into_iter()
            .enumerate()
            .map(|(i, line)| {
                let to = resolve_route(Some(line.settings_key));
                let weak = cx.entity().downgrade();
                h_flex()
                    .w_full()
                    .gap(px(12.0))
                    .items_center()
                    .child(body(line.text).text_color(t.text_primary).flex_1().min_w_0())
                    .child(
                        FluentHyperlinkButton::new(("settings-sec-protection-open", i), tr("Open"))
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.go(to, true, window, cx);
                                    window.focus(&this.header_focus, cx);
                                });
                            }),
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .w_full()
            .gap(px(2.0))
            .child(card)
            .child(reveal.wrap(
                fluent_card(t)
                    .px(px(16.0))
                    .py(px(12.0))
                    .child(v_flex().w_full().gap(px(8.0)).children(rows)),
            ))
            .into_any_element()
    }

    pub(super) fn render_password_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let is_set = self.pw_status.set;
        let locked = self.agent.status().locked;
        let mut state_text =
            tr(password_state_text(is_set, self.pw_status.hello_available)).to_string();
        if locked {
            state_text = trf("{0} {1}", &[&state_text, &tr(LOCKED_SECURITY_TEXT)]);
        }
        if self.pw_status.retry_after_s > 0 {
            state_text.push_str(&trf(
                " Too many wrong tries. Try again in {0} s.",
                &[&self.pw_status.retry_after_s],
            ));
        }

        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header(
                        "Unlock password",
                        "Used when the unlock method is Password. Only a slow Argon2id hash is kept; after 5 wrong tries the wait grows up to 15 minutes.",
                        t,
                    ))
                    .child(caption(state_text).text_color(t.text_secondary))
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                FluentButton::new("settings-pw-set")
                                    .label(if is_set {
                                        tr("Change password")
                                    } else {
                                        tr("Set password")
                                    })
                                    .disabled(locked)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.pw_current_input.update(cx, |i, cx| {
                                            i.set_value(String::new(), window, cx);
                                        });
                                        this.pw_new_input.update(cx, |i, cx| {
                                            i.set_value(String::new(), window, cx);
                                        });
                                        this.pw_again_input.update(cx, |i, cx| {
                                            i.set_value(String::new(), window, cx);
                                        });
                                        this.set_new_secret_hints(false, window, cx);
                                        this.dialog = Some(SettingsDialog::PasswordSet {
                                            is_change: is_set,
                                            error: None,
                                        });
                                        let first = if is_set {
                                            &this.pw_current_input
                                        } else {
                                            &this.pw_new_input
                                        };
                                        first.update(cx, |i, cx| i.focus(window, cx));
                                        cx.notify();
                                    })),
                            )
                            .when(is_set, |row| {
                                row.child(
                                    FluentButton::new("settings-pw-remove")
                                        .label(tr("Remove password"))
                                        .disabled(locked)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.pw_current_input.update(cx, |i, cx| {
                                                i.set_value(String::new(), window, cx);
                                            });
                                            this.dialog = Some(SettingsDialog::PasswordRemove {
                                                error: None,
                                            });
                                            this.pw_current_input.update(cx, |i, cx| i.focus(window, cx));
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }
}
