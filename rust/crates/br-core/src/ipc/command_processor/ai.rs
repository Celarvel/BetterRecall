// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! AI verbs: answers, chats, local models, rule help.

use super::*;

impl CommandProcessor {
    pub(super) fn ai_state(&self) -> AiStatus {
        let a = self.settings().ai;
        let usage = if !self.is_locked(PipeKind::Ui) {
            (self.d.store)().map(|st| AiBudget::usage(&st, &a, self.now()))
        } else {
            None
        };
        let endpoint = AiDefaults::effective_endpoint(&a);
        let local = ProviderHttp::is_loopback(&endpoint);
        AiStatus {
            enabled: a.enabled,
            key_set: self.d.ai_key.as_ref().is_some_and(|k| k.read(&a).is_some()),
            provider: a.provider.clone(),
            model: AiDefaults::effective_model(&a),
            endpoint,
            usage,
            local,
        }
    }

    // PRIVACY: only a check made by the agent can prove that a model runs on this PC. An answer that it runs elsewhere takes the mark away here, and the settings window asks about it on Save.
    pub(super) fn note_local_model(&self, p: &crate::ai::local_ai::LocalProbe) {
        {
            let of_server = AiDefaults::checked_mark("", &p.endpoint);
            let mut proven = self.proven_local.lock().unwrap_or_else(|e| e.into_inner());
            proven.retain(|m| !m.ends_with(&of_server));
            for m in p.models.iter().filter(|m| m.runs_here) {
                proven.insert(AiDefaults::checked_mark(&m.id, &p.endpoint));
                if let Some(short) = m.id.strip_suffix(":latest").filter(|s| p.listed(s).is_some_and(|l| l.id == m.id)) {
                    proven.insert(AiDefaults::checked_mark(short, &p.endpoint));
                }
            }
        }
        let ai = self.d.settings.current().ai.clone();
        let mark = AiDefaults::checked_mark(&ai.model, &p.endpoint);
        if !AiDefaults::is_local(&ai)
            || ai.model.trim().is_empty()
            || mark != AiDefaults::checked_mark(&ai.model, &AiDefaults::effective_endpoint(&ai))
        {
            return;
        }
        let mark = match p.listed(&ai.model) {
            Some(m) if m.leaves_pc => String::new(),
            Some(m) if m.runs_here => mark,
            _ => AiDefaults::unconfirmed_mark(&ai.model, &p.endpoint),
        };
        if mark != ai.local_checked_model
            && self.d.settings.try_update(&serde_json::json!({ "ai": { "localCheckedModel": mark } })).is_none()
        {
            self.confirm_guarded(&self.settings(), &[br_contracts::LOCAL_CHECKED_MODEL]);
        }
    }

    pub(super) fn proven_local(&self, s: &Settings) -> bool {
        self.proven_local.lock().unwrap_or_else(|e| e.into_inner()).contains(&s.ai.local_checked_model)
    }

