// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Recall Gate verbs and what outside callers get to see.

use super::*;

impl CommandProcessor {
    pub(super) fn gate_subscribe_stream(
        &self,
        caller: GateSubCaller,
        cts: Arc<CancelSource>,
    ) -> StreamProducer {
        let GateSubCaller { key: caller_key, was_pinned, by_bypass, who } = caller;
        let (tx, rx) = mpsc::sync_channel::<String>(64);
        let sub_ct = cts.token();
        let tx_push = tx.clone();
        let cts_push = cts.clone();
        let push = Arc::new(move |line: String| {
            if tx_push.try_send(line).is_err() && !cts_push.is_cancelled() {
                Log::info("subscriber too slow, disconnected");
                cts_push.cancel();
            }
        });
        let gate_epoch = self.gate_sub_epoch.load(Ordering::Acquire);
        let gate_sub_epoch = self.gate_sub_epoch.clone();
        let d_settings_ev = self.d.settings.clone();
        let d_settings_loop = self.d.settings.clone();
        let key_ev = caller_key.clone();
        let cts_ev = cts.clone();
        // PRIVACY: the gate stream carries only engine event lines (no payloads of private emits, no capture text).
        let event_guard = self.d.agent.on_gate_event(Arc::new(move |line: &str| {
            if !gate_sub_allowed(&d_settings_ev.current(), key_ev.as_deref(), was_pinned) {
                cts_ev.cancel();
                return;
            }
            push(Envelope::ok_raw(line));
        }));
        let key_st = caller_key.clone();
        let cts_st = cts.clone();
        // PRIVACY: blocking or unpinning the caller closes its live gate subscription at once.
        let settings_guard = self.d.settings.on_changed_guarded(move |st| {
            if !gate_sub_allowed(st, key_st.as_deref(), was_pinned) {
                cts_st.cancel();
            }
        });
        Box::new(move |emit| {
            let _guards = (event_guard, settings_guard, tx);
            // PRIVACY: panic, purge, gate off, outside off, or blocking/unpinning the caller drop gate subscriptions before the next line.
            // PRIVACY: a stream that only the bypass let in ends with it.
            let open = || {
                !sub_ct.is_cancelled()
                    && (!by_bypass || d_settings_loop.bypass().covers(who.as_ref(), &AskKind::RecallGate).is_some())
                    && !d_settings_loop.bypass().is_blocked_now(who.as_ref())
                    && gate_sub_epoch.load(Ordering::Acquire) == gate_epoch
                    && gate_sub_allowed(&d_settings_loop.current(), caller_key.as_deref(), was_pinned)
            };
            if open() {
                emit(Envelope::ok_raw(r#"{"subscribed":"gate"}"#));
            }
            while open() {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(line) if open() => emit(line),
                    Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
            cts.cancel();
        })
    }

    pub(super) fn gate_verb(
        &self,
        s: &mut ClientSession,
        rest: &str,
        raw_rest_str: &str,
        ct: &CancelToken,
    ) -> Reply {
        let (sub_raw, sub_rest) = split_verb(rest);
        let sub = sub_raw.to_ascii_lowercase();

        if s.kind == PipeKind::Public {
            // PRIVACY: public pipe allows only gate run/emit/subscribe/status/list/history, when gate.enabled and gate.allowOutsideTrigger are on, for pinned callers.
            if !self.settings().gate.enabled {
                if s.http {
                    self.audit(s, "gate refused off", 0, "");
                }
                return Reply::err("Recall Gate is off.");
            }
            if !self.settings().gate.allow_outside_trigger {
                if s.http {
                    self.audit(s, "gate refused outside off", 0, "");
                }
                return Reply::err("Outside triggers are off.");
            }
            if !matches!(sub.as_str(), "run" | "emit" | "subscribe" | "status" | "list" | "history") {
                if s.http {
                    self.audit(s, "gate refused invalid", 0, "");
                }
                return Reply::err(Self::USAGE_GATE_PUBLIC);
            }
            if self.rate_limited(s) {
                if s.http {
                    self.audit(s, &format!("gate {sub} refused rate"), 0, "");
                }
                return Reply::err(Self::ERR_RATE);
            }
            let verb_label = format!("gate {sub}");
            let (verb_audit, caller_info, by_bypass, who) = match self.check_outside_caller_info(s, &verb_label) {
                Ok(v) => v,
                Err(reply) => return reply,
            };
            let caller = caller_info.display.clone();
            // LOCK: pinned callers get the public projection while locked; runs follow the rule's while_locked in the engine.
            let res = match sub.as_str() {
                "run" => {
                    let Some((rule, payload)) = gate_rule_and_payload(sub_rest) else {
                        if s.http {
                            self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                        }
                        return Reply::err(GATE_RULE_NAME_ERROR);
                    };
                    let payload =
                        match validate_outside_payload(payload) {
                            Ok(p) => p,
                            Err(e) => {
                                if s.http {
                                    self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                                }
                                return Reply::err(e);
                            }
                        };
                    self.d.agent.gate(GateCall::Run {
                        rule,
                        dry: false,
                        source: GateSource::Outside,
                        payload,
                        caller: Some(caller),
                    })
                }
                "emit" => {
                    let (message, _) = split_verb(sub_rest);
                    if !valid_gate_message_name(message) {
                        if s.http {
                            self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                        }
                        return Reply::err("Invalid message name.");
                    }
                    let payload =
                        match validate_outside_payload(raw_rest(raw_rest(raw_rest_str)).trim()) {
                            Ok(p) => p,
                            Err(e) => {
                                if s.http {
                                    self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                                }
                                return Reply::err(e);
                            }
                        };
                    self.d.agent.gate(GateCall::Emit {
                        message: message.to_string(),
                        source: GateSource::Outside,
                        payload,
                    })
                }
                "subscribe" if sub_rest.trim().is_empty() => {
                    let was_pinned = caller_info.key.as_deref().is_some_and(|k| {
                        self.settings().gate.outside_clients.iter().any(|c| c == k)
                    });
                    self.audit(s, &verb_audit, 1, "");
                    self.note_outside_call(s, &verb_audit, "ok");
                    let caller = GateSubCaller { key: caller_info.key, was_pinned, by_bypass, who };
                    if s.http {
                        return Reply {
                            line: Envelope::ok_raw(r#"{"subscribed":"gate"}"#),
                            subscribe: Subscription::None,
                            close: false,
                            stream: Some(self.gate_subscribe_stream(
                                caller,
                                Arc::new(CancelSource::linked(ct)),
                            )),
                        };
                    }
                    s.gate_sub_caller = Some(caller);
                    return Reply {
                        line: Envelope::ok_raw(r#"{"subscribed":"gate"}"#),
                        subscribe: Subscription::Gate,
                        close: false,
                        stream: None,
                    };
                }
                "status" | "list" if sub_rest.trim().is_empty() => self
                    .d
                    .agent
                    .gate(GateCall::OutsideList)
                    .map(|json| public_rule_list(&json, sub == "status")),
                "history" => {
                    let Some(rule) = gate_rule_arg(sub_rest) else {
                        if s.http {
                            self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                        }
                        return Reply::err(GATE_RULE_NAME_ERROR);
                    };
                    self.d
                        .agent
                        .gate(GateCall::OutsideHistory { rule })
                        .map(|json| public_history(&json))
                }
                _ => {
                    if s.http {
                        self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                    }
                    return Reply::err(Self::USAGE_GATE_PUBLIC);
                }
            };
            self.audit(s, &verb_audit, if res.is_ok() { 1 } else { 0 }, "");
            self.note_outside_call(s, &verb_audit, if res.is_ok() { "ok" } else { "failed" });
            return map_gate_reply(res);
        }

        if s.kind != PipeKind::Ui {
            return Reply::err("Unknown command 'gate'.");
        }

        match sub.as_str() {
            "callers" if sub_rest.is_empty() => {
                let s = self.settings();
                return Reply::ok(
                    serde_json::json!({
                        "pending": self.gate_callers.pending(),
                        "recent": self.gate_callers.recent(),
                        "pinned": s.gate.outside_clients,
                        "blocked": s.gate.outside_blocked,
                    })
                    .to_string(),
                );
            }
            "caller" => return self.gate_caller_answer(s, sub_rest),
            _ => {}
        }

        let raw_payload = raw_rest(raw_rest_str).trim();
        let call = match sub.as_str() {
            "list" if sub_rest.is_empty() => GateCall::List,
            "get" if sub_rest.is_empty() => GateCall::Get,
            "export" if sub_rest.is_empty() => GateCall::Export,
            "set" => {
                let Some((toml, base)) = gate_set_payload(raw_payload) else {
                    return Reply::err("Invalid TOML string.");
                };
                GateCall::Set {
                    toml,
                    base,
                    presence_ok: self.fresh_presence(),
                }
            }
            "import" => {
                let Ok(toml) = serde_json::from_str::<String>(raw_payload) else {
                    return Reply::err("Invalid TOML string.");
                };
                GateCall::Import {
                    toml,
                    presence_ok: self.fresh_presence(),
                }
            }
            "run" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                GateCall::Run {
                    rule,
                    dry: false,
                    source: GateSource::Ui,
                    payload: None,
                    caller: None,
                }
            }
            "dry-run" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                GateCall::Run {
                    rule,
                    dry: true,
                    source: GateSource::Ui,
                    payload: None,
                    caller: None,
                }
            }
            "enable" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                GateCall::Enable {
                    rule,
                    on: true,
                    presence_ok: self.fresh_presence(),
                }
            }
            "disable" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                GateCall::Enable {
                    rule,
                    on: false,
                    presence_ok: self.fresh_presence(),
                }
            }
            "run-locked" | "hold-locked" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                // PRIVACY: run-locked weakens the lock like ipc.workWhileLocked, so it needs the same fresh presence.
                if sub == "run-locked"
                    && !self.settings().ipc.work_while_locked
                    && !self.fresh_presence()
                {
                    return Reply::err(Self::ERR_PRESENCE_REQUIRED);
                }
                GateCall::WhileLocked {
                    rule,
                    on: sub == "run-locked",
                }
            }
            "history" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                GateCall::History {
                    rule,
                }
            }
            "rejected" if sub_rest.is_empty() => GateCall::Rejected,
            "accept-rejected" => {
                let name = sub_rest.trim();
                if !valid_gate_token(name, 128) {
                    return Reply::err("Invalid file name.");
                }
                GateCall::AcceptRejected {
                    name: name.to_string(),
                    presence_ok: self.fresh_presence(),
                }
            }
            "discard-rejected" => {
                let name = sub_rest.trim();
                if !valid_gate_token(name, 128) {
                    return Reply::err("Invalid file name.");
                }
                GateCall::DiscardRejected {
                    name: name.to_string(),
                }
            }
            "edit-begin" if sub_rest.is_empty() => GateCall::EditBegin,
            "edit-apply" => {
                let nonce = sub_rest.trim();
                if !valid_gate_token(nonce, 64) {
                    return Reply::err("Invalid nonce.");
                }
                GateCall::EditApply {
                    nonce: nonce.to_string(),
                    presence_ok: self.fresh_presence(),
                }
            }
            "edit-cancel" => {
                let nonce = sub_rest.trim();
                if !valid_gate_token(nonce, 64) {
                    return Reply::err("Invalid nonce.");
                }
                GateCall::EditCancel {
                    nonce: nonce.to_string(),
                }
            }
            _ => return Reply::err("Usage: gate list|get|export|set|import|run|dry-run|enable|disable|run-locked|hold-locked|history|rejected|accept-rejected|discard-rejected|edit-begin|edit-apply|edit-cancel"),
        };

