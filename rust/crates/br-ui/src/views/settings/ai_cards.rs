// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Local AI and API keys.

use super::*;

impl SettingsShellView {
    pub(super) fn local_endpoint_target(&self) -> String {
        let e = self.editor.working.ai.endpoint.trim();
        if e.is_empty() {
            br_contracts::AiDefaults::endpoint(br_contracts::AiDefaults::LOCAL).to_string()
        } else {
            e.to_string()
        }
    }

    pub(super) fn local_model_leaves_pc(&self) -> bool {
        self.model_leaves_pc(self.editor.working.ai.model.trim())
    }

    pub(super) fn cloud_model_needs_consent(&self, model: &str) -> bool {
        local_model_ends_guarantee(
            &self.editor.original,
            &self.editor.working,
            model,
            self.model_leaves_pc(model),
            self.cloud_model_accepted.as_deref(),
        )
    }

    pub(super) fn model_leaves_pc(&self, model: &str) -> bool {
        let listed = self.local_probe.as_ref().and_then(|p| p.listed(model));
        listed.map_or_else(
            || {
                let mut ai = self.editor.working.ai.clone();
                ai.provider = br_contracts::AiDefaults::LOCAL.to_string();
                ai.model = model.to_string();
                br_contracts::AiDefaults::leaves_pc(&ai)
            },
            |m| m.leaves_pc,
        )
    }

    pub(super) fn remember_where_model_runs(&mut self) {
        let model = self.editor.working.ai.model.trim().to_string();
        let leaves = self.model_leaves_pc(&model) && !br_contracts::AiDefaults::local_model_leaves_pc(&model, "");
        let mark = self.local_probe.as_ref().map(|p| local_model_mark(p, &model));
        let ai = &mut self.editor.working.ai;
        if leaves {
            ai.local_checked_model = String::new();
        } else if let Some(mark) = mark {
            ai.local_checked_model = mark;
        }
        ai.local_cloud_model = if leaves { model } else { String::new() };
    }

    pub(super) fn apply_local_probe(&mut self, p: crate::mock::LocalAiProbe) {
        if matches!(p.api.as_str(), "openai" | "ollama") {
            self.editor.set_choice("ai.localApi", p.api.clone());
        }
        if !p.endpoint.is_empty() && p.endpoint != self.local_endpoint_target() {
            self.editor.set_raw_text("ai.endpoint", p.endpoint.clone());
            self.local_sync_pending = true;
        }
        if let Some(m) = p.listed(&self.editor.working.ai.model) {
            self.editor.set_bool("ai.localVision", m.vision);
        }
        self.local_error = None;
        self.local_probe = Some(p);
        self.remember_where_model_runs();
    }

    pub(super) fn local_model_entries(&self) -> Option<(Vec<SharedString>, Vec<String>, usize, f32)> {
        let p = self.local_probe.as_ref()?;
        let cur = self.editor.working.ai.model.trim().to_string();
        let mut labels: Vec<SharedString> = p.models.iter().map(|m| local_model_label(m).into()).collect();
        let mut vals: Vec<String> = p.models.iter().map(|m| m.id.clone()).collect();
        let idx = if let Some(pos) = p.listed(&cur).and_then(|m| vals.iter().position(|v| *v == m.id)) {
            pos
        } else if !cur.is_empty() {
            labels.insert(0, trf("{0} (not on server)", &[&cur]).into());
            vals.insert(0, cur);
            0
        } else if vals.is_empty() {
            return None;
        } else {
            0
        };
        Some((labels, vals, idx, 260.0))
    }

    pub(super) fn pick_local_model(&mut self, id: &str) {
        let Some(p) = self.local_probe.as_ref() else {
            return;
        };
        let Some(m) = p.models.iter().find(|m| m.id == id).cloned() else {
            return;
        };
        let api = p.api.clone();
        self.editor.set_raw_text("ai.model", m.id.clone());
        self.editor.set_bool("ai.localVision", m.vision);
        if matches!(api.as_str(), "openai" | "ollama") {
            self.editor.set_choice("ai.localApi", api);
        }
        self.remember_where_model_runs();
        self.local_sync_pending = true;
    }