    pub(super) fn ai_verb(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let (sub, tail) = split_verb(rest);
        match sub.to_ascii_lowercase().as_str() {
            "" if tail.is_empty() => Reply::ok(CoreJson::to_string(&self.ai_state()).unwrap()),
            "setkey" if !tail.is_empty() => {
                let Some(ref store) = self.d.ai_key else {
                    return Reply::err(Self::ERR_AI_OFF);
                };
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if !ApiKeyStore::valid(Some(tail)) {
                    return Reply::err(Self::ERR_API_KEY_RULE);
                }
                if store.set(tail, &self.settings().ai).is_err() {
                    return Reply::err(Self::ERR_INTERNAL);
                }
                self.audit(s, "ai setkey", 1, "");
                Reply::ok(CoreJson::to_string(&self.ai_state()).unwrap())
            }
            "clearkey" if tail.is_empty() => {
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if let Some(ref store) = self.d.ai_key
                    && let Err(e) = store.clear()
                {
                    Log::warn_err("ai clearkey failed", &e.to_string());
                    self.audit(s, "ai clearkey", 0, "");
                    return Reply::err(Self::ERR_API_KEY_REMOVE);
                }
                self.audit(s, "ai clearkey", 1, "");
                Reply::ok(CoreJson::to_string(&self.ai_state()).unwrap())
            }
            "probe" => {
                let ai = self.live().ai;
                let (tail, typed_key) = match tail.split_once(char::is_whitespace) {
                    Some((t, k)) if !k.trim().is_empty() => (t, Some(k.trim())),
                    _ => (tail, None),
                };
                if typed_key.is_some_and(|k| !ApiKeyStore::valid(Some(k))) {
                    return Reply::err(Self::ERR_API_KEY_RULE);
                }
                let endpoint = if tail.is_empty() {
                    AiDefaults::effective_endpoint(&ai)
                } else if let Ok(port) = tail.parse::<u16>() {
                    crate::ai::local_ai::endpoint_for_port(port)
                } else {
                    tail.to_string()
                };
                let configured = crate::ai::local_ai::base_of(&AiDefaults::effective_endpoint(&ai));
                let key = if let Some(k) = typed_key {
                    Some(k.to_string())
                } else if ai.provider == AiDefaults::LOCAL
                    && crate::ai::local_ai::base_of(&endpoint).eq_ignore_ascii_case(&configured)
                {
                    self.d.ai_key.as_ref().and_then(|k| k.read(&ai))
                } else {
                    None
                };
                match crate::ai::local_ai::probe(&crate::ai::UreqTransport, &endpoint, key.as_deref(), ct) {
                    Ok(p) => {
                        self.note_local_model(&p);
                        Reply::ok(serde_json::to_string(&p).unwrap_or_default())
                    }
                    Err(e) => Reply::err(e.message()),
                }
            }
            "detect" if tail.is_empty() => {
                let found: Vec<Value> = crate::ai::local_ai::detect(&crate::ai::UreqTransport, ct)
                    .into_iter()
                    .inspect(|(_, _, r)| {
                        if let Ok(p) = r {
                            self.note_local_model(p);
                        }
                    })
                    .map(|(port, name, r)| match r {
                        Ok(p) => serde_json::json!({ "port": port, "preset": name, "found": true, "probe": p }),
                        Err(e) => serde_json::json!({ "port": port, "preset": name, "found": false, "error": e.message() }),
                    })
                    .collect();
                Reply::ok(Value::Array(found).to_string())
            }
            "ruleassist-preview" if !tail.is_empty() => {
                let ai = self.live().ai;
                let (_, red) = match self.rule_assist_prep(&ai, tail) {
                    Ok(x) => x,
                    Err(e) => return Reply::err(e),
                };
                Reply::ok(
                    serde_json::json!({
                        "provider": ai.provider,
                        "system": crate::ai::rule_assist::SYSTEM_PROMPT_SUMMARY,
                        "docsVersion": crate::ai::rule_assist::docs_version(),
                        "rule": red.text,
                        "redacted": red.count,
                        "userFolderHidden": red.hides_user_folder(),
                        "message": crate::ai::rule_assist::user_message(&red),
                    })
                    .to_string(),
                )
            }
            "ruleassist-send" if !tail.is_empty() => {
                let stop = self.ai_request(ct);
                let ai = self.live().ai;
                let (name, red) = match self.rule_assist_prep(&ai, tail) {
                    Ok(x) => x,
                    Err(e) => return Reply::err(e),
                };
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if !AiDefaults::key_optional(&ai.provider)
                    && self.d.ai_key.as_ref().and_then(|k| k.read(&ai)).is_none()
                {
                    return Reply::err(Self::ERR_NO_API_KEY);
                }
                let Some(ref chat) = self.chat else {
                    return Reply::err(Self::ERR_AI_OFF);
                };
                let message = crate::ai::rule_assist::user_message(&red);
                let answer =
                    chat.complete_once(&crate::ai::rule_assist::system_text(), &message, &stop.token());
                let provider = ai.provider.clone();
                match answer {
                    Ok(text) => {
                        let text = crate::ai::rule_assist::strip_fences(&text);
                        let back = red.restore(&text);
                        self.audit(s, &format!("ai ruleassist {provider} {}", Self::audit_rule_name(&name)), 1, "");
                        Reply::ok(
                            serde_json::json!({
                                "text": back.text,
                                "dropped": back.dropped,
                                "invented": back.invented,
                                "question": text.trim_start().starts_with("QUESTION:"),
                            })
                            .to_string(),
                        )
                    }
                    Err(f) => {
                        self.audit(s, &format!("ai ruleassist {provider} {}", Self::audit_rule_name(&name)), 0, "");
                        Reply::err(&f.message)
                    }
                }
            }
            "ruleassist-result" if !tail.is_empty() => {
                let Ok(v) = serde_json::from_str::<Value>(tail) else {
                    return Reply::err(Self::USAGE_AI);
                };
                let name = v.get("name").and_then(Value::as_str).unwrap_or("");
                let accepted = v.get("accepted").and_then(Value::as_bool).unwrap_or(false);
                let provider = self.live().ai.provider;
                let verb = if accepted { "accepted" } else { "discarded" };
                self.audit(s, &format!("ai ruleassist {verb} {provider} {}", Self::audit_rule_name(name)), i32::from(accepted), "");
                Reply::ok("null".to_string())
            }
            _ => Reply::err(Self::USAGE_AI),
        }
    }

