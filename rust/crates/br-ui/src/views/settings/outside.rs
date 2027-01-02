// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Outside programs, integrations and the local API.

use super::*;

impl SettingsShellView {
    pub fn set_gate_callers(&mut self, reply: GateCallersReply, cx: &mut Context<Self>) {
        self.gate_callers = reply;
        self.sync_outside_lists();
        cx.notify();
    }

    pub(super) fn sync_outside_lists(&mut self) {
        let live = self.agent.settings();
        for s in [&mut self.editor.original, &mut self.editor.working] {
            s.gate.outside_clients = live.gate.outside_clients.clone();
            s.gate.outside_blocked = live.gate.outside_blocked.clone();
        }
    }

    pub(super) fn reload_gate_callers(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.gate_callers() }).await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(reply) => this.gate_callers = reply,
                    Err(err) => this.outside_error = Some(err.message),
                }
                this.sync_outside_lists();
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn edit_outside_list(
        &mut self,
        key: String,
        blocked: bool,
        add: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.outside_pending.is_some() || self.outside_answering.is_some() || self.recovery_op.is_some() {
            return;
        }
        self.outside_pending = Some((key.clone(), blocked, add));
        self.outside_error = None;
        let call: PresenceCall = Arc::new(move |agent| {
            let mut next = agent.settings();
            let list = if blocked {
                &mut next.gate.outside_blocked
            } else {
                &mut next.gate.outside_clients
            };
            if add {
                if !list.contains(&key) {
                    list.push(key.clone());
                }
            } else {
                list.retain(|k| *k != key);
            }
            agent.apply_settings(next).map(|_| ())
        });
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

    pub(super) fn answer_outside_caller(
        &mut self,
        id: String,
        answer: GateCallerAnswer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.outside_pending.is_some() || self.outside_answering.is_some() || self.recovery_op.is_some() {
            return;
        }
        self.outside_answering = Some(id.clone());
        self.outside_error = None;
        let call: PresenceCall = Arc::new(move |agent| agent.gate_caller_answer(&id, answer));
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

    pub(super) fn outside_presence_done(
        &mut self,
        res: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(op) = self.recovery_op.take() {
            self.recovery_done(op, res);
            cx.notify();
            return;
        }
        let op = self.outside_pending.take();
        self.outside_answering = None;
        match res {
            Ok(()) => {
                self.outside_error = None;
                self.outside_undo = match op {
                    Some((key, blocked, false)) => Some((key, blocked)),
                    _ => None,
                };
            }
            Err(e) => self.outside_error = Some(e),
        }
        self.sync_outside_lists();
        (self.on_settings_changed)(window, cx);
        self.reload_gate_callers(cx);
        cx.notify();
    }

    pub(super) fn render_outside_access_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let saved = &self.editor.original;
        let pinned = &saved.gate.outside_clients;
        let blocked = &saved.gate.outside_blocked;
        let no_door = !saved.ipc.enabled && !saved.integrations.local_api;
        let state = if !saved.gate.enabled {
            tr("Off: Recall Gate is off.").to_string()
        } else if !saved.gate.allow_outside_trigger {
            tr("Off: Let other programs run rules is off.").to_string()
        } else if no_door {
            tr("Off: Allow scripts (IPC) is off, so other programs cannot reach BetterRecall.").to_string()
        } else if pinned.is_empty() {
            tr("On, but no program is allowed yet. Programs that try are refused and you are asked.").to_string()
        } else {
            trn(pinned.len() as i64, "On: 1 program allowed.", "On: {0} programs allowed.")
        };
        let busy = self.outside_pending.is_some() || self.outside_answering.is_some();
        let editing = self.outside_editing;
        let key_list = |items: &[String], is_blocked: bool, cx: &mut Context<Self>| {
            let mut list = v_flex().w_full().gap(px(4.0));
            if items.is_empty() {
                list = list.child(
                    caption(if is_blocked {
                        tr("No programs blocked.")
                    } else {
                        tr("No programs allowed. Run your script or program once: it is refused and then shows up under Waiting for your answer, where you can allow it.")
                    })
                    .text_color(t.text_secondary),
                );
            }
            for (i, key) in items.iter().enumerate() {
                let k = key.clone();
                let id = if is_blocked { "settings-outside-unblock" } else { "settings-outside-remove" };
                list = list.child(
                    h_flex()
                        .id((if is_blocked { "settings-outside-blocked-row" } else { "settings-outside-allowed-row" }, i))
                        .w_full()
                        .min_h(px(36.0))
                        .gap(px(8.0))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(body(gate_caller_key_label(key)).text_color(t.text_primary)),
                        )
                        .when(editing, |row| {
                            row.child(
                                FluentButton::new((id, i))
                                    .label(if is_blocked { tr("Unblock") } else { tr("Remove") })
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.edit_outside_list(k.clone(), is_blocked, false, window, cx);
                                    })),
                            )
                        }),
                );
            }
            list
        };
        let allowed_list = key_list(pinned, false, cx);
        let blocked_list = key_list(blocked, true, cx);

        let mut waiting = v_flex().w_full().gap(px(8.0));
        for (i, p) in self.gate_callers.pending.iter().enumerate() {
            let (_, message) = gate_caller_banner_text(p);
            let mut buttons = h_flex().gap(px(8.0)).flex_wrap();
            for (n, answer) in gate_caller_answers(p).into_iter().enumerate() {
                let id = p.id.clone();
                let mut btn = FluentButton::new(("settings-outside-answer", i * 4 + n))
                    .label(gate_caller_answer_label(answer))
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.answer_outside_caller(id.clone(), answer, window, cx);
                    }));
                if n == 0 {
                    btn = btn.accent();
                }
                buttons = buttons.child(btn);
            }
            waiting = waiting.child(
                v_flex()
                    .id(("settings-outside-waiting-row", i))
                    .w_full()
                    .gap(px(6.0))
                    .child(body(message).text_color(t.text_primary))
                    .child(buttons),
            );
        }
        let has_waiting = !self.gate_callers.pending.is_empty();

        let now = self.agent.now();
        let mut calls = v_flex().w_full().gap(px(2.0));
        if self.gate_callers.recent.is_empty() {
            calls = calls.child(caption(tr("No outside calls yet.")).text_color(t.text_secondary));
        }
        for (i, c) in self.gate_callers.recent.iter().rev().enumerate() {
            let when = chrono::DateTime::parse_from_rfc3339(&c.ts)
                .map(|ts| format_relative_time(ts.with_timezone(&chrono::Utc), now))
                .unwrap_or_default();
            calls = calls.child(
                h_flex()
                    .id(("settings-outside-call", i))
                    .w_full()
                    .min_h(px(32.0))
                    .gap(px(12.0))
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                body(c.caller.clone())
                                    .text_color(t.text_primary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis(),
                            )
                            .child(caption(format!("{} · {}", c.verb, when)).text_color(t.text_secondary)),
                    )
                    .child(caption(gate_outside_result_label(&c.result)).text_color(t.text_secondary).flex_shrink_0()),
            );
        }

        let undo_bar = self.outside_undo.clone().map(|(key, was_blocked)| {
            let msg = if was_blocked {
                trf("Unblocked {0}.", &[&gate_caller_key_label(&key)])
            } else {
                trf("Removed {0} from the allow-list.", &[&gate_caller_key_label(&key)])
            };
            FluentInfoBar::new("settings-outside-undo", InfoBarSeverity::Informational, "", msg)
                .compact(true)
                .closable(true)
                .action(
                    tr("Undo"),
                    cx.listener(move |this, _, window, cx| {
                        this.edit_outside_list(key.clone(), was_blocked, true, window, cx);
                    }),
                )
                .on_close(cx.listener(|this, _, _, cx| {
                    this.outside_undo = None;
                    cx.notify();
                }))
        });

        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(12.0))
                            .items_start()
                            .child(div().flex_1().min_w_0().child(action_card_header(
                                "Outside access",
                                "Other programs can run rules marked outside = true and read rule status. Only programs on the allow-list get in; anything else is refused and you are asked in a notification and a banner.",
                                t,
                            )))
                            .child(
                                FluentButton::new("settings-outside-edit")
                                    .label(if editing { tr("Done") } else { tr("Edit") })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.outside_editing = !this.outside_editing;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(body_strong(state).text_color(t.text_primary))
                    .when(no_door && saved.gate.enabled && saved.gate.allow_outside_trigger, |col| {
                        col.child(
                            h_flex().child(
                                FluentButton::new("settings-outside-open-ipc")
                                    .label(tr("Open IPC and MCP"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.go(resolve_route(Some("ipc")), true, window, cx);
                                    })),
                            ),
                        )
                    })
                    .when_some(undo_bar, |col, bar| col.child(bar))
                    .when_some(self.outside_error.clone(), |col, err| {
                        col.child(caption(err).text_color(t.system_critical))
                    })
                    .when(has_waiting, |col| {
                        col.child(
                            action_card_header(
                                "Waiting for your answer",
                                "Programs that were refused because they are not on the allow-list. Allow pins the program; Allow once lets its next call through.",
                                t,
                            )
                            .mt(px(4.0)),
                        )
                        .child(waiting)
                    })
                    .child(
                        action_card_header(
                            "Programs that may start rules",
                            "Pinned by signer, file hash or script fingerprint, not by path. Adding a program needs Windows Hello or your password.",
                            t,
                        )
                        .mt(px(4.0)),
                    )
                    .child(allowed_list)
                    .child(
                        action_card_header(
                            "Blocked programs",
                            "Refused without asking. Calls are still logged.",
                            t,
                        )
                        .mt(px(4.0)),
                    )
                    .child(blocked_list)
                    .child(
                        action_card_header(
                            "Last outside calls",
                            "The last 20 calls from other programs since BetterRecall started, newest first.",
                            t,
                        )
                        .mt(px(4.0)),
                    )
                    .child(calls),
            )
            .into_any_element()
    }

    pub(super) fn reload_integration_secrets(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let names = cx.background_spawn(async move { agent.integration_secrets() }).await;
            let _ = weak.update(cx, |this, cx| {
                match names {
                    Ok(n) => this.integration_secret_names = n,
                    Err(err) => this.integration_secret_error = Some((String::new(), err.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn save_integration_secret(&mut self, name: String, value: String, window: &mut Window, cx: &mut Context<Self>) {
        if name.is_empty() || value.is_empty() || self.agent_busy {
            return;
        }
        let named = name.clone();
        self.run_agent_call(
            move |agent| agent.set_integration_secret(&name, &value),
            move |this, res, window, cx| match res {
                Ok(names) => {
                    for inp in [&this.ha_token_input, &this.secret_name_input, &this.secret_value_input] {
                        inp.update(cx, |i, cx| i.set_value(String::new(), window, cx));
                    }
                    this.integration_secret_names = names;
                    this.integration_secret_error = None;
                }
                Err(err) => this.integration_secret_error = Some((named, err.message)),
            },
            window,
            cx,
        );
    }

    pub(super) fn remove_integration_secret(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let named = name.clone();
        self.run_agent_call(
            move |agent| agent.clear_integration_secret(&name),
            move |this, res, _, _| match res {
                Ok(names) => {
                    this.integration_secret_names = names;
                    this.integration_secret_error = None;
                }
                Err(err) => this.integration_secret_error = Some((named, err.message)),
            },
            window,
            cx,
        );
    }

    pub(super) fn reload_local_api(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let state = cx.background_spawn(async move { agent.local_api_state() }).await;
            let _ = weak.update(cx, |this, cx| {
                match state {
                    Ok(s) => this.local_api = s,
                    Err(err) => this.local_api_error = Some(err.message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn new_local_api_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_agent_call(
            |agent| agent.local_api_new_token(),
            |this, res, _, _| match res {
                Ok(mut state) => {
                    this.local_api_error = None;
                    if let Some(token) = state.token.take()
                        && !this.agent.status().locked
                    {
                        this.dialog = Some(SettingsDialog::LocalApiTokenShow { token });
                    }
                    this.local_api = state;
                }
                Err(err) => this.local_api_error = Some(err.message),
            },
            window,
            cx,
        );
    }

    pub(super) fn render_local_api_token(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.editor.original;
        let state_text = if !s.integrations.local_api {
            tr("The localhost API is off.").to_string()
        } else if !s.gate.enabled {
            tr("The localhost API waits for Recall Gate to be turned on.").to_string()
        } else if self.local_api.listening {
            trf("Listening on http://127.0.0.1:{0}", &[&self.local_api.port.to_string()])
        } else if s.integrations.local_api_port == 0 {
            tr("Picking a free port…").to_string()
        } else {
            tr("The localhost API is not listening. The port may be in use by another program.").to_string()
        };
        let token_text = if self.local_api.token_set {
            tr("An API token is set. Only a hash of it is kept.")
        } else {
            tr("No API token yet. Every call is refused until you create one.")
        };
        let token_set = self.local_api.token_set;
        v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header(
                        "Localhost API token",
                        "Scripts send it as Authorization: Bearer <token>. Calls with an Origin header or another Host than 127.0.0.1 or localhost are refused.",
                        t,
                    ))
                    .child(caption(state_text).text_color(t.text_secondary))
                    .child(caption(token_text).text_color(t.text_secondary))
                    .when_some(self.local_api_error.clone(), |col, err| {
                        col.child(caption(err).text_color(t.system_critical))
                    })
                    .child(
                        h_flex().w_full().gap(px(8.0)).child(
                            FluentButton::new("settings-local-api-token")
                                .label(if token_set { tr("New token") } else { tr("Create token") })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if token_set {
                                        this.dialog = Some(SettingsDialog::LocalApiTokenReplace);
                                        cx.notify();
                                    } else {
                                        this.new_local_api_token(window, cx);
                                    }
                                })),
                        ),
                    )
            .into_any_element()
    }

    pub(super) fn render_home_assistant_token(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ha_set = self.integration_secret_names.iter().any(|n| n == HOME_ASSISTANT_SECRET);
        let ha_state = if ha_set {
            tr("A Home Assistant token is saved.")
        } else {
            tr("No Home Assistant token saved. Create a long-lived access token in your Home Assistant profile.")
        };
        v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header(
                        "Home Assistant access token",
                        "Stored encrypted for your Windows account in its own file, never in settings.json or rules. It is never shown again after saving.",
                        t,
                    ))
                    .child(caption(ha_state).text_color(t.text_secondary))
                    .when_some(self.integration_secret_error.clone().filter(|(name, _)| name.is_empty() || name == HOME_ASSISTANT_SECRET), |col, (_, err)| {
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
                                        "settings-ha-token-box",
                                        &self.ha_token_input,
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
                                FluentButton::new("settings-ha-token-save")
                                    .label(tr("Save"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let value = this.ha_token_input.read(cx).value().to_string();
                                        this.save_integration_secret(HOME_ASSISTANT_SECRET.to_string(), value, window, cx);
                                    })),
                            )
                            .when(ha_set, |row| {
                                row.child(
                                    FluentButton::new("settings-ha-token-remove")
                                        .label(tr("Remove token"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.remove_integration_secret(HOME_ASSISTANT_SECRET.to_string(), window, cx);
                                        })),
                                )
                            }),
                    )
            .into_any_element()
    }

    pub(super) fn render_webhook_secrets(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let webhook_names: Vec<String> = self
            .integration_secret_names
            .iter()
            .filter(|n| n.as_str() != HOME_ASSISTANT_SECRET)
            .cloned()
            .collect();
        let mut list = v_flex().w_full().gap(px(4.0));
        if webhook_names.is_empty() {
            list = list.child(caption(tr("No webhook secrets saved.")).text_color(t.text_secondary));
        }
        for (i, name) in webhook_names.into_iter().enumerate() {
            let remove_name = name.clone();
            list = list.child(
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .items_center()
                    .child(div().flex_1().child(body_strong(name).text_color(t.text_primary)))
                    .child(
                        FluentButton::new(("settings-webhook-secret-remove", i))
                            .label(tr("Remove"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.remove_integration_secret(remove_name.clone(), window, cx);
                            })),
                    ),
            );
        }

        v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header(
                        "Webhook secrets",
                        "Rules refer to a secret by its name (secret = \"name\"). A webhook that names a secret is signed with it; one without a secret is sent unsigned. Values are never shown again after saving.",
                        t,
                    ))
                    .child(list)
                    .when_some(self.integration_secret_error.clone().filter(|(name, _)| name != HOME_ASSISTANT_SECRET), |col, (_, err)| {
                        col.child(caption(err).text_color(t.system_critical))
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                div().min_w(px(120.0)).max_w(px(180.0)).child(
                                    render_fluent_text_box(
                                        "settings-webhook-secret-name",
                                        &self.secret_name_input,
                                        false,
                                        false,
                                        None,
                                        window,
                                        cx,
                                    )
                                    .w_full(),
                                ),
                            )
                            .child(
                                div().flex_1().min_w(px(160.0)).max_w(px(280.0)).child(
                                    render_fluent_text_box(
                                        "settings-webhook-secret-value",
                                        &self.secret_value_input,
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
                                FluentButton::new("settings-webhook-secret-add")
                                    .label(tr("Add"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let name = this.secret_name_input.read(cx).value().trim().to_string();
                                        let value = this.secret_value_input.read(cx).value().to_string();
                                        if name == HOME_ASSISTANT_SECRET {
                                            this.integration_secret_error =
                                                Some(("webhook".to_string(), tr("That name is kept for the Home Assistant token.").to_string()));
                                            cx.notify();
                                            return;
                                        }
                                        this.save_integration_secret(name, value, window, cx);
                                    })),
                            ),
                    )
            .into_any_element()
    }
}