    pub(super) fn render_local_ai_card(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let enabled = self.editor.working.ai.enabled && !self.agent_busy;
        let mut presets = h_flex().w_full().flex_wrap().gap(px(8.0)).items_center();
        for (i, (port, name)) in br_contracts::AiDefaults::LOCAL_PORTS.iter().copied().enumerate() {
            presets = presets.child(
                FluentButton::new(("settings-local-preset", i))
                    .label(format!("{name} ({port})"))
                    .disabled(!enabled)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.local_probe = None;
                        this.local_error = None;
                        this.set_path_value("ai.endpoint", format!("http://127.0.0.1:{port}/v1"), window, cx);
                    })),
            );
        }
        presets = presets.child(
            FluentButton::new("settings-local-detect")
                .label(tr("Detect"))
                .disabled(!enabled)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.local_error = None;
                    this.run_agent_call(
                        |agent| agent.ai_detect(),
                        |this, res, _, _| match res {
                            Ok(found) => {
                                if let Some(p) = found.iter().find_map(|f| f.probe.clone().filter(|_| f.found)) {
                                    this.apply_local_probe(p);
                                } else {
                                    this.local_probe = None;
                                    this.local_error = Some(
                                        tr("No local AI server answered on the usual ports. Start your server, or type its address in Endpoint.").to_string(),
                                    );
                                }
                                this.local_found = Some(found);
                            }
                            Err(err) => this.local_error = Some(err.message),
                        },
                        window,
                        cx,
                    );
                })),
        );

        let found_text = self.local_found.as_ref().map(|found| {
            let hits: Vec<String> = found
                .iter()
                .filter(|f| f.found)
                .map(|f| format!("{} ({})", f.preset, f.port))
                .collect();
            if hits.is_empty() {
                tr("Detect found no server.").to_string()
            } else {
                trf("Detect found: {0}", &[&hits.join(", ")])
            }
        });

        let check_row = h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(8.0))
            .items_center()
            .child(
                div().flex_1().min_w(px(160.0)).max_w(px(280.0)).child(
                    render_fluent_text_box(
                        "settings-local-key-box",
                        &self.local_key_input,
                        !enabled,
                        true,
                        None,
                        window,
                        cx,
                    )
                    .w_full(),
                ),
            )
            .child(
                FluentButton::new("settings-local-check")
                    .label(tr("Check connection"))
                    .disabled(!enabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let target = this.local_endpoint_target();
                        let key = this.local_key_input.read(cx).value().trim().to_string();
                        this.local_key_input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
                        this.local_error = None;
                        this.run_agent_call(
                            move |agent| agent.ai_probe(&target, (!key.is_empty()).then_some(key.as_str())),
                            |this, res, _, _| match res {
                                Ok(p) => this.apply_local_probe(p),
                                Err(err) => {
                                    this.local_probe = None;
                                    this.local_error = Some(err.message);
                                }
                            },
                            window,
                            cx,
                        );
                    })),
            );

        let cur_model = self.editor.working.ai.model.trim().to_string();
        let picked = self
            .local_probe
            .as_ref()
            .and_then(|p| p.listed(&cur_model))
            .cloned();
        let has_models = self.local_probe.as_ref().is_some_and(|p| !p.models.is_empty());
        let is_open = self.open_dropdown == Some(LOCAL_MODEL_KEY);
        let (nav_len, nav_sel) = self.dropdown_nav_keys(LOCAL_MODEL_KEY);
        let mut fit: Vec<SharedString> = self
            .local_probe
            .as_ref()
            .map(|p| p.models.iter().map(|m| local_model_label(m).into()).collect())
            .unwrap_or_default();
        let model_label = if cur_model.is_empty() {
            tr("Pick a model").to_string()
        } else if self.local_probe.is_some() && picked.is_none() {
            let lbl = trf("{0} (not on server)", &[&cur_model]);
            fit.insert(0, lbl.clone().into());
            lbl
        } else {
            cur_model.clone()
        };
        let model_row = h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(12.0))
            .items_center()
            .child(body(tr("Model")).text_color(t.text_primary))
            .child(
                div()
                    .relative()
                    .child(
                        FluentDropdownButton::new("settings-local-model", model_label)
                            .min_w(px(220.0))
                            .fit_choices(fit)
                            .disabled(!enabled || !has_models)
                            .open(is_open)
                            .keyboard(nav_len, nav_sel, self.dropdown_hi.filter(|_| is_open), cx.listener(|this, nav: &DropdownNav, _, cx| {
                                this.dropdown_key(LOCAL_MODEL_KEY, *nav, cx);
                            }))
                            .arrows_open_list()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_dropdown = if this.open_dropdown == Some(LOCAL_MODEL_KEY) {
                                    None
                                } else {
                                    Some(LOCAL_MODEL_KEY)
                                };
                                this.dropdown_hi = None;
                                cx.notify();
                            })),
                    )
                    .child(self.combo_bounds_probe(LOCAL_MODEL_KEY)),
            )
            .when(self.editor.working.ai.local_vision, |row| {
                row.child(caption(tr("Reads images")).text_color(t.system_success))
            })
            .when(
                !self.editor.working.ai.local_vision && picked.as_ref().is_some_and(|m| m.vision),
                |row| {
                    row.child(
                        caption(tr("Supports images (turned off below)"))
                            .text_color(t.system_caution),
                    )
                },
            )
            .when(
                !self.editor.working.ai.local_vision && picked.as_ref().is_some_and(|m| !m.vision),
                |row| row.child(caption(tr("Text only")).text_color(t.text_secondary)),
            )
            .when(self.local_model_leaves_pc(), |row| {
                row.child(
                    caption(tr("Leaves this PC: your local server forwards what you send to it over the internet."))
                        .text_color(t.system_caution),
                )
            });

        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header(
                        "Local AI server",
                        "Pick your server's port, or let Detect look on the usual ports. Check connection lists the models it has. Only 127.0.0.1, ::1 and localhost are used. The key here is used for this check only and is not saved.",
                        t,
                    ))
                    .child(presets)
                    .when_some(found_text, |col, s| col.child(caption(s).text_color(t.text_secondary)))
                    .child(check_row)
                    .when_some(self.local_probe.as_ref().map(local_probe_summary), |col, s| {
                        col.child(caption(s).text_color(t.text_secondary))
                    })
                    .when_some(self.local_error.clone(), |col, err| {
                        col.child(caption(err).text_color(t.system_critical))
                    })
                    .child(model_row),
            )
            .into_any_element()
    }

    pub(super) fn render_api_key_card(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = &self.ai_status;
        let state_text = if st.key_set {
            trf(
                "A key is saved. Sends go to {0}, model {1}, at {2}.",
                &[&st.provider, &st.model, &st.endpoint],
            )
        } else {
            trf(
                "No key saved. Provider {0}, model {1}, endpoint {2}.",
                &[&st.provider, &st.model, &st.endpoint],
            )
        };
        let usage_text = st.usage.as_ref().map(|u| {
            let req_lim = if u.request_limit <= 0 {
                tr("no limit").to_string()
            } else {
                format_int_commas(i64::from(u.request_limit))
            };
            let tok_lim = if u.token_limit <= 0 {
                tr("no limit").to_string()
            } else {
                format_int_commas(u.token_limit)
            };
            trf(
                "Today: {0} of {1} requests, {2} of {3} tokens",
                &[
                    &format_int_commas(i64::from(u.requests)),
                    &req_lim,
                    &format_int_commas(u.tokens),
                    &tok_lim,
                ],
            )
        });

        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header(
                        "API key",
                        "Stored encrypted for your Windows account in its own file, never in settings.json. It is never shown again after saving.",
                        t,
                    ))
                    .child(caption(state_text).text_color(t.text_secondary))
                    .when_some(usage_text, |col, u| {
                        col.child(caption(u).text_color(t.text_secondary))
                    })
                    .when_some(self.ai_key_error.clone(), |col, err| {
                        col.child(caption(err).text_color(t.system_critical))
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                div().flex_1().min_w(px(160.0)).max_w(px(280.0)).child(
                                    render_fluent_text_box(
                                        "settings-ai-key-box",
                                        &self.ai_key_input,
                                        false,
                                        true,
                                        None,
                                        window,
                                        cx,
                                    )
                                    .w_full(),
                                ),
                            )
                            .child(
                                FluentButton::new("settings-ai-key-save")
                                    .label(tr("Save"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let key = this.ai_key_input.read(cx).value().to_string();
                                        if key.is_empty() {
                                            return;
                                        }
                                        if this.agent_busy {
                                            return;
                                        }
                                        this.ai_key_input.update(cx, |i, cx| {
                                            i.set_value(String::new(), window, cx);
                                        });
                                        this.run_agent_call(
                                            move |agent| agent.ai_set_key(&key),
                                            |this, res, _, _| match res {
                                                Ok(next) => {
                                                    this.ai_status = next;
                                                    this.ai_key_error = None;
                                                }
                                                Err(err) => {
                                                    this.ai_key_error = Some(err.message);
                                                }
                                            },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .when(st.key_set, |row| {
                                row.child(
                                    FluentButton::new("settings-ai-key-remove")
                                        .label(tr("Remove key"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.run_agent_call(
                                                |agent| agent.ai_clear_key(),
                                                |this, res, _, _| match res {
                                                    Ok(next) => {
                                                        this.ai_status = next;
                                                        this.ai_key_error = None;
                                                    }
                                                    Err(err) => {
                                                        this.ai_key_error = Some(err.message);
                                                    }
                                                },
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }
}