        map_gate_reply(self.reviewed_gate(call))
    }

    // PRIVACY: a check of the last 60 seconds replaces Windows Hello only; what a rule may do is always listed once before exactly that change is saved.
    pub(super) fn reviewed_gate(&self, call: GateCall) -> Result<String, AgentError> {
        let mut plain = call.clone();
        match &mut plain {
            GateCall::Set { presence_ok, .. } | GateCall::Import { presence_ok, .. } | GateCall::Enable { presence_ok, .. } => {
                *presence_ok = false;
            }
            _ => return self.d.agent.gate(call),
        }
        let first = self.d.agent.gate(plain.clone());
        let Err(AgentError::InvalidOperation(asked)) = &first else {
            return first;
        };
        if !asked.starts_with(ERR_GATE_PRESENCE) {
            return first;
        }
        let key = crate::rules_hash(&format!("{plain:?}\n{asked}"));
        let shown = self.gate_reviewed.lock().unwrap_or_else(|e| e.into_inner()).replace(key.clone());
        if plain == call || (asked.contains('\n') && shown.as_ref() != Some(&key)) {
            return first;
        }
        let saved = self.d.agent.gate(call);
        *self.gate_reviewed.lock().unwrap_or_else(|e| e.into_inner()) = None;
        saved
    }
}