    pub(super) fn audit_rule_name(name: &str) -> String {
        name.chars()
            .filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c))
            .take(64)
            .collect()
    }

    pub(super) fn rule_assist_prep(
        &self,
        ai: &br_contracts::AiSettings,
        tail: &str,
    ) -> Result<(String, crate::ai::rule_assist::Redacted), &'static str> {
        if !AiDefaults::rule_assist_on(ai) {
            return Err(Self::ERR_RULE_ASSIST_OFF);
        }
        if !self.settings().gate.enabled {
            return Err(Self::ERR_RULE_ASSIST_GATE_OFF);
        }
        let Ok(v) = serde_json::from_str::<Value>(tail) else {
            return Err(Self::USAGE_AI);
        };
        let rule = v.get("rule").and_then(Value::as_str).unwrap_or("");
        let name = v.get("name").and_then(Value::as_str).unwrap_or("");
        let request = v.get("request").and_then(Value::as_str).unwrap_or("").trim();
        if request.is_empty()
            || rule.len() > crate::ai::rule_assist::MAX_RULE_CHARS
            || request.len() > crate::ai::rule_assist::MAX_REQUEST_CHARS
        {
            return Err(Self::ERR_RULE_ASSIST_SIZE);
        }
        let red = crate::ai::rule_assist::redact_for_send(
            name,
            rule,
            request,
            AiDefaults::rule_placeholders(ai),
            &crate::ai::BasicTextRedactor,
        );
        Ok((name.to_string(), red))
    }

    pub(super) fn describe(&self, s: &mut ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        if args.len() != 2 {
            return Reply::err(Self::USAGE_DESCRIBE);
        }
        let stop = self.ai_request(ct);
        let ai = self.live().ai;
        let (Some(ai_key), Some(describer)) = (self.d.ai_key.as_ref(), self.d.describer.as_ref())
        else {
            return Reply::err(Self::ERR_AI_OFF);
        };
        if !ai.enabled {
            return Reply::err(Self::ERR_AI_OFF);
        }
        if !AiDefaults::sends_images(&ai) {
            return Reply::err(Self::ERR_LOCAL_NO_VISION);
        }
        let key_needed = !AiDefaults::key_optional(&ai.provider);
        let now = self.now();
        let mono = self.monotonic_now();
        let mut all_tickets = self
            .describe_tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tickets = all_tickets.entry(s.id).or_default();
        tickets.retain(|_, v| v.expires > mono);
        drop(all_tickets);

        match args[0].to_ascii_lowercase().as_str() {
            "preview" => {
                if key_needed && ai_key.read(&ai).is_none() {
                    return Reply::err(Self::ERR_NO_API_KEY);
                }
                let epoch = self.describe_epoch.load(Ordering::Acquire);
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                let Some(store) = (self.d.store)() else {
                    return Reply::err(self.not_open_error());
                };
                let id = args[1];
                if store.is_withheld(id) {
                    return Reply::err(Self::ERR_REDO);
                }
                let mut img = store.get_keyframe(id).ok().flatten();
                if img
                    .as_ref()
                    .is_some_and(|kf| !Self::SENDABLE_MIMES.contains(&kf.mime.as_str()))
                {
                    if let Some(ref mut kf) = img {
                        kf.bytes.zeroize();
                    }
                    img = self.d.thumbnailer.get_thumb(id, 1280, ct);
                }
                let Some(img) = img else {
                    return Reply::err(Self::ERR_NO_IMAGE);
                };
                let outgoing = OutgoingImage {
                    bytes: img.bytes,
                    mime: img.mime,
                    width: img.width,
                    height: img.height,
                    redacted: false,
                };
                let redactor: &dyn DescribeRedactor =
                    self.d.redactor.as_deref().unwrap_or(&PassThroughRedactor);
                let redaction = RedactionLevel::of(&self.live().privacy);
                let outgoing = match redactor.redact(id, outgoing, ct) {
                    Ok(o) => o,
                    Err(DescribeError::Message(msg)) => {
                        self.audit(s, "describe preview", 0, "");
                        return Reply::err(&msg);
                    }
                    Err(e) => {
                        self.audit(s, "describe preview", 0, "");
                        return Reply::err(&e.to_string());
                    }
                };
                if let Some(locked) = self.lock_error_for(s) {
                    let mut outgoing = outgoing;
                    outgoing.bytes.zeroize();
                    return Reply::err(locked);
                }
                let mut all_tickets = self
                    .describe_tickets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if self.describe_epoch.load(Ordering::Acquire) != epoch {
                    drop(all_tickets);
                    let mut outgoing = outgoing;
                    outgoing.bytes.zeroize();
                    return Reply::err(self.lock_error_for(s).unwrap_or(Self::ERR_LOCKED));
                }
                let tickets = all_tickets.entry(s.id).or_default();
                while tickets.len() >= 4 {
                    if let Some(oldest_k) = tickets
                        .iter()
                        .min_by_key(|(_, v)| v.expires)
                        .map(|(k, _)| k.clone())
                    {
                        tickets.remove(&oldest_k);
                    }
                }
                let mut tok_bytes = [0u8; 16];
                win32::fill_random(&mut tok_bytes);
                let token = hex_lower(&tok_bytes);
                let endpoint = AiDefaults::effective_endpoint(&ai);
                let model = AiDefaults::effective_model(&ai);
                let preview = DescribePreview {
                    token: token.clone(),
                    provider: ai.provider.clone(),
                    model: model.clone(),
                    endpoint: endpoint.clone(),
                    mime: outgoing.mime.clone(),
                    width: outgoing.width,
                    height: outgoing.height,
                    redacted: outgoing.redacted,
                    redaction,
                    bytes: outgoing.bytes.clone(),
                };
                tickets.insert(
                    token.clone(),
                    DescribeTicket {
                        capture_id: id.to_string(),
                        image: outgoing,
                        expires: mono + Self::DESCRIBE_TICKET_TTL,
                        drop_at: Instant::now()
                            + Self::DESCRIBE_TICKET_TTL
                            + Duration::from_secs(1),
                        provider: ai.provider,
                        endpoint,
                        model,
                    },
                );
                drop(all_tickets);
                ensure_describe_sweeper(&self.describe_tickets, &self.describe_sweeper);
                self.audit(s, "describe preview", 1, "");
                let mut preview = preview;
                let reply = Reply::ok_wiped(CoreJson::to_string(&preview).unwrap());
                preview.bytes.zeroize();
                reply
            }
            "send" => {
                let taken = self
                    .describe_tickets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(&s.id)
                    .and_then(|t| t.remove(args[1]));
                let Some(ticket) = taken else {
                    return Reply::err(Self::ERR_TOKEN);
                };
                if ticket.expires <= mono {
                    return Reply::err(Self::ERR_TOKEN);
                }
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if !ticket.matches(&ai) {
                    return Reply::err(Self::ERR_DESCRIBE_CHANGED);
                }
                let key = ai_key.read(&ai);
                if key_needed && key.is_none() {
                    return Reply::err(Self::ERR_NO_API_KEY);
                }
                let verb = format!("describe {}", ai.provider);
                let sha = hex_lower(&Sha256::digest(&ticket.image.bytes));
                let Some(store) = (self.d.store)() else {
                    return Reply::err(self.not_open_error());
                };
                if store.get(&ticket.capture_id).ok().flatten().is_none() {
                    return Reply::err(Self::ERR_NOT_FOUND);
                }
                if store.is_withheld(&ticket.capture_id) {
                    return Reply::err(Self::ERR_REDO);
                }
                if let Some(over) = AiBudget::check(&AiBudget::usage(&store, &ai, now)) {
                    return Reply::err(&over.message);
                }
                match describer.describe(&ai, key.as_deref(), &ticket.image, &stop.token()) {
                    Ok(result) => {
                        let _ = store.add_ai_usage(&AiBudget::today(now), 1, 0);
                        self.audit(s, &verb, 1, &sha);
                        Reply::ok(CoreJson::to_string(&result).unwrap())
                    }
                    Err(DescribeError::Message(msg)) => {
                        self.audit(s, &verb, 0, &sha);
                        Reply::err(&msg)
                    }
                    Err(DescribeError::Refused(why)) => {
                        self.audit(s, &verb, 0, &sha);
                        Reply::err(why)
                    }
                    Err(DescribeError::Unreachable) => {
                        self.audit(s, &verb, 0, &sha);
                        Reply::err(Self::ERR_PROVIDER_UNREACHABLE)
                    }
                    Err(DescribeError::Timeout) => {
                        self.audit(s, &verb, 0, &sha);
                        Reply::err(Self::ERR_PROVIDER_TIMEOUT)
                    }
                    Err(DescribeError::Cancelled) => {
                        if ct.is_cancelled() {
                            Reply::err_close(Self::ERR_INTERNAL)
                        } else if stop.is_cancelled() {
                            self.audit(s, &verb, 0, &sha);
                            Reply::err(if self.live().ai.enabled {
                                self.lock_error_for(s).unwrap_or(Self::ERR_LOCKED)
                            } else {
                                Self::ERR_AI_OFF
                            })
                        } else {
                            self.audit(s, &verb, 0, &sha);
                            Reply::err(Self::ERR_PROVIDER_TIMEOUT)
                        }
                    }
                }
            }
            _ => Reply::err(Self::USAGE_DESCRIBE),
        }
    }

    pub(super) fn chat_verb(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let Some(ref chat) = self.chat else {
            return Reply::err(Self::ERR_AI_OFF);
        };
        let (sub_raw, tail) = split_verb(rest);
        let sub = sub_raw.to_ascii_lowercase();
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        match sub.as_str() {
            "list" if tail.is_empty() => {
                let items: Vec<ChatSummary> = chat.list(200);
                Reply::ok(CoreJson::to_string(&ItemsReply { items }).unwrap())
            }
            "get" if !tail.is_empty() => match chat.get(tail.trim()) {
                Some(detail) => {
                    let detail: ChatDetail = detail;
                    Reply::ok(CoreJson::to_string(&detail).unwrap())
                }
                None => Reply::err(Self::ERR_NOT_FOUND),
            },
            "rename" if !tail.is_empty() => {
                let Ok(root) = serde_json::from_str::<Value>(tail) else {
                    return Reply::err(Self::ERR_JSON);
                };
                let (Some(id), Some(title)) = (json_str(&root, "id"), json_str(&root, "title"))
                else {
                    return Reply::err(Self::ERR_JSON);
                };
                if id.is_empty() {
                    return Reply::err(Self::ERR_JSON);
                }
                if chat.rename(id, title) {
                    Reply::ok("null".to_string())
                } else {
                    Reply::err(Self::ERR_NOT_FOUND)
                }
            }
            "bypass" if !tail.is_empty() => self.chat_bypass(s, chat, tail),
            "delete" if !tail.is_empty() => {
                let n = chat.delete(Some(tail.trim()));
                self.audit(s, "chat delete", n, "");
                if n > 0 {
                    Reply::ok("null".to_string())
                } else {
                    Reply::err(Self::ERR_NOT_FOUND)
                }
            }
            "clear" if tail.is_empty() => {
                let n = chat.delete(None);
                self.audit(s, "chat clear", n, "");
                Reply::ok("null".to_string())
            }
            "send" | "approve" | "deny" if !tail.is_empty() => {
                let ai = self.settings().ai;
                if !ai.enabled {
                    return Reply::err(Self::ERR_AI_OFF);
                }
                if !AiDefaults::ask_on(&ai) {
                    return Reply::err(Self::ERR_AI_ASK_OFF);
                }
                if !AiDefaults::key_optional(&ai.provider)
                    && self.d.ai_key.as_ref().and_then(|k| k.read(&ai)).is_none()
                {
                    return Reply::err(Self::ERR_NO_API_KEY);
                }
                let store_for_audit = self.d.store.clone();
                let now_for_audit = self.now.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let pipe_label = s.pipe_label();
                let pid = s.pid;
                let image = s.image.clone();
                let audit: AuditFn = Arc::new(move |verb, n, sha| {
                    if let Some(st) = store_for_audit() {
                        let _ = st.append_audit(&AuditEntry {
                            ts: now_for_audit(),
                            pipe: pipe_label.to_string(),
                            client_pid: pid,
                            client_image: image.clone(),
                            verb: verb.to_string(),
                            result_count: n,
                            query_sha256: sha.to_string(),
                        });
                    }
                });

                let chat_arc = chat.clone();
                let ct_owned = ct.clone();
                if sub == "deny" {
                    let token = tail.trim().to_string();
                    return Reply::stream(move |emit_line| {
                        chat_arc.deny(
                            &token,
                            &mut envelope_emitter::<WireChatEvent, _>(emit_line),
                            &ct_owned,
                            Some(audit),
                        );
                    });
                }

                let Ok(root) = serde_json::from_str::<Value>(tail) else {
                    return Reply::err(Self::ERR_JSON);
                };
                if !root.is_object() {
                    return Reply::err(Self::ERR_JSON);
                }
                if sub == "send" {
                    let chat_id = json_str(&root, "chat")
                        .filter(|c| !c.is_empty())
                        .map(String::from);
                    let text = json_str(&root, "text").unwrap_or("").to_string();
                    return Reply::stream(move |emit_line| {
                        chat_arc.send(
                            chat_id.as_deref(),
                            &text,
                            &mut envelope_emitter::<WireChatEvent, _>(emit_line),
                            &ct_owned,
                            Some(audit),
                        );
                    });
                }

                let Some(tok) = json_str(&root, "token")
                    .filter(|t| !t.is_empty())
                    .map(String::from)
                else {
                    return Reply::err(Self::ERR_JSON);
                };
                let remove: HashSet<String> = root
                    .get("remove")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                Reply::stream(move |emit_line| {
                    chat_arc.approve(
                        &tok,
                        &remove,
                        &mut envelope_emitter::<WireChatEvent, _>(emit_line),
                        &ct_owned,
                        Some(audit),
                    );
                })
            }
            _ => Reply::err(Self::USAGE_CHAT),
        }
    }

    // PRIVACY: as for the other bypass: UI pipe only, unlocked, with an identity check of the last 60 seconds. Turning it off needs none.
    pub(super) fn chat_bypass(&self, s: &ClientSession, chat: &ChatService, json: &str) -> Reply {
        let Ok(root) = serde_json::from_str::<Value>(json) else {
            return Reply::err(Self::ERR_JSON);
        };
        let id = json_str(&root, "id").filter(|i| !i.is_empty());
        let Some(on) = root.get("on").and_then(Value::as_bool) else {
            return Reply::err(Self::ERR_JSON);
        };
        if s.kind != PipeKind::Ui {
            return Reply::err(Self::USAGE_CHAT);
        }
        if !on {
            let done = id.is_some_and(|id| chat.bypass_off(id));
            self.audit(s, "bypass off chat", i32::from(done), "");
            return if done { Reply::ok(serde_json::json!({ "id": id }).to_string()) } else { Reply::err(Self::ERR_NOT_FOUND) };
        }
        let bypass = self.d.settings.bypass();
        let epoch = bypass.epoch();
        if let Some(err) = self.identity_error(BYPASS_KEY) {
            return Reply::err(&err);
        }
        let Some(id) = chat.bypass_on(id, &BypassToken::identity_checked()) else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        if bypass.epoch() != epoch {
            chat.bypass_off(&id);
            return Reply::err("The bypass was ended while it was turned on.");
        }
        self.audit(s, &format!("bypass on chat {UNTIL_OFF}"), 1, "");
        Reply::ok(serde_json::json!({ "id": id }).to_string())
    }
}
